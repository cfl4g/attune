//! Recordings made elsewhere, decoded and joined into one 16 kHz recording.
//! The fixtures are synthetic: speech made with macOS `say`, as AAC in an
//! M4A file (22.05 kHz stereo) and in a MOV video (48 kHz stereo, after a
//! video track), and as Opus (24 kb/s mono) in Ogg, WebM and MP4 files
//! (`spoken.*`: "Opus recordings import as well.", 96,645 samples at
//! 48 kHz, encoded with ffmpeg's libopus); the WAVs are made here.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::{Path, PathBuf};

use attune_audio::import::{self, MadeFrom, Recording};
use attune_core::date::Timestamp;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn wav(path: &Path, rate: u32, channels: u16, samples: impl Iterator<Item = f32>) {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for sample in samples {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
}

/// The decoded file's format and samples.
fn read(path: &Path) -> (hound::WavSpec, Vec<f32>) {
    let mut reader = hound::WavReader::open(path).unwrap();
    let spec = reader.spec();
    let samples = reader.samples::<f32>().map(Result::unwrap).collect();
    (spec, samples)
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

fn decode(paths: &[PathBuf], out: &Path) -> Result<f64, String> {
    import::decode(paths, out, &mut |_| {}, &|| false).map(|t| t.as_secs_f64())
}

#[test]
fn decode_joins_recordings_in_order_as_one_16_khz_mono_recording() {
    let dir = tempfile::tempdir().unwrap();
    // One second of a tone at 48 kHz in two channels (one silent, so the
    // mix halves it), then half a second of a steady level at 16 kHz.
    let tone = dir.path().join("tone.wav");
    wav(
        &tone,
        48_000,
        2,
        (0..48_000).flat_map(|n| {
            let s = (2.0 * std::f32::consts::PI * 440.0 * n as f32 / 48_000.0).sin();
            [s, 0.0]
        }),
    );
    let level = dir.path().join("level.wav");
    wav(&level, 16_000, 1, std::iter::repeat_n(0.25, 8_000));
    let out = dir.path().join("joined.wav");
    let mut shares = Vec::new();
    let length = import::decode(
        &[tone, level],
        &out,
        &mut |share| shares.push(share),
        &|| false,
    )
    .unwrap();

    let (spec, samples) = read(&out);
    assert_eq!(
        (
            spec.channels,
            spec.sample_rate,
            spec.sample_format,
            spec.bits_per_sample
        ),
        (1, 16_000, hound::SampleFormat::Float, 32)
    );
    // 16,000 samples from the first, 8,000 from the second: no gap, no loss.
    assert_eq!(samples.len(), 24_000);
    assert_eq!(length.as_secs_f64(), 1.5);
    // The tone, mixed to mono at half its level, then the level as it was.
    let first = rms(&samples[1_000..15_000]);
    assert!((first - 0.5 / 2f32.sqrt()).abs() < 0.02, "rms {first}");
    assert!(samples[16_000..].iter().all(|s| *s == 0.25));
    assert!(shares.windows(2).all(|w| w[0] <= w[1]), "{shares:?}");
    assert_eq!(shares.last(), Some(&1.0));
}

#[test]
fn decode_reads_the_sound_of_an_m4a_and_of_a_video_without_the_aacs_priming_and_padding() {
    let dir = tempfile::tempdir().unwrap();
    // The AAC encoder adds silence before (priming) and after (padding) the
    // recording; the container says which samples are the recording. The
    // M4A's `iTunSMPB` says 2,112 priming samples, then 48,092 at 22.05 kHz
    // (51,200 decoded); the MOV's edit list says 1,024 into the track, then
    // 139,477 at 48 kHz (140,501 decoded). At 16 kHz that is 34,896 and
    // 46,492 samples; untrimmed, 37,151 and 46,833.
    for (name, expected) in [("first.m4a", 34_896), ("second.mov", 46_492)] {
        let out = dir.path().join(format!("{name}.wav"));
        decode(&[fixture(name)], &out).unwrap();
        let (spec, samples) = read(&out);
        assert_eq!((spec.channels, spec.sample_rate), (1, 16_000));
        assert_eq!(samples.len(), expected, "{name}");
        assert!(rms(&samples) > 0.01, "{name} is silent");
    }
}

#[test]
fn decode_reads_opus_in_ogg_webm_and_mp4_without_its_pre_skip() {
    let dir = tempfile::tempdir().unwrap();
    // 96,645 samples at 48 kHz are 32,215 at 16 kHz. The encoder adds 312
    // samples before them (the pre-skip) and fills the last 20 ms frame.
    // Ogg's last granule position and the MP4's edit list say where the
    // recording ends; WebM does not, so its last frame stays whole.
    for (name, shortest, longest) in [
        ("spoken.opus", 32_215, 32_215),
        ("spoken-opus.mp4", 32_215, 32_215),
        ("spoken.webm", 32_215, 32_215 + 320),
    ] {
        let out = dir.path().join(format!("{name}.wav"));
        let seconds = decode(&[fixture(name)], &out).unwrap();
        let (spec, samples) = read(&out);
        assert_eq!((spec.channels, spec.sample_rate), (1, 16_000));
        assert!(
            (shortest..=longest).contains(&samples.len()),
            "{name}: {} samples",
            samples.len()
        );
        // The length it returns, to the microsecond stream time keeps.
        assert!((seconds - samples.len() as f64 / 16_000.0).abs() < 1e-6);
        assert!(rms(&samples) > 0.01, "{name} is silent");
    }
}

#[test]
fn decode_says_which_file_it_could_not_read_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes.m4a");
    fs::write(&notes, "not audio").unwrap();
    let out = dir.path().join("out.wav");
    let error = decode(&[fixture("first.m4a"), notes], &out).unwrap_err();
    assert!(error.starts_with("could not read notes.m4a: "), "{error}");
    assert!(!out.exists());
}

#[test]
fn decode_stops_when_asked_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.wav");
    let error = import::decode(&[fixture("first.m4a")], &out, &mut |_| {}, &|| true).unwrap_err();
    assert!(error.ends_with("the import was stopped"), "{error}");
    assert!(!out.exists());
}

/// A WAV whose RIFF INFO says when it was created (`ICRD`), as recorders
/// write it.
fn wav_created(path: &Path, created: &str) {
    let mut info = b"INFO".to_vec();
    let mut value = created.as_bytes().to_vec();
    value.push(0);
    if value.len() % 2 == 1 {
        value.push(0);
    }
    info.extend_from_slice(b"ICRD");
    info.extend_from_slice(&(value.len() as u32).to_le_bytes());
    info.extend_from_slice(&value);
    let mut list = b"LIST".to_vec();
    list.extend_from_slice(&(info.len() as u32).to_le_bytes());
    list.extend_from_slice(&info);
    wav_with(path, &list);
}

/// A WAV with a Broadcast Wave `bext` chunk saying it was originated on
/// `date` at `time`, as a field recorder writes it (local time, no zone).
fn wav_originated(path: &Path, date: &str, time: &str) {
    let mut bext = vec![0u8; 602];
    bext[..14].copy_from_slice(b"Synthetic tone");
    bext[320..330].copy_from_slice(date.as_bytes());
    bext[330..338].copy_from_slice(time.as_bytes());
    let mut chunk = b"bext".to_vec();
    chunk.extend_from_slice(&(bext.len() as u32).to_le_bytes());
    chunk.extend_from_slice(&bext);
    wav_with(path, &chunk);
}

/// A tenth of a second of 16-bit silence at 16 kHz, with `chunks` (whole
/// RIFF chunks) between its format and its data.
fn wav_with(path: &Path, chunks: &[u8]) {
    let samples: Vec<u8> = std::iter::repeat_n(0i16, 1_600)
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut body = b"WAVE".to_vec();
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel, 16 kHz, 32,000 bytes a second, 2-byte frames, 16 bits.
    for (value, width) in [(1u32, 2), (1, 2), (16_000, 4), (32_000, 4), (2, 2), (16, 2)] {
        body.extend_from_slice(&value.to_le_bytes()[..width]);
    }
    body.extend_from_slice(chunks);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    body.extend_from_slice(&samples);
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    fs::write(path, file).unwrap();
}

/// Copenhagen in winter: an hour ahead of UTC.
fn one_hour_ahead(_: Timestamp) -> i64 {
    3_600
}

fn made(path: &Path) -> Option<(MadeFrom, Timestamp)> {
    Recording::read(path, &one_hour_ahead)
        .made
        .map(|made| (made.from, made.at))
}

fn utc(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

#[test]
fn recording_time_is_the_tags_date_with_its_zone() {
    let dir = tempfile::tempdir().unwrap();
    let tagged = dir.path().join("tagged.wav");
    wav_created(&tagged, "2026-11-03T09:40:00Z");
    assert_eq!(
        made(&tagged),
        Some((MadeFrom::Metadata, utc("2026-11-03T09:40:00Z")))
    );
}

#[test]
fn recording_time_without_a_zone_is_local_time() {
    let dir = tempfile::tempdir().unwrap();
    // Each as recorders write it, at 09:40 local: 08:40 UTC an hour ahead.
    for (index, written) in [
        "2026-11-03 09:40:00",
        "2026:11:03 09.40.00",
        "2026-11-03T09:40",
    ]
    .into_iter()
    .enumerate()
    {
        let tagged = dir.path().join(format!("local-{index}.wav"));
        wav_created(&tagged, written);
        assert_eq!(
            made(&tagged),
            Some((MadeFrom::Metadata, utc("2026-11-03T08:40:00Z"))),
            "{written}"
        );
    }
}

#[test]
fn recording_time_is_a_broadcast_waves_origination_in_local_time() {
    let dir = tempfile::tempdir().unwrap();
    let originated = dir.path().join("originated.wav");
    wav_originated(&originated, "2026-11-03", "09:40:00");
    assert_eq!(
        made(&originated),
        Some((MadeFrom::Metadata, utc("2026-11-03T08:40:00Z")))
    );
}

#[test]
fn recording_time_is_a_quicktime_movies_creation_time() {
    // The M4A's `mvhd` says it was made 3,877,160,673 s after 1904-01-01:
    // 2026-11-10 13:04:33 UTC. It has no date tag.
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("first.m4a");
    fs::copy(fixture("first.m4a"), &copy).unwrap();
    assert_eq!(
        made(&copy),
        Some((MadeFrom::Metadata, utc("2026-11-10T13:04:33Z")))
    );
}

/// `first.m4a` with a `©day` tag of `day`: the tag goes at the end of its
/// `ilst`, in the `free` box after the `moov`, so the audio stays where its
/// chunk offsets say.
fn m4a_dated(path: &Path, day: &str) {
    let mut bytes = fs::read(fixture("first.m4a")).unwrap();
    let mut data = b"data".to_vec();
    data.extend_from_slice(&1u32.to_be_bytes());
    data.extend_from_slice(&0u32.to_be_bytes());
    data.extend_from_slice(day.as_bytes());
    let mut tag = Vec::new();
    tag.extend_from_slice(&(8 + 4 + data.len() as u32).to_be_bytes());
    tag.extend_from_slice(b"\xa9day");
    tag.extend_from_slice(&(4 + data.len() as u32).to_be_bytes());
    tag.extend_from_slice(&data);
    // Each box's size field: the four bytes before its type.
    let at = |bytes: &[u8], kind: &[u8]| bytes.windows(4).position(|w| w == kind).unwrap() - 4;
    let grow = |bytes: &mut Vec<u8>, at: usize, by: i64| {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let size = u32::try_from(i64::from(size) + by).unwrap();
        bytes[at..at + 4].copy_from_slice(&size.to_be_bytes());
    };
    let added = tag.len() as i64;
    for kind in [&b"moov"[..], b"udta", b"meta", b"ilst"] {
        let at = at(&bytes, kind);
        grow(&mut bytes, at, added);
    }
    let free = at(&bytes, b"free");
    grow(&mut bytes, free, -added);
    bytes.drain(free + 8..free + 8 + tag.len());
    bytes.splice(free..free, tag);
    fs::write(path, bytes).unwrap();
}

#[test]
fn recording_time_is_a_quicktime_date_tag_before_the_movies_creation_time() {
    let dir = tempfile::tempdir().unwrap();
    let dated = dir.path().join("dated.m4a");
    m4a_dated(&dated, "2026-11-03T09:40:00Z");
    assert_eq!(
        made(&dated),
        Some((MadeFrom::Metadata, utc("2026-11-03T09:40:00Z")))
    );
    // The tag left the audio as it was.
    let out = dir.path().join("dated.wav");
    decode(&[dated], &out).unwrap();
    assert_eq!(read(&out).1.len(), 34_896);
}

#[test]
fn recording_time_is_when_the_file_was_created_without_a_date_with_a_time_of_day() {
    let dir = tempfile::tempdir().unwrap();
    // A date alone orders nothing within a day: the file's own date is used.
    let day_only = dir.path().join("day-only.wav");
    wav_created(&day_only, "2026-11-03");
    let made = made(&day_only);
    if cfg!(target_os = "macos") {
        assert_eq!(made.map(|m| m.0), Some(MadeFrom::FileCreated));
    } else {
        assert_ne!(made.map(|m| m.0), Some(MadeFrom::Metadata));
    }
}
