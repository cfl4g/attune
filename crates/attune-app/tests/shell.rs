//! The desktop shell as a person meets it: the status item's menu for each
//! session phase and permission state, the reason a recording can't start,
//! and the lock that keeps one copy running. The menu is the list
//! `macos.rs` draws, so these read exactly the lines a person sees.

use attune_app::instance::{self, LockError};
use attune_app::permissions::{Access, Blocked, Permission, Permissions};
use attune_app::settings;
use attune_app::shell::{self, MenuEntry, StatusAction};
use attune_audio::SystemAudio;
use attune_core::config::Config;
use attune_core::session::Phase;

const APP: &str = "Attune";

/// The menu as lines: a title with its action, or "—" for a separator.
fn lines(phase: &Phase, permissions: &Permissions) -> Vec<(String, Option<StatusAction>)> {
    shell::menu(phase, permissions, None, APP)
        .into_iter()
        .map(|entry| match entry {
            MenuEntry::Item { title, action } => (title, action),
            MenuEntry::Separator => ("—".to_owned(), None),
        })
        .collect()
}

fn line(title: &str, action: Option<StatusAction>) -> (String, Option<StatusAction>) {
    (title.to_owned(), action)
}

fn with(microphone: Access, system_audio: Access) -> Permissions {
    Permissions {
        microphone,
        system_audio,
    }
}

#[test]
fn menu_idle_offers_start_show_and_quit() {
    assert_eq!(
        lines(&Phase::Idle, &Permissions::GRANTED),
        vec![
            line("Ready", None),
            line("Start Recording", Some(StatusAction::Record)),
            line("—", None),
            line("Show", Some(StatusAction::ShowWindow)),
            line("Show Mini Window", Some(StatusAction::ShowMiniWindow)),
            line("Settings…", Some(StatusAction::ShowSettings)),
            line("—", None),
            line("Quit", Some(StatusAction::Quit)),
        ]
    );
}

#[test]
fn menu_meeting_under_way_offers_stop_under_its_phase() {
    for phase in [Phase::Preparing, Phase::Recording, Phase::Paused] {
        let menu = lines(&phase, &Permissions::GRANTED);
        assert_eq!(menu[0], line(phase.title(), None), "{phase:?}");
        assert_eq!(
            menu[1],
            line("Stop Recording", Some(StatusAction::Stop)),
            "{phase:?}"
        );
    }
}

#[test]
fn menu_while_finishing_shows_stop_dimmed() {
    for phase in [Phase::Stopping, Phase::Finalizing] {
        let menu = lines(&phase, &Permissions::GRANTED);
        assert_eq!(menu[1], line("Stop Recording", None), "{phase:?}");
    }
}

#[test]
fn menu_after_saved_offers_start_again() {
    let menu = lines(&Phase::Saved, &Permissions::GRANTED);
    assert_eq!(menu[0], line("Saved", None));
    assert_eq!(menu[1], line("Start Recording", Some(StatusAction::Record)));
}

#[test]
fn menu_after_a_refused_microphone_says_why_and_where_to_fix_it() {
    // What a person sees after pressing Record with the microphone refused:
    // the session failed with the gate's reason, and the menu reads the
    // refusal fresh as it opens.
    let reason = Blocked::Denied(Permission::Microphone).message(APP);
    let menu = lines(
        &Phase::Failed(reason),
        &with(Access::Denied, Access::Granted),
    );
    assert_eq!(
        menu,
        vec![
            line(
                "Failed: Attune can't use the microphone. Allow it in System Settings › \
                 Privacy & Security › Microphone, then press Record again.",
                None
            ),
            line("Start Recording", Some(StatusAction::Record)),
            line("—", None),
            line("Show", Some(StatusAction::ShowWindow)),
            line("Show Mini Window", Some(StatusAction::ShowMiniWindow)),
            line("Settings…", Some(StatusAction::ShowSettings)),
            line("—", None),
            line("Microphone access is off", None),
            line(
                "Open Microphone Settings…",
                Some(StatusAction::OpenSettings(Permission::Microphone))
            ),
            line("—", None),
            line("Quit", Some(StatusAction::Quit)),
        ]
    );
}

#[test]
fn menu_lists_each_refused_permission_in_order() {
    let menu = lines(&Phase::Idle, &with(Access::Denied, Access::Denied));
    let notes: Vec<_> = menu.iter().map(|(title, _)| title.as_str()).collect();
    assert_eq!(
        notes[7..13],
        [
            "Microphone access is off",
            "Open Microphone Settings…",
            "—",
            "System audio access is off",
            "Open Screen & System Audio Recording Settings…",
            "—",
        ]
    );
    assert_eq!(
        menu[11].1,
        Some(StatusAction::OpenSettings(Permission::SystemAudio))
    );
}

#[test]
fn menu_does_not_mention_permissions_not_asked_yet() {
    // Not asked is not a problem until Record: macOS asks then.
    let asked = lines(&Phase::Idle, &with(Access::NotAsked, Access::NotAsked));
    assert_eq!(asked, lines(&Phase::Idle, &Permissions::GRANTED));
}

#[test]
fn permissions_all_granted_allow_recording() {
    assert_eq!(
        Permissions::GRANTED.for_recording(SystemAudio::AllApps),
        Ok(())
    );
}

#[test]
fn app_menu_names_the_app_as_its_bundle_does_not_its_executable() {
    // By each item's action, as winit makes them; the process name
    // (attune-app) appears nowhere.
    let title = |selector| shell::app_menu_title(APP, selector);
    assert_eq!(
        title("orderFrontStandardAboutPanel:").as_deref(),
        Some("About Attune")
    );
    assert_eq!(title("hide:").as_deref(), Some("Hide Attune"));
    assert_eq!(title("terminate:").as_deref(), Some("Quit Attune"));
    // The items whose titles carry no name keep them.
    for other in [
        "hideOtherApplications:",
        "unhideAllApplications:",
        "runeMenuAction:",
    ] {
        assert_eq!(title(other), None, "{other}");
    }
}

#[test]
fn permissions_not_asked_are_asked_for_in_order() {
    assert_eq!(
        with(Access::NotAsked, Access::NotAsked).for_recording(SystemAudio::AllApps),
        Err(Blocked::Ask(vec![
            Permission::Microphone,
            Permission::SystemAudio
        ]))
    );
    assert_eq!(
        with(Access::Granted, Access::NotAsked).for_recording(SystemAudio::AllApps),
        Err(Blocked::Ask(vec![Permission::SystemAudio]))
    );
}

#[test]
fn recording_the_microphone_only_needs_only_the_microphone() {
    // System audio refused or not asked yet is no obstacle to a meeting that
    // records no other app; the microphone still is.
    assert_eq!(
        with(Access::Granted, Access::Denied).for_recording(SystemAudio::Off),
        Ok(())
    );
    assert_eq!(
        with(Access::Granted, Access::NotAsked).for_recording(SystemAudio::Off),
        Ok(())
    );
    assert_eq!(
        with(Access::NotAsked, Access::Denied).for_recording(SystemAudio::Off),
        Err(Blocked::Ask(vec![Permission::Microphone]))
    );
    assert_eq!(
        with(Access::Denied, Access::Granted).for_recording(SystemAudio::Off),
        Err(Blocked::Denied(Permission::Microphone))
    );
}

#[test]
fn recording_other_apps_alone_never_needs_the_microphone() {
    // A refused or unasked microphone is no obstacle to a meeting that
    // never opens it; system audio still is.
    assert_eq!(
        with(Access::Denied, Access::Granted).for_recording(SystemAudio::AllAppsOnly),
        Ok(())
    );
    assert_eq!(
        with(Access::NotAsked, Access::NotAsked).for_recording(SystemAudio::AllAppsOnly),
        Err(Blocked::Ask(vec![Permission::SystemAudio])),
        "only system audio is asked for"
    );
    assert_eq!(
        with(Access::Granted, Access::Denied).for_recording(SystemAudio::AllAppsOnly),
        Err(Blocked::Denied(Permission::SystemAudio))
    );
}

#[test]
fn permissions_refusal_outranks_an_open_question() {
    // Asking about the microphone would not help while system audio is
    // refused: the person must visit System Settings either way.
    assert_eq!(
        with(Access::NotAsked, Access::Denied).for_recording(SystemAudio::AllApps),
        Err(Blocked::Denied(Permission::SystemAudio))
    );
}

#[test]
fn blocked_messages_tell_the_person_what_to_do() {
    assert_eq!(
        Blocked::Ask(vec![Permission::Microphone, Permission::SystemAudio]).message(APP),
        "Allow Attune to use the microphone and system audio when macOS asks, \
         then press Record again."
    );
    assert_eq!(
        Blocked::Denied(Permission::SystemAudio).message(APP),
        "Attune can't use system audio. Allow it in System Settings › Privacy & Security \
         › Screen & System Audio Recording, then press Record again."
    );
}

#[test]
fn recording_with_an_audio_fixture_needs_no_permission() {
    // A WAV stands in for every device, so nothing is asked, as Hex's
    // microphone check under HEX_AUDIO_FIXTURE.
    let config = Config {
        audio_fixture: Some("synthetic.wav".into()),
        ..Config::default()
    };
    assert_eq!(shell::permissions(&config), Permissions::GRANTED);
    assert_eq!(
        shell::ensure_recording_allowed(&config, SystemAudio::AllApps),
        Ok(())
    );
}

#[test]
fn instance_lock_admits_one_holder_until_it_lets_go() {
    let dir = std::env::temp_dir().join(format!("attune-instance-{}", std::process::id()));
    let first = instance::acquire(&dir).expect("the first copy takes the lock");
    assert!(matches!(instance::acquire(&dir), Err(LockError::Held)));
    drop(first);
    let again = instance::acquire(&dir).expect("the lock is free once the first copy exits");
    drop(again);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn settings_path_lives_in_support_dir() {
    let dir = shell::support_dir().expect("platform has a support directory");
    assert_eq!(settings::path(), Some(dir.join("settings.json")));
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use attune_app::settings::{self, Settings};
    use attune_app::shell::{self, Instance};
    use attune_core::language::Language;

    const GUARD_ENV: &str = "ATTUNE_LINUX_SHELL_TEST";

    #[allow(
        clippy::disallowed_methods,
        reason = "the child learns its test guard and isolated XDG/HOME path from the parent test"
    )]
    fn env_path(name: &str) -> Option<PathBuf> {
        std::env::var_os(name).map(PathBuf::from)
    }

    #[test]
    #[ignore = "run as a child process by linux_settings_survive_restart_under_data_dir"]
    fn linux_settings_write_child() {
        if env_path(GUARD_ENV).is_none() {
            return;
        }
        let xdg = env_path("XDG_DATA_HOME").expect("XDG_DATA_HOME set by parent");
        let path = settings::path().expect("Linux settings::path() returns Some");
        assert_eq!(path, xdg.join("Attune").join("settings.json"));
        let mut chosen = Settings::default();
        chosen.language = Some(Language::Danish);
        chosen.hide_fillers = Some(true);
        chosen.save(&path).expect("save settings");
    }

    #[test]
    #[ignore = "run as a child process by linux_settings_survive_restart_under_data_dir"]
    fn linux_settings_read_child() {
        if env_path(GUARD_ENV).is_none() {
            return;
        }
        let xdg = env_path("XDG_DATA_HOME").expect("XDG_DATA_HOME set by parent");
        let path = settings::path().expect("Linux settings::path() returns Some");
        assert_eq!(path, xdg.join("Attune").join("settings.json"));
        let loaded = Settings::load(&path);
        assert_eq!(loaded.language, Some(Language::Danish));
        assert_eq!(loaded.hide_fillers, Some(true));
    }

    #[test]
    #[ignore = "run as a child process by linux_settings_survive_restart_under_data_dir"]
    fn linux_settings_default_home_child() {
        if env_path(GUARD_ENV).is_none() {
            return;
        }
        let home = env_path("HOME").expect("HOME set by parent");
        let path = settings::path().expect("Linux settings::path() falls back to HOME");
        assert_eq!(
            path,
            home.join(".local")
                .join("share")
                .join("Attune")
                .join("settings.json")
        );
    }

    #[test]
    fn linux_settings_survive_restart_under_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();

        let write_out = Command::new(&exe)
            .args([
                "linux::linux_settings_write_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(GUARD_ENV, "1")
            .env("XDG_DATA_HOME", dir.path())
            .output()
            .unwrap();
        assert!(
            write_out.status.success(),
            "write child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&write_out.stdout),
            String::from_utf8_lossy(&write_out.stderr)
        );

        let read_out = Command::new(&exe)
            .args([
                "linux::linux_settings_read_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(GUARD_ENV, "1")
            .env("XDG_DATA_HOME", dir.path())
            .output()
            .unwrap();
        assert!(
            read_out.status.success(),
            "read child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&read_out.stdout),
            String::from_utf8_lossy(&read_out.stderr)
        );

        let home_out = Command::new(&exe)
            .args([
                "linux::linux_settings_default_home_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(GUARD_ENV, "1")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", dir.path())
            .output()
            .unwrap();
        assert!(
            home_out.status.success(),
            "default HOME child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&home_out.stdout),
            String::from_utf8_lossy(&home_out.stderr)
        );
    }

    #[test]
    #[ignore = "run as a child process by linux_second_instance_is_refused_until_first_exits"]
    fn linux_instance_hold_child() {
        if env_path(GUARD_ENV).is_none() {
            return;
        }
        let _lock = match shell::claim_single_instance() {
            Instance::Only(Some(lock)) => lock,
            other => panic!("expected first instance to take the lock, got {other:?}"),
        };
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "ATTUNE_LOCKED").unwrap();
        stdout.flush().unwrap();
        // Hold the lock until the parent closes stdin.
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf).unwrap();
    }

    #[test]
    #[ignore = "run as a child process by linux_second_instance_is_refused_until_first_exits"]
    fn linux_instance_second_child() {
        if env_path(GUARD_ENV).is_none() {
            return;
        }
        assert!(
            matches!(shell::claim_single_instance(), Instance::AlreadyRunning),
            "expected second instance to be refused while first holds the lock"
        );
    }

    #[test]
    #[ignore = "run as a child process by linux_second_instance_is_refused_until_first_exits"]
    fn linux_instance_after_exit_child() {
        if env_path(GUARD_ENV).is_none() {
            return;
        }
        assert!(
            matches!(shell::claim_single_instance(), Instance::Only(Some(_))),
            "expected new instance to claim the lock after the first exited"
        );
    }

    #[test]
    fn linux_second_instance_is_refused_until_first_exits() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();

        let mut first = Command::new(&exe)
            .args([
                "linux::linux_instance_hold_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(GUARD_ENV, "1")
            .env("XDG_DATA_HOME", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let stdout = first.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "first child exited before signalling lock");
            if line.trim() == "ATTUNE_LOCKED" {
                break;
            }
        }

        let second = Command::new(&exe)
            .args([
                "linux::linux_instance_second_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(GUARD_ENV, "1")
            .env("XDG_DATA_HOME", dir.path())
            .output()
            .unwrap();
        assert!(
            second.status.success(),
            "second child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&second.stdout),
            String::from_utf8_lossy(&second.stderr)
        );
        let second_stderr = String::from_utf8_lossy(&second.stderr);
        assert!(
            second_stderr.contains("another instance is already running"),
            "expected refusal note on stderr, got: {second_stderr:?}"
        );

        // Release the first instance by closing its stdin and wait for exit.
        drop(first.stdin.take());
        let first_status = first.wait().unwrap();
        assert!(first_status.success(), "first child exited abnormally");

        let after = Command::new(&exe)
            .args([
                "linux::linux_instance_after_exit_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(GUARD_ENV, "1")
            .env("XDG_DATA_HOME", dir.path())
            .output()
            .unwrap();
        assert!(
            after.status.success(),
            "after-exit child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&after.stdout),
            String::from_utf8_lossy(&after.stderr)
        );
    }
}
