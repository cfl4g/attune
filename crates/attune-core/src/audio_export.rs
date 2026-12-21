//! A meeting's recording as one file to listen to elsewhere: Export
//! Audio… in the window and `attune export-audio` share it.
//!
//! The package's `audio.wav` is the audio writer's: 16 kHz 32-bit float, a
//! channel per track. Few apps play that, and a call's two tracks would
//! play as left and right. The export reads it in one pass, a second of
//! audio at a time (a two-hour call is 920 MB), and writes one mono track
//! at 16 kHz, every frame kept:
//!
//! - **M4A** (AAC, the default): macOS's own encoder, `afconvert`, at
//!   32 kbit/s constant bit rate. Two hours come to 29 MB instead of WAV's
//!   230 MB, and the constant rate makes the file's size say how far the
//!   encoder has come. On a 16 kHz mono recording 32 kbit/s keeps speech
//!   clear; the recording holds nothing above 8 kHz to spend more on.
//! - **WAV** (16-bit PCM): any app reads it, with no encoder; chosen by
//!   naming the file `.wav`.
//!
//! **The mix.** The tracks are summed, not averaged: on a call one side
//! mostly talks while the other is silent, and averaging would halve
//! whoever talks. Where the sum would go past full scale (both sides at
//! once, loudly) a soft limiter bends it: a sample up to [`KNEE`] (−6 dBFS)
//! passes unchanged, and above it the level follows a tanh curve that
//! never reaches full scale, so nothing clips and loud stays louder (two
//! full-scale tracks come to 0.9975). One pass, no look-ahead: a level for
//! the whole file from its loudest moment would need a second pass over
//! the recording and would quieten all of it for one overlap.
//!
//! **Staged, then renamed.** The file is written beside the destination
//! under a hidden name and renamed over it once complete, so a cancelled
//! or failed export leaves nothing, and an existing file is replaced only
//! by a finished one. The package is only read.
//!
//! Hex has no audio export (it exports Markdown); this is Attune's own.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufReader, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

/// The recording's and the export's sample rate.
pub const SAMPLE_RATE: u32 = 16_000;

/// Up to here a sample passes the limiter unchanged: −6 dBFS, above any
/// one side's speech level in the synthetic and public test meetings.
pub const KNEE: f32 = 0.5;

/// macOS's audio file converter, which runs the system's AAC encoder.
const AFCONVERT: &str = "/usr/bin/afconvert";

/// The AAC bit rate, constant (`afconvert -s 0`), in bits per second.
const AAC_BIT_RATE: u64 = 32_000;

/// The share of an M4A export's time the mix takes; the encoder takes the
/// rest. On a two-hour two-track recording (release build, 2 runs) the mix
/// took 1.4 s and the encoder 3.5 s; a WAV export took 1.3 s.
const MIX_SHARE: f32 = 0.3;

/// How often the encoder's progress and Cancel are looked at.
const POLL: Duration = Duration::from_millis(50);

/// What an export writes, by the file's extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    /// AAC in an MPEG-4 file, through the system's encoder.
    M4a,
    /// 16-bit PCM.
    Wav,
}

impl AudioFormat {
    /// The default first.
    pub const ALL: [AudioFormat; 2] = [AudioFormat::M4a, AudioFormat::Wav];

    pub fn extension(self) -> &'static str {
        match self {
            AudioFormat::M4a => "m4a",
            AudioFormat::Wav => "wav",
        }
    }

    /// What a save panel calls it.
    pub fn kind(self) -> &'static str {
        match self {
            AudioFormat::M4a => "MPEG-4 audio",
            AudioFormat::Wav => "WAV audio",
        }
    }

    /// The format a file named `path` is: `.m4a` or `.wav`, in any case.
    pub fn of(path: &Path) -> Result<AudioFormat, String> {
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        AudioFormat::ALL
            .into_iter()
            .find(|format| extension.as_deref() == Some(format.extension()))
            .ok_or_else(|| format!("{}: name the file .m4a or .wav", path.display()))
    }
}

/// Why an export did not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioExportError {
    /// Cancel was asked for; nothing was written.
    Cancelled,
    Failed(String),
}

impl fmt::Display for AudioExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioExportError::Cancelled => f.write_str("cancelled"),
            AudioExportError::Failed(reason) => f.write_str(reason),
        }
    }
}

/// One mixed sample from a frame of the tracks: their sum, through the
/// limiter.
pub fn mix(frame: &[f32]) -> f32 {
    let sum: f32 = frame.iter().sum();
    if !sum.is_finite() {
        return 0.0;
    }
    let level = sum.abs();
    if level <= KNEE {
        return sum;
    }
    let room = 1.0 - KNEE;
    (KNEE + room * ((level - KNEE) / room).tanh()).copysign(sum)
}

/// Writes `recording` (an audio writer's WAV) to `to` as one listenable
/// track, in the format `to`'s extension names. `progress` hears the share
/// done, 0 to 1, about once a second of audio; `cancel` stops it between
/// seconds, leaving nothing at `to`.
pub fn export_audio(
    recording: &Path,
    to: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), AudioExportError> {
    let format = AudioFormat::of(to).map_err(AudioExportError::Failed)?;
    let staged = staged(to, "");
    let result = match format {
        AudioFormat::Wav => mix_to(recording, &staged, Sample::Int16, cancel, progress),
        AudioFormat::M4a => {
            let mixed = staged_with(to, "-mix", "wav");
            let result = mix_to(recording, &mixed, Sample::Float, cancel, &mut |done| {
                progress(done * MIX_SHARE)
            })
            .and_then(|frames| {
                encode(&mixed, &staged, frames, cancel, &mut |done| {
                    progress(MIX_SHARE + done * (1.0 - MIX_SHARE))
                })
                .map(|()| frames)
            });
            fs::remove_file(&mixed).ok();
            result
        }
    };
    let result = result.and_then(|_| {
        fs::rename(&staged, to)
            .map_err(|error| AudioExportError::Failed(format!("{}: {error}", to.display())))
    });
    match result {
        Ok(()) => {
            progress(1.0);
            Ok(())
        }
        Err(error) => {
            fs::remove_file(&staged).ok();
            Err(error)
        }
    }
}

/// Where the file is written before it is renamed to `to`: beside it,
/// hidden, with `to`'s extension (the encoder reads the type from it).
fn staged(to: &Path, suffix: &str) -> PathBuf {
    let extension = to.extension().and_then(|e| e.to_str()).unwrap_or("");
    staged_with(to, suffix, extension)
}

fn staged_with(to: &Path, suffix: &str, extension: &str) -> PathBuf {
    let stem = to.file_stem().and_then(|s| s.to_str()).unwrap_or("audio");
    let nonce = Uuid::new_v4().simple();
    to.with_file_name(format!(".{stem}.export-{nonce}{suffix}.{extension}"))
}

fn create_owner_only(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).ok();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Keeps a relative path starting with `-` from being parsed as an option.
fn safe_arg(path: &Path) -> PathBuf {
    if path.is_relative() && path.to_str().is_some_and(|text| text.starts_with('-')) {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

/// The sample format the mix writes.
#[derive(Clone, Copy)]
enum Sample {
    /// The export itself, as WAV.
    Int16,
    /// The encoder's input, kept at full precision.
    Float,
}

/// Mixes `recording` into a mono WAV at `out`; returns its frames.
fn mix_to(
    recording: &Path,
    out: &Path,
    sample: Sample,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<u64, AudioExportError> {
    let read_failed = |error: &dyn fmt::Display| {
        AudioExportError::Failed(format!("could not read {}: {error}", recording.display()))
    };
    let write_failed = |error: &dyn fmt::Display| {
        AudioExportError::Failed(format!("could not write {}: {error}", out.display()))
    };
    let reader = hound::WavReader::open(recording).map_err(|e| read_failed(&e))?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE {
        return Err(read_failed(&format_args!(
            "it is {} Hz audio, not {SAMPLE_RATE} Hz",
            spec.sample_rate
        )));
    }
    if spec.channels == 0 || spec.channels > 8 {
        return Err(read_failed(&format_args!(
            "unsupported channel count ({})",
            spec.channels
        )));
    }
    let channels = usize::from(spec.channels);
    let frames = u64::from(reader.duration());
    let file = create_owner_only(out).map_err(|e| write_failed(&e))?;
    let mut writer = hound::WavWriter::new(
        BufWriter::new(file),
        hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: match sample {
                Sample::Int16 => 16,
                Sample::Float => 32,
            },
            sample_format: match sample {
                Sample::Int16 => hound::SampleFormat::Int,
                Sample::Float => hound::SampleFormat::Float,
            },
        },
    )
    .map_err(|e| write_failed(&e))?;
    let mut samples = Samples::new(reader);
    let second = SAMPLE_RATE as usize * channels;
    let mut block = Vec::with_capacity(second);
    let mut done = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AudioExportError::Cancelled);
        }
        block.clear();
        samples
            .fill(&mut block, second)
            .map_err(|e| read_failed(&e))?;
        for frame in block.chunks_exact(channels) {
            let mixed = mix(frame);
            match sample {
                Sample::Int16 => writer.write_sample((mixed * f32::from(i16::MAX)).round() as i16),
                Sample::Float => writer.write_sample(mixed),
            }
            .map_err(|e| write_failed(&e))?;
        }
        done += (block.len() / channels) as u64;
        if frames > 0 {
            progress((done as f32 / frames as f32).min(1.0));
        }
        if block.len() < second {
            break;
        }
    }
    writer.finalize().map_err(|e| write_failed(&e))?;
    Ok(done)
}

/// A WAV's samples as floats, whether it keeps floats or integers.
struct Samples<R: Read> {
    reader: hound::WavReader<R>,
    /// An integer sample's full scale; `None` for a float file.
    scale: Option<f32>,
}

impl Samples<BufReader<fs::File>> {
    fn new(reader: hound::WavReader<BufReader<fs::File>>) -> Self {
        let spec = reader.spec();
        let scale = (spec.sample_format == hound::SampleFormat::Int)
            .then(|| (1_i64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32);
        Samples { reader, scale }
    }

    /// Up to `count` more samples into `block`.
    fn fill(&mut self, block: &mut Vec<f32>, count: usize) -> Result<(), hound::Error> {
        match self.scale {
            None => {
                for sample in self.reader.samples::<f32>().take(count) {
                    block.push(sample?);
                }
            }
            Some(scale) => {
                for sample in self.reader.samples::<i32>().take(count) {
                    block.push(sample? as f32 / scale);
                }
            }
        }
        Ok(())
    }
}

/// Encodes the mixed WAV `mixed` (of `frames` frames) to AAC at `out` with
/// the system's encoder. Its constant bit rate makes the file's size the
/// share done; Cancel stops the encoder.
fn encode(
    mixed: &Path,
    out: &Path,
    frames: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), AudioExportError> {
    if !Path::new(AFCONVERT).is_file() {
        return Err(AudioExportError::Failed(
            "M4A needs macOS's audio encoder; name the file .wav to export WAV".into(),
        ));
    }
    let mut child = Command::new(AFCONVERT)
        .args(["-f", "m4af", "-d", "aac", "-s", "0", "-b"])
        .arg(AAC_BIT_RATE.to_string())
        .arg(safe_arg(mixed))
        .arg(safe_arg(out))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            AudioExportError::Failed(format!("could not start {AFCONVERT}: {error}"))
        })?;
    let expected = (frames * AAC_BIT_RATE / 8 / u64::from(SAMPLE_RATE)).max(1);
    loop {
        if cancel.load(Ordering::Relaxed) {
            child.kill().ok();
            child.wait().ok();
            return Err(AudioExportError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                restrict_to_owner(out);
                return Ok(());
            }
            Ok(Some(status)) => {
                let mut said = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    stderr.read_to_string(&mut said).ok();
                }
                let said = said.trim();
                return Err(AudioExportError::Failed(if said.is_empty() {
                    format!("the encoder stopped ({status})")
                } else {
                    format!("the encoder stopped: {said}")
                }));
            }
            Ok(None) => {}
            Err(error) => {
                child.kill().ok();
                child.wait().ok();
                return Err(AudioExportError::Failed(error.to_string()));
            }
        }
        let written = fs::metadata(out).map_or(0, |m| m.len());
        progress((written as f32 / expected as f32).min(0.99));
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_audio_ignores_predictable_staging_symlink_and_sets_owner_only_mode() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: SAMPLE_RATE,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut w = hound::WavWriter::create(&src, spec).unwrap();
            for _ in 0..1600 {
                w.write_sample(0.1_f32).unwrap();
            }
            w.finalize().unwrap();
        }
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"CANARY").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&victim, dir.path().join(".out.export.wav")).unwrap();

        let out = dir.path().join("out.wav");
        let cancel = AtomicBool::new(false);
        export_audio(&src, &out, &cancel, &mut |_| {}).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"CANARY");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
