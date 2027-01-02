//! Golden screenshots: the screen's scenes rendered offscreen and compared
//! with the reference PNGs in `tests/golden/`.
//!
//! - `ATTUNE_UPDATE_GOLDENS=1` rewrites the references instead of comparing.
//!   Any change to what the window draws updates them in the same PR, and
//!   every changed image is looked at before it is committed (AGENTS.md).
//! - Without a GPU adapter the tests skip, unless `ATTUNE_REQUIRE_GPU` is set
//!   (CI sets it).
//! - A mismatch writes the render next to the reference as
//!   `<name>.actual.png` (ignored by git) and fails with the pixel count.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::PathBuf;

use attune_agents::MapSnapshot;
use attune_app::formats_window::{self, FormatsUi};
use attune_app::meters::Meters;
use attune_app::mini::{self, MiniUi};
use attune_app::offscreen;
use attune_app::scenes;
use attune_app::screen::SIZE;
use attune_app::settings_window::{self, SettingsUi, Tab};
use attune_app::types_window::{self, TypesUi};
use attune_app::updates::{Asked, Install, Release, Status, Version};
use attune_core::config::{self, REQUIRE_GPU, UPDATE_GOLDENS};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn read_png(path: &std::path::Path) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    pixels.truncate(info.buffer_size());
    (info.width, info.height, pixels)
}

fn check_golden(scene: &str) {
    check_golden_in(scene, true);
    check_golden_in(scene, false);
}

fn check_golden_in(scene: &str, dark: bool) {
    let name = format!("{scene}-{}", if dark { "dark" } else { "light" });
    check_render(&name, &mut common::scene_in(scene, dark), SIZE);
}

/// Renders `rt` at `size` and compares it with the golden `name`.
fn check_render<S: 'static>(name: &str, rt: &mut rune::Runtime<S>, size: (f32, f32)) {
    let Some(gpu) = offscreen::gpu() else {
        assert!(
            !config::flag(REQUIRE_GPU),
            "golden {name}: no GPU adapter, and {REQUIRE_GPU} is set"
        );
        eprintln!("skipping golden {name}: no GPU adapter");
        return;
    };
    let (width, height, pixels) = offscreen::draw(&gpu, rt, size);
    let path = golden_dir().join(format!("{name}.png"));
    let actual = golden_dir().join(format!("{name}.actual.png"));
    if config::flag(UPDATE_GOLDENS) {
        rune::render::write_png(&path, width, height, &pixels).unwrap();
        return;
    }
    assert!(
        path.exists(),
        "{} is missing; run with {UPDATE_GOLDENS}=1 and look at it",
        path.display()
    );
    let (golden_width, golden_height, golden) = read_png(&path);
    assert_eq!(
        (golden_width, golden_height),
        (width, height),
        "{name}: size changed"
    );
    // GPU drivers differ in the last bits of blending and glyph coverage; a
    // layout or colour change moves far more than this.
    let differing = pixels
        .chunks(4)
        .zip(golden.chunks(4))
        .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 12))
        .count();
    let limit = (width * height) as usize / 500;
    if differing > limit {
        rune::render::write_png(&actual, width, height, &pixels).unwrap();
        panic!(
            "{name}: {differing} pixels differ (limit {limit}); render at {}",
            actual.display()
        );
    }
}

#[test]
fn golden_idle_scene() {
    check_golden("idle");
}

#[test]
fn golden_recording_scene() {
    check_golden("recording");
}

#[test]
fn golden_scrolled_up_scene() {
    check_golden("scrolled-up");
}

#[test]
fn golden_side_panel_scene() {
    check_golden("side-panel");
}

#[test]
fn golden_live_map_scene() {
    check_golden("live-map");
}

#[test]
fn golden_live_map_agenda_scene() {
    check_golden("live-map-agenda");
}

#[test]
fn golden_topics_scene() {
    check_golden("topics");
}

#[test]
fn golden_meeting_topics_scene() {
    check_golden("meeting-topics");
}

#[test]
fn golden_projects_scene() {
    check_golden("projects");
}

#[test]
fn golden_new_project_scene() {
    check_golden("new-project");
}

#[test]
fn golden_meeting_project_scene() {
    check_golden("meeting-project");
}

#[test]
fn golden_setup_project_menu_scene() {
    check_golden("setup-project-menu");
}

#[test]
fn golden_recording_titled_scene() {
    check_golden("recording-titled");
}

#[test]
fn golden_meeting_loops_scene() {
    check_golden("meeting-loops");
}

#[test]
fn golden_swift_meeting_scene() {
    check_golden("swift-meeting");
}

#[test]
fn golden_meeting_outcomes_scene() {
    check_golden("meeting-outcomes");
}

#[test]
fn golden_long_outcomes_writing_scene() {
    check_golden("long-outcomes-writing");
}

#[test]
fn golden_long_outcomes_missing_scene() {
    check_golden("long-outcomes-missing");
}

#[test]
fn golden_outcome_menu_scene() {
    check_golden("outcome-menu");
}

#[test]
fn golden_outcome_rewrite_scene() {
    check_golden("outcome-rewrite");
}

#[test]
fn golden_outcome_make_action_scene() {
    check_golden("outcome-make-action");
}

#[test]
fn golden_outcome_action_menu_scene() {
    check_golden("outcome-action-menu");
}

#[test]
fn golden_reminders_sent_scene() {
    check_golden("reminders-sent");
}

#[test]
fn golden_reminders_again_scene() {
    check_golden("reminders-again");
}

#[test]
fn golden_reminders_refused_scene() {
    check_golden("reminders-refused");
}

#[test]
fn golden_summary_formats_scene() {
    check_golden("summary-formats");
}

#[test]
fn golden_meeting_type_menu_scene() {
    check_golden("meeting-type-menu");
}

#[test]
fn golden_meeting_summary_empty_scene() {
    check_golden("meeting-summary-empty");
}

#[test]
fn golden_summary_rewriting_scene() {
    check_golden("summary-rewriting");
}

#[test]
fn golden_carried_over_edit_scene() {
    check_golden("carried-over-edit");
}

#[test]
fn golden_loop_menu_scene() {
    check_golden("loop-menu");
}

#[test]
fn golden_meeting_summary_scene() {
    check_golden("meeting-summary");
}

#[test]
fn golden_summary_editing_scene() {
    check_golden("summary-editing");
}

#[test]
fn golden_summary_history_scene() {
    check_golden("summary-history");
}

#[test]
fn golden_summary_version_scene() {
    check_golden("summary-version");
}

#[test]
fn golden_summary_again_scene() {
    check_golden("summary-again");
}

#[test]
fn golden_live_map_download_scene() {
    check_golden("live-map-download");
}

#[test]
fn golden_import_recordings_scene() {
    check_golden("import-recordings");
}

#[test]
fn golden_importing_scene() {
    check_golden("importing");
}

#[test]
fn golden_import_failed_scene() {
    check_golden("import-failed");
}

#[test]
fn golden_meeting_transcribing_scene() {
    check_golden("meeting-transcribing");
}

#[test]
fn golden_meeting_setup_scene() {
    check_golden("meeting-setup");
}

#[test]
fn golden_meeting_setup_more_scene() {
    check_golden("meeting-setup-more");
}

#[test]
fn golden_setup_calendar_refused_scene() {
    check_golden("setup-calendar-refused");
}

#[test]
fn golden_setup_calendar_none_scene() {
    check_golden("setup-calendar-none");
}

#[test]
fn golden_setup_calendar_one_scene() {
    check_golden("setup-calendar-one");
}

#[test]
fn golden_setup_calendar_several_scene() {
    check_golden("setup-calendar-several");
}

#[test]
fn golden_continue_sheet_scene() {
    check_golden("continue-sheet");
}

#[test]
fn golden_continue_sheet_language_scene() {
    check_golden("continue-sheet-language");
}

#[test]
fn golden_transcribe_again_scene() {
    check_golden("transcribe-again");
}

#[test]
fn golden_transcribe_again_corrected_scene() {
    check_golden("transcribe-again-corrected");
}

#[test]
fn golden_continue_sheet_corrected_scene() {
    check_golden("continue-sheet-corrected");
}

#[test]
fn golden_passage_correct_scene() {
    check_golden("passage-correct");
}

#[test]
fn golden_alerts_scene() {
    check_golden("alerts");
}

#[test]
fn golden_alerts_tab_scene() {
    check_golden("alerts-tab");
}

#[test]
fn golden_alert_notice_scene() {
    check_golden("alert-notice");
}

#[test]
fn golden_paused_scene() {
    check_golden("paused");
}

#[test]
fn golden_call_scene() {
    check_golden("call");
}

#[test]
fn golden_meeting_scene() {
    check_golden("meeting");
}

#[test]
fn golden_meeting_more_menu_scene() {
    check_golden("meeting-more-menu");
}

#[test]
fn golden_export_menu_scene() {
    check_golden("export-menu");
}

#[test]
fn golden_export_menu_unavailable_scene() {
    check_golden("export-menu-unavailable");
}

#[test]
fn golden_audio_exporting_scene() {
    check_golden("audio-exporting");
}

#[test]
fn golden_audio_exported_scene() {
    check_golden("audio-exported");
}

#[test]
fn golden_title_suggestion_scene() {
    check_golden("title-suggestion");
}

#[test]
fn golden_live_more_menu_scene() {
    check_golden("live-more-menu");
}

#[test]
fn golden_voice_menu_scene() {
    check_golden("voice-menu");
}

#[test]
fn golden_live_speakers_scene() {
    check_golden("live-speakers");
}

#[test]
fn golden_live_rename_scene() {
    check_golden("live-rename");
}

#[test]
fn golden_crowded_scene() {
    check_golden("crowded");
}

#[test]
fn golden_search_scene() {
    check_golden("search");
}

#[test]
fn golden_downloading_scene() {
    check_golden("downloading");
}

#[test]
fn golden_download_failed_scene() {
    check_golden("download-failed");
}

fn check_types(name: &str, ui: impl Fn() -> TypesUi) {
    for dark in [true, false] {
        let name = format!("{name}-{}", if dark { "dark" } else { "light" });
        let mut rt = offscreen::runtime_of(ui(), types_window::view, types_window::SIZE, dark);
        check_render(&name, &mut rt, types_window::SIZE);
    }
}

/// The Meeting Types window showing a built-in type: read only, its slots
/// as text, Duplicate.
#[test]
fn golden_types_built_in() {
    check_types("types-built-in", || {
        let mut ui = TypesUi::new(scenes::own_meeting_types(), scenes::own_summary_formats());
        ui.select("sales-call");
        ui
    });
}

/// The window showing one of the person's types: every slot a field, Add
/// in each section, New, Duplicate and Delete.
#[test]
fn golden_types_own() {
    check_types("types-own", || {
        let mut ui = TypesUi::new(scenes::own_meeting_types(), scenes::own_summary_formats());
        ui.select(scenes::BOARD_REVIEW);
        ui
    });
}

/// One of the person's types with nothing in its slots yet, and Delete
/// armed.
#[test]
fn golden_types_own_empty() {
    check_types("types-own-empty", || {
        let mut ui = TypesUi::new(scenes::own_meeting_types(), scenes::own_summary_formats());
        ui.select("2c9a4e71-5d3b-4f08-b1e6-8a7c0d2f4e95");
        ui.delete();
        ui
    });
}

/// The type picker open: the built-in types, then the person's.
#[test]
fn golden_types_picker() {
    check_types("types-picker", || {
        let mut ui = TypesUi::new(scenes::own_meeting_types(), scenes::own_summary_formats());
        ui.select(scenes::BOARD_REVIEW);
        ui.open_picker();
        ui
    });
}

#[test]
fn golden_setup_type_menu_scene() {
    check_golden("setup-type-menu");
}

#[test]
fn golden_setup_format_menu_scene() {
    check_golden("setup-format-menu");
}

fn check_formats(name: &str, ui: impl Fn() -> FormatsUi) {
    for dark in [true, false] {
        let name = format!("{name}-{}", if dark { "dark" } else { "light" });
        let mut rt = offscreen::runtime_of(ui(), formats_window::view, formats_window::SIZE, dark);
        check_render(&name, &mut rt, formats_window::SIZE);
    }
}

/// The Summary Formats window showing a built-in format: read only, Built in
/// tag, New and Duplicate.
#[test]
fn golden_formats_built_in() {
    check_formats("formats-built-in", || {
        let mut ui = FormatsUi::new(scenes::own_summary_formats());
        ui.select("brief");
        ui
    });
}

/// The Summary Formats window showing a custom format: editable Name, Length,
/// Instructions, Sections and Outcome lists, with Delete.
#[test]
fn golden_formats_own() {
    check_formats("formats-own", || {
        let mut ui = FormatsUi::new(scenes::own_summary_formats());
        ui.select(scenes::BOARD_MEMO);
        ui
    });
}

/// A custom format with no written sections yet and Delete armed.
#[test]
fn golden_formats_own_empty() {
    check_formats("formats-own-empty", || {
        let mut ui = FormatsUi::new(scenes::own_summary_formats());
        ui.select(scenes::EMPTY_FORMAT);
        ui.delete();
        ui
    });
}

/// The format picker open: built-in formats, separator, custom formats.
#[test]
fn golden_formats_picker() {
    check_formats("formats-picker", || {
        let mut ui = FormatsUi::new(scenes::own_summary_formats());
        ui.select(scenes::BOARD_MEMO);
        ui.open_picker();
        ui
    });
}

/// Settings on `tab`, as the live app has it: the engines, the language
/// model, the terms and the update check.
fn settings(tab: Tab) -> SettingsUi {
    let mut ui = SettingsUi::showing(Some(true))
        // Pin a fixed version so Settings goldens stay independent of
        // CARGO_PKG_VERSION (whether final or a release candidate).
        .with_version(Version::parse("0.0.10").unwrap())
        .with_terms(scenes::every_meeting_terms())
        .with_call_notice(attune_app::settings::CallNoticePrefs::default())
        .with_launch_at_login(attune_app::shell::LaunchAtLogin::fake(false))
        .with_types_window(|| {})
        .with_meetings_dir(std::path::PathBuf::from(
            "/Users/alex/Documents/Attune/Meetings",
        ));
    ui.show_engines(scenes::engine_settings(), false);
    ui.show_language_model(scenes::language_model_settings());
    ui.show_tab(tab);
    ui
}

fn check_settings(name: &str, ui: impl Fn() -> SettingsUi) {
    for dark in [true, false] {
        let name = format!("{name}-{}", if dark { "dark" } else { "light" });
        let mut rt =
            offscreen::runtime_of(ui(), settings_window::view, settings_window::SIZE, dark);
        check_render(&name, &mut rt, settings_window::SIZE);
    }
}

#[test]
fn golden_settings_window() {
    check_settings("settings", || settings(Tab::Models));
}

#[test]
fn golden_settings_engines_busy() {
    check_settings("settings-engines-busy", || {
        let mut ui = settings(Tab::Models);
        ui.show_engines(scenes::engine_settings_busy(), true);
        ui
    });
}

#[test]
fn golden_settings_terms() {
    check_settings("settings-terms", || settings(Tab::Terms));
}

#[test]
fn golden_meeting_engines_scene() {
    check_golden("meeting-engines");
}

#[test]
fn golden_settings_with_alert_rules() {
    check_settings("settings-rules", || {
        let mut ui = settings(Tab::AlertRules).with_rules(scenes::own_rules());
        ui.show_tab(Tab::AlertRules);
        ui
    });
}

#[test]
fn golden_settings_labs() {
    check_settings("settings-labs", || {
        let labs = attune_app::settings::LabsPrefs::new(true, false);
        labs.set_talk_balance(true);
        labs.set_speaker_names(true);
        labs.add_context_folder(std::path::PathBuf::from("/Users/alex/Documents/Notes"));
        labs.add_context_folder(std::path::PathBuf::from("/Users/alex/Work/Specs"));
        let mut ui = settings(Tab::Labs).with_labs(labs);
        ui.show_tab(Tab::Labs);
        ui
    });
}

#[test]
fn golden_mini_window() {
    for dark in [true, false] {
        let name = format!("mini-{}", if dark { "dark" } else { "light" });
        let meters = Meters::new();
        meters.show_seconds(75);
        let mut rt = offscreen::runtime_of(
            MiniUi::showing(scenes::recording(8), meters),
            mini::view,
            mini::SIZE,
            dark,
        );
        check_render(&name, &mut rt, mini::SIZE);
    }
}

#[test]
fn golden_settings_after_a_check() {
    for dark in [true, false] {
        let name = format!("settings-checked-{}", if dark { "dark" } else { "light" });
        let mut ui = settings(Tab::General);
        ui.show_update(Status {
            available: Some(Release {
                version: Version::parse("0.3.0").unwrap(),
                page: "https://example.invalid/v0.3.0".into(),
                disk_image: Some("https://example.invalid/attune-0.3.0-macos-arm64.dmg".into()),
                notes: String::new(),
            }),
            install: Install::Idle,
            asked: Some(Asked::Answered),
        });
        let mut rt = offscreen::runtime_of(ui, settings_window::view, settings_window::SIZE, dark);
        rt.frame(1.0 / 60.0);
        rt.wheel(300.0, 300.0, -320.0);
        rt.frame(1.0 / 60.0);
        check_render(&name, &mut rt, settings_window::SIZE);
    }
}

#[test]
fn golden_settings_menu_bar_hidden() {
    check_settings("settings-menu-bar-hidden", || {
        let mut ui = settings(Tab::General);
        ui.show_status_item_hidden(true);
        ui
    });
}

#[test]
fn golden_settings_general_with_notifications_off() {
    check_settings("settings-general", || {
        let mut ui =
            settings(Tab::General).with_notifications(attune_app::notify::Setting::new(false));
        ui.show_tab(Tab::General);
        ui
    });
}

#[test]
fn golden_settings_general_with_call_notice_enabled() {
    check_settings("settings-call-notice", || {
        let call_notice = attune_app::settings::CallNoticePrefs::new(true, None);
        let mut ui = settings(Tab::General).with_call_notice(call_notice);
        ui.show_tab(Tab::General);
        ui
    });
}

#[test]
fn golden_mini_window_activity() {
    for dark in [true, false] {
        let name = format!("mini-activity-{}", if dark { "dark" } else { "light" });
        let meters = Meters::new();
        meters.show_seconds(75);
        let snapshot = scenes::recording(8);
        let mut ui = MiniUi::showing(snapshot.clone(), meters);
        ui.show_map(MapSnapshot {
            meeting: snapshot.meeting,
            updating: true,
            ..MapSnapshot::default()
        });
        ui.activity = true;
        let mut rt = offscreen::runtime_of(ui, mini::view, mini::SIZE, dark);
        check_render(&name, &mut rt, mini::SIZE);
    }
}

#[test]
fn golden_notes_scene() {
    check_golden("notes");
}

#[test]
fn golden_meeting_notes_scene() {
    check_golden("meeting-notes");
}

#[test]
fn golden_note_menu_scene() {
    check_golden("note-menu");
}

#[test]
fn golden_note_rewrite_scene() {
    check_golden("note-rewrite");
}

#[test]
fn golden_project_editor_scene() {
    check_golden("project-editor");
}

#[test]
fn golden_delete_project_scene() {
    check_golden("delete-project");
}

#[test]
fn golden_map_meeting_scene() {
    check_golden("map-meeting");
}

#[test]
fn golden_map_meeting_working_scene() {
    check_golden("map-meeting-working");
}

#[test]
fn golden_map_meeting_failed_scene() {
    check_golden("map-meeting-failed");
}

#[test]
fn golden_map_again_scene() {
    check_golden("map-again");
}

#[test]
fn golden_map_again_working_scene() {
    check_golden("map-again-working");
}

#[test]
fn golden_rename_meeting_scene() {
    check_golden("rename-meeting");
}

#[test]
fn golden_trash_meeting_scene() {
    check_golden("trash-meeting");
}

#[test]
fn golden_trash_meeting_actions_scene() {
    check_golden("trash-meeting-actions");
}

#[test]
fn golden_trash_refused_scene() {
    check_golden("trash-refused");
}

#[test]
fn golden_actions_scene() {
    check_golden("actions");
}

#[test]
fn golden_actions_completed_scene() {
    check_golden("actions-completed");
}

#[test]
fn golden_actions_add_scene() {
    check_golden("actions-add");
}

#[test]
fn golden_actions_empty_scene() {
    check_golden("actions-empty");
}

#[test]
fn golden_actions_to_review_scene() {
    check_golden("actions-to-review");
}

#[test]
fn golden_actions_to_review_many_scene() {
    check_golden("actions-to-review-many");
}

#[test]
fn golden_meeting_outcomes_tracked_scene() {
    check_golden("meeting-outcomes-tracked");
}

#[test]
fn golden_meeting_outcomes_ambiguous_scene() {
    check_golden("meeting-outcomes-ambiguous");
}

#[test]
fn golden_carried_over_scene() {
    check_golden("carried-over");
}

#[test]
fn golden_live_details_scene() {
    check_golden("live-details");
}

#[test]
fn golden_meeting_details_scene() {
    check_golden("meeting-details");
}

#[test]
fn golden_call_prompt() {
    use attune_app::call_prompt::{self, CallPromptUi};
    use attune_app::call_watch::DetectedCall;
    for dark in [true, false] {
        let name = format!("call-prompt-{}", if dark { "dark" } else { "light" });
        let mut rt = offscreen::runtime_of(
            CallPromptUi::showing(DetectedCall {
                app: "us.zoom.xos",
                name: "Zoom".into(),
            }),
            call_prompt::view,
            call_prompt::SIZE,
            dark,
        );
        check_render(&name, &mut rt, call_prompt::SIZE);
    }
}

/// Returns the pixel at `(x, y)` in an RGBA buffer of width `width`.
fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

/// Regression test: the `topics` scene's live transcript is scrolled to the
/// latest passages via a GPU spatial node; offscreen renders must apply
/// spatial nodes so visible rows paint inside the transcript viewport rather
/// than leaving it blank.
#[test]
fn topics_scene_renders_visible_transcript_rows() {
    let Some(gpu) = offscreen::gpu() else {
        assert!(
            !config::flag(REQUIRE_GPU),
            "topics_scene_renders_visible_transcript_rows: no GPU adapter, and {REQUIRE_GPU} is set"
        );
        return;
    };
    let mut rt = common::scene_in("topics", true);
    let (width, height, pixels) = offscreen::draw(&gpu, &mut rt, SIZE);
    let transcript = rt
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(attune_app::screen::keys::TRANSCRIPT))
        .expect("topics scene has transcript viewport");
    let [x, y, w, h] = transcript.rect;
    let x0 = ((x + 8.0) * offscreen::SCALE) as u32;
    let y0 = ((y + 8.0) * offscreen::SCALE) as u32;
    let x1 = (((x + w - 8.0) * offscreen::SCALE) as u32).min(width);
    let y1 = (((y + h - 8.0) * offscreen::SCALE) as u32).min(height);
    let bg = pixel_at(&pixels, width, x0, y0);
    let mut painted = 0usize;
    for py in y0..y1 {
        for px in x0..x1 {
            let c = pixel_at(&pixels, width, px, py);
            if (0..3).any(|ch| c[ch].abs_diff(bg[ch]) > 20) {
                painted += 1;
            }
        }
    }
    assert!(
        painted > 500,
        "topics transcript viewport [{x:.1}, {y:.1}, {w:.1}, {h:.1}] appears blank: only {painted} non-background pixels"
    );
}

/// Regression test: scrolled transcript rows and side-panel cards must clip to
/// their containers and never paint inside the bottom status bar's rectangle.
#[test]
fn transcript_and_side_panel_do_not_paint_over_status_bar() {
    let Some(gpu) = offscreen::gpu() else {
        assert!(
            !config::flag(REQUIRE_GPU),
            "transcript_and_side_panel_do_not_paint_over_status_bar: no GPU adapter, and {REQUIRE_GPU} is set"
        );
        return;
    };
    for scene in [
        "meeting",
        "passage-correct",
        "summary-formats",
        "meeting-topics",
        "topics",
    ] {
        let mut rt = common::scene_in(scene, true);
        let (width, height, pixels) = offscreen::draw(&gpu, &mut rt, SIZE);
        let elements = rt.elements();
        let bar = elements
            .iter()
            .find(|el| el.key.as_deref() == Some(attune_app::screen::keys::STATUS_BAR))
            .unwrap_or_else(|| panic!("{scene}: missing status-bar element"));
        let [bx, by, bw, bh] = bar.rect;
        // Collect leaf visual elements owned by the status bar (its path is a
        // descendant of the status bar's path).
        let bar_prefix = format!("{}/", bar.path);
        let owned: Vec<[f32; 4]> = elements
            .iter()
            .filter(|el| {
                el.path.starts_with(&bar_prefix)
                    && (el.text.is_some() || el.rect[2] <= 24.0)
                    && el.rect[2] > 0.0
                    && el.rect[3] > 0.0
            })
            .map(|el| el.rect)
            .collect();
        // Sample the status bar background at its horizontal midpoint, which
        // sits between the left status label and the right shortcut hints.
        let bg = pixel_at(
            &pixels,
            width,
            ((bx + 4.0) * offscreen::SCALE) as u32,
            ((by + 4.0) * offscreen::SCALE) as u32,
        );
        // Check every pixel inside the status bar (below its 1 pt top border)
        // that is outside all status-bar child elements (padded by 2 pt).
        let x0 = (bx * offscreen::SCALE) as u32;
        let y0 = ((by + 2.0) * offscreen::SCALE) as u32;
        let x1 = (((bx + bw) * offscreen::SCALE) as u32).min(width);
        let y1 = (((by + bh) * offscreen::SCALE) as u32).min(height);
        let mut leaked = 0usize;
        for py in y0..y1 {
            let pt_y = py as f32 / offscreen::SCALE;
            for px in x0..x1 {
                let pt_x = px as f32 / offscreen::SCALE;
                let inside_child = owned.iter().any(|r| {
                    pt_x >= r[0] - 2.0
                        && pt_x <= r[0] + r[2] + 2.0
                        && pt_y >= r[1] - 2.0
                        && pt_y <= r[1] + r[3] + 2.0
                });
                if inside_child {
                    continue;
                }
                let c = pixel_at(&pixels, width, px, py);
                if (0..3).any(|ch| c[ch].abs_diff(bg[ch]) > 8) {
                    leaked += 1;
                }
            }
        }
        assert_eq!(
            leaked, 0,
            "{scene}: {leaked} unexpected pixels painted inside status-bar [{bx:.1}, {by:.1}, {bw:.1}, {bh:.1}] outside its own children"
        );
    }
}

/// Regression test: the Summary tab's format menu stays constrained to the side
/// panel width under the Standard button instead of expanding leftwards over
/// the transcript.
#[test]
fn summary_format_menu_stays_inside_side_panel() {
    let rt = common::scene_in("summary-formats", true);
    let elements = rt.elements();
    let menu_key = format!("{}-menu", attune_app::screen::keys::SUMMARY_FORMAT);
    let menu = elements
        .iter()
        .find(|el| el.key.as_deref() == Some(menu_key.as_str()))
        .expect("summary-formats scene has open format menu");
    let transcript = elements
        .iter()
        .find(|el| el.key.as_deref() == Some(attune_app::screen::keys::MEETING_TRANSCRIPT))
        .expect("summary-formats scene has meeting transcript");
    assert!(
        menu.rect[2] <= 241.0,
        "summary format menu width {:.1} exceeds 240 pt cap (rect {:?})",
        menu.rect[2],
        menu.rect
    );
    let transcript_right = transcript.rect[0] + transcript.rect[2];
    assert!(
        menu.rect[0] >= transcript_right - 1.0,
        "summary format menu left edge {:.1} overlaps transcript right edge {:.1} (menu {:?}, transcript {:?})",
        menu.rect[0],
        transcript_right,
        menu.rect,
        transcript.rect
    );
}

/// Regression test: the saved-meeting type picker menu must stay inside the
/// side panel without overlapping the transcript.
#[test]
fn meeting_type_menu_stays_inside_side_panel() {
    let rt = common::scene_in("meeting-type-menu", true);
    let elements = rt.elements();
    let menu_key = format!("{}-menu", attune_app::screen::keys::MEETING_TYPE);
    let menu = elements
        .iter()
        .find(|el| el.key.as_deref() == Some(menu_key.as_str()))
        .expect("meeting-type-menu scene has open type menu");
    let transcript = elements
        .iter()
        .find(|el| el.key.as_deref() == Some(attune_app::screen::keys::MEETING_TRANSCRIPT))
        .expect("meeting-type-menu scene has meeting transcript");
    let transcript_right = transcript.rect[0] + transcript.rect[2];
    assert!(
        menu.rect[0] >= transcript_right - 1.0,
        "meeting type menu left edge {:.1} overlaps transcript right edge {:.1} (menu {:?}, transcript {:?})",
        menu.rect[0],
        transcript_right,
        menu.rect,
        transcript.rect
    );
}

/// Regression test: offscreen golden renders disable OS system-font discovery
/// and resolve every text element (including the status bar's `⇧⌘` keyboard
/// hints) from the bundled `Inter` / `IBM Plex Mono` faces so macOS and Linux
/// produce identical glyph widths.
#[test]
fn offscreen_uses_only_bundled_fonts_for_golden_scenes() {
    let allowed = [
        rune_theme_opencode::FAMILIES.0,
        rune_theme_opencode::FAMILIES.1,
    ];
    for scene in [
        "idle",
        "recording",
        "meeting",
        "audio-exported",
        "audio-exporting",
        "topics",
        "summary-formats",
    ] {
        let rt = common::scene_in(scene, true);
        assert!(
            !rt.text.system_fonts_allowed(),
            "{scene}: offscreen runtime must disable OS system fonts"
        );
        let mut saw_hints = false;
        for el in rt.elements() {
            let Some(style) = &el.text_style else {
                continue;
            };
            if let Some(family) = style.family.as_deref() {
                assert!(
                    allowed.contains(&family),
                    "{scene}: element {:?} ({:?}) resolved to non-bundled font family {family:?}",
                    el.key,
                    el.text
                );
                if el.key.as_deref() == Some(attune_app::screen::keys::HINTS) {
                    assert!(
                        el.text
                            .as_deref()
                            .is_some_and(|t| t.contains('⇧') && t.contains('⌘')),
                        "{scene}: hints element should contain ⇧ and ⌘"
                    );
                    saw_hints = true;
                }
            }
        }
        assert!(saw_hints, "{scene}: expected status-bar hints element");
    }
}
