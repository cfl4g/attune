//! The engine choices through the engine factory `main.rs` runs
//! (`engines::live`): a choice made while a meeting records applies from
//! the next meeting, never the one being recorded, live and in its final
//! pass. Stand-ins replace what needs a model: the speech recognizers hear
//! a recorded event file, the speaker model hears one voice, and the final
//! pass says which engine it was told to run.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use attune_app::capture::CaptureChoice;
use attune_app::engine_choice::{Engine, EngineChoices, Pass, Role};
use attune_app::engines;
use attune_app::meters::Meters;
use attune_app::next::NextMeeting;
use attune_app::terms::MeetingTerms;
use attune_asr::{EngineSettings, SpeechEngine, SpeechModel};
use attune_audio::SystemAudio;
use attune_core::clock::{self, SystemClock};
use attune_core::config::Config;
use attune_core::engine::EngineError;
use attune_core::fake::{FakeAudioSource, Pace, Scripted, synthetic_meeting};
use attune_core::finish::{FinalPass, FinalTranscriber, Finisher};
use attune_core::language::Language;
use attune_core::session::{
    self, Command, EngineFactory, Phase, Recognizers, Recording, Saving, SessionHandle,
};
use attune_core::store::MeetingStore;
use attune_core::terms::Terms;
use attune_core::transcript::{MeetingId, Word};
use attune_diar::{OneVoice, SpeakerEngines};

const WAIT: Duration = Duration::from_secs(20);
/// The fixture capture is opened with; the stand-in source replaces it.
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/synthetic-meeting.wav"
);

/// Stands in for the final pass: says which engine it was told to run.
struct Told(Sender<Option<String>>);

impl FinalTranscriber for Told {
    fn transcribe(
        &mut self,
        _audio: &Path,
        _language: Language,
        engine: Option<&str>,
        _terms: &Terms,
        _proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Word>, EngineError> {
        self.0.send(engine.map(str::to_owned)).ok();
        Ok(Vec::new())
    }
}

/// The app's engine factory, with stand-ins for the parts that need a
/// model or a device: what it decided (`made_with`) stays as it made it.
fn factory(choices: EngineChoices, store: MeetingStore) -> EngineFactory {
    let models = tempfile::tempdir().unwrap().keep();
    let speech = SpeechEngine::spawn(
        EngineSettings {
            download: false,
            ..EngineSettings::new(models)
        },
        clock::system(),
    )
    .unwrap();
    let mut live = engines::live(
        Config {
            audio_fixture: Some(FIXTURE.into()),
            ..Config::default()
        },
        clock::system(),
        speech.clone(),
        speech,
        SpeakerEngines::new(|_| Box::new(OneVoice::default()), attune_diar::UNLOAD_AFTER),
        choices,
        Meters::new(),
        Some(store),
        CaptureChoice::new(SystemAudio::Off),
        MeetingTerms::default(),
        NextMeeting::default(),
    );
    let events = synthetic_meeting(2);
    Box::new(move |meeting, language, recording| {
        let mut made = live(meeting, language, recording)?;
        made.audio = Box::new(
            FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))
                .duration(Duration::from_secs(30)),
        );
        made.speech = Recognizers::Microphone(Box::new(Scripted::speech(&events)));
        made.speaker = Box::new(Scripted::speaker(&events));
        Ok(made)
    })
}

fn wait_for(session: &SessionHandle, done: impl Fn(Phase) -> bool) -> Option<MeetingId> {
    let (woke, wakes) = mpsc::channel();
    session.publisher().subscribe(move || {
        woke.send(()).ok();
    });
    loop {
        let latest = session.publisher().latest();
        if done(latest.phase.clone()) {
            return latest.meeting;
        }
        wakes
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("stuck at {:?}", latest.phase));
    }
}

fn final_speech(store: &MeetingStore, id: MeetingId) -> Option<String> {
    store.read(id).unwrap().unwrap().engines?.final_speech
}

fn told(finals: &Receiver<Option<String>>) -> Option<String> {
    finals.recv_timeout(WAIT).unwrap()
}

#[test]
fn a_choice_made_while_a_meeting_records_applies_from_the_next_meeting() {
    let dir = tempfile::tempdir().unwrap();
    let store = MeetingStore::new(dir.path().join("Meetings"));
    let (finals, told_rx) = mpsc::channel();
    let finisher = Finisher::spawn(
        store.clone(),
        FinalPass {
            words: Box::new(Told(finals)),
            speakers: None,
        },
        clock::system(),
    )
    .unwrap();
    let choices = EngineChoices::default();
    let session = session::spawn(
        factory(choices.clone(), store.clone()),
        Some(Saving {
            store: store.clone(),
            finisher: Some(finisher.clone()),
            clock: clock::system(),
        }),
    )
    .unwrap();

    session.send(Command::Start).unwrap();
    let first = wait_for(&session, |phase| phase == Phase::Recording).unwrap();
    let made = store.read(first).unwrap().unwrap().engines.unwrap();
    assert_eq!(made.live_speech.as_deref(), Some("parakeet-unified-en"));
    assert_eq!(made.final_speech.as_deref(), Some("parakeet-v3"));
    assert_eq!(
        made.live_speakers.as_deref(),
        Some(attune_diar::Checkpoint::automatic().id())
    );

    // Whisper for English's final transcript, chosen while it records.
    // Without downloads it applies at once.
    let english_final = Role::Speech(Language::English, Pass::Final);
    choices.choose(
        english_final,
        Some(Engine::Speech(SpeechModel::Whisper)),
        None,
    );
    assert_eq!(
        choices.get().engine(english_final),
        Engine::Speech(SpeechModel::Whisper)
    );
    session.send(Command::Stop).unwrap();
    wait_for(&session, |phase| phase == Phase::Saved);
    assert_eq!(
        told(&told_rx).as_deref(),
        Some("parakeet-v3"),
        "this meeting's"
    );
    assert_eq!(final_speech(&store, first).as_deref(), Some("parakeet-v3"));

    session.send(Command::Start).unwrap();
    let second = wait_for(&session, |phase| phase == Phase::Recording).unwrap();
    assert_ne!(second, first);
    assert_eq!(
        final_speech(&store, second).as_deref(),
        Some("whisper-large-v3-turbo")
    );
    session.send(Command::Stop).unwrap();
    wait_for(&session, |phase| phase == Phase::Saved);
    assert_eq!(told(&told_rx).as_deref(), Some("whisper-large-v3-turbo"));
    finisher.stop();
}

#[test]
fn the_source_decides_the_tracks_their_recognizers_and_the_final_passs_speakers() {
    // Fixtures stand in for the microphone and the system audio, so no
    // device opens and nothing is asked.
    let models = tempfile::tempdir().unwrap();
    let speech = SpeechEngine::spawn(
        EngineSettings {
            download: false,
            ..EngineSettings::new(models.path().to_path_buf())
        },
        clock::system(),
    )
    .unwrap();
    let capture = CaptureChoice::new(SystemAudio::Off);
    let mut live = engines::live(
        Config {
            audio_fixture: Some(FIXTURE.into()),
            system_audio_fixture: Some(FIXTURE.into()),
            ..Config::default()
        },
        clock::system(),
        speech.clone(),
        speech,
        SpeakerEngines::new(|_| Box::new(OneVoice::default()), attune_diar::UNLOAD_AFTER),
        EngineChoices::default(),
        Meters::new(),
        None,
        capture.clone(),
        MeetingTerms::default(),
        NextMeeting::default(),
    );
    let mut made = |source: SystemAudio| {
        capture.set(source);
        let made = live(MeetingId::new(), Language::English, Recording::New).unwrap();
        let tracks = match made.speech {
            Recognizers::Microphone(_) => "microphone",
            Recognizers::System(_) => "system audio",
            Recognizers::Call { .. } => "call",
        };
        (tracks, made.made_with.unwrap().final_speakers.is_some())
    };
    // A room and the other apps alone: one track, whose voices the final
    // pass finds again over the recording.
    assert_eq!(made(SystemAudio::Off), ("microphone", true));
    assert_eq!(made(SystemAudio::AllAppsOnly), ("system audio", true));
    // A call keeps its live speakers: "You" is the microphone's track.
    assert_eq!(made(SystemAudio::AllApps), ("call", false));
}
