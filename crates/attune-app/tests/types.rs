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
use attune_app::summary_formats::SummaryFormats;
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
    window_with_formats(types, SummaryFormats::default())
}

fn window_with_formats(types: MeetingTypes, formats: SummaryFormats) -> Runtime<TypesUi> {
    let mut rt = offscreen::runtime_of(
        TypesUi::new(types, formats),
        types_window::view,
        (types_window::SIZE.0, 2_800.0),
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
    // The seven built-ins, a separator, the person's, a separator, Edit.
    let labels: Vec<Option<String>> = (0..11)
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
            named("Interview"),
            named("Team sync"),
            named("Project review"),
            None,
            named("Skip-level"),
            None,
            named("Edit Meeting Types…")
        ]
    );
    common::click(&mut rt, "setup-type-item8");
    assert_eq!(rt.state.setup_type(), own);
    assert_eq!(rt.state.next_setup().meeting_type, own);
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item10");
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

#[test]
fn input_setup_card_applies_type_templates_and_never_overwrites_user_or_calendar_agenda() {
    use attune_app::events::{Access, Event, EventStore, Events};
    use attune_app::summary_formats::SummaryFormats;
    use attune_core::date::Timestamp;
    use attune_core::language::Language;
    use attune_core::library::{LibrarySnapshot, Project};
    use attune_core::meeting::Origin;
    use attune_core::meeting_types::AgendaTemplate;
    use attune_core::outcomes::SummaryFormat;
    use attune_core::projects::{CaptureDefaults, Source};
    use attune_core::summary_formats::{CustomSummaryFormat, IncludedOutcomes, SummaryLength};
    use attune_core::terms::Terms;

    struct FakeCalendar(Vec<Event>);
    impl EventStore for FakeCalendar {
        fn access(&mut self) -> Access {
            Access::Granted
        }
        fn events(&mut self, _: Timestamp, _: Timestamp) -> Result<Vec<Event>, String> {
            Ok(self.0.clone())
        }
    }

    let custom_fmt = CustomSummaryFormat::new(
        "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f".into(),
        "Exec brief",
        SummaryLength::Brief,
        "Short bullets.",
        Vec::new(),
        IncludedOutcomes::default(),
    );
    let formats = SummaryFormats::new(vec![custom_fmt.clone()]);

    let type_a = MeetingType::new(
        "type-a".into(),
        "Weekly sync",
        Vec::new(),
        Vec::new(),
        Vec::new(),
    )
    .with_default_summary_format(Some(&custom_fmt.id))
    .with_default_agenda(vec![
        AgendaTemplate::new("Wins", Some("highlights shared")),
        AgendaTemplate::new("Blockers", None),
    ]);
    let type_b = MeetingType::new(
        "type-b".into(),
        "Deep dive",
        Vec::new(),
        Vec::new(),
        Vec::new(),
    )
    .with_default_summary_format(Some("detailed"))
    .with_default_agenda(vec![AgendaTemplate::new("Architecture", Some("tradeoffs"))]);
    let type_missing_fmt = MeetingType::new(
        "type-missing-fmt".into(),
        "Missing fmt",
        Vec::new(),
        Vec::new(),
        Vec::new(),
    )
    .with_default_summary_format(Some("deleted-format-id"));

    let types = MeetingTypes::new(vec![
        type_a.clone(),
        type_b.clone(),
        type_missing_fmt.clone(),
    ]);

    let project_id = uuid::Uuid::new_v4();
    let project = Project {
        id: project_id,
        name: "Platform".into(),
        instructions: String::new(),
        terms: Terms::default(),
        defaults: Some(CaptureDefaults {
            language: Language::English,
            source: Source::Microphone,
            meeting_type: Some(type_a.id.clone()),
            live_map: Some(true),
        }),
        origin: Origin::Attune,
    };

    let calendar_event = Event {
        title: "Customer call".into(),
        start: Timestamp::parse(attune_app::scenes::TODAY).unwrap(),
        end: Timestamp::parse(attune_app::scenes::TODAY)
            .unwrap()
            .shifted(1_800),
        notes: "- Contract renewal\n- Launch plan".into(),
        all_day: false,
    };
    let events = Events::spawn(move || Box::new(FakeCalendar(vec![calendar_event]))).unwrap();

    let mut ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(attune_app::scenes::calendar())
        .with_meeting_types(types)
        .with_summary_formats(formats)
        .with_events(events);
    ui.open_more();
    let mut catalog = LibrarySnapshot::default();
    catalog.projects = std::sync::Arc::from([project]);
    ui.show_library(catalog);

    let mut rt = common::with_poll(offscreen::runtime(ui, (SIZE.0, 1_400.0)));

    // Pick Weekly sync (item 8): applies custom default summary format & starter agenda.
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item8");
    assert_eq!(
        rt.state.setup_summary_format(),
        SummaryFormat::Custom(custom_fmt.clone())
    );
    let agenda = rt.state.next_setup().agenda;
    assert_eq!(agenda.len(), 2);
    assert_eq!(agenda[0].topic, "Wins");
    assert_eq!(agenda[0].done_when.as_deref(), Some("highlights shared"));
    assert_eq!(agenda[1].topic, "Blockers");
    assert_eq!(agenda[1].done_when, None);

    // Manual format selection overrides the type's default summary format.
    common::click(&mut rt, "setup-summary-format-button");
    common::click(&mut rt, "setup-summary-format-item1"); // Brief
    assert_eq!(rt.state.setup_summary_format(), SummaryFormat::Brief);

    // Switch to Deep dive (item 9) while starter agenda is unmodified: replaces starter agenda & applies Detailed.
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item9");
    assert_eq!(rt.state.setup_summary_format(), SummaryFormat::Detailed);
    let agenda = rt.state.next_setup().agenda;
    assert_eq!(agenda.len(), 1);
    assert_eq!(agenda[0].topic, "Architecture");
    assert_eq!(agenda[0].done_when.as_deref(), Some("tradeoffs"));

    // Switch to type with deleted/unknown default_summary_format (item 10): keeps Detailed format, clears unmodified starter agenda.
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item10");
    assert_eq!(rt.state.setup_summary_format(), SummaryFormat::Detailed);
    assert!(rt.state.next_setup().agenda.is_empty());

    // Project capture defaults specify type_a and leave summary format unset -> applies type_a's default_summary_format.
    common::click(&mut rt, "setup-project-button");
    common::click(&mut rt, "setup-project-item2");
    assert_eq!(rt.state.setup_type(), type_a);
    assert_eq!(
        rt.state.setup_summary_format(),
        SummaryFormat::Custom(custom_fmt.clone())
    );
    assert_eq!(rt.state.next_setup().agenda.len(), 2);

    // User edits the starter agenda -> switching to Deep dive must NOT overwrite it.
    common::click(&mut rt, "agenda-topic-field-0");
    rt.key(KeyEvent {
        key: Key::Text(" updated".into()),
        mods: Default::default(),
    });
    common::settle(&mut rt);
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item9");
    let agenda = rt.state.next_setup().agenda;
    assert_eq!(agenda.len(), 2);
    assert_eq!(agenda[0].topic, "Wins updated");
    assert_eq!(agenda[1].topic, "Blockers");

    // Load agenda from Calendar -> switching to Weekly sync must NOT overwrite Calendar items.
    common::click(&mut rt, attune_app::screen::keys::SETUP_FROM_CALENDAR);
    for _ in 0..200 {
        rt.frame(common::FRAME);
        if rt
            .state
            .next_setup()
            .agenda
            .first()
            .is_some_and(|a| a.topic == "Contract renewal")
        {
            common::settle(&mut rt);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rt.state.next_setup().agenda[0].topic, "Contract renewal");
    common::click(&mut rt, "setup-type-button");
    common::click(&mut rt, "setup-type-item8");
    let agenda = rt.state.next_setup().agenda;
    assert_eq!(agenda.len(), 2);
    assert_eq!(agenda[0].topic, "Contract renewal");
    assert_eq!(agenda[1].topic, "Launch plan");
}

#[test]
fn legacy_settings_json_without_type_template_fields_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(attune_app::settings::FILE);
    std::fs::write(
        &path,
        r#"{
  "meeting_types": [
    {
      "id": "custom-old",
      "name": "Old custom",
      "look_for": [{"name": "Note", "description": "Any note"}],
      "alert_rules": [],
      "summary_sections": ["Recap"]
    }
  ]
}"#,
    )
    .unwrap();
    let loaded = Settings::load(&path);
    assert_eq!(loaded.meeting_types.len(), 1);
    assert_eq!(loaded.meeting_types[0].id, "custom-old");
    assert_eq!(loaded.meeting_types[0].default_summary_format, None);
    assert!(loaded.meeting_types[0].default_agenda.is_empty());
}

#[test]
fn types_window_creates_blank_type_reorders_rows_and_edits_templates() {
    use attune_core::summary_formats::{CustomSummaryFormat, IncludedOutcomes, SummaryLength};

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let types = types_saving(&path, Vec::new());
    let custom_fmt = CustomSummaryFormat::new(
        "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f".into(),
        "Board memo",
        SummaryLength::Detailed,
        "",
        Vec::new(),
        IncludedOutcomes::default(),
    );
    let formats = SummaryFormats::new(vec![custom_fmt.clone()]);
    let mut rt = window_with_formats(types.clone(), formats);

    // New creates a blank editable type with name focused.
    press(&mut rt, keys::NEW);
    let own = saved(&path);
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].name, "Untitled type");
    assert_eq!(own[0].default_summary_format, None);
    assert!(own[0].default_agenda.is_empty());

    select_all(&mut rt);
    type_text(&mut rt, "Design review");
    pause(&mut rt);

    // Pick custom default summary format: None (0), sep (1), 4 built-ins (2..=5), sep (6), custom (7).
    press(&mut rt, &format!("{}-button", keys::DEFAULT_FORMAT));
    press(&mut rt, &format!("{}-item7", keys::DEFAULT_FORMAT));
    assert_eq!(
        saved(&path)[0].default_summary_format.as_deref(),
        Some(custom_fmt.id.as_str())
    );
    assert_eq!(
        text_of(&rt, &format!("{}-button", keys::DEFAULT_FORMAT)).as_deref(),
        Some("Board memo")
    );

    // Add two look-for kinds and reorder them.
    press(&mut rt, keys::KIND_ADD);
    type_text(&mut rt, "First kind");
    press(&mut rt, keys::KIND_ADD);
    type_text(&mut rt, "Second kind");
    pause(&mut rt);
    press(&mut rt, &format!("{}-up-1", keys::KIND));
    let current = saved(&path);
    let kind_names: Vec<&str> = current[0]
        .look_for
        .iter()
        .map(|k| k.name.as_str())
        .collect();
    assert_eq!(kind_names, ["Second kind", "First kind"]);

    // Add two alert rules and reorder them.
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "First rule");
    press(&mut rt, &format!("{}-when-0", keys::RULE));
    type_text(&mut rt, "first condition");
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "Second rule");
    press(&mut rt, &format!("{}-when-1", keys::RULE));
    type_text(&mut rt, "second condition");
    pause(&mut rt);
    press(&mut rt, &format!("{}-down-0", keys::RULE));
    let current = saved(&path);
    let rule_names: Vec<&str> = current[0]
        .alert_rules
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(rule_names, ["Second rule", "First rule"]);

    // Add two summary sections and reorder them.
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "First section");
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Second section");
    pause(&mut rt);
    press(&mut rt, &format!("{}-up-1", keys::SECTION));
    assert_eq!(
        saved(&path)[0].summary_sections,
        ["Second section", "First section"]
    );

    // Add two starter agenda items, edit done-when, reorder, and remove.
    press(&mut rt, keys::AGENDA_ADD);
    type_text(&mut rt, "Open critiques");
    press(&mut rt, &format!("{}-done-0", keys::AGENDA));
    type_text(&mut rt, "all mocks reviewed");
    press(&mut rt, keys::AGENDA_ADD);
    type_text(&mut rt, "Sign-off");
    pause(&mut rt);
    press(&mut rt, &format!("{}-up-1", keys::AGENDA));
    let agenda = &saved(&path)[0].default_agenda;
    assert_eq!(agenda.len(), 2);
    assert_eq!(agenda[0].topic, "Sign-off");
    assert_eq!(agenda[0].done_when, None);
    assert_eq!(agenda[1].topic, "Open critiques");
    assert_eq!(agenda[1].done_when.as_deref(), Some("all mocks reviewed"));

    press(&mut rt, &format!("{}-remove-0", keys::AGENDA));
    assert_eq!(saved(&path)[0].default_agenda.len(), 1);
    assert_eq!(saved(&path)[0].default_agenda[0].topic, "Open critiques");

    // Reset default summary format back to None.
    press(&mut rt, &format!("{}-button", keys::DEFAULT_FORMAT));
    press(&mut rt, &format!("{}-item0", keys::DEFAULT_FORMAT));
    assert_eq!(saved(&path)[0].default_summary_format, None);
}

/// Clicks `key` advancing only a single short frame (well under `DRAFT_DELAY`).
fn press_immediately(rt: &mut Runtime<TypesUi>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 120.0);
}

#[test]
fn types_window_saves_pending_draft_on_close_before_draft_delay() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let types = types_saving(&path, Vec::new());
    let mut rt = window(types.clone());

    press(&mut rt, keys::NEW);
    select_all(&mut rt);
    type_text(&mut rt, "Closing fast");
    // Advance only one short frame (well under DRAFT_DELAY = 0.25s).
    rt.frame(1.0 / 120.0);
    assert_eq!(
        saved(&path)[0].name,
        "Untitled type",
        "draft should still be unsaved before DRAFT_DELAY elapses"
    );

    // Window close hook (`App::on_close`) flushes the pending draft immediately.
    rt.update_if(|ui, tx| {
        types_window::on_close(ui, tx);
        true
    });
    assert_eq!(
        saved(&path)[0].name,
        "Closing fast",
        "App::on_close must save pending draft before DRAFT_DELAY ends"
    );

    // Typing again and dropping the window straight away also flushes the draft.
    select_all(&mut rt);
    type_text(&mut rt, "Dropped fast");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].name, "Closing fast");
    drop(rt);
    assert_eq!(
        saved(&path)[0].name,
        "Dropped fast",
        "dropping TypesUi must also flush pending draft before DRAFT_DELAY ends"
    );
}

#[test]
fn types_window_typing_then_immediate_move_or_remove_keeps_text_on_right_row() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let types = types_saving(&path, Vec::new());
    let mut rt = window(types.clone());

    press(&mut rt, keys::NEW);

    // Look-for kinds: type into row 1 and immediately move it up before DRAFT_DELAY.
    press(&mut rt, keys::KIND_ADD);
    type_text(&mut rt, "Alpha");
    press(&mut rt, keys::KIND_ADD);
    type_text(&mut rt, "Beta");
    pause(&mut rt);

    press_immediately(&mut rt, &format!("{}-name-1", keys::KIND));
    type_text(&mut rt, " draft");
    rt.frame(1.0 / 120.0);
    // Confirm draft is not yet saved before moving.
    assert_eq!(saved(&path)[0].look_for[1].name, "Beta");
    press_immediately(&mut rt, &format!("{}-up-1", keys::KIND));
    let current = saved(&path);
    let kind_names: Vec<&str> = current[0]
        .look_for
        .iter()
        .map(|k| k.name.as_str())
        .collect();
    assert_eq!(kind_names, ["Beta draft", "Alpha"]);

    // Type into row 1 ("Alpha") and immediately remove row 0 ("Beta draft") before DRAFT_DELAY.
    press_immediately(&mut rt, &format!("{}-name-1", keys::KIND));
    type_text(&mut rt, " kept");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].look_for[1].name, "Alpha");
    press_immediately(&mut rt, &format!("{}-remove-0", keys::KIND));
    let current = saved(&path);
    let kind_names: Vec<&str> = current[0]
        .look_for
        .iter()
        .map(|k| k.name.as_str())
        .collect();
    assert_eq!(kind_names, ["Alpha kept"]);

    // Starter agenda: type into row 0 and immediately move down, then type into
    // row 0 and immediately remove row 0 without bleeding into row 1.
    press(&mut rt, keys::AGENDA_ADD);
    type_text(&mut rt, "Topic A");
    press(&mut rt, keys::AGENDA_ADD);
    type_text(&mut rt, "Topic B");
    pause(&mut rt);

    press_immediately(&mut rt, &format!("{}-topic-0", keys::AGENDA));
    type_text(&mut rt, " edited");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].default_agenda[0].topic, "Topic A");
    press_immediately(&mut rt, &format!("{}-down-0", keys::AGENDA));
    let current = saved(&path);
    let topics: Vec<&str> = current[0]
        .default_agenda
        .iter()
        .map(|a| a.topic.as_str())
        .collect();
    assert_eq!(topics, ["Topic B", "Topic A edited"]);

    press_immediately(&mut rt, &format!("{}-topic-0", keys::AGENDA));
    type_text(&mut rt, " doomed");
    rt.frame(1.0 / 120.0);
    press_immediately(&mut rt, &format!("{}-remove-0", keys::AGENDA));
    let current = saved(&path);
    let topics: Vec<&str> = current[0]
        .default_agenda
        .iter()
        .map(|a| a.topic.as_str())
        .collect();
    assert_eq!(topics, ["Topic A edited"]);

    // Alert rules: type into row 1's name and immediately move up before DRAFT_DELAY.
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "Rule 1");
    press(&mut rt, &format!("{}-when-0", keys::RULE));
    type_text(&mut rt, "cond 1");
    press(&mut rt, keys::RULE_ADD);
    type_text(&mut rt, "Rule 2");
    press(&mut rt, &format!("{}-when-1", keys::RULE));
    type_text(&mut rt, "cond 2");
    pause(&mut rt);

    press_immediately(&mut rt, &format!("{}-name-1", keys::RULE));
    type_text(&mut rt, " live");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].alert_rules[1].name, "Rule 2");
    press_immediately(&mut rt, &format!("{}-up-1", keys::RULE));
    let current = saved(&path);
    let rule_names: Vec<&str> = current[0]
        .alert_rules
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(rule_names, ["Rule 2 live", "Rule 1"]);

    // Summary sections: type into row 1 and immediately move up before DRAFT_DELAY.
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Sec 1");
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Sec 2");
    pause(&mut rt);

    press_immediately(&mut rt, &format!("{}-field-1", keys::SECTION));
    type_text(&mut rt, " live");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].summary_sections[1], "Sec 2");
    press_immediately(&mut rt, &format!("{}-up-1", keys::SECTION));
    assert_eq!(saved(&path)[0].summary_sections, ["Sec 2 live", "Sec 1"]);
}
