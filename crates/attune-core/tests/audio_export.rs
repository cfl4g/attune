//! Export Audio: a package's recording (the audio writer's 16 kHz float
//! WAV, a channel per track) mixed to one listenable file. Synthetic
//! tones only; the M4A tests read the file back with macOS's own decoder.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use attune_core::audio_export::{AudioExportError, AudioFormat, export_audio};

const RATE: usize = 16_000;
const AFCONVERT: &str = "/usr/bin/afconvert";

/// A 440 Hz tone at `level`, `seconds` long; silence at level 0.
fn tone(level: f32, seconds: usize) -> Vec<f32> {
    (0..RATE * seconds)
        .map(|i| level * (TAU * 440.0 * i as f32 / RATE as f32).sin())
        .collect()
}

/// A recording as the audio writer makes it: 16 kHz float, a channel per
/// track (the microphone's first).
fn recording(path: &Path, tracks: &[Vec<f32>]) {
    let spec = hound::WavSpec {
        channels: tracks.len() as u16,
        sample_rate: RATE as u32,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wav = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..tracks[0].len() {
        for track in tracks {
            wav.write_sample(track[i]).unwrap();
        }
    }
    wav.finalize().unwrap();
}

/// A 16-bit WAV's spec and samples, as floats.
fn read(path: &Path) -> (hound::WavSpec, Vec<f32>) {
    let mut wav = hound::WavReader::open(path).unwrap();
    let spec = wav.spec();
    let samples = wav
        .samples::<i16>()
        .map(|s| f32::from(s.unwrap()) / 32_767.0)
        .collect();
    (spec, samples)
}

fn export(from: &Path, to: &Path) -> (Result<(), AudioExportError>, Vec<f32>) {
    let mut heard = Vec::new();
    let result = export_audio(from, to, &AtomicBool::new(false), &mut |share| {
        heard.push(share)
    });
    (result, heard)
}

/// What a folder holds, hidden files too, by name.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn has_encoder() -> bool {
    if Path::new(AFCONVERT).is_file() {
        return true;
    }
    eprintln!("skipped: no {AFCONVERT} (macOS only)");
    false
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, s| peak.max(s.abs()))
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// One 16-bit step, and the rounding the export adds.
const STEP: f32 = 1.0 / 32_767.0;

#[test]
fn audio_export_sums_a_calls_two_tracks_keeping_each_sides_level_without_clipping() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("audio.wav");
    // A second of the microphone alone, one of the other side alone, then
    // both at once, loudly: their sum would reach 1.6.
    let microphone = [tone(0.4, 1), tone(0.0, 1), tone(0.8, 1)].concat();
    let system = [tone(0.0, 1), tone(0.4, 1), tone(0.8, 1)].concat();
    recording(&from, &[microphone.clone(), system.clone()]);
    let to = dir.path().join("Planning 2026-11-02.wav");

    let (result, heard) = export(&from, &to);
    result.unwrap();

    let (spec, mixed) = read(&to);
    assert_eq!(
        (spec.channels, spec.sample_rate, spec.bits_per_sample),
        (1, 16_000, 16),
        "one 16 kHz 16-bit track"
    );
    assert_eq!(mixed.len(), 3 * RATE, "every frame kept");
    let sums: Vec<f32> = microphone.iter().zip(&system).map(|(a, b)| a + b).collect();
    // Each side heard alone keeps its level: summed, not averaged.
    for (i, (out, sum)) in mixed.iter().zip(&sums).enumerate().take(2 * RATE) {
        assert!((out - sum).abs() <= STEP, "sample {i}: {out} for {sum}");
    }
    // Where both talk at once: below the knee unchanged, above it louder
    // input stays louder, and nothing reaches full scale.
    let overlap = &mixed[2 * RATE..];
    assert!(peak(overlap) < 1.0, "peak {}", peak(overlap));
    assert!(peak(overlap) > peak(&mixed[..RATE]), "louder stays louder");
    let mut by_input: Vec<(f32, f32)> = sums[2 * RATE..]
        .iter()
        .copied()
        .zip(overlap.iter().copied())
        .collect();
    by_input.sort_by(|a, b| a.0.total_cmp(&b.0));
    for pair in by_input.windows(2) {
        assert!(
            pair[1].1 >= pair[0].1,
            "a louder input came out quieter: {pair:?}"
        );
    }
    for (sum, out) in &by_input {
        if sum.abs() <= 0.5 {
            assert!((out - sum).abs() <= STEP, "{out} for {sum} under the knee");
        }
    }

    assert!(heard.windows(2).all(|w| w[1] >= w[0]), "{heard:?}");
    assert_eq!(heard.last(), Some(&1.0));
    assert_eq!(
        listing(dir.path()),
        ["Planning 2026-11-02.wav", "audio.wav"],
        "nothing staged is left"
    );
}

#[test]
fn audio_export_of_a_one_track_meeting_keeps_it_as_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("audio.wav");
    let room = [tone(0.3, 1), tone(0.0, 1), tone(-0.45, 1)].concat();
    recording(&from, std::slice::from_ref(&room));
    let to = dir.path().join("Room.WAV");

    export(&from, &to).0.unwrap();

    let (spec, out) = read(&to);
    assert_eq!((spec.channels, spec.sample_rate), (1, 16_000));
    assert_eq!(out.len(), room.len());
    for (i, (out, sample)) in out.iter().zip(&room).enumerate() {
        assert!(
            (out - sample).abs() <= STEP,
            "sample {i}: {out} for {sample}"
        );
    }
}

#[test]
fn audio_export_cancelled_leaves_no_file_and_an_existing_one_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("audio.wav");
    recording(&from, &[tone(0.4, 5), tone(0.2, 5)]);

    // Cancel in the mix: a new file is never made.
    let to = dir.path().join("New.wav");
    let cancel = AtomicBool::new(false);
    let result = export_audio(&from, &to, &cancel, &mut |_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert_eq!(result, Err(AudioExportError::Cancelled));
    assert_eq!(listing(dir.path()), ["audio.wav"]);

    // Replacing a file: Cancel keeps the old one.
    let kept = dir.path().join("Kept.wav");
    fs::write(&kept, "the earlier export").unwrap();
    let cancel = AtomicBool::new(false);
    let result = export_audio(&from, &kept, &cancel, &mut |_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert_eq!(result, Err(AudioExportError::Cancelled));
    assert_eq!(fs::read_to_string(&kept).unwrap(), "the earlier export");
    assert_eq!(listing(dir.path()), ["Kept.wav", "audio.wav"]);
}

#[test]
fn audio_export_cancelled_while_encoding_m4a_stops_the_encoder_and_leaves_nothing() {
    if !has_encoder() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("audio.wav");
    recording(&from, &[tone(0.4, 600), tone(0.2, 600)]);
    let to = dir.path().join("Call.m4a");
    let cancel = AtomicBool::new(false);
    let mut encoding = false;
    // Past half the mix is done and the encoder runs.
    let result = export_audio(&from, &to, &cancel, &mut |share| {
        if share > 0.5 {
            encoding = true;
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(encoding, "the encoder ran before Cancel");
    assert_eq!(result, Err(AudioExportError::Cancelled));
    assert_eq!(listing(dir.path()), ["audio.wav"]);
}

#[test]
fn audio_export_to_m4a_is_aac_the_system_decodes_at_16_khz_with_every_frame() {
    if !has_encoder() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("audio.wav");
    let microphone = [tone(0.4, 2), tone(0.0, 2)].concat();
    let system = [tone(0.0, 2), tone(0.4, 2)].concat();
    recording(&from, &[microphone, system]);
    let to = dir.path().join("Call.m4a");

    let (result, heard) = export(&from, &to);
    result.unwrap();
    assert!(heard.windows(2).all(|w| w[1] >= w[0]), "{heard:?}");
    assert_eq!(heard.last(), Some(&1.0));
    assert_eq!(listing(dir.path()), ["Call.m4a", "audio.wav"]);

    let info = Command::new("/usr/bin/afinfo").arg(&to).output().unwrap();
    let info = String::from_utf8_lossy(&info.stdout);
    assert!(info.contains("1 ch,  16000 Hz, aac"), "{info}");

    let back: PathBuf = dir.path().join("back.wav");
    let decoded = Command::new(AFCONVERT)
        .args(["-f", "WAVE", "-d", "LEI16"])
        .arg(&to)
        .arg(&back)
        .status()
        .unwrap();
    assert!(decoded.success());
    let (spec, samples) = read(&back);
    assert_eq!((spec.channels, spec.sample_rate), (1, 16_000));
    assert_eq!(samples.len(), 4 * RATE, "every frame kept");
    // Each side at its level: a 0.4 tone is 0.283 RMS.
    for (side, half) in samples.chunks(2 * RATE).enumerate() {
        let level = rms(&half[RATE / 4..]);
        assert!((level - 0.283).abs() < 0.02, "side {side}: RMS {level}");
    }
}

#[test]
fn audio_export_names_its_format_by_the_files_extension() {
    assert_eq!(AudioFormat::of(Path::new("a/b.m4a")), Ok(AudioFormat::M4a));
    assert_eq!(AudioFormat::of(Path::new("b.WAV")), Ok(AudioFormat::Wav));
    let error = AudioFormat::of(Path::new("b.mp3")).unwrap_err();
    assert!(error.contains("name the file .m4a or .wav"), "{error}");

    // A file of another name is refused before anything is read or made.
    let dir = tempfile::tempdir().unwrap();
    let (result, _) = export(&dir.path().join("missing.wav"), &dir.path().join("x.mp3"));
    assert!(matches!(result, Err(AudioExportError::Failed(_))));
    assert!(listing(dir.path()).is_empty());
}
