//! The speaker worker through its public interface: the engine thread with
//! a scripted model, a meeting's `LiveDiarizer`, the final pass, and the
//! one-voice backend through a session.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_core::clock::{Clock, SystemClock};
use attune_core::engine::{
    AudioKind, AudioPacket, Diarizer, EngineError, EngineEvent, SpeakerEvent, SpeechEvent,
};
use attune_core::finish::FinalDiarizer;
use attune_core::session::Session;
use attune_core::time::StreamTime;
use attune_core::transcript::{SpeakerId, SpeakerSegment, Word};
use attune_diar::{
    Checkpoint, LabelPolicy, LiveDiarizer, OneVoice, SpeakerEngine, SpeakerEngines,
    SpeakerFinalPass, SpeakerModel, Stable, StreamUpdate, UNLOAD_AFTER, Voice, VoiceSpan,
};

const WAIT: Duration = Duration::from_secs(10);

fn at(seconds: f64) -> StreamTime {
    StreamTime::from_secs_f64(seconds)
}

fn span(voice: u32, start: f64, end: f64) -> VoiceSpan {
    VoiceSpan {
        voice: Voice(voice),
        start: at(start),
        end: at(end),
    }
}

fn segment(speaker: u32, start: f64, end: f64) -> SpeakerSegment {
    SpeakerSegment {
        speaker: SpeakerId(speaker),
        start: at(start),
        end: at(end),
    }
}

/// 10 ms of 16 kHz audio starting `index` packets in.
fn packet(index: u64) -> AudioPacket {
    AudioPacket {
        kind: AudioKind::Mixed,
        start: StreamTime::from_millis(index * 10),
        sample_rate: 16_000,
        samples: Arc::from(vec![0.1; 160]),
    }
}

/// A model that writes what it is asked to a shared log and answers from a
/// script. Its `feed` can be held on a gate to stand for a slow model step.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, entry: String) {
        self.0.lock().unwrap().push(entry);
    }

    fn entries(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.entries()
            .iter()
            .filter(|e| e.starts_with(prefix))
            .count()
    }
}

struct Scripted {
    log: Log,
    /// Each feed waits for one message here, when set.
    gate: Option<Receiver<()>>,
    /// Reported in turn by successive feeds; empty updates after.
    updates: Vec<StreamUpdate>,
    /// What `diarize` reports.
    offline: Vec<VoiceSpan>,
    fail_feed_at: Option<usize>,
    fed: usize,
}

impl Scripted {
    fn new(log: &Log) -> Self {
        Scripted {
            log: log.clone(),
            gate: None,
            updates: Vec::new(),
            offline: Vec::new(),
            fail_feed_at: None,
            fed: 0,
        }
    }
}

impl SpeakerModel for Scripted {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.log.push("prepare".into());
        Ok(())
    }

    fn unload(&mut self) {
        self.log.push("unload".into());
    }

    fn begin(&mut self, start: StreamTime) -> Result<(), EngineError> {
        self.log.push(format!("begin {start}"));
        Ok(())
    }

    fn feed(&mut self, samples: &[f32]) -> Result<StreamUpdate, EngineError> {
        if let Some(gate) = &self.gate {
            gate.recv().ok();
        }
        self.log.push(format!("feed {}", samples.len()));
        self.fed += 1;
        if Some(self.fed) == self.fail_feed_at {
            return Err(EngineError("the model failed".into()));
        }
        Ok(if self.updates.is_empty() {
            StreamUpdate::default()
        } else {
            self.updates.remove(0)
        })
    }

    fn finish(&mut self) -> Result<StreamUpdate, EngineError> {
        self.log.push("finish".into());
        Ok(StreamUpdate {
            closed: vec![span(4, 9.0, 9.5)],
            open: vec![],
        })
    }

    fn diarize(&mut self, samples: &[f32]) -> Result<Vec<VoiceSpan>, EngineError> {
        self.log.push(format!("diarize {}", samples.len()));
        Ok(self.offline.clone())
    }
}

fn engine(model: Scripted) -> SpeakerEngine {
    SpeakerEngine::spawn(Box::new(model), UNLOAD_AFTER).unwrap()
}

fn diarizer(engine: &SpeakerEngine, policy: Box<dyn LabelPolicy>) -> LiveDiarizer {
    LiveDiarizer::new(engine.clone(), policy)
}

/// Waits until `done` holds, polling: for effects on the engine thread.
fn eventually(done: impl Fn() -> bool) {
    let deadline = SystemClock.now() + WAIT;
    while !done() {
        assert!(SystemClock.now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn prepare_loads_the_model_before_the_first_audio_and_only_once() {
    let log = Log::default();
    let engine = engine(Scripted::new(&log));
    assert!(!engine.is_loaded(), "nothing loads at spawn");
    let mut diarizer = diarizer(&engine, Box::new(Stable::default()));
    diarizer.prepare().unwrap();
    assert!(engine.is_loaded());
    assert_eq!(log.entries(), ["prepare"]);

    for index in 0..3 {
        diarizer.feed(&packet(index)).unwrap();
    }
    diarizer.flush().unwrap();
    // The next meeting finds the model warm.
    let mut next = diarizer_for_next(&engine);
    next.prepare().unwrap();
    assert_eq!(log.count("prepare"), 1, "{:?}", log.entries());
    assert_eq!(log.count("begin"), 1);
    assert_eq!(log.count("feed"), 3);
}

fn diarizer_for_next(engine: &SpeakerEngine) -> LiveDiarizer {
    diarizer(engine, Box::new(Stable::default()))
}

#[test]
fn feed_never_waits_for_a_slow_model_and_flush_gets_every_decision() {
    // The model is stuck in its first step. Ten seconds of audio still go
    // in at once, so the speaker worker's packet queue never fills.
    let log = Log::default();
    let (open, gate) = mpsc::channel();
    let mut model = Scripted::new(&log);
    model.gate = Some(gate);
    model.updates = vec![StreamUpdate {
        closed: vec![span(3, 0.0, 1.0)],
        open: vec![],
    }];
    let engine = engine(model);
    let mut diarizer = diarizer(&engine, Box::new(Stable::default()));
    diarizer.prepare().unwrap();
    let started = SystemClock.now();
    for index in 0..1_000 {
        assert!(diarizer.feed(&packet(index)).unwrap().is_empty());
    }
    assert!(
        SystemClock.now() - started < Duration::from_secs(2),
        "feeding waited for the model"
    );
    assert_eq!(log.count("feed"), 0, "the model has not finished a step");

    for _ in 0..1_000 {
        open.send(()).unwrap();
    }
    let events = diarizer.flush().unwrap();
    assert_eq!(
        events,
        [
            SpeakerEvent::Segments {
                closed: vec![segment(0, 0.0, 1.0)],
                open: vec![],
            },
            SpeakerEvent::Segments {
                closed: vec![segment(1, 9.0, 9.5)],
                open: vec![],
            },
        ]
    );
    assert_eq!(log.count("feed"), 1_000);
}

#[test]
fn live_audio_goes_before_an_offline_run_sent_earlier() {
    let log = Log::default();
    let (open, gate) = mpsc::channel();
    let mut model = Scripted::new(&log);
    model.gate = Some(gate);
    let engine = engine(model);
    let mut diarizer = diarizer(&engine, Box::new(Stable::default()));
    diarizer.prepare().unwrap();

    // The model is busy with the first packet when an offline run arrives,
    // then two more packets.
    diarizer.feed(&packet(0)).unwrap();
    eventually(|| log.count("begin") == 1);
    let offline = {
        let engine = engine.clone();
        std::thread::spawn(move || engine.diarize(vec![0.0; 32_000]))
    };
    // Time for the offline run to reach the engine's queue first.
    std::thread::sleep(Duration::from_millis(50));
    diarizer.feed(&packet(1)).unwrap();
    diarizer.feed(&packet(2)).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    for _ in 0..3 {
        open.send(()).unwrap();
    }
    offline.join().unwrap().unwrap();
    assert_eq!(
        log.entries(),
        [
            "prepare",
            "begin 0:00",
            "feed 160",
            "feed 160",
            "feed 160",
            "diarize 32000"
        ]
    );
}

#[test]
fn audio_the_worker_missed_reaches_the_model_as_silence() {
    let log = Log::default();
    let engine = engine(Scripted::new(&log));
    let mut diarizer = diarizer(&engine, Box::new(Stable::default()));
    diarizer.prepare().unwrap();
    diarizer.feed(&packet(0)).unwrap();
    // Packets 1 to 4 were missed.
    diarizer.feed(&packet(5)).unwrap();
    diarizer.settle().unwrap();
    assert_eq!(
        log.entries(),
        ["prepare", "begin 0:00", "feed 160", "feed 640", "feed 160"]
    );
}

#[test]
fn a_model_failure_fails_the_meetings_diarizer() {
    let log = Log::default();
    let mut model = Scripted::new(&log);
    model.fail_feed_at = Some(2);
    let engine = engine(model);
    let mut diarizer = diarizer(&engine, Box::new(Stable::default()));
    diarizer.prepare().unwrap();
    diarizer.feed(&packet(0)).unwrap();
    // The engine runs on another thread, so packet 1's failure may arrive
    // during `feed` itself or when `settle` waits for it.
    let result = diarizer.feed(&packet(1)).and_then(|_| diarizer.settle());
    assert_eq!(result.unwrap_err(), EngineError("the model failed".into()));
}

#[test]
fn the_engine_frees_an_idle_model_and_loads_it_again_when_asked() {
    let log = Log::default();
    let engine =
        SpeakerEngine::spawn(Box::new(Scripted::new(&log)), Duration::from_millis(50)).unwrap();
    engine.prepare().unwrap();
    eventually(|| !engine.is_loaded());
    engine.prepare().unwrap();
    assert!(engine.is_loaded());
    assert_eq!(log.entries(), ["prepare", "unload", "prepare"]);
}

#[test]
fn shutting_the_engine_down_frees_the_model() {
    let log = Log::default();
    let engine = engine(Scripted::new(&log));
    engine.prepare().unwrap();
    let other = engine.clone();
    engine.shut_down();
    assert_eq!(log.entries(), ["prepare", "unload"]);
    assert!(other.prepare().is_err(), "every handle fails afterwards");
}

fn write_wav(path: &std::path::Path, seconds: f64) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for _ in 0..(seconds * 16_000.0) as usize {
        writer.write_sample(0.0_f32).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn the_final_pass_reads_the_recording_and_keeps_live_ids_on_voices() {
    let log = Log::default();
    let model_log = log.clone();
    // The offline run numbers the two people the other way round, and hears
    // a third the live stream missed.
    let engines = engines_of(move || Scripted {
        offline: vec![span(1, 0.0, 5.0), span(0, 5.0, 10.0), span(2, 10.0, 12.0)],
        ..Scripted::new(&model_log)
    });
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_wav(&audio, 12.0);
    let live = [segment(0, 0.0, 5.0), segment(1, 5.0, 12.0)];
    let speakers = SpeakerFinalPass::new(engines)
        .diarize(&audio, None, &live, &mut || true)
        .unwrap();
    assert_eq!(
        speakers,
        [
            segment(0, 0.0, 5.0),
            segment(1, 5.0, 10.0),
            segment(2, 10.0, 12.0)
        ]
    );
    assert!(log.entries().contains(&"diarize 192000".to_string()));
}

#[test]
fn the_final_pass_keeps_the_live_speakers_when_it_hears_one_voice_where_live_heard_two() {
    // Nemotron 3 at its offline preset heard a synthetic meeting of four
    // macOS voices as one voice, where its live run had heard two people.
    let log = Log::default();
    let model_log = log.clone();
    let engines = engines_of(move || Scripted {
        offline: vec![span(0, 0.0, 6.0), span(0, 6.5, 12.0)],
        ..Scripted::new(&model_log)
    });
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_wav(&audio, 12.0);
    let live = [segment(0, 0.0, 6.0), segment(1, 6.5, 12.0)];
    let speakers = SpeakerFinalPass::new(engines)
        .diarize(&audio, Some("nemotron"), &live, &mut || true)
        .unwrap();
    assert_eq!(
        speakers,
        [],
        "an empty result keeps the live speakers; one voice would put every word on Speaker 1"
    );
    assert_eq!(log.count("diarize"), 1, "the model ran");
}

#[test]
fn the_final_pass_keeps_a_calls_live_speakers() {
    let log = Log::default();
    let model_log = log.clone();
    let engines = engines_of(move || Scripted::new(&model_log));
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_wav(&audio, 4.0);
    let you = SpeakerSegment {
        speaker: SpeakerId::YOU,
        ..segment(0, 0.0, 2.0)
    };
    let live = [you, segment(0, 2.0, 4.0)];
    let speakers = SpeakerFinalPass::new(engines)
        .diarize(&audio, Some("nemotron"), &live, &mut || true)
        .unwrap();
    assert!(
        speakers.is_empty(),
        "an empty result keeps the live speakers"
    );
    assert_eq!(log.count("diarize"), 0, "the model never ran");
}

#[test]
fn the_final_pass_stops_without_running_when_told_to() {
    let log = Log::default();
    let model_log = log.clone();
    let engines = engines_of(move || Scripted::new(&model_log));
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_wav(&audio, 1.0);
    assert!(
        SpeakerFinalPass::new(engines)
            .diarize(&audio, None, &[], &mut || false)
            .is_err()
    );
    assert_eq!(log.count("diarize"), 0);
}

#[test]
fn the_final_pass_runs_the_speaker_model_the_meeting_names() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Log::default();
    let (asking, model_log) = (asked.clone(), log.clone());
    let engines = SpeakerEngines::new(
        move |checkpoint| {
            asking.lock().unwrap().push(checkpoint);
            Box::new(Scripted::new(&model_log)) as Box<dyn SpeakerModel>
        },
        UNLOAD_AFTER,
    );
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("audio.wav");
    write_wav(&audio, 1.0);
    let mut pass = SpeakerFinalPass::new(engines.clone());
    let live = [segment(0, 0.0, 1.0)];
    // Pick a named checkpoint other than this platform's Automatic so the test
    // exercises loading two distinct engines on both macOS and Linux.
    let other = Checkpoint::CHOICES
        .into_iter()
        .find(|c| *c != Checkpoint::automatic())
        .unwrap();
    pass.diarize(&audio, Some(other.id()), &live, &mut || true)
        .unwrap();
    pass.diarize(&audio, Some(other.id()), &live, &mut || true)
        .unwrap();
    // A name this build does not have, and none at all: Automatic.
    pass.diarize(&audio, Some("pyannote"), &live, &mut || true)
        .unwrap();
    pass.diarize(&audio, None, &live, &mut || true).unwrap();
    assert_eq!(
        *asked.lock().unwrap(),
        [other, Checkpoint::automatic()],
        "one engine per model, started on first use"
    );
    assert_eq!(log.count("diarize"), 4);
    engines.shut_down();
}

/// Engines whose every model `make` builds.
fn engines_of(make: impl Fn() -> Scripted + Send + Sync + 'static) -> SpeakerEngines {
    SpeakerEngines::new(move |_| Box::new(make()), UNLOAD_AFTER)
}

/// `seconds` of 10 ms packets through a one-voice diarizer, then a flush.
fn one_voice(seconds: f64) -> Vec<SpeakerEvent> {
    let engine = SpeakerEngine::spawn(Box::new(OneVoice::default()), UNLOAD_AFTER).unwrap();
    let mut diarizer = diarizer(&engine, Box::new(Stable::default()));
    diarizer.prepare().unwrap();
    let mut events = Vec::new();
    for index in 0..(seconds * 100.0).round() as u64 {
        events.extend(diarizer.feed(&packet(index)).unwrap());
    }
    events.extend(diarizer.flush().unwrap());
    events
}

#[test]
fn one_voice_covers_the_audio_a_second_at_a_time_and_the_rest_at_flush() {
    let segments: Vec<SpeakerSegment> = one_voice(2.5)
        .into_iter()
        .flat_map(|event| match event {
            SpeakerEvent::Segments { closed, open } => {
                assert!(open.is_empty());
                closed
            }
            other => panic!("one voice sent {other:?}"),
        })
        .collect();
    assert_eq!(
        segments,
        [
            segment(0, 0.0, 1.0),
            segment(0, 1.0, 2.0),
            segment(0, 2.0, 2.5)
        ]
    );
    assert!(one_voice(0.0).is_empty(), "no audio, no speaker");
}

#[test]
fn one_voice_labels_every_word_of_a_meeting_speaker_one() {
    let word = |text: &str, start: f64, end: f64| Word::new(text, at(start), at(end));
    let mut session = Session::recording();
    let events: Vec<EngineEvent> = [
        SpeechEvent::Final(vec![word("Hello", 0.3, 0.6), word("there.", 0.65, 0.9)]),
        SpeechEvent::Final(vec![word("Next", 4.2, 4.5), word("point.", 4.55, 5.0)]),
    ]
    .into_iter()
    .map(EngineEvent::Speech)
    .chain(one_voice(6.0).into_iter().map(EngineEvent::Speaker))
    .collect();
    session.replay(&events);
    session.finish();
    let rows: Vec<String> = session
        .snapshot()
        .passages
        .iter()
        .map(|p| p.speaker.map_or("none".into(), |s| s.to_string()))
        .collect();
    assert_eq!(rows, ["Speaker 1", "Speaker 1"]);
}
