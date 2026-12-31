//! The side panel's Live and Map tabs and the new-meeting setup, read from
//! the element tree, and the setup reaching the Live Map's thread when the
//! person presses Record.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use attune_agents::{LiveMapper, Model, ModelServer, ServerSettings, Timing};
use attune_app::meters::Meters;
use attune_app::offscreen;
use attune_app::screen::{SIZE, Tab, Ui, keys};
use attune_core::meeting_types::MeetingType;
use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
use attune_core::transcript::MeetingId;
use common::{click, scene, settle, text_of, with_poll};
use rune::{Key, KeyEvent};

/// The top edge of the element keyed `key`.
fn top(rt: &rune::Runtime<Ui>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("nothing keyed {key}"))
        .rect[1]
}

#[test]
fn panel_live_tab_lists_open_loops_before_closed_ones_under_the_wrap_up_banner() {
    let rt = scene("live-map");
    assert_eq!(
        text_of(&rt, "tab-loops-count").as_deref(),
        Some("2"),
        "two loops still open"
    );
    assert_eq!(
        text_of(&rt, "wrap-up-text").as_deref(),
        Some("Before you wrap up: 2 loops are still open.")
    );
    assert_eq!(
        text_of(&rt, "loop-text-L1").as_deref(),
        Some("Who owns the vendor contract from here?")
    );
    assert_eq!(text_of(&rt, "loop-status-L2").as_deref(), Some("parked"));
    assert_eq!(text_of(&rt, "loop-status-L3").as_deref(), Some("resolved"));
    assert_eq!(
        text_of(&rt, "loop-outcome-L3").as_deref(),
        Some("Ship it after the legal sign-off")
    );
    let (banner, l1, l2, l3) = (
        top(&rt, keys::WRAP_UP),
        top(&rt, "loop-L1"),
        top(&rt, "loop-L2"),
        top(&rt, "loop-L3"),
    );
    assert!(banner < l1 && l1 < l2 && l2 < l3, "{banner} {l1} {l2} {l3}");
    assert_eq!(
        text_of(&rt, keys::PANEL_UPDATING).as_deref(),
        Some("Updating…")
    );
}

#[test]
fn panel_map_tab_marks_each_agenda_item_and_flags_what_is_not_done_at_wrap_up() {
    let rt = scene("live-map-agenda");
    assert_eq!(text_of(&rt, "agenda-done").as_deref(), Some("2 of 3 done"));
    assert_eq!(text_of(&rt, "agenda-state-A1").as_deref(), Some("Done"));
    // No done-when: discussing it is enough.
    assert_eq!(text_of(&rt, "agenda-state-A2").as_deref(), Some("Done"));
    assert_eq!(
        text_of(&rt, "agenda-state-A3").as_deref(),
        Some("Not discussed"),
        "someone moved to wrap up before it came up"
    );
    assert_eq!(
        text_of(&rt, "topic-label-0").as_deref(),
        Some("Quarterly budget")
    );
    assert_eq!(
        text_of(&rt, "topic-summary-0").as_deref(),
        Some(
            "Speaker 2 wants the budget split into smaller pieces; Speaker 4 worries the estimate was too optimistic."
        ),
        "the model's references read as the speakers' names"
    );
    assert_eq!(text_of(&rt, "topic-now-1").as_deref(), Some("NOW"));
    assert!(rt.find("topic-now-0").is_none());
}

#[test]
fn saved_loops_tab_is_folded_into_follow_up_on_saved_meetings() {
    let rt = scene("meeting-loops");
    // Saved meetings have no separate Loops tab; when outcomes are written,
    // Follow-up shows the structured action items, decisions, and open questions
    // without duplicating raw live loops.
    assert!(rt.find("tab-loops").is_none());
    assert!(rt.find("tab-outcomes").is_some());
    assert!(rt.find("outcome-0").is_some());
}

#[test]
fn saved_map_tab_shows_the_agenda_as_the_meeting_left_it_above_the_topics() {
    let rt = scene("meeting-topics");
    assert_eq!(text_of(&rt, "agenda-done").as_deref(), Some("2 of 3 done"));
    assert_eq!(text_of(&rt, "agenda-state-A1").as_deref(), Some("Done"));
    // No done-when: discussing it is enough.
    assert_eq!(text_of(&rt, "agenda-state-A2").as_deref(), Some("Done"));
    assert_eq!(
        text_of(&rt, "agenda-state-A3").as_deref(),
        Some("Not discussed"),
        "the meeting ended before it came up"
    );
    assert!(top(&rt, keys::AGENDA) < top(&rt, "topic-0"));
}

#[test]
fn panel_offers_the_language_model_while_it_is_not_downloaded() {
    let rt = scene("live-map-download");
    let status = text_of(&rt, "map-download-status").unwrap();
    assert!(
        status.contains("Attune Lightning 4B v3.2") && status.contains("2.7 GB"),
        "{status}"
    );
    assert!(rt.find(keys::MAP_DOWNLOAD_BUTTON).is_some());
    assert!(
        rt.find(keys::PANEL_EMPTY).is_some(),
        "and the tab still says what it shows"
    );
}

#[test]
fn panel_offers_v32_as_an_update_while_running_on_v2_fallback() {
    use attune_agents::DecisionModel;
    use attune_app::models::{DownloadStatus, Fetching};

    let mut ui = Ui::showing(attune_app::scenes::recording(8));
    ui.side_panel = true;
    ui.show_model_update(Some(Fetching {
        have: 0,
        total: DecisionModel::H2OLightning4B.download_bytes(),
        status: DownloadStatus::Idle,
        failure: None,
    }));
    let rt = offscreen::runtime(ui, SIZE);
    let status = text_of(&rt, "map-download-status").unwrap();
    assert!(
        status.contains("update")
            && status.contains("Attune Lightning 4B v3.2")
            && status.contains("2.7 GB"),
        "{status}"
    );
    assert!(rt.find(keys::MAP_DOWNLOAD_BUTTON).is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Update")),
        "expected Update button label"
    );
}

#[test]
fn panel_shows_map_failure_alongside_v32_update_card_on_fallback_but_not_without_model() {
    use attune_agents::{DecisionModel, MapSnapshot};
    use attune_app::models::{DownloadStatus, Fetching};

    let fetching = Fetching {
        have: 0,
        total: DecisionModel::H2OLightning4B.download_bytes(),
        status: DownloadStatus::Idle,
        failure: None,
    };

    // On v2 fallback with a map update failure: show BOTH update card and failure notice.
    let snapshot = attune_app::scenes::recording(8);
    let mut ui = Ui::showing(snapshot.clone());
    ui.side_panel = true;
    ui.show_map(MapSnapshot {
        meeting: snapshot.meeting,
        failure: Some("llama-server timed out".into()),
        ..MapSnapshot::default()
    });
    ui.show_model_update(Some(fetching.clone()));
    let rt = offscreen::runtime(ui, SIZE);
    assert!(rt.find(keys::MAP_DOWNLOAD).is_some());
    assert!(
        rt.find(keys::MAP_NOTICE).is_some(),
        "last update failure notice must remain visible alongside the v3.2 update card"
    );
    assert_eq!(
        text_of(&rt, "map-notice-title").as_deref(),
        Some("The last update failed")
    );

    // Without any installed model: keep today's behaviour (download card only, no failure notice).
    let mut missing_ui = Ui::showing(snapshot.clone());
    missing_ui.side_panel = true;
    missing_ui.show_map(MapSnapshot {
        meeting: snapshot.meeting,
        failure: Some("Download Attune Lightning 4B v3.2 before using the built-in model".into()),
        ..MapSnapshot::default()
    });
    missing_ui.show_model_download(Some(fetching));
    let missing_rt = offscreen::runtime(missing_ui, SIZE);
    assert!(missing_rt.find(keys::MAP_DOWNLOAD).is_some());
    assert!(
        missing_rt.find(keys::MAP_NOTICE).is_none(),
        "missing-model download card must still suppress the redundant NotInstalled failure notice"
    );
}

#[test]
fn panel_tabs_switch_between_loops_map_and_the_rest() {
    let mut rt = scene("live-map");
    assert!(rt.find(keys::AGENDA).is_none());
    click(&mut rt, Tab::Map.key());
    assert_eq!(rt.state.panel_tab(), Tab::Map);
    assert!(rt.find(keys::AGENDA).is_some());
    assert!(rt.find(keys::WRAP_UP).is_none());
    click(&mut rt, Tab::Loops.key());
    assert!(rt.find(keys::WRAP_UP).is_some());
    // Live, post-meeting tabs (Follow-up and Summary) are hidden.
    for tab in [Tab::Outcomes, Tab::Summary] {
        assert!(rt.find(tab.key()).is_none(), "{tab:?} hidden while live");
    }
    click(&mut rt, Tab::Alerts.key());
    assert_eq!(
        text_of(&rt, "panel-empty-title").as_deref(),
        Some("No alerts")
    );
}

#[test]
fn panel_the_setup_typed_before_record_is_the_meetings_on_the_map() {
    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let models = tempfile::tempdir().unwrap();
    // Nothing is asked of the model: no passage arrives.
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: models.path().to_path_buf(),
        }),
        models.path().join("llama-server.log"),
    )));
    let mapper = LiveMapper::spawn(
        &publisher,
        Model {
            server,
            timing: Timing::default(),
        },
        None,
        None,
    )
    .unwrap();
    let ui = Ui::new(session, Meters::new()).with_live_map(mapper);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));

    // The fourth type, then an agenda item, typed into its topic.
    click(&mut rt, "setup-type-button");
    click(&mut rt, "setup-type-item3");
    click(&mut rt, keys::SETUP_MORE);
    click(&mut rt, keys::AGENDA_ADD);
    rt.key(KeyEvent {
        key: Key::Text("Pricing".into()),
        mods: Default::default(),
    });
    settle(&mut rt);
    assert_eq!(rt.state.next_setup().agenda[0].topic, "Pricing");

    let (x, y) = rt.find(keys::EMPTY).unwrap();
    rt.wheel(x, y, -300.0);
    settle(&mut rt);
    click(&mut rt, keys::SETUP_RECORD);
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Start)
    );
    // The session starts the meeting.
    let meeting = MeetingId::new();
    publisher.publish(SessionSnapshot {
        meeting: Some(meeting),
        phase: Phase::Preparing,
        ..SessionSnapshot::default()
    });
    for _ in 0..200 {
        settle(&mut rt);
        if rt.state.map().meeting == Some(meeting) {
            break;
        }
    }
    let map = rt.state.map();
    assert_eq!(map.meeting, Some(meeting));
    assert_eq!(map.setup.meeting_type, MeetingType::from_id("sales-call"));
    assert_eq!(map.setup.agenda.len(), 1);

    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    click(&mut rt, Tab::Map.key());
    assert_eq!(text_of(&rt, "agenda-topic-A1").as_deref(), Some("Pricing"));
    assert_eq!(text_of(&rt, "agenda-state-A1").as_deref(), Some("Open"));
    // The next meeting starts afresh, as the same type.
    let next = rt.state.next_setup();
    assert!(next.agenda.is_empty());
    assert_eq!(next.meeting_type, MeetingType::from_id("sales-call"));
}

#[test]
fn panel_a_loops_menu_edits_it_on_the_live_map_at_once() {
    // The Live Map's thread, with the scene's map as its last publication;
    // its session never starts a meeting, so the thread changes nothing
    // itself.
    let models = tempfile::tempdir().unwrap();
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: models.path().to_path_buf(),
        }),
        models.path().join("llama-server.log"),
    )));
    let mapper = LiveMapper::spawn(
        &Publisher::new(),
        Model {
            server,
            timing: Timing::default(),
        },
        None,
        None,
    )
    .unwrap();
    let snapshot = attune_app::scenes::recording(8);
    mapper
        .publisher()
        .publish(attune_app::scenes::live_map(&snapshot));
    let ui = Ui::showing(snapshot).with_live_map(mapper);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    assert_eq!(rt.state.panel_tab(), Tab::Loops);
    assert_eq!(
        text_of(&rt, "loop-status-L1").as_deref(),
        Some("open 1 min")
    );
    assert!(rt.find("loop-L5").is_none(), "a removed loop is not shown");

    // Make action item: closed at once, as the person's.
    click(&mut rt, "loop-more-L1");
    click(&mut rt, "loop-menu-L1-item0");
    assert_eq!(
        text_of(&rt, "loop-status-L1").as_deref(),
        Some("resolved by you")
    );
    assert_eq!(
        text_of(&rt, "loop-outcome-L1").as_deref(),
        Some("Became an action item")
    );
    assert!(
        top(&rt, "loop-L1") > top(&rt, "loop-L2"),
        "under Closed now"
    );

    // Not a loop: gone.
    click(&mut rt, "loop-more-L2");
    click(&mut rt, "loop-menu-L2-item2");
    assert!(rt.find("loop-L2").is_none());

    // A closed loop reopens.
    click(&mut rt, "loop-more-L3");
    click(&mut rt, "loop-menu-L3-item0");
    assert_eq!(
        text_of(&rt, "loop-status-L3").as_deref(),
        Some("open 1 min")
    );
    assert!(rt.find("loop-outcome-L3").is_none());
}

#[test]
fn panel_closed_is_a_strip_whose_badges_count_what_came_since_a_tab_showed() {
    use attune_agents::live_map::{LoopKind, LoopStatus, OpenLoop};

    let mut rt = scene("live-map");
    // The Loops tab showed two loops still open; ⌘I closes the panel.
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ..rune::Mods::default()
        },
    });
    settle(&mut rt);
    assert!(rt.find(keys::SIDE_PANEL).is_none());
    assert!(rt.find(keys::PANEL_STRIP).is_some());
    for tab in Tab::LIVE {
        assert!(
            rt.find(&format!("strip-{}", tab.key())).is_some(),
            "{tab:?}"
        );
    }
    for tab in [Tab::Outcomes, Tab::Summary] {
        assert!(
            rt.find(&format!("strip-{}", tab.key())).is_none(),
            "{tab:?} hidden on live strip"
        );
    }
    assert!(rt.find("strip-tab-loops-badge").is_none(), "nothing new");

    // A loop is raised while the panel is closed.
    let mut map = rt.state.map().clone();
    let passage = rt.state.snapshot.passages[6].id;
    map.map.loops.push(OpenLoop {
        id: "L9".into(),
        kind: LoopKind::Question,
        text: "Who books the venue?".into(),
        status: LoopStatus::Open,
        passages: vec![passage],
        outcome: None,
        closing: Vec::new(),
        edited: false,
    });
    rt.update(move |ui, _| ui.show_map(map));
    settle(&mut rt);
    let badge = || "strip-tab-loops-badge";
    assert_eq!(text_of(&rt, badge()).as_deref(), Some("1"));
    assert_eq!(rt.state.badge(Tab::Loops), 1);
    // The alerts tab was never shown: each of the meeting's alerts is new.
    assert_eq!(rt.state.badge(Tab::Alerts), rt.state.live_alerts().len());

    // The button opens the panel on its tab; once it has shown, nothing is
    // new on it.
    click(&mut rt, "strip-tab-loops");
    assert!(rt.find(keys::SIDE_PANEL).is_some());
    assert_eq!(rt.state.panel_tab(), Tab::Loops);
    assert!(rt.find("loop-L9").is_some());
    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    assert!(rt.find(badge()).is_none());

    // Another tab's button opens the panel there.
    click(&mut rt, "strip-tab-notes");
    assert_eq!(rt.state.panel_tab(), Tab::Notes);
}

fn help_of(rt: &rune::Runtime<Ui>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.help)
}

fn poll_until(rt: &mut rune::Runtime<Ui>, what: &str, done: impl Fn(&rune::Runtime<Ui>) -> bool) {
    for _ in 0..500 {
        settle(rt);
        if done(rt) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("never: {what}");
}

/// Real `Downloads` on a fake slow network that holds each model halfway
/// until released, wired to a headless `Ui` with `LiveMapper`.
fn ui_with_slow_downloads() -> (
    rune::Runtime<Ui>,
    attune_app::models::Downloads,
    std::sync::mpsc::Sender<Result<(), String>>,
    tempfile::TempDir,
) {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use attune_app::engine_choice::EngineChoices;
    use attune_app::models::Downloads;
    use attune_asr::catalog::CANCELLED;
    use attune_core::engine::EngineError;

    let (release, finish) = std::sync::mpsc::channel::<Result<(), String>>();
    let finish = Mutex::new(finish);
    let disk: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let (writing, reading, removing) = (disk.clone(), disk.clone(), disk.clone());
    let downloads = Downloads::with(
        EngineChoices::default(),
        Box::new(move |artifact, canceled, progress| {
            progress(artifact.bytes / 2);
            loop {
                if canceled.load(Ordering::Acquire) {
                    return Err(EngineError(CANCELLED.into()));
                }
                match finish
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(5))
                {
                    Ok(result) => {
                        result.map_err(EngineError)?;
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(EngineError("gone".into()));
                    }
                }
            }
            progress(artifact.bytes);
            writing.lock().unwrap().push(artifact.name);
            Ok(())
        }),
        Box::new(move |artifact| reading.lock().unwrap().contains(&artifact.name)),
        Box::new(move |artifact| {
            removing
                .lock()
                .unwrap()
                .retain(|name| *name != artifact.name);
            Ok(artifact.bytes)
        }),
    )
    .unwrap();

    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let models = tempfile::tempdir().unwrap();
    let server = Arc::new(ModelServer::new(ServerSettings::new(
        PathBuf::from("/nonexistent/llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: models.path().to_path_buf(),
        }),
        models.path().join("llama-server.log"),
    )));
    let mapper = LiveMapper::spawn(
        &publisher,
        Model {
            server,
            timing: Timing::default(),
        },
        None,
        None,
    )
    .unwrap();
    let mut ui = Ui::new(session, Meters::new())
        .with_downloads(downloads.clone())
        .with_live_map(mapper);
    ui.side_panel = true;
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    settle(&mut rt);
    (rt, downloads, release, models)
}

#[test]
fn panel_slow_download_shows_queued_second_model_with_tooltip_and_no_progress_bar() {
    use attune_agents::DecisionModel;
    use attune_asr::catalog;
    use attune_core::language::Language;

    let (mut rt, downloads, _release, _models) = ui_with_slow_downloads();
    downloads.want(Language::English);
    poll_until(&mut rt, "English downloading", |rt| {
        text_of(rt, "download-status")
            .is_some_and(|t| t.starts_with("Downloading the models for English meetings"))
    });

    // Queue H2O behind the slow English download.
    downloads.enqueue(&[DecisionModel::H2OLightning4B.weights()]);
    poll_until(&mut rt, "H2O shows Queued", |rt| {
        text_of(rt, "map-download-status").as_deref() == Some("Queued")
    });

    assert!(
        rt.find("map-download-progress").is_none(),
        "queued card must not show a progress bar"
    );
    assert_eq!(
        help_of(&rt, "map-download-status").as_deref(),
        Some(format!("Waiting for {}", catalog::PARAKEET_UNIFIED_EN.name).as_str()),
        "reason belongs in the tooltip only"
    );
}

#[test]
fn panel_clicking_download_jumps_queue_pauses_current_as_queued_and_resumes_after() {
    use attune_agents::DecisionModel;
    use attune_core::language::Language;

    let (mut rt, downloads, release, _models) = ui_with_slow_downloads();
    downloads.want(Language::English);
    poll_until(&mut rt, "English downloading with bar", |rt| {
        text_of(rt, "download-status")
            .is_some_and(|t| t.starts_with("Downloading the models for English meetings"))
            && rt.find("download-progress").is_some()
    });
    assert!(rt.find(keys::MAP_DOWNLOAD_BUTTON).is_some());

    // User clicks Download on H2O: jumps to front, pauses English as Queued.
    click(&mut rt, keys::MAP_DOWNLOAD_BUTTON);
    poll_until(&mut rt, "H2O downloading and English queued", |rt| {
        text_of(rt, "map-download-status")
            .is_some_and(|t| t.starts_with("Downloading Attune Lightning 4B v3.2:"))
            && text_of(rt, "download-status").as_deref() == Some("Queued")
    });
    assert!(rt.find("map-download-progress").is_some());
    assert!(
        rt.find("download-progress").is_none(),
        "paused English band must not show a progress bar while Queued"
    );
    assert_eq!(
        help_of(&rt, "download-status").as_deref(),
        Some(
            format!(
                "Waiting for {}",
                DecisionModel::H2OLightning4B.display_name()
            )
            .as_str()
        )
    );

    // Finish H2O: its card clears and English resumes downloading.
    release.send(Ok(())).unwrap();
    poll_until(&mut rt, "English resumed after H2O finished", |rt| {
        rt.find(keys::MAP_DOWNLOAD).is_none()
            && text_of(rt, "download-status")
                .is_some_and(|t| t.starts_with("Downloading the models for English meetings"))
            && rt.find("download-progress").is_some()
    });
}

#[test]
fn panel_labs_shows_recalled_past_meeting_and_speaker_stance() {
    use std::collections::HashMap;

    use attune_agents::{
        RecallItem, RecallSnapshot, RecallSource, SentimentSnapshot, SpeakerRole, SpeakerStance,
        Stance,
    };
    use attune_core::time::StreamTime;

    let mut rt = scene("recording");
    let meeting = rt.state.snapshot.meeting.unwrap();
    let past = MeetingId::new();
    rt.state.show_tab(Tab::Loops);
    rt.state.show_recall(RecallSnapshot {
        revision: 0,
        meeting: Some(meeting),
        items: vec![RecallItem {
            at: StreamTime::from_secs_f64(15.0),
            question: "What did we agree on pricing?".into(),
            excerpt: "We locked the enterprise pricing tier at ninety dollars.".into(),
            source: RecallSource::Meeting(past),
            source_title: "Q3 Pricing Review".into(),
        }],
    });
    let speaker = rt
        .state
        .snapshot
        .passages
        .iter()
        .filter_map(|p| p.speaker)
        .find(|s| Some(*s) != rt.state.snapshot.speaking)
        .unwrap();
    let mut stances = HashMap::new();
    stances.insert(
        speaker,
        SpeakerStance {
            stance: Stance::Uncertain,
            previous: Some(Stance::Curious),
            history: vec![Stance::Curious, Stance::Uncertain],
            snippet: "Not sure we can hit Friday.".into(),
            at: StreamTime::from_secs_f64(20.0),
        },
    );
    let mut roles = HashMap::new();
    roles.insert(speaker, SpeakerRole::Questioning);
    rt.state.show_sentiment(SentimentSnapshot {
        revision: 0,
        meeting: Some(meeting),
        stances,
        roles,
    });
    click(&mut rt, keys::SIDE_PANEL_TOGGLE);

    assert_eq!(
        text_of(&rt, "recall-source-0").as_deref(),
        Some("From \u{201C}Q3 Pricing Review\u{201D}")
    );
    assert_eq!(
        text_of(&rt, "recall-excerpt-0").as_deref(),
        Some("We locked the enterprise pricing tier at ninety dollars.")
    );
    assert!(rt.find("recall-open-0").is_some());
    assert_eq!(
        text_of(&rt, &format!("beam-stance-{}", speaker.0)).as_deref(),
        Some("uncertain")
    );
    assert!(
        rt.find(&format!("beam-stance-trend-{}", speaker.0))
            .is_some()
    );
    assert_eq!(
        text_of(&rt, &format!("beam-role-{}", speaker.0)).as_deref(),
        Some("questioning")
    );
}

#[test]
fn beam_talk_balance_nudge_shows_when_one_speaker_dominates_and_dismisses() {
    use attune_app::meters::Meters;
    use attune_app::screen::{SIZE, Ui};
    use attune_core::session::{Phase, Publisher, SessionHandle, SessionSnapshot};
    use attune_core::time::StreamTime;
    use attune_core::transcript::{Passage, PassageId, SpeakerId, TurnId};

    let publisher = Publisher::new();
    let (session, _commands) = SessionHandle::detached(publisher.clone());
    let labs = attune_app::settings::LabsPrefs::default();
    labs.set_talk_balance(true);
    let ui = Ui::new(session, Meters::new()).with_labs(labs);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));

    let meeting = MeetingId::new();
    let mut speaker_names = std::collections::BTreeMap::new();
    speaker_names.insert(SpeakerId(0), "Grace".into());
    speaker_names.insert(SpeakerId(1), "Alex".into());
    // 200 seconds for Grace, 40 seconds for Alex (83% vs 17%).
    publisher.publish(SessionSnapshot {
        meeting: Some(meeting),
        phase: Phase::Recording,
        speaker_names: speaker_names.into(),
        passages: vec![
            Passage {
                id: PassageId(TurnId(1)),
                speaker: Some(SpeakerId(0)),
                start: StreamTime::from_secs_f64(0.0),
                end: StreamTime::from_secs_f64(200.0),
                final_text: "Long monologue covering the full roadmap.".into(),
                draft_text: String::new(),
                turns: vec![TurnId(1)],
            },
            Passage {
                id: PassageId(TurnId(2)),
                speaker: Some(SpeakerId(1)),
                start: StreamTime::from_secs_f64(200.0),
                end: StreamTime::from_secs_f64(240.0),
                final_text: "Sounds good.".into(),
                draft_text: String::new(),
                turns: vec![TurnId(2)],
            },
        ]
        .into(),
        ..SessionSnapshot::default()
    });
    settle(&mut rt);

    assert_eq!(
        text_of(&rt, "beam-talk-balance-text").as_deref(),
        Some("Grace · 83% of talk time")
    );
    click(&mut rt, "beam-talk-balance-dismiss");
    assert!(rt.find("beam-talk-balance").is_none());
}

#[test]
fn beam_auto_renames_speaker_and_shows_confidence() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use attune_agents::{NameSuggestion, SpeakerNamesSnapshot};
    use attune_app::meters::Meters;
    use attune_app::screen::{SIZE, Ui};
    use attune_core::session::{Command, Phase, Publisher, SessionHandle, SessionSnapshot};
    use attune_core::store::SpeakerEdit;
    use attune_core::time::StreamTime;
    use attune_core::transcript::{Passage, PassageId, SpeakerId, TurnId};

    let publisher = Publisher::new();
    let (session, commands) = SessionHandle::detached(publisher.clone());
    let mut rt = with_poll(offscreen::runtime(Ui::new(session, Meters::new()), SIZE));
    let meeting = MeetingId::new();
    let passages: Arc<[Passage]> = vec![Passage {
        id: PassageId(TurnId(1)),
        speaker: Some(SpeakerId(1)),
        start: StreamTime::from_secs_f64(0.0),
        end: StreamTime::from_secs_f64(3.0),
        final_text: "Hi everyone, I'm Sarah.".into(),
        draft_text: String::new(),
        turns: vec![TurnId(1)],
    }]
    .into();
    publisher.publish(SessionSnapshot {
        meeting: Some(meeting),
        phase: Phase::Recording,
        passages: passages.clone(),
        ..SessionSnapshot::default()
    });
    settle(&mut rt);

    rt.state.show_speaker_names(SpeakerNamesSnapshot {
        revision: 0,
        meeting: Some(meeting),
        suggestions: vec![NameSuggestion {
            speaker: SpeakerId(1),
            name: "Sarah".into(),
            confidence: 94,
            snippet: "Hi everyone, I'm Sarah.".into(),
            at: StreamTime::from_secs_f64(0.0),
        }],
    });

    // Automatically renames without requiring a confirmation click.
    assert_eq!(
        commands.recv_timeout(Duration::from_secs(5)),
        Ok(Command::Speakers(SpeakerEdit::AutoRename {
            speaker: SpeakerId(1),
            name: "Sarah".into(),
            confidence: 94,
        }))
    );

    // Once the session applies it, the card shows the name and confidence.
    publisher.publish(SessionSnapshot {
        meeting: Some(meeting),
        phase: Phase::Recording,
        passages,
        speaker_names: Arc::new(BTreeMap::from([(SpeakerId(1), "Sarah".into())])),
        speaker_name_confidence: Arc::new(BTreeMap::from([(SpeakerId(1), 94)])),
        ..SessionSnapshot::default()
    });
    settle(&mut rt);

    assert_eq!(text_of(&rt, "beam-name-1").as_deref(), Some("Sarah"));
    assert!(rt.find("beam-confidence-1").is_none());
}

#[test]
fn labs_live_coach_cue_shows_on_beam_and_dismisses() {
    use attune_agents::CoachSnapshot;
    use attune_core::coach::{CoachCue, CueKind};
    use attune_core::time::StreamTime;

    let mut rt = common::scene("recording");
    let meeting = rt.state.snapshot.meeting.unwrap();
    rt.state.show_coach(CoachSnapshot {
        revision: 0,
        meeting: Some(meeting),
        cue: Some(CoachCue {
            kind: CueKind::Pace,
            label: "Fast · 195 wpm".into(),
            detail: "Your last 30 s averaged 195 words/min.".into(),
            at: StreamTime::from_secs_f64(30.0),
        }),
    });
    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    assert_eq!(
        text_of(&rt, "beam-coach-cue-text").as_deref(),
        Some("Fast · 195 wpm")
    );
    click(&mut rt, "beam-coach-cue-dismiss");
    assert!(rt.find("beam-coach-cue").is_none());
}

#[test]
fn labs_saved_meeting_ask_tab_renders_multiturn_answers_and_citations() {
    use attune_agents::{AskCitation, AskScope, AskSnapshot, AskTurn};
    use attune_core::time::StreamTime;

    let mut rt = common::scene("meeting");
    let meeting_id = rt.state.meeting().and_then(|m| m.saved()).unwrap().id;
    rt.state.labs().set_ask(true);
    rt.state.show_ask(AskSnapshot {
        revision: 0,
        scope: Some(AskScope::Meeting(meeting_id)),
        turns: vec![AskTurn {
            question: "What did we decide on pricing?".into(),
            answer: "Enterprise was locked at $90 [1].".into(),
            citations: vec![
                AskCitation {
                    index: 1,
                    meeting: Some(meeting_id),
                    source_title: "Launch sync".into(),
                    passage: None,
                    at: Some(StreamTime::from_secs_f64(82.0)),
                    speaker: Some("Grace".into()),
                    excerpt: "We locked enterprise at ninety dollars.".into(),
                },
                AskCitation {
                    index: 2,
                    meeting: Some(meeting_id),
                    source_title: "Launch sync".into(),
                    passage: None,
                    at: None,
                    speaker: None,
                    excerpt: "Overview: Pricing settled at $90.".into(),
                },
            ],
            streaming: false,
            error: None,
        }],
        busy: false,
    });
    click(&mut rt, keys::SIDE_PANEL_TOGGLE);
    click(&mut rt, Tab::Ask.key());
    assert_eq!(
        text_of(&rt, "ask-q-0").as_deref(),
        Some("What did we decide on pricing?")
    );
    assert_eq!(
        text_of(&rt, "ask-a-0").as_deref(),
        Some("Enterprise was locked at $90 [1].")
    );
    assert!(rt.find("ask-cite-0-0").is_some());
    // Citation row must stay within its card's right edge and jump without tearing down the Ask tab.
    let elements = rt.elements();
    let card_rect = common::keyed(&elements, "ask-turn-0")[0].rect;
    let cite_rect = common::keyed(&elements, "ask-cite-0-0")[0].rect;
    assert!(
        cite_rect[0] + cite_rect[2] <= card_rect[0] + card_rect[2] + 1.0,
        "citation {cite_rect:?} overflowed card {card_rect:?}"
    );
    click(&mut rt, "ask-cite-0-0");
    assert!(
        rt.find("ask-turn-0").is_some(),
        "jumping to a citation on the open meeting should keep the Ask tab open"
    );
    // Clicking a Summary citation (at: None) switches the saved panel to Summary.
    click(&mut rt, "ask-cite-0-1");
    assert_eq!(rt.state.saved_tab(), Tab::Summary);
}

#[test]
fn coach_name_hint_shows_on_saved_summary_opens_settings_dismisses_and_stays_off_live() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Shown on the saved Summary tab when You coach is on and "Your name" is empty.
    let rt = scene("coach-name-hint");
    assert!(rt.find("personal-scorecard").is_some());
    assert!(rt.find(keys::COACH_NAME_HINT).is_some());

    // Clicking "Set your name" triggers the coach-settings navigation callback.
    let opened = Arc::new(AtomicUsize::new(0));
    let opened_cb = Arc::clone(&opened);
    let labs = attune_app::settings::LabsPrefs::default();
    labs.set_coach(true);
    let mut ui = Ui::showing(SessionSnapshot::default())
        .with_labs(labs.clone())
        .with_coach_settings_window(move || {
            opened_cb.fetch_add(1, Ordering::Relaxed);
        });
    ui.show_library(attune_app::scenes::library());
    ui.open_meeting(attune_app::scenes::meetings::CALL, None);
    ui.side_panel = true;
    ui.show_saved_tab(Tab::Summary);
    let mut rt = with_poll(offscreen::runtime(ui, SIZE));
    assert!(rt.find(keys::COACH_NAME_HINT).is_some());
    click(&mut rt, keys::COACH_NAME_HINT_OPEN);
    assert_eq!(opened.load(Ordering::Relaxed), 1);

    // Setting a name hides the hint on the next poll; clearing shows it again;
    // dismissing hides it permanently.
    labs.set_user_name("Anna");
    rt.frame(0.016);
    assert!(rt.find(keys::COACH_NAME_HINT).is_none());
    labs.set_user_name("");
    rt.frame(0.016);
    assert!(rt.find(keys::COACH_NAME_HINT).is_some());
    click(&mut rt, keys::COACH_NAME_HINT_DISMISS);
    assert!(rt.find(keys::COACH_NAME_HINT).is_none());
    assert!(labs.coach_name_hint_dismissed());

    // Never pops up during a live meeting, even when You coach is on with no name set.
    let live_labs = attune_app::settings::LabsPrefs::default();
    live_labs.set_coach(true);
    let mut live_ui = Ui::showing(attune_app::scenes::recording(8)).with_labs(live_labs);
    live_ui.side_panel = true;
    let live_rt = offscreen::runtime(live_ui, SIZE);
    assert!(
        live_rt.find(keys::COACH_NAME_HINT).is_none(),
        "coach name hint must never pop up during a live meeting"
    );
}
