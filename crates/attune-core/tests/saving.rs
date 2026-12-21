//! A session that saves: the package at Stop, the final pass promoted over
//! the live transcript after Saved, yielding to live work, recovery of an
//! interrupted meeting at launch, and failures. Fake engines and a fake
//! offline transcriber; `attune-asr`'s model tests run the real final pass.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_core::clock::{self, Clock, ManualClock, SystemClock};
use attune_core::correction::TranscriptEdit;
use attune_core::date::Timestamp;
use attune_core::engine::{AudioKind, EngineError, parse_events};
use attune_core::fake::{FakeAudioSource, Pace, Scripted};
use attune_core::finish::{Again, FinalDiarizer, FinalPass, FinalTranscriber, Finisher, Progress};
use attune_core::language::Language;
use attune_core::meeting::SavedMeeting;
use attune_core::session::{
    self, Command, EngineFactory, Engines, Phase, Recognizers, Recording, Saving, SessionHandle,
    SessionSnapshot,
};
use attune_core::store::{MeetingEngines, MeetingStore, SpeakerEdit, Stage};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, SpeakerId, SpeakerSegment, TurnId, Word};

const WAIT: Duration = Duration::from_secs(10);

/// One speaker, a live transcript of two words with a misheard first word.
const SCRIPT: &str = r#"
{"at": 0.2, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 0.0, "end": 3.0}]}}}
{"at": 1.0, "speech": {"final": [{"text": "Helo", "start": 0.1, "end": 0.4}, {"text": "there", "start": 0.5, "end": 0.9}]}}
"#;

fn word(text: &str, start_ms: u64, end_ms: u64) -> Word {
    Word::new(
        text,
        StreamTime::from_millis(start_ms),
        StreamTime::from_millis(end_ms),
    )
}

/// What the final pass hears in the fake recording.
fn final_words() -> Vec<Word> {
    vec![word("Hello", 100, 420), word("there.", 480, 900)]
}

/// What the fake final pass answers.
#[derive(Clone)]
enum Reply {
    Words(Vec<Word>),
    /// One word: the recording's contents, so each meeting's differs.
    WhatTheFileSays,
    /// The first words while the recording has one part
    /// ([`continuing_engines`]), the second once it has two.
    Parts(Vec<Word>, Vec<Word>),
    Fail(String),
}

/// Stands in for Parakeet v3: says which file it was given, waits for
/// priority like the real one, says it is halfway, then answers.
struct FakeFinalPass {
    reply: Reply,
    /// The recording and the language of each run.
    asked: Sender<(PathBuf, Language, Terms)>,
    /// The engine each run was told to use.
    named: Sender<Option<String>>,
    ran: Sender<()>,
    /// Whether it holds a "model": loaded by a run, freed when idle.
    loaded: Arc<Mutex<bool>>,
}

impl FinalTranscriber for FakeFinalPass {
    fn transcribe(
        &mut self,
        audio: &Path,
        language: Language,
        engine: Option<&str>,
        terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Word>, EngineError> {
        self.asked
            .send((audio.to_path_buf(), language, terms.clone()))
            .ok();
        self.named.send(engine.map(str::to_owned)).ok();
        if !proceed(0.0) {
            return Err(EngineError("stopped".into()));
        }
        *self.loaded.lock().unwrap() = true;
        if !proceed(0.5) {
            return Err(EngineError("stopped".into()));
        }
        self.ran.send(()).ok();
        match &self.reply {
            Reply::Words(words) => Ok(words.clone()),
            Reply::WhatTheFileSays => Ok(vec![word(&fs::read_to_string(audio).unwrap(), 100, 900)]),
            Reply::Parts(one, two) => {
                let parts = fs::read_to_string(audio).unwrap().matches("part ").count();
                Ok(if parts < 2 { one.clone() } else { two.clone() })
            }
            Reply::Fail(reason) => Err(EngineError(reason.clone())),
        }
    }

    fn idle(&mut self) {
        *self.loaded.lock().unwrap() = false;
    }
}

fn segment(speaker: u32, start_ms: u64, end_ms: u64) -> SpeakerSegment {
    SpeakerSegment {
        speaker: SpeakerId(speaker),
        start: StreamTime::from_millis(start_ms),
        end: StreamTime::from_millis(end_ms),
    }
}

/// Stands in for the speaker engine's final pass: reports what it was
/// given, then answers.
struct FakeDiarizer {
    reply: Result<Vec<SpeakerSegment>, String>,
    given: Sender<(PathBuf, Vec<SpeakerSegment>)>,
    /// The engine each run was told to use.
    named: Sender<Option<String>>,
}

impl FinalDiarizer for FakeDiarizer {
    fn diarize(
        &mut self,
        audio: &Path,
        engine: Option<&str>,
        live: &[SpeakerSegment],
        proceed: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<SpeakerSegment>, EngineError> {
        self.given.send((audio.to_path_buf(), live.to_vec())).ok();
        self.named.send(engine.map(str::to_owned)).ok();
        if !proceed() {
            return Err(EngineError("stopped".into()));
        }
        self.reply.clone().map_err(EngineError)
    }
}

struct Rig {
    store: MeetingStore,
    finisher: Finisher,
    asked: Receiver<(PathBuf, Language, Terms)>,
    ran: Receiver<()>,
    loaded: Arc<Mutex<bool>>,
    /// What the final diarizer was given, when there is one.
    diarized: Receiver<(PathBuf, Vec<SpeakerSegment>)>,
    /// The engines the transcriber and the diarizer were told to use.
    named: Receiver<Option<String>>,
    named_speakers: Receiver<Option<String>>,
    _dir: tempfile::TempDir,
}

fn rig(reply: Reply) -> Rig {
    rig_with_speakers(reply, None)
}

/// A rig whose final pass also diarizes, answering `speakers`.
fn rig_with_speakers(reply: Reply, speakers: Option<Result<Vec<SpeakerSegment>, String>>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let (asked, asked_rx) = mpsc::channel();
    let (ran, ran_rx) = mpsc::channel();
    let (given, diarized) = mpsc::channel();
    let (named, named_rx) = mpsc::channel();
    let (named_speakers, named_speakers_rx) = mpsc::channel();
    let loaded = Arc::new(Mutex::new(false));
    let pass = FinalPass {
        words: Box::new(FakeFinalPass {
            reply,
            asked,
            named,
            ran,
            loaded: loaded.clone(),
        }),
        speakers: speakers.map(|reply| {
            Box::new(FakeDiarizer {
                reply,
                given,
                named: named_speakers,
            }) as Box<dyn FinalDiarizer>
        }),
    };
    let finisher = Finisher::spawn(store.clone(), pass, clock::system()).unwrap();
    Rig {
        store,
        finisher,
        asked: asked_rx,
        ran: ran_rx,
        loaded,
        diarized,
        named: named_rx,
        named_speakers: named_speakers_rx,
        _dir: dir,
    }
}

/// Fake engines that record "audio" into the package, as the audio writer
/// does with `MeetingStore::audio_path`: `meeting-1`, `meeting-2`, ...
fn engines(store: &MeetingStore) -> EngineFactory {
    engines_playing(store, SCRIPT)
}

/// As [`engines`], playing `script`.
fn engines_playing(store: &MeetingStore, script: &str) -> EngineFactory {
    let events = parse_events(script).unwrap();
    let store = store.clone();
    let mut count = 0;
    Box::new(move |meeting, _language, _recording| {
        count += 1;
        fs::write(store.audio_path(meeting), format!("meeting-{count}")).unwrap();
        Ok(Engines {
            audio: Box::new(FakeAudioSource::new(Pace::Burst, clock::system())),
            speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
            speaker: Box::new(Scripted::speaker(&events)),
            terms: Default::default(),
            title: String::new(),
            location: String::new(),
            context: String::new(),
            project: None,
            made_with: None,
        })
    })
}

/// Two voices heard on the system audio, recorded without a microphone.
const OTHER_APPS: &str = r#"
{"at": 0.2, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 0.0, "end": 1.0}, {"speaker": 1, "start": 1.0, "end": 2.0}]}}}
{"at": 2.0, "speech": {"final": [{"text": "Hello", "start": 0.1, "end": 0.4}, {"text": "there", "start": 0.5, "end": 0.9}, {"text": "Hi", "start": 1.2, "end": 1.5}]}}
"#;

fn saving(rig: &Rig, finisher: bool) -> Saving {
    Saving {
        store: rig.store.clone(),
        finisher: finisher.then(|| rig.finisher.clone()),
        clock: Arc::new(ManualClock::new()),
    }
}

fn wait_for(
    handle: &SessionHandle,
    done: impl Fn(&SessionSnapshot) -> bool,
) -> Arc<SessionSnapshot> {
    let (woke, wakes) = mpsc::channel();
    handle.publisher().subscribe(move || {
        woke.send(()).ok();
    });
    loop {
        let latest = handle.publisher().latest();
        if done(&latest) {
            return latest;
        }
        if wakes.recv_timeout(WAIT).is_err() {
            panic!("timed out; last {:?}", handle.publisher().latest().phase);
        }
    }
}

/// Records one meeting through to Saved and returns its ID.
fn record_one(handle: &SessionHandle) -> MeetingId {
    handle.send(Command::Start).unwrap();
    // Recording: not the previous meeting's snapshot, still the latest
    // until the session takes the Start.
    let live = wait_for(handle, |s| {
        s.phase == Phase::Recording && s.passages.iter().any(|p| p.text() == "Helo there")
    });
    handle.send(Command::Stop).unwrap();
    wait_for(handle, |s| s.phase == Phase::Saved);
    live.meeting.unwrap()
}

#[test]
fn session_saves_the_live_transcript_at_stop() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, false))).unwrap();
    let id = record_one(&handle);
    let saved = handle.publisher().latest();

    let document = rig.store.read(id).unwrap().expect("a saved package");
    assert_eq!(document.stage, Stage::Live);
    assert_eq!(document.revision, 2, "created at Start, saved at Stop");
    let words: Vec<&str> = document
        .turns
        .iter()
        .flat_map(|t| t.words.iter().map(|w| w.text.as_str()))
        .collect();
    assert_eq!(words, ["Helo", "there"]);
    assert_eq!(document.turns[0].id, saved.passages[0].turns[0]);
    assert_eq!(document.turns[0].speaker, Some(SpeakerId(0)));
    assert_eq!(document.speakers.segments.len(), 1);
    assert!(
        rig.store.audio_path(id).is_file(),
        "the recording is beside it"
    );
}

#[test]
fn session_records_and_continues_the_system_audio_alone_with_every_voice_its_speakers() {
    // No microphone: the one track is the system audio, its recognizer
    // hears it while the meeting records, the speaker engine tells its
    // voices apart, and nobody is "You"; continued the same way, the new
    // capture's voices come after the saved ones.
    let rig = rig(Reply::Words(final_words()));
    let store = rig.store.clone();
    let factory: EngineFactory = Box::new(move |meeting, _language, recording| {
        let script = match recording {
            Recording::New => OTHER_APPS,
            Recording::Continued => MORE,
        };
        let audio = store.audio_path(meeting);
        let before = fs::read_to_string(&audio).unwrap_or_default();
        fs::write(&audio, before + "part ").unwrap();
        let events = parse_events(script).unwrap();
        Ok(Engines {
            audio: Box::new(
                FakeAudioSource::new(Pace::Burst, clock::system()).track(AudioKind::System),
            ),
            speech: Recognizers::System(Box::new(Scripted::speech(&events))),
            speaker: Box::new(Scripted::speaker(&events)),
            terms: Default::default(),
            title: String::new(),
            location: String::new(),
            context: String::new(),
            project: None,
            made_with: None,
        })
    });
    let handle = session::spawn(factory, Some(saving(&rig, false))).unwrap();
    let rows = |snapshot: &SessionSnapshot| -> Vec<(String, Option<SpeakerId>)> {
        snapshot
            .passages
            .iter()
            .map(|p| (p.text(), p.speaker))
            .collect()
    };
    handle.send(Command::Start).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording
            && s.passages.len() == 2
            && s.passages.iter().all(|p| p.speaker.is_some())
    });
    assert_eq!(
        rows(&live),
        [
            ("Hello there".to_string(), Some(SpeakerId(0))),
            ("Hi".to_string(), Some(SpeakerId(1))),
        ],
        "both voices, live"
    );
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    let id = live.meeting.unwrap();
    make_final(&rig.store, id);

    handle.send(Command::Continue(id)).unwrap();
    let continued = wait_for(&handle, |s| {
        s.phase == Phase::Recording
            && s.passages
                .iter()
                .any(|p| p.text() == "More words" && p.speaker.is_some())
    });
    assert_eq!(
        rows(&continued),
        [
            ("Hello there".to_string(), Some(SpeakerId(0))),
            ("Hi".to_string(), Some(SpeakerId(1))),
            ("More words".to_string(), Some(SpeakerId(2))),
        ],
        "the saved words first; the new capture's voice is a new speaker"
    );
    let ids: std::collections::HashSet<_> = continued.passages.iter().map(|p| p.id).collect();
    assert_eq!(ids.len(), 3, "no passage ID twice");
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);

    let document = rig.store.read(id).unwrap().unwrap();
    let turns: Vec<(String, Option<SpeakerId>)> = document
        .turns
        .iter()
        .map(|t| {
            let words: Vec<&str> = t.words.iter().map(|w| w.text.as_str()).collect();
            (words.join(" "), t.speaker)
        })
        .collect();
    assert_eq!(
        turns,
        [
            ("Hello there".to_string(), Some(SpeakerId(0))),
            ("Hi".to_string(), Some(SpeakerId(1))),
            ("More words".to_string(), Some(SpeakerId(2))),
        ]
    );
    assert!(
        document
            .speakers
            .segments
            .iter()
            .all(|s| s.speaker != SpeakerId::YOU),
        "nobody is You: {:?}",
        document.speakers.segments
    );
}

#[test]
fn final_pass_replaces_the_live_transcript_on_disk_and_on_screen() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    let live_turn = handle.publisher().latest().passages[0].turns[0];

    let promoted = wait_for(&handle, |s| {
        s.passages
            .first()
            .is_some_and(|p| p.text() == "Hello there.")
    });
    assert_eq!(promoted.phase, Phase::Saved);
    assert_eq!(promoted.meeting, Some(id));
    assert_eq!(
        promoted.passages[0].turns[0], live_turn,
        "the corrected turn keeps its ID"
    );
    assert_eq!(
        rig.asked.recv_timeout(WAIT).unwrap(),
        (
            rig.store.audio_path(id),
            Language::English,
            Terms::default()
        ),
        "the final pass read the meeting's own recording"
    );

    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(document.stage, Stage::Final);
    assert_eq!(document.revision, 3);
    assert_eq!(document.turns[0].id, live_turn);
    assert_eq!(document.turns[0].words[0].text, "Hello");
    assert_eq!(document.turns[0].speaker, Some(SpeakerId(0)));
}

#[test]
fn final_pass_replaces_the_live_speakers_with_the_final_diarizers() {
    // Live, one voice spoke both words; the final pass hears a second voice
    // say "there.".
    let rig = rig_with_speakers(
        Reply::Words(final_words()),
        Some(Ok(vec![segment(0, 0, 450), segment(1, 450, 3_000)])),
    );
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    let live_turn = handle.publisher().latest().passages[0].turns[0];

    let promoted = wait_for(&handle, |s| s.passages.len() == 2);
    let rows: Vec<_> = promoted
        .passages
        .iter()
        .map(|p| (p.speaker, p.text()))
        .collect();
    assert_eq!(
        rows,
        [
            (Some(SpeakerId(0)), "Hello".to_string()),
            (Some(SpeakerId(1)), "there.".to_string())
        ]
    );
    assert_eq!(promoted.passages[0].turns[0], live_turn);
    let (audio, live) = rig.diarized.recv_timeout(WAIT).unwrap();
    assert_eq!(audio, rig.store.audio_path(id));
    assert_eq!(
        live,
        [segment(0, 0, 3_000)],
        "it was given the live speakers"
    );

    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(document.stage, Stage::Final);
    let speakers: Vec<_> = document.turns.iter().map(|t| t.speaker).collect();
    assert_eq!(speakers, [Some(SpeakerId(0)), Some(SpeakerId(1))]);
}

#[test]
fn final_pass_keeps_the_live_speakers_when_the_diarizer_hears_nobody() {
    let rig = rig_with_speakers(Reply::Words(final_words()), Some(Ok(Vec::new())));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    let promoted = wait_for(&handle, |s| {
        s.passages
            .first()
            .is_some_and(|p| p.text() == "Hello there.")
    });
    assert_eq!(promoted.passages[0].speaker, Some(SpeakerId(0)));
    assert_eq!(rig.store.read(id).unwrap().unwrap().stage, Stage::Final);
}

#[test]
fn final_pass_fails_when_the_diarizer_fails_and_keeps_the_live_transcript() {
    let rig = rig_with_speakers(
        Reply::Words(final_words()),
        Some(Err("the speaker model could not load".into())),
    );
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    rig.diarized.recv_timeout(WAIT).unwrap();
    let deadline = SystemClock.now() + WAIT;
    while rig.store.read(id).unwrap().unwrap().stage == Stage::Live {
        assert!(SystemClock.now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(
        document.stage,
        Stage::Failed {
            reason: "the speaker model could not load".into()
        }
    );
    assert_eq!(document.turns[0].words[0].text, "Helo");
}

#[test]
fn final_pass_of_an_earlier_meeting_never_shows_on_a_later_one() {
    let rig = rig(Reply::WhatTheFileSays);
    // Both meetings' final passes wait until both are saved.
    let hold = rig.finisher.priority().live();
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let first = record_one(&handle);
    let second = record_one(&handle);
    let shown = Arc::new(Mutex::new(Vec::new()));
    let (publisher, seen) = (handle.publisher().clone(), shown.clone());
    handle.publisher().subscribe(move || {
        let latest = publisher.latest();
        let texts: Vec<String> = latest.passages.iter().map(|p| p.text()).collect();
        seen.lock().unwrap().push((latest.meeting, texts));
    });
    drop(hold);

    // The first meeting's final pass runs first, then the second's.
    let promoted = wait_for(&handle, |s| {
        s.passages.first().is_some_and(|p| p.text() == "meeting-2")
    });
    assert_eq!(promoted.meeting, Some(second));
    let first_saved = rig.store.read(first).unwrap().unwrap();
    assert_eq!(first_saved.stage, Stage::Final);
    assert_eq!(first_saved.turns[0].words[0].text, "meeting-1");
    let shown = shown.lock().unwrap();
    assert!(
        shown
            .iter()
            .all(|(_, texts)| !texts.contains(&"meeting-1".to_string())),
        "the first meeting's transcript was shown on the second: {shown:?}"
    );
}

#[test]
fn final_pass_waits_while_live_work_has_priority() {
    let rig = rig(Reply::Words(final_words()));
    let id = MeetingId::new();
    let claim = rig
        .store
        .create(id, Timestamp::from_unix(0), Language::English)
        .unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.stage = Stage::Live;
    claim.save(&mut document, Timestamp::from_unix(1)).unwrap();
    fs::write(rig.store.audio_path(id), b"RIFF synthetic").unwrap();
    drop(claim);

    let live = rig.finisher.priority().live();
    let (done, outcome) = mpsc::channel();
    rig.finisher.finish(id, move |result| {
        done.send(result).ok();
    });
    // The finisher holds back before even asking for the audio.
    assert!(
        rig.asked.recv_timeout(Duration::from_millis(300)).is_err(),
        "the final pass started while a meeting was live"
    );
    drop(live);
    assert!(rig.ran.recv_timeout(WAIT).is_ok());
    let promoted = outcome.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(promoted.turns[0].final_text(), "Hello there.");
}

#[test]
fn session_holds_live_priority_from_start_until_saved() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    handle.send(Command::Start).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Recording);
    assert!(rig.finisher.priority().is_live());
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    assert!(!rig.finisher.priority().is_live());
}

#[test]
fn finisher_recovers_an_interrupted_meeting_from_its_audio() {
    let rig = rig(Reply::Words(final_words()));
    let created = Timestamp::parse("2026-11-08T09:30:00Z").unwrap();
    // A recording that was cut off: its package says Recording, nobody
    // holds it, and its audio is on disk.
    let interrupted = MeetingId::new();
    drop(
        rig.store
            .create(interrupted, created, Language::English)
            .unwrap(),
    );
    fs::write(rig.store.audio_path(interrupted), b"RIFF synthetic").unwrap();
    // A crash before even the first document: audio alone.
    let audio_only = MeetingId::new();
    fs::create_dir_all(rig.store.folder(audio_only)).unwrap();
    fs::write(rig.store.audio_path(audio_only), b"RIFF synthetic").unwrap();

    let saved = Arc::new(Mutex::new(Vec::new()));
    let seen = saved.clone();
    rig.finisher
        .on_saved(move |id| seen.lock().unwrap().push(id));
    let mut queued = rig.finisher.recover();
    queued.sort_by_key(|id| id.0);
    let mut expected = vec![interrupted, audio_only];
    expected.sort_by_key(|id| id.0);
    assert_eq!(queued, expected);

    for id in [interrupted, audio_only] {
        let deadline = SystemClock.now() + WAIT;
        while rig
            .store
            .read(id)
            .unwrap()
            .is_none_or(|d| d.stage != Stage::Final)
        {
            assert!(SystemClock.now() < deadline, "{id:?} never finished");
            std::thread::sleep(Duration::from_millis(10));
        }
        let document = rig.store.read(id).unwrap().unwrap();
        let text: Vec<String> = document
            .transcript()
            .turns
            .iter()
            .map(|t| t.final_text())
            .collect();
        assert_eq!(text, ["Hello there."]);
        assert_eq!(document.turns[0].id, TurnId(1));
        assert_eq!(document.turns[0].speaker, None, "no speakers were saved");
    }
    assert_eq!(
        rig.store.read(interrupted).unwrap().unwrap().created_at,
        created
    );
    assert!(saved.lock().unwrap().contains(&interrupted));
    assert!(
        rig.store.unfinished().is_empty(),
        "nothing is left to recover"
    );
}

#[test]
fn transcribe_again_runs_a_final_meetings_pass_again_in_another_language_and_model() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    // Its first final pass, in English with the Automatic model.
    assert_eq!(rig.asked.recv_timeout(WAIT).unwrap().1, Language::English);
    assert_eq!(rig.named.recv_timeout(WAIT).unwrap(), None);
    assert!(wait_until(
        || rig.store.read(id).unwrap().unwrap().stage == Stage::Final
    ));

    let (done, outcome) = mpsc::channel();
    rig.finisher.transcribe_again(
        id,
        Again {
            language: Language::Danish,
            final_speech: Some("whisper-large-v3-turbo".into()),
        },
        move |result| {
            done.send(result.is_ok()).ok();
        },
    );
    assert_eq!(
        rig.asked.recv_timeout(WAIT).unwrap(),
        (rig.store.audio_path(id), Language::Danish, Terms::default()),
        "the whole recording, in the new language"
    );
    assert_eq!(
        rig.named.recv_timeout(WAIT).unwrap().as_deref(),
        Some("whisper-large-v3-turbo")
    );
    assert!(
        outcome.recv_timeout(WAIT).unwrap(),
        "it was transcribed again"
    );
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(
        (document.stage, document.language),
        (Stage::Final, Language::Danish),
        "the meeting is Danish from now on"
    );
    assert_eq!(
        document.engines.and_then(|e| e.final_speech).as_deref(),
        Some("whisper-large-v3-turbo"),
        "a later recovery or Continue runs the same model"
    );
    assert_eq!(document.turns[0].words[0].text, "Hello");
}

#[test]
fn final_pass_failure_keeps_the_live_transcript_and_is_not_retried() {
    let rig = rig(Reply::Fail("the model could not load".into()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    rig.ran.recv_timeout(WAIT).unwrap();
    let deadline = SystemClock.now() + WAIT;
    while rig.store.read(id).unwrap().unwrap().stage == Stage::Live {
        assert!(SystemClock.now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(
        document.stage,
        Stage::Failed {
            reason: "the model could not load".into()
        }
    );
    assert_eq!(document.turns[0].words[0].text, "Helo");
    assert!(rig.store.unfinished().is_empty());
}

#[test]
fn a_meeting_that_never_recorded_leaves_no_package() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(
        Box::new(|_meeting, _language, _recording| {
            Ok(Engines {
                audio: Box::new(FakeAudioSource::new(Pace::Burst, clock::system())),
                speech: Recognizers::Microphone(Box::new(
                    Scripted::speech(&[]).failing_prepare("no model"),
                )),
                speaker: Box::new(Scripted::speaker(&[])),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            })
        }),
        Some(saving(&rig, true)),
    )
    .unwrap();
    handle.send(Command::Start).unwrap();
    wait_for(&handle, |s| matches!(s.phase, Phase::Failed(_)));
    assert!(
        fs::read_dir(rig.store.root()).unwrap().next().is_none(),
        "the empty package was removed"
    );
}

/// A saved meeting awaiting its final pass, with a recording.
fn saved_live(rig: &Rig) -> MeetingId {
    let id = MeetingId::new();
    let claim = rig
        .store
        .create(id, Timestamp::from_unix(0), Language::English)
        .unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.stage = Stage::Live;
    claim.save(&mut document, Timestamp::from_unix(1)).unwrap();
    fs::write(rig.store.audio_path(id), b"RIFF synthetic").unwrap();
    id
}

#[test]
fn finisher_frees_its_model_once_nothing_is_queued() {
    let rig = rig(Reply::Words(final_words()));
    let id = saved_live(&rig);
    let (done, outcome) = mpsc::channel();
    rig.finisher.finish(id, move |result| {
        done.send(result.is_ok()).ok();
    });
    assert!(outcome.recv_timeout(WAIT).unwrap());
    let deadline = SystemClock.now() + WAIT;
    while *rig.loaded.lock().unwrap() {
        assert!(SystemClock.now() < deadline, "still holds its model");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn finisher_publishes_the_meeting_it_finishes_and_the_share_transcribed() {
    let rig = rig_with_speakers(Reply::Words(final_words()), Some(Ok(Vec::new())));
    let id = saved_live(&rig);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (progress, heard) = (rig.finisher.progress().clone(), seen.clone());
    rig.finisher.progress().subscribe(move || {
        heard.lock().unwrap().push(progress.latest().working);
    });
    let (done, outcome) = mpsc::channel();
    rig.finisher.finish(id, move |result| {
        done.send(result.is_ok()).ok();
    });
    assert!(outcome.recv_timeout(WAIT).unwrap());
    // Finding the speakers: no share yet; then the transcriber's; then
    // nothing under way.
    assert_eq!(
        *seen.lock().unwrap(),
        [
            Some((id, None)),
            Some((id, Some(0))),
            Some((id, Some(50))),
            None
        ]
    );
    assert_eq!(
        *rig.finisher.progress().latest(),
        Progress {
            revision: 4,
            working: None,
        }
    );
}

#[test]
fn finisher_stop_ends_a_waiting_final_pass_and_leaves_it_for_the_next_launch() {
    let rig = rig(Reply::Words(final_words()));
    let id = saved_live(&rig);
    let _live = rig.finisher.priority().live();
    let (done, outcome) = mpsc::channel();
    rig.finisher.finish(id, move |result| {
        done.send(result).ok();
    });
    // Another handle (the session's) stays alive; stop still ends the thread.
    let other = rig.finisher.clone();
    rig.finisher.stop();
    let result = outcome.recv_timeout(WAIT).unwrap();
    assert!(result.is_err(), "{result:?}");
    assert!(
        rig.asked.try_recv().is_err(),
        "it never started transcribing"
    );
    assert_eq!(rig.store.read(id).unwrap().unwrap().stage, Stage::Live);
    assert_eq!(rig.store.unfinished(), [id], "recovered at the next launch");
    drop(other);
}

#[test]
fn session_records_each_meeting_in_the_language_chosen_before_it() {
    let rig = rig(Reply::Words(final_words()));
    let (made, languages) = mpsc::channel();
    let mut make = engines(&rig.store);
    let factory: EngineFactory = Box::new(move |meeting, language, recording| {
        made.send(language).ok();
        make(meeting, language, recording)
    });
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    let mut recorded = Vec::new();
    for language in [Language::Danish, Language::English] {
        handle.send(Command::SetLanguage(language)).unwrap();
        wait_for(&handle, |s| s.language == language);
        let id = record_one(&handle);
        let document = rig.store.read(id).unwrap().unwrap();
        let (_, asked, _) = rig.asked.recv_timeout(WAIT).unwrap();
        recorded.push((
            languages.recv_timeout(WAIT).unwrap(),
            document.language,
            asked,
        ));
    }
    assert_eq!(
        recorded,
        [
            (Language::Danish, Language::Danish, Language::Danish),
            (Language::English, Language::English, Language::English),
        ],
        "the engines, the saved meeting and its final pass all take the meeting's language"
    );
}

#[test]
fn session_keeps_the_terms_the_engines_were_made_with_for_the_final_pass() {
    let rig = rig(Reply::Words(final_words()));
    let terms = Terms::new(["Ledgerline", "Tallybook"]);
    let mut make = engines(&rig.store);
    let given = terms.clone();
    let factory: EngineFactory = Box::new(move |meeting, language, recording| {
        let mut engines = make(meeting, language, recording)?;
        engines.terms = given.clone();
        Ok(engines)
    });
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    handle.send(Command::Start).unwrap();
    let live = wait_for(&handle, |s| s.phase == Phase::Recording);
    let id = live.meeting.unwrap();
    assert_eq!(
        rig.store.read(id).unwrap().unwrap().terms,
        terms,
        "saved while recording, so a crash keeps them for the recovery"
    );
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    let (_, _, asked) = rig.asked.recv_timeout(WAIT).unwrap();
    assert_eq!(asked, terms, "the final pass took them");
    assert_eq!(rig.store.read(id).unwrap().unwrap().terms, terms);
}

/// Engines named as the person's choice names them when a meeting starts.
fn made_with(speech: &str, speakers: &str) -> MeetingEngines {
    MeetingEngines {
        live_speech: Some(format!("{speech}-live")),
        final_speech: Some(speech.into()),
        live_speakers: Some(speakers.into()),
        final_speakers: Some(speakers.into()),
    }
}

#[test]
fn a_meeting_is_finished_by_the_engines_it_started_with_not_a_choice_made_while_it_recorded() {
    let rig = rig_with_speakers(Reply::Words(final_words()), Some(Ok(Vec::new())));
    // The person's choice, which the engine factory reads at Record.
    let choice = Arc::new(Mutex::new(made_with("parakeet-v3", "nemotron")));
    let mut make = engines(&rig.store);
    let chosen = choice.clone();
    let factory: EngineFactory = Box::new(move |meeting, language, recording| {
        let mut engines = make(meeting, language, recording)?;
        engines.made_with = Some(chosen.lock().unwrap().clone());
        Ok(engines)
    });
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    handle.send(Command::Start).unwrap();
    let live = wait_for(&handle, |s| s.phase == Phase::Recording);
    let first = live.meeting.unwrap();
    assert_eq!(
        rig.store.read(first).unwrap().unwrap().engines,
        Some(made_with("parakeet-v3", "nemotron")),
        "saved as the engines are made, so a recovery runs them too"
    );
    // Chosen while the meeting records.
    *choice.lock().unwrap() = made_with("whisper-large-v3-turbo", "sortformer");
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    assert_eq!(
        rig.named.recv_timeout(WAIT).unwrap().as_deref(),
        Some("parakeet-v3")
    );
    assert_eq!(
        rig.named_speakers.recv_timeout(WAIT).unwrap().as_deref(),
        Some("nemotron")
    );
    assert_eq!(
        rig.store.read(first).unwrap().unwrap().engines,
        Some(made_with("parakeet-v3", "nemotron")),
        "the meeting keeps the engines it was made with"
    );

    // The next meeting is made, and finished, with the new choice.
    let second = record_one(&handle);
    assert_ne!(second, first);
    assert_eq!(
        rig.named.recv_timeout(WAIT).unwrap().as_deref(),
        Some("whisper-large-v3-turbo")
    );
    assert_eq!(
        rig.named_speakers.recv_timeout(WAIT).unwrap().as_deref(),
        Some("sortformer")
    );
    assert_eq!(
        rig.store.read(second).unwrap().unwrap().engines,
        Some(made_with("whisper-large-v3-turbo", "sortformer"))
    );
}

#[test]
fn a_meeting_from_before_engines_were_recorded_is_finished_by_the_automatic_ones() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = record_one(&handle);
    assert_eq!(rig.store.read(id).unwrap().unwrap().engines, None);
    assert_eq!(rig.named.recv_timeout(WAIT).unwrap(), None, "Automatic");
}

/// More of the meeting, heard after it was continued: the new capture's
/// diarizer numbers its voice 0 again, later in the stream.
const MORE: &str = r#"
{"at": 5.2, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 5.0, "end": 8.0}]}}}
{"at": 6.0, "speech": {"final": [{"text": "More", "start": 5.1, "end": 5.4}, {"text": "words", "start": 5.5, "end": 5.9}]}}
"#;

/// Engines that say which recording they were made for, play `SCRIPT` for
/// a new meeting and `MORE` for a continued one, add "part " to the
/// package's "audio" each time, and file a new meeting as the person chose.
fn continuing_engines(
    store: &MeetingStore,
    project: uuid::Uuid,
) -> (EngineFactory, Receiver<Recording>) {
    let (made, recordings) = mpsc::channel();
    let store = store.clone();
    let factory: EngineFactory = Box::new(move |meeting, _language, recording| {
        made.send(recording).ok();
        let script = match recording {
            Recording::New => SCRIPT,
            Recording::Continued => MORE,
        };
        let audio = store.audio_path(meeting);
        let before = fs::read_to_string(&audio).unwrap_or_default();
        fs::write(&audio, before + "part ").unwrap();
        let events = parse_events(script).unwrap();
        Ok(Engines {
            audio: Box::new(FakeAudioSource::new(Pace::Burst, clock::system())),
            speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
            speaker: Box::new(Scripted::speaker(&events)),
            terms: Default::default(),
            // What the new-meeting screen holds by then; a continued
            // meeting keeps its own.
            title: match recording {
                Recording::New => "  Planning ".into(),
                Recording::Continued => "Something else".into(),
            },
            location: String::new(),
            context: String::new(),
            project: Some(project),
            made_with: None,
        })
    });
    (factory, recordings)
}

/// Marks a saved meeting final, as its final pass leaves it.
fn make_final(store: &MeetingStore, id: MeetingId) {
    let claim = store.claim(id).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.stage = Stage::Final;
    claim
        .save(
            &mut document,
            Timestamp::parse("2026-11-10T10:00:00Z").unwrap(),
        )
        .unwrap();
}

#[test]
fn session_continues_a_saved_meeting_after_its_transcript_in_the_same_package() {
    let rig = rig(Reply::Words(final_words()));
    let project = uuid::Uuid::new_v4();
    let (factory, recordings) = continuing_engines(&rig.store, project);
    let handle = session::spawn(factory, Some(saving(&rig, false))).unwrap();
    handle.send(Command::SetLanguage(Language::Danish)).unwrap();
    let id = record_one(&handle);
    let first = rig.store.read(id).unwrap().unwrap();
    assert_eq!(
        (first.title.as_str(), first.project),
        ("Planning", Some(project)),
        "a new meeting keeps what the person chose for it"
    );
    make_final(&rig.store, id);

    // The person continues it in English: it records on in English.
    handle
        .send(Command::SetLanguage(Language::English))
        .unwrap();
    handle.send(Command::Continue(id)).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording
            && s.passages
                .iter()
                .any(|p| p.text() == "More words" && p.speaker.is_some())
    });
    assert_eq!(live.meeting, Some(id), "the same meeting");
    assert_eq!(
        live.language,
        Language::English,
        "it records in the language chosen for it"
    );
    let rows: Vec<(String, Option<SpeakerId>)> = live
        .passages
        .iter()
        .map(|p| (p.text(), p.speaker))
        .collect();
    assert_eq!(
        rows,
        [
            ("Helo there".to_string(), Some(SpeakerId(0))),
            ("More words".to_string(), Some(SpeakerId(1))),
        ],
        "the saved words first; the new capture's voice is a new speaker"
    );
    assert_ne!(live.passages[0].id, live.passages[1].id);
    assert_eq!(
        rig.store.read(id).unwrap().unwrap().stage,
        Stage::Recording,
        "while it records, a crash leaves it to be recovered from its audio"
    );

    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(
        document.stage,
        Stage::Live,
        "its final pass is to run again"
    );
    let turns: Vec<(String, Option<SpeakerId>)> = document
        .turns
        .iter()
        .map(|t| {
            let words: Vec<&str> = t.words.iter().map(|w| w.text.as_str()).collect();
            (words.join(" "), t.speaker)
        })
        .collect();
    assert_eq!(
        turns,
        [
            ("Helo there".to_string(), Some(SpeakerId(0))),
            ("More words".to_string(), Some(SpeakerId(1))),
        ]
    );
    assert_eq!(
        (document.title.as_str(), document.language),
        ("Planning", Language::English),
        "it keeps its own title and takes the language it was continued in"
    );
    assert_eq!(
        fs::read_to_string(rig.store.audio_path(id)).unwrap(),
        "part part ",
        "one recording, continued"
    );
    let made: Vec<Recording> = recordings.try_iter().collect();
    assert_eq!(made, [Recording::New, Recording::Continued]);
}

#[test]
fn session_continues_a_meeting_whose_final_pass_waits_and_finishes_it_whole_after_stop() {
    let rig = rig(Reply::Words(final_words()));
    let (factory, recordings) = continuing_engines(&rig.store, uuid::Uuid::new_v4());
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    // Live work elsewhere keeps the final pass waiting once it has the
    // package, as a long pass would still be running.
    let hold = rig.finisher.priority().live();
    let id = record_one(&handle);
    assert_eq!(rig.store.read(id).unwrap().unwrap().stage, Stage::Live);
    let held = wait_until(|| rig.store.claim(id).is_err());
    assert!(held, "the final pass holds the meeting's package");

    handle.send(Command::Continue(id)).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording && s.passages.iter().any(|p| p.text() == "More words")
    });
    assert_eq!(live.meeting, Some(id), "the same meeting");
    let rows: Vec<String> = live.passages.iter().map(|p| p.text()).collect();
    assert_eq!(rows, ["Helo there", "More words"], "its live words first");
    assert!(
        rig.asked.try_recv().is_err(),
        "the pass it gave up never transcribed"
    );

    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    assert_eq!(
        fs::read_to_string(rig.store.audio_path(id)).unwrap(),
        "part part ",
        "one recording, continued"
    );
    drop(hold);
    // The pass runs once, over the whole meeting.
    let (audio, _, _) = rig.asked.recv_timeout(WAIT).unwrap();
    assert_eq!(audio, rig.store.audio_path(id));
    assert!(wait_until(
        || rig.store.read(id).unwrap().unwrap().stage == Stage::Final
    ));
    assert!(rig.asked.try_recv().is_err(), "one run");
    let made: Vec<Recording> = recordings.try_iter().collect();
    assert_eq!(made, [Recording::New, Recording::Continued]);
}

#[test]
fn session_continues_a_meeting_a_crash_interrupted_and_finishes_it_whole_after_stop() {
    let rig = rig(Reply::WhatTheFileSays);
    // A meeting recorded until a crash: its setup saved, its audio on disk,
    // no transcript yet, and nobody holding it.
    let id = MeetingId::new();
    let created = Timestamp::parse("2026-11-10T09:00:00Z").unwrap();
    let claim = rig.store.create(id, created, Language::English).unwrap();
    let mut document = claim.read().unwrap().unwrap();
    document.stage = Stage::Recording;
    claim.save(&mut document, created).unwrap();
    fs::write(rig.store.audio_path(id), "part ").unwrap();
    drop(claim);
    // The launch queues its recovery, which waits behind live work.
    let hold = rig.finisher.priority().live();
    assert_eq!(rig.finisher.recover(), [id]);
    assert!(
        wait_until(|| rig.store.claim(id).is_err()),
        "recovery holds it"
    );

    let (factory, _recordings) = continuing_engines(&rig.store, uuid::Uuid::new_v4());
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    handle.send(Command::Continue(id)).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording && s.passages.iter().any(|p| p.text() == "More words")
    });
    assert_eq!(live.meeting, Some(id));
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    drop(hold);
    // The final pass hears the whole recording: the part before the crash
    // and the part after it.
    assert!(wait_until(
        || rig.store.read(id).unwrap().unwrap().stage == Stage::Final
    ));
    let words: Vec<String> = rig
        .store
        .read(id)
        .unwrap()
        .unwrap()
        .turns
        .iter()
        .flat_map(|t| t.words.iter().map(|w| w.text.clone()))
        .collect();
    assert_eq!(words, ["part part"]);
}

/// Waits up to [`WAIT`] for `done`.
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..WAIT.as_millis() / 5 {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    done()
}

#[test]
fn final_pass_finds_the_speakers_of_a_meeting_saved_with_speaker_detection_off() {
    // A build that let the person turn speaker detection off saved such a
    // meeting with `"one_voice": true`, every voice one speaker.
    let rig = rig_with_speakers(
        Reply::Words(final_words()),
        Some(Ok(vec![segment(0, 0, 450), segment(1, 450, 3_000)])),
    );
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, false))).unwrap();
    let id = record_one(&handle);
    let path = rig.store.folder(id).join("meeting.json");
    let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    raw["one_voice"] = true.into();
    fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

    let (done, outcome) = mpsc::channel();
    rig.finisher.finish(id, move |result| {
        done.send(result).ok();
    });
    let finished = outcome.recv_timeout(WAIT).unwrap().unwrap();
    let speakers: Vec<_> = finished.turns.iter().map(|t| t.speaker).collect();
    assert_eq!(
        speakers,
        [Some(SpeakerId(0)), Some(SpeakerId(1))],
        "the final diarizer's two voices replace the one"
    );
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.get("one_voice"), None, "saved again without the flag");
}

/// Two voices: Speaker 1 says "Helo", Speaker 2 "there".
const TWO_VOICES: &str = r#"
{"at": 0.2, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 0.0, "end": 0.45}, {"speaker": 1, "start": 0.45, "end": 3.0}]}}}
{"at": 1.0, "speech": {"final": [{"text": "Helo", "start": 0.1, "end": 0.4}, {"text": "there", "start": 0.5, "end": 0.9}]}}
"#;

/// Each passage's speaker as the snapshot names it, and its words.
fn named_rows(snapshot: &SessionSnapshot) -> Vec<(String, String)> {
    snapshot
        .passages
        .iter()
        .map(|p| (snapshot.speaker_name(p.speaker), p.text()))
        .collect()
}

fn named(name: &str, text: &str) -> (String, String) {
    (name.to_string(), text.to_string())
}

#[test]
fn a_rename_and_a_merge_made_live_survive_stop_and_the_final_pass() {
    // The final pass tells the two voices apart again, as they were live.
    let rig = rig_with_speakers(
        Reply::Words(final_words()),
        Some(Ok(vec![segment(0, 0, 450), segment(1, 450, 3_000)])),
    );
    let handle = session::spawn(
        engines_playing(&rig.store, TWO_VOICES),
        Some(saving(&rig, true)),
    )
    .unwrap();
    handle.send(Command::Start).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording && s.passages.len() == 2 && s.passages[1].speaker.is_some()
    });
    assert_eq!(
        named_rows(&live),
        [named("Speaker 1", "Helo"), named("Speaker 2", "there")]
    );
    let id = live.meeting.unwrap();

    handle
        .send(Command::Speakers(SpeakerEdit::Rename {
            speaker: SpeakerId(1),
            name: "Grace".into(),
        }))
        .unwrap();
    let renamed = wait_for(&handle, |s| s.speaker_name(Some(SpeakerId(1))) == "Grace");
    assert_eq!(
        named_rows(&renamed),
        [named("Speaker 1", "Helo"), named("Grace", "there")],
        "the name shows at once"
    );
    handle
        .send(Command::Speakers(SpeakerEdit::Merge {
            from: SpeakerId(0),
            into: SpeakerId(1),
        }))
        .unwrap();
    let merged = wait_for(&handle, |s| s.passages.len() == 1);
    assert_eq!(named_rows(&merged), [named("Grace", "Helo there")]);

    handle.send(Command::Stop).unwrap();
    let promoted = wait_for(&handle, |s| {
        s.phase == Phase::Saved && s.passages.iter().any(|p| p.text() == "Hello there.")
    });
    assert_eq!(
        named_rows(&promoted),
        [named("Grace", "Hello there.")],
        "the final transcript keeps the name and the merge"
    );
    let (_, given) = rig.diarized.recv_timeout(WAIT).unwrap();
    assert_eq!(
        given,
        [segment(0, 0, 450), segment(1, 450, 3_000)],
        "the final diarizer aligns to the voices the speaker engine heard, \
         so a voice the person merged keeps its own ID and the merge holds"
    );
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(document.stage, Stage::Final);
    let speakers: Vec<_> = document.turns.iter().map(|t| t.speaker).collect();
    assert_eq!(speakers, [Some(SpeakerId(1))]);
    assert_eq!(
        document
            .speaker_names
            .get(&SpeakerId(1))
            .map(String::as_str),
        Some("Grace")
    );
    assert_eq!(document.speaker_names.len(), 1);
}

#[test]
fn a_continued_meeting_keeps_its_names_and_merges_new_voices_with_saved_ones() {
    let rig = rig(Reply::Words(final_words()));
    let (factory, _recordings) = continuing_engines(&rig.store, uuid::Uuid::new_v4());
    let handle = session::spawn(factory, Some(saving(&rig, false))).unwrap();
    let id = record_one(&handle);
    make_final(&rig.store, id);
    let now = Timestamp::parse("2026-11-10T11:00:00Z").unwrap();
    rig.store
        .edit_speakers(
            id,
            &SpeakerEdit::Rename {
                speaker: SpeakerId(0),
                name: "Ada".into(),
            },
            now,
        )
        .unwrap();

    handle.send(Command::Continue(id)).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording
            && s.passages
                .iter()
                .any(|p| p.text() == "More words" && p.speaker.is_some())
    });
    assert_eq!(
        named_rows(&live),
        [named("Ada", "Helo there"), named("Speaker 2", "More words")],
        "the saved name shows on the saved voice"
    );
    handle
        .send(Command::Speakers(SpeakerEdit::Merge {
            from: SpeakerId(1),
            into: SpeakerId(0),
        }))
        .unwrap();
    let merged = wait_for(&handle, |s| {
        s.passages.iter().all(|p| p.speaker == Some(SpeakerId(0)))
    });
    assert_eq!(
        named_rows(&merged),
        [named("Ada", "Helo there"), named("Ada", "More words")]
    );
    handle
        .send(Command::Speakers(SpeakerEdit::Rename {
            speaker: SpeakerId(0),
            name: "Ada Lovelace".into(),
        }))
        .unwrap();
    wait_for(&handle, |s| {
        s.speaker_name(Some(SpeakerId(0))) == "Ada Lovelace"
    });

    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    let document = rig.store.read(id).unwrap().unwrap();
    let speakers: Vec<_> = document.turns.iter().map(|t| t.speaker).collect();
    assert_eq!(speakers, [Some(SpeakerId(0)), Some(SpeakerId(0))]);
    assert_eq!(
        document
            .speaker_names
            .get(&SpeakerId(0))
            .map(String::as_str),
        Some("Ada Lovelace")
    );
}

/// What both parts of a continued meeting say to the final pass.
fn both_parts() -> Vec<Word> {
    vec![
        word("Hello", 100, 420),
        word("there.", 480, 900),
        word("More", 5_100, 5_400),
        word("words.", 5_500, 5_900),
    ]
}

/// The person corrects the meeting's first passage to `text`, as the
/// window does through the library.
fn correct_first_passage(store: &MeetingStore, id: MeetingId, text: &str) {
    let meeting = SavedMeeting::open(&store.folder(id)).unwrap().unwrap();
    let passage = &meeting.passages()[0];
    let edit = TranscriptEdit::words(meeting.saved_turns(&passage.turns), text).unwrap();
    store
        .edit_transcript(id, &edit, Timestamp::parse("2026-11-10T10:00:00Z").unwrap())
        .unwrap();
}

/// Each saved turn's words, joined.
fn saved_rows(store: &MeetingStore, id: MeetingId) -> Vec<String> {
    let document = store.read(id).unwrap().unwrap();
    document
        .turns
        .iter()
        .map(|t| {
            let words: Vec<&str> = t.words.iter().map(|w| w.text.as_str()).collect();
            words.join(" ")
        })
        .collect()
}

/// Records a meeting, lets its final pass run, and corrects its first
/// passage to "Hello Sam.".
fn corrected_meeting(rig: &Rig, handle: &SessionHandle) -> MeetingId {
    let id = record_one(handle);
    // Final, and the final pass has let go of the package.
    assert!(wait_until(|| {
        rig.store.read(id).unwrap().unwrap().stage == Stage::Final && rig.store.claim(id).is_ok()
    }));
    correct_first_passage(&rig.store, id, "Hello Sam.");
    assert_eq!(saved_rows(&rig.store, id), ["Hello Sam."]);
    id
}

/// Continues `id` in `language`, records its second part and stops, then
/// waits for the final pass over the whole meeting.
fn continue_in(rig: &Rig, handle: &SessionHandle, id: MeetingId, language: Language) {
    handle.send(Command::SetLanguage(language)).unwrap();
    handle.send(Command::Continue(id)).unwrap();
    let live = wait_for(handle, |s| {
        s.phase == Phase::Recording && s.passages.iter().any(|p| p.text() == "More words")
    });
    let rows: Vec<String> = live.passages.iter().map(|p| p.text()).collect();
    assert_eq!(
        rows,
        ["Hello Sam.", "More words"],
        "the corrected words first"
    );
    handle.send(Command::Stop).unwrap();
    wait_for(handle, |s| s.phase == Phase::Saved);
    assert!(wait_until(
        || rig.store.read(id).unwrap().unwrap().stage == Stage::Final
    ));
}

#[test]
fn a_correction_survives_continue_in_the_meetings_language_and_the_new_part_is_final() {
    let rig = rig(Reply::Parts(final_words(), both_parts()));
    let (factory, _) = continuing_engines(&rig.store, uuid::Uuid::new_v4());
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    handle
        .send(Command::SetLanguage(Language::English))
        .unwrap();
    let id = corrected_meeting(&rig, &handle);

    continue_in(&rig, &handle, id, Language::English);
    assert_eq!(
        saved_rows(&rig.store, id),
        ["Hello Sam.", "More words."],
        "the person's words where they corrected, the final pass's elsewhere"
    );
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(document.corrections.len(), 1, "still corrected");
    // The session shows what was saved, not the pass's words alone.
    let shown = wait_for(&handle, |s| {
        s.passages.iter().any(|p| p.text() == "More words.")
    });
    let rows: Vec<String> = shown.passages.iter().map(|p| p.text()).collect();
    assert_eq!(rows, ["Hello Sam.", "More words."]);
}

#[test]
fn continue_in_another_language_replaces_the_corrections_with_the_final_pass() {
    let rig = rig(Reply::Parts(final_words(), both_parts()));
    let (factory, _) = continuing_engines(&rig.store, uuid::Uuid::new_v4());
    let handle = session::spawn(factory, Some(saving(&rig, true))).unwrap();
    handle
        .send(Command::SetLanguage(Language::English))
        .unwrap();
    let id = corrected_meeting(&rig, &handle);

    continue_in(&rig, &handle, id, Language::Danish);
    assert_eq!(saved_rows(&rig.store, id), ["Hello there.", "More words."]);
    let document = rig.store.read(id).unwrap().unwrap();
    assert_eq!(document.language, Language::Danish);
    assert!(document.corrections.is_empty());
}

#[test]
fn transcribe_again_replaces_the_corrections_made_in_the_old_language() {
    let rig = rig(Reply::Words(final_words()));
    let handle = session::spawn(engines(&rig.store), Some(saving(&rig, true))).unwrap();
    let id = corrected_meeting(&rig, &handle);
    let (done, outcome) = mpsc::channel();
    rig.finisher.transcribe_again(
        id,
        Again {
            language: Language::Danish,
            final_speech: None,
        },
        move |result| {
            done.send(result.is_ok()).ok();
        },
    );
    assert!(outcome.recv_timeout(WAIT).unwrap());
    assert_eq!(saved_rows(&rig.store, id), ["Hello there."]);
    assert!(rig.store.read(id).unwrap().unwrap().corrections.is_empty());
}

#[test]
fn session_keeps_details_from_start_edits_while_recording_and_preserves_across_continue() {
    use attune_core::store::MeetingDetails;
    let rig = rig(Reply::Words(final_words()));
    let store = rig.store.clone();
    let factory: EngineFactory = Box::new(move |meeting, _language, recording| {
        let script = match recording {
            Recording::New => SCRIPT,
            Recording::Continued => MORE,
        };
        let audio = store.audio_path(meeting);
        let before = fs::read_to_string(&audio).unwrap_or_default();
        fs::write(&audio, before + "part ").unwrap();
        let events = parse_events(script).unwrap();
        Ok(Engines {
            audio: Box::new(FakeAudioSource::new(Pace::Burst, clock::system())),
            speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
            speaker: Box::new(Scripted::speaker(&events)),
            terms: Default::default(),
            title: match recording {
                Recording::New => "  Kickoff ".into(),
                Recording::Continued => "Other card title".into(),
            },
            location: match recording {
                Recording::New => "Room 2A\nNorth".into(),
                Recording::Continued => "Other room".into(),
            },
            context: match recording {
                Recording::New => "Pilot review\r\nFocus on pricing".into(),
                Recording::Continued => "Other context".into(),
            },
            project: None,
            made_with: None,
        })
    });
    let handle = session::spawn(factory, Some(saving(&rig, false))).unwrap();

    // Start: initial details from the card appear in the snapshot and on disk.
    handle.send(Command::Start).unwrap();
    let live = wait_for(&handle, |s| {
        s.phase == Phase::Recording && s.passages.iter().any(|p| p.text() == "Helo there")
    });
    let id = live.meeting.unwrap();
    let initial = MeetingDetails::new("Kickoff", "Room 2A North", "Pilot review\nFocus on pricing");
    assert_eq!(live.details, initial);
    assert_eq!(rig.store.read(id).unwrap().unwrap().details(), initial);

    // Edit details while recording: snapshot updates at once and Stop saves them.
    let edited = MeetingDetails::new(
        "Q4 Kickoff",
        "Zoom · Bridge 4",
        "Pilot review\nAdded enterprise tier",
    );
    handle.send(Command::Details(edited.clone())).unwrap();
    let updated = wait_for(&handle, |s| s.details == edited);
    assert_eq!(updated.details, edited);
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    let saved = rig.store.read(id).unwrap().unwrap();
    assert_eq!(saved.details(), edited);

    // Continue: keeps the saved meeting's details (ignoring the card's),
    // and edits during Continue save at Stop.
    make_final(&rig.store, id);
    handle.send(Command::Continue(id)).unwrap();
    let continued = wait_for(&handle, |s| {
        s.phase == Phase::Recording && s.passages.iter().any(|p| p.text() == "More words")
    });
    assert_eq!(continued.details, edited);
    let after_continue = MeetingDetails::new("Q4 Kickoff Part 2", "Room 5C", "Follow-up notes");
    handle
        .send(Command::Details(after_continue.clone()))
        .unwrap();
    wait_for(&handle, |s| s.details == after_continue);
    handle.send(Command::Stop).unwrap();
    wait_for(&handle, |s| s.phase == Phase::Saved);
    assert_eq!(
        rig.store.read(id).unwrap().unwrap().details(),
        after_continue
    );
}
