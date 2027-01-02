//! The Summary Formats window, by scripted input: a built-in format shown
//! read only, created from scratch or duplicated into a custom format,
//! renamed, edited in every field, sections reordered and removed, outcome
//! switches toggled, and deleted on the second press, each saved in
//! `settings.json`; and the new-meeting card's Summary picker following edits
//! and deletion.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::Path;

use attune_app::formats_window::{self, FormatsUi, keys};
use attune_app::offscreen;
use attune_app::screen::{SIZE, Ui};
use attune_app::settings::Settings;
use attune_app::summary_formats::SummaryFormats;
use attune_core::outcomes::SummaryFormat;
use attune_core::session::SessionSnapshot;
use attune_core::summary_formats::{CustomSummaryFormat, SummaryLength};
use rune::{Key, KeyEvent, Mods, Runtime};

fn frames(rt: &mut Runtime<FormatsUi>) {
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
    }
}

fn press(rt: &mut Runtime<FormatsUi>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(rt);
}

fn type_text(rt: &mut Runtime<FormatsUi>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Default::default(),
    });
}

fn select_all(rt: &mut Runtime<FormatsUi>) {
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ..Default::default()
        },
    });
}

fn pause(rt: &mut Runtime<FormatsUi>) {
    frames(rt);
    frames(rt);
}

fn text_of(rt: &Runtime<FormatsUi>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.text.or(e.label))
}

fn saved(path: &Path) -> Vec<CustomSummaryFormat> {
    Settings::load(path).summary_formats
}

fn formats_saving(path: &Path, own: Vec<CustomSummaryFormat>) -> SummaryFormats {
    let path = path.to_path_buf();
    SummaryFormats::new(own).saving(move |own| {
        let own = own.to_vec();
        Settings::update(&path, |s| s.summary_formats = own).unwrap();
    })
}

fn window(formats: SummaryFormats) -> Runtime<FormatsUi> {
    let mut rt = offscreen::runtime_of(
        FormatsUi::new(formats),
        formats_window::view,
        (formats_window::SIZE.0, 2_400.0),
        true,
    );
    rt.poll = formats_window::spec().poll;
    frames(&mut rt);
    rt
}

#[test]
fn formats_window_shows_built_in_read_only_and_duplicates_into_custom_format() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let formats = formats_saving(&path, Vec::new());
    let mut rt = window(formats.clone());

    // Standard first: built in, read only, no Delete or Add section.
    assert_eq!(
        text_of(&rt, &format!("{}-button", keys::PICKER)).as_deref(),
        Some("Standard")
    );
    assert!(rt.find(keys::BUILT_IN).is_some());
    assert!(rt.find(keys::DELETE).is_none());
    assert!(rt.find(keys::SECTION_ADD).is_none());
    assert!(rt.find(keys::INSTRUCTIONS).is_none());

    // Pick Brief from the picker: read only, showing In brief.
    press(&mut rt, &format!("{}-button", keys::PICKER));
    press(&mut rt, &format!("{}-item1", keys::PICKER));
    assert_eq!(
        text_of(&rt, &format!("{}-title-0", keys::SECTION)).as_deref(),
        Some("In brief")
    );
    assert!(rt.find(keys::DELETE).is_none());

    // Duplicate Brief: becomes a custom format, saved, editable, with Delete.
    press(&mut rt, keys::DUPLICATE);
    let own = saved(&path);
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].name, "Brief copy");
    assert_eq!(own[0].length, SummaryLength::Brief);
    assert_eq!(own[0].sections.len(), 1);
    assert_eq!(own[0].sections[0].title, "In brief");
    assert!(own[0].outcomes.action_items && !own[0].outcomes.decisions);
    assert!(rt.find(keys::BUILT_IN).is_none());
    assert!(rt.find(keys::DELETE).is_some());
    assert!(rt.find(keys::SECTION_ADD).is_some());
    assert_eq!(formats.find("brief"), Some(SummaryFormat::Brief));
}

#[test]
fn formats_window_creates_edits_reorders_sections_toggles_outcomes_and_saves_after_pause() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let formats = formats_saving(&path, Vec::new());
    let mut rt = window(formats.clone());

    // New creates a fresh custom format with Name focused.
    press(&mut rt, keys::NEW);
    let id = saved(&path)[0].id.clone();
    assert_eq!(saved(&path)[0].name, "New format");

    // Rename, set length to Detailed, add instructions.
    select_all(&mut rt);
    type_text(&mut rt, "Board memo");
    press(&mut rt, &format!("{}/segment2", keys::LENGTH));
    press(&mut rt, keys::INSTRUCTIONS);
    type_text(&mut rt, "Write for board members.");
    pause(&mut rt);

    // Add two sections, add focus note to the first, then move second up.
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Risks");
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Executive summary");
    press(&mut rt, &format!("{}-instructions-1", keys::SECTION));
    type_text(&mut rt, "Two sentences on outcome.");
    pause(&mut rt);

    press(&mut rt, &format!("{}-up-1", keys::SECTION));
    // Toggle Risks outcome on and Decisions off.
    press(&mut rt, keys::OUTCOME_RISKS);
    press(&mut rt, keys::OUTCOME_DECISIONS);

    let stored = saved(&path);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, id);
    assert_eq!(stored[0].name, "Board memo");
    assert_eq!(stored[0].length, SummaryLength::Detailed);
    assert_eq!(stored[0].instructions, "Write for board members.");
    let titles: Vec<&str> = stored[0]
        .sections
        .iter()
        .map(|s| s.title.as_str())
        .collect();
    assert_eq!(titles, ["Executive summary", "Risks"]);
    assert_eq!(
        stored[0].sections[0].instructions,
        "Two sentences on outcome."
    );
    assert!(!stored[0].outcomes.decisions);
    assert!(stored[0].outcomes.action_items);
    assert!(stored[0].outcomes.risks);

    // Remove the second section.
    press(&mut rt, &format!("{}-remove-1", keys::SECTION));
    assert_eq!(saved(&path)[0].sections.len(), 1);
    assert_eq!(saved(&path)[0].sections[0].title, "Executive summary");
    assert_eq!(
        formats.find(&id),
        Some(SummaryFormat::Custom(saved(&path)[0].clone()))
    );
}

#[test]
fn formats_window_deletes_custom_format_on_second_press_and_shows_standard() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let formats = formats_saving(&path, Vec::new());
    let mut rt = window(formats.clone());
    press(&mut rt, keys::NEW);
    press(&mut rt, keys::DELETE);
    assert_eq!(saved(&path).len(), 1, "first press only arms Delete");
    assert_eq!(text_of(&rt, keys::DELETE).as_deref(), Some("Delete?"));
    press(&mut rt, keys::DELETE);
    assert!(saved(&path).is_empty());
    assert!(formats.own().1.is_empty());
    assert_eq!(
        text_of(&rt, &format!("{}-button", keys::PICKER)).as_deref(),
        Some("Standard")
    );
}

#[test]
fn formats_window_add_section_stops_at_max_sections() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let mut rt = window(formats_saving(&path, Vec::new()));
    press(&mut rt, keys::NEW);
    for n in 0..CustomSummaryFormat::MAX_SECTIONS + 2 {
        press(&mut rt, keys::SECTION_ADD);
        if rt.find(&format!("{}-title-{n}", keys::SECTION)).is_some() {
            type_text(&mut rt, &format!("Section {n}"));
        }
    }
    pause(&mut rt);
    assert_eq!(
        saved(&path)[0].sections.len(),
        CustomSummaryFormat::MAX_SECTIONS
    );
    assert!(
        rt.find(&format!(
            "{}-title-{}",
            keys::SECTION,
            CustomSummaryFormat::MAX_SECTIONS
        ))
        .is_none()
    );
}

fn label_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.label.or(e.text))
}

#[test]
fn input_setup_card_lists_custom_formats_and_follows_edits_and_deletion() {
    let mut own = SummaryFormat::Brief.duplicate();
    own.name = "Exec brief".into();
    let formats = SummaryFormats::new(vec![own.clone()]);
    let opened = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = opened.clone();
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join(attune_app::settings::FILE);

    let ui = Ui::showing(SessionSnapshot::default())
        .with_summary_formats(formats.clone())
        .with_settings(settings.clone())
        .with_formats_window(move || flag.store(true, std::sync::atomic::Ordering::SeqCst));
    let mut rt = common::with_poll(offscreen::runtime(ui, SIZE));

    common::click(&mut rt, "setup-summary-format-button");
    // 4 built-ins, separator, custom format, separator, Edit Summary Formats…
    let labels: Vec<Option<String>> = (0..8)
        .map(|n| label_of(&rt, &format!("setup-summary-format-item{n}")))
        .collect();
    let named = |n: &str| Some(n.to_string());
    assert_eq!(
        labels,
        [
            named("Standard"),
            named("Brief"),
            named("Detailed"),
            named("Decisions and actions"),
            None,
            named("Exec brief"),
            None,
            named("Edit Summary Formats…"),
        ]
    );

    // Pick custom format: updates setup and saves its UUID in settings.json.
    common::click(&mut rt, "setup-summary-format-item5");
    assert_eq!(
        rt.state.setup_summary_format(),
        SummaryFormat::Custom(own.clone())
    );
    assert_eq!(
        rt.state.next_setup().summary_format,
        SummaryFormat::Custom(own.clone())
    );
    assert_eq!(
        Settings::load(&settings).summary_format.as_deref(),
        Some(own.id.as_str())
    );

    // Edit Summary Formats… opens the editor window.
    common::click(&mut rt, "setup-summary-format-button");
    common::click(&mut rt, "setup-summary-format-item7");
    assert!(opened.load(std::sync::atomic::Ordering::SeqCst));

    // Next launch restores the remembered custom format from settings.json.
    let relaunched = Ui::showing(SessionSnapshot::default())
        .with_summary_formats(formats.clone())
        .with_settings(settings.clone());
    assert_eq!(
        relaunched.next_setup().summary_format,
        SummaryFormat::Custom(own.clone())
    );

    // Edited in the window: setup card takes the updated definition.
    let mut edited = own.clone();
    edited.name = "Board brief".into();
    edited.instructions = "Keep under 5 lines.".into();
    formats.set(vec![edited.clone()]);
    common::settle(&mut rt);
    assert_eq!(
        rt.state.next_setup().summary_format,
        SummaryFormat::Custom(edited.clone())
    );
    assert_eq!(
        label_of(&rt, "setup-summary-format-button").as_deref(),
        Some("Board brief")
    );

    // Deleted in the window: setup card falls back to Standard, and relaunch
    // with the stale UUID falls back to Standard too.
    formats.set(Vec::new());
    common::settle(&mut rt);
    assert_eq!(
        rt.state.next_setup().summary_format,
        SummaryFormat::Standard
    );
    let after_delete = Ui::showing(SessionSnapshot::default())
        .with_summary_formats(formats)
        .with_settings(settings);
    assert_eq!(
        after_delete.next_setup().summary_format,
        SummaryFormat::Standard
    );
}

/// Clicks `key` advancing only a single short frame (well under `DRAFT_DELAY`).
fn press_immediately(rt: &mut Runtime<FormatsUi>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 120.0);
}

#[test]
fn formats_window_saves_pending_draft_on_close_and_drop_before_draft_delay() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let formats = formats_saving(&path, Vec::new());
    let mut rt = window(formats.clone());

    press(&mut rt, keys::NEW);
    select_all(&mut rt);
    type_text(&mut rt, "Closing fast");
    // Advance only one short frame (well under DRAFT_DELAY = 0.25s).
    rt.frame(1.0 / 120.0);
    assert_eq!(
        saved(&path)[0].name,
        "New format",
        "draft should still be unsaved before DRAFT_DELAY elapses"
    );

    // Window close / quit hook (`App::on_close` / `App::on_quit`) flushes immediately.
    rt.update_if(|ui, tx| {
        formats_window::on_close(ui, tx);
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
        "dropping FormatsUi must flush pending draft before DRAFT_DELAY ends"
    );
}

#[test]
fn formats_window_typing_then_immediate_switch_reorder_or_remove_keeps_edit() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(attune_app::settings::FILE);
    let formats = formats_saving(&path, Vec::new());
    let mut rt = window(formats.clone());

    press(&mut rt, keys::NEW);
    select_all(&mut rt);
    type_text(&mut rt, "Switched fast");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].name, "New format");

    // Switching to another format before DRAFT_DELAY must save the pending edit.
    press_immediately(&mut rt, &format!("{}-button", keys::PICKER));
    press_immediately(&mut rt, &format!("{}-item0", keys::PICKER));
    assert_eq!(
        saved(&path)[0].name,
        "Switched fast",
        "switching formats must flush pending draft before DRAFT_DELAY ends"
    );

    // Switch back to the custom format (item 5 after 4 built-ins + separator).
    press(&mut rt, &format!("{}-button", keys::PICKER));
    press(&mut rt, &format!("{}-item5", keys::PICKER));

    // Add two sections and let them save.
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Alpha");
    press(&mut rt, keys::SECTION_ADD);
    type_text(&mut rt, "Beta");
    pause(&mut rt);

    // Type into section 1 and immediately move it up before DRAFT_DELAY.
    press_immediately(&mut rt, &format!("{}-title-1", keys::SECTION));
    type_text(&mut rt, " draft");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].sections[1].title, "Beta");
    press_immediately(&mut rt, &format!("{}-up-1", keys::SECTION));
    let current = saved(&path);
    let titles: Vec<&str> = current[0]
        .sections
        .iter()
        .map(|s| s.title.as_str())
        .collect();
    assert_eq!(titles, ["Beta draft", "Alpha"]);

    // Type into section 1 ("Alpha") and immediately remove section 0 before DRAFT_DELAY.
    press_immediately(&mut rt, &format!("{}-title-1", keys::SECTION));
    type_text(&mut rt, " kept");
    rt.frame(1.0 / 120.0);
    assert_eq!(saved(&path)[0].sections[1].title, "Alpha");
    press_immediately(&mut rt, &format!("{}-remove-0", keys::SECTION));
    let current = saved(&path);
    let titles: Vec<&str> = current[0]
        .sections
        .iter()
        .map(|s| s.title.as_str())
        .collect();
    assert_eq!(titles, ["Alpha kept"]);
}
