//! The screen driving a real session thread on fake engines: Record, words
//! arrive, Stop, saved. The same wiring `main.rs` uses, minus the window.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::screen::{SIZE, Ui, keys};
use attune_core::clock::SystemClock;
use attune_core::fake::{FakeAudioSource, Pace, Scripted, synthetic_meeting};
use attune_core::session::{self, EngineFactory, Engines, Phase, Recognizers};
use attune_core::transcript::SpeakerId;
use common::{FRAME, click, text_of, with_poll};
use rune::{Key, KeyEvent, Runtime};

/// Runs frames until `done`, sleeping between them so the session's threads
/// can work; fails after ten seconds.
fn frames_until(rt: &mut Runtime<Ui>, done: impl Fn(&Runtime<Ui>) -> bool) {
    for _ in 0..1_000 {
        rt.frame(FRAME);
        if done(rt) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out; phase {:?}", rt.state.snapshot.phase);
}

/// Fake engines playing the synthetic meeting of `passages` passages.
fn fake_engines(passages: usize) -> EngineFactory {
    let events = synthetic_meeting(passages);
    Box::new(move |_meeting, _language, _recording| {
        Ok(Engines {
            audio: Box::new(
                FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))
                    .duration(Duration::from_secs(60)),
            ),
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

/// Each row's speaker as the transcript shows it, and its words.
fn rows(rt: &Runtime<Ui>) -> Vec<(String, String)> {
    rt.state
        .shown()
        .map(|p| {
            let speaker = text_of(rt, &format!("speaker-{}", p.id)).unwrap_or_default();
            (speaker, p.text())
        })
        .collect()
}

fn speaks(rt: &Runtime<Ui>, voice: SpeakerId) -> bool {
    rt.state.shown().any(|p| p.speaker == Some(voice))
}

#[test]
fn session_renames_and_merges_voices_from_the_live_beam_and_keeps_them_at_stop() {
    let session = session::spawn(fake_engines(8), None).unwrap();
    let mut rt = with_poll(offscreen::runtime(
        Ui::new(session.clone(), Meters::new()),
        SIZE,
    ));
    click(&mut rt, keys::SETUP_RECORD);
    frames_until(&mut rt, |rt| {
        text_of(rt, keys::COUNT).as_deref() == Some("8 passages")
            && rt.state.shown().all(|p| p.speaker.is_some())
    });
    let voices: Vec<SpeakerId> = {
        let mut voices = Vec::new();
        for p in rt.state.shown() {
            let voice = p.speaker.unwrap();
            if !voices.contains(&voice) {
                voices.push(voice);
            }
        }
        voices
    };
    let (first, second) = (voices[0], voices[1]);
    let (a, b) = (first.0, second.0);

    // A press on the first voice's card, Rename…, a name, Return.
    click(&mut rt, &format!("beam-{a}"));
    click(&mut rt, &format!("voice-{a}-item0"));
    assert!(
        rt.find(keys::RENAME_FIELD).is_some(),
        "Rename… shows the field"
    );
    rt.key(KeyEvent {
        key: Key::Text("Ada".into()),
        mods: Default::default(),
    });
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Default::default(),
    });
    frames_until(&mut rt, |rt| {
        text_of(rt, &format!("beam-name-{a}")).as_deref() == Some("Ada")
    });
    for (speaker, text) in rows(&rt) {
        let voice = rt.state.shown().find(|p| p.text() == text).unwrap().speaker;
        assert_eq!(
            speaker == "Ada",
            voice == Some(first),
            "the name shows on exactly the voice's rows: {speaker} said {text:?}"
        );
    }

    // The second voice's menu: Merge into Ada (items: Rename…, Reset name,
    // a separator and the group's label, then the other voices in order).
    click(&mut rt, &format!("beam-{b}"));
    click(&mut rt, &format!("voice-{b}-item4"));
    frames_until(&mut rt, |rt| !speaks(rt, second));
    let ada = rows(&rt).iter().filter(|(s, _)| s == "Ada").count();
    let theirs = rt
        .state
        .shown()
        .filter(|p| p.speaker == Some(first))
        .count();
    assert!(
        ada > 0 && ada == theirs,
        "every row of the merged voice is Ada's"
    );
    assert!(rt.find(&format!("beam-{b}")).is_none(), "its card is gone");

    // Stop: the saved meeting keeps the name and the merge.
    click(&mut rt, keys::STOP);
    frames_until(&mut rt, |rt| rt.state.snapshot.phase == Phase::Saved);
    assert_eq!(rt.state.snapshot.speaker_name(Some(first)), "Ada");
    assert!(!speaks(&rt, second));
}

#[test]
fn session_record_shows_live_words_and_stop_saves() {
    let events = synthetic_meeting(5);
    let session = session::spawn(
        Box::new(move |_meeting, _language, _recording| {
            Ok(Engines {
                audio: Box::new(
                    FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))
                        .duration(Duration::from_secs(60)),
                ),
                speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
                speaker: Box::new(Scripted::speaker(&events)),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            })
        }),
        None,
    )
    .unwrap();
    let mut rt = with_poll(offscreen::runtime(
        Ui::new(session.clone(), Meters::new()),
        SIZE,
    ));
    // As `AppSpec::setup` does in the window.
    let woke = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = woke.clone();
    attune_app::screen::setup(
        &mut rt.state,
        Arc::new(move || flag.store(true, std::sync::atomic::Ordering::SeqCst)),
    );

    click(&mut rt, keys::SETUP_RECORD);
    frames_until(&mut rt, |rt| {
        text_of(rt, keys::COUNT).as_deref() == Some("5 passages")
    });
    assert!(
        woke.load(std::sync::atomic::Ordering::SeqCst),
        "the session woke the window"
    );
    assert_eq!(text_of(&rt, keys::PHASE).as_deref(), Some("Listening"));

    click(&mut rt, keys::STOP);
    frames_until(&mut rt, |rt| {
        text_of(rt, keys::PHASE).as_deref() == Some("Saved")
    });
    assert!(
        rt.state.shown().all(|p| !p.is_draft()),
        "saved text is final"
    );
    assert!(
        rt.find(keys::RECORD).is_some(),
        "ready for the next meeting"
    );
}

fn type_into(rt: &mut Runtime<Ui>, key: &str, text: &str) {
    click(rt, key);
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Default::default(),
    });
    rt.frame(FRAME);
}

fn select_all_and_type(rt: &mut Runtime<Ui>, key: &str, text: &str) {
    click(rt, key);
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(FRAME);
    rt.key(KeyEvent {
        key: Key::Backspace,
        mods: Default::default(),
    });
    rt.frame(FRAME);
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Default::default(),
    });
    rt.frame(FRAME);
}

#[test]
fn session_starts_with_card_details_and_edits_them_in_the_live_details_popover() {
    use attune_app::next::NextMeeting;
    use attune_core::store::MeetingDetails;

    let next = NextMeeting::new(true);
    let factory_next = next.clone();
    let events = synthetic_meeting(5);
    let session = session::spawn(
        Box::new(move |_meeting, _language, _recording| {
            let plan = factory_next.get();
            Ok(Engines {
                audio: Box::new(
                    FakeAudioSource::new(Pace::Burst, Arc::new(SystemClock))
                        .duration(Duration::from_secs(60)),
                ),
                speech: Recognizers::Microphone(Box::new(Scripted::speech(&events))),
                speaker: Box::new(Scripted::speaker(&events)),
                terms: Default::default(),
                title: plan.title,
                location: plan.location,
                context: plan.context,
                project: plan.project,
                made_with: None,
            })
        }),
        None,
    )
    .unwrap();
    let mut rt = with_poll(offscreen::runtime(
        Ui::new(session, Meters::new()).with_next(next.clone()),
        SIZE,
    ));

    // New-meeting card shows Title, Location, and Context fields.
    assert!(rt.find(keys::SETUP_TITLE).is_some());
    assert!(rt.find(keys::SETUP_LOCATION).is_some());
    assert!(rt.find(keys::SETUP_CONTEXT).is_some());
    assert!(
        rt.find(keys::DETAILS_BUTTON).is_none(),
        "no Details button before a meeting starts"
    );

    type_into(&mut rt, keys::SETUP_TITLE, "Kickoff");
    type_into(&mut rt, keys::SETUP_LOCATION, "Room 2A");
    type_into(&mut rt, keys::SETUP_CONTEXT, "Q4 launch plan");

    click(&mut rt, keys::SETUP_RECORD);
    frames_until(&mut rt, |rt| {
        rt.state.snapshot.phase == Phase::Recording
            && text_of(rt, keys::COUNT).as_deref() == Some("5 passages")
    });
    assert_eq!(text_of(&rt, keys::TITLE).as_deref(), Some("Kickoff"));
    assert_eq!(
        rt.state.snapshot.details,
        MeetingDetails::new("Kickoff", "Room 2A", "Q4 launch plan")
    );
    assert_eq!(next.get().title, "");
    assert_eq!(next.get().location, "");
    assert_eq!(next.get().context, "");

    // Open the Details popover on the live page, check its fields, Escape cancels.
    click(&mut rt, keys::DETAILS_BUTTON);
    assert!(
        rt.find(&format!("{}-content", keys::DETAILS_POPOVER))
            .is_some()
    );
    assert!(rt.find(keys::DETAILS_TITLE).is_some());
    assert!(rt.find(keys::DETAILS_LOCATION).is_some());
    assert!(rt.find(keys::DETAILS_CONTEXT).is_some());
    select_all_and_type(&mut rt, keys::DETAILS_TITLE, "Discarded");
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(FRAME);
    assert!(
        rt.find(&format!("{}-content", keys::DETAILS_POPOVER))
            .is_none()
    );
    assert_eq!(text_of(&rt, keys::TITLE).as_deref(), Some("Kickoff"));

    // Edit and save: snapshot and live title bar update at once.
    click(&mut rt, keys::DETAILS_BUTTON);
    select_all_and_type(&mut rt, keys::DETAILS_TITLE, "Q4 Kickoff");
    select_all_and_type(&mut rt, keys::DETAILS_LOCATION, "Zoom");
    select_all_and_type(&mut rt, keys::DETAILS_CONTEXT, "Updated scope");
    click(&mut rt, keys::DETAILS_SAVE);
    let expected = MeetingDetails::new("Q4 Kickoff", "Zoom", "Updated scope");
    frames_until(&mut rt, |rt| rt.state.snapshot.details == expected);
    assert_eq!(text_of(&rt, keys::TITLE).as_deref(), Some("Q4 Kickoff"));

    click(&mut rt, keys::STOP);
    frames_until(&mut rt, |rt| rt.state.snapshot.phase == Phase::Saved);
    assert_eq!(rt.state.snapshot.details, expected);
}
