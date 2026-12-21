//! Recordings made elsewhere, made into one meeting's recording: each file
//! decoded, mixed to mono, resampled to 16 kHz and joined to the one before
//! it, without the time between them, into a WAV as the audio writer
//! writes one. The meeting package then takes it as its `audio.wav`
//! (`attune_core::import`), and the final pass transcribes it.
//!
//! A recording is ordered by when it was made, the date the file itself
//! gives (a WAV's
//! `bext`, its tags, a QuickTime movie's `mvhd`; with a time of day, a time
//! without a zone being local) or else when the file was created; files
//! without either follow by name. And after Hex's audio import (`src/meeting/import.rs` and
//! `src/meeting_import.swift`, anomalyco/hex@6fa9f18b): the file streams
//! through in blocks to a 16 kHz mono float WAV, so a long recording is
//! never held whole, and a quit stops it between blocks.
//!
//! Where it differs: Hex decodes with AVFoundation; this
//! decodes with symphonia, pure Rust and already in the app through Rune's
//! audio, so it builds and is tested on Linux too and needs no Swift
//! bridge. It reads the audio of AAC, ALAC, MP3, FLAC, Vorbis, Opus and PCM
//! in M4A, MP4, MOV, MP3, WAV, AIFF, CAF, Ogg and WebM files; not a video's
//! AC-3 sound. Symphonia applies neither an MP4 track's edit list nor
//! Apple's `iTunSMPB`, so an AAC file's priming and padding are trimmed
//! here from what the container says ([`container`]).
//!
//! Symphonia finds an Opus track in Ogg, WebM and MP4 but has no Opus
//! decoder; opuscule decodes it, as Rune's Ogg and WebM audio does
//! (`crates/rune/src/video/foreign.rs`, anomalyco/rune@a7f276c3): mono or
//! stereo at 48 kHz, the header's output gain applied, its pre-skip left
//! out, and an Ogg stream cut where its last granule position says it ends
//! (RFC 7845 §4). An MP4's edit list, when it has one, says the same and
//! wins.

use std::cmp::Ordering;
use std::fs::{self, File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use attune_core::date::Timestamp;
use attune_core::time::StreamTime;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, CODEC_TYPE_OPUS, DecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTagKey, Tag};
use symphonia::core::probe::Hint;

use crate::SAMPLE_RATE;
use crate::resample::To16k;

mod container;

/// The extensions Import Recordings… offers: the audio files and the video
/// files whose sound this reads.
pub const EXTENSIONS: [&str; 17] = [
    "m4a", "mp4", "mov", "m4v", "mp3", "aac", "wav", "aif", "aiff", "aifc", "caf", "flac", "ogg",
    "oga", "opus", "webm", "3gp",
];

/// When a recording was made, and where that came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Made {
    pub at: Timestamp,
    pub from: MadeFrom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MadeFrom {
    /// The recording date the file carries: its tags', or its container's.
    Metadata,
    /// When the file was created on disk.
    FileCreated,
}

/// A file chosen to import, with the time it is ordered by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub path: PathBuf,
    pub made: Option<Made>,
}

impl Recording {
    /// Reads when `path` was made: the date it carries, else when the file
    /// was created. The date it carries is, in this order, a
    /// WAV's Broadcast Wave origination, the date in its tags, or a
    /// QuickTime or MP4 movie's creation time (`mvhd`); a date needs a time
    /// of day (a date alone orders nothing within a day), and one without a
    /// zone is local time, `utc_offset` giving the offset in force at an
    /// instant. A file this cannot open has neither.
    pub fn read(path: &Path, utc_offset: &dyn Fn(Timestamp) -> i64) -> Recording {
        let local = |text: String| recording_time(&text, utc_offset);
        let made = container::wave_origination(path)
            .and_then(local)
            .filter(|at| plausible(*at))
            .or_else(|| tagged_date(path, utc_offset))
            .or_else(|| container::movie_created(path).filter(|at| plausible(*at)))
            .map(|at| Made {
                at,
                from: MadeFrom::Metadata,
            })
            .or_else(|| {
                let created = fs::metadata(path).and_then(|m| m.created()).ok()?;
                Some(Made {
                    at: Timestamp::from_system(created),
                    from: MadeFrom::FileCreated,
                })
            })
            .filter(|made| plausible(made.at));
        Recording {
            path: path.to_path_buf(),
            made,
        }
    }

    /// The file's name.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }
}

/// Files with an unset time carry 1904 or 1970.
fn plausible(at: Timestamp) -> bool {
    at > Timestamp::from_unix(86_400 * 365)
}

/// Earliest first; files without a time follow, by name, and equal times
/// go by name too. Names compare as Finder does,
/// numbers by value, so "part 2" comes before "part 10".
pub fn in_recording_order(mut recordings: Vec<Recording>) -> Vec<Recording> {
    recordings.sort_by(|a, b| match (a.made, b.made) {
        (Some(x), Some(y)) if x.at != y.at => x.at.cmp(&y.at),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        _ => by_name(&a.name(), &b.name()),
    });
    recordings
}

/// Natural order, ignoring case: runs of digits compare as numbers.
fn by_name(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut digits = String::new();
                    while let Some(c) = chars.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        chars.next();
                    }
                    digits.trim_start_matches('0').to_string()
                };
                let (x, y) = (number(&mut a), number(&mut b));
                match x.len().cmp(&y.len()).then_with(|| x.cmp(&y)) {
                    Ordering::Equal => {}
                    other => return other,
                }
            }
            (Some(x), Some(y)) => match x.cmp(&y) {
                Ordering::Equal => {
                    a.next();
                    b.next();
                }
                other => return other,
            },
        }
    }
}

/// Opens `path` for decoding, its extension as the hint, with the tags
/// read before the audio: the container's, and any before it (an MP3's
/// ID3).
fn open(path: &Path) -> Result<(Box<dyn FormatReader>, Vec<Tag>), String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let mut probed = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            // An Ogg stream's length is then its last granule position, not
            // its last page's whole frames; the packets' own trims are not
            // applied ([`decode_one`] trims).
            &FormatOptions {
                enable_gapless: true,
                ..FormatOptions::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|error| reason(&error))?;
    let mut tags: Vec<Tag> = probed
        .metadata
        .get()
        .as_ref()
        .and_then(|m| m.current().map(|r| r.tags().to_vec()))
        .unwrap_or_default();
    let mut format = probed.format;
    if let Some(revision) = format.metadata().current() {
        tags.extend_from_slice(revision.tags());
    }
    Ok((format, tags))
}

/// The recording date in `path`'s tags: a date tag with a time of day.
fn tagged_date(path: &Path, utc_offset: &dyn Fn(Timestamp) -> i64) -> Option<Timestamp> {
    let (_, tags) = open(path).ok()?;
    tags.iter()
        .filter(|tag| {
            matches!(
                tag.std_key,
                Some(StandardTagKey::Date | StandardTagKey::OriginalDate)
            )
        })
        .find_map(|tag| recording_time(&tag.value.to_string(), utc_offset))
        .filter(|at| plausible(*at))
}

/// A recording time as files write one: with a
/// zone (`2026-11-03T09:40:00Z`), or without one, in local time
/// (`2026-11-03 09:40:00`, `2026:11:03 09.40.00`, `2026-11-03T09:40`). A
/// date without a time of day gives none.
fn recording_time(text: &str, utc_offset: &dyn Fn(Timestamp) -> i64) -> Option<Timestamp> {
    // RIFF values end in NULs; other control characters are trimmed too.
    let text = text.trim_matches(|c: char| c.is_whitespace() || c.is_control());
    if let Some(at) = Timestamp::parse(text) {
        return Some(at);
    }
    let digits: String = text
        .chars()
        .take_while(|c| !matches!(c, 'Z' | '+'))
        .filter(char::is_ascii_digit)
        .collect();
    if digits.len() < 12 {
        return None;
    }
    let field = |range: std::ops::Range<usize>| digits.get(range).unwrap_or("00");
    // The wall-clock time read as UTC, which `Timestamp::parse` checks.
    let wall = Timestamp::parse(&format!(
        "{}-{}-{}T{}:{}:{}Z",
        field(0..4),
        field(4..6),
        field(6..8),
        field(8..10),
        field(10..12),
        field(12..14),
    ))?;
    // The offset in force then: guessed at the wall-clock time, then read
    // at the instant that guess gives, which is right across a clock change.
    let guess = wall.shifted(-utc_offset(wall));
    Some(wall.shifted(-utc_offset(guess)))
}

fn reason(error: &Error) -> String {
    match error {
        Error::Unsupported(_) => "not an audio format Attune reads".into(),
        Error::IoError(error) => error.to_string(),
        other => other.to_string(),
    }
}

/// Decodes `recordings` in this order into one 16 kHz mono 32-bit float
/// WAV at `out` (created, readable only by its owner; it must not exist),
/// each joined to the one before without the time between them, and
/// returns how long it is. `progress` hears the share done, 0 to 1, as it
/// goes; `stop` is asked between blocks, and true stops it with an error.
/// On an error `out` is removed.
pub fn decode(
    recordings: &[PathBuf],
    out: &Path,
    progress: &mut dyn FnMut(f32),
    stop: &dyn Fn() -> bool,
) -> Result<StreamTime, String> {
    let result = decode_into(recordings, out, progress, stop);
    if result.is_err() {
        fs::remove_file(out).ok();
    }
    result
}

fn decode_into(
    recordings: &[PathBuf],
    out: &Path,
    progress: &mut dyn FnMut(f32),
    stop: &dyn Fn() -> bool,
) -> Result<StreamTime, String> {
    let file = owner_only(OpenOptions::new().write(true).create_new(true))
        .open(out)
        .map_err(|error| format!("could not create {}: {error}", out.display()))?;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wav =
        hound::WavWriter::new(BufWriter::new(file), spec).map_err(|error| error.to_string())?;
    let mut written: u64 = 0;
    let count = recordings.len().max(1) as f32;
    for (index, path) in recordings.iter().enumerate() {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let fail = |why: String| format!("could not read {name}: {why}");
        let mut share = |done: f32| progress((index as f32 + done.clamp(0.0, 1.0)) / count);
        let samples = decode_one(
            path,
            &mut |chunk| {
                for sample in chunk {
                    wav.write_sample(*sample).map_err(|e| e.to_string())?;
                }
                written += chunk.len() as u64;
                Ok(())
            },
            &mut share,
            stop,
        )
        .map_err(fail)?;
        if samples == 0 {
            return Err(fail("it has no sound".into()));
        }
    }
    wav.finalize().map_err(|error| error.to_string())?;
    progress(1.0);
    Ok(StreamTime::ZERO.after_samples(written as usize, SAMPLE_RATE))
}

/// Decodes one file's first audio track, mixed to mono and at 16 kHz, in
/// blocks to `write`; returns the samples written.
fn decode_one(
    path: &Path,
    write: &mut dyn FnMut(&[f32]) -> Result<(), String>,
    progress: &mut dyn FnMut(f32),
    stop: &dyn Fn() -> bool,
) -> Result<u64, String> {
    let (mut format, _) = open(path)?;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some())
        .ok_or_else(|| "it has no sound Attune can read".to_string())?;
    let (track_id, params) = (track.id, track.codec_params.clone());
    let rate = params.sample_rate.unwrap_or(SAMPLE_RATE);
    // Its length in frames at its rate: WebM gives it in its own time base.
    let frames = params.n_frames.map(|n| match params.time_base {
        Some(base) if base.denom > 0 => {
            n.saturating_mul(u64::from(base.numer))
                .saturating_mul(u64::from(rate))
                / u64::from(base.denom)
        }
        _ => n,
    });
    let mut decoder = Decoder::new(&params)?;
    // The samples that are the recording: an AAC file's priming before
    // them and padding after, or an Opus stream's pre-skip and the end of
    // its last frame, are left out.
    let (start, end) = usize::try_from(track_id)
        .ok()
        .and_then(|track| container::trim(path, track, rate))
        .map(|trim| (trim.skip, trim.skip.saturating_add(trim.keep)))
        .or_else(|| match &decoder {
            Decoder::Opus(opus) => {
                Some((opus.pre_skip, frames.unwrap_or(u64::MAX).max(opus.pre_skip)))
            }
            Decoder::Other(..) => None,
        })
        .unwrap_or((0, u64::MAX));
    let mut resample = To16k::new(rate)?;
    // Frames decoded, and of them frames kept, at the file's rate.
    let (mut decoded_frames, mut read, mut written): (u64, u64, u64) = (0, 0, 0);
    loop {
        if stop() {
            return Err("the import was stopped".into());
        }
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            // A chained stream's next part: what was read is the recording.
            Err(Error::ResetRequired) => break,
            Err(error) => return Err(reason(&error)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        // A damaged packet is skipped, as players do.
        let Some(mono) = decoder.mono(&packet)? else {
            continue;
        };
        let at = decoded_frames;
        decoded_frames += mono.len() as u64;
        let index = |frame: u64| usize::try_from(frame.saturating_sub(at)).unwrap_or(usize::MAX);
        let from = index(start).min(mono.len());
        let to = index(end).min(mono.len());
        let kept = if from < to { &mono[from..to] } else { &[] };
        if !kept.is_empty() {
            read += kept.len() as u64;
            let out = resample.push(kept)?;
            write(&out)?;
            written += out.len() as u64;
        }
        if let Some(frames) = frames.filter(|f| *f > 0) {
            progress(decoded_frames as f32 / frames as f32);
        }
        if decoded_frames >= end {
            break;
        }
    }
    // The resampler holds back its last block: flush it with silence and
    // keep what the input's length gives at 16 kHz.
    let expected = read * u64::from(SAMPLE_RATE) / u64::from(rate);
    for _ in 0..64 {
        if written >= expected {
            break;
        }
        let out = resample.push(&[0.0; 1_024])?;
        let keep = out.len().min((expected - written) as usize);
        write(&out[..keep])?;
        written += keep as u64;
    }
    Ok(written)
}

/// A track's decoder: symphonia's for its codecs, opuscule for Opus.
enum Decoder {
    Other(
        Box<dyn symphonia::core::codecs::Decoder>,
        Option<SampleBuffer<f32>>,
    ),
    /// Boxed: opuscule's decoder holds its state inline, 27 KB.
    Opus(Box<Opus>),
}

impl Decoder {
    fn new(params: &symphonia::core::codecs::CodecParameters) -> Result<Decoder, String> {
        if params.codec == CODEC_TYPE_OPUS {
            return Opus::new(params.extra_data.as_deref().unwrap_or_default())
                .map(|opus| Decoder::Opus(Box::new(opus)));
        }
        let decoder = symphonia::default::get_codecs()
            .make(params, &DecoderOptions::default())
            .map_err(|error| reason(&error))?;
        Ok(Decoder::Other(decoder, None))
    }

    /// `packet`'s sound, every channel mixed down, as Hex's converter
    /// downmixes; `None` for a damaged packet.
    fn mono(
        &mut self,
        packet: &symphonia::core::formats::Packet,
    ) -> Result<Option<Vec<f32>>, String> {
        match self {
            Decoder::Other(decoder, buffer) => {
                let decoded = match decoder.decode(packet) {
                    Ok(decoded) => decoded,
                    Err(Error::DecodeError(_)) => return Ok(None),
                    Err(error) => return Err(reason(&error)),
                };
                let spec = *decoded.spec();
                let channels = spec.channels.count().max(1);
                let samples = buffer
                    .get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, spec));
                if samples.capacity() < decoded.capacity() * channels {
                    *samples = SampleBuffer::new(decoded.capacity() as u64, spec);
                }
                samples.copy_interleaved_ref(decoded);
                Ok(Some(mix(samples.samples(), channels)))
            }
            Decoder::Opus(opus) => opus.mono(&packet.data),
        }
    }
}

/// Interleaved frames of `channels` as one channel, their mean.
fn mix(samples: &[f32], channels: usize) -> Vec<f32> {
    samples
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// An Opus track, decoded at 48 kHz (Rune's `Opus` in
/// `crates/rune/src/video/foreign.rs`, anomalyco/rune@a7f276c3). Unlike
/// Rune's, the pre-skip is left out with the container's trim, in
/// [`decode_one`], so an MP4's edit list is not applied twice.
struct Opus {
    decoder: opuscule::Decoder,
    channels: usize,
    /// Frames at the start that are the encoder's, not the recording's.
    pre_skip: u64,
    /// The header's output gain, as a factor.
    gain: f32,
    /// 120 ms, the longest packet, of every channel.
    buffer: Vec<f32>,
}

impl Opus {
    /// From the `OpusHead` identification header (RFC 7845 §5.1), which
    /// symphonia hands over as the track's extra data.
    fn new(head: &[u8]) -> Result<Opus, String> {
        if head.len() < 19 || &head[..8] != b"OpusHead" {
            return Err("its Opus track has no header".into());
        }
        let channels = usize::from(head[9]);
        let layout = match (head[18], channels) {
            (0 | 1, 1) => opuscule::Channels::Mono,
            (0 | 1, 2) => opuscule::Channels::Stereo,
            _ => {
                return Err(format!(
                    "Opus with {channels} channels is not read (mono and stereo are)"
                ));
            }
        };
        let pre_skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
        let gain_db = f32::from(i16::from_le_bytes([head[16], head[17]])) / 256.0;
        Ok(Opus {
            decoder: opuscule::Decoder::new(opuscule::SampleRate::Hz48000, layout),
            channels,
            pre_skip,
            gain: 10f32.powf(gain_db / 20.0),
            buffer: vec![0.0; 5_760 * channels],
        })
    }

    fn mono(&mut self, packet: &[u8]) -> Result<Option<Vec<f32>>, String> {
        let frames = match self.decoder.decode(Some(packet), &mut self.buffer, false) {
            Ok(frames) => frames,
            Err(opuscule::Error::InvalidPacket) => return Ok(None),
            Err(error) => return Err(format!("Opus: {error}")),
        };
        let mut mono = mix(&self.buffer[..frames * self.channels], self.channels);
        if self.gain != 1.0 {
            for sample in &mut mono {
                *sample *= self.gain;
            }
        }
        Ok(Some(mono))
    }
}

#[cfg(unix)]
fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600)
}

#[cfg(not(unix))]
fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(name: &str, at: Option<i64>) -> Recording {
        Recording {
            path: PathBuf::from(name),
            made: at.map(|seconds| Made {
                at: Timestamp::from_unix(seconds),
                from: MadeFrom::FileCreated,
            }),
        }
    }

    #[test]
    fn recordings_go_earliest_first_then_untimed_by_name_as_finder_sorts() {
        let day = 1_762_160_000;
        let sorted = in_recording_order(vec![
            recording("Part 10.m4a", None),
            recording("late.m4a", Some(day + 60)),
            recording("b.m4a", Some(day)),
            recording("part 2.m4a", None),
            recording("a.m4a", Some(day)),
        ]);
        let names: Vec<String> = sorted.iter().map(Recording::name).collect();
        assert_eq!(
            names,
            ["a.m4a", "b.m4a", "late.m4a", "part 2.m4a", "Part 10.m4a"]
        );
    }

    #[test]
    fn moov_extended_size_overflow_returns_without_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("overflow.mp4");
        // 8-byte ftyp + 16-byte extended-size free box whose 64-bit size wraps at + size to 0.
        let bytes: [u8; 24] = [
            0x00, 0x00, 0x00, 0x08, b'f', b't', b'y', b'p', 0x00, 0x00, 0x00, 0x01, b'f', b'r',
            b'e', b'e', 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xF8,
        ];
        fs::write(&path, bytes).unwrap();
        let recording = Recording::read(&path, &|_| 0);
        assert_ne!(
            recording.made.map(|m| m.from),
            Some(MadeFrom::Metadata),
            "malformed extended-size box must return None from moov() cleanly"
        );
    }

    #[test]
    fn opus_preskip_past_granule_does_not_panic() {
        fn ogg_crc(data: &[u8]) -> u32 {
            let mut crc = 0u32;
            for &b in data {
                crc ^= u32::from(b) << 24;
                for _ in 0..8 {
                    crc = if (crc & 0x8000_0000) != 0 {
                        (crc << 1) ^ 0x04c1_1db7
                    } else {
                        crc << 1
                    };
                }
            }
            crc
        }
        fn ogg_page(flags: u8, granule: u64, seq: u32, payload: &[u8]) -> Vec<u8> {
            let mut page = Vec::new();
            page.extend_from_slice(b"OggS");
            page.push(0);
            page.push(flags);
            page.extend_from_slice(&granule.to_le_bytes());
            page.extend_from_slice(&1u32.to_le_bytes());
            page.extend_from_slice(&seq.to_le_bytes());
            page.extend_from_slice(&0u32.to_le_bytes());
            page.push(1);
            page.push(payload.len() as u8);
            page.extend_from_slice(payload);
            let crc = ogg_crc(&page);
            page[22..26].copy_from_slice(&crc.to_le_bytes());
            page
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short.opus");
        let mut head = Vec::new();
        head.extend_from_slice(b"OpusHead");
        head.extend_from_slice(&[1, 1]);
        head.extend_from_slice(&1000u16.to_le_bytes()); // pre_skip = 1000
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&4u32.to_le_bytes());
        tags.extend_from_slice(b"test");
        tags.extend_from_slice(&0u32.to_le_bytes());
        let mut ogg = Vec::new();
        ogg.extend_from_slice(&ogg_page(0x02, 0, 0, &head));
        ogg.extend_from_slice(&ogg_page(0x00, 0, 1, &tags));
        ogg.extend_from_slice(&ogg_page(0x04, 100, 2, &[0x08, 0x00, 0x00]));
        fs::write(&path, &ogg).unwrap();

        let out = dir.path().join("out.wav");
        let res = decode(&[path], &out, &mut |_| {}, &|| false);
        assert!(
            res.is_err(),
            "zero-kept-sample opus must return Err, not panic"
        );
    }
}
