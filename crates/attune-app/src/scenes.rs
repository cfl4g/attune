//! Named states of the screen: Rune's `--snap --scene NAME` renders them,
//! and the goldens and element-tree tests start from them. Every scene
//! shows the same invented library in the sidebar, on a fixed day.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use attune_core::actions::{ActionId, ActionSource, DismissId, DismissedOutcome, TrackedAction};
use attune_core::clock::ManualClock;
use attune_core::date::{Day, Timestamp};
use attune_core::echo::LevelMeter;
use attune_core::engine::{
    AudioKind, AudioPacket, EngineEvent, SpeakerEvent, TimedEvent, parse_events,
};
use attune_core::fake::synthetic_meeting;
use attune_core::language::Language;
use attune_core::ledger::TranscriptLedger;
use attune_core::library::LibrarySnapshot;
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::notes::Note;
use attune_core::outcomes::{
    Brief, LeftOpen, Made, MeetingOutcomes, Outcome, OutcomeKind, Progress as Outcomes,
    SectionBody, SummaryFormat, SummarySection, SummaryVersion, Written,
};
use attune_core::session::{Command, Input, Session, SessionSnapshot};
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, Passage, SpeakerId, SpeakerSegment, Word};
use uuid::Uuid;

use attune_agents::MapState;
use attune_agents::live_map::view;
use attune_agents::live_map::{
    AgendaProgress, BECAME_AN_ACTION_ITEM, LiveMap, LoopKind, LoopStatus, OpenLoop, Topic,
};
use attune_agents::meeting::{AgendaItem, MeetingSetup};
use attune_agents::{
    AlertSnapshot, BuiltInModel, MapSnapshot, ModelServer, ServerSettings, Synthesis,
};
use attune_core::alerts::{Alert, Level, Rule};
use attune_core::meeting_types::MeetingType;
use attune_core::store::MeetingStore;

use crate::engine_choice::{Choices, Engine, EnginesView, Failed, Fallback, Pass, Pending, Role};
use crate::models::{DownloadStatus, Fetching, Progress};
use crate::probe::PROBE_PASSAGES;
use crate::screen::{Calendar, StatusFilter, SummaryView, Tab, Ui};

/// A named change to the starting state.
pub type Scene = (&'static str, fn(&mut Ui));

/// Every scene, by name.
pub const SCENES: &[Scene] = &[
    ("idle", |ui| ui.show(SessionSnapshot::default())),
    ("recording", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.62);
        ui.show(snapshot);
    }),
    ("scrolled-up", |ui| {
        let snapshot = recording(PROBE_PASSAGES);
        show_meters(ui, &snapshot, 0.4);
        // Partway up a long meeting, as after the person scrolls back.
        let revealed = snapshot.passages[PROBE_PASSAGES - 40].id;
        ui.show(snapshot);
        ui.reveal(revealed);
    }),
    // The transcript searched, beside the side panel.
    ("side-panel", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.side_panel = true;
        ui.search_transcript("budget");
    }),
    // The side panel's Live tab: loops open, parked and closed, and the
    // banner once someone moves to wrap up.
    ("live-map", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show_map(live_map(&snapshot));
        ui.show(snapshot);
        ui.side_panel = true;
    }),
    // A live loop's menu: make it an action item, resolve it, or say it is
    // not a loop.
    ("loop-menu", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show_map(live_map(&snapshot));
        ui.show(snapshot);
        ui.side_panel = true;
        ui.open_loop_menu(0);
    }),
    // Its Map tab: the agenda and the topics.
    ("live-map-agenda", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show_map(live_map(&snapshot));
        ui.show(snapshot);
        ui.side_panel = true;
        ui.show_tab(Tab::Map);
    }),
    // A longer meeting with six topics, one visited twice: the Topics
    // section and the timeline, showing the last four.
    ("topics", |ui| {
        let snapshot = recording(40);
        show_meters(ui, &snapshot, 0.5);
        ui.show_map(MapSnapshot {
            meeting: snapshot.meeting,
            map: topic_map(&snapshot.passages),
            ..MapSnapshot::default()
        });
        ui.show(snapshot);
        ui.side_panel = true;
        ui.show_tab(Tab::Map);
    }),
    // The live decision model is not downloaded: the panel offers it.
    ("live-map-download", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show_map(MapSnapshot::default());
        ui.show_model_download(Some(Fetching {
            have: 0,
            total: attune_agents::DecisionModel::H2OLightning4B.download_bytes(),
            status: DownloadStatus::Idle,
            failure: None,
        }));
        ui.show(snapshot);
        ui.side_panel = true;
    }),
    // A sales call whose alert rules two passages met: each alert
    // under its passage, and their count in the title bar.
    ("alerts", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show_alerts(alerts(&snapshot));
        ui.show(snapshot);
    }),
    // The side panel's Alerts tab: each alert, its condition, who said it
    // (by the name the person gave the voice) and when.
    ("alerts-tab", |ui| {
        let mut snapshot = recording(8);
        if let Some(speaker) = snapshot.passages[2].speaker {
            Arc::make_mut(&mut snapshot.speaker_names).insert(speaker, "Wendeline".into());
        }
        show_meters(ui, &snapshot, 0.5);
        ui.show_alerts(alerts(&snapshot));
        ui.show(snapshot);
        ui.side_panel = true;
        ui.show_tab(Tab::Alerts);
    }),
    // The second alert just raised while the meeting records: the toast
    // that tells it, over the closed side panel's strip counting both.
    ("alert-notice", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        let both = alerts(&snapshot);
        let mut first = both.clone();
        first.alerts.truncate(1);
        ui.show_alerts(first);
        ui.show_alerts(both);
        ui.show(snapshot);
    }),
    // The next meeting set up as a sales call: titled, filed in a
    // project, its alert rules (the type's, one
    // turned off, and the person's own that is on) and an agenda, under
    // More, folded.
    ("meeting-setup", meeting_setup),
    // The same with More open.
    ("meeting-setup-more", |ui| {
        meeting_setup(ui);
        ui.open_more();
    }),
    // The card's project menu open.
    ("setup-project-menu", |ui| ui.open_setup_project_menu()),
    // The card's type menu open: the built-in types, the person's own,
    // one of theirs picked, and Edit Meeting Types….
    ("setup-type-menu", |ui| {
        let types = own_meeting_types();
        ui.use_meeting_types(types.clone());
        if let Some(board) = types.find(BOARD_REVIEW) {
            ui.choose_meeting_type(board);
        }
        ui.open_setup_type_menu();
    }),
    // The card's summary format menu open: built-in formats, custom formats,
    // one picked, and Edit Summary Formats….
    ("setup-format-menu", |ui| {
        let formats = own_summary_formats();
        ui.use_summary_formats(formats.clone());
        if let Some(memo) = formats.find(BOARD_MEMO) {
            ui.choose_setup_summary_format(memo);
        }
        ui.open_setup_format_menu();
    }),
    // From Calendar with calendar access off: the button says so.
    ("setup-calendar-refused", |ui| {
        ui.open_more();
        ui.calendar_replied(crate::events::Reply::Refused);
    }),
    // From Calendar with nothing on now or in the next quarter hour.
    ("setup-calendar-none", |ui| {
        ui.open_more();
        ui.calendar_replied(crate::events::Reply::Found(Vec::new()));
    }),
    // From Calendar with one meeting about to start: its title and the
    // agenda in its Teams invite fill the card.
    ("setup-calendar-one", |ui| {
        ui.open_more();
        ui.calendar_replied(crate::events::Reply::Found(vec![launch_review()]));
    }),
    // From Calendar with two meetings near: the menu to pick one.
    ("setup-calendar-several", |ui| {
        ui.open_more();
        ui.calendar_replied(crate::events::Reply::Found(vec![
            launch_review(),
            calendar_event(
                "Design crit",
                "2026-11-09T16:10:00Z",
                "2026-11-09T16:40:00Z",
                "- New onboarding\n- Empty states",
            ),
        ]));
    }),
    // Two recordings chosen under the card, in the order they are joined:
    // one dated by its tags, one with no time to go by.
    ("import-recordings", |ui| {
        use attune_audio::import::{Made, MadeFrom, Recording};
        let at = Timestamp::parse("2026-11-09T09:30:00Z");
        ui.show_chosen(vec![
            Recording {
                path: PathBuf::from("/Recordings/Standup part 1.m4a"),
                made: at.map(|at| Made {
                    at,
                    from: MadeFrom::Metadata,
                }),
            },
            Recording {
                path: PathBuf::from("/Recordings/Standup part 2.mov"),
                made: None,
            },
        ]);
    }),
    // Recordings being decoded under the card.
    ("importing", |ui| {
        ui.show_imports(crate::import::ImportSnapshot {
            working: Some(("Importing 2 recordings".into(), Some(40))),
            ..Default::default()
        });
    }),
    // An imported recording open during its final pass: no words yet, and
    // how far it has come.
    ("meeting-transcribing", |ui| {
        let id = MeetingId(Uuid::from_u128(0x0a77_0008));
        ui.show_finishing(attune_core::finish::Progress {
            revision: 1,
            working: Some((id, Some(42))),
        });
        ui.show_library(library_with(vec![saved(
            id,
            "2026-11-09T15:30:00Z",
            "Standup earlier",
            Status::Live,
            Vec::new(),
        )]));
        ui.open_meeting(id, None);
    }),
    // An import that could not run: this window keeps no meetings.
    ("import-failed", |ui| {
        ui.load_transcript(std::path::Path::new("/Transcripts/standup.md"));
    }),
    // A meeting recorded with the title typed on the card.
    ("recording-titled", |ui| {
        let mut snapshot = recording(8);
        snapshot.details.title = "Pricing with Ledgerline".into();
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
    }),
    // The shared Details popover open while recording.
    ("live-details", |ui| {
        let mut snapshot = recording(8);
        snapshot.details = attune_core::store::MeetingDetails::new(
            "Pricing with Ledgerline",
            "Copenhagen HQ · Room 4B",
            "Q4 enterprise pilot renewal.",
        );
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.open_live_details();
    }),
    // The shared Details popover open on a saved meeting.
    ("meeting-details", |ui| {
        let mut meeting = saved_long();
        meeting.title = "Planning".into();
        meeting.location = "Copenhagen HQ · Room 4B".into();
        meeting.context = "Quarterly roadmap review.\nConfirm launch date.".into();
        let id = meeting.id;
        ui.show_library(LibrarySnapshot::of(vec![meeting]));
        ui.open_meeting(id, None);
        ui.open_saved_details();
    }),
    // The live page's overflow menu, with the topic timeline hidden: the
    // transcript takes its place.
    ("live-more-menu", |ui| {
        let snapshot = recording(8);
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.shows_timeline = false;
        ui.open_more_menu();
    }),
    ("paused", |ui| {
        let snapshot = paused(8);
        show_meters(ui, &snapshot, 0.0);
        ui.show(snapshot);
    }),
    ("call", |ui| {
        let snapshot = call();
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
    }),
    // The first launch: the meeting language's models downloading, and a
    // download that stopped.
    ("downloading", |ui| ui.show_download(Some(download(None)))),
    ("download-failed", |ui| {
        ui.show_download(Some(download(Some(
            "could not download a speech model from huggingface.co: timed out",
        ))))
    }),
    ("saved", |ui| {
        ui.show(replayed(&synthetic_meeting(12), true))
    }),
    ("long", |ui| {
        ui.show(replayed(&synthetic_meeting(PROBE_PASSAGES), true))
    }),
    // The live beam: a voice named while recording, on its card and its
    // rows; one quiet for nine minutes; the prompt to name the rest; and a
    // voice's menu open to rename or merge it.
    ("live-speakers", |ui| {
        let snapshot = four_voices();
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.open_voice_menu(SpeakerId(2));
    }),
    // Renaming a voice while recording: its name field in its card's place.
    ("live-rename", |ui| {
        let snapshot = four_voices();
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.start_rename(SpeakerId(0));
    }),
    // Eight voices: each card shrinks to its avatar and share. The sidebar
    // is hidden (⌃⌘S) and the transcript shows one voice, chosen from the
    // speaker filter's menu beside the search field.
    ("crowded", |ui| {
        let snapshot = eight_voices();
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.toggle_sidebar();
        ui.search_transcript("");
        ui.filter_speaker(Some(SpeakerId(4)));
        ui.open_speaker_filter_menu();
    }),
    // A saved meeting, opened from Recents: its final transcript, its
    // voices (one named) and Copy and Export.
    ("meeting", |ui| ui.open_meeting(meetings::PLANNING, None)),
    // A meeting that recorded its engines, one picked by the person: they
    // show under its date line.
    ("meeting-engines", |ui| {
        let id = MeetingId(Uuid::from_u128(0x0a77_0009));
        let mut meeting = saved(
            id,
            "2026-11-12T09:00:00Z",
            "Design review",
            Status::Final,
            synthetic_turns(&synthetic_meeting(8)),
        );
        meeting.engines = Some(attune_core::store::MeetingEngines {
            live_speech: Some("parakeet-unified-en".into()),
            final_speech: Some("whisper-large-v3-turbo".into()),
            live_speakers: Some("nemotron".into()),
            final_speakers: Some("nemotron".into()),
        });
        ui.show_library(library_with(vec![meeting]));
        ui.open_meeting(id, None);
    }),
    // A meeting with no title of its own: the outcomes pass suggests one,
    // offered with Use under the date line.
    ("title-suggestion", |ui| {
        ui.show_library(library_with(vec![suggesting()]));
        ui.open_meeting(meetings::SUGGESTED, None);
    }),
    // Its overflow menu: how the transcript reads, and the timeline.
    ("meeting-more-menu", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.open_more_menu();
    }),
    // Its Export menu: the transcript, the outcomes, and its recording.
    ("export-menu", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.open_export_menu();
    }),
    // Export Audio… on a meeting still being finished: greyed out, the
    // reason its tooltip.
    ("export-menu-unavailable", |ui| {
        ui.open_meeting(meetings::STANDUP, None);
        ui.open_export_menu();
    }),
    // A recording being exported: how far, and Cancel, in the status bar.
    ("audio-exporting", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.show_audio_export(
            PathBuf::from("Planning 2026-11-02.m4a"),
            crate::screen::AudioExportShown::Working(0.42),
        );
    }),
    // And once it is exported, until dismissed.
    ("audio-exported", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.show_audio_export(
            PathBuf::from("Planning 2026-11-02.m4a"),
            crate::screen::AudioExportShown::Exported,
        );
    }),
    // The same meeting with its side panel's Map: the topics its Live Map
    // saved.
    ("meeting-topics", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Map);
    }),
    // A meeting no Live Map heard: its Map tab offers Map Meeting.
    ("map-meeting", |ui| {
        ui.show_mapping(MapState::Idle);
        ui.open_meeting(meetings::CALL, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Map);
    }),
    // Map Meeting under way: how far it has come, and Cancel.
    ("map-meeting-working", |ui| {
        ui.show_mapping(MapState::Working {
            meeting: meetings::CALL,
            share: 0.42,
        });
        ui.open_meeting(meetings::CALL, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Map);
    }),
    // Map Meeting failed: why, and Try again.
    ("map-meeting-failed", |ui| {
        ui.show_mapping(MapState::Failed {
            meeting: meetings::CALL,
            reason: "llama-server exited".into(),
        });
        ui.open_meeting(meetings::CALL, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Map);
    }),
    // A mapped meeting's Map Again, asked from its Map tab's header.
    ("map-again", |ui| {
        ui.show_mapping(MapState::Idle);
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Map);
        ui.ask_map_again();
    }),
    // Map Again under way: how far it has come and Cancel, over the topics
    // the meeting keeps until the new map is saved.
    ("map-again-working", |ui| {
        ui.show_mapping(MapState::Working {
            meeting: meetings::PLANNING,
            share: 0.42,
        });
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Map);
    }),
    // Its Loops tab: what was still open when it ended.
    ("meeting-loops", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Loops);
    }),
    // Its Outcomes tab: what the meeting came to, by kind.
    ("meeting-outcomes", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    }),
    // An outcome's menu: edit its text, or remove it.
    ("outcome-menu", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.open_outcome_menu(2);
    }),
    // An outcome's text in its field, to rewrite.
    ("outcome-rewrite", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.rewrite_outcome(0);
    }),
    // An open question made an action item: its fields with the kind
    // set, an owner and a due date typed, the date spelled out under it.
    // (Three outcomes removed, so it shows near the top.)
    ("outcome-make-action", |ui| {
        ui.show_library(planning_changed(|outcomes| {
            if let Outcomes::Written(written) = &mut outcomes.progress {
                for n in 1..=3 {
                    written.outcomes[n].removed = true;
                }
            }
        }));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.make_action_item(1);
        ui.outcome_owner = rune::TextEdit::new("Grace");
        ui.outcome_due = rune::TextEdit::new("Friday");
    }),
    // An action item's menu: Send to Reminders beside Edit and Remove.
    ("outcome-action-menu", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.open_outcome_menu(0);
    }),
    // The open action item sent to Reminders: the card says so, with its
    // due date as said and the date it names, and the header's button
    // has nothing left to send.
    ("reminders-sent", |ui| {
        ui.show_library(planning_changed(|outcomes| {
            if let Outcomes::Written(written) = &mut outcomes.progress {
                written.outcomes[0].due = Some("by Friday".into());
                written.outcomes[0].sent_to_reminders = Timestamp::parse(TODAY);
            }
        }));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.show_sent_to_reminders(1);
    }),
    // Send to Reminders again on an item sent before: asked first.
    ("reminders-again", |ui| {
        ui.show_library(planning_changed(|outcomes| {
            if let Outcomes::Written(written) = &mut outcomes.progress {
                written.outcomes[0].sent_to_reminders = Timestamp::parse(TODAY);
            }
        }));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.send_outcome(0);
    }),
    // Reminders access refused: how to allow it.
    ("reminders-refused", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
        ui.show_reminders_refused();
    }),
    // The Summary tab's formats, built-in and custom, the one the summary is
    // in checked, and Edit Summary Formats….
    ("summary-formats", |ui| {
        ui.use_summary_formats(own_summary_formats());
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
        ui.open_summary_format_menu();
    }),
    // The Summary tab's saved-meeting type picker open: built-in types,
    // custom types, and Edit Meeting Types….
    ("meeting-type-menu", |ui| {
        ui.use_meeting_types(own_meeting_types());
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
        ui.open_saved_meeting_type_menu();
    }),
    // An unsummarized meeting's Summary tab: format picker beside Generate
    // summary.
    ("meeting-summary-empty", |ui| {
        ui.use_summary_formats(own_summary_formats());
        ui.open_meeting(meetings::CALL, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
    }),
    // Brief chosen: the summary there is shows under a note while the
    // model writes it again.
    ("summary-rewriting", |ui| {
        ui.show_library(planning_changed(|outcomes| {
            outcomes.brief.summary_format = SummaryFormat::Brief;
        }));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
    }),
    // Its Summary tab: the General sections, then the outcomes they list,
    // and Generate summary.
    ("meeting-summary", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
    }),
    // Saved meeting Summary tab with You coach enabled and "Your name" unset:
    // shows the private delivery scorecard and the dismissible name hint beside it.
    ("coach-name-hint", |ui| {
        let labs = crate::settings::LabsPrefs::default();
        labs.set_coach(true);
        labs.update_coach_config(|cfg| cfg.room_mode = true);
        ui.set_labs(labs);
        ui.show_library(library_edited(
            Vec::new(),
            |_| {},
            |planning| {
                planning.progress = None;
                planning.speaker_names.insert(SpeakerId(1), "You".into());
            },
        ));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
    }),
    // A section of the summary in its field, to edit by hand.
    ("summary-editing", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
        ui.start_summary_edit(1);
    }),
    // Every version of an edited summary, newest first.
    ("summary-history", |ui| {
        ui.show_library(planning_changed(summary_history));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
        ui.show_summary(SummaryView::History);
    }),
    // An earlier version, with Restore.
    ("summary-version", |ui| {
        ui.show_library(planning_changed(summary_history));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
        ui.show_summary(SummaryView::Version(2));
    }),
    // Generate summary over the summary the person restored: asked first.
    ("summary-again", |ui| {
        ui.show_library(planning_changed(summary_history));
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Summary);
        ui.generate_summary();
    }),
    // A voice's menu: rename, reset, merge into another voice.
    ("voice-menu", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.open_voice_menu(SpeakerId(2));
    }),
    // An old Swift Attune meeting: the same page, read only, with what the
    // Swift app wrote about it and its transcript without fillers.
    ("swift-meeting", |ui| {
        ui.open_meeting(meetings::LAUNCH, None);
        ui.side_panel = true;
    }),
    // A Swift Attune project open in the sidebar, listing its meetings.
    ("projects", |ui| ui.toggle_project(CAFE_OPENING)),
    // New project: its name typed in the sidebar's field.
    ("new-project", |ui| {
        ui.start_new_project();
        ui.new_project = Some(rune::TextEdit::new("Ledgerline pilot"));
    }),
    // Edit project…: an Attune project's name, instructions and
    // capture defaults.
    ("project-editor", |ui| {
        ui.show_library(library_with_own_project());
        ui.edit_project(LEDGERLINE);
    }),
    // Delete project…: it asks first.
    ("delete-project", |ui| {
        ui.show_library(library_with_own_project());
        ui.ask_to_delete_project(LEDGERLINE);
    }),
    // Rename, from a meeting's row: its title in a field in the row.
    ("rename-meeting", |ui| {
        ui.start_retitle(meetings::CALL, false);
        let mut title = rune::TextEdit::new("Pricing call");
        title.focused = true;
        ui.meeting_title = title;
    }),
    // Move to Trash…: it asks first.
    ("trash-meeting", |ui| ui.ask_to_trash(meetings::CALL)),
    // Move to Trash… on a meeting with both a sole-source action and a shared
    // action: discloses what stays and offers to permanently delete only the
    // sole-source one.
    ("trash-meeting-actions", |ui| {
        ui.show_library(library_with_sole_and_shared_actions());
        ui.ask_to_trash(meetings::PLANNING);
    }),
    // Move to Trash… on a meeting still being finished: it stays, and why.
    ("trash-refused", |ui| ui.ask_to_trash(meetings::STANDUP)),
    // The Actions page: open actions across meetings, multi-meeting links,
    // a manual action, and a source whose meeting was removed.
    ("actions", |ui| {
        ui.show_library(library_with_actions());
        ui.show_actions();
    }),
    // The Actions page showing completed actions.
    ("actions-completed", |ui| {
        ui.show_library(library_with_actions());
        ui.show_actions();
        ui.set_actions_status(StatusFilter::Completed);
    }),
    // The Actions page with the manual Add action form open.
    ("actions-add", |ui| {
        ui.show_library(library_with_actions());
        ui.show_actions();
        ui.start_add_action();
    }),
    // The Actions page with no meetings and no actions.
    ("actions-empty", |ui| {
        ui.show_library(LibrarySnapshot::of(Vec::new()));
        ui.show_actions();
    }),
    // The Actions page with accepted open actions alongside To review
    // (clear items across Attune and Swift meetings, plus a collapsed Dismissed footer).
    ("actions-to-review", |ui| {
        ui.show_library(library_with_actions_and_review());
        ui.show_actions();
    }),
    // The Actions page with no accepted actions yet and many older meetings
    // waiting in To review (newest 5 shown + Show more meetings).
    ("actions-to-review-many", |ui| {
        ui.show_library(library_with_many_review_meetings());
        ui.show_actions();
    }),
    // A saved meeting's Outcomes tab showing one tracked action (linked to two
    // meetings) beside an unaccepted action.
    ("meeting-outcomes-tracked", |ui| {
        ui.show_library(library_with_actions());
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    }),
    // A saved meeting's Outcomes tab after regeneration produced two possible
    // matches on the same passage as an existing tracked action.
    ("meeting-outcomes-ambiguous", |ui| {
        ui.show_library(library_with_ambiguous_actions());
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    }),
    // A meeting in the Café opening under way: the Outcomes tab shows
    // what the launch sync, the meeting before in it, left open.
    ("carried-over", |ui| {
        let mut snapshot = recording(8);
        snapshot.meeting = Some(meetings::NOW);
        let mut now = saved(
            meetings::NOW,
            "2026-11-09T15:45:00Z",
            "Café weekly",
            Status::Recording,
            Vec::new(),
        );
        now.project = Some(CAFE_OPENING);
        ui.show_library(library_with(vec![now]));
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.side_panel = true;
        ui.show_tab(Tab::Outcomes);
    }),
    // A carried-over action item's fields, during the meeting under way.
    ("carried-over-edit", |ui| {
        let mut snapshot = recording(8);
        snapshot.meeting = Some(meetings::NOW);
        let mut now = saved(
            meetings::NOW,
            "2026-11-09T15:45:00Z",
            "Café weekly",
            Status::Recording,
            Vec::new(),
        );
        now.project = Some(CAFE_OPENING);
        ui.show_library(library_with(vec![now]));
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.side_panel = true;
        ui.show_tab(Tab::Outcomes);
        ui.edit_carried(0);
    }),
    // Notes typed during a meeting under way: the side panel's Notes tab,
    // its field and the notes newest first; the mini window is open, so
    // the title bar's button shows it on.
    ("notes", |ui| {
        let mut snapshot = recording(8);
        snapshot.meeting = Some(meetings::NOW);
        let mut now = saved(
            meetings::NOW,
            "2026-11-09T15:45:00Z",
            "Café weekly",
            Status::Recording,
            Vec::new(),
        );
        let at = |n: usize| Some(snapshot.passages[n].end);
        now.notes = vec![
            Note {
                at: at(2),
                text: "Ask Grace for the supplier list".into(),
            },
            Note {
                at: at(6),
                text: "Opening date moves if the permit is late".into(),
            },
        ];
        ui.show_library(library_with(vec![now]));
        show_meters(ui, &snapshot, 0.5);
        ui.show(snapshot);
        ui.side_panel = true;
        ui.show_tab(Tab::Notes);
        ui.mini_open = true;
    }),
    // A saved meeting's Notes tab: its field, what was typed while it
    // recorded and a note added after it.
    ("meeting-notes", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Notes);
    }),
    // A note's menu: Edit… and Delete.
    ("note-menu", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Notes);
        ui.open_note_menu(1);
    }),
    // A note's words in a field in its row, to rewrite.
    ("note-rewrite", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Notes);
        ui.rewrite_note(1);
    }),
    // A saved meeting's project menu: file it in a project, or none.
    ("meeting-project", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.open_meeting_project_menu();
    }),
    // Continue on a saved meeting: its sheet, in the meeting's language.
    ("continue-sheet", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.ask_continue();
    }),
    // The same, continued in Danish: the whole meeting is transcribed
    // again.
    ("continue-sheet-language", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.ask_continue();
        ui.choose_continue_language(Language::Danish);
    }),
    // Transcribe Again in Danish… asks first.
    ("transcribe-again", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.ask_transcribe_again(Language::Danish);
    }),
    // The same on a meeting the person corrected: the question says the
    // corrections are replaced.
    ("transcribe-again-corrected", |ui| {
        ui.show_library(planning_corrected());
        ui.open_meeting(meetings::PLANNING, None);
        ui.ask_transcribe_again(Language::Danish);
    }),
    // Continue in Danish on a corrected meeting: the sheet says so too.
    ("continue-sheet-corrected", |ui| {
        ui.show_library(planning_corrected());
        ui.open_meeting(meetings::PLANNING, None);
        ui.ask_continue();
        ui.choose_continue_language(Language::Danish);
    }),
    // A saved passage's words in a field in their place, to correct.
    ("passage-correct", |ui| {
        ui.open_meeting(meetings::PLANNING, None);
        ui.correct_passage(1);
    }),
    // Search across the library.
    ("search", |ui| ui.search_for("budget")),
    // A saved meeting of the probe's 2,000 passages, for the saved probe.
    ("saved-long", |ui| {
        ui.show_library(LibrarySnapshot::of(vec![saved_long()]));
        ui.open_meeting(meetings::LONG, None);
    }),
    // The same meeting's Outcomes tab while the model reads it in parts.
    ("long-outcomes-writing", |ui| {
        let meeting = saved_long().with_outcomes(Some(MeetingOutcomes::new(
            Brief::default(),
            Outcomes::Writing {
                parts_read: 2,
                parts: 4,
            },
        )));
        ui.show_library(LibrarySnapshot::of(vec![meeting]));
        ui.open_meeting(meetings::LONG, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    }),
    // Its outcomes written but for a part the model could not read: what
    // is missing, Try again, then the outcomes of the parts it read.
    ("long-outcomes-missing", |ui| {
        let meeting = saved_long();
        let passages = meeting.passages();
        let mut outcomes = planning_outcomes(&passages);
        if let Outcomes::Written(written) = &mut outcomes.progress {
            written.missing = Some(
                "The model could not read the meeting from 01:43:20 to 02:35:10 (The model server sent nothing for 300 s), so the outcomes and the summary leave that out.".into(),
            );
        }
        ui.show_library(LibrarySnapshot::of(vec![
            meeting.with_outcomes(Some(outcomes)),
        ]));
        ui.open_meeting(meetings::LONG, None);
        ui.side_panel = true;
        ui.show_saved_tab(Tab::Outcomes);
    }),
];

/// English's models a third downloaded, or stopped for `failure`.
fn download(failure: Option<&str>) -> Progress {
    Progress {
        language: Language::English,
        have: 540_000_000,
        total: 1_610_176_480,
        status: if failure.is_some() {
            DownloadStatus::Idle
        } else {
            DownloadStatus::Downloading
        },
        failure: failure.map(str::to_owned),
    }
}

/// The scenes' day: Monday 9 November 2026, 16:00, in UTC.
pub const TODAY: &str = "2026-11-09T16:00:00Z";

/// A calendar fixed at [`TODAY`] in UTC, so dates read the same on every
/// machine.
pub fn calendar() -> Calendar {
    let now = Timestamp::parse(TODAY).map_or(0, Timestamp::unix);
    let wall = UNIX_EPOCH + Duration::from_secs(u64::try_from(now).unwrap_or(0));
    Calendar::new(Arc::new(ManualClock::starting_at(wall)), |_| 0)
}

/// The library's meetings' IDs.
pub mod meetings {
    use super::{MeetingId, Uuid};

    pub const PLANNING: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0001));
    pub const STANDUP: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0002));
    pub const CALL: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0003));
    pub const LAUNCH: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0004));
    pub const BUDGET: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0005));
    pub const QUARTER: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0006));
    pub const LONG: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0007));
    /// A meeting without a title whose outcomes pass suggested one.
    pub const SUGGESTED: MeetingId = MeetingId(Uuid::from_u128(0x0a77_000a));
    /// The meeting the carried-over scene records, in the Café opening.
    pub const NOW: MeetingId = MeetingId(Uuid::from_u128(0x0a77_0009));
}

/// An invented library across both apps and several weeks.
pub fn library() -> LibrarySnapshot {
    library_with(Vec::new())
}

/// The invented library and `more`.
fn library_with(more: Vec<SavedMeeting>) -> LibrarySnapshot {
    library_built(more, |_| {})
}

/// The invented library, the planning meeting's outcomes as `change` makes
/// them.
fn planning_changed(change: impl FnOnce(&mut MeetingOutcomes)) -> LibrarySnapshot {
    library_built(Vec::new(), change)
}

fn library_built(
    more: Vec<SavedMeeting>,
    change: impl FnOnce(&mut MeetingOutcomes),
) -> LibrarySnapshot {
    library_edited(more, change, |_| {})
}

/// The invented library, the planning meeting's first passage corrected by
/// hand.
fn planning_corrected() -> LibrarySnapshot {
    library_edited(
        Vec::new(),
        |_| {},
        |planning| {
            let passages = planning.passages();
            if let Some(first) = passages.first() {
                planning
                    .corrections
                    .push(attune_core::correction::Correction {
                        start: first.start,
                        end: first.end,
                    });
            }
        },
    )
}

/// [`library_built`], with `edit` made to the planning meeting last.
fn library_edited(
    more: Vec<SavedMeeting>,
    change: impl FnOnce(&mut MeetingOutcomes),
    edit: impl FnOnce(&mut SavedMeeting),
) -> LibrarySnapshot {
    let mut planning = saved(
        meetings::PLANNING,
        "2026-11-09T14:05:00Z",
        "",
        Status::Final,
        synthetic_turns(&synthetic_meeting(40)),
    );
    planning.speaker_names.insert(SpeakerId(1), "Grace".into());
    let passages = planning.passages();
    planning.notes = passages
        .get(3)
        .into_iter()
        .map(|p| (p.end, "Budget review moves to next week"))
        .chain(
            passages
                .get(9)
                .map(|p| (p.end, "Grace sends the café floor plan")),
        )
        .filter_map(|(at, text)| Note::new(Some(at), text))
        .chain(Note::new(None, "Ask finance about the deposit"))
        .collect();
    planning.topics = view::topics(&topic_map(&passages), &passages);
    let mut outcomes = planning_outcomes(&passages);
    change(&mut outcomes);
    let mut planning = planning.with_outcomes(Some(outcomes));
    edit(&mut planning);
    let at = |n: usize| passages.get(n).map_or(StreamTime::ZERO, |p| p.start);
    planning.brief.open_loops = vec![
        LeftOpen {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "When can finance join the offsite planning?".into(),
            raised: vec![at(22)],
        },
        LeftOpen {
            id: "L4".into(),
            kind: LoopKind::Parked,
            text: "Pricing page copy".into(),
            raised: vec![at(35)],
        },
    ];
    // Its agenda, how far it got with it, and the loops it closed (one
    // by the person, made an action item).
    planning.brief.agenda = vec![
        "Quarterly budget — done when: the split is agreed".into(),
        "Hiring plan".into(),
        "Security questionnaire".into(),
    ];
    planning.map = attune_core::topics::MapDetails {
        closed_loops: vec![
            attune_core::topics::ClosedLoop {
                id: "L2".into(),
                kind: LoopKind::Question,
                text: "Does travel stay flat?".into(),
                raised: vec![at(3)],
                outcome: Some("{P1} confirms it does".into()),
                closed: vec![at(5)],
                by_person: false,
            },
            attune_core::topics::ClosedLoop {
                id: "L3".into(),
                kind: LoopKind::Disagreement,
                text: "Whether the designer role waits for the budget".into(),
                raised: vec![at(9)],
                outcome: Some(BECAME_AN_ACTION_ITEM.into()),
                closed: vec![],
                by_person: true,
            },
        ],
        themes: vec![],
        agenda: vec![
            attune_core::topics::AgendaProgress {
                id: "A1".into(),
                discussed: vec![at(0), at(2)],
                done: vec![at(4)],
            },
            attune_core::topics::AgendaProgress {
                id: "A2".into(),
                discussed: vec![at(7)],
                done: vec![],
            },
        ],
    };
    // One of the person's own rules, as the meeting kept it.
    let budget = Rule::new(
        "Budget",
        "someone mentions the budget or a price",
        Level::Normal,
    );
    planning.alerts = vec![Alert::of(&budget, at(5))];
    planning.alert_rules = vec![budget];
    let standup = saved(
        meetings::STANDUP,
        "2026-11-09T09:30:00Z",
        "",
        Status::Live,
        turns(&[
            (0, "Morning. Quick round, then the release."),
            (1, "The installer is signed and the notes are drafted."),
            (0, "Good. Anything blocking?"),
            (2, "Only the budget sign-off for the new laptops."),
        ]),
    );
    let call = saved(
        meetings::CALL,
        "2026-11-08T16:00:00Z",
        "",
        Status::Final,
        turns(&[
            (0, "Can everyone hear me?"),
            (u32::MAX, "Loud and clear. Let's start with the numbers."),
            (1, "The numbers are in, and the budget holds."),
        ]),
    );
    let mut launch = saved(
        meetings::LAUNCH,
        "2026-11-05T10:00:00Z",
        "Launch sync",
        Status::Final,
        turns(&[
            (0, "Um, good morning, everyone."),
            (1, "Can we can we move the launch to Thursday?"),
            (
                2,
                "Thursday works for the café team, uh, if the menu is ready.",
            ),
            (1, "Agreed. Ada sends the menu by Tuesday."),
        ]),
    );
    launch.origin = Origin::Swift;
    launch = launch_written(launch);
    launch.speaker_names = BTreeMap::from([
        (SpeakerId(0), "Ada".to_string()),
        (SpeakerId(1), "Grace".to_string()),
    ]);
    let mut budget = saved(
        meetings::BUDGET,
        "2026-10-28T13:00:00Z",
        "Budget review",
        Status::Final,
        turns(&[
            (0, "The budget for next quarter is ready to review."),
            (1, "Travel is over by a tenth; the rest is on plan."),
        ]),
    );
    budget.origin = Origin::Swift;
    launch.project = Some(CAFE_OPENING);
    budget.project = Some(CAFE_OPENING);
    let mut quarter = saved(
        meetings::QUARTER,
        "2026-09-15T08:30:00Z",
        "Quarterly planning",
        Status::Final,
        turns(&[(0, "Three goals this quarter, and one of them is hiring.")]),
    );
    quarter.origin = Origin::Swift;
    let mut meetings = vec![planning, standup, call, launch, budget, quarter];
    meetings.extend(more);
    let mut library = LibrarySnapshot::of(meetings);
    library.projects = vec![attune_core::library::Project {
        id: CAFE_OPENING,
        name: "Café opening".into(),
        instructions: String::new(),
        terms: Default::default(),
        defaults: None,
        origin: Origin::Swift,
    }]
    .into();
    library
}

/// An invented calendar event from `start` to `end` (as `TODAY`'s times).
pub fn calendar_event(title: &str, start: &str, end: &str, notes: &str) -> crate::events::Event {
    let at = |text: &str| Timestamp::parse(text).unwrap_or_default();
    crate::events::Event {
        title: title.into(),
        notes: notes.into(),
        start: at(start),
        end: at(end),
        all_day: false,
    }
}

/// An invented meeting starting at [`TODAY`], its agenda in a Teams
/// invite's notes, for the From Calendar scenes.
pub fn launch_review() -> crate::events::Event {
    calendar_event(
        "Launch readiness review",
        "2026-11-09T16:00:00Z",
        "2026-11-09T16:45:00Z",
        "Hi all,\n\nAgenda:\n1. Open bugs (10 min)\n2. Support rota\n3. Go or no-go\n\n\
         Thanks,\nMette\n\n________________________________________________________________________________\n\
         Microsoft Teams Need help?<https://aka.ms/JoinTeamsMeeting>\n\
         Join the meeting now<https://teams.microsoft.com/l/meetup-join/EXAMPLE>\n\
         Meeting ID: 312 845 991 027\nPasscode: Xy7Kp2\n\
         ________________________________________________________________________________\n",
    )
}

/// The next meeting set up as a sales call, for `meeting-setup`.
fn meeting_setup(ui: &mut Ui) {
    ui.type_title("Pricing with Ledgerline");
    ui.choose_project(Some(CAFE_OPENING));
    ui.choose_meeting_type(MeetingType::from_id("sales-call"));
    ui.use_alert_rules(own_rules());
    ui.toggle_alert_rule(&MeetingType::from_id("sales-call").alert_rules[1].when);
    ui.draft_agenda(&[
        ("How invoicing works today", ""),
        (
            "Pricing",
            "a price both sides can work with is on the table",
        ),
    ]);
}

/// An Attune project the person made, with instructions and capture
/// defaults, beside the library's Swift one.
pub const LEDGERLINE: Uuid = Uuid::from_u128(0x0a77_0200);

/// The invented library with Attune's own project, [`LEDGERLINE`].
pub fn library_with_own_project() -> LibrarySnapshot {
    let mut library = library();
    let mut projects = library.projects.to_vec();
    projects.push(attune_core::library::Project {
        id: LEDGERLINE,
        name: "Ledgerline pilot".into(),
        instructions: "Track the pilot's go-live date and who signs off.".into(),
        terms: attune_core::terms::Terms::parse("Ledgerline, Tallybook, Hollowmere"),
        defaults: Some(attune_core::projects::CaptureDefaults {
            language: Language::Danish,
            source: attune_core::projects::Source::AllApps,
            meeting_type: Some("sales-call".into()),
            live_map: Some(true),
        }),
        origin: Origin::Attune,
    });
    attune_core::projects::sort(&mut projects);
    library.projects = projects.into();
    library
}

/// The Swift Attune project two of the library's Swift meetings belong to.
pub const CAFE_OPENING: Uuid = Uuid::from_u128(0x0a77_0100);

/// Invented tracked actions across the scenes' library, including a
/// multi-meeting link, a removed source meeting, a manual action, and a
/// completed action.
pub fn library_with_actions() -> LibrarySnapshot {
    let at = |text: &str| Timestamp::parse(text).unwrap_or_default();
    let due_on =
        |y: i64, m: i64, d: i64| Day::from_civil(y, m, d).map(attune_core::outcomes::Due::On);
    let removed_meeting = MeetingId(Uuid::from_u128(0x0a77_9999));

    let base = library();
    let planning_vendor_ev = base
        .open(meetings::PLANNING)
        .and_then(|o| match &o.meeting.progress {
            Some(Outcomes::Written(w)) => w
                .outcomes
                .iter()
                .find(|item| item.title == "Take over the vendor contract")
                .map(|item| item.evidence.clone()),
            _ => None,
        })
        .unwrap_or_else(|| vec![StreamTime::from_secs_f64(5.0)]);
    let launch_menu_ev = base
        .open(meetings::LAUNCH)
        .and_then(|o| match &o.meeting.progress {
            Some(Outcomes::Written(w)) => w
                .outcomes
                .iter()
                .find(|item| item.title == "Send the menu")
                .map(|item| item.evidence.clone()),
            _ => None,
        })
        .unwrap_or_else(|| vec![StreamTime::from_secs_f64(4.0)]);

    let actions = vec![
        TrackedAction {
            id: ActionId(Uuid::from_u128(0x0ac7_0001)),
            title: "Take over the vendor contract".into(),
            done: false,
            owner: Some("Grace".into()),
            due: due_on(2026, 11, 13),
            due_reference_day: None,
            project: Some(CAFE_OPENING),
            sources: vec![
                ActionSource {
                    meeting: meetings::PLANNING,
                    meeting_title: "Untitled meeting".into(),
                    meeting_at: at("2026-11-09T14:05:00Z"),
                    outcome_ids: Vec::new(),
                    owner: Some("Speaker 3".into()),
                    evidence: planning_vendor_ev,
                    matched_titles: vec!["take over the vendor contract".into()],
                    linked_at: at("2026-11-09T14:30:00Z"),
                },
                ActionSource {
                    meeting: meetings::LAUNCH,
                    meeting_title: "Launch sync".into(),
                    meeting_at: at("2026-11-05T10:00:00Z"),
                    outcome_ids: Vec::new(),
                    owner: Some("Ada".into()),
                    evidence: launch_menu_ev,
                    matched_titles: vec!["send the menu".into()],
                    linked_at: at("2026-11-09T14:35:00Z"),
                },
            ],
            sent_to_reminders: Some(at("2026-11-09T14:40:00Z")),
            created_at: at("2026-11-09T14:30:00Z"),
            updated_at: at("2026-11-09T14:40:00Z"),
            completed_at: None,
        },
        TrackedAction {
            id: ActionId(Uuid::from_u128(0x0ac7_0002)),
            title: "Confirm espresso machine delivery window".into(),
            done: false,
            owner: Some("Ada".into()),
            due: due_on(2026, 11, 18),
            due_reference_day: None,
            project: Some(CAFE_OPENING),
            sources: vec![ActionSource {
                meeting: removed_meeting,
                meeting_title: "Supplier call".into(),
                meeting_at: at("2026-11-01T09:00:00Z"),
                outcome_ids: Vec::new(),
                owner: Some("Ada".into()),
                evidence: vec![StreamTime::from_secs_f64(18.0)],
                matched_titles: vec!["confirm espresso machine delivery window".into()],
                linked_at: at("2026-11-01T09:45:00Z"),
            }],
            sent_to_reminders: None,
            created_at: at("2026-11-01T09:45:00Z"),
            updated_at: at("2026-11-01T09:45:00Z"),
            completed_at: None,
        },
        TrackedAction {
            id: ActionId(Uuid::from_u128(0x0ac7_0003)),
            title: "Renew domain certificates".into(),
            done: false,
            owner: Some("Ada".into()),
            due: due_on(2026, 11, 20),
            due_reference_day: None,
            project: None,
            sources: Vec::new(),
            sent_to_reminders: None,
            created_at: at("2026-11-08T11:00:00Z"),
            updated_at: at("2026-11-08T11:00:00Z"),
            completed_at: None,
        },
        TrackedAction {
            id: ActionId(Uuid::from_u128(0x0ac7_0004)),
            title: "Share floor plan with the café team".into(),
            done: true,
            owner: Some("Grace".into()),
            due: due_on(2026, 11, 6),
            due_reference_day: None,
            project: Some(CAFE_OPENING),
            sources: vec![ActionSource {
                meeting: meetings::BUDGET,
                meeting_title: "Budget review".into(),
                meeting_at: at("2026-10-28T13:00:00Z"),
                outcome_ids: Vec::new(),
                owner: Some("Grace".into()),
                evidence: vec![StreamTime::from_secs_f64(2.0)],
                matched_titles: vec!["share floor plan with the café team".into()],
                linked_at: at("2026-10-28T13:30:00Z"),
            }],
            sent_to_reminders: None,
            created_at: at("2026-10-28T13:30:00Z"),
            updated_at: at("2026-11-06T16:00:00Z"),
            completed_at: Some(at("2026-11-06T16:00:00Z")),
        },
    ];
    base.with_actions(actions)
}

/// Library snapshot where Planning has 1 sole-source tracked action AND 1
/// shared tracked action (also linked to Launch sync), for the Trash dialog scene.
fn library_with_sole_and_shared_actions() -> LibrarySnapshot {
    let at = |s: &str| Timestamp::parse(s).unwrap_or(Timestamp::from_unix(0));
    let base = library_with_actions();
    let mut actions = base.actions.to_vec();
    actions.push(TrackedAction {
        id: ActionId(Uuid::from_u128(0x0ac7_0005)),
        title: "Give the release notes a last read".into(),
        done: false,
        owner: Some("Grace".into()),
        due: None,
        due_reference_day: None,
        project: Some(CAFE_OPENING),
        sources: vec![ActionSource {
            meeting: meetings::PLANNING,
            meeting_title: "Untitled meeting".into(),
            meeting_at: at("2026-11-09T14:05:00Z"),
            outcome_ids: Vec::new(),
            owner: Some("Grace".into()),
            evidence: vec![StreamTime::from_secs_f64(120.0)],
            matched_titles: vec!["give the release notes a last read".into()],
            linked_at: at("2026-11-09T14:32:00Z"),
        }],
        sent_to_reminders: None,
        created_at: at("2026-11-09T14:32:00Z"),
        updated_at: at("2026-11-09T14:32:00Z"),
        completed_at: None,
    });
    base.with_actions(actions)
}

/// Library snapshot where Planning's tracked action has a partial-evidence
/// overlap with a regenerated reworded outcome, so the Outcomes tab shows the
/// "May be the same as …" prompt beside a clear untracked item.
fn library_with_ambiguous_actions() -> LibrarySnapshot {
    let at = |s: &str| Timestamp::parse(s).unwrap_or(Timestamp::from_unix(0));
    let due_on =
        |y: i64, m: i64, d: i64| Day::from_civil(y, m, d).map(attune_core::outcomes::Due::On);
    let base = library();
    let planning_vendor_ev = base
        .open(meetings::PLANNING)
        .and_then(|o| match &o.meeting.progress {
            Some(Outcomes::Written(w)) => w
                .outcomes
                .iter()
                .find(|item| item.title == "Take over the vendor contract")
                .map(|item| item.evidence.clone()),
            _ => None,
        })
        .unwrap_or_else(|| vec![StreamTime::from_secs_f64(5.0)]);
    let mut partial_ev = planning_vendor_ev.clone();
    partial_ev.push(StreamTime::from_secs_f64(999.0));

    let actions = vec![TrackedAction {
        id: ActionId(Uuid::from_u128(0x0ac7_0010)),
        title: "Review vendor contract renewal".into(),
        done: false,
        owner: Some("Grace".into()),
        due: due_on(2026, 11, 13),
        due_reference_day: None,
        project: Some(CAFE_OPENING),
        sources: vec![ActionSource {
            meeting: meetings::PLANNING,
            meeting_title: "Untitled meeting".into(),
            meeting_at: at("2026-11-09T14:05:00Z"),
            outcome_ids: Vec::new(),
            owner: Some("Grace".into()),
            evidence: partial_ev,
            matched_titles: vec!["review vendor contract renewal".into()],
            linked_at: at("2026-11-09T14:30:00Z"),
        }],
        sent_to_reminders: None,
        created_at: at("2026-11-09T14:30:00Z"),
        updated_at: at("2026-11-09T14:30:00Z"),
        completed_at: None,
    }];
    base.with_actions(actions)
}

/// Library snapshot combining accepted open actions with open unaccepted items
/// across Attune and Swift meetings plus one dismissed item, for the
/// `actions-to-review` scene.
fn library_with_actions_and_review() -> LibrarySnapshot {
    let at = |s: &str| Timestamp::parse(s).unwrap_or(Timestamp::from_unix(0));
    let due_on =
        |y: i64, m: i64, d: i64| Day::from_civil(y, m, d).map(attune_core::outcomes::Due::On);

    let m_recent = MeetingId(Uuid::from_u128(0x0a77_5001));
    let m_swift = MeetingId(Uuid::from_u128(0x0a77_5002));
    let mut recent = saved(
        m_recent,
        "2026-11-09T11:30:00Z",
        "Café opening check-in",
        Status::Final,
        turns(&[
            (
                0,
                "Let's finalize the signage and supplier contract this week.",
            ),
            (1, "I'll send the revised quote to the roaster by Thursday."),
            (2, "Also remember to order menu boards before Monday."),
        ]),
    );
    recent.project = Some(CAFE_OPENING);
    recent.speaker_names = BTreeMap::from([
        (SpeakerId(0), "Ada".to_string()),
        (SpeakerId(1), "Grace".to_string()),
        (SpeakerId(2), "Lin".to_string()),
    ]);
    let r_passages = recent.passages();
    let r_at = |n: usize| r_passages.get(n).map_or(StreamTime::ZERO, |p| p.start);
    recent = recent.with_outcomes(Some(MeetingOutcomes::new(
        Brief::default(),
        Outcomes::Written(Written {
            outcomes: vec![
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Send revised quote to the roaster".into(),
                    Some("{P2}".into()),
                    Some("by Thursday".into()),
                    vec![r_at(1)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Order café menu boards".into(),
                    Some("{P3}".into()),
                    Some("before Monday".into()),
                    vec![r_at(2)],
                ),
                Outcome::found(
                    OutcomeKind::ActionItem,
                    "Review espresso machine warranty".into(),
                    Some("{P1}".into()),
                    None,
                    vec![r_at(0)],
                ),
            ],
            ..Written::default()
        }),
    )));

    let mut swift_call = saved(
        m_swift,
        "2026-11-04T14:00:00Z",
        "Pricing call",
        Status::Final,
        turns(&[(0, "I'll send Grace the updated pricing sheet by Friday.")]),
    );
    swift_call.origin = Origin::Swift;
    swift_call.speaker_names = BTreeMap::from([
        (SpeakerId(0), "Ada".to_string()),
        (SpeakerId(1), "Grace".to_string()),
    ]);
    let s_at = swift_call
        .passages()
        .first()
        .map_or(StreamTime::ZERO, |p| p.start);
    swift_call = swift_call.with_outcomes(Some(MeetingOutcomes::new(
        Brief::default(),
        Outcomes::Written(Written {
            outcomes: vec![Outcome::found(
                OutcomeKind::ActionItem,
                "Send Grace the updated pricing sheet".into(),
                Some("{P1}".into()),
                Some("by Friday".into()),
                vec![s_at],
            )],
            ..Written::default()
        }),
    )));

    let base = library_with(vec![recent, swift_call]);
    let planning_vendor_ev = base
        .open(meetings::PLANNING)
        .and_then(|o| match &o.meeting.progress {
            Some(Outcomes::Written(w)) => w
                .outcomes
                .iter()
                .find(|item| item.title == "Take over the vendor contract")
                .map(|item| item.evidence.clone()),
            _ => None,
        })
        .unwrap_or_else(|| vec![StreamTime::from_secs_f64(5.0)]);
    let launch_menu_ev = base
        .open(meetings::LAUNCH)
        .and_then(|o| match &o.meeting.progress {
            Some(Outcomes::Written(w)) => w
                .outcomes
                .iter()
                .find(|item| item.title == "Send the menu")
                .map(|item| item.evidence.clone()),
            _ => None,
        })
        .unwrap_or_else(|| vec![StreamTime::from_secs_f64(4.0)]);
    let actions = vec![TrackedAction {
        id: ActionId(Uuid::from_u128(0x0ac7_0020)),
        title: "Take over the vendor contract".into(),
        done: false,
        owner: Some("Grace".into()),
        due: due_on(2026, 11, 13),
        due_reference_day: None,
        project: Some(CAFE_OPENING),
        sources: vec![
            ActionSource {
                meeting: meetings::PLANNING,
                meeting_title: "Untitled meeting".into(),
                meeting_at: at("2026-11-09T14:05:00Z"),
                outcome_ids: Vec::new(),
                owner: Some("Speaker 3".into()),
                evidence: planning_vendor_ev,
                matched_titles: vec!["take over the vendor contract".into()],
                linked_at: at("2026-11-09T14:30:00Z"),
            },
            ActionSource {
                meeting: meetings::LAUNCH,
                meeting_title: "Launch sync".into(),
                meeting_at: at("2026-11-05T10:00:00Z"),
                outcome_ids: Vec::new(),
                owner: Some("Ada".into()),
                evidence: launch_menu_ev,
                matched_titles: vec!["send the menu".into()],
                linked_at: at("2026-11-09T14:35:00Z"),
            },
        ],
        sent_to_reminders: None,
        created_at: at("2026-11-09T14:30:00Z"),
        updated_at: at("2026-11-09T14:35:00Z"),
        completed_at: None,
    }];
    let dismissed = vec![DismissedOutcome {
        id: DismissId(Uuid::from_u128(0x0d15_0001)),
        meeting: m_recent,
        meeting_title: "Café opening check-in".into(),
        outcome_id: None,
        title: "Review espresso machine warranty".into(),
        owner: Some("Ada".into()),
        evidence: vec![r_at(0)],
        matched_titles: vec!["review espresso machine warranty".into()],
        dismissed_at: at("2026-11-09T12:00:00Z"),
    }];
    base.with_actions(actions).with_dismissed(dismissed)
}

/// Library snapshot with zero accepted actions and 12 older meetings (including
/// read-only Swift meetings) waiting in To review, for `actions-to-review-many`.
fn library_with_many_review_meetings() -> LibrarySnapshot {
    type SeedItem = (&'static str, &'static str, Option<&'static str>);
    type SeedMeeting = (
        &'static str,
        &'static str,
        bool,
        Option<Uuid>,
        &'static [SeedItem],
    );
    let entries: &[SeedMeeting] = &[
        (
            "Launch readiness review",
            "2026-11-09T14:00:00Z",
            false,
            Some(CAFE_OPENING),
            &[
                (
                    "Publish launch checklist to the team",
                    "Ada",
                    Some("by Tuesday"),
                ),
                (
                    "Confirm barista opening shifts",
                    "Grace",
                    Some("by Wednesday"),
                ),
            ],
        ),
        (
            "Supplier walkthrough",
            "2026-11-08T10:30:00Z",
            false,
            Some(CAFE_OPENING),
            &[(
                "Send revised pastry order volumes",
                "Lin",
                Some("by Thursday"),
            )],
        ),
        (
            "Pricing call",
            "2026-11-07T15:00:00Z",
            true,
            None,
            &[("Share final annual pricing sheet", "Ada", Some("by Friday"))],
        ),
        (
            "Interior fit-out sync",
            "2026-11-06T09:15:00Z",
            false,
            Some(CAFE_OPENING),
            &[("Approve pendant light placement", "Grace", None)],
        ),
        (
            "Website copy review",
            "2026-11-05T13:00:00Z",
            true,
            None,
            &[(
                "Update opening hours on landing page",
                "Lin",
                Some("next week"),
            )],
        ),
        (
            "Roaster tasting",
            "2026-11-04T11:00:00Z",
            false,
            Some(CAFE_OPENING),
            &[("Lock house espresso blend ratio", "Grace", None)],
        ),
        (
            "Insurance check-in",
            "2026-11-03T16:00:00Z",
            true,
            None,
            &[("Send certificate of liability to landlord", "Ada", None)],
        ),
        (
            "POS hardware setup",
            "2026-11-02T10:00:00Z",
            false,
            Some(CAFE_OPENING),
            &[("Test card reader offline queue", "Lin", None)],
        ),
        (
            "Health inspection prep",
            "2026-10-30T14:00:00Z",
            false,
            Some(CAFE_OPENING),
            &[("Post allergen signage behind counter", "Grace", None)],
        ),
        (
            "Neighborhood preview",
            "2026-10-28T17:00:00Z",
            true,
            None,
            &[("Print soft-opening invitations", "Ada", None)],
        ),
        (
            "Accounting handoff",
            "2026-10-25T09:00:00Z",
            false,
            None,
            &[("Connect merchant payout account", "Ada", None)],
        ),
        (
            "Lease addendum review",
            "2026-10-20T11:30:00Z",
            true,
            Some(CAFE_OPENING),
            &[("Archive signed patio permit", "Lin", None)],
        ),
    ];

    let mut meetings = Vec::new();
    for (idx, &(title, created, is_swift, project, items)) in entries.iter().enumerate() {
        let mid = MeetingId(Uuid::from_u128(0x0a77_6000 + idx as u128));
        let mut m = saved(
            mid,
            created,
            title,
            Status::Final,
            turns(&[
                (0, "Let's capture the next steps before we wrap up."),
                (1, "Sounds good, I'll follow up on that this week."),
            ]),
        );
        if is_swift {
            m.origin = Origin::Swift;
        }
        m.project = project;
        m.speaker_names = BTreeMap::from([
            (SpeakerId(0), "Ada".to_string()),
            (SpeakerId(1), "Grace".to_string()),
        ]);
        let p_at = m.passages().first().map_or(StreamTime::ZERO, |p| p.start);
        let outcomes = items
            .iter()
            .enumerate()
            .map(|(j, &(o_title, owner, due))| {
                Outcome::found(
                    OutcomeKind::ActionItem,
                    o_title.into(),
                    Some(owner.into()),
                    due.map(str::to_string),
                    vec![StreamTime::from_secs_f64(
                        p_at.as_secs_f64() + (j as f64) * 5.0,
                    )],
                )
            })
            .collect();
        m = m.with_outcomes(Some(MeetingOutcomes::new(
            Brief::default(),
            Outcomes::Written(Written {
                outcomes,
                ..Written::default()
            }),
        )));
        meetings.push(m);
    }

    let mut snapshot = LibrarySnapshot::of(meetings);
    snapshot.projects = vec![attune_core::library::Project {
        id: CAFE_OPENING,
        name: "Café opening".into(),
        instructions: String::new(),
        terms: Default::default(),
        defaults: None,
        origin: Origin::Swift,
    }]
    .into();
    snapshot
}

/// What the Swift Attune wrote about the launch sync, as Attune reads
/// it (`attune_core::swift`): its topics, a loop left open, its outcomes
/// and its summary.
fn launch_written(mut launch: SavedMeeting) -> SavedMeeting {
    let passages = launch.passages();
    let at = |n: usize| passages.get(n).map_or(StreamTime::ZERO, |p| p.start);
    let end = launch.duration();
    launch.topics = vec![
        attune_core::topics::Topic {
            label: "Launch date".into(),
            summary: Some("{P2} moved the launch to Thursday.".into()),
            visits: vec![attune_core::topics::Visit {
                start: at(0),
                end: at(2),
            }],
        },
        attune_core::topics::Topic {
            label: "Café menu".into(),
            summary: None,
            visits: vec![attune_core::topics::Visit { start: at(2), end }],
        },
    ];
    launch.brief = Brief {
        meeting_type: MeetingType::from_id("general"),
        open_loops: vec![LeftOpen {
            id: "L1".into(),
            kind: LoopKind::Question,
            text: "Is the menu ready by Thursday?".into(),
            raised: vec![at(2)],
        }],
        ..Brief::default()
    };
    launch.progress = Some(Outcomes::Written(Written {
        outcomes: vec![
            Outcome {
                id: None,
                kind: OutcomeKind::ActionItem,
                title: "Send the menu".into(),
                owner: Some("{P1}".into()),
                due: Some("by Tuesday".into()),
                evidence: vec![at(3)],
                done: false,
                removed: false,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
            Outcome {
                id: None,
                kind: OutcomeKind::Decision,
                title: "Launch on Thursday".into(),
                owner: None,
                due: None,
                evidence: vec![at(1)],
                done: false,
                removed: false,
                edited: false,
                suggested_title: None,
                suggested_kind: None,
                sent_to_reminders: None,
            },
        ],
        title: None,
        missing: None,
        ..Written::default()
    }));
    launch.summaries = vec![SummaryVersion {
        at: None,
        made: Made::Written,
        format: SummaryFormat::Standard,
        sections: vec![
            SummarySection {
                title: "Overview".into(),
                body: SectionBody::Written(
                    "{P2} moved the launch to Thursday; the café team is ready if the menu is."
                        .into(),
                ),
            },
            SummarySection {
                title: "Action items".into(),
                body: SectionBody::Outcomes(OutcomeKind::ActionItem),
            },
        ],
    }];
    launch
}

/// The Planning meeting's summary as the person left it: its overview
/// edited by hand, written again in Brief, and the edited one restored.
fn summary_history(outcomes: &mut MeetingOutcomes) {
    let Some(first) = outcomes.summaries.first().cloned() else {
        return;
    };
    let at = |time: &str| Timestamp::parse(&format!("2026-11-09T{time}:00Z"));
    let mut edited = SummaryVersion {
        at: at("11:05"),
        made: Made::Edited,
        ..first
    };
    if let Some(overview) = edited.sections.first_mut() {
        overview.body = SectionBody::Written(
            "{P1} and {P2} went through the quarter and agreed to revisit the offsite in December."
                .into(),
        );
    }
    let brief = SummaryVersion {
        at: at("13:20"),
        made: Made::Written,
        format: SummaryFormat::Brief,
        sections: vec![
            SummarySection {
                title: "In brief".into(),
                body: SectionBody::Written(
                    "- The budget is split into smaller pieces\n- Two engineers join this quarter\n- The offsite waits for finance".into(),
                ),
            },
            SummarySection {
                title: "Action items".into(),
                body: SectionBody::Outcomes(OutcomeKind::ActionItem),
            },
        ],
    };
    let restored = SummaryVersion {
        at: at("14:10"),
        made: Made::Restored { from: 1 },
        ..edited.clone()
    };
    outcomes.summaries.extend([edited, brief, restored]);
}

/// What the Planning meeting came to, as the synthesis writes it: invented
/// outcomes on the topics' passages, and a General summary.
fn planning_outcomes(passages: &[Passage]) -> MeetingOutcomes {
    let at = |n: usize| passages.get(n).map_or(StreamTime::ZERO, |p| p.start);
    let outcome =
        |kind, title: &str, owner: Option<&str>, due: Option<&str>, cited: &[usize]| Outcome {
            id: None,
            kind,
            title: title.into(),
            owner: owner.map(Into::into),
            due: due.map(Into::into),
            evidence: cited.iter().map(|n| at(*n)).collect(),
            done: false,
            removed: false,
            edited: false,
            suggested_title: None,
            suggested_kind: None,
            sent_to_reminders: None,
        };
    // The person has carried out the second action item.
    let done = |mut outcome: Outcome| {
        outcome.done = true;
        outcome
    };
    MeetingOutcomes {
        brief: Brief {
            meeting_type: MeetingType::from_id("general"),
            ..Brief::default()
        },
        progress: Outcomes::Written(Written {
            outcomes: vec![
                outcome(
                    OutcomeKind::ActionItem,
                    "Take over the vendor contract",
                    Some("{P3}"),
                    Some("before the March renewal"),
                    &[14],
                ),
                done(outcome(
                    OutcomeKind::ActionItem,
                    "Give the release notes a last read",
                    Some("{P2}"),
                    None,
                    &[30, 31],
                )),
                outcome(
                    OutcomeKind::Decision,
                    "Split the budget into smaller pieces",
                    None,
                    None,
                    &[3],
                ),
                outcome(
                    OutcomeKind::Decision,
                    "Hire two engineers this quarter",
                    None,
                    None,
                    &[8],
                ),
                outcome(
                    OutcomeKind::OpenQuestion,
                    "When can finance join the offsite planning?",
                    None,
                    None,
                    &[25],
                ),
                outcome(
                    OutcomeKind::Risk,
                    "Travel could push the budget over",
                    None,
                    None,
                    &[4],
                ),
            ],
            title: None,
            missing: None,
            ..Written::default()
        }),
        summaries: vec![SummaryVersion {
            at: Timestamp::parse("2026-11-09T10:40:00Z"),
            made: Made::Written,
            format: SummaryFormat::Standard,
            sections: vec![
                    SummarySection {
                        title: "Overview".into(),
                        body: SectionBody::Written(
                            "{P1} and {P2} went through the quarter: the budget, hiring, the vendor contract, the offsite and the release.".into(),
                        ),
                    },
                    SummarySection {
                        title: "Key takeaways".into(),
                        body: SectionBody::Written(
                            "- The budget is split into smaller pieces [00:12]\n- Two engineers join this quarter; the designer role waits for the budget\n- The offsite is parked until finance joins".into(),
                        ),
                    },
                    SummarySection {
                        title: "Decisions".into(),
                        body: SectionBody::Outcomes(OutcomeKind::Decision),
                    },
                    SummarySection {
                        title: "Action items".into(),
                        body: SectionBody::Outcomes(OutcomeKind::ActionItem),
                    },
                    SummarySection {
                        title: "Open questions".into(),
                        body: SectionBody::Outcomes(OutcomeKind::OpenQuestion),
                    },
            ],
        }],
    }
}

/// A saved meeting of the probe's 2,000 passages, with six topics.
pub fn saved_long() -> SavedMeeting {
    let mut meeting = saved(
        meetings::LONG,
        "2026-11-09T10:00:00Z",
        "",
        Status::Final,
        synthetic_turns(&synthetic_meeting(PROBE_PASSAGES)),
    );
    let passages = meeting.passages();
    meeting.topics = view::topics(&topic_map(&passages), &passages);
    meeting
}

/// A meeting from this morning without a title, whose outcomes pass
/// suggested one.
pub fn suggesting() -> SavedMeeting {
    saved(
        meetings::SUGGESTED,
        "2026-11-10T08:15:00Z",
        "",
        Status::Final,
        synthetic_turns(&synthetic_meeting(12)),
    )
    .with_outcomes(Some(MeetingOutcomes::new(
        Brief {
            meeting_type: MeetingType::from_id("general"),
            ..Brief::default()
        },
        Outcomes::Written(Written {
            title: Some("Vendor contract and the team offsite".into()),
            ..Written::default()
        }),
    )))
}

fn saved(
    id: MeetingId,
    created: &str,
    title: &str,
    status: Status,
    turns: Vec<attune_core::transcript::Turn>,
) -> SavedMeeting {
    SavedMeeting {
        id,
        origin: Origin::Attune,
        folder: PathBuf::new(),
        title: title.into(),
        location: String::new(),
        context: String::new(),
        created_at: Timestamp::parse(created).unwrap_or(Timestamp::from_unix(0)),
        status,
        turns,
        speaker_names: BTreeMap::new(),
        speaker_name_confidence: BTreeMap::new(),
        swift_turns: Vec::new(),
        language: Language::English,
        terms: Default::default(),
        topics: Vec::new(),
        map: Default::default(),
        brief: Brief::default(),
        progress: None,
        summaries: Vec::new(),
        alerts: Vec::new(),
        alert_rules: Vec::new(),
        notes: Vec::new(),
        project: None,
        engines: None,
        pinned: false,
        archived: false,
        corrections: Vec::new(),
        // Recorded: Export Audio… offers it. Scenes never read it.
        recording: Some(PathBuf::from("audio.wav")),
        biometrics: None,
        sentiment: None,
    }
}

/// The turns a session keeps of `events`, finished.
pub fn synthetic_turns(events: &[TimedEvent]) -> Vec<attune_core::transcript::Turn> {
    let mut session = Session::recording();
    session.replay(events.iter().map(|e| &e.event));
    session.finish();
    session.transcript().turns().to_vec()
}

/// Turns of `lines`, each a voice and its words, half a second a word and
/// four seconds apart.
fn turns(lines: &[(u32, &str)]) -> Vec<attune_core::transcript::Turn> {
    let mut ledger = TranscriptLedger::new();
    let mut words = Vec::new();
    let mut segments = Vec::new();
    let mut at = 0;
    for (voice, line) in lines {
        let from = at;
        for word in line.split_whitespace() {
            words.push(Word::new(
                word,
                StreamTime::from_millis(at),
                StreamTime::from_millis(at + 400),
            ));
            at += 500;
        }
        segments.push(SpeakerSegment {
            speaker: SpeakerId(*voice),
            start: StreamTime::from_millis(from),
            end: StreamTime::from_millis(at),
        });
        at += 4_000;
    }
    ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
        closed: segments,
        open: vec![],
    }));
    ledger.promote(&words);
    ledger.turns().to_vec()
}

/// The snapshot a session makes of `events`, recording or (`finish`) saved.
pub fn replayed(events: &[TimedEvent], finish: bool) -> SessionSnapshot {
    let mut session = Session::recording();
    session.replay(events.iter().map(|e| &e.event));
    if finish {
        session.finish();
    }
    session.snapshot()
}

/// A meeting under way: eight passages, the last one still a draft.
pub fn live() -> SessionSnapshot {
    recording(8)
}

/// A meeting under way in which each of `turns` is a voice, when it
/// starts (seconds) and what it says (invented), with `names` given to
/// voices through the session, as the beam's Rename does.
fn spoken(turns: &[(u32, f64, &str)], names: &[(u32, &str)]) -> SessionSnapshot {
    let secs = StreamTime::from_secs_f64;
    let mut events = Vec::new();
    for &(voice, start, said) in turns {
        let mut at = start;
        let mut words = Vec::new();
        for word in said.split(' ') {
            words.push(Word::new(word, secs(at), secs(at + 0.3)));
            at += 0.36;
        }
        let segment = SpeakerSegment {
            speaker: SpeakerId(voice),
            start: secs(start - 0.1),
            end: secs(at),
        };
        for event in [
            EngineEvent::Speech(attune_core::engine::SpeechEvent::Final(words)),
            EngineEvent::Speaker(SpeakerEvent::Segments {
                closed: vec![segment],
                open: Vec::new(),
            }),
        ] {
            events.push(TimedEvent {
                at: secs(at),
                event,
            });
        }
    }
    let mut session = Session::recording();
    session.replay(events.iter().map(|e| &e.event));
    for &(voice, name) in names {
        let rename = attune_core::store::SpeakerEdit::Rename {
            speaker: SpeakerId(voice),
            name: name.into(),
        };
        drop(session.handle(Input::Command(Command::Speakers(rename))));
    }
    session.snapshot()
}

/// Four voices ten minutes in: the second named Grace, the fourth quiet
/// since its first words.
pub fn four_voices() -> SessionSnapshot {
    spoken(
        &[
            (0, 2.0, "Shall we start with the budget for next quarter?"),
            (
                1,
                7.0,
                "Yes. Finance wants a number from both teams by Friday.",
            ),
            (
                3,
                13.0,
                "I can send the hiring plan once the budget is agreed.",
            ),
            (
                2,
                60.0,
                "The release checklist still has no owner, which worries me.",
            ),
            (1, 300.0, "Then let us name an owner before we leave today."),
            (
                0,
                540.0,
                "Agreed. I will take the checklist and report back.",
            ),
            (
                2,
                600.0,
                "Good, and the budget goes to finance on Thursday.",
            ),
        ],
        &[(1, "Grace")],
    )
}

/// Eight voices around a table, each a sentence in turn.
pub fn eight_voices() -> SessionSnapshot {
    let said = [
        "Welcome, everyone, let us go round the table.",
        "I run the support desk and want the queue numbers.",
        "I look after billing and the invoice run.",
        "Design here, the new onboarding screens are ready.",
        "Sales, two renewals are waiting on pricing.",
        "Platform, the upgrade is planned for next week.",
        "Security, the audit closes at the end of the month.",
        "Finance, the budget review is on Thursday.",
        "Thanks, support first then.",
    ];
    let turns: Vec<(u32, f64, &str)> = said
        .iter()
        .enumerate()
        .map(|(n, said)| ((n % 8) as u32, 2.0 + 6.0 * n as f64, *said))
        .collect();
    spoken(&turns, &[])
}

/// A meeting recording `passages` passages, the last one still a draft.
pub fn recording(passages: usize) -> SessionSnapshot {
    replayed(&with_draft_tail(synthetic_meeting(passages)), false)
}

/// Speech and speakers in Settings, pinned to the Mac default speaker model
/// so goldens render identically on macOS and Linux: English's models on disk,
/// Danish's still to download, and Sortformer downloaded and unused.
pub fn engine_settings() -> EnginesView {
    engine_settings_with(&pinned_scene_choices(), &[], None, None)
}

/// Meeting intelligence models in Settings: H2O-Lightning-4B (live) and
/// Gemma 4 E4B (post-meeting), both downloaded.
pub fn language_model_settings() -> crate::models::LanguageModelView {
    crate::models::LanguageModelView {
        picked: None,
        automatic: BuiltInModel::Gemma4E4B,
        memory: Some(64 << 30),
        installed: vec![BuiltInModel::Gemma4E4B],
        fetching: None,
        decision_installed: true,
        decision_fallback_installed: false,
        decision_fetching: None,
    }
}

/// The terms for every meeting the Terms tab shows.
pub fn every_meeting_terms() -> crate::terms::MeetingTerms {
    crate::terms::MeetingTerms::new(attune_core::terms::Terms::parse(
        "Ledgerline, Tallybook, Hollowmere, Nordvik, Brightwater",
    ))
}

/// Speech and speakers while busy: Whisper downloading for English's
/// final transcript, Parakeet v3's download for Danish's failed, and a
/// speaker model from `settings.json` this build does not have.
pub fn engine_settings_busy() -> EnginesView {
    let whisper = Role::Speech(Language::English, Pass::Final);
    let pending = Pending {
        role: whisper,
        engine: Some(Engine::Speech(attune_asr::SpeechModel::Whisper)),
        files: whisper.files(Engine::Speech(attune_asr::SpeechModel::Whisper)),
    };
    let failed = Failed {
        role: Role::Speech(Language::Danish, Pass::Final),
        engine: Engine::Speech(attune_asr::SpeechModel::ParakeetV3),
        reason: "could not download a speech model from huggingface.co: timed out".into(),
    };
    let fallback = Fallback {
        role: Role::Speakers(Pass::Live),
        name: "pyannote".into(),
    };
    engine_settings_with(
        &pinned_scene_choices(),
        &[fallback],
        Some(&pending),
        Some(&failed),
    )
}

/// Speaker roles pinned to Nemotron 3 Diarization so Settings goldens render
/// identically on macOS and Linux (where `Checkpoint::automatic()` differs).
fn pinned_scene_choices() -> Choices {
    let nemotron = Some(Engine::Speakers(attune_diar::Checkpoint::Nemotron));
    Choices::default()
        .with(Role::Speakers(Pass::Live), nemotron)
        .with(Role::Speakers(Pass::Final), nemotron)
}

fn engine_settings_with(
    choices: &Choices,
    fallbacks: &[Fallback],
    pending: Option<&Pending>,
    failed: Option<&Failed>,
) -> EnginesView {
    use attune_asr::catalog;
    let missing = [
        catalog::NEMOTRON_3_5,
        catalog::WHISPER_TURBO,
        catalog::SILERO_VAD,
    ];
    let fetching = |files: &[attune_asr::catalog::Artifact]| -> Option<Fetching> {
        let downloading = pending.is_some_and(|p| p.files == files);
        let total: u64 = files.iter().map(|f| f.bytes).sum();
        let mut have: u64 = files
            .iter()
            .filter(|f| !missing.contains(f))
            .map(|f| f.bytes)
            .sum();
        if have == total {
            return None;
        }
        if downloading {
            have += (total - have) * 45 / 100;
        }
        Some(Fetching {
            have,
            total,
            status: if downloading {
                DownloadStatus::Downloading
            } else {
                DownloadStatus::Idle
            },
            failure: None,
        })
    };
    let unused = attune_diar::Checkpoint::CHOICES
        .into_iter()
        .filter(|c| *c != attune_diar::Checkpoint::Nemotron)
        .map(|c| c.artifact())
        .collect();
    EnginesView::of(choices, fallbacks, pending, failed, &fetching, unused)
}

/// The person's own alert rules (invented): one on, at More alerts, and
/// one off.
/// The ID of [`own_meeting_types`]' Board review.
pub const BOARD_REVIEW: &str = "7d1f0c9e-2a4b-4c59-9e1d-3f6a8b2c4d10";

/// Two meeting types the person made: Board review, made from the sales
/// call and edited in every slot, and Retro, made from General.
pub fn own_meeting_types() -> crate::meeting_types::MeetingTypes {
    use attune_core::meeting_types::{AgendaTemplate, LookFor};
    let board = MeetingType::new(
        BOARD_REVIEW.into(),
        "Board review",
        vec![
            LookFor::new(
                "Risk owner",
                "Who on the board takes a named risk on, and until when.",
            ),
            LookFor::new(
                "Budget ask",
                "Money the team asks the board for, with the amount.",
            ),
        ],
        vec![
            Rule::new(
                "Budget",
                "someone mentions the budget or a price",
                Level::Fewer,
            ),
            Rule::new(
                "Headcount",
                "someone asks to hire or cut people",
                Level::Normal,
            ),
        ],
        vec!["Numbers".into(), "Asks".into(), "Next board".into()],
    )
    .with_default_summary_format(Some(BOARD_MEMO))
    .with_default_agenda(vec![
        AgendaTemplate::new("Quarterly numbers", Some("revenue and burn reviewed")),
        AgendaTemplate::new("Key asks", None),
    ]);
    let retro = MeetingType::new(
        "2c9a4e71-5d3b-4f08-b1e6-8a7c0d2f4e95".into(),
        "Retro",
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    crate::meeting_types::MeetingTypes::new(vec![board, retro])
}

/// The IDs of the custom summary formats used by goldens and scenes.
pub const BOARD_MEMO: &str = "9f3a1c2d-8b4e-4d7a-9c5f-1e2d3c4b5a6f";
pub const EMPTY_FORMAT: &str = "4b7e2a19-6c8d-4f31-a5e0-9d2c7b1f8a34";

pub fn own_summary_formats() -> crate::summary_formats::SummaryFormats {
    use attune_core::summary_formats::{
        CustomSection, CustomSummaryFormat, IncludedOutcomes, SummaryLength,
    };
    let board = CustomSummaryFormat::new(
        BOARD_MEMO.into(),
        "Board memo",
        SummaryLength::Standard,
        "Write for board members. Lead with commercial impact and concrete numbers.",
        vec![
            CustomSection::new("Executive summary", "Two sentences on purpose and outcome."),
            CustomSection::new("Risks", ""),
        ],
        IncludedOutcomes {
            decisions: true,
            action_items: true,
            ..IncludedOutcomes::default()
        },
    );
    let follow_up = CustomSummaryFormat::new(
        EMPTY_FORMAT.into(),
        "Client follow-up",
        SummaryLength::Brief,
        "",
        Vec::new(),
        IncludedOutcomes {
            action_items: true,
            ..IncludedOutcomes::default()
        },
    );
    crate::summary_formats::SummaryFormats::new(vec![board, follow_up])
}

pub fn own_rules() -> crate::rules::OwnRules {
    crate::rules::OwnRules::new(vec![
        crate::settings::OwnRule {
            rule: Rule::new(
                "Follow-up promised",
                "someone says they will check something and come back to us",
                Level::More,
            ),
            on: true,
        },
        crate::settings::OwnRule {
            rule: Rule::new(
                "Competitor",
                "the prospect mentions another vendor or tool",
                Level::Normal,
            ),
            on: false,
        },
    ])
}

/// Two alerts of a sales call in `snapshot`'s meeting (invented), at its
/// third and sixth passages.
pub fn alerts(snapshot: &SessionSnapshot) -> AlertSnapshot {
    let at = |n: usize| snapshot.passages[n].start;
    let rules = MeetingType::from_id("sales-call").alert_rules;
    AlertSnapshot {
        meeting: snapshot.meeting,
        alerts: rules
            .iter()
            .zip([at(2), at(5)])
            .map(|(rule, at)| Alert::of(rule, at))
            .collect(),
        ..AlertSnapshot::default()
    }
}

/// A Live Map of `snapshot`'s meeting (invented): two topics, a loop open,
/// one parked and a disagreement settled, a three-item agenda, and someone
/// moving to wrap up, so the banner and the flags show.
pub fn live_map(snapshot: &SessionSnapshot) -> MapSnapshot {
    let p: Vec<_> = snapshot.passages.iter().map(|p| p.id).collect();
    let agenda = AgendaItem::agenda(&[
        ("Budget for next quarter", "a number both teams accept"),
        ("Hiring plan", ""),
        ("Release checklist", "the owner is named"),
    ]);
    let open = |id: &str, kind, text: &str, status, raised: usize| OpenLoop {
        id: id.into(),
        kind,
        text: text.into(),
        status,
        passages: vec![p[raised]],
        outcome: None,
        closing: Vec::new(),
        edited: false,
    };
    let mut settled = open(
        "L3",
        LoopKind::Disagreement,
        "Whether to ship the pricing page this month",
        LoopStatus::Closed,
        3,
    );
    settled.outcome = Some("Ship it after the legal sign-off".into());
    settled.closing = vec![p[5]];
    // The person made one loop an action item and said another is none.
    let mut made = open(
        "L4",
        LoopKind::Question,
        "When can finance join the offsite?",
        LoopStatus::Closed,
        4,
    );
    made.outcome = Some(BECAME_AN_ACTION_ITEM.into());
    made.edited = true;
    let mut removed = open("L5", LoopKind::Parked, "Lunch", LoopStatus::Removed, 5);
    removed.edited = true;
    MapSnapshot {
        revision: 0,
        meeting: snapshot.meeting,
        map: LiveMap {
            topics: vec![
                Topic {
                    id: "budget".into(),
                    label: "Quarterly budget".into(),
                    passages: p[0..4].to_vec(),
                    summary: Some(
                        "{P2} wants the budget split into smaller pieces; {P4} worries the estimate was too optimistic.".into(),
                    ),
                },
                Topic {
                    id: "hiring".into(),
                    label: "Hiring plan".into(),
                    passages: p[4..7].to_vec(),
                    summary: None,
                },
            ],
            loops: vec![
                open("L1", LoopKind::Question, "Who owns the vendor contract from here?", LoopStatus::Open, 1),
                open("L2", LoopKind::Parked, "The offsite agenda, until finance joins", LoopStatus::Parked, 2),
                settled,
                made,
                removed,
            ],
            themes: Vec::new(),
            wrap_up: Some(p[6]),
            agenda: vec![
                AgendaProgress { id: "A1".into(), discussed: vec![p[0]], done: vec![p[3]] },
                AgendaProgress { id: "A2".into(), discussed: vec![p[4]], done: Vec::new() },
                AgendaProgress { id: "A3".into(), discussed: Vec::new(), done: Vec::new() },
            ],
        },
        setup: MeetingSetup {
            meeting_type: MeetingType::general(),
            agenda,
            ..MeetingSetup::default()
        },
        ended: false,
        updating: true,
        failure: None,
        earlier_topics: Vec::new(),
        last_mapped: None,
    }
}

/// Six topics over `passages` (invented), in turn, the first coming back
/// after the third; each but the last with a summary.
pub fn topic_map(passages: &[Passage]) -> LiveMap {
    const TOPICS: [(&str, &str, Option<&str>); 6] = [
        (
            "budget",
            "Quarterly budget",
            Some(
                "{P2} wants the budget split into smaller pieces; {P1} agrees if travel stays flat.",
            ),
        ),
        (
            "hiring",
            "Hiring plan",
            Some("Two engineers this quarter, the designer role waits for the budget."),
        ),
        (
            "vendor",
            "Vendor contract",
            Some("{P3} takes over the contract; renewal is due in March."),
        ),
        (
            "offsite",
            "Team offsite",
            Some("Parked until finance joins."),
        ),
        (
            "release",
            "Release checklist",
            Some("The installer is signed; the notes need a last read."),
        ),
        ("pricing", "Pricing page", None),
    ];
    // Which topic each stretch is on, as shares of the meeting.
    const STRETCHES: [(usize, f64); 7] = [
        (0, 0.15),
        (1, 0.30),
        (2, 0.45),
        (0, 0.55),
        (3, 0.70),
        (4, 0.85),
        (5, 1.0),
    ];
    let mut topics: Vec<Topic> = TOPICS
        .iter()
        .map(|(id, label, summary)| Topic {
            id: (*id).into(),
            label: (*label).into(),
            passages: Vec::new(),
            summary: summary.map(Into::into),
        })
        .collect();
    let count = passages.len() as f64;
    for (index, passage) in passages.iter().enumerate() {
        let share = (index as f64 + 0.5) / count;
        if let Some((topic, _)) = STRETCHES.iter().find(|(_, until)| share < *until) {
            topics[*topic].passages.push(passage.id);
        }
    }
    LiveMap {
        topics,
        ..LiveMap::default()
    }
}

/// The same meeting, paused.
pub fn paused(passages: usize) -> SessionSnapshot {
    let mut session = Session::recording();
    session.replay(
        with_draft_tail(synthetic_meeting(passages))
            .iter()
            .map(|e| &e.event),
    );
    // Recording accepts Pause; a rejection would leave it recording, which
    // the scene's tests would see.
    session.handle(Input::Command(Command::Pause)).ok();
    session.snapshot()
}

/// The other side of a call (invented): two people, the second still
/// talking past where the speaker engine has reached.
const CALL_SYSTEM: &str = r#"
{"at": 3.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 0.2, "end": 2.9}]}}}
{"at": 3.0, "speech": {"final": [{"text": "Morning.", "start": 0.4, "end": 0.9}, {"text": "Can", "start": 1.2, "end": 1.4}, {"text": "everyone", "start": 1.5, "end": 1.9}, {"text": "hear", "start": 2.0, "end": 2.2}, {"text": "me?", "start": 2.3, "end": 2.7}]}}
{"at": 10.0, "speaker": {"segments": {"open": [{"speaker": 1, "start": 7.0, "end": 10.0}]}}}
{"at": 11.0, "speech": {"final": [{"text": "The", "start": 7.2, "end": 7.4}, {"text": "numbers", "start": 7.5, "end": 7.9}, {"text": "are", "start": 8.0, "end": 8.2}, {"text": "in.", "start": 8.3, "end": 8.7}, {"text": "Sharing", "start": 9.9, "end": 10.3}, {"text": "my", "start": 10.4, "end": 10.6}, {"text": "screen.", "start": 10.7, "end": 11.0}]}}
"#;

/// The microphone of the same call: the person at this computer.
const CALL_MICROPHONE: &str = r#"
{"at": 7.0, "speaker": {"segments": {"open": [{"speaker": 4294967295, "start": 0.0, "end": 7.0}]}}}
{"at": 7.0, "speech": {"final": [{"text": "Loud", "start": 3.4, "end": 3.7}, {"text": "and", "start": 3.8, "end": 3.9}, {"text": "clear.", "start": 4.0, "end": 4.4}, {"text": "Let's", "start": 4.9, "end": 5.2}, {"text": "start", "start": 5.3, "end": 5.6}, {"text": "with", "start": 5.7, "end": 5.9}, {"text": "the", "start": 6.0, "end": 6.1}, {"text": "numbers.", "start": 6.2, "end": 6.7}]}}
"#;

/// A call recorded as two tracks: the other side's speakers, "You", and
/// words still waiting for their speaker, with quiet levels on both tracks.
pub fn call() -> SessionSnapshot {
    let mut session = Session::recording();
    let mut meter = LevelMeter::default();
    for index in 0..1_100 {
        for kind in [AudioKind::Microphone, AudioKind::System] {
            meter.hear(&AudioPacket {
                kind,
                start: StreamTime::from_millis(index * 10),
                sample_rate: 16_000,
                samples: Arc::from(vec![0.0; 160]),
            });
        }
    }
    session.handle(Input::Levels(meter.take())).ok();
    for (track, script) in [
        (AudioKind::System, CALL_SYSTEM),
        (AudioKind::Microphone, CALL_MICROPHONE),
    ] {
        // The scripts are this file's own; a bad line shows as a missing row.
        for event in parse_events(script).unwrap_or_default() {
            session.handle(Input::Engine(track, event.event)).ok();
        }
    }
    session.snapshot()
}

/// Drops the last final, so the last passage shows its draft.
fn with_draft_tail(mut events: Vec<TimedEvent>) -> Vec<TimedEvent> {
    if let Some(index) = events
        .iter()
        .rposition(|e| matches!(e.event, EngineEvent::Speech(_)))
    {
        events.remove(index);
    }
    events
}

/// The meters as the meeting's audio would leave them: the clock at the
/// last word, the bars at `level`.
fn show_meters(ui: &Ui, snapshot: &SessionSnapshot, level: f32) {
    let end = snapshot
        .passages
        .last()
        .map_or(0, |p| p.end.as_secs_f64() as u64);
    ui.meters.show_seconds(end);
    ui.meters.show_level(level);
}

/// The state a headless run starts in: the live page, empty, beside the
/// invented library.
pub fn initial() -> Ui {
    let mut ui = Ui::showing(SessionSnapshot::default()).with_calendar(calendar());
    if let Some(synthesis) = idle_synthesis() {
        ui = ui.with_synthesis(synthesis);
    }
    // Send to Reminders as on macOS, never sending: its store is made on
    // the first send, and none comes.
    if let Ok(reminders) = crate::reminders::Reminders::spawn(|| Box::new(Unsent)) {
        ui = ui.with_reminders(reminders);
    }
    // From Calendar as on macOS, never reading a calendar: its store is
    // made on the first press, and refuses.
    if let Ok(events) = crate::events::Events::spawn(|| Box::new(NoCalendar)) {
        ui = ui.with_events(events);
    }
    ui.show_library(library());
    ui
}

/// The scenes' Reminders store, which adds nothing.
struct Unsent;

impl crate::reminders::ReminderStore for Unsent {
    fn access(&mut self) -> crate::reminders::Access {
        crate::reminders::Access::Refused
    }

    fn add(&mut self, _: &attune_core::export::Reminder) -> Result<(), String> {
        Err("scenes add no reminders".into())
    }
}

/// The scenes' calendar, which may not be read.
struct NoCalendar;

impl crate::events::EventStore for NoCalendar {
    fn access(&mut self) -> crate::events::Access {
        crate::events::Access::Refused
    }

    fn events(&mut self, _: Timestamp, _: Timestamp) -> Result<Vec<crate::events::Event>, String> {
        Err("scenes read no calendar".into())
    }
}

/// A synthesis that is never asked anything, so a saved meeting offers
/// Generate summary as in the app: its server is never started.
fn idle_synthesis() -> Option<Synthesis> {
    let nowhere = PathBuf::from("/nonexistent/attune-scenes");
    let server = ModelServer::new(ServerSettings::new(
        nowhere.join("llama-server"),
        Arc::new(attune_agents::Downloads {
            directory: nowhere.clone(),
        }),
        nowhere.join("llama-server.log"),
    ));
    Synthesis::spawn(
        Arc::new(server),
        BuiltInModel::Gemma4E4B,
        MeetingStore::new(nowhere),
        attune_core::clock::system(),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::session::Phase;
    use std::sync::Arc;

    #[test]
    fn live_scene_ends_in_a_draft() {
        let snapshot = live();
        assert_eq!(snapshot.passages.len(), 8);
        assert!(snapshot.passages.last().is_some_and(|p| p.is_draft()));
        assert!(snapshot.passages[..7].iter().all(|p| !p.is_draft()));
    }

    #[test]
    fn call_scene_shows_both_sides_and_a_row_waiting_for_its_speaker() {
        let rows: Vec<(String, String)> = call()
            .passages
            .iter()
            .map(|p| (p.speaker.map_or(String::new(), |s| s.to_string()), p.text()))
            .collect();
        let row = |speaker: &str, text: &str| (speaker.to_string(), text.to_string());
        assert_eq!(
            rows,
            [
                row("Speaker 1", "Morning. Can everyone hear me?"),
                row("You", "Loud and clear. Let's start with the numbers."),
                row("Speaker 2", "The numbers are in."),
                row("", "Sharing my screen."),
            ]
        );
    }

    #[test]
    fn paused_scene_keeps_the_meeting_and_pauses_it() {
        let snapshot = paused(8);
        assert_eq!(snapshot.phase, Phase::Paused);
        assert_eq!(snapshot.passages, live().passages);
    }

    #[test]
    fn long_scene_has_the_probe_passages() {
        let mut ui = initial();
        (SCENES
            .iter()
            .find(|(name, _)| *name == "long")
            .map(|(_, f)| *f)
            .unwrap())(&mut ui);
        assert_eq!(Arc::clone(&ui.snapshot).passages.len(), PROBE_PASSAGES);
    }
}
