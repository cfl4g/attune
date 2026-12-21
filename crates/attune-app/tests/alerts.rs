//! Element-tree tests of alerts and terms: an alert under the passage that
//! raised it, live and saved, named by its rule, its count in the title bar,
//! and the terms typed for a type reaching the next meeting's recognizers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use attune_app::offscreen;
use attune_app::scenes::{self, meetings};
use attune_app::screen::{Page, SIZE, Tab, Ui, keys};
use attune_app::terms::MeetingTerms;
use attune_core::alerts::{Alert, Level, Rule};
use attune_core::library::LibrarySnapshot;
use attune_core::meeting_types::MeetingType;
use attune_core::terms::Terms;
use common::{click, keyed, scene, settle, with_poll};
use rune::Runtime;

/// The labels of the alerts under passage `index` of the live meeting.
fn alerts_under(rt: &Runtime<Ui>, index: usize) -> Vec<String> {
    let id = rt.state.snapshot.passages[index].id;
    let elements = rt.elements();
    (0..)
        .map_while(|n| {
            keyed(&elements, &format!("{}-{id}-{n}", keys::ALERTS))
                .first()
                .map(|e| e.label.clone().unwrap_or_default())
        })
        .collect()
}

#[test]
fn alerts_show_under_their_passages_and_count_in_the_title_bar() {
    let mut rt = scene("alerts");
    assert_eq!(alerts_under(&rt, 2), ["Alert: Price or terms"]);
    assert_eq!(alerts_under(&rt, 5), ["Alert: Someone else decides"]);
    for index in [0, 1, 3, 4, 6, 7] {
        assert!(alerts_under(&rt, index).is_empty(), "passage {index}");
    }
    let elements = rt.elements();
    let badge = keyed(&elements, keys::ALERTS);
    assert_eq!(badge.len(), 1);
    assert_eq!(badge[0].label.as_deref(), Some("2 alerts"));

    // From a saved meeting, the count leads back to the live one.
    rt.state.open_meeting(meetings::PLANNING, None);
    settle(&mut rt);
    assert!(matches!(rt.state.page, Page::Meeting(_)));
    click(&mut rt, keys::ALERTS);
    assert_eq!(rt.state.page, Page::Live);
}

#[test]
fn alerts_show_under_a_saved_meetings_passages() {
    let mut meeting = scenes::saved_long();
    let passages = meeting.passages();
    // Saved before rules were named: the condition names it.
    meeting.alerts = vec![Alert {
        rule: String::new(),
        when: "someone says the workload or stress is too much".into(),
        cue: String::new(),
        // Inside the third passage, after its start.
        at: passages[2].start + std::time::Duration::from_millis(200),
    }];
    let id = passages[2].id;
    let mut ui = scenes::initial();
    ui.show_library(LibrarySnapshot::of(vec![meeting]));
    ui.open_meeting(meetings::LONG, None);
    let rt = with_poll(offscreen::runtime(ui, SIZE));
    let elements = rt.elements();
    let found = keyed(&elements, &format!("{}-{id}-0", keys::ALERTS));
    assert_eq!(
        found.first().and_then(|e| e.label.as_deref()),
        Some("Alert: someone says the workload or stress is too much")
    );
    assert_eq!(
        elements
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("alerts-")))
            .count(),
        1,
        "one alert, under one passage"
    );
}

#[test]
fn the_next_meeting_takes_its_projects_terms_then_every_meetings() {
    let terms = MeetingTerms::new(Terms::parse("Nordvik, tallybook")).with_projects(|id| {
        (id == scenes::LEDGERLINE).then(|| Terms::parse("Ledgerline, Tallybook"))
    });
    let mut ui = scenes::initial().with_terms(terms);
    ui.show_library(scenes::library_with_own_project());
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    assert_eq!(rt.state.next_terms().as_slice(), ["Nordvik", "tallybook"]);
    assert!(
        rt.find("setup-terms").is_none(),
        "the card types no terms: they are the project's and Settings'"
    );

    // None, the separator, Café opening, then Ledgerline pilot.
    click(&mut rt, "setup-project-button");
    click(&mut rt, "setup-project-item3");
    assert_eq!(rt.state.next_plan().project, Some(scenes::LEDGERLINE));
    assert_eq!(
        rt.state.next_terms().as_slice(),
        ["Ledgerline", "Tallybook", "Nordvik"],
        "the project's first, a term already there once"
    );
    click(&mut rt, "setup-project-button");
    click(&mut rt, "setup-project-item0");
    assert_eq!(rt.state.next_terms().as_slice(), ["Nordvik", "tallybook"]);
}

/// Presses the alert toast's Show.
fn press_show(rt: &mut Runtime<Ui>) {
    let elements = rt.elements();
    let show = elements
        .iter()
        .find(|e| {
            e.role == "button"
                && e.label.as_deref() == Some("Show")
                && e.path.contains(keys::ALERT_NOTICE)
        })
        .expect("the toast's Show");
    let [x, y, w, h] = show.rect;
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
    settle(rt);
}

/// The toast's title and the condition under it, when it shows.
fn notice(rt: &Runtime<Ui>) -> Option<(String, String)> {
    let elements = rt.elements();
    let toast = elements
        .iter()
        .find(|e| e.key.as_deref() == Some(keys::ALERT_NOTICE))?;
    let when = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("description") && e.path.starts_with(&toast.path))?;
    Some((toast.label.clone()?, when.text.clone()?))
}

#[test]
fn a_new_alert_is_told_in_a_toast_for_eight_seconds() {
    // The meeting's first publication (a continued meeting's saved alerts,
    // or the scene's two) is not told.
    assert_eq!(notice(&scene("alerts")), None);

    let mut rt = scene("alert-notice");
    let someone_else = &MeetingType::from_id("sales-call").alert_rules[1];
    assert_eq!(
        notice(&rt),
        Some((
            "Alert: Someone else decides".to_string(),
            someone_else.when.clone()
        )),
        "the second alert, just raised, named by its rule"
    );
    // It showed from the first frame on; half a second has passed.
    rt.frame(7.0);
    settle(&mut rt);
    assert!(notice(&rt).is_some(), "still there at 7.5 s");
    rt.frame(0.5);
    settle(&mut rt);
    assert_eq!(notice(&rt), None, "gone after 8 s");
}

#[test]
fn the_alert_toasts_show_rolls_the_transcript_to_its_passage_and_close_dismisses_it() {
    // A long meeting followed at its end; the alert is at its sixth passage.
    let snapshot = scenes::recording(60);
    let both = scenes::alerts(&snapshot);
    let mut first = both.clone();
    first.alerts.truncate(1);
    let mut ui = scenes::initial();
    ui.show_alerts(first);
    ui.show_alerts(both);
    ui.show(snapshot);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    settle(&mut rt);
    let row = format!("passage-{}", rt.state.snapshot.passages[5].id);
    assert!(
        !common::visible_rows(&rt).contains(&row),
        "the alert's passage is above the view"
    );
    // From another page, Show comes back to the live meeting.
    rt.state.page = Page::Search;
    settle(&mut rt);
    press_show(&mut rt);
    assert_eq!(rt.state.page, Page::Live);
    assert!(
        common::visible_rows(&rt).contains(&row),
        "{row} not in {:?}",
        common::visible_rows(&rt)
    );
    assert_eq!(notice(&rt), None, "Show dismisses it");

    // A newer alert, of the person's own rule, is told again; its close
    // button dismisses it.
    let competitor = Rule::new(
        "Competitor",
        "the prospect mentions a competitor",
        Level::More,
    );
    let mut three = scenes::alerts(&rt.state.snapshot);
    three
        .alerts
        .push(Alert::of(&competitor, rt.state.snapshot.passages[40].start));
    rt.state.show_alerts(three);
    // As the alerts' thread would wake the window.
    rt.invalidate();
    settle(&mut rt);
    assert_eq!(
        notice(&rt),
        Some((
            "Alert: Competitor".to_string(),
            "the prospect mentions a competitor".to_string()
        ))
    );
    click(&mut rt, &format!("{}/top/close", keys::ALERT_NOTICE));
    assert_eq!(notice(&rt), None);
}

#[test]
fn the_strip_counts_new_alerts_and_its_alerts_tab_lists_them_each_jumping_to_its_passage() {
    // A long meeting followed at its end, the side panel closed.
    let snapshot = scenes::recording(60);
    let mut ui = scenes::initial();
    ui.show_alerts(scenes::alerts(&snapshot));
    ui.show(snapshot);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    settle(&mut rt);
    let badge = format!("strip-{}-badge", Tab::Alerts.key());
    assert_eq!(common::text_of(&rt, &badge).as_deref(), Some("2"));

    click(&mut rt, &format!("strip-{}", Tab::Alerts.key()));
    assert_eq!(rt.state.panel_tab(), Tab::Alerts);
    // Each named by its rule, with its condition under it.
    for (n, rule) in MeetingType::from_id("sales-call")
        .alert_rules
        .iter()
        .enumerate()
    {
        assert_eq!(
            common::text_of(&rt, &format!("alert-rule-{n}")).as_deref(),
            Some(rule.name.as_str())
        );
        assert_eq!(
            common::text_of(&rt, &format!("alert-when-{n}")).as_deref(),
            Some(rule.when.as_str())
        );
    }
    // Seen: the closed strip counts none of them again.
    assert_eq!(rt.state.badge(Tab::Alerts), 0);

    let row = format!("passage-{}", rt.state.snapshot.passages[5].id);
    assert!(!common::visible_rows(&rt).contains(&row));
    click(&mut rt, "alert-at-1");
    assert!(
        common::visible_rows(&rt).contains(&row),
        "{row} not in {:?}",
        common::visible_rows(&rt)
    );
}
