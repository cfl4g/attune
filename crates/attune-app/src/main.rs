//! `attune-app`: the window, the menu bar item and a meeting on the real
//! engines.
//!
//!   attune-app                        a live meeting: the microphone and the
//!                                     system audio (or the WAV in
//!                                     ATTUNE_AUDIO_FIXTURE), live words in the
//!                                     meeting's language (English or Danish),
//!                                     the audio saved as it comes into the
//!                                     meeting's package in the meetings folder
//!                                     (ATTUNE_MEETINGS_DIR), where the final
//!                                     pass in that language finishes it
//!   attune-app --frame-probe OUT.jsonl
//!                                     record a meeting on fake engines that opens
//!                                     with 2,000 passages and keeps adding words;
//!                                     scroll it, log every frame to OUT.jsonl,
//!                                     print the report, quit
//!   attune-app --meeting-probe OUT.jsonl [SECONDS]
//!                                     record ATTUNE_AUDIO_FIXTURE on the real
//!                                     engines behind 2,000 passages of history,
//!                                     saving nothing;
//!                                     log every frame for SECONDS (90) while
//!                                     scripts/meeting-probe scrolls and clicks,
//!                                     print the report, quit
//!   attune-app --saved-probe OUT.jsonl [SECONDS]
//!                                     open a saved meeting of 2,000 passages
//!                                     (invented, in memory) at its end, scroll
//!                                     it as the frame probe does, log every frame to
//!                                     OUT.jsonl, print the report, quit; with
//!                                     SECONDS, scroll nothing and log for that
//!                                     long while scripts/jump-probe presses
//!   attune-app --snap out.png --scene recording
//!                                     any of Rune's headless flags (--tree, --script, ...)

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_agents::{
    Alerts, Ask, Coach, LiveMapper, MeetingMapper, ModelServer, Recall, Sentiment, ServerSettings,
    SpeakerNames, Synthesis,
};
use attune_app::call_prompt::{self, CallPromptUi};
use attune_app::call_watch::{self, CallWatcher};
use attune_app::capture::CaptureChoice;
use attune_app::engine_choice::EngineChoices;
use attune_app::engines;
use attune_app::formats_window::{self, FormatsUi};
use attune_app::import::Importer;
use attune_app::meeting_types::MeetingTypes;
use attune_app::meters::{Metered, Meters};
use attune_app::mini::{self, MiniUi};
use attune_app::models::{self, Downloads, LanguageModels};
use attune_app::next::NextMeeting;
use attune_app::notify::{self, Notifier};
use attune_app::probe::{self, History, PROBE_LIVE_PASSAGES, PROBE_PASSAGES, ScrollProbe};
use attune_app::rules::OwnRules;
use attune_app::scenes;
use attune_app::screen::{self, Ui, keys};
use attune_app::settings::{self, Settings};
use attune_app::settings_window::{self, SettingsUi};
use attune_app::shell::{self, Instance, StatusAction};
use attune_app::summary_formats::SummaryFormats;
use attune_app::terms::MeetingTerms;
use attune_app::types_window::{self, TypesUi};
use attune_app::updates::{self, Schedule, Updates, Version};
use attune_app::{TITLEBAR, spec};
use attune_asr::catalog;
use attune_asr::{EngineSettings, SpeechEngine};
use attune_audio::CaptureOptions;
use attune_core::clock::{self, Clock};
use attune_core::config::Config;
use attune_core::engine::{AudioSource, EngineError, TimedEvent};
use attune_core::fake::{FakeAudioSource, Pace, Scripted};
use attune_core::finish::{FinalPass, Finisher};
use attune_core::language::Language;
use attune_core::library::{Library, LibrarySnapshot, Roots};
use attune_core::session::{
    self, Command, EngineFactory, Engines, Phase, Recognizers, Saving, SessionHandle,
};
use attune_core::store::MeetingStore;
use attune_core::time::StreamTime;
use attune_diar::{SpeakerEngines, SpeakerFinalPass};
use rune::FrameOutcome;

/// How often the meeting library looks for changes it was not told about
/// (a meeting copied in from elsewhere); saves ask it to look at once.
const LIBRARY_INTERVAL: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    if matches!(rune::extra_args(), [flag] if flag == "--version") {
        println!("attune-app {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    rune::prewarm_gpu();
    if rune::is_headless() {
        rune::App::new(spec()).titlebar(TITLEBAR).run();
        return ExitCode::SUCCESS;
    }
    if let [flag, path, rest @ ..] = rune::extra_args()
        && flag == "--saved-probe"
        && rest.len() <= 1
    {
        let watch = match rest {
            [seconds] => match seconds.parse::<f64>().ok().filter(|s| *s > 0.0) {
                Some(seconds) => Some(seconds),
                None => {
                    eprintln!("attune-app: --saved-probe takes seconds, not {seconds:?}");
                    return ExitCode::FAILURE;
                }
            },
            _ => None,
        };
        return saved_probe(PathBuf::from(path), watch);
    }
    let mode = match parse_args(rune::extra_args()) {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("attune-app: {error}");
            return ExitCode::FAILURE;
        }
    };
    // One copy of the live app at a time. A probe opens a window of its own
    // and takes no lock.
    let _instance = match mode {
        Mode::Live => match shell::claim_single_instance() {
            Instance::Only(lock) => lock,
            Instance::AlreadyRunning => return ExitCode::SUCCESS,
        },
        Mode::FrameProbe(_) | Mode::MeetingProbe { .. } => None,
    };
    // Ensure early returns and main-thread panics still drain `QUIT` (which
    // holds an `Arc<ModelServer>` in a `static` that would otherwise never drop).
    let _drain_on_exit = DrainOnExit;
    let config = Config::from_env();
    let meters = Meters::new();
    // The meeting probe's history, and how far it moves live audio past it.
    let history = matches!(mode, Mode::MeetingProbe { .. }).then(|| History::new(PROBE_PASSAGES));
    let shift = history.as_ref().map_or(Duration::ZERO, History::shift);
    // The speaker engines, one per speaker model a meeting asks for, each
    // for the life of the app: the live meetings and the final pass share
    // them. Nothing loads yet.
    let speakers = SpeakerEngines::new(attune_diar::app_model, attune_diar::UNLOAD_AFTER);
    QUIT.free_speakers(speakers.clone());
    // Which models each role runs: the live app's saved choices; the
    // probes measure Automatic.
    let choices = match mode {
        Mode::Live => remembered_engines(),
        Mode::FrameProbe(_) | Mode::MeetingProbe { .. } => EngineChoices::default(),
    };
    // The live app keeps its meetings; a probe saves nothing.
    let keeping = match mode {
        Mode::Live => keep_meetings(&config, clock::system(), speakers.clone()),
        Mode::FrameProbe(_) | Mode::MeetingProbe { .. } => None,
    };
    // Which other apps' sound meetings record: the live app's saved choice;
    // the probes' default.
    let capture = match mode {
        Mode::Live => remembered_capture(),
        _ => CaptureChoice::default(),
    };
    // The terms for every meeting, the live app's saved ones, and each
    // project's from the library; none in a probe.
    let terms = match mode {
        Mode::Live => remembered_terms(keeping.as_ref().map(|k| k.library.clone())),
        _ => MeetingTerms::default(),
    };
    // The person's own alert rules: the live app's saved ones; none in a
    // probe.
    let own_rules = match mode {
        Mode::Live => remembered_rules(),
        _ => OwnRules::default(),
    };
    // The person's own meeting types: the live app's saved ones; none in a
    // probe.
    let meeting_types = match mode {
        Mode::Live => remembered_types(),
        _ => MeetingTypes::default(),
    };
    // The person's own summary formats: the live app's saved ones; none in a
    // probe.
    let summary_formats = match mode {
        Mode::Live => remembered_formats(),
        _ => SummaryFormats::default(),
    };
    // The new-meeting screen's title, project and switches.
    let next = match mode {
        Mode::Live => remembered_next(),
        _ => NextMeeting::default(),
    };
    let engines = match &mode {
        // The probe records a meeting that opens with the gate's 2,000
        // passages and keeps adding words while it scrolls, on audio from no
        // device.
        Mode::FrameProbe(_) => Ok(probe_engines(
            config.clone(),
            clock::system(),
            probe::probe_meeting(PROBE_PASSAGES, PROBE_LIVE_PASSAGES),
            meters.clone(),
        )),
        Mode::Live => live_engines(
            &config,
            meters.clone(),
            speakers.clone(),
            choices.clone(),
            keeping.as_ref().map(|k| k.saving.store.clone()),
            capture.clone(),
            terms.clone(),
            next.clone(),
        ),
        // The real engines on the fixture, behind the same 2,000 passages.
        Mode::MeetingProbe { .. } => {
            let Some(history) = history.clone() else {
                return ExitCode::FAILURE;
            };
            if config.audio_fixture.is_none() {
                eprintln!("attune-app: the meeting probe plays ATTUNE_AUDIO_FIXTURE; set it");
                return ExitCode::FAILURE;
            }
            live_engines(
                &config,
                meters.clone(),
                speakers.clone(),
                choices.clone(),
                None,
                capture.clone(),
                terms.clone(),
                next.clone(),
            )
            .map(|engines| history.before(engines))
        }
    };
    let engines = match engines {
        Ok(engines) => engines,
        Err(error) => {
            eprintln!("attune-app: {error}");
            return ExitCode::FAILURE;
        }
    };
    let (saving, library) = match keeping {
        Some(Keeping {
            saving,
            finisher,
            library,
        }) => {
            QUIT.stop_finishing(finisher);
            (Some(saving), Some(library))
        }
        None => (None, None),
    };
    let store = saving.as_ref().map(|saving| saving.store.clone());
    let finisher = saving.as_ref().and_then(|saving| saving.finisher.clone());
    // Imports make meetings in the same folder and hand them to the same
    // final pass.
    let importer = store.clone().and_then(|store| {
        match Importer::spawn(store, finisher.clone(), library.clone(), clock::system()) {
            Ok(importer) => {
                QUIT.stop_importing(importer.clone());
                importer.with_engines(choices.clone());
                Some(importer)
            }
            Err(error) => {
                eprintln!("attune-app: nothing can be imported: {error}");
                None
            }
        }
    });
    let session = match session::spawn(engines, saving) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("attune-app: could not start the session: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The live app downloads the meeting language's models from launch.
    let downloads = match mode {
        Mode::Live => {
            let language = remember_language(&session, &config);
            download_models(&config, choices.clone(), &session, language)
        }
        Mode::FrameProbe(_) | Mode::MeetingProbe { .. } => None,
    };
    if let Some(library) = &library {
        // A saved meeting is news to the library at once.
        let (latest, library) = (session.publisher().clone(), library.clone());
        session.publisher().subscribe(move || {
            if latest.latest().phase == Phase::Saved {
                library.refresh();
            }
        });
    }
    let mut ui = Ui::new(session.clone(), meters.clone());
    if let Some(library) = &library {
        // Move to Trash… puts a meeting in the person's Trash.
        ui = ui
            .with_library(library.clone())
            .with_trash(Arc::new(attune_app::shell::trash));
        // Send to Reminders, which marks what it sent through the library.
        if let Some(open) =
            attune_app::shell::reminder_store().filter(|_| matches!(mode, Mode::Live))
        {
            match attune_app::reminders::Reminders::spawn(open) {
                Ok(reminders) => ui = ui.with_reminders(reminders),
                Err(error) => eprintln!("attune-app: no Send to Reminders: {error}"),
            }
        }
    }
    // From Calendar on the new-meeting card, in the live app.
    if let Some(open) = attune_app::shell::event_store().filter(|_| matches!(mode, Mode::Live)) {
        match attune_app::events::Events::spawn(open) {
            Ok(events) => ui = ui.with_events(events),
            Err(error) => eprintln!("attune-app: no From Calendar: {error}"),
        }
    }
    // Notifications and the Dock's signals for the meetings the library
    // lists, in the live app.
    let notifications = match &mode {
        Mode::Live => {
            settings::path().map_or_else(notify::Setting::default, notify::Setting::saved_in)
        }
        _ => notify::Setting::default(),
    };
    let alert_notifications = match &mode {
        Mode::Live => {
            settings::path().map_or_else(notify::Setting::default, notify::Setting::alerts_saved_in)
        }
        _ => notify::Setting::default(),
    };
    let display_prefs = match &mode {
        Mode::Live => settings::path().map_or_else(
            settings::DisplayPrefs::default,
            settings::DisplayPrefs::saved_in,
        ),
        _ => settings::DisplayPrefs::default(),
    };
    let labs_prefs = match &mode {
        Mode::Live => settings::path()
            .map_or_else(settings::LabsPrefs::default, settings::LabsPrefs::saved_in),
        _ => settings::LabsPrefs::default(),
    };
    let detect_calls = match &mode {
        Mode::Live => settings::path()
            .map_or_else(call_watch::Setting::default, call_watch::Setting::saved_in),
        _ => call_watch::Setting::new(false),
    };
    let call_notice = if cfg!(target_os = "macos") {
        Some(match &mode {
            Mode::Live => settings::path().map_or_else(
                settings::CallNoticePrefs::default,
                settings::CallNoticePrefs::saved_in,
            ),
            _ => settings::CallNoticePrefs::default(),
        })
    } else {
        None
    };
    if let (Mode::Live, Some(_), Some(desktop)) = (&mode, &library, shell::desktop()) {
        let mut notifier = Notifier::new(desktop, notifications.clone())
            .with_alert_setting(alert_notifications.clone());
        if let Some(call_notice) = call_notice.clone() {
            notifier = notifier.with_call_notice(call_notice);
        }
        ui = ui.with_notifier(notifier);
    }
    if let Some(downloads) = downloads.clone() {
        ui = ui.with_downloads(downloads);
    }
    if let Some(importer) = &importer {
        ui = ui.with_importer(importer.clone());
        // Several recordings at once through the system's panel.
        if cfg!(target_os = "macos") {
            ui = ui.with_open_panel();
        }
    }
    if let Some(finisher) = &finisher {
        ui = ui
            .with_finisher(finisher)
            .with_transcribe_again(finisher.clone(), choices.clone());
    }
    // The live app maps its meetings, and matches their alerts, on the
    // built-in language model.
    let mut map = None;
    let mut coach_pub = None;
    let final_pass = finisher.as_ref().map(|f| f.progress().clone());
    let language_models = match mode {
        Mode::Live => remembered_language_model(&config),
        _ => None,
    };
    if let Mode::Live = mode {
        ui = match live_map(
            &config,
            &session,
            store,
            finisher,
            library.clone(),
            language_models.as_ref(),
            downloads.as_ref(),
            &labs_prefs,
        ) {
            Ok(LocalModels {
                mapper,
                alerts,
                recall,
                sentiment,
                speaker_names,
                coach,
                ask,
                synthesis,
                meeting_mapper,
            }) => {
                map = Some(mapper.publisher().clone());
                coach_pub = Some(coach.publisher().clone());
                let mut ui = ui
                    .with_live_map(mapper)
                    .with_alerts(alerts)
                    .with_recall(recall)
                    .with_sentiment(sentiment)
                    .with_speaker_names(speaker_names)
                    .with_coach(coach)
                    .with_ask(ask);
                if let Some(meeting_mapper) = meeting_mapper {
                    ui = ui.with_meeting_mapper(meeting_mapper);
                }
                match synthesis {
                    Some(synthesis) => {
                        if let Some(importer) = &importer {
                            importer.with_synthesis(synthesis.clone());
                        }
                        ui.with_synthesis(synthesis)
                    }
                    None => ui,
                }
            }
            Err(reason) => {
                eprintln!("attune-app: no Live Map: {reason}");
                ui.without_live_map(reason)
            }
        };
    }
    // Only macOS records other apps, so only there is there a choice.
    if cfg!(target_os = "macos") && matches!(mode, Mode::Live) {
        ui = ui.offering(capture.clone());
    }
    let ble_monitor = attune_app::biometrics::BleMonitor::new();
    let ble_store = config
        .meetings_folder()
        .map(attune_core::store::MeetingStore::new);
    if labs_prefs.biometrics() && matches!(mode, Mode::Live) {
        match &config.heart_rate_fixture {
            Some(path) => {
                let played = std::fs::read_to_string(path)
                    .map_err(|e| format!("{}: {e}", path.display()))
                    .and_then(|text| ble_monitor.play_fixture(&text));
                if let Err(reason) = played {
                    eprintln!("attune-app: no heart-rate fixture: {reason}");
                }
            }
            None => ble_monitor.set_enabled(true, labs_prefs.biometrics_device()),
        }
    }
    ui = ui
        .with_terms(terms.clone())
        .with_next(next.clone())
        .with_display(display_prefs.clone())
        .with_labs(labs_prefs.clone())
        .with_biometrics(ble_monitor.clone(), ble_store)
        .with_alert_rules(own_rules.clone())
        .with_meeting_types(meeting_types.clone())
        .with_summary_formats(summary_formats.clone());
    // The probes measure the default view, whatever the person chose.
    if let (Mode::Live, Some(path)) = (&mode, settings::path()) {
        ui = ui.with_settings(path);
    }
    // A probe runs without the status item.
    let probe = match &mode {
        Mode::Live => None,
        Mode::FrameProbe(path) => Some((path, ScrollProbe::default().ready_at(PROBE_PASSAGES))),
        // Ready once the first live words follow the history.
        Mode::MeetingProbe { log, seconds } => Some((
            log,
            ScrollProbe::watching(*seconds)
                .ready_at(history.as_ref().map_or(0, History::passages) + 1),
        )),
    };
    QUIT.watch(session.clone());
    let status_session = match probe {
        Some((path, scroll)) => {
            probe::log::configure(path.clone());
            if let Mode::MeetingProbe { .. } = mode {
                // From Record on: the log tells when recording began.
                probe::log::start_now();
            }
            ui.probe = Some(scroll);
            // The timeline drawn as in a mapped meeting.
            ui.probe_topics();
            // A session that can't take Start leaves the probe waiting; its
            // log then stays empty, which the report says.
            session.send(Command::Start).ok();
            None
        }
        None => Some(session),
    };

    let mut app = rune::App::new(spec()).titlebar(TITLEBAR);
    // The mini window, hidden until the title bar or the status item opens
    // it; Open Attune in it shows this window again. Its notes go to the
    // library; its activity reads the library, the final pass and the map.
    let mini = status_session.as_ref().map(|session| {
        let (session, main) = (session.clone(), app.handle());
        let library = library.clone();
        let coach_config = labs_prefs.coach_config_handle();
        let mini = rune::App::new(mini::spec()).init(move || {
            let mut mini = MiniUi::new(session, meters, move || main.open());
            if let Some(library) = library {
                mini = mini.with_library(library);
            }
            if let Some(final_pass) = final_pass {
                mini = mini.with_final_pass(final_pass);
            }
            if let Some(map) = map {
                mini = mini.with_live_map(map);
            }
            if let Some(coach_pub) = coach_pub {
                mini = mini.with_coach(coach_pub, coach_config);
            }
            mini
        });
        let (_, mini) =
            app.window(rune::WindowSpec::from_app("mini", mini).options(mini::window_options()));
        // The top right of the screen, under the menu bar.
        mini.place(
            rune::DisplayTarget::Primary,
            rune::OverlayPlacement::Edge {
                edge: rune::ScreenEdge::Top,
                margin: 44.0,
                align: rune::Align::End,
                inset: 20.0,
            },
        );
        mini
    });
    if let Some(mini) = &mini {
        let (opening, closing) = (mini.clone(), mini.clone());
        ui = ui.with_mini_window(move || opening.open(), move || closing.close());
    }
    // Background call detection and its floating offer banner, in the live app.
    let call_watcher = match (&mode, &status_session) {
        (Mode::Live, Some(session)) if cfg!(target_os = "macos") => {
            match CallWatcher::spawn(
                detect_calls.clone(),
                session.clone(),
                attune_audio::audio_processes,
            ) {
                Ok(watcher) => {
                    let watcher = Arc::new(watcher);
                    let (offers, session, capture, dismiss_watcher) = (
                        watcher.publisher(),
                        session.clone(),
                        capture.clone(),
                        watcher.clone(),
                    );
                    let prompt_app = rune::App::new(call_prompt::spec()).init(move || {
                        CallPromptUi::new(offers, session, capture, move || {
                            dismiss_watcher.dismiss();
                        })
                    });
                    let (_, prompt_win) = app.window(
                        rune::WindowSpec::from_app("call-prompt", prompt_app)
                            .options(call_prompt::window_options()),
                    );
                    prompt_win.place(
                        rune::DisplayTarget::Primary,
                        rune::OverlayPlacement::Edge {
                            edge: rune::ScreenEdge::Top,
                            margin: 44.0,
                            align: rune::Align::End,
                            inset: 20.0,
                        },
                    );
                    let offers = watcher.publisher();
                    let sub_offers = offers.clone();
                    offers.subscribe(move || {
                        if sub_offers.latest().offer.is_some() {
                            prompt_win.open();
                        } else {
                            prompt_win.close();
                        }
                    });
                    Some(watcher)
                }
                Err(error) => {
                    eprintln!("attune-app: call detection unavailable: {error}");
                    None
                }
            }
        }
        _ => None,
    };
    // Meeting Types, hidden until the app menu, Settings › General, or Edit
    // Meeting Types… opens it.
    let types_win = status_session.as_ref().map(|_| {
        let formats = summary_formats.clone();
        let types = rune::App::new(types_window::spec())
            .init(move || TypesUi::new(meeting_types, formats))
            .on_close(types_window::on_close)
            .on_quit(types_window::on_close)
            .window_options(
                rune::WindowOptions::default()
                    .visible(false)
                    .resizable(false),
            );
        let (_, types) = app.window(rune::WindowSpec::from_app("meeting-types", types));
        types
    });
    // Settings, hidden until the status item's or the app menu's Settings…
    // opens it.
    let settings_tab: Arc<Mutex<Option<settings_window::Tab>>> = Arc::new(Mutex::new(None));
    let settings = status_session.as_ref().map(|session| {
        let updates = check_for_updates();
        let (session, checks) = (session.clone(), updates.clone());
        let (choices, downloads) = (choices.clone(), downloads.clone());
        let (language_models, terms) = (language_models.clone(), terms.clone());
        let meetings_dir = config.meetings_folder();
        let requested_tab = settings_tab.clone();
        let open_types = types_win.clone();
        let quit_app = app.handle();
        let settings = rune::App::new(settings_window::spec())
            .init(move || {
                let mut ui = SettingsUi::new(session)
                    .with_notifications(notifications)
                    .with_alert_notifications(alert_notifications)
                    .with_detect_calls(detect_calls)
                    .with_next(next)
                    .with_display(display_prefs)
                    .with_labs(labs_prefs)
                    .with_requested_tab(requested_tab)
                    .with_biometrics(ble_monitor)
                    .with_rules(own_rules)
                    .with_terms(terms)
                    .with_engines(choices, downloads.clone())
                    .with_status_item_visible(shell::status_item_visible);
                if let Some(types) = open_types {
                    ui = ui.with_types_window(move || {
                        types.open();
                        types.focus();
                    });
                }
                if let Some(call_notice) = call_notice {
                    ui = ui.with_call_notice(call_notice);
                }
                if let Some(dir) = meetings_dir {
                    ui = ui.with_meetings_dir(dir);
                }
                if let Some(login) = shell::LaunchAtLogin::system() {
                    ui = ui.with_launch_at_login(login);
                }
                if let Some(models) = language_models {
                    ui = ui.with_language_model(models, downloads);
                }
                match checks {
                    Some(updates) => ui
                        .with_updates(updates)
                        .with_restart(move || quit_app.quit()),
                    None => ui,
                }
            })
            .on_close(settings_window::on_close)
            .on_quit(settings_window::on_close)
            .window_options(
                rune::WindowOptions::default()
                    .visible(false)
                    .resizable(false),
            );
        let (_, settings) = app.window(rune::WindowSpec::from_app("settings", settings));
        (settings, updates)
    });
    // Summary Formats, hidden until Edit Summary Formats… opens it.
    if let Some(types) = types_win {
        ui = ui.with_types_window(move || {
            types.open();
            types.focus();
        });
        let formats = rune::App::new(formats_window::spec())
            .init(move || FormatsUi::new(summary_formats))
            .on_close(formats_window::on_close)
            .on_quit(formats_window::on_close)
            .window_options(
                rune::WindowOptions::default()
                    .visible(false)
                    .resizable(false),
            );
        let (_, formats) = app.window(rune::WindowSpec::from_app("summary-formats", formats));
        ui = ui.with_formats_window(move || {
            formats.open();
            formats.focus();
        });
    }
    if let Some((settings, _)) = &settings {
        let open_settings = settings.clone();
        ui = ui.with_settings_window(move || {
            open_settings.open();
            open_settings.focus();
        });
        let open_coach = settings.clone();
        let target_tab = settings_tab.clone();
        ui = ui.with_coach_settings_window(move || {
            *target_tab.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(settings_window::Tab::LabsCoach);
            open_coach.open();
            open_coach.focus();
        });
        // A click on the Dock icon shows this window, whatever else shows
        // (`screen::on_reopen`).
        let main = app.handle();
        ui = ui.with_window(move || main.open());
        // The app menu's Settings… (⌘,) and Meeting Types… after About.
        app = app
            .menu_item(rune::MenuItem::separator())
            .menu_item(screen::settings_menu_item())
            .menu_item(screen::meeting_types_menu_item());
    }
    let mut app = app
        .init(move || ui)
        .on_reopen(screen::on_reopen)
        // Back from the Dock, it closes the mini window.
        .on_focus(screen::on_focus)
        // Quitting (the menu, ⌘Q, logout) stops the meeting and frees the
        // model before the process exits.
        .on_quit(|_, _| QUIT.run())
        .on_frame_encoded(|frame| {
            if frame.outcome() == FrameOutcome::Drawn {
                probe::log::frame(
                    frame.at(),
                    frame.started(),
                    frame.presents_at(),
                    frame.refresh_hz(),
                );
            }
        })
        .on_frame_drawn(move |rt| {
            let ui = &rt.state;
            // Live words, past the history, while the transcript follows them.
            let words = ui
                .snapshot
                .passages
                .last()
                .filter(|passage| !ui.is_away() && passage.end.since(StreamTime::ZERO) > shift)
                .map(|passage| (passage.end.since(StreamTime::ZERO) - shift).as_secs_f64());
            probe::log::drawn(
                ui.scroll_at().offset,
                rune::last_input(),
                ui.snapshot.phase == Phase::Recording,
                words,
            );
        });
    if let (Some(session), Some((settings, updates))) = (status_session, settings) {
        if shell::HAS_STATUS_ITEM {
            // Closing the window hides it; the status item brings it back.
            app = app.keep_running();
        }
        let handle = app.handle();
        // The status item waits for the window's first frame.
        app = app.on_ready(move |_| {
            let (session, config, actions) = (session.clone(), config.clone(), handle.clone());
            let (settings, updates) = (settings.clone(), updates.clone());
            handle.update_if(move |_, _| {
                // The menu bar is there by now: About, Hide and Quit name
                // the app as its bundle does.
                shell::name_app_menu();
                install_status_item(session, config, actions, settings, updates);
                false
            });
        });
    }
    app.run();
    // A loop that ended without the quit hook still drains.
    QUIT.run();
    drop(call_watcher);
    drop(library);
    ExitCode::SUCCESS
}

/// The saved probe: the `saved-long` scene's meeting in a window of its
/// own, scrolled by the frame probe's script, or for `watch` seconds by
/// whoever presses. No session, library or model: the meeting is already
/// read, as the library hands it to the window.
fn saved_probe(log: PathBuf, watch: Option<f64>) -> ExitCode {
    let meeting = scenes::saved_long();
    // At its end, so the script glides as it does over the live meeting.
    let last = meeting.passages().last().map(|passage| passage.id);
    let mut ui = scenes::initial();
    ui.show_library(LibrarySnapshot::of(vec![meeting]));
    ui.open_meeting(scenes::meetings::LONG, last);
    let script = watch.map_or_else(ScrollProbe::default, ScrollProbe::watching);
    ui.probe = Some(
        script
            .scrolling(keys::MEETING_TRANSCRIPT)
            .ready_at(PROBE_PASSAGES),
    );
    probe::log::configure(log);
    rune::App::new(spec())
        .titlebar(TITLEBAR)
        .init(move || ui)
        .on_frame_encoded(|frame| {
            if frame.outcome() == FrameOutcome::Drawn {
                probe::log::frame(
                    frame.at(),
                    frame.started(),
                    frame.presents_at(),
                    frame.refresh_hz(),
                );
            }
        })
        .on_frame_drawn(|rt| {
            probe::log::drawn(rt.state.scroll_at().offset, rune::last_input(), false, None);
        })
        .run();
    ExitCode::SUCCESS
}

/// Starts the session in the language the person chose last
/// (`settings.json`), else the system's, and saves each choice they make
/// after. The session holds the language; the window changes it between
/// meetings with `Command::SetLanguage`. Returns the language it starts in.
fn remember_language(session: &SessionHandle, config: &Config) -> Language {
    let path = settings::path();
    let saved = path.as_deref().map(Settings::load).unwrap_or_default();
    let language = saved.meeting_language(shell::system_locale(config).as_deref());
    session.send(Command::SetLanguage(language)).ok();
    let Some(path) = path else {
        return language;
    };
    let publisher = session.publisher().clone();
    // The language last saved or started with: the system's language is not
    // saved as a choice until the person changes it.
    let current = Mutex::new(language);
    session.publisher().subscribe(move || {
        let language = publisher.latest().language;
        let mut current = current.lock().unwrap_or_else(|e| e.into_inner());
        if *current != language {
            *current = language;
            if let Err(error) = Settings::update(&path, |s| s.language = Some(language)) {
                eprintln!(
                    "attune-app: could not save the meeting language in {}: {error}",
                    path.display()
                );
            }
        }
    });
    language
}

/// Downloads the models meetings in `language` need with the person's
/// `choices`, from launch, in the background, and those of each language
/// the person chooses after ([`Downloads`]), and settles a choice waiting
/// for its download as it progresses. `None`, with a message, when there is
/// no models folder: meetings then download at Record, as before.
fn download_models(
    config: &Config,
    choices: EngineChoices,
    session: &SessionHandle,
    language: Language,
) -> Option<Downloads> {
    let downloads = catalog::models_dir(config.models_dir.as_deref())
        .map_err(|error| error.0)
        .and_then(|directory| {
            Downloads::spawn(directory, choices.clone()).map_err(|e| e.to_string())
        });
    let downloads = match downloads {
        Ok(downloads) => downloads,
        Err(error) => {
            eprintln!("attune-app: models will download at Record: {error}");
            return None;
        }
    };
    let settling = downloads.clone();
    downloads.subscribe(move || choices.settle(&settling));
    downloads.want(language);
    let (publisher, wanting) = (session.publisher().clone(), downloads.clone());
    let wanted = Mutex::new(language);
    session.publisher().subscribe(move || {
        let language = publisher.latest().language;
        let mut wanted = wanted.lock().unwrap_or_else(|e| e.into_inner());
        if *wanted != language {
            *wanted = language;
            wanting.want(language);
        }
    });
    Some(downloads)
}

/// The Live Map on the built-in language model: the app's one
/// `llama-server` (`attune_agents::ModelServer`, stopped at quit) and the
/// thread that maps each meeting the session records, on the model the
/// person picked or Automatic chose ([`LanguageModels`]), saving each meeting's
/// topics in its package in `store`. With a store, also the synthesis that
/// writes each meeting's outcomes and summary once `finisher` has saved
/// its final transcript, and picks up those a quit cut short; and the
/// thread that matches each meeting's alert rules, saving its alerts
/// in its package; and Map Meeting, for a saved meeting no Live Map
/// heard. An error, for
/// the side panel to show, when no server can run here: meetings record as
/// before.
#[allow(
    clippy::too_many_arguments,
    reason = "the live-map subsystems, each named"
)]
fn live_map(
    config: &Config,
    session: &SessionHandle,
    store: Option<MeetingStore>,
    finisher: Option<Finisher>,
    library: Option<Library>,
    language_models: Option<&LanguageModels>,
    downloads: Option<&Downloads>,
    labs: &settings::LabsPrefs,
) -> Result<LocalModels, String> {
    let model = language_models
        .map(LanguageModels::chosen)
        .ok_or("there is no models folder")?;
    let log = settings::path()
        .and_then(|path| Some(path.parent()?.to_path_buf()))
        .unwrap_or_else(std::env::temp_dir)
        .join("llama-server.log");
    let mut settings = ServerSettings::from_config(config, log).map_err(|e| e.to_string())?;
    settings.decision_parallel =
        attune_agents::decision_parallel_for_memory(models::physical_memory());
    let server = Arc::new(ModelServer::new(settings));
    QUIT.stop_model_server(server.clone());
    let synthesis = match &store {
        Some(store) => {
            let mut synthesis = Synthesis::spawn(
                server.clone(),
                model.clone(),
                store.clone(),
                clock::system(),
            )
            .map_err(|e| e.to_string())?;
            // A meeting in a project is summed up with what its project's
            // earlier meetings came to.
            if let Some(library) = library {
                synthesis = synthesis.with_project_briefs(move |meeting| {
                    library.publisher().latest().project_brief(meeting)
                });
            }
            if let Some(downloads) = downloads {
                synthesis = downloads.connect_synthesis(&server, synthesis);
            }
            synthesis = synthesis.with_speaker_names(labs.speaker_names_flag());
            QUIT.stop_synthesis(synthesis.clone());
            if let Some(finisher) = &finisher {
                let after = synthesis.clone();
                finisher.on_saved(move |id| after.finalized(id));
            }
            let due = synthesis.recover();
            if !due.is_empty() {
                eprintln!(
                    "attune-app: writing the outcomes of {} meeting(s) a quit cut short",
                    due.len()
                );
            }
            Some(synthesis)
        }
        None => None,
    };
    let meeting_mapper = store
        .as_ref()
        .map(|store| MeetingMapper::new(server.clone(), model.clone(), store.clone()));
    let batcher = attune_agents::LiveBatcher::new(server.clone());
    let alerts = Alerts::spawn_with_batcher(
        session.publisher(),
        server.clone(),
        batcher.clone(),
        store.clone(),
    )
    .map_err(|e| e.to_string())?;
    let recall = Recall::spawn_with_batcher(
        session.publisher(),
        server.clone(),
        batcher.clone(),
        store.clone(),
        labs.recall_flag(),
        labs.context_folders_handle(),
    )
    .map_err(|e| e.to_string())?;
    let sentiment = Sentiment::spawn_with_batcher(
        session.publisher(),
        server.clone(),
        batcher.clone(),
        store.clone(),
        labs.sentiment_flag(),
    )
    .map_err(|e| e.to_string())?;
    let speaker_names = SpeakerNames::spawn_with_batcher(
        session.publisher(),
        server.clone(),
        batcher.clone(),
        labs.speaker_names_flag(),
    )
    .map_err(|e| e.to_string())?;
    let coach = Coach::spawn_with_batcher(
        session.publisher(),
        server.clone(),
        batcher.clone(),
        labs.coach_flag(),
        labs.coach_config_handle(),
    )
    .map_err(|e| e.to_string())?;
    let ask = Ask::spawn(server.clone(), store.clone(), labs.context_folders_handle())
        .map_err(|e| e.to_string())?;
    let mapper = LiveMapper::spawn_with_batcher(
        session.publisher(),
        attune_agents::Model {
            server,
            timing: attune_agents::Timing::default(),
        },
        batcher,
        store,
        synthesis.clone(),
    )
    .map_err(|e| e.to_string())?;
    Ok(LocalModels {
        mapper,
        alerts,
        recall,
        sentiment,
        speaker_names,
        coach,
        ask,
        synthesis,
        meeting_mapper,
    })
}

/// What runs on the built-in local models ([`live_map`]).
struct LocalModels {
    mapper: LiveMapper,
    alerts: Alerts,
    recall: Recall,
    sentiment: Sentiment,
    speaker_names: SpeakerNames,
    coach: Coach,
    ask: Ask,
    /// With a meetings folder only.
    synthesis: Option<Synthesis>,
    meeting_mapper: Option<MeetingMapper>,
}

/// What keeps the live app's meetings: the meetings folder, the final pass
/// on its own thread, and the meeting library.
struct Keeping {
    saving: Saving,
    finisher: Finisher,
    library: Library,
}

/// Opens the meetings folder, starts the final pass (the speech and speaker
/// models each meeting recorded, downloaded on first use, the speaker
/// model on its engine in `speakers`, over the whole recording) and the
/// library, and queues the recovery of any meeting a crash interrupted.
/// `None`, with a message, when there is nowhere to keep meetings: the app
/// still records, without saving.
fn keep_meetings(
    config: &Config,
    clock: Arc<dyn Clock>,
    speakers: SpeakerEngines,
) -> Option<Keeping> {
    let fail = |what: &str, error: &dyn std::fmt::Display| {
        eprintln!("attune-app: meetings will not be saved: {what}: {error}");
    };
    let Some(folder) = config.meetings_folder() else {
        fail("no meetings folder", &"set ATTUNE_MEETINGS_DIR");
        return None;
    };
    let models = match catalog::models_dir(config.models_dir.as_deref()) {
        Ok(models) => models,
        Err(error) => {
            fail("no models folder", &error);
            return None;
        }
    };
    let store = MeetingStore::new(&folder);
    let pass = FinalPass {
        words: Box::new(attune_asr::FinalPass::new(models, true)),
        speakers: Some(Box::new(SpeakerFinalPass::new(speakers))),
    };
    let finisher = match Finisher::spawn(store.clone(), pass, clock.clone()) {
        Ok(finisher) => finisher,
        Err(error) => {
            fail("could not start the final pass", &error);
            return None;
        }
    };
    let roots = Roots {
        meetings: folder,
        swift: config.swift_meetings_folder(),
    };
    let library = match Library::spawn(roots, LIBRARY_INTERVAL, clock.clone()) {
        Ok(library) => library,
        Err(error) => {
            fail("could not start the meeting library", &error);
            return None;
        }
    };
    let refresh = library.clone();
    finisher.on_saved(move |_| refresh.refresh());
    let recovering = finisher.recover();
    if !recovering.is_empty() {
        eprintln!(
            "attune-app: recovering {} interrupted meeting(s) from their audio",
            recovering.len()
        );
    }
    Some(Keeping {
        saving: Saving {
            store,
            finisher: Some(finisher.clone()),
            clock,
        },
        finisher,
        library,
    })
}

/// The real engines: a speech engine thread for the life of the app, whose
/// model loads and warms when the first meeting prepares and stays loaded
/// between meetings, recording into `store`'s packages when there is one.
#[allow(clippy::too_many_arguments, reason = "the app's engines, each named")]
fn live_engines(
    config: &Config,
    meters: Meters,
    speakers: SpeakerEngines,
    choices: EngineChoices,
    store: Option<MeetingStore>,
    capture: CaptureChoice,
    terms: MeetingTerms,
    next: NextMeeting,
) -> Result<EngineFactory, String> {
    let clock = clock::system();
    let models = catalog::models_dir(config.models_dir.as_deref()).map_err(|e| e.0)?;
    // One engine per track: an engine serves one live stream at a time.
    // The system audio's loads its model only when a meeting records a call.
    let speech =
        SpeechEngine::spawn(EngineSettings::new(models.clone()), clock.clone()).map_err(|e| e.0)?;
    QUIT.free(speech.clone());
    let system_speech =
        SpeechEngine::spawn(EngineSettings::new(models), clock.clone()).map_err(|e| e.0)?;
    QUIT.free(system_speech.clone());
    Ok(engines::live(
        config.clone(),
        clock,
        speech,
        system_speech,
        speakers,
        choices,
        meters,
        store,
        capture,
        terms,
        next,
    ))
}

/// The terms for every meeting as the person last typed them
/// (`settings.json`), saving each change they make after, and each
/// project's as `library` has it.
fn remembered_terms(library: Option<Library>) -> MeetingTerms {
    let Some(path) = settings::path() else {
        return MeetingTerms::default();
    };
    let terms = MeetingTerms::new(Settings::load(&path).global_terms).saving(move |terms| {
        let terms = terms.clone();
        if let Err(error) = Settings::update(&path, |s| s.global_terms = terms) {
            eprintln!(
                "attune-app: could not save the terms in {}: {error}",
                path.display()
            );
        }
    });
    match library {
        Some(library) => terms.with_projects(move |id| {
            let latest = library.publisher().latest();
            let project = latest.projects.iter().find(|p| p.id == id)?;
            Some(project.terms.clone())
        }),
        None => terms,
    }
}

/// The built-in language model the person picked (`settings.json`), else
/// Automatic for this computer's memory, saving each pick they make after.
/// `None`, with a message, without a models folder.
fn remembered_language_model(config: &Config) -> Option<LanguageModels> {
    let directory = match catalog::models_dir(config.models_dir.as_deref()) {
        Ok(directory) => directory,
        Err(error) => {
            eprintln!("attune-app: no language model: {}", error.0);
            return None;
        }
    };
    let path = settings::path();
    let picked = path
        .as_deref()
        .and_then(|path| Settings::load(path).language_model);
    let models = LanguageModels::new(directory, models::physical_memory(), picked.as_deref());
    Some(match path {
        Some(path) => models.saving(move |picked| {
            let picked = picked.map(|model| model.id().to_string());
            if let Err(error) = Settings::update(&path, |s| s.language_model = picked) {
                eprintln!(
                    "attune-app: could not save the language model in {}: {error}",
                    path.display()
                );
            }
        }),
        None => models,
    })
}

/// The person's own alert rules as they last wrote them
/// (`settings.json`), saving each change they make after.
fn remembered_rules() -> OwnRules {
    let Some(path) = settings::path() else {
        return OwnRules::default();
    };
    OwnRules::new(Settings::load(&path).alert_rules).saving(move |rules| {
        let rules = rules.to_vec();
        if let Err(error) = Settings::update(&path, |s| s.alert_rules = rules) {
            eprintln!(
                "attune-app: could not save the alert rules in {}: {error}",
                path.display()
            );
        }
    })
}

/// The person's own meeting types as they last made them
/// (`settings.json`), saving each change they make after.
fn remembered_types() -> MeetingTypes {
    let Some(path) = settings::path() else {
        return MeetingTypes::default();
    };
    MeetingTypes::new(Settings::load(&path).meeting_types).saving(move |own| {
        let own = own.to_vec();
        if let Err(error) = Settings::update(&path, |s| s.meeting_types = own) {
            eprintln!(
                "attune-app: could not save the meeting types in {}: {error}",
                path.display()
            );
        }
    })
}

/// The person's own summary formats as they last made them
/// (`settings.json`), saving each change they make after.
fn remembered_formats() -> SummaryFormats {
    let Some(path) = settings::path() else {
        return SummaryFormats::default();
    };
    SummaryFormats::new(Settings::load(&path).summary_formats).saving(move |own| {
        let own = own.to_vec();
        if let Err(error) = Settings::update(&path, |s| s.summary_formats = own) {
            eprintln!(
                "attune-app: could not save the summary formats in {}: {error}",
                path.display()
            );
        }
    })
}

/// The new-meeting screen's Live Map switch as the person last set it
/// (`settings.json`), saving each change they make after.
fn remembered_next() -> NextMeeting {
    let Some(path) = settings::path() else {
        return NextMeeting::default();
    };
    let saved = Settings::load(&path);
    NextMeeting::new(saved.live_map.unwrap_or(true)).saving(move |live_map| {
        let saved = Settings::update(&path, |s| s.live_map = Some(live_map));
        if let Err(error) = saved {
            eprintln!(
                "attune-app: could not save the new-meeting Live Map switch in {}: {error}",
                path.display()
            );
        }
    })
}

/// The speech and speaker models the person chose (`settings.json`), else
/// Automatic, saving each choice once it takes effect.
fn remembered_engines() -> EngineChoices {
    let Some(path) = settings::path() else {
        return EngineChoices::default();
    };
    let choices = EngineChoices::read(&Settings::load(&path));
    for fallback in choices.fallbacks() {
        eprintln!("attune-app: {}", fallback.note());
    }
    choices.saving(move |change| {
        if let Err(error) = Settings::update(&path, |s| change(s)) {
            eprintln!(
                "attune-app: could not save the engine choices in {}: {error}",
                path.display()
            );
        }
    })
}

/// The capture the person chose last (`settings.json`), else the
/// platform's default, saving each choice they make after.
fn remembered_capture() -> CaptureChoice {
    let Some(path) = settings::path() else {
        return CaptureChoice::default();
    };
    let saved = Settings::load(&path).system_audio;
    let choice = saved.map(CaptureChoice::new).unwrap_or_default();
    choice.saving(move |system_audio| {
        if let Err(error) = Settings::update(&path, |s| s.system_audio = Some(system_audio)) {
            eprintln!(
                "attune-app: could not save the capture choice in {}: {error}",
                path.display()
            );
        }
    })
}

/// What quitting must finish first before the process ends: the
/// meeting under way stops and saves, so its audio file is complete and
/// closed; the final pass and the outcomes being written stop (the next
/// launch recovers what they had left);
/// and the speech and speaker engines free their models, since ggml's Metal device
/// aborts at `exit` while a model is still loaded. Once capture and the engine
/// have stopped, Attune has no native threads left running.
struct Quit(Mutex<Option<Drain>>);

#[derive(Default)]
struct Drain {
    session: Option<SessionHandle>,
    importer: Option<Importer>,
    finisher: Option<Finisher>,
    speech: Vec<SpeechEngine>,
    speakers: Option<SpeakerEngines>,
    synthesis: Option<Synthesis>,
    model_server: Option<Arc<ModelServer>>,
}

/// How long quitting waits for the meeting to stop.
const QUIT_DEADLINE: Duration = Duration::from_secs(5);

static QUIT: Quit = Quit(Mutex::new(None));

/// Runs `QUIT.run()` on any exit from `main()`, including early returns and
/// panic unwinds, so `llama-server` and the engines do not outlive the app.
struct DrainOnExit;

impl Drop for DrainOnExit {
    fn drop(&mut self) {
        QUIT.run();
    }
}

impl Quit {
    fn with(&self, change: impl FnOnce(&mut Drain)) {
        let mut drain = self.0.lock().unwrap_or_else(|e| e.into_inner());
        change(drain.get_or_insert_with(Drain::default));
    }

    /// Quitting frees `speech`'s model.
    fn free(&self, speech: SpeechEngine) {
        self.with(|drain| drain.speech.push(speech));
    }

    /// Quitting frees the speaker engines' models.
    fn free_speakers(&self, speakers: SpeakerEngines) {
        self.with(|drain| drain.speakers = Some(speakers));
    }

    /// Quitting stops an import between blocks; a meeting it made is
    /// finished at the next launch.
    fn stop_importing(&self, importer: Importer) {
        self.with(|drain| drain.importer = Some(importer));
    }

    /// Quitting stops the final pass and frees its model.
    fn stop_finishing(&self, finisher: Finisher) {
        self.with(|drain| drain.finisher = Some(finisher));
    }

    /// Quitting stops the outcomes being written; the next launch writes
    /// them.
    fn stop_synthesis(&self, synthesis: Synthesis) {
        self.with(|drain| drain.synthesis = Some(synthesis));
    }

    /// Quitting stops `llama-server`, which would otherwise outlive the
    /// app.
    fn stop_model_server(&self, server: Arc<ModelServer>) {
        self.with(|drain| drain.model_server = Some(server));
    }

    /// Quitting stops `session`'s meeting.
    fn watch(&self, session: SessionHandle) {
        self.with(|drain| drain.session = Some(session));
    }

    /// Runs once, whichever quit path gets here first.
    fn run(&self) {
        let drain = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(Drain {
            session,
            importer,
            finisher,
            speech,
            speakers,
            synthesis,
            model_server,
        }) = drain
        else {
            return;
        };
        if let Some(session) = session {
            stop_meeting(&session);
        }
        // Before the final pass it hands meetings to.
        if let Some(importer) = importer {
            importer.stop();
        }
        if let Some(finisher) = finisher {
            finisher.stop();
        }
        for speech in speech {
            speech.shut_down();
        }
        if let Some(speakers) = speakers {
            speakers.shut_down();
        }
        if let Some(synthesis) = synthesis {
            synthesis.stop();
        }
        if let Some(server) = model_server {
            server.shutdown();
        }
    }
}

/// Stops the meeting under way and waits, at most [`QUIT_DEADLINE`], until
/// it is no longer active: capture stopped, the workers flushed, the audio
/// file finished.
fn stop_meeting(session: &SessionHandle) {
    let publisher = session.publisher();
    if !publisher.latest().phase.is_active() {
        return;
    }
    let (woke, wakes) = mpsc::channel();
    publisher.subscribe(move || {
        // Quitting may have given up waiting; then nobody needs the wake.
        woke.send(()).ok();
    });
    if session.send(Command::Stop).is_err() {
        return;
    }
    let clock = clock::system();
    let deadline = clock.now() + QUIT_DEADLINE;
    while publisher.latest().phase.is_active() {
        let left = deadline.saturating_duration_since(clock.now());
        if left.is_zero() || wakes.recv_timeout(left).is_err() {
            eprintln!("attune-app: quit before the meeting finished stopping");
            return;
        }
    }
}

/// The menu bar item: its title follows the session's phase, its menu shows
/// the phase and any refused permission each time it opens, and its entries
/// drive the session and the window.
fn install_status_item(
    session: SessionHandle,
    config: Config,
    window: rune::AppHandle<Ui>,
    settings: rune::WindowHandle,
    updates: Option<Updates>,
) {
    let publisher = session.publisher().clone();
    // The title follows every publication on the main thread, whether or not
    // the window is open (its `poll` runs only while it is).
    let (latest, main) = (publisher.clone(), window.clone());
    publisher.subscribe(move || {
        let latest = latest.clone();
        main.update_if(move |_, _| {
            shell::phase_changed(&latest.latest().phase);
            false
        });
    });
    let app = shell::app_name();
    let menu_updates = updates.clone();
    let menu = Box::new(move || {
        shell::menu(
            &publisher.latest().phase,
            &shell::permissions(&config),
            menu_updates.as_ref().map(Updates::status).as_ref(),
            &app,
        )
    });
    let act = Box::new(move |action: StatusAction| match action {
        // A stopped session can't answer; the menu shows its last phase.
        StatusAction::Record => drop(session.send(Command::Start)),
        StatusAction::Stop => drop(session.send(Command::Stop)),
        StatusAction::ShowWindow => window.open(),
        // Through the window, whose title bar then shows it open.
        StatusAction::ShowMiniWindow => window.update_if(|ui, tx| {
            ui.open_mini(tx);
            true
        }),
        StatusAction::ShowSettings => {
            settings.open();
            settings.focus();
        }
        StatusAction::OpenSettings(permission) => shell::open_settings(permission),
        StatusAction::InstallUpdate => {
            if let Some(updates) = &updates {
                let (publisher, quit) = (session.publisher().clone(), window.clone());
                updates.install(
                    move || publisher.latest().phase.is_active(),
                    move || quit.quit(),
                );
            }
        }
        StatusAction::SkipUpdate => {
            if let Some(updates) = &updates {
                updates.skip();
            }
        }
        // Settings says how it went.
        StatusAction::CheckForUpdates => {
            if let Some(updates) = &updates {
                updates.check_now();
                settings.open();
                settings.focus();
            }
        }
        StatusAction::OpenReleasePage => {
            if let Some(release) = updates.as_ref().and_then(|u| u.status().available) {
                shell::open_url(&release.page);
            }
        }
        StatusAction::Quit => window.quit(),
    });
    if let Err(error) = shell::install(menu, act) {
        eprintln!("attune-app: no menu bar item: {error}");
    }
}

/// The update check, in a build that names its releases repository
/// (`updates::RELEASES_REPO`); first, the copy an earlier update replaced
/// goes.
fn check_for_updates() -> Option<Updates> {
    updates::finish_on_launch();
    let repo = updates::RELEASES_REPO.filter(|repo| !repo.is_empty())?;
    let current = Version::parse(updates::CURRENT)?;
    let feed = updates::feed_url(repo);
    match Updates::spawn(
        feed,
        current,
        settings::path(),
        Schedule::DAILY,
        clock::system(),
    ) {
        Ok(updates) => Some(updates),
        Err(error) => {
            eprintln!("attune-app: no update check: {error}");
            None
        }
    }
}

/// What this run is.
enum Mode {
    /// The app.
    Live,
    /// The frame probe on fake engines, logging to this file.
    FrameProbe(PathBuf),
    /// The meeting probe on the real engines, logging to `log` for `seconds`.
    MeetingProbe { log: PathBuf, seconds: f64 },
}

/// The meeting probe's default length once ready.
const MEETING_PROBE_SECONDS: f64 = 90.0;

/// The app's own flags; Rune takes its own first.
fn parse_args(args: &[String]) -> Result<Mode, String> {
    match args {
        [] => Ok(Mode::Live),
        [flag, path] if flag == "--frame-probe" => Ok(Mode::FrameProbe(PathBuf::from(path))),
        [flag, path, rest @ ..] if flag == "--meeting-probe" && rest.len() <= 1 => {
            let seconds = match rest {
                [seconds] => seconds
                    .parse::<f64>()
                    .ok()
                    .filter(|seconds| *seconds > 0.0)
                    .ok_or_else(|| format!("--meeting-probe takes seconds, not {seconds:?}"))?,
                _ => MEETING_PROBE_SECONDS,
            };
            Ok(Mode::MeetingProbe {
                log: PathBuf::from(path),
                seconds,
            })
        }
        other => Err(format!("unknown arguments {other:?}; see the README")),
    }
}

/// The probe's meetings: the WAV fixture when one is set, else silence (it
/// never opens a device, so it records nobody and asks for nothing), and the
/// scripted `events`, with the speech worker metering the audio for the
/// window's level and clock.
fn probe_engines(
    config: Config,
    clock: Arc<dyn Clock>,
    events: Vec<TimedEvent>,
    meters: Meters,
) -> EngineFactory {
    Box::new(
        move |_meeting, _language, _recording| -> Result<Engines, EngineError> {
            let source: Box<dyn AudioSource> = match config.audio_fixture {
                Some(_) => Box::new(attune_audio::open(
                    &config,
                    clock.clone(),
                    &CaptureOptions::default(),
                )?),
                None => Box::new(FakeAudioSource::new(Pace::RealTime, clock.clone())),
            };
            Ok(Engines {
                audio: source,
                speech: Recognizers::Microphone(Box::new(Metered::new(
                    Box::new(Scripted::speech(&events)),
                    meters.clone(),
                ))),
                speaker: Box::new(Scripted::speaker(&events)),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            })
        },
    )
}
