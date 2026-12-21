//! Element-tree tests of the live meeting screen: what a person sees in
//! each scene and phase, read from the headless runtime's elements by key.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::offscreen;
use attune_app::probe::PROBE_PASSAGES;
use attune_app::scenes::live;
use attune_app::screen::{SIZE, Ui, keys, statusbar};
use attune_core::session::{Phase, SessionSnapshot};
use common::{FRAME, keyed, row_keys, scene, text_of, texts, visible_rows, with_poll};
use rune::Runtime;

/// The controls on screen, left to right, as (key, accessible label).
fn controls(rt: &Runtime<Ui>) -> Vec<(String, String)> {
    let mut found: Vec<(f32, String, String)> = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key?;
            let control =
                [keys::RECORD, keys::PAUSE, keys::RESUME, keys::STOP].contains(&key.as_str());
            (control && e.role == "button").then(|| (e.rect[0], key, e.label.unwrap_or_default()))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found
        .into_iter()
        .map(|(_, key, label)| (key, label))
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(key, label)| (key.to_string(), label.to_string()))
        .collect()
}

#[test]
fn screen_idle_scene_offers_record_and_nothing_to_meter() {
    let rt = scene("idle");
    assert_eq!(text_of(&rt, keys::TITLE).as_deref(), Some("New meeting"));
    assert_eq!(text_of(&rt, keys::PHASE).as_deref(), Some("Ready"));
    assert_eq!(
        controls(&rt),
        pairs(&[]),
        "title bar hides Record while the new-meeting card is showing"
    );
    assert!(
        rt.find(keys::LEVEL).is_none(),
        "no input level before a meeting"
    );
    assert!(rt.find(keys::CLOCK).is_none(), "no clock before a meeting");
    // The new-meeting card, with its own Record.
    assert_eq!(
        text_of(&rt, "setup-heading").as_deref(),
        Some("New meeting")
    );
    assert!(rt.find(keys::SETUP_RECORD).is_some());
    assert_eq!(text_of(&rt, keys::COUNT).as_deref(), Some("0 passages"));
}

#[test]
fn screen_recording_scene_shows_controls_clock_level_and_the_draft_tail() {
    let rt = scene("recording");
    assert_eq!(
        text_of(&rt, keys::TITLE).as_deref(),
        Some("Untitled meeting")
    );
    assert_eq!(text_of(&rt, keys::PHASE).as_deref(), Some("Listening"));
    assert_eq!(
        controls(&rt),
        pairs(&[(keys::PAUSE, "Pause"), (keys::STOP, "Stop")])
    );
    assert!(rt.find(keys::CLOCK).is_some() && rt.find(keys::LEVEL).is_some());
    let rows = row_keys(&rt);
    assert_eq!(rows.len(), 8, "{rows:?}");
    let last = rt.state.shown().last().unwrap();
    assert!(last.is_draft());
    let id = last.id;
    assert_eq!(text_of(&rt, &format!("text-{id}")), Some(last.text()));
    assert_eq!(
        text_of(&rt, &format!("speaker-{id}")),
        last.speaker.map(|s| s.to_string())
    );
    assert!(
        rt.find(keys::JUMP).is_none(),
        "at the latest words, no jump"
    );
    assert_eq!(text_of(&rt, keys::COUNT).as_deref(), Some("8 passages"));
}

#[test]
fn screen_paused_scene_offers_resume_and_stop() {
    let rt = scene("paused");
    assert_eq!(text_of(&rt, keys::PHASE).as_deref(), Some("Paused"));
    assert_eq!(
        controls(&rt),
        pairs(&[(keys::RESUME, "Resume"), (keys::STOP, "Stop")])
    );
    assert!(
        rt.find(keys::CLOCK).is_some(),
        "the clock holds while paused"
    );
    assert_eq!(row_keys(&rt).len(), 8);
}

#[test]
fn screen_controls_match_every_phase() {
    let expected: [(Phase, &[(&str, &str)]); 8] = [
        (Phase::Idle, &[(keys::RECORD, "Record")]),
        // Pause waits, dimmed, until the engines are ready.
        (
            Phase::Preparing,
            &[(keys::PAUSE, "Pause"), (keys::STOP, "Stop")],
        ),
        (
            Phase::Recording,
            &[(keys::PAUSE, "Pause"), (keys::STOP, "Stop")],
        ),
        (
            Phase::Paused,
            &[(keys::RESUME, "Resume"), (keys::STOP, "Stop")],
        ),
        // Record, dimmed, until the meeting is saved.
        (Phase::Stopping, &[(keys::RECORD, "Record")]),
        (Phase::Finalizing, &[(keys::RECORD, "Record")]),
        (Phase::Saved, &[(keys::RECORD, "Record")]),
        (
            Phase::Failed("no model".into()),
            &[(keys::RECORD, "Record")],
        ),
    ];
    for (phase, buttons) in expected {
        let snapshot = SessionSnapshot {
            phase: phase.clone(),
            ..live()
        };
        let rt = with_poll(offscreen::runtime(Ui::showing(snapshot), SIZE));
        assert_eq!(controls(&rt), pairs(buttons), "{phase:?}");
        assert_eq!(
            text_of(&rt, keys::PHASE).as_deref(),
            Some(statusbar::state(&phase))
        );
    }
}

#[test]
fn screen_long_transcript_builds_only_rows_near_the_viewport() {
    let rt = scene("long");
    assert_eq!(
        text_of(&rt, keys::COUNT),
        Some(format!("{PROBE_PASSAGES} passages"))
    );
    let built = row_keys(&rt);
    assert!(
        !built.is_empty() && built.len() < 120,
        "{} of {PROBE_PASSAGES} rows built",
        built.len()
    );
    // The list follows its end, so the newest passage shows.
    let newest = format!("passage-{}", rt.state.shown().last().unwrap().id);
    assert_eq!(visible_rows(&rt).last(), Some(&newest));
    assert_eq!(keyed(&rt.elements(), keys::TRANSCRIPT).len(), 1);
}

#[test]
fn screen_scrolled_up_scene_offers_jump_to_latest() {
    let rt = scene("scrolled-up");
    let newest = format!("passage-{}", rt.state.shown().last().unwrap().id);
    assert!(
        !visible_rows(&rt).contains(&newest),
        "the newest passage is below the view"
    );
    assert!(rt.state.is_away());
    let elements = rt.elements();
    let jump = keyed(&elements, keys::JUMP);
    assert_eq!(jump.len(), 1, "one Jump to latest");
    assert_eq!(jump[0].role, "button");
    assert_eq!(jump[0].label.as_deref(), Some("Jump to latest"));
}

#[test]
fn screen_level_and_clock_repaint_without_running_the_view() {
    let mut rt = scene("recording");
    let bars = |rt: &Runtime<Ui>| -> Vec<[f32; 4]> {
        let elements = rt.elements();
        let meter = elements
            .iter()
            .position(|e| e.key.as_deref() == Some(keys::LEVEL))
            .unwrap();
        elements
            .iter()
            .filter(|e| e.parent == Some(meter))
            .map(|e| e.rect)
            .collect()
    };
    let before = bars(&rt);
    assert_eq!(before.len(), attune_app::meters::BARS);
    let commits = rt.stats.commits;

    // The scene's voice falls silent.
    rt.state.meters.show_level(0.0);
    rt.state.meters.show_seconds(4_000);
    for _ in 0..30 {
        rt.frame(FRAME);
    }

    let after = bars(&rt);
    assert!(
        after[2][3] < before[2][3] - 4.0,
        "the middle bar fell: {before:?} -> {after:?}"
    );
    assert_eq!(&*rt.state.meters.clock_text(), "01:06:40");
    assert_eq!(rt.stats.commits, commits, "the view did not run again");
}

#[test]
fn screen_downloading_scene_shows_how_far_the_models_have_come() {
    let rt = scene("downloading");
    assert_eq!(
        text_of(&rt, "download-status").as_deref(),
        Some("Downloading the models for English meetings: 540 MB of 1.6 GB")
    );
    assert!(rt.find("download-progress").is_some());
    assert!(rt.find(keys::DOWNLOAD_RETRY).is_none());
    // Record stays on the card: a meeting may start, and its model downloads
    // behind Preparing if it is not there yet.
    assert!(rt.find(keys::SETUP_RECORD).is_some());
    // No band once the models are in.
    assert!(scene("idle").find(keys::DOWNLOAD).is_none());
}

#[test]
fn screen_download_failed_scene_says_why_and_offers_try_again() {
    let rt = scene("download-failed");
    assert_eq!(
        text_of(&rt, "download-status").as_deref(),
        Some(
            "The models for English meetings did not download: could not download a \
             speech model from huggingface.co: timed out"
        )
    );
    assert!(rt.find(keys::DOWNLOAD_RETRY).is_some());
    assert!(rt.find("download-progress").is_none());
}

/// Every rect intersecting `other`.
fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

#[test]
fn screen_window_buttons_cover_neither_the_sidebar_nor_the_title() {
    // The app as the window runs it: its title bar, and macOS's buttons
    // where the window puts them (a headless runtime reports them as the
    // window would on this OS; elsewhere there are none to cover anything).
    let mut rt = rune::App::new(attune_app::spec())
        .titlebar(attune_app::TITLEBAR)
        .headless_runtime(SIZE, rune::Env::new(true, 2.0));
    rt.frame(0.0);
    let insets = rt.chrome_insets();
    // The buttons: from the leading edge to `leading`, down to the bar's
    // bottom, or AppKit's (6 points down, 14 tall) without a bar.
    let buttons = [0.0, 0.0, insets.leading, insets.height.max(6.0 + 14.0)];
    for key in [keys::NEW_MEETING, keys::SEARCH, keys::TITLE] {
        let elements = rt.elements();
        let found = common::keyed(&elements, key);
        let rect = found
            .first()
            .unwrap_or_else(|| panic!("nothing keyed {key}"))
            .rect;
        assert!(
            !overlaps(rect, buttons),
            "{key} at {rect:?} sits under the window's buttons {buttons:?}"
        );
    }
}

#[test]
fn screen_beam_shows_each_voices_share_and_who_speaks_now() {
    let rt = scene("recording");
    let talk = attune_app::screen::talk(&rt.state.snapshot.passages);
    assert!(talk.len() >= 3, "the scene has several voices: {talk:?}");
    let elements = rt.elements();
    // A card per voice, in reading order (top to bottom, left to right) as they first spoke.
    let mut cards: Vec<(f32, f32, String)> = elements
        .iter()
        .filter_map(|e| {
            let key = e.key.clone()?;
            let n = key.strip_prefix("beam-")?;
            n.parse::<u32>()
                .is_ok()
                .then(|| (e.rect[1], e.rect[0], key.clone()))
        })
        .collect();
    cards.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let expected: Vec<String> = talk
        .iter()
        .map(|t| format!("beam-{}", t.speaker.0))
        .collect();
    assert_eq!(
        cards.into_iter().map(|(_, _, k)| k).collect::<Vec<_>>(),
        expected
    );
    for t in &talk {
        let n = t.speaker.0;
        assert_eq!(
            text_of(&rt, &format!("beam-name-{n}")),
            Some(t.speaker.to_string())
        );
        let percent = format!("{:.0}%", t.share * 100.0);
        assert_eq!(text_of(&rt, &format!("beam-share-{n}")), Some(percent));
        // The bar's fill is the share of its track.
        let track = keyed(&elements, &format!("beam-bar-{n}"))[0].rect;
        let fill = keyed(&elements, &format!("beam-fill-{n}"))[0].rect;
        let drawn = fill[2] / track[2];
        assert!(
            (drawn - t.share as f32).abs() < 0.03,
            "{n}: bar at {drawn}, share {}",
            t.share
        );
    }
    // The last passage is still being recognised: its voice speaks now.
    let speaking: Vec<_> = elements
        .iter()
        .filter_map(|e| {
            e.key
                .as_deref()?
                .strip_prefix("beam-speaking-")
                .map(str::to_owned)
        })
        .collect();
    let last = rt.state.snapshot.passages.last().unwrap().speaker.unwrap();
    assert_eq!(speaking, [last.0.to_string()]);
}

#[test]
fn screen_beam_shows_a_person_for_you_and_initials_for_the_other_side() {
    let rt = scene("call");
    let elements = rt.elements();
    let you = attune_core::transcript::SpeakerId::YOU.0;
    // Everything drawn inside a card's avatar.
    let inside = |n: u32| {
        let avatar = keyed(&elements, &format!("beam-avatar-{n}"))[0]
            .path
            .clone();
        elements
            .iter()
            .filter(|e| e.path.starts_with(&format!("{avatar}/")))
            .map(|e| (e.role, e.text.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        text_of(&rt, &format!("beam-name-{you}")),
        Some("You".into())
    );
    assert_eq!(inside(you), [("icon", None)], "a person, not \"YO\"");
    assert_eq!(inside(0), [("text", Some("S1".into()))]);
    assert_eq!(inside(1), [("text", Some("S2".into()))]);
}

#[test]
fn screen_beam_highlights_nobody_while_paused_and_hides_before_any_voice() {
    let rt = scene("paused");
    assert!(rt.find(keys::BEAM).is_some());
    assert!(
        !texts(&rt).iter().any(|t| t == "speaking"),
        "nobody speaks while paused"
    );
    let rt = scene("idle");
    assert!(rt.find(keys::BEAM).is_none());
}

#[test]
fn screen_status_bar_says_what_the_meeting_does_and_the_shortcuts() {
    let rt = scene("recording");
    assert_eq!(text_of(&rt, keys::PHASE).as_deref(), Some("Listening"));
    assert_eq!(text_of(&rt, keys::COUNT).as_deref(), Some("8 passages"));
    assert_eq!(
        text_of(&rt, keys::HINTS).as_deref(),
        Some("⇧⌘N meeting · ⌘K search · ⌘F find · ⌘I side panel")
    );
}

#[test]
fn screen_queue_badge_counts_meetings_waiting_for_and_failing_their_final_pass() {
    use attune_core::meeting::{Origin, Status};
    let rt = scene("idle");
    // The scenes' library: one of its own meetings waits for its final pass.
    assert_eq!(text_of(&rt, keys::QUEUED).as_deref(), Some("1 queued"));
    assert!(rt.find(keys::ATTENTION).is_none());

    let mut library = attune_app::scenes::library();
    let mut meetings = library.meetings.to_vec();
    for meeting in &mut meetings {
        meeting.status = match meeting.origin {
            Origin::Attune => Status::Failed("no model".into()),
            // The Swift Attune's are read only: they never count.
            Origin::Swift => Status::Live,
        };
    }
    let own = meetings
        .iter()
        .filter(|m| m.origin == Origin::Attune)
        .count();
    library.meetings = meetings.into();
    let mut ui = attune_app::scenes::initial();
    ui.show_library(library);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    assert!(rt.find(keys::QUEUED).is_none());
    assert_eq!(text_of(&rt, keys::ATTENTION), Some(own.to_string()));
    common::click(&mut rt, "queue");
    let shown = texts(&rt);
    assert!(
        shown.iter().any(|t| t == "Needs attention"),
        "clicking the warning badge opens its popover: {shown:?}"
    );
    assert!(
        shown.iter().any(|t| t == "no model"),
        "popover shows why the final pass failed: {shown:?}"
    );
}

#[test]
fn screen_beam_names_voices_live_and_says_who_has_been_quiet() {
    let rt = scene("live-speakers");
    assert_eq!(text_of(&rt, "beam-name-1").as_deref(), Some("Grace"));
    let grace_rows: Vec<String> = rt
        .state
        .shown()
        .filter(|p| p.speaker == Some(attune_core::transcript::SpeakerId(1)))
        .map(|p| text_of(&rt, &format!("speaker-{}", p.id)).unwrap())
        .collect();
    assert_eq!(grace_rows, ["Grace", "Grace"], "her rows carry her name");
    // Speaker 4 last spoke at 0:17; the latest words end at 10:03.
    assert_eq!(text_of(&rt, "beam-quiet-3").as_deref(), Some("quiet 9 min"));
    for voice in [0, 1, 2] {
        assert!(rt.find(&format!("beam-quiet-{voice}")).is_none());
    }
    assert!(rt.find(keys::NAME_PROMPT).is_some());
}

#[test]
fn screen_beam_past_seven_voices_keeps_full_cards() {
    let rt = scene("crowded");
    for voice in 0..8 {
        assert!(rt.find(&format!("beam-{voice}")).is_some());
        assert_eq!(
            text_of(&rt, &format!("beam-name-{voice}")).as_deref(),
            Some(format!("Speaker {}", voice + 1).as_str()),
            "many-speaker meetings keep full speaker cards with names"
        );
        let share = text_of(&rt, &format!("beam-share-{voice}")).unwrap();
        assert!(share.ends_with('%'), "{share}");
    }
    let elements = rt.elements();
    let card = keyed(&elements, "beam-0")[0];
    assert_eq!(card.label.as_deref(), Some("Speaker 1"));
}

#[test]
fn a_saved_meeting_hides_model_engines_in_header() {
    let rt = common::scene("meeting-engines");
    assert_eq!(common::text_of(&rt, keys::MEETING_ENGINES), None);
    let older = common::scene("meeting");
    assert_eq!(common::text_of(&older, keys::MEETING_ENGINES), None);
}

#[test]
fn live_beam_toggles_between_expanded_dashboard_and_compact_strip() {
    let mut rt = common::scene("recording");
    // Live meetings open in expanded dashboard mode with talk time and layout toggle.
    assert!(rt.find(keys::BEAM_LAYOUT_TOGGLE).is_some());
    assert!(rt.find("beam-talk-0").is_some());

    // Toggling switches to the compact strip without live talk-time suffix.
    common::click(&mut rt, keys::BEAM_LAYOUT_TOGGLE);
    assert!(rt.find("beam-talk-0").is_none());

    // Toggling again restores the expanded dashboard.
    common::click(&mut rt, keys::BEAM_LAYOUT_TOGGLE);
    assert!(rt.find("beam-talk-0").is_some());
}

#[test]
fn live_beam_questions_pill_opens_popover_and_jumps_to_transcript() {
    let mut rt = common::scene("live-speakers");
    // Dismiss the open voice menu in the live-speakers scene.
    if rt.find("voice-2-scrim").is_some() {
        rt.pointer_down(5.0, 5.0);
        rt.pointer_up(5.0, 5.0);
        common::settle(&mut rt);
    }
    assert!(rt.find("voice-2-scrim").is_none());
    assert!(rt.find("beam-questions-0").is_some());
    assert!(rt.find("questions-0-item-0").is_none());

    // Clicking the questions pill opens the popover (not the voice menu).
    common::click(&mut rt, "beam-questions-0");
    let keys_now: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| k.contains("question") || k.contains("voice-0"))
        .collect();
    assert!(rt.find("questions-0-item-0").is_some(), "keys={keys_now:?}");
    assert!(rt.find("voice-0-menu").is_none());

    // Clicking a question closes the popover and jumps to it.
    common::click(&mut rt, "questions-0-item-0");
    assert!(rt.find("questions-0-item-0").is_none());
}

#[test]
fn sidebar_and_side_panel_resize_by_dragging_their_handles() {
    let mut rt = common::scene("side-panel");
    let start_sidebar = rt.state.sidebar_w;
    let (sx, sy) = rt
        .find("sidebar-resize-handle")
        .expect("sidebar resize handle");
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx + 60.0, sy);
    rt.pointer_up(sx + 60.0, sy);
    common::settle(&mut rt);
    assert!(
        (rt.state.sidebar_w - (start_sidebar + 60.0)).abs() < 1.0,
        "expected sidebar_w ~{}, got {}",
        start_sidebar + 60.0,
        rt.state.sidebar_w
    );

    let start_panel = rt.state.side_panel_w;
    let (px, py) = rt
        .find("side-panel-resize-handle")
        .expect("side panel resize handle");
    rt.pointer_down(px, py);
    rt.pointer_move(px - 80.0, py);
    rt.pointer_up(px - 80.0, py);
    common::settle(&mut rt);
    assert!(
        (rt.state.side_panel_w - (start_panel + 80.0)).abs() < 1.0,
        "expected side_panel_w ~{}, got {}",
        start_panel + 80.0,
        rt.state.side_panel_w
    );
}
