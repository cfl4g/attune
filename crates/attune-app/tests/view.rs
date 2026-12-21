//! How transcripts read and what the page shows, as the person sets it in
//! the overflow menus and the new-meeting card, and as `settings.json`
//! keeps it across launches: Hide fillers and repeats (live and saved),
//! Show topic timeline, and the meeting type last picked.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::offscreen;
use attune_app::scenes;
use attune_app::screen::{SIZE, Ui, keys};
use attune_app::settings::{FILE, Settings};
use attune_core::engine::{EngineEvent, SpeechEvent};
use attune_core::meeting_types::MeetingType;
use attune_core::session::{Session, SessionSnapshot};
use attune_core::time::StreamTime;
use attune_core::transcript::Word;
use common::{click, settle, text_of, with_poll};
use rune::Runtime;

/// A meeting under way whose one passage has fillers and a repeat in its
/// final words, and a filler in its draft tail.
fn with_fillers() -> SessionSnapshot {
    let word = |text: &str, at: f64| {
        Word::new(
            text,
            StreamTime::from_secs_f64(at),
            StreamTime::from_secs_f64(at + 0.3),
        )
    };
    let finals = ["Um,", "so", "the", "the", "price", "is"];
    let drafts = ["uh", "nine", "thousand"];
    let mut session = Session::recording();
    session.replay(
        [
            EngineEvent::Speech(SpeechEvent::Final(
                finals
                    .iter()
                    .enumerate()
                    .map(|(n, w)| word(w, n as f64 * 0.4))
                    .collect(),
            )),
            EngineEvent::Speech(SpeechEvent::Partial(
                drafts
                    .iter()
                    .enumerate()
                    .map(|(n, w)| word(w, 3.0 + n as f64 * 0.4))
                    .collect(),
            )),
        ]
        .iter(),
    );
    session.snapshot()
}

/// The live page of the app as launched with `settings.json` at `path`,
/// showing `snapshot`.
fn launched(path: &std::path::Path, snapshot: SessionSnapshot) -> Runtime<Ui> {
    let mut ui = scenes::initial().with_settings(path.to_path_buf());
    ui.show(snapshot);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    settle(&mut rt);
    rt
}

/// The live passage's words, and the part of them shown as a draft.
fn live_words(rt: &Runtime<Ui>) -> (String, String) {
    let passage = rt.state.snapshot.passages[0].id;
    let element = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(&format!("text-{passage}")))
        .unwrap();
    let text = element.text.unwrap();
    let draft = rt.state.snapshot.passages[0].draft_text.clone();
    (text, draft)
}

#[test]
fn input_live_overflow_menu_shows_raw_words_and_hides_the_timeline_and_both_are_remembered() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    let mut rt = launched(&path, with_fillers());

    // Cleaned by default, the draft tail apart from the final words.
    assert_eq!(live_words(&rt).0, "So the price is nine thousand");
    assert!(rt.find(keys::TIMELINE).is_some(), "the timeline shows");

    click(&mut rt, "live-more-button");
    click(&mut rt, &format!("{}-item0", keys::LIVE_MORE));
    assert_eq!(
        live_words(&rt),
        (
            "Um, so the the price is uh nine thousand".to_string(),
            "uh nine thousand".to_string()
        ),
        "every word heard"
    );
    click(&mut rt, "live-more-button");
    click(&mut rt, &format!("{}-item1", keys::LIVE_MORE));
    assert!(rt.find(keys::TIMELINE).is_none(), "the timeline hidden");
    let saved = Settings::load(&path);
    assert_eq!(
        (saved.hide_fillers, saved.timeline),
        (Some(false), Some(false))
    );

    // The next launch starts as the person left it.
    let rt = launched(&path, with_fillers());
    assert_eq!(
        live_words(&rt).0,
        "Um, so the the price is uh nine thousand"
    );
    assert!(rt.find(keys::TIMELINE).is_none());
}

#[test]
fn input_saved_overflow_menu_shows_the_timeline_again_for_every_meeting() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    Settings::update(&path, |s| s.timeline = Some(false)).unwrap();
    let mut ui = scenes::initial().with_settings(path.clone());
    ui.open_meeting(scenes::meetings::PLANNING, None);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    settle(&mut rt);
    assert!(rt.find(keys::TIMELINE).is_none(), "hidden, as saved");

    click(&mut rt, "more-button");
    click(&mut rt, &format!("{}-item1", keys::MORE));
    assert!(rt.find(keys::TIMELINE).is_some(), "shown again");
    assert_eq!(Settings::load(&path).timeline, Some(true));
}

#[test]
fn input_the_meeting_type_picked_is_the_next_launchs_type() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    let mut rt = launched(&path, SessionSnapshot::default());
    assert_eq!(rt.state.setup_type(), MeetingType::default());

    click(&mut rt, "setup-type-button");
    click(&mut rt, "setup-type-item3");
    assert_eq!(rt.state.setup_type(), MeetingType::from_id("sales-call"));
    assert_eq!(
        Settings::load(&path).meeting_type.as_deref(),
        Some("sales-call")
    );

    let rt = launched(&path, SessionSnapshot::default());
    assert_eq!(rt.state.setup_type(), MeetingType::from_id("sales-call"));
    assert_eq!(
        text_of(&rt, "setup-type-button").or_else(|| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("setup-type-button"))
                .and_then(|e| e.label)
        }),
        Some("Sales call".to_string())
    );
}
