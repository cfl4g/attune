//! Motion around the transcript, driven by scripted input on the headless
//! runtime: each movement starts in the first frame after its input, lands
//! where the plain layout puts it, and under Reduce Motion lands at once.
//! Goldens show the resting states.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::scenes::{self, four_voices};
use attune_app::screen::{Page, SIZE, Ui, keys};
use attune_app::style::motion;
use attune_core::alerts::Alert;
use attune_core::finish::Progress;
use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::store::SpeakerEdit;
use attune_core::transcript::{Passage, PassageId, SpeakerId, TurnId};
use common::{FRAME, click, click_once, scene, settle, text_of, visible_rows, with_poll};
use rune::{ElementInfo, Key, KeyEvent, Mods, Runtime};

/// The element with this key that is not leaving.
fn at(rt: &Runtime<Ui>, key: &str) -> Option<ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// The element with this key on its way out.
fn leaving(rt: &Runtime<Ui>, key: &str) -> Option<ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && e.exiting)
}

fn shown(rt: &Runtime<Ui>, key: &str) -> ElementInfo {
    at(rt, key).unwrap_or_else(|| panic!("nothing keyed {key}"))
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

/// Drawn where layout puts it, whole: no movement left.
fn at_rest(e: &ElementInfo) -> bool {
    close(e.rect[0], e.target[0])
        && close(e.rect[1], e.target[1])
        && close(e.rect[2], e.target[2])
        && close(e.rect[3], e.target[3])
        && (e.scale - 1.0).abs() < 1e-3
        && e.opacity > 0.999
}

fn reduced(mut rt: Runtime<Ui>) -> Runtime<Ui> {
    rt.set_system_reduced_motion(true);
    settle(&mut rt);
    rt
}

fn shortcut(rt: &mut Runtime<Ui>, c: char, ctrl: bool) {
    rt.key(KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ctrl,
            ..Mods::default()
        },
    });
}

#[test]
fn motion_side_panel_slides_in_from_the_strip_as_the_transcript_narrows() {
    let mut rt = scene("recording");
    let strip = shown(&rt, keys::PANEL_STRIP).rect;
    shortcut(&mut rt, 'i', false);
    rt.frame(FRAME);
    let panel = shown(&rt, keys::SIDE_PANEL);
    assert!(
        panel.rect[0] > panel.target[0] + 50.0 && panel.rect[0] <= strip[0] + 1.0,
        "it starts out at the strip's edge, sliding in: {panel:?}"
    );
    assert!(panel.opacity < 1.0);
    let column = shown(&rt, "transcript-column");
    assert!(
        column.rect[2] > column.target[2] + 1.0,
        "the transcript narrows with it, reflowing: {column:?}"
    );
    settle(&mut rt);
    let panel = shown(&rt, keys::SIDE_PANEL);
    assert!(at_rest(&panel), "{panel:?}");
    let column = shown(&rt, "transcript-column");
    assert!(close(
        column.rect[0] + column.rect[2] + 1.0,
        panel.rect[0] + 0.5
    ));

    // Closed again: it slides back out toward the strip.
    shortcut(&mut rt, 'i', false);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let out = leaving(&rt, keys::SIDE_PANEL).expect("leaving");
    assert!(out.rect[0] > panel.rect[0], "{out:?}");
    settle(&mut rt);
    assert!(rt.find(keys::SIDE_PANEL).is_none());
    assert!(at_rest(&shown(&rt, keys::PANEL_STRIP)));
}

#[test]
fn motion_side_panel_under_reduce_motion_opens_in_place() {
    let mut rt = reduced(scene("recording"));
    shortcut(&mut rt, 'i', false);
    rt.frame(FRAME);
    let panel = shown(&rt, keys::SIDE_PANEL);
    assert!(
        close(panel.rect[0], panel.target[0]),
        "no travel: {panel:?}"
    );
    let column = shown(&rt, "transcript-column");
    assert!(
        close(column.rect[2], column.target[2]),
        "the transcript lands at once"
    );
}

#[test]
fn motion_sidebar_slides_out_and_back_in_from_the_windows_edge() {
    let mut rt = scene("recording");
    let rested = shown(&rt, keys::SIDEBAR).rect;
    shortcut(&mut rt, 's', true);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let out = leaving(&rt, keys::SIDEBAR).expect("leaving");
    assert!(out.rect[0] < rested[0], "it slides out left: {out:?}");
    let pane = shown(&rt, "panel");
    assert!(
        pane.rect[0] > pane.target[0],
        "the page follows it, not at once"
    );
    settle(&mut rt);
    assert!(rt.find(keys::SIDEBAR).is_none());
    assert!(at_rest(&shown(&rt, "panel")));

    shortcut(&mut rt, 's', true);
    rt.frame(FRAME);
    let back = shown(&rt, keys::SIDEBAR);
    assert!(back.rect[0] < back.target[0], "in from the left: {back:?}");
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, keys::SIDEBAR)));

    let mut rt = reduced(scene("recording"));
    shortcut(&mut rt, 's', true);
    rt.frame(FRAME);
    let pane = shown(&rt, "panel");
    assert!(
        close(pane.rect[0], pane.target[0]),
        "Reduce Motion: at once"
    );
}

#[test]
fn motion_tab_marker_slides_to_the_tab_pressed_and_the_content_cross_fades() {
    let mut rt = scene("live-map");
    let from = shown(&rt, "tab-marker").rect;
    assert!(
        close(from[0], shown(&rt, "tab-loops").rect[0]),
        "under Loops"
    );
    click_once(&mut rt, "tab-map");
    rt.frame(FRAME);
    let marker = shown(&rt, "tab-marker");
    assert!(marker.rect[0] > from[0], "on its way: {marker:?}");
    assert!(
        marker.rect[0] < marker.target[0],
        "not there yet: {marker:?}"
    );
    assert!(shown(&rt, "tab-map-content").opacity < 1.0, "fading in");
    assert!(leaving(&rt, "tab-loops-content").is_some(), "fading out");
    settle(&mut rt);
    let marker = shown(&rt, "tab-marker");
    let map = shown(&rt, "tab-map");
    assert!(at_rest(&marker));
    assert!(close(marker.rect[0], map.rect[0]) && close(marker.rect[2], map.rect[2]));
    assert!(at_rest(&shown(&rt, "tab-map-content")));
    assert!(leaving(&rt, "tab-loops-content").is_none());

    let mut rt = reduced(scene("live-map"));
    click_once(&mut rt, "tab-map");
    rt.frame(FRAME);
    rt.frame(FRAME);
    let marker = shown(&rt, "tab-marker");
    assert!(
        close(marker.rect[0], shown(&rt, "tab-map").rect[0]),
        "at once"
    );
}

/// The live page of a detached session showing `four_voices`.
fn four_voices_live(reduce: bool) -> (Runtime<Ui>, Publisher, std::sync::mpsc::Receiver<Command>) {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    if reduce {
        rt = reduced(rt);
    }
    publisher.publish(four_voices());
    settle(&mut rt);
    (rt, publisher, commands)
}

/// `snapshot` as the session publishes its next transcript.
fn next(
    mut snapshot: SessionSnapshot,
    change: impl FnOnce(&mut SessionSnapshot),
) -> SessionSnapshot {
    change(&mut snapshot);
    snapshot.transcript_revision += 1;
    snapshot
}

fn with_voice(snapshot: &SessionSnapshot, from: u32, to: u32) -> SessionSnapshot {
    next(snapshot.clone(), |s| {
        s.passages = s
            .passages
            .iter()
            .cloned()
            .map(|mut p| {
                if p.speaker == Some(SpeakerId(from)) {
                    p.speaker = Some(SpeakerId(to));
                }
                p
            })
            .collect::<Vec<_>>()
            .into();
    })
}

#[test]
fn motion_a_new_speakers_card_grows_in() {
    let (mut rt, publisher, _commands) = four_voices_live(false);
    let mut more = four_voices();
    let mut said = more.passages[0].clone();
    said.speaker = Some(SpeakerId(5));
    said.start = more.passages.last().unwrap().end;
    said.end = said.start;
    more.passages = more
        .passages
        .iter()
        .cloned()
        .chain([said])
        .collect::<Vec<_>>()
        .into();
    publisher.publish(next(more, |_| {}));
    rt.frame(FRAME);
    rt.frame(FRAME);
    let card = shown(&rt, "voice-5-trigger");
    assert!(
        card.scale < 1.0 && card.opacity < 1.0,
        "growing in: {card:?}"
    );
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, "voice-5-trigger")));
}

#[test]
fn motion_a_merged_card_folds_into_the_other() {
    let (mut rt, publisher, commands) = four_voices_live(false);
    // Voice 3 ("Speaker 4") is third on the beam, Grace (voice 1) second.
    let grace = shown(&rt, "beam-1").rect;
    let merged = shown(&rt, "beam-3").rect;
    assert!(merged[0] > grace[0]);
    click(&mut rt, "beam-3");
    // Rename…, Reset name, the separator and label, then Merge into
    // Speaker 1, Grace, Speaker 3.
    click(&mut rt, "voice-3-item5");
    let Ok(Command::Speakers(SpeakerEdit::Merge { from, into })) =
        commands.recv_timeout(std::time::Duration::from_secs(5))
    else {
        panic!("a merge");
    };
    assert_eq!((from, into), (SpeakerId(3), SpeakerId(1)));
    publisher.publish(with_voice(&four_voices(), 3, 1));
    rt.frame(FRAME);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let folding = leaving(&rt, "beam-3").expect("folding away");
    assert!(
        folding.rect[0] < merged[0] && folding.scale < 1.0,
        "toward Grace's card: {folding:?}"
    );
    settle(&mut rt);
    assert!(rt.find("beam-3").is_none());
    assert!(at_rest(&shown(&rt, "beam-1")));
}

#[test]
fn motion_a_renamed_speakers_name_cross_fades() {
    let (mut rt, publisher, _commands) = four_voices_live(false);
    assert_eq!(text_of(&rt, "beam-name-3").as_deref(), Some("Speaker 4"));
    publisher.publish(next(four_voices(), |s| {
        std::sync::Arc::make_mut(&mut s.speaker_names).insert(SpeakerId(3), "Ada".into());
    }));
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(
        shown(&rt, "name-Ada").opacity < 1.0,
        "the new name fades in"
    );
    assert!(leaving(&rt, "name-Speaker 4").is_some(), "over the old one");
    settle(&mut rt);
    assert_eq!(text_of(&rt, "beam-name-3").as_deref(), Some("Ada"));
    assert!(leaving(&rt, "name-Speaker 4").is_none());

    let (mut rt, publisher, _commands) = four_voices_live(true);
    publisher.publish(with_voice(&four_voices(), 3, 1));
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(
        leaving(&rt, "beam-3").is_none_or(|e| close(e.rect[0], e.target[0])),
        "Reduce Motion: no fold, a fade in place"
    );
}

/// A third alert, as the alerts' thread publishes it.
fn third_alert(rt: &mut Runtime<Ui>) {
    let mut three = scenes::alerts(&rt.state.snapshot);
    three.alerts.push(Alert {
        rule: "Competitor".into(),
        when: "the prospect mentions a competitor".into(),
        cue: String::new(),
        at: rt.state.snapshot.passages[5].start,
    });
    rt.state.show_alerts(three);
    rt.invalidate();
}

#[test]
fn motion_counts_pop_and_roll_up() {
    let mut rt = scene("alert-notice");
    assert_eq!(text_of(&rt, "strip-tab-alerts-badge").as_deref(), Some("2"));
    third_alert(&mut rt);
    for _ in 0..6 {
        rt.frame(FRAME);
    }
    let pop = shown(&rt, "strip-tab-alerts-badge-pop-3");
    assert!(pop.scale > 1.02, "the badge swells: {pop:?}");
    let count = shown(&rt, "alerts-pop-3");
    assert!(
        count.scale > 1.02,
        "the title bar's count swells: {count:?}"
    );
    // The digit rolls: the old face moves away on the wheel while the new one rolls in.
    assert!(
        rt.elements().iter().any(|e| {
            e.text.as_deref() == Some("2") && (e.exiting || !close(e.rect[1], e.target[1]))
        }),
        "the old digit rolls away"
    );
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, "strip-tab-alerts-badge-pop-3")));
    assert_eq!(text_of(&rt, "strip-tab-alerts-badge").as_deref(), Some("3"));
    assert_eq!(text_of(&rt, "alerts-count").as_deref(), Some("3 alerts"));

    let mut rt = reduced(scene("alert-notice"));
    third_alert(&mut rt);
    for _ in 0..6 {
        rt.frame(FRAME);
    }
    let pop = shown(&rt, "strip-tab-alerts-badge-pop-3");
    assert!((pop.scale - 1.0).abs() < 1e-3, "Reduce Motion: no swell");
}

#[test]
fn motion_pages_cross_fade_and_the_sidebar_selection_glides() {
    let mut rt = scene("recording");
    let [first, second] = rt
        .state
        .recents()
        .iter()
        .filter_map(|r| match r {
            attune_app::screen::Recent::Meeting {
                id,
                in_project: false,
                ..
            } => Some(*id),
            _ => None,
        })
        .take(2)
        .collect::<Vec<_>>()[..]
    else {
        panic!("two meetings in Recents");
    };
    assert!(
        at(&rt, "nav-selection").is_some(),
        "New meeting is selected"
    );
    click_once(&mut rt, &format!("recent-{}", first.0));
    rt.frame(FRAME);
    assert_eq!(rt.state.page, Page::Meeting(first), "selected on the press");
    let page = shown(&rt, &format!("page-{}", first.0));
    assert!(
        page.opacity < 1.0 && page.rect[1] > page.target[1],
        "rising in: {page:?}"
    );
    assert!(
        leaving(&rt, "page-live").is_some(),
        "the live page fades out"
    );
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, &format!("page-{}", first.0))));
    assert!(leaving(&rt, "page-live").is_none());
    let row = shown(&rt, &format!("recent-{}", first.0)).rect;
    let marker = shown(&rt, "recent-selection");
    assert!(at_rest(&marker));
    assert!(close(marker.rect[1], row[1] + 2.0), "{marker:?} on {row:?}");

    // To the next meeting: the selection glides there.
    click_once(&mut rt, &format!("recent-{}", second.0));
    rt.frame(FRAME);
    rt.frame(FRAME);
    let to = shown(&rt, &format!("recent-{}", second.0)).rect;
    let marker = shown(&rt, "recent-selection");
    assert!(
        (marker.rect[1] - row[1] - 2.0).abs() > 0.5 && (marker.rect[1] - to[1] - 2.0).abs() > 0.5,
        "between the rows: {marker:?}"
    );
    settle(&mut rt);
    assert!(close(shown(&rt, "recent-selection").rect[1], to[1] + 2.0));

    // Search, and back to the live meeting.
    shortcut(&mut rt, 'k', false);
    rt.frame(FRAME);
    assert!(shown(&rt, "page-search").opacity < 1.0);
    settle(&mut rt);
    click_once(&mut rt, keys::NEW_MEETING);
    rt.frame(FRAME);
    assert!(shown(&rt, "page-live").opacity < 1.0);
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, "page-live")));

    let mut rt = reduced(scene("recording"));
    click_once(&mut rt, &format!("recent-{}", first.0));
    rt.frame(FRAME);
    let page = shown(&rt, &format!("page-{}", first.0));
    assert!(
        close(page.rect[1], page.target[1]),
        "Reduce Motion: no rise"
    );
}

#[test]
fn motion_menus_scale_in_from_their_trigger_and_leave_quicker() {
    let mut rt = scene("idle");
    click_once(&mut rt, "setup-type-button");
    rt.frame(FRAME);
    let menu = shown(&rt, "setup-type-menu");
    assert!(
        menu.scale < 1.0 && menu.opacity < 1.0,
        "coming in: {menu:?}"
    );
    settle(&mut rt);
    let open = shown(&rt, "setup-type-menu");
    assert!(at_rest(&open));
    // Escape closes it; it is gone sooner than it took to come.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    let mut frames = 0;
    while rt
        .elements()
        .iter()
        .any(|e| e.key.as_deref() == Some("setup-type-menu"))
    {
        rt.frame(FRAME);
        frames += 1;
        assert!(frames < 60, "it leaves");
    }
    let mut rt = scene("idle");
    click_once(&mut rt, "setup-type-button");
    let mut opening = 0;
    while !at(&rt, "setup-type-menu").is_some_and(|e| at_rest(&e)) {
        rt.frame(FRAME);
        opening += 1;
        assert!(opening < 60, "it opens");
    }
    assert!(frames < opening, "out in {frames} frames, in in {opening}");

    let mut rt = reduced(scene("idle"));
    click_once(&mut rt, "setup-type-button");
    rt.frame(FRAME);
    let menu = shown(&rt, "setup-type-menu");
    assert!((menu.scale - 1.0).abs() < 1e-3, "Reduce Motion: no scale");
}

#[test]
fn motion_the_project_dialog_scales_in() {
    let mut rt = scene("project-editor");
    let layer = format!("{}-layer", keys::PROJECT_DIALOG);
    click(&mut rt, keys::PROJECT_CANCEL);
    assert!(rt.find(&layer).is_none(), "closed");
    // Edit project… from the project's menu in the sidebar.
    let project = rt
        .elements()
        .into_iter()
        .find(|e| e.text.as_deref() == Some("Ledgerline pilot"))
        .and_then(|e| e.key)
        .and_then(|k| k.strip_prefix("project-name-").map(str::to_string))
        .expect("the project's row");
    let (x, y) = rt.find(&format!("project-{project}")).unwrap();
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(FRAME);
    rt.resolve_popup(Some("edit")).unwrap();
    rt.frame(FRAME);
    let dialog = shown(&rt, &layer);
    assert!(dialog.scale < 1.0 && dialog.opacity < 1.0, "{dialog:?}");
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, &layer)));
}

/// `snapshot` with `passage` said after its last.
fn with_passage(snapshot: &SessionSnapshot, passage: Passage) -> SessionSnapshot {
    next(snapshot.clone(), |s| {
        s.passages = s
            .passages
            .iter()
            .cloned()
            .chain([passage])
            .collect::<Vec<_>>()
            .into();
    })
}

/// A passage after `snapshot`'s last, by its first speaker.
fn arriving(snapshot: &SessionSnapshot) -> Passage {
    let last = snapshot.passages.last().unwrap();
    Passage {
        id: PassageId(TurnId(last.id.0.0 + 100)),
        start: last.end,
        end: last.end,
        final_text: "Then that is settled.".into(),
        ..last.clone()
    }
}

/// The session's next snapshot after `now`, its last passage reading
/// `settled` then the draft `draft`; `now` becomes it.
fn drafting(now: &mut SessionSnapshot, settled: &str, draft: &str) -> SessionSnapshot {
    *now = next(now.clone(), |s| {
        let mut passages = s.passages.to_vec();
        let last = passages.last_mut().unwrap();
        last.final_text = settled.into();
        last.draft_text = draft.into();
        s.passages = passages.into();
    });
    now.clone()
}

/// The elements whose key starts with `prefix`.
fn starting(rt: &Runtime<Ui>, prefix: &str) -> Vec<ElementInfo> {
    rt.elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(prefix)))
        .collect()
}

#[test]
fn motion_a_new_passage_rises_in_without_moving_the_rows_on_screen() {
    let (mut rt, publisher, _commands) = four_voices_live(false);
    let before = four_voices();
    let first = format!("passage-{}", before.passages[0].id);
    let resting = shown(&rt, &first).rect;
    let new = arriving(&before);
    let key = format!("passage-{}", new.id);
    publisher.publish(with_passage(&before, new));
    rt.frame(FRAME);
    rt.frame(FRAME);
    let row = shown(&rt, &key);
    assert!(
        row.opacity < 1.0 && row.rect[1] > row.target[1] + 0.5,
        "rising in: {row:?}"
    );
    let still = |rect: [f32; 4]| (0..4).all(|i| close(rect[i], resting[i]));
    assert!(still(shown(&rt, &first).rect), "rows on screen hold still");
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, &key)));
    assert!(still(shown(&rt, &first).rect));

    // Back on the live page later, its rows are there, not arriving.
    rt.update(|ui, _| ui.page = Page::Search);
    settle(&mut rt);
    rt.update(|ui, _| ui.page = Page::Live);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let (row, top) = (shown(&rt, &key), shown(&rt, &first));
    assert!(
        close(row.rect[1] - top.rect[1], row.target[1] - top.target[1]),
        "no rise: {row:?}"
    );
}

#[test]
fn motion_a_new_passage_under_reduce_motion_only_fades_in() {
    let (mut rt, publisher, _commands) = four_voices_live(true);
    let before = four_voices();
    let new = arriving(&before);
    let key = format!("passage-{}", new.id);
    publisher.publish(with_passage(&before, new));
    rt.frame(FRAME);
    rt.frame(FRAME);
    let row = shown(&rt, &key);
    assert!(close(row.rect[1], row.target[1]), "no travel: {row:?}");
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, &key)));
}

#[test]
fn motion_a_draft_settles_in_place() {
    let (mut rt, publisher, _commands) = four_voices_live(false);
    let mut now = four_voices();
    let id = now.passages.last().unwrap().id;
    let words = format!("text-{id}");
    let drafts = format!("draft-{id}-");
    publisher.publish(drafting(
        &mut now,
        "Good, and the",
        "budget goes to finance",
    ));
    settle(&mut rt);
    let [draft] = &starting(&rt, &drafts)[..] else {
        panic!("one draft over the words");
    };
    let under = shown(&rt, &words).rect;
    assert!(
        close(draft.rect[0], under[0]) && close(draft.rect[1], under[1]),
        "laid over the words: {draft:?} {under:?}"
    );
    assert!(close(draft.rect[2], under[2]), "{draft:?} {under:?}");

    // Some words settle, the rest stay a draft: the old slant clears at once
    // (no per-word settle spring), the rest stay slanted, and nothing moves.
    publisher.publish(drafting(
        &mut now,
        "Good, and the budget goes",
        "to finance on Thursday.",
    ));
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(
        leaving(&rt, draft.key.as_deref().unwrap()).is_none(),
        "old draft clears at once without an exit fade"
    );
    let tail: Vec<_> = starting(&rt, &drafts)
        .into_iter()
        .filter(|e| !e.exiting)
        .collect();
    assert_eq!(tail.len(), 1, "{tail:?}");
    assert!(
        tail[0].opacity > 0.999,
        "still a draft at once: {:?}",
        tail[0]
    );
    assert_eq!(
        shown(&rt, &words).rect[..2],
        under[..2],
        "the words hold still"
    );

    // All of it settles: the slant clears at once and leaves the words upright.
    publisher.publish(drafting(
        &mut now,
        "Good, and the budget goes to finance on Thursday.",
        "",
    ));
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(starting(&rt, &drafts).is_empty(), "gone at once");
    assert_eq!(shown(&rt, &words).rect[..2], under[..2]);
}

#[test]
fn motion_a_draft_under_reduce_motion_settles_at_once() {
    let (mut rt, publisher, _commands) = four_voices_live(true);
    let mut now = four_voices();
    let id = now.passages.last().unwrap().id;
    let drafts = format!("draft-{id}-");
    publisher.publish(drafting(
        &mut now,
        "Good, and the",
        "budget goes to finance",
    ));
    settle(&mut rt);
    assert_eq!(starting(&rt, &drafts).len(), 1);
    publisher.publish(drafting(
        &mut now,
        "Good, and the budget goes to finance",
        "",
    ));
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(
        starting(&rt, &drafts).iter().all(|e| e.opacity == 0.0),
        "{:?}",
        starting(&rt, &drafts)
    );
}

/// Holds a press on the element keyed `key` for a while: how small it
/// drew while held, then releases it.
fn held(rt: &mut Runtime<Ui>, key: &str) -> f32 {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key}"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(FRAME);
    let first = shown(rt, key).scale;
    assert!(
        first < 1.0,
        "{key} starts shrinking on the next frame: {first}"
    );
    for _ in 0..30 {
        rt.frame(FRAME);
    }
    let scale = shown(rt, key).scale;
    rt.pointer_up(x, y);
    scale
}

#[test]
fn motion_controls_shrink_while_pressed_spring_back_and_act_as_before() {
    let (mut rt, publisher, commands) = four_voices_live(false);
    // A button in the transport: it acts when the press ends, as before.
    let scale = held(&mut rt, keys::STOP);
    assert!((scale - motion::PRESS).abs() < 1e-3, "held: {scale}");
    rt.frame(FRAME);
    assert!(matches!(commands.try_recv(), Ok(Command::Stop)));
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, keys::STOP)));
    // A tab of the closed panel, which opens it when the press ends, and a
    // speaker's card.
    let tab = "strip-tab-map";
    assert!(held(&mut rt, tab) < 1.0, "{tab}");
    settle(&mut rt);
    assert!(rt.find(keys::SIDE_PANEL).is_some(), "opened");
    assert!(held(&mut rt, "beam-1") < 1.0);
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, "beam-1")), "springs back");
    drop(publisher);

    // The timeline's bars and lanes, and a topic's card.
    let mut rt = scene("topics");
    for key in ["lane-visit-2-0", "who-spoke-0", "lane-label-2", "topic-2"] {
        assert!(held(&mut rt, key) < 1.0, "{key}");
        settle(&mut rt);
    }
    // A row of the sidebar opens its page on the pointer's down, while
    // the press is still held and the row drawn smaller.
    let mut rt = scene("recording");
    let (x, y) = rt.find(keys::SEARCH).unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(FRAME);
    assert_eq!(rt.state.page, Page::Search, "opened on the down");
    // The down's own commit (the page it opens) holds Rune's press state
    // back one frame, its press tint as much as its scale; the page's
    // cross-fade and the selection's glide move on the first.
    rt.frame(FRAME);
    assert!(shown(&rt, keys::SEARCH).scale < 1.0);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, keys::SEARCH)));
}

#[test]
fn motion_controls_under_reduce_motion_do_not_shrink() {
    let (mut rt, _publisher, commands) = four_voices_live(true);
    let (x, y) = rt.find(keys::STOP).unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    settle(&mut rt);
    assert_eq!(shown(&rt, keys::STOP).scale, 1.0);
    rt.pointer_up(x, y);
    rt.frame(FRAME);
    assert!(matches!(commands.try_recv(), Ok(Command::Stop)));
}

/// The flash on screen that is not leaving: its key and its element.
fn flash(rt: &Runtime<Ui>) -> Option<ElementInfo> {
    starting(rt, "flash-").into_iter().find(|e| !e.exiting)
}

/// The row the flash `f` is on.
fn flashed_row(f: &ElementInfo) -> String {
    let key = f.key.as_deref().unwrap();
    let id = key
        .strip_prefix("flash-")
        .and_then(|rest| rest.rsplit_once('-'))
        .unwrap()
        .0;
    format!("passage-{id}")
}

fn frames(rt: &mut Runtime<Ui>, seconds: f64) {
    for _ in 0..(seconds / FRAME).ceil() as usize {
        rt.frame(FRAME);
    }
}

#[test]
fn motion_a_jump_flashes_the_row_it_lands_on_then_fades() {
    let mut rt = scene("topics");
    assert!(flash(&rt).is_none());
    click_once(&mut rt, "lane-visit-2-0");
    // Virtual rows materialize the target passage once the smooth scroll brings
    // it into overscan (frame 13 / 108 ms at 120 Hz, before it enters the
    // viewport); allow a small margin over that.
    let first = (0..16)
        .find_map(|_| {
            rt.frame(FRAME);
            flash(&rt)
        })
        .expect("a flash from the press");
    let row = flashed_row(&first);
    assert!(first.opacity < 1.0, "comes up: {first:?}");
    let mut visible_flash_frames = usize::from(visible_rows(&rt).contains(&row));
    let mut peak_visible_opacity = if visible_flash_frames > 0 {
        first.opacity
    } else {
        0.0
    };
    let mut up = None;
    for step in 1..=(0.25 / FRAME).ceil() as usize {
        rt.frame(FRAME);
        if let Some(fl) = flash(&rt)
            && visible_rows(&rt).contains(&row)
        {
            visible_flash_frames += 1;
            peak_visible_opacity = peak_visible_opacity.max(fl.opacity);
            if step == (0.25 / FRAME).ceil() as usize {
                up = Some(fl);
            }
        }
    }
    let up = up.expect("flash visible while the target row is in view");
    assert!(
        peak_visible_opacity > 0.95 && up.opacity > 0.95,
        "held at full opacity while the row is in view: peak={peak_visible_opacity} {up:?}"
    );
    assert!(visible_rows(&rt).contains(&row), "{row} centred");
    let on = shown(&rt, &row).rect;
    assert!(
        up.rect[1] >= on[1] - 0.5 && up.rect[1] + up.rect[3] <= on[1] + on[3] + 0.5,
        "over its row: {up:?} {on:?}"
    );
    for _ in 0..(0.4 / FRAME).ceil() as usize {
        rt.frame(FRAME);
        if flash(&rt).is_some() && visible_rows(&rt).contains(&row) {
            visible_flash_frames += 1;
        }
    }
    let fading = flash(&rt).unwrap();
    assert!(fading.opacity < up.opacity, "fading: {fading:?}");
    assert!(
        visible_flash_frames >= 60,
        "flash stayed visible while {row} was in view for only {visible_flash_frames} frames"
    );
    frames(&mut rt, 0.5);
    assert!(flash(&rt).is_none(), "gone after the flash");

    // The same jump again flashes again.
    click_once(&mut rt, "lane-visit-2-0");
    rt.frame(FRAME);
    assert!(flash(&rt).is_some());
}

#[test]
fn motion_a_search_result_flashes_the_passage_it_opens() {
    let mut rt = scene("search");
    let hit = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .find(|k| k.starts_with("hit-label-"))
        .expect("a passage found");
    click_once(&mut rt, &hit);
    frames(&mut rt, 0.2);
    let up = flash(&rt).expect("the passage it opened flashes");
    let row = flashed_row(&up);
    assert!(
        common::visible_rows_in(&rt, keys::MEETING_TRANSCRIPT).contains(&row),
        "{row}"
    );
    frames(&mut rt, 1.0);
    assert!(flash(&rt).is_none());
}

#[test]
fn motion_a_jump_under_reduce_motion_highlights_still_until_it_ends() {
    let mut rt = reduced(scene("topics"));
    click_once(&mut rt, "lane-visit-2-0");
    rt.frame(FRAME);
    let still = flash(&rt).expect("a flash");
    assert!(still.opacity > 0.999, "no fade in: {still:?}");
    let row = flashed_row(&still);
    assert!(visible_rows(&rt).contains(&row), "there at once");
    frames(&mut rt, 0.5);
    assert!(flash(&rt).unwrap().opacity > 0.999, "no fade");
    frames(&mut rt, 0.6);
    assert!(flash(&rt).is_none());
}

#[test]
fn motion_the_transport_morphs_from_one_control_to_the_next() {
    let (mut rt, publisher, _commands) = four_voices_live(false);
    let tray = shown(&rt, "transport").rect;
    publisher.publish(next(four_voices(), |s| s.phase = Phase::Paused));
    rt.frame(FRAME);
    rt.frame(FRAME);
    let resume = shown(&rt, keys::RESUME);
    assert!(resume.scale < 1.0 && resume.opacity < 1.0, "{resume:?}");
    let pause = leaving(&rt, keys::PAUSE).expect("Pause leaving");
    assert!(pause.scale < 1.0, "{pause:?}");
    let centre = |e: &ElementInfo| e.rect[0] + e.rect[2] / 2.0;
    assert!(close(centre(&pause), centre(&resume)), "in its place");
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, keys::RESUME)));

    // Stopped: Record grows in where the tray narrows to it.
    publisher.publish(next(four_voices(), |s| s.phase = Phase::Saved));
    rt.frame(FRAME);
    rt.frame(FRAME);
    let record = shown(&rt, keys::RECORD);
    assert!(record.scale < 1.0 && record.opacity < 1.0, "{record:?}");
    assert!(leaving(&rt, keys::STOP).is_some_and(|s| s.scale < 1.0));
    let moving = shown(&rt, "transport");
    assert!(moving.rect[2] < tray[2] && moving.rect[2] > moving.target[2]);
    settle(&mut rt);
    assert!(at_rest(&shown(&rt, keys::RECORD)));
    assert!(at_rest(&shown(&rt, "transport")));
}

#[test]
fn motion_the_transport_under_reduce_motion_only_fades() {
    let (mut rt, publisher, _commands) = four_voices_live(true);
    publisher.publish(next(four_voices(), |s| s.phase = Phase::Paused));
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert_eq!(shown(&rt, keys::RESUME).scale, 1.0);
}

/// The final pass's bar: how full it draws, and how full it will be.
fn filled(rt: &Runtime<Ui>) -> (f32, f32) {
    let bar = shown(rt, keys::FINAL_PASS_BAR).rect;
    let inside = |e: &ElementInfo| {
        e.rect[0] >= bar[0] - 0.5 && e.rect[0] + e.rect[2] <= bar[0] + bar[2] + 0.5
    };
    let part = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && inside(e) && !e.exiting)
            .unwrap_or_else(|| panic!("the bar's {key}"))
    };
    let (track, fill) = (part("track"), part("fill"));
    (
        fill.rect[2] / track.rect[2],
        fill.target[2] / track.target[2],
    )
}

fn transcribed(rt: &mut Runtime<Ui>, share: u8) {
    let id = rt.state.meeting().unwrap().saved().unwrap().id;
    rt.update(|ui, _| {
        ui.show_finishing(Progress {
            revision: u64::from(share),
            working: Some((id, Some(share))),
        });
    });
}

#[test]
fn motion_the_final_pass_bar_fills_smoothly_to_each_new_share() {
    let mut rt = scene("meeting-transcribing");
    let (now, _) = filled(&rt);
    assert!((now - 0.42).abs() < 0.03, "42 %: {now}");
    transcribed(&mut rt, 80);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let (moving, to) = filled(&rt);
    assert!((to - 0.80).abs() < 0.03, "{to}");
    assert!(moving > 0.42 && moving < 0.78, "filling: {moving}");
    settle(&mut rt);
    let (now, _) = filled(&rt);
    assert!((now - 0.80).abs() < 0.03, "{now}");

    let mut rt = reduced(scene("meeting-transcribing"));
    transcribed(&mut rt, 80);
    rt.frame(FRAME);
    let (now, _) = filled(&rt);
    assert!((now - 0.80).abs() < 0.03, "Reduce Motion: at once: {now}");
}
