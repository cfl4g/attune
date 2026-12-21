//! The desktop shell around the window: the menu bar status item, the
//! permissions a recording needs, and one running copy at a time. The macOS
//! side lives in `macos.rs`; elsewhere there is no status item and nothing to
//! ask, while the single-instance lock lives in [`support_dir`]. Every
//! function here is safe to call on any OS.
//!
//! The menu is a plain list built by [`menu`], so tests read exactly what a
//! person would see; `macos.rs` only draws it, again each time it opens, as
//! Hex's status item refreshes in `menuNeedsUpdate:`
//! (`src/macos_rune/status_item.rs`, anomalyco/hex@e8cbeb9).

use attune_audio::SystemAudio;
use attune_core::config::Config;
use attune_core::date::Timestamp;
use attune_core::session::Phase;

use crate::permissions::{Permission, Permissions};
use crate::updates::{self, Install, Status};

/// What a status item menu entry asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusAction {
    /// Start a new meeting.
    Record,
    /// Stop the meeting under way.
    Stop,
    ShowWindow,
    /// Open the mini window.
    ShowMiniWindow,
    /// Open Attune's own Settings window.
    ShowSettings,
    /// Open the System Settings list that holds this permission.
    OpenSettings(Permission),
    /// Download and install the newer release, then restart.
    InstallUpdate,
    /// Open the newer release's page, with its notes and download.
    OpenReleasePage,
    /// Keep the newer release quiet until a newer one.
    SkipUpdate,
    /// Check now, and say how it went in Settings.
    CheckForUpdates,
    Quit,
}

/// One line of the status item's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    /// A line with a title; without an action it is shown dimmed and does
    /// nothing, like a status line.
    Item {
        title: String,
        action: Option<StatusAction>,
    },
    Separator,
}

impl MenuEntry {
    fn action(title: impl Into<String>, action: StatusAction) -> Self {
        MenuEntry::Item {
            title: title.into(),
            action: Some(action),
        }
    }

    fn note(title: impl Into<String>) -> Self {
        MenuEntry::Item {
            title: title.into(),
            action: None,
        }
    }
}

/// The status item's menu for the session's `phase`, the current
/// `permissions` and the update check's `update`, naming the app `app`.
///
/// The first line says what the session is doing (a failure says why); then
/// Start Recording or Stop Recording, Show, Show Mini Window, Settings…,
/// and Check for Updates… in a build that checks; a newer release while no
/// meeting runs, with its notes, Install, its page and Skip This Version;
/// a line and a way to System Settings for each
/// refused permission, and Quit. Stop is dimmed while a meeting finishes,
/// as Hex dims it while transcribing.
pub fn menu(
    phase: &Phase,
    permissions: &Permissions,
    update: Option<&Status>,
    _app: &str,
) -> Vec<MenuEntry> {
    let state = match phase {
        Phase::Failed(reason) => format!("Failed: {reason}"),
        phase => phase.title().to_owned(),
    };
    let mut entries = vec![MenuEntry::note(state)];
    entries.push(match phase {
        Phase::Idle | Phase::Saved | Phase::Failed(_) => {
            MenuEntry::action("Start Recording", StatusAction::Record)
        }
        Phase::Preparing | Phase::Recording | Phase::Paused => {
            MenuEntry::action("Stop Recording", StatusAction::Stop)
        }
        Phase::Stopping | Phase::Finalizing => MenuEntry::note("Stop Recording"),
    });
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::action("Show", StatusAction::ShowWindow));
    entries.push(MenuEntry::action(
        "Show Mini Window",
        StatusAction::ShowMiniWindow,
    ));
    // Hex's status item offers Settings… the same way (`Row::Settings`).
    entries.push(MenuEntry::action("Settings…", StatusAction::ShowSettings));
    if update.is_some() {
        entries.push(MenuEntry::action(
            "Check for Updates…",
            StatusAction::CheckForUpdates,
        ));
    }
    if let Some(Status {
        available: Some(release),
        install,
        ..
    }) = update
        && !phase.is_active()
    {
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::note(format!("{release} is available")));
        entries.extend(
            updates::note_lines(&release.notes)
                .into_iter()
                .map(MenuEntry::note),
        );
        match install {
            Install::Idle if release.disk_image.is_some() => entries.push(MenuEntry::action(
                "Install Update and Restart",
                StatusAction::InstallUpdate,
            )),
            Install::Idle => {}
            Install::Working(step) => entries.push(MenuEntry::note(step.clone())),
            Install::Failed(reason) => {
                entries.push(MenuEntry::note(format!("Not installed: {reason}")));
            }
        }
        entries.push(MenuEntry::action(
            "Open Release Page…",
            StatusAction::OpenReleasePage,
        ));
        if !matches!(install, Install::Working(_)) {
            entries.push(MenuEntry::action(
                "Skip This Version",
                StatusAction::SkipUpdate,
            ));
        }
    }
    for permission in permissions.denied() {
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::note(match permission {
            Permission::Microphone => "Microphone access is off",
            Permission::SystemAudio => "System audio access is off",
        }));
        entries.push(MenuEntry::action(
            format!("Open {} Settings…", permission.settings_pane()),
            StatusAction::OpenSettings(permission),
        ));
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::action("Quit", StatusAction::Quit));
    entries
}

/// The text beside the status item's mark in the menu bar for `phase`:
/// none between meetings.
pub fn status_title(phase: &Phase) -> &'static str {
    match phase {
        Phase::Recording => "●",
        Phase::Paused => "❚❚",
        _ => "",
    }
}

/// Installs the status item. `menu` builds its entries each time it opens;
/// a chosen entry's action goes to `act`. Main thread only.
#[cfg(target_os = "macos")]
pub fn install(
    menu: Box<dyn Fn() -> Vec<MenuEntry>>,
    act: Box<dyn Fn(StatusAction)>,
) -> Result<(), String> {
    crate::macos::install(menu, act)
}

/// No status item off macOS (Linux and Windows get a tray in a later wave).
#[cfg(not(target_os = "macos"))]
pub fn install(
    _menu: Box<dyn Fn() -> Vec<MenuEntry>>,
    _act: Box<dyn Fn(StatusAction)>,
) -> Result<(), String> {
    Ok(())
}

/// Whether this OS has a status item, so closing the window can keep the app.
pub const HAS_STATUS_ITEM: bool = cfg!(target_os = "macos");

/// Tells the status item the session's phase changed. Main thread only.
pub fn phase_changed(phase: &Phase) {
    #[cfg(target_os = "macos")]
    crate::macos::set_title(status_title(phase));
    #[cfg(not(target_os = "macos"))]
    let _ = phase;
}

/// The app's name as System Settings lists it: the bundle's name, or
/// "Attune" when running outside a bundle.
pub fn app_name() -> String {
    #[cfg(target_os = "macos")]
    if let Some(name) = crate::macos::bundle_name() {
        return name;
    }
    "Attune".to_owned()
}

/// The title of the app menu item whose action is `selector`, naming the
/// app `app`: About, Hide and Quit; `None` for every other item, whose
/// title carries no name.
///
/// winit titles these three with the process name
/// (`winit-0.30.13/src/platform_impl/macos/menu.rs`), which is the bundle's
/// executable, `attune-app`, not the name the bundle shows in the menu bar,
/// the Dock and the About panel (`CFBundleName`, "Attune"). Hex titles
/// its app menu's Hide and Quit with its app's name the same way
/// (`src/macos_rune/main_menu.rs`, anomalyco/hex@e8cbeb9); Hex builds the
/// whole menu bar itself, Attune keeps the one winit and Rune make (with
/// Rune's Edit and Window menus) and retitles these items in it.
pub fn app_menu_title(app: &str, selector: &str) -> Option<String> {
    match selector {
        "orderFrontStandardAboutPanel:" => Some(format!("About {app}")),
        "hide:" => Some(format!("Hide {app}")),
        "terminate:" => Some(format!("Quit {app}")),
        _ => None,
    }
}

/// Names the app menu's About, Hide and Quit after [`app_name`]
/// ([`app_menu_title`]). Main thread, once the menu bar exists: from the
/// window's first frame on.
pub fn name_app_menu() {
    #[cfg(target_os = "macos")]
    crate::macos::name_app_menu(&app_name());
}

/// The system's preferred language as a tag (`da-DK`, `da_DK.UTF-8`): the
/// person's language list on macOS, else the POSIX locale. Hex's
/// `preferred_language` (`src/desktop/i18n.rs`, anomalyco/hex@e8cbeb9).
pub fn system_locale(config: &Config) -> Option<String> {
    #[cfg(target_os = "macos")]
    if let Some(locale) = crate::macos::preferred_locale() {
        return Some(locale);
    }
    config.locale.clone()
}

/// How many seconds east of UTC the system's time zone is at `at`, summer
/// time included, so the window shows meetings' local dates and times. On
/// macOS Foundation's `NSTimeZone.localTimeZone`; elsewhere UTC.
pub fn utc_offset(at: Timestamp) -> i64 {
    #[cfg(target_os = "macos")]
    {
        crate::macos::utc_offset(at.unix())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = at;
        0
    }
}

/// Where the permissions stand now. Everything is granted when a WAV
/// fixture stands in for capture (as Hex's `microphone_state` does) and off
/// macOS.
pub fn permissions(config: &Config) -> Permissions {
    if config.audio_fixture.is_some() {
        return Permissions::GRANTED;
    }
    #[cfg(target_os = "macos")]
    return crate::macos::permissions::read();
    #[cfg(not(target_os = "macos"))]
    Permissions::GRANTED
}

/// Before a recording starts: `Ok` when it may, else the reason for the
/// person. Asks macOS about any permission still undecided first, so its
/// prompts appear as Record is pressed and not before. Any thread.
pub fn ensure_recording_allowed(config: &Config, source: SystemAudio) -> Result<(), String> {
    let Err(blocked) = permissions(config).for_recording(source) else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    {
        use crate::permissions::Blocked;
        match &blocked {
            Blocked::Ask(ask) => crate::macos::permissions::request(ask),
            // As Hex's `ensure_system_audio`: a refused tap still asks for
            // Screen Recording, which lists the app for the fallback.
            Blocked::Denied(Permission::SystemAudio) => {
                crate::macos::permissions::request(&[Permission::SystemAudio]);
            }
            Blocked::Denied(Permission::Microphone) => {}
        }
    }
    Err(blocked.message(&app_name()))
}

/// Opens `url` in the person's browser (HTTPS only).
pub fn open_url(url: &str) {
    if !url.starts_with("https://") {
        eprintln!("attune-app: refused to open non-HTTPS URL {url}");
        return;
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = std::process::Command::new("/usr/bin/open")
        .arg("--")
        .arg(url)
        .spawn()
    {
        eprintln!("attune-app: could not open {url}: {error}");
    }
    #[cfg(not(target_os = "macos"))]
    let _ = url;
}

/// Opens the System Settings list that holds `permission`.
pub fn open_settings(permission: Permission) {
    #[cfg(target_os = "macos")]
    if let Err(error) = std::process::Command::new("/usr/bin/open")
        .arg(permission.settings_url())
        .spawn()
    {
        eprintln!("attune-app: could not open System Settings: {error}");
    }
    #[cfg(not(target_os = "macos"))]
    let _ = permission;
}

/// Moves `path` to the person's Trash, where Finder's Put Back returns it:
/// macOS's `/usr/bin/trash`, as Hex's media retention runs it
/// (`trash` in `crates/capture/src/retention.rs`, anomalyco/hex@95f2b8c9).
/// Fails, moving nothing, where there is no such command.
pub fn trash(path: &std::path::Path) -> std::io::Result<()> {
    let output = std::process::Command::new("/usr/bin/trash")
        .arg("--")
        .arg(path)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(std::io::Error::other(
        String::from_utf8_lossy(&output.stderr).trim().to_string(),
    ))
}

/// The Reminders store Send to Reminders adds to: EventKit on macOS
/// (`macos/reminders.rs`); none elsewhere, where the window offers no Send
/// to Reminders.
pub fn reminder_store() -> Option<fn() -> Box<dyn crate::reminders::ReminderStore>> {
    #[cfg(target_os = "macos")]
    return Some(crate::macos::reminders::open);
    #[cfg(not(target_os = "macos"))]
    None
}

/// The calendar From Calendar reads: EventKit on macOS
/// (`macos/calendar.rs`); none elsewhere, where the card offers no From
/// Calendar.
pub fn event_store() -> Option<fn() -> Box<dyn crate::events::EventStore>> {
    #[cfg(target_os = "macos")]
    return Some(crate::macos::calendar::open);
    #[cfg(not(target_os = "macos"))]
    None
}

/// Opens `path` in Finder on macOS; no-op elsewhere.
pub fn reveal_in_finder(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    {
        if let Err(error) = std::process::Command::new("/usr/bin/open")
            .arg("--")
            .arg(path)
            .spawn()
        {
            eprintln!("attune-app: could not open {}: {error}", path.display());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
}

/// Launch-at-login toggle: talks to `SMAppService` on macOS, or an in-memory
/// stand-in in scenes and tests so tests never register login items.
#[derive(Clone)]
pub struct LaunchAtLogin {
    enabled: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    set: std::sync::Arc<dyn Fn(bool) -> Result<(), String> + Send + Sync>,
}

impl LaunchAtLogin {
    /// Reads and updates macOS's `SMAppService.mainAppService`; `None` off macOS.
    pub fn system() -> Option<Self> {
        #[cfg(target_os = "macos")]
        return Some(LaunchAtLogin {
            enabled: std::sync::Arc::new(crate::macos::launch_at_login_enabled),
            set: std::sync::Arc::new(crate::macos::set_launch_at_login),
        });
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// An in-memory toggle for scenes and tests.
    pub fn fake(initial: bool) -> Self {
        let state = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(initial));
        let read = state.clone();
        LaunchAtLogin {
            enabled: std::sync::Arc::new(move || read.load(std::sync::atomic::Ordering::Relaxed)),
            set: std::sync::Arc::new(move |on| {
                state.store(on, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }),
        }
    }

    pub fn is_enabled(&self) -> bool {
        (self.enabled)()
    }

    pub fn set(&self, enabled: bool) -> Result<(), String> {
        (self.set)(enabled)
    }
}

/// Where the app's notifications and Dock signals go: UserNotifications
/// and the Dock tile on macOS (`macos/desktop.rs`); none elsewhere.
pub fn desktop() -> Option<Box<dyn crate::notify::Desktop>> {
    #[cfg(target_os = "macos")]
    return Some(Box::new(crate::macos::desktop::MacDesktop::default()));
    #[cfg(not(target_os = "macos"))]
    None
}

/// Where the app keeps its per-user state (`settings.json`, `app.lock`):
/// `~/Library/Application Support/<bundle identifier>` on macOS (or
/// `…/attune-app` outside a bundle), and `Attune` in the platform's data
/// directory (`$XDG_DATA_HOME/Attune` or `~/.local/share/Attune` on Linux,
/// `%APPDATA%\Attune` on Windows) elsewhere — the same `dirs::data_dir()`
/// base the speech models use.
pub fn support_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    return crate::macos::support_dir();
    #[cfg(not(target_os = "macos"))]
    dirs::data_dir().map(|dir| dir.join("Attune"))
}

/// What [`claim_single_instance`] found.
#[derive(Debug)]
pub enum Instance {
    /// This is the only copy; keep the lock until the process exits.
    Only(Option<crate::instance::InstanceLock>),
    /// Another copy is running; on macOS it was brought forward, and this one
    /// should exit.
    AlreadyRunning,
}

/// Makes this the only running copy of the app: if another copy holds the
/// lock, bring it forward on macOS or say so on stderr elsewhere, and return
/// [`Instance::AlreadyRunning`]. If the lock file can't be used, run anyway.
/// Main thread only; call before the window opens.
pub fn claim_single_instance() -> Instance {
    let Some(dir) = support_dir() else {
        return Instance::Only(None);
    };
    match crate::instance::acquire(&dir) {
        Ok(lock) => Instance::Only(Some(lock)),
        Err(crate::instance::LockError::Held) => {
            #[cfg(target_os = "macos")]
            crate::macos::activate_other_instance();
            #[cfg(not(target_os = "macos"))]
            eprintln!("attune-app: another instance is already running");
            Instance::AlreadyRunning
        }
        Err(crate::instance::LockError::Io(error)) => {
            eprintln!(
                "attune-app: no single-instance lock in {}: {error}",
                dir.display()
            );
            Instance::Only(None)
        }
    }
}
