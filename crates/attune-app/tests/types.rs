//! The Meeting Types window, by scripted input: a built-in type read only,
//! duplicated into one of the person's own, which is renamed, edited in
//! every slot and deleted, each saved in `settings.json`; and the
//! new-meeting card, which lists the person's types and takes their edits.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::Path;

use attune_app::meeting_types::MeetingTypes;
use attune_app::offscreen;
use attune_app::screen::{SIZE, Ui};
use attune_app::settings::Settings;
use attune_app::types_window::{self, TypesUi, keys};
use attune_core::alerts::Level;
use attune_core::meeting_types::MeetingType;
use attune_core::session::SessionSnapshot;
use rune::{Key, KeyEvent, Mods, Runtime};

fn frames(rt: &mut Runtime<TypesUi>) {
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
    }
}

fn press(rt: &mut Runtime<TypesUi>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(rt);
}

fn type_text(rt: &mut Runtime<TypesUi>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Default::default(),
    });
}

/// Selects all of the focused field, so typing replaces it.
fn select_all(rt: &mut Runtime<TypesUi>) {
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ..Default::default()
        },
    });
}

/// Typing pauses: the window saves it.
fn pause(rt: &mut Runtime<TypesUi>) {
    frames(rt);
    frames(rt);
}

fn text_of(rt: &Runtime<TypesUi>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.text.or(e.label))
}

/// The person's types as `settings.json` at `path` keeps them.
fn saved(path: &Path) -> Vec<MeetingType> {
    Settings::load(path).meeting_types
}

/// The types, saved in `settings.json` at `path` as the live app saves
/// them.
fn types_saving(path: &Path, own: Vec<MeetingType>) -> MeetingTypes {
    let path = path.to_path_buf();
    MeetingTypes::new(own).saving(move |own| {
        let own = own.to_vec();
        Settings::update(&path, |s| s.meeting_types = own).unwrap();
    })
}

/// The window over `types`, tall enough that every row is on screen to
/// press (the window itself scrolls).
fn window(types: MeetingTypes) -> Runtime<TypesUi> {
    let mut rt = offscreen::runtime_of(
        TypesUi::new(types),
        types_window::view,
        (types_window::SIZE.0, 2_400.0),
        true,
    );
    rt.poll = types_window::spec().poll;
    frames(&mut rt);
    rt
}

#[test]
fn types_window_shows_a_built_in_read_only_and_duplicates_it_into_an_own_type() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let types = types_saving(&path, Vec::new());
    let mut rt = window(types.clone());

    // General first: built in, nothing to edit or delete.
    assert_eq!(
        text_of(&rt, &format!("{}-button", keys::PICKER)).as_deref(),
        Some("General")
    );
    assert!(rt.find(keys::BUILT_IN).is_some());
    assert!(rt.find(keys::DELETE).is_none());
    assert!(rt.find(keys::KIND_ADD).is_none());

    // The sales call, read only: its slots as text.
    press(&mut rt, &format!("{}-button", keys::PICKER));
    press(&mut rt, &format!("{}-item3", keys::PICKER));
    assert_eq!(
        text_of(&rt, &format!("{}-name-0", keys::KIND)).as_deref(),
        Some("Pain point")
    );
    assert_eq!(
        text_of(&rt, &format!("{}-name-1", keys::RULE)).as_deref(),
        Some("Someone else decides")
    );
    assert!(
        rt.find(keys::RULE_ADD).is_none(),
        "nothing to add to a built-in"
    );

    // Duplicate: one of the person's, saved, shown, with Delete.
    press(&mut rt, keys::DUPLICATE);
    let own = saved(&path);
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].name, "Sales call copy");
    assert!(!own[0].is_built_in());
    assert_eq!(
        own[0].look_for,
        MeetingType::from_id("sales-call").look_for,
        "the same slots"
    );
    assert!(rt.find(keys::BUILT_IN).is_none());
    assert!(rt.find(keys::DELETE).is_some());
    assert!(rt.find(keys::KIND_ADD).is_some());
    // The built-in is unchanged.
    assert_eq!(
        types.find("sales-call").unwrap(),
        MeetingType::from_id("sales-call")
    );
}

#[test]
fn types_window_renames_and_edits_every_slot_of_an_own_type_and_saves_once_typing_pauses() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let types = types_saving(&path, Vec::new());
    let mut rt = window(types.clone());
    press(&mut rt, &format!("{}-button", keys::PICKER));
    press(&mut rt, &format!("{}-item3", keys::PICKER));
    press(&mut rt, keys::DUPLICATE);
    let id = saved(&path)[0].id.clone();

    // Rename: the name field has the cursor after Duplicate.
    select_all(&mut rt);
    type_text(&mut rt, "Retro");
    pause(&mut rt);
    assert_eq!(saved(&path)[0].name, "Retro");
    assert_eq!(
        text_of(&rt, &format!("{}-button", keys::PICKER)).as_deref(),
        Some("Retro")
    );

    // A kind to look for: Add kind puts the cursor in its name.
    press(&mut rt, keys::KIND_ADD);
    type_text(&mut rt, "Kudos");
    press(&mut rt, &format!("{}-description-0", keys::KIND));
    select_all(&mut rt);
    type_text(&mut rt, "Thanks one person gives another for their work.");
    pause(&mut rt);
    let kinds: Vec<(String, String)> = saved(&path)[0]
        .look_for
        .iter()
        .map(|l| (l.name.clone(), l.description.clone()))
        .collect();
    assert_eq!(
        kinds[0],
        (
            "Pain point".to_string(),
            "Thanks one person gives another for their work.".to_string()
        ),
        "the first kind's description retyped"
    );
    assert_eq!(kinds.last().unwrap().0, "Kudos");

    // A rule: named, a condition, at More alerts.
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "Blocker");
    let last = MeetingType::from_id("sales-call").alert_rules.len();
    press(&mut rt, &format!("{}-when-{last}", keys::RULE));
    type_text(&mut rt, "someone says they are blocked");
    press(&mut rt, &format!("{}-level-{last}/segment2", keys::RULE));
    pause(&mut rt);
    let rule = saved(&path)[0].alert_rules.last().cloned().unwrap();
    assert_eq!(
        (rule.name.as_str(), rule.when.as_str(), rule.level),
        ("Blocker", "someone says they are blocked", Level::More)
    );

    // The summary's sections: the first removed, one added.
    press(&mut rt, &format!("{}-remove-0", keys::SECTION));
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Shout-outs");
    pause(&mut rt);
    assert_eq!(
        saved(&path)[0].summary_sections,
        ["Needs", "Fit", "Next steps", "Shout-outs"]
    );
    assert_eq!(
        saved(&path)[0].id,
        id,
        "renamed and edited, still the same type"
    );
    assert_eq!(types.find(&id).unwrap(), saved(&path)[0]);
}

#[test]
fn types_window_deletes_an_own_type_on_the_second_press_and_shows_general() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let types = types_saving(&path, Vec::new());
    let mut rt = window(types.clone());
    press(&mut rt, keys::DUPLICATE);
    press(&mut rt, keys::DELETE);
    assert_eq!(saved(&path).len(), 1, "the first press only arms it");
    assert_eq!(text_of(&rt, keys::DELETE).as_deref(), Some("Delete?"));
    press(&mut rt, keys::DELETE);
    assert!(saved(&path).is_empty());
    assert!(types.own().1.is_empty());
    assert_eq!(
        text_of(&rt, &format!("{}-button", keys::PICKER)).as_deref(),
        Some("General")
    );
}

#[test]
fn types_window_add_buttons_stop_at_the_types_limits() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let mut rt = window(types_saving(&path, Vec::new()));
    press(&mut rt, keys::DUPLICATE);
    for n in 0..MeetingType::MAX_SECTIONS + 2 {
        if rt.find(&format!("{}-field-{n}", keys::SECTION)).is_none() {
            press(&mut rt, keys::SECTION_ADD);
            type_text(&mut rt, &format!("Section {n}"));
        }
    }
    pause(&mut rt);
    assert_eq!(
        saved(&path)[0].summary_sections.len(),
        MeetingType::MAX_SECTIONS
    );
    assert!(
        rt.find(&format!(
            "{}-field-{}",
            keys::SECTION,
            MeetingType::MAX_SECTIONS
        ))
        .is_none()
    );
}

/// The label of the element keyed `key`, or its text.
fn label_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.label.or(e.text))
}

/// The card's type menu lists the person's types after the built-ins; a
/// type picked there is the card's, takes its edits from the window, and
/// gives way to General once deleted.
#[test]
fn input_the_card_lists_own_types_and_follows_their_edits_and_deletion() {
    let mut own = MeetingType::from_id("one-on-one").duplicate();
    own.name = "Skip-level".into();
    let types = MeetingTypes::new(vec![own.clone()]);
    let opened = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = opened.clone();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_meeting_types(types.clone())
        .with_types_window(move || flag.store(true, std::sync::atomic::Ordering::SeqCst));
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));
    common::click(&mut rt, "setup-type-button");
    // The four built-ins, a separator, the person's, a separator, Edit.
    let labels: Vec<Option<String>> = (0..8)
        .map(|n| label_of(&rt, &format!("setup-type-item{n}")))
        .collect();
    let named = |n: &str| Some(n.to_string());
    assert_eq!(
        labels,
        [
            named("General"),
            named("1:1"),
            named("HR conversation"),
            named("Sales call"),
            None,
            named("Skip-level"),
            None,
            named("Edit Meeting Types…")
        ]
    );
    common::click(&mut rt, "setup-type-item5");
    assert_eq!(rt.state.setup_type(), own);
    assert_eq!(rt.state.next_setup().meeting_type, own);
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item7");
    assert!(
        opened.load(std::sync::atomic::Ordering::SeqCst),
        "Edit Meeting Types… opens the window"
    );

    // Edited in the window: the card's next meeting runs the new version.
    let mut edited = own.clone();
    edited.name = "Skip-level 1:1".into();
    edited.summary_sections = vec!["Team health".into()];
    types.set(vec![edited.clone()]);
    common::settle(&mut rt);
    assert_eq!(rt.state.next_setup().meeting_type, edited);
    assert_eq!(
        label_of(&rt, "setup-type-button").as_deref(),
        Some("Skip-level 1:1")
    );

    // Deleted: General.
    types.set(Vec::new());
    common::settle(&mut rt);
    assert_eq!(rt.state.next_setup().meeting_type, MeetingType::general());
}
