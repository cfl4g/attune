//! Topics on screen: the cards in the side panel and the topic timeline
//! along the bottom, read from the element tree of the `topics` scene (a
//! live meeting of 40 passages with six topics, the first visited twice),
//! and pressed as a person would: a visit jumps the transcript there, a
//! topic's name opens its card, Show all shows every topic.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::screen::{Tab, Ui, keys};
use attune_core::transcript::PassageId;
use common::{FRAME, click, scene, settle, text_of, visible_rows};
use rune::{Key, KeyEvent, Mods, Runtime};

/// The scene's passage where share `share` of the meeting begins: its
/// topics change at fixed shares of its passages (`scenes::topic_map`).
fn passage_at_share(rt: &Runtime<Ui>, share: f64) -> PassageId {
    let passages = &rt.state.snapshot.passages;
    let count = passages.len() as f64;
    passages
        .iter()
        .enumerate()
        .find(|(index, _)| (*index as f64 + 0.5) / count >= share)
        .map(|(_, p)| p.id)
        .unwrap()
}

fn row(id: PassageId) -> String {
    format!("passage-{id}")
}

/// Whether the element keyed `key` lies inside the side panel's scrolling
/// body.
fn in_panel_view(rt: &Runtime<Ui>, key: &str) -> bool {
    let elements = rt.elements();
    let rect = |key: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
    };
    let (Some(body), Some(card)) = (rect(keys::PANEL_BODY), rect(key)) else {
        return false;
    };
    // Half a point for rounding at the body's ends.
    card[1] >= body[1] - 0.5 && card[1] + card[3] <= body[1] + body[3] + 0.5
}

/// Presses the element keyed `key` and draws one frame: what the frame the
/// press draws shows.
fn press(rt: &mut Runtime<Ui>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key} to press"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(FRAME);
}

/// How far the centre of row `row` is from the centre of the viewport
/// keyed `list`, in points; `None` when the row is not built.
fn off_centre(rt: &Runtime<Ui>, list: &str, row: &str) -> Option<f32> {
    let elements = rt.elements();
    let rect = |key: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
    };
    let (view, row) = (rect(list)?, rect(row)?);
    Some((row[1] + row[3] / 2.0) - (view[1] + view[3] / 2.0))
}

/// The scroll offset of the transcript on screen, as its view last
/// reported it.
fn offset(rt: &Runtime<Ui>) -> f32 {
    rt.state.scroll_at().offset
}

/// A press on `key` starts rolling the transcript keyed `list` in the
/// frame the press draws, with no poll after it (a still window draws no
/// frame of its own), glides over several frames rather than landing in
/// one, and lands with `target` centred.
fn assert_rolls_to(mut rt: Runtime<Ui>, key: &str, list: &str, target: &str) {
    rt.poll = None;
    let before = offset(&rt);
    press(&mut rt, key);
    let first = offset(&rt);
    settle(&mut rt);
    let landed = offset(&rt);
    assert!(
        (first - before).abs() > 1.0,
        "{key}: the transcript moved in the press's own frame ({before} -> {first})"
    );
    assert!(
        (landed - first).abs() > 1.0 && (first - before).signum() == (landed - first).signum(),
        "{key}: it rolled on over later frames ({before} -> {first} -> {landed})"
    );
    let off = off_centre(&rt, list, target).unwrap_or(f32::MAX);
    let at = rt.state.scroll_at();
    let at_an_end = landed < 1.0 || landed > at.max - 1.0;
    assert!(
        off.abs() < 2.0 || at_an_end,
        "{key}: {target} centred, or the transcript at its end; {off} pt off at {landed} of {}",
        at.max
    );
}

#[test]
fn topic_cards_show_each_topic_with_its_length_summary_speakers_and_visits() {
    let rt = scene("topics");
    assert_eq!(text_of(&rt, "topic-count").as_deref(), Some("6"));
    let labels: Vec<String> = (0..6)
        .map(|n| text_of(&rt, &format!("topic-label-{n}")).unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "Quarterly budget",
            "Hiring plan",
            "Vendor contract",
            "Team offsite",
            "Release checklist",
            "Pricing page"
        ]
    );
    assert_eq!(
        text_of(&rt, "topic-summary-0").as_deref(),
        Some(
            "Speaker 2 wants the budget split into smaller pieces; Speaker 1 agrees if travel stays flat."
        ),
        "the model's references read as the speakers' names"
    );
    assert_eq!(
        text_of(&rt, "topic-summary-5").as_deref(),
        Some("A summary follows as the topic develops.")
    );
    assert_eq!(text_of(&rt, "topic-length-0").as_deref(), Some("1 min"));
    // The meeting is on the last topic now; nothing else reads NOW.
    assert_eq!(text_of(&rt, "topic-now-5").as_deref(), Some("NOW"));
    assert!((0..5).all(|n| rt.find(&format!("topic-now-{n}")).is_none()));
    // Who spoke, most first, and both visits of the first topic.
    assert!(
        text_of(&rt, "topic-speaker-0-0")
            .unwrap()
            .starts_with("Speaker ")
    );
    assert_eq!(text_of(&rt, "topic-visit-0-0").as_deref(), Some("00:00"));
    assert!(rt.find("topic-visit-0-1").is_some());
    assert!(rt.find("topic-visit-1-1").is_none(), "one visit");
}

#[test]
fn timeline_shows_the_last_four_topics_until_the_person_shows_all() {
    let mut rt = scene("topics");
    let lanes = |rt: &Runtime<Ui>| -> Vec<bool> {
        (0..6)
            .map(|n| rt.find(&format!("lane-{n}")).is_some())
            .collect()
    };
    assert_eq!(lanes(&rt), [false, false, true, true, true, true]);
    assert!(common::texts(&rt).contains(&"Show all 6 topics".to_string()));
    assert!(rt.find(keys::SPEAKER_STRIP).is_some());

    click(&mut rt, keys::ALL_TOPICS);
    assert_eq!(lanes(&rt), [true; 6]);
    // Two visits of the first topic, one of each other.
    assert!(rt.find("lane-visit-0-1").is_some());
    assert!(rt.find("lane-visit-1-1").is_none());

    click(&mut rt, keys::ALL_TOPICS);
    assert_eq!(lanes(&rt), [false, false, true, true, true, true]);
}

#[test]
fn timeline_a_press_on_a_visit_jumps_the_transcript_to_where_it_began() {
    let mut rt = scene("topics");
    let first = row(passage_at_share(&rt, 0.0));
    let comeback = row(passage_at_share(&rt, 0.45));
    assert!(
        !visible_rows(&rt).contains(&comeback),
        "the transcript follows the latest words"
    );

    click(&mut rt, keys::ALL_TOPICS);
    click(&mut rt, "lane-visit-0-1");
    assert!(
        visible_rows(&rt).contains(&comeback),
        "{comeback} in {:?}",
        visible_rows(&rt)
    );
    assert!(
        rt.state.is_away(),
        "away from the latest words, as scrolling up is"
    );

    // A visit's time on its card jumps the same way.
    click(&mut rt, "topic-visit-0-0");
    assert!(visible_rows(&rt).contains(&first));
}

#[test]
fn timeline_a_press_on_a_visit_rolls_the_transcript_from_the_press_and_centres_it() {
    // Issue #42: the jump waited for the next poll, then landed in one step.
    let rt = scene("topics");
    let target = row(passage_at_share(&rt, 0.30));
    assert_rolls_to(rt, "lane-visit-2-0", keys::TRANSCRIPT, &target);
}

#[test]
fn every_jump_to_the_transcript_rolls_from_the_press() {
    // Other callers of the same jump, a card's visit time and the speaker
    // strip. Loops', alerts', notes' and outcomes' times call it the same
    // way: `jump_to` takes the press's `Tx`.
    let rt = scene("topics");
    let first = row(passage_at_share(&rt, 0.0));
    assert_rolls_to(rt, "topic-visit-0-0", keys::TRANSCRIPT, &first);
    let rt = scene("topics");
    let first = row(passage_at_share(&rt, 0.0));
    assert_rolls_to(rt, "who-spoke-0", keys::TRANSCRIPT, &first);
}

#[test]
fn an_agenda_item_the_meeting_took_up_rolls_the_transcript_to_where_it_did() {
    let rt = scene("meeting-topics");
    // A2 came up at the eighth passage (`scenes::library`).
    let passages = rt.state.meeting().unwrap().saved().unwrap().passages();
    let target = row(passages[7].id);
    assert_rolls_to(rt, "agenda-A2", keys::MEETING_TRANSCRIPT, &target);
    let rt = scene("meeting-topics");
    assert!(
        rt.find("agenda-A3").is_some(),
        "an item never taken up is listed"
    );
}

#[test]
fn under_reduce_motion_a_jump_lands_in_the_press_frame() {
    let mut rt = scene("topics");
    rt.set_system_reduced_motion(true);
    settle(&mut rt);
    let target = row(passage_at_share(&rt, 0.30));
    press(&mut rt, "lane-visit-2-0");
    let off = off_centre(&rt, keys::TRANSCRIPT, &target).unwrap_or(f32::MAX);
    assert!(off.abs() < 2.0, "{target} centred at once, {off} pt off");
}

#[test]
fn timeline_a_press_on_a_visit_opens_the_map_and_pulses_its_topics_card() {
    let mut rt = scene("topics");
    // On the Loops tab, then closed with ⌘I.
    click(&mut rt, Tab::Loops.key());
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    settle(&mut rt);
    assert!(rt.find(keys::SIDE_PANEL).is_none());

    press(&mut rt, "lane-visit-2-0");
    assert!(rt.find(keys::SIDE_PANEL).is_some(), "the panel opens");
    assert_eq!(rt.state.panel_tab(), Tab::Map);
    let pulses = |rt: &Runtime<Ui>| {
        rt.elements()
            .into_iter()
            .filter_map(|e| e.key)
            .filter(|k| k.starts_with("topic-pulse-"))
            .collect::<Vec<_>>()
    };
    assert_eq!(pulses(&rt).len(), 1);
    assert!(
        pulses(&rt)[0].starts_with("topic-pulse-2-"),
        "{:?}",
        pulses(&rt)
    );
    settle(&mut rt);
    assert!(
        in_panel_view(&rt, "topic-2"),
        "the card is scrolled into view"
    );
    // It pulses for 1.6 s, then is gone.
    for _ in 0..3 {
        settle(&mut rt);
    }
    assert!(pulses(&rt).is_empty(), "{:?}", pulses(&rt));
    assert_eq!(rt.state.pulsing(), None);
}

#[test]
fn timeline_a_press_on_the_speaker_strip_jumps_to_that_moment() {
    let mut rt = scene("topics");
    let first = row(passage_at_share(&rt, 0.0));
    click(&mut rt, "who-spoke-0");
    assert!(
        visible_rows(&rt).contains(&first),
        "{:?}",
        visible_rows(&rt)
    );
}

#[test]
fn timeline_a_press_on_a_topics_name_opens_its_card_in_the_side_panel() {
    let mut rt = scene("topics");
    // On the Loops tab, then closed with ⌘I.
    click(&mut rt, Tab::Loops.key());
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    common::settle(&mut rt);
    assert!(rt.find(keys::SIDE_PANEL).is_none());

    click(&mut rt, "lane-label-2");
    assert!(rt.find(keys::SIDE_PANEL).is_some());
    assert_eq!(rt.state.panel_tab(), Tab::Map);
    common::settle(&mut rt);
    assert!(
        in_panel_view(&rt, "topic-2"),
        "the card is scrolled into view"
    );
}

#[test]
fn timeline_on_a_saved_meeting_jumps_its_transcript() {
    let mut rt = scene("saved-long");
    let page = rt.state.meeting().unwrap();
    assert_eq!(page.saved().unwrap().topics.len(), 6);
    // The last topic, from 85 % of the meeting on.
    let passages = attune_app::scenes::saved_long().passages();
    let count = passages.len() as f64;
    let target = passages
        .iter()
        .enumerate()
        .find(|(index, _)| (*index as f64 + 0.5) / count >= 0.85)
        .map(|(_, p)| row(p.id))
        .unwrap();
    let shown = |rt: &Runtime<Ui>| common::visible_rows_in(rt, keys::MEETING_TRANSCRIPT);
    assert!(!shown(&rt).contains(&target), "the page opens at the top");

    click(&mut rt, "lane-visit-5-0");
    assert!(shown(&rt).contains(&target), "{target} in {:?}", shown(&rt));
    // The panel opens on the topic's card.
    assert_eq!(rt.state.saved_tab(), Tab::Map);
    assert!(in_panel_view(&rt, "topic-5"));
}

#[test]
fn timeline_on_a_saved_meeting_rolls_its_transcript_from_the_press() {
    let rt = scene("saved-long");
    let passages = attune_app::scenes::saved_long().passages();
    let count = passages.len() as f64;
    let target = passages
        .iter()
        .enumerate()
        .find(|(index, _)| (*index as f64 + 0.5) / count >= 0.55)
        .map(|(_, p)| row(p.id))
        .unwrap();
    assert_rolls_to(rt, "lane-visit-3-0", keys::MEETING_TRANSCRIPT, &target);
}

/// The topics scene's map with the meeting's last stretch (from 85 %) on
/// `topic` (a slug of `scenes::topic_map`) and, if given, an open loop
/// raised at `raised` of the meeting.
fn moved_to(rt: &Runtime<Ui>, topic: &str, raised: Option<f64>) -> attune_agents::MapSnapshot {
    use attune_agents::live_map::{LoopKind, LoopStatus, OpenLoop};
    let mut map = rt.state.map().clone();
    let last: Vec<PassageId> = {
        let passages = &rt.state.snapshot.passages;
        let count = passages.len() as f64;
        passages
            .iter()
            .enumerate()
            .filter(|(index, _)| (*index as f64 + 0.5) / count >= 0.85)
            .map(|(_, p)| p.id)
            .collect()
    };
    for t in &mut map.map.topics {
        t.passages.retain(|p| !last.contains(p));
    }
    map.map.topics.retain(|t| !t.passages.is_empty());
    let to = map.map.topics.iter_mut().find(|t| t.id == topic).unwrap();
    to.passages.extend(last);
    if let Some(share) = raised {
        map.map.loops.push(OpenLoop {
            id: "L9".into(),
            kind: LoopKind::Question,
            text: "Does {P1} sign off on travel?".into(),
            status: LoopStatus::Open,
            passages: vec![passage_at_share(rt, share)],
            outcome: None,
            closing: Vec::new(),
            edited: false,
        });
    }
    map
}

fn show(rt: &mut Runtime<Ui>, map: attune_agents::MapSnapshot) {
    rt.update(move |ui, _| ui.show_map(map));
    settle(rt);
}

#[test]
fn timeline_a_topic_back_while_its_loop_is_open_says_so_and_its_card_lists_the_loop() {
    let mut rt = scene("topics");
    // The meeting is back on the budget a third time while a question
    // raised on it is open.
    let map = moved_to(&rt, "budget", Some(0.05));
    show(&mut rt, map);
    click(&mut rt, keys::ALL_TOPICS);
    assert_eq!(text_of(&rt, "lane-back-0").as_deref(), Some("back 3×"));
    assert!(rt.find("lane-back-1").is_none(), "hiring is not back");
    // Its card lists the loop, by name, and a press rolls the transcript
    // to where it was raised.
    let card_loop = "topic-loop-0-L9";
    assert!(
        common::texts(&rt).contains(&"Does Speaker 1 sign off on travel?".to_string()),
        "{:?}",
        common::texts(&rt)
    );
    let target = row(passage_at_share(&rt, 0.05));
    let rt2 = {
        let mut rt2 = scene("topics");
        let map = moved_to(&rt2, "budget", Some(0.05));
        show(&mut rt2, map);
        rt2
    };
    assert_rolls_to(rt2, card_loop, keys::TRANSCRIPT, &target);

    // Without an open loop on it, the same return reads as its length.
    let mut rt = scene("topics");
    let map = moved_to(&rt, "budget", None);
    show(&mut rt, map);
    click(&mut rt, keys::ALL_TOPICS);
    assert!(rt.find("lane-back-0").is_none());
}

#[test]
fn saved_topic_cards_list_the_loops_raised_on_them_open_and_closed() {
    let rt = scene("meeting-topics");
    // L2 was raised and closed on the budget, L3 on hiring (`scenes`).
    assert!(rt.find("topic-loop-0-L2").is_some());
    assert!(rt.find("topic-loop-1-L3").is_some());
    assert!(rt.find("topic-loop-0-L3").is_none());
}

#[test]
fn timeline_shows_where_the_reader_is_once_they_scroll_away() {
    let mut rt = scene("topics");
    // Following the latest words: no line.
    assert_eq!(rt.state.reader_line()[2], 0.0);
    click(&mut rt, keys::ALL_TOPICS);
    click(&mut rt, "lane-visit-2-0");
    assert!(rt.state.is_away());
    let line = rt.state.reader_line();
    assert_eq!(line[2], 1.5, "shown: {line:?}");
    // At the share of the meeting where the centered row on screen starts.
    let elements = rt.elements();
    let rect = |key: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("{key}"))
    };
    let (bar, drawn) = (rect(keys::SPEAKER_STRIP), rect("reader-strip"));
    let visible = common::visible_rows(&rt);
    let focus = visible[visible.len() / 2].clone();
    let passages = &rt.state.snapshot.passages;
    let start = passages
        .iter()
        .find(|p| format!("passage-{}", p.id) == focus)
        .unwrap()
        .start
        .as_secs_f64();
    let length = passages.last().unwrap().end.as_secs_f64();
    let expected = bar[0] + (start / length) as f32 * bar[2];
    assert!(
        (drawn[0] + 0.75 - expected).abs() < 2.0,
        "line at {} for {focus} at {expected}",
        drawn[0]
    );
    // The same line crosses each lane.
    assert!((rect("reader-2")[0] - drawn[0]).abs() < 0.5);

    // Back at the latest words, it goes.
    click(&mut rt, keys::JUMP);
    for _ in 0..4 {
        settle(&mut rt);
    }
    assert!(!rt.state.is_away());
    assert_eq!(rt.state.reader_line()[2], 0.0);
}

#[test]
fn saved_timeline_shows_where_the_reader_is_once_past_the_start() {
    let mut rt = scene("saved-long");
    assert_eq!(rt.state.reader_line()[2], 0.0, "at its start: no line");
    click(&mut rt, "lane-visit-5-0");
    let line = rt.state.reader_line();
    assert_eq!(line[2], 1.5, "{line:?}");
    // Most of the way along: the last topic began at 85 %.
    let elements = rt.elements();
    let bar = elements
        .iter()
        .find(|e| e.key.as_deref() == Some(keys::SPEAKER_STRIP))
        .unwrap()
        .rect;
    assert!(line[0] > 0.8 * bar[2], "{line:?} on a bar of {bar:?}");
}

#[test]
fn clicking_a_topic_bar_once_places_the_reader_line_at_its_beginning() {
    let mut rt = scene("saved-long");
    if rt.state.side_panel {
        click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    }
    assert!(!rt.state.side_panel);
    click(&mut rt, "lane-visit-3-0");
    let elements = rt.elements();
    let rect = |key: &str| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("{key}"))
    };
    let visit1 = rect("lane-visit-3-0");
    let reader1 = rect("reader-3");
    click(&mut rt, "lane-visit-3-0");
    let elements2 = rt.elements();
    let rect2 = |key: &str| {
        elements2
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("{key}"))
    };
    let visit2 = rect2("lane-visit-3-0");
    let reader2 = rect2("reader-3");
    assert!(
        (reader1[0] - visit1[0]).abs() < 8.0,
        "first click should put reader line ({reader1:?}) at the start of lane-visit-3-0 ({visit1:?}); click 2 was ({reader2:?}) vs ({visit2:?})"
    );
}

#[test]
fn the_map_follows_the_meetings_topic_until_the_person_scrolls_it_away() {
    let mut rt = scene("topics");
    let body = rt.find(keys::PANEL_BODY).unwrap();
    let scroll = |rt: &mut Runtime<Ui>, dy: f32| {
        for _ in 0..12 {
            rt.wheel(body.0, body.1, dy);
            rt.frame(common::FRAME);
        }
        settle(rt);
    };
    // The current topic's card (the last) scrolled into view, then away.
    scroll(&mut rt, -120.0);
    assert!(in_panel_view(&rt, "topic-5"));
    assert!(rt.state.follows_meeting());
    assert!(rt.find(keys::FOLLOW_MEETING).is_none());
    scroll(&mut rt, 120.0);
    assert!(!rt.state.follows_meeting(), "scrolled away");
    assert!(rt.find(keys::FOLLOW_MEETING).is_some());

    // Follow the Meeting rolls back to it.
    click(&mut rt, keys::FOLLOW_MEETING);
    settle(&mut rt);
    assert!(in_panel_view(&rt, "topic-5"));
    assert!(rt.state.follows_meeting());
    assert!(rt.find(keys::FOLLOW_MEETING).is_none());

    // The meeting moves back to the budget, whose card is off screen: the
    // Map rolls to it.
    assert!(!in_panel_view(&rt, "topic-0"));
    let map = moved_to(&rt, "budget", None);
    show(&mut rt, map);
    settle(&mut rt);
    assert_eq!(text_of(&rt, "topic-now-0").as_deref(), Some("NOW"));
    assert!(in_panel_view(&rt, "topic-0"));
}

/// The row of the live meeting's passage where topic `index` begins.
fn begins(rt: &Runtime<Ui>, index: usize) -> String {
    let start = rt.state.topics()[index].visits[0].start;
    let passages = &rt.state.snapshot.passages;
    passages
        .iter()
        .find(|p| p.end > start)
        .map(|p| row(p.id))
        .unwrap()
}

/// The first topic card inside the side panel's view.
fn first_card_on_screen(rt: &Runtime<Ui>) -> usize {
    (0..6)
        .find(|&i| in_panel_view(rt, &format!("topic-{i}")))
        .unwrap()
}

#[test]
fn topic_card_a_press_anywhere_on_it_rolls_the_transcript_to_where_the_topic_begins() {
    // Issue #49: only the card's times and loops jumped. The first card on
    // screen, which is not the topic the meeting is on.
    let card = first_card_on_screen(&scene("topics"));
    assert!(card < 5, "card {card}");
    for part in ["label", "summary", "length"] {
        let rt = scene("topics");
        let target = begins(&rt, card);
        assert_rolls_to(
            rt,
            &format!("topic-{part}-{card}"),
            keys::TRANSCRIPT,
            &target,
        );
    }
}

#[test]
fn topic_card_shows_a_pointer_and_a_hover_over_it() {
    let mut rt = scene("topics");
    let card = first_card_on_screen(&rt);
    let (x, y) = rt.find(&format!("topic-summary-{card}")).unwrap();
    let hover = |rt: &Runtime<Ui>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(format!("topic-{card}").as_str()))
            .unwrap()
            .hover
    };
    assert_eq!(hover(&rt), 0.0);
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert_eq!(rt.cursor(), rune::Cursor::Pointer);
    assert!(hover(&rt) > 0.99, "hovered: {}", hover(&rt));
}

#[test]
fn topic_card_its_times_keep_their_own_jumps() {
    // The first topic's second visit, from 45 %, not where it began.
    let rt = scene("topics");
    let comeback = row(passage_at_share(&rt, 0.45));
    assert_rolls_to(rt, "topic-visit-0-1", keys::TRANSCRIPT, &comeback);
}

#[test]
fn saved_topic_card_a_press_rolls_its_transcript_to_where_the_topic_begins() {
    let mut rt = scene("meeting-topics");
    let (px, py) = rt.find(keys::PANEL_BODY).unwrap();
    for _ in 0..10 {
        if in_panel_view(&rt, "topic-label-1") {
            break;
        }
        rt.wheel(px, py, -60.0);
        settle(&mut rt);
    }
    let saved = rt.state.meeting().unwrap().saved().unwrap();
    let begins = saved.topics[1].visits[0].start;
    let target = saved
        .passages()
        .iter()
        .find(|p| p.end > begins)
        .map(|p| row(p.id))
        .unwrap();
    assert_rolls_to(rt, "topic-label-1", keys::MEETING_TRANSCRIPT, &target);
}

#[test]
fn saved_topic_card_its_loops_keep_their_own_jumps() {
    // L2 was raised and closed on the first topic, after it began. The
    // person has read on, away from it.
    let mut rt = scene("meeting-topics");
    let (x, y) = rt.find(keys::MEETING_TRANSCRIPT).unwrap();
    for _ in 0..10 {
        rt.wheel(x, y, -120.0);
    }
    let (px, py) = rt.find(keys::PANEL_BODY).unwrap();
    rt.wheel(px, py, -80.0);
    settle(&mut rt);
    assert!(offset(&rt) > 0.0);
    assert!(
        in_panel_view(&rt, "topic-loop-0-L2"),
        "the loop is on screen"
    );
    let saved = rt.state.meeting().unwrap().saved().unwrap();
    let raised = saved
        .map
        .closed_loops
        .iter()
        .find(|l| l.id == "L2")
        .unwrap()
        .raised[0];
    assert!(raised > saved.topics[0].visits[0].start);
    let target = saved
        .passages()
        .iter()
        .find(|p| p.end > raised)
        .map(|p| row(p.id))
        .unwrap();
    assert_rolls_to(rt, "topic-loop-0-L2", keys::MEETING_TRANSCRIPT, &target);
}

#[test]
fn topic_cards_substitute_speaker_names_in_labels_and_hide_unnamed_labels() {
    use attune_agents::MapSnapshot;
    use attune_agents::live_map::{LiveMap, Topic};
    use attune_app::offscreen;
    use attune_app::screen::SIZE;
    use attune_core::session::{Phase, SessionSnapshot};
    use attune_core::time::StreamTime;
    use attune_core::transcript::{MeetingId, Passage, SpeakerId, TurnId};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let id = MeetingId::new();
    let p1 = Passage {
        id: PassageId(TurnId(1)),
        speaker: Some(SpeakerId(0)),
        start: StreamTime::from_secs_f64(0.0),
        end: StreamTime::from_secs_f64(20.0),
        turns: vec![TurnId(1)],
        final_text: "First topic words.".into(),
        draft_text: String::new(),
    };
    let p2 = Passage {
        id: PassageId(TurnId(2)),
        speaker: Some(SpeakerId(1)),
        start: StreamTime::from_secs_f64(20.0),
        end: StreamTime::from_secs_f64(40.0),
        turns: vec![TurnId(2)],
        final_text: "Second topic words.".into(),
        draft_text: String::new(),
    };
    let mut names = BTreeMap::new();
    names.insert(SpeakerId(0), "Alice".to_string());
    let snap = SessionSnapshot {
        meeting: Some(id),
        phase: Phase::Recording,
        passages: Arc::from([p1.clone(), p2.clone()]),
        speaker_names: Arc::new(names),
        ..SessionSnapshot::default()
    };
    let map = MapSnapshot {
        meeting: Some(id),
        map: LiveMap {
            topics: vec![
                Topic {
                    id: "T1".into(),
                    label: "{P1} and {P2} budget".into(),
                    passages: vec![p1.id],
                    summary: Some("{P1} proposed a change with {P?}.".into()),
                },
                Topic {
                    id: "T2".into(),
                    label: String::new(),
                    passages: vec![p2.id],
                    summary: None,
                },
            ],
            ..LiveMap::default()
        },
        ..MapSnapshot::default()
    };
    let mut ui = Ui::showing(snap);
    ui.show_map(map);
    ui.side_panel = true;
    ui.show_tab(Tab::Map);
    let rt = offscreen::runtime(ui, SIZE);

    assert_eq!(
        text_of(&rt, "topic-label-0").as_deref(),
        Some("Alice and Speaker 2 budget")
    );
    assert_eq!(
        text_of(&rt, "topic-summary-0").as_deref(),
        Some("Alice proposed a change with Someone.")
    );
    assert!(
        rt.find("topic-label-1").is_none(),
        "an unnamed topic renders no label until named"
    );
    for shown in common::texts(&rt) {
        assert!(!shown.contains("{P"), "no raw placeholder shown: {shown}");
    }
}
