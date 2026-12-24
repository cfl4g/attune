//! The Sortformer backend with the real models, both checkpoints (Nemotron 3
//! and the four-voice one), on the synthetic meeting the live app test plays
//! (`crates/attune-app/tests/fixtures`): two made-up voices, Ben then Carla
//! then Ben.
//!
//! The models are 199 and 139 MB. Without one, its tests print why and skip,
//! unless `ATTUNE_REQUIRE_MODEL` is set: then they download it first (CI
//! sets it, with the models folder cached). macOS runs them on Metal, the
//! four-voice checkpoint at the low-latency preset; Linux on the CPU, at
//! the high-latency one. Nemotron runs at its low-latency preset on both.
//!
//! `ATTUNE_REQUIRE_MODEL=1 cargo test --locked -p attune-diar --test sortformer`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use attune_asr::catalog;
use attune_core::config::{self, Config, REQUIRE_MODEL, SKIP_METAL_TESTS};
use attune_core::engine::{AudioKind, AudioPacket, Diarizer, SpeakerEvent};
use attune_core::time::StreamTime;
use attune_core::transcript::{SpeakerId, SpeakerSegment};
use attune_diar::{
    Checkpoint, Latency, LiveDiarizer, SAMPLE_RATE, Sortformer, SortformerSettings, SpeakerEngine,
    SpeakerModel, Stable, UNLOAD_AFTER, VoiceSpan,
};
use transcribe_cpp::{
    DiarizeExtension, DiarizeOptions, Nemotron3DiarDiarizeOptions, Nemotron3DiarPreset,
    SortformerDiarizeOptions, SortformerPreset,
};

const FOUR_VOICES: Checkpoint = Checkpoint::FourVoices(Latency::Auto);

/// Who speaks when in the fixture, in seconds: the sentences of
/// `scripts/synthetic-meeting.py --minutes 2 --seed 7` that it holds
/// (its `manifest.tsv`; the fixture is that meeting's first 17.2 s, bit for
/// bit).
const REFERENCE: [(&str, f64, f64); 4] = [
    ("Ben", 0.800, 5.332),
    ("Carla", 6.132, 9.427),
    ("Carla", 9.777, 13.185),
    ("Ben", 13.985, 16.823),
];

/// Where the fixture's stream starts: not zero, as after a pause.
const START: StreamTime = StreamTime::from_millis(2_000);

/// The checkpoint's model file.
fn artifact(checkpoint: Checkpoint) -> catalog::Artifact {
    checkpoint.artifact()
}

/// The settings for the installed model, or `None` (with a message) when it
/// is not there and not required.
fn settings(checkpoint: Checkpoint) -> Option<SortformerSettings> {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    let required = config::flag(REQUIRE_MODEL);
    let artifact = artifact(checkpoint);
    if !required && catalog::installed(&artifact, &directory).is_none() {
        eprintln!(
            "skipped: {} is not in {}; set {REQUIRE_MODEL}=1 to download it",
            artifact.name,
            directory.display()
        );
        return None;
    }
    Some(SortformerSettings {
        models_dir: Some(directory),
        download: required,
        checkpoint,
    })
}

fn meeting() -> Vec<f32> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../attune-app/tests/fixtures/synthetic-meeting.wav");
    attune_asr::read_wav(&path).unwrap()
}

/// The live preset: Nemotron's is low latency; the four-voice checkpoint's
/// is what the device calls for, Metal on macOS, the CPU on Linux.
fn expected_latency(checkpoint: Checkpoint) -> Latency {
    if checkpoint == Checkpoint::Nemotron || cfg!(target_os = "macos") {
        Latency::Low
    } else {
        Latency::High
    }
}

/// Plays `samples` from [`START`] in 10 ms packets through a meeting's
/// diarizer, as the speaker worker does, waiting for the engine after each
/// packet so the result does not depend on the machine's speed. Returns
/// each event with the stream time of the audio heard when it came.
fn play(engine: &SpeakerEngine, samples: &[f32]) -> Vec<(StreamTime, SpeakerEvent)> {
    let mut diarizer = LiveDiarizer::new(engine.clone(), Box::new(Stable::default()));
    diarizer.prepare().unwrap();
    let mut events = Vec::new();
    let mut at = START;
    for piece in samples.chunks(SAMPLE_RATE as usize / 100) {
        let packet = AudioPacket {
            kind: AudioKind::Mixed,
            start: at,
            sample_rate: SAMPLE_RATE,
            samples: Arc::from(piece),
        };
        at = packet.end();
        for event in diarizer.feed(&packet).unwrap() {
            events.push((at, event));
        }
        for event in diarizer.settle().unwrap() {
            events.push((at, event));
        }
    }
    for event in diarizer.flush().unwrap() {
        events.push((at, event));
    }
    events
}

/// The closed segments of a run, in order.
fn closed(events: &[(StreamTime, SpeakerEvent)]) -> Vec<SpeakerSegment> {
    events
        .iter()
        .flat_map(|(_, event)| match event {
            SpeakerEvent::Segments { closed, .. } => closed.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn seconds(time: StreamTime) -> f64 {
    time.as_secs_f64() - START.as_secs_f64()
}

/// How long `speaker` is labelled in `[from, to)` seconds of the fixture.
fn labelled(segments: &[SpeakerSegment], speaker: SpeakerId, from: f64, to: f64) -> f64 {
    segments
        .iter()
        .filter(|segment| segment.speaker == speaker)
        .map(|segment| (seconds(segment.end).min(to) - seconds(segment.start).max(from)).max(0.0))
        .sum()
}

/// For each reference sentence, the speaker labelled longest over it and
/// the share of the sentence it covers.
fn majority(segments: &[SpeakerSegment]) -> Vec<(SpeakerId, f64)> {
    REFERENCE
        .iter()
        .map(|(_, from, to)| {
            (0..8)
                .map(|id| {
                    let speaker = SpeakerId(id);
                    (
                        speaker,
                        labelled(segments, speaker, *from, *to) / (to - from),
                    )
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap()
        })
        .collect()
}

#[test]
fn sortformer_picks_its_live_preset_by_device() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!("skipping sortformer_picks_its_live_preset_by_device: {SKIP_METAL_TESTS} is set");
        return;
    }
    live_preset(FOUR_VOICES);
}

#[test]
fn nemotron_runs_live_at_low_latency() {
    live_preset(Checkpoint::Nemotron);
}

fn live_preset(checkpoint: Checkpoint) {
    let Some(settings) = settings(checkpoint) else {
        return;
    };
    let mut model = Sortformer::new(settings);
    assert_eq!(model.live_latency(), None);
    model.prepare().unwrap();
    assert_eq!(model.live_latency(), Some(expected_latency(checkpoint)));
}

#[test]
fn sortformer_keeps_open_speech_between_model_steps() {
    open_speech_stays(FOUR_VOICES);
}

#[test]
fn nemotron_keeps_open_speech_between_model_steps() {
    open_speech_stays(Checkpoint::Nemotron);
}

/// A voice still speaking stays open from one packet to the next: the
/// backend steps the model on batches of packets, and a packet that only
/// adds to the batch must not withdraw the open segment. A withdrawn one
/// left the words heard meanwhile to the previous speaker.
fn open_speech_stays(checkpoint: Checkpoint) {
    let Some(settings) = settings(checkpoint) else {
        return;
    };
    let engine = SpeakerEngine::spawn(Box::new(Sortformer::new(settings)), UNLOAD_AFTER).unwrap();
    let events = play(&engine, &meeting());
    let opened = events
        .iter()
        .filter(
            |(_, event)| matches!(event, SpeakerEvent::Segments { open, .. } if !open.is_empty()),
        )
        .count();
    assert!(opened > 0, "the fixture's voices were heard speaking");
    let withdrawn: Vec<f64> = events
        .iter()
        .filter(|(_, event)| {
            matches!(event, SpeakerEvent::Segments { closed, open } if closed.is_empty() && open.is_empty())
        })
        .map(|(at, _)| seconds(*at))
        .collect();
    assert!(
        withdrawn.is_empty(),
        "open speech withdrawn without closing {} times, first at {:?} s",
        withdrawn.len(),
        withdrawn.first()
    );
}

#[test]
fn sortformer_tells_the_two_voices_apart_live_and_never_relabels() {
    if config::flag(SKIP_METAL_TESTS) {
        eprintln!(
            "skipping sortformer_tells_the_two_voices_apart_live_and_never_relabels: {SKIP_METAL_TESTS} is set"
        );
        return;
    }
    two_voices_live(FOUR_VOICES);
}

#[test]
fn nemotron_tells_the_two_voices_apart_live_and_never_relabels() {
    two_voices_live(Checkpoint::Nemotron);
}

fn two_voices_live(checkpoint: Checkpoint) {
    let Some(settings) = settings(checkpoint) else {
        return;
    };
    let engine = SpeakerEngine::spawn(Box::new(Sortformer::new(settings)), UNLOAD_AFTER).unwrap();
    let samples = meeting();
    let events = play(&engine, &samples);
    let segments = closed(&events);

    // Ben is one speaker, Carla another, each over at least 90 % of what
    // they say. Stable numbers voices as they first speak: Ben is Speaker 1.
    let found = majority(&segments);
    let (ben, carla) = (SpeakerId(0), SpeakerId(1));
    let speakers: Vec<SpeakerId> = found.iter().map(|(speaker, _)| *speaker).collect();
    assert_eq!(speakers, [ben, carla, carla, ben], "{found:?}");
    for ((name, from, to), (_, share)) in REFERENCE.iter().zip(&found) {
        assert!(*share >= 0.9, "{name} {from}-{to} s is {share:.2} labelled");
    }
    // Nobody else is heard: every labelled stretch is one of the two.
    assert!(
        segments
            .iter()
            .all(|s| s.speaker == ben || s.speaker == carla),
        "{segments:?}"
    );

    // The first label shows soon after speech starts: a chunk and its
    // look-ahead (low latency 0.48 + 0.56 s, Nemotron's 0.72 + 0.32 s, high
    // 9.92 + 0.08 s), plus the 160 ms FFI batching window and 160 ms onset gate.
    let first = events
        .iter()
        .find(|(_, event)| matches!(event, SpeakerEvent::Segments { closed, open } if !closed.is_empty() || !open.is_empty()))
        .map(|(at, _)| seconds(*at))
        .unwrap();
    let delay = first - REFERENCE[0].1;
    let bound = match expected_latency(checkpoint) {
        Latency::Low => 1.25,
        _ => 10.25,
    };
    assert!(
        delay <= bound,
        "first label {delay:.2} s after speech, over {bound} s"
    );

    // A closed segment is never contradicted: closed segments never
    // overlap another closed segment of the same speaker.
    for (i, a) in segments.iter().enumerate() {
        for b in &segments[i + 1..] {
            assert!(
                a.speaker != b.speaker || a.end <= b.start || b.end <= a.start,
                "{a:?} and {b:?} overlap"
            );
        }
    }
}

#[test]
fn sortformer_final_pass_hears_the_same_two_voices() {
    final_pass(FOUR_VOICES);
}

#[test]
fn nemotron_final_pass_hears_the_same_two_voices() {
    final_pass(Checkpoint::Nemotron);
}

fn final_pass(checkpoint: Checkpoint) {
    let Some(settings) = settings(checkpoint) else {
        return;
    };
    let mut model = Sortformer::new(settings);
    model.prepare().unwrap();
    // While a live stream is open, as when a meeting starts during another
    // meeting's final pass.
    model.begin(StreamTime::ZERO).unwrap();
    model.feed(&meeting()[..SAMPLE_RATE as usize * 3]).unwrap();
    let spans: Vec<VoiceSpan> = model.diarize(&meeting()).unwrap();
    model.finish().unwrap();

    let voice_over = |from: f64, to: f64| {
        spans
            .iter()
            .max_by(|a, b| {
                let shared = |s: &VoiceSpan| {
                    (s.end.as_secs_f64().min(to) - s.start.as_secs_f64().max(from)).max(0.0)
                };
                shared(a).total_cmp(&shared(b))
            })
            .unwrap()
            .voice
    };
    let voices: Vec<_> = REFERENCE
        .iter()
        .map(|(_, from, to)| voice_over(*from, *to))
        .collect();
    assert_eq!(voices[0], voices[3], "{spans:?}");
    assert_eq!(voices[1], voices[2], "{spans:?}");
    assert_ne!(voices[0], voices[1], "{spans:?}");
    assert!(model.diarize(&[]).unwrap().is_empty());
}

/// The vendored transcribe.cpp patches: the push-audio stream decides the
/// frames a whole-recording run does, fed in the speaker worker's pieces.
#[test]
fn transcribe_cpp_stream_decides_what_a_whole_run_does() {
    stream_matches_run(
        FOUR_VOICES,
        &[
            DiarizeOptions {
                family: Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions {
                    preset: Some(SortformerPreset::LowLatency),
                })),
            },
            DiarizeOptions {
                family: Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions {
                    preset: Some(SortformerPreset::HighLatency),
                })),
            },
        ],
        80.0,
    );
}

#[test]
fn transcribe_cpp_nemotron_stream_decides_what_a_whole_run_does() {
    stream_matches_run(
        Checkpoint::Nemotron,
        &[
            DiarizeOptions {
                family: Some(DiarizeExtension::Nemotron3Diar(
                    Nemotron3DiarDiarizeOptions {
                        preset: Some(Nemotron3DiarPreset::LowLatency),
                    },
                )),
            },
            DiarizeOptions {
                family: Some(DiarizeExtension::Nemotron3Diar(
                    Nemotron3DiarDiarizeOptions {
                        preset: Some(Nemotron3DiarPreset::VeryHighLatency),
                    },
                )),
            },
        ],
        10.0,
    );
}

fn stream_matches_run(checkpoint: Checkpoint, presets: &[DiarizeOptions], frame_ms: f64) {
    use transcribe_cpp::Model;
    let Some(settings) = settings(checkpoint) else {
        return;
    };
    let directory = settings.models_dir.unwrap();
    let path = catalog::ensure(&artifact(checkpoint), &directory).unwrap();
    transcribe_cpp::disable_logging();
    let model = Model::load(&path).unwrap();
    let samples = meeting();
    let frame = frame_ms as i64;
    for options in presets {
        let mut session = model.diarize_session().unwrap();
        let mut run: Vec<_> = session
            .run(&samples, options)
            .unwrap()
            .iter()
            .map(|s| (s.speaker_id, s.t0_ms, s.t1_ms))
            .collect();
        run.sort();

        let mut stream = session.into_stream(options).unwrap();
        let mut all_probs = Vec::new();
        let mut n_speakers = 0usize;
        let mut seen_frame_ms = 0.0f64;
        for piece in samples.chunks(160) {
            let delta = stream.feed_probs(piece).unwrap();
            if !delta.is_empty() {
                seen_frame_ms = delta.frame_ms;
                n_speakers = delta.n_speakers;
                all_probs.extend_from_slice(&delta.probs);
            }
        }
        let tail = stream.flush_probs().unwrap();
        if !tail.is_empty() {
            seen_frame_ms = tail.frame_ms;
            n_speakers = tail.n_speakers;
            all_probs.extend_from_slice(&tail.probs);
        }
        assert_eq!(seen_frame_ms, frame_ms);
        let total_frames = all_probs.len() / n_speakers;
        let mut from_frames = Vec::new();
        for speaker in 0..n_speakers {
            let mut start = None;
            for t in 0..=total_frames {
                let on = t < total_frames && all_probs[t * n_speakers + speaker] > 0.5;
                match (on, start) {
                    (true, None) => start = Some(t),
                    (false, Some(from)) => {
                        from_frames.push((
                            speaker as i32 + 1,
                            from as i64 * frame,
                            t as i64 * frame,
                        ));
                        start = None;
                    }
                    _ => {}
                }
            }
        }
        from_frames.sort();
        assert!(!run.is_empty());
        assert_eq!(from_frames, run, "{options:?}");
    }
}

/// Nemotron rejects Sortformer's extension (it has its own extension family
/// with no high-latency preset).
#[test]
fn transcribe_cpp_nemotron_refuses_a_preset_it_has_no_geometry_for() {
    use transcribe_cpp::Model;
    let Some(settings) = settings(Checkpoint::Nemotron) else {
        return;
    };
    let path = catalog::ensure(&catalog::NEMOTRON_DIAR, &settings.models_dir.unwrap()).unwrap();
    transcribe_cpp::disable_logging();
    let model = Model::load(&path).unwrap();
    let options = DiarizeOptions {
        family: Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions {
            preset: Some(SortformerPreset::HighLatency),
        })),
    };
    let mut session = model.diarize_session().unwrap();
    assert!(session.run(&meeting(), &options).is_err());
    assert!(session.stream(&options).is_err());
}
