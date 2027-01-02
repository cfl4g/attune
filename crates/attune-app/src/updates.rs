//! The update check: looks for a newer release on GitHub soon after launch
//! and once a day while the app runs, and offers it in Settings and the status
//! item's menu, where Install Update and Restart downloads it, checks its code
//! signature against the running app's and swaps it in. Settings' "Check
//! for updates automatically"
//! turns it off; `settings.json` keeps the choice.
//!
//! The menu also offers Check for Updates…, which checks at once whatever
//! the setting and opens Settings, where a line says how it went ("up to
//! date", the release found with Install Update and Restart and What's New,
//! or why it could not check). In the menu, Skip This Version keeps a waiting
//! release quiet until a newer one.
//! `settings.json` keeps the skipped version, when a check was last
//! answered and the release it found, so
//! a release found yesterday is offered at the next launch at once, and
//! the next check waits out the day.
//!
//! One worker thread checks shortly after launch rather than at it, then
//! again after the interval, retries a failed check within the hour, and a
//! build that names no release feed never checks. Attune reads a GitHub
//! repository's releases, named when the app is built ([`RELEASES_REPO`]).
//!
//! The request carries no meeting data, no identifier and no version.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use attune_core::clock::Clock;
use attune_core::date::Timestamp;
use serde::{Deserialize, Serialize};

use crate::settings::Settings;

/// The GitHub repository whose releases this build follows (`owner/name`),
/// stamped when the app is built (`scripts/build-app.sh` passes
/// `ATTUNE_RELEASES_REPO` from `scripts/app-identity.sh`). Unset, the app
/// never checks.
pub const RELEASES_REPO: Option<&str> = option_env!("ATTUNE_RELEASES_REPO");

/// This build's version: the workspace's, as the bundle's `AttuneVersion`
/// carries it (`CFBundleShortVersionString` carries the numeric
/// `MAJOR.MINOR.PATCH` core).
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// The releases feed of `repo` (`owner/name`): GitHub's list of its latest
/// releases, newest first.
pub fn feed_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}/releases?per_page=20")
}

/// One dot-separated prerelease identifier, ordered per Semantic Versioning
/// 2.0.0: numeric identifiers compare as integers, non-numeric ones compare
/// lexically, and numeric identifiers sort before non-numeric ones.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PrereleaseId {
    Numeric(u64),
    Ident(String),
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (PrereleaseId::Numeric(a), PrereleaseId::Numeric(b)) => a.cmp(b),
            (PrereleaseId::Ident(a), PrereleaseId::Ident(b)) => a.cmp(b),
            (PrereleaseId::Numeric(_), PrereleaseId::Ident(_)) => Ordering::Less,
            (PrereleaseId::Ident(_), PrereleaseId::Numeric(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for PrereleaseId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrereleaseId::Numeric(n) => write!(f, "{n}"),
            PrereleaseId::Ident(s) => f.write_str(s),
        }
    }
}

/// A semantic version `MAJOR.MINOR.PATCH` with an optional `-<prerelease>`
/// suffix (such as `0.0.13-rc.1`). Ordered per SemVer 2.0.0: prereleases sort
/// before their matching final release (`0.0.13-rc.1 < 0.0.13-rc.2 <
/// 0.0.13-rc.10 < 0.0.13`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    prerelease: Vec<PrereleaseId>,
}

impl Version {
    /// `0.0.0`, used only when a test or fallback needs a placeholder.
    pub const ZERO: Version = Version {
        major: 0,
        minor: 0,
        patch: 0,
        prerelease: Vec::new(),
    };

    /// `"1.2.3"` or `"1.2.3-rc.1"`, or `None`.
    pub fn parse(text: &str) -> Option<Version> {
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.').map(parse_numeric_id);
        let major = parts.next()??;
        let minor = parts.next()??;
        let patch = parts.next()??;
        if parts.next().is_some() {
            return None;
        }
        let prerelease = match pre {
            None => Vec::new(),
            Some("") => return None,
            Some(pre) => pre
                .split('.')
                .map(parse_prerelease_id)
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Version {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    /// A release tag, `"v1.2.3"` or `"v1.2.3-rc.1"`, or `None`.
    pub fn from_tag(tag: &str) -> Option<Version> {
        Version::parse(tag.strip_prefix('v')?)
    }

    /// Whether this version carries a prerelease suffix (such as `-rc.1`).
    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }

    /// The strictly numeric `MAJOR.MINOR.PATCH` core, as macOS
    /// `CFBundleShortVersionString` and Windows MSI require.
    pub fn short_string(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn parse_numeric_id(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u64>().ok()
}

fn parse_prerelease_id(part: &str) -> Option<PrereleaseId> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    if part.bytes().all(|b| b.is_ascii_digit()) {
        Some(PrereleaseId::Numeric(parse_numeric_id(part)?))
    } else {
        Some(PrereleaseId::Ident(part.to_owned()))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => self.prerelease.cmp(&other.prerelease),
                },
            )
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            f.write_str("-")?;
            for (i, id) in self.prerelease.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{id}")?;
            }
        }
        Ok(())
    }
}

/// `settings.json` keeps a version as `"1.2.3"`.
impl Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Version::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("{text:?} is not a version")))
    }
}

/// A published release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    /// Its page on GitHub, with the notes.
    pub page: String,
    /// Its disk image for this Mac's processor, as `scripts/package-app.sh`
    /// names it: `attune-<version>-macos-<arch>.dmg`.
    pub disk_image: Option<String>,
    /// Its release notes, in Markdown as GitHub keeps them (`body`).
    #[serde(default)]
    pub notes: String,
}

#[derive(Deserialize)]
struct FeedRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<FeedAsset>,
}

#[derive(Deserialize)]
struct FeedAsset {
    name: String,
    browser_download_url: String,
}

/// The newest final release in a GitHub releases list, with its disk image for
/// `arch` (`arm64`, `x86_64`). Drafts, prereleases (whether marked on GitHub
/// or carrying a `-<prerelease>` version suffix), and tags other than
/// `vMAJOR.MINOR.PATCH` are left out.
pub fn newest(feed: &[u8], arch: &str) -> Result<Option<Release>, String> {
    let releases: Vec<FeedRelease> =
        serde_json::from_slice(feed).map_err(|_| "GitHub's answer could not be read".to_owned())?;
    Ok(releases
        .into_iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| {
            let version = Version::from_tag(&release.tag_name)?;
            (!version.is_prerelease()).then_some((version, release))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(version, release)| {
            let name = format!("attune-{version}-macos-{arch}.dmg");
            Release {
                version,
                page: release.html_url,
                disk_image: release
                    .assets
                    .into_iter()
                    .find(|asset| asset.name == name)
                    .map(|asset| asset.browser_download_url),
                notes: release.body.unwrap_or_default(),
            }
        }))
}

/// This Mac's processor, as release disk images name it.
pub const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x86_64"
};

/// When the worker checks.
#[derive(Clone, Copy, Debug)]
pub struct Schedule {
    /// After launch, so the check never competes with the first frames.
    pub first: Duration,
    /// After an answer.
    pub every: Duration,
    /// After a failure: offline, or GitHub's limit reached.
    pub retry: Duration,
}

impl Schedule {
    /// Ten seconds after launch, then once a day;
    /// a failed check again within the hour.
    pub const DAILY: Schedule = Schedule {
        first: Duration::from_secs(10),
        every: Duration::from_secs(24 * 60 * 60),
        retry: Duration::from_secs(60 * 60),
    };
}

/// Where an installation stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Install {
    #[default]
    Idle,
    /// The step under way, as the menu and Settings say it.
    Working(String),
    /// Why it stopped; nothing was replaced. The release page is offered
    /// instead.
    Failed(String),
}

/// A check the person asked for (Check for Updates…, Check Now), and how
/// it went; the daily check says nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Checking,
    /// GitHub answered: [`Status::available`] holds what it found.
    Answered,
    /// Why it could not check.
    Failed(String),
}

/// What the menu and Settings show: the newer release, if one waits, and its
/// installation; and how a check the person asked for went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub available: Option<Release>,
    pub install: Install,
    pub asked: Option<Asked>,
}

impl Status {
    /// What Settings says of the check the person asked for, for a build
    /// of version `current`; `None` before they asked.
    pub fn report(&self, current: &Version) -> Option<String> {
        Some(match (self.asked.as_ref()?, &self.available) {
            (Asked::Checking, _) => "Checking for updates…".into(),
            (Asked::Answered, Some(release)) => format!("{release} is available."),
            (Asked::Answered, None) => format!("Attune {current} is up to date."),
            (Asked::Failed(reason), _) => format!("Couldn't check for updates: {reason}."),
        })
    }
}

/// The update worker, shared by the status item and Settings.
#[derive(Clone)]
pub struct Updates(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    feed: String,
    current: Version,
    /// `settings.json`, which keeps the setting.
    settings: Option<PathBuf>,
    clock: Arc<dyn Clock>,
    /// Called when the status changes.
    listeners: Mutex<Vec<Box<dyn Fn() + Send>>>,
}

struct State {
    enabled: bool,
    status: Status,
    stopped: bool,
    /// The person asked for a check: it runs now, whatever the setting.
    asked_now: bool,
    /// The release Skip This Version skipped: nothing up to it is offered.
    skipped: Option<Version>,
}

impl Updates {
    /// Starts the worker on `feed` for a build of version `current`. From
    /// `settings`: the setting (on unless the person turned it off), the
    /// skipped version, and the release the last answered check found,
    /// offered at once; the first check waits for a day after that one,
    /// else `schedule.first`.
    pub fn spawn(
        feed: String,
        current: Version,
        settings: Option<PathBuf>,
        schedule: Schedule,
        clock: Arc<dyn Clock>,
    ) -> std::io::Result<Updates> {
        let saved = settings.as_deref().map(Settings::load).unwrap_or_default();
        let enabled = saved.check_for_updates.unwrap_or(true);
        let skipped = saved.skipped_version;
        let available = saved
            .update_available
            .filter(|release| enabled && offered(release, &current, skipped.as_ref()));
        // A check answered less than a day ago, even before this launch,
        // leaves the rest of the day; a clock set back checks soon.
        let since = saved
            .last_update_check
            .and_then(|at| clock.wall().duration_since(at.to_system()).ok());
        let first = match since {
            Some(since) if since < schedule.every => schedule.every - since,
            _ => schedule.first,
        };
        let updates = Updates(Arc::new(Shared {
            state: Mutex::new(State {
                enabled,
                status: Status {
                    available,
                    ..Status::default()
                },
                stopped: false,
                asked_now: false,
                skipped,
            }),
            wake: Condvar::new(),
            feed,
            current,
            settings,
            clock,
            listeners: Mutex::new(Vec::new()),
        }));
        let worker = updates.clone();
        thread::Builder::new()
            .name("attune-updates".into())
            .spawn(move || worker.run(first, schedule))?;
        Ok(updates)
    }

    /// This build's version.
    pub fn current(&self) -> Version {
        self.0.current.clone()
    }

    /// Calls `listener` each time the status changes, on the thread that
    /// changed it.
    pub fn subscribe(&self, listener: impl Fn() + Send + 'static) {
        self.0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(listener));
    }

    fn changed(&self) {
        for listener in self
            .0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            listener();
        }
    }

    /// Changes `settings.json` with `change`, reporting a failure.
    fn save(&self, what: &str, change: impl FnOnce(&mut Settings)) {
        if let Some(path) = &self.0.settings
            && let Err(error) = Settings::update(path, change)
        {
            eprintln!(
                "attune-app: could not save {what} in {}: {error}",
                path.display()
            );
        }
    }

    /// Check for Updates…: checks now, whatever the setting, and says how
    /// it went in [`Status::asked`]. A release skipped before is offered
    /// again: the person asked.
    pub fn check_now(&self) {
        {
            let mut state = self.state();
            state.asked_now = true;
            state.status.asked = Some(Asked::Checking);
        }
        self.0.wake.notify_all();
        self.changed();
    }

    /// Skip This Version: the waiting release goes, and no release up to
    /// it is offered again until the person asks (saved in
    /// `settings.json`). Nothing while it installs.
    pub fn skip(&self) {
        let version = {
            let mut state = self.state();
            let Some(release) = state.status.available.clone() else {
                return;
            };
            if matches!(state.status.install, Install::Working(_)) {
                return;
            }
            state.skipped = Some(release.version.clone());
            state.status.available = None;
            state.status.install = Install::Idle;
            release.version
        };
        self.save("the skipped version", |s| {
            s.skipped_version = Some(version);
            s.update_available = None;
        });
        self.changed();
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the app checks for updates.
    pub fn enabled(&self) -> bool {
        self.state().enabled
    }

    /// Turns the check on or off, and saves the choice. Off, any waiting
    /// offer goes too; on, a check that is due runs now.
    pub fn set_enabled(&self, enabled: bool) {
        {
            let mut state = self.state();
            state.enabled = enabled;
            if !enabled && state.status.install == Install::Idle {
                state.status.available = None;
            }
        }
        self.0.wake.notify_all();
        self.save("the update setting", |s| {
            s.check_for_updates = Some(enabled)
        });
        self.changed();
    }

    /// The release waiting and its installation.
    pub fn status(&self) -> Status {
        self.state().status.clone()
    }

    /// Ends the worker.
    pub fn stop(&self) {
        self.state().stopped = true;
        self.0.wake.notify_all();
    }

    /// Downloads, checks and installs the waiting release on its own
    /// thread, then calls `restart`, which quits so the new copy opens.
    /// Refused while `meeting_active` says a meeting runs, asked again just
    /// before the swap, since one may start meanwhile. A failure keeps the
    /// offer, with the reason, and the release page.
    pub fn install(
        &self,
        meeting_active: impl Fn() -> bool + Send + 'static,
        restart: impl FnOnce() + Send + 'static,
    ) {
        let release = {
            let mut state = self.state();
            let Some(release) = state.status.available.clone() else {
                return;
            };
            if matches!(state.status.install, Install::Working(_)) {
                return;
            }
            state.status.install = Install::Working(format!("Downloading {release}…"));
            release
        };
        self.changed();
        let updates = self.clone();
        let spawned = thread::Builder::new()
            .name("attune-update-install".into())
            .spawn(move || {
                let step = |text: String| {
                    updates.state().status.install = Install::Working(text);
                    updates.changed();
                };
                match install(&release, &meeting_active, &step) {
                    Ok(()) => restart(),
                    Err(reason) => {
                        updates.state().status.install = Install::Failed(reason);
                        updates.changed();
                    }
                }
            });
        if let Err(error) = spawned {
            self.state().status.install = Install::Failed(error.to_string());
            self.changed();
        }
    }

    /// The worker: waits `first` for the first check, then for the next,
    /// for the setting to change or for the person to ask, until stopped.
    fn run(&self, first: Duration, schedule: Schedule) {
        let clock = &self.0.clock;
        let mut next = clock.now() + first;
        loop {
            let asked = {
                let mut state = self.state();
                loop {
                    if state.stopped {
                        return;
                    }
                    let left = next.saturating_duration_since(clock.now());
                    if state.asked_now || (state.enabled && left.is_zero()) {
                        break std::mem::take(&mut state.asked_now);
                    }
                    // Off, it waits for the setting; an hour is only a
                    // bound on a missed wake.
                    let wait = if state.enabled { left } else { schedule.retry };
                    state = self
                        .0
                        .wake
                        .wait_timeout(state, wait)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            };
            let checked = fetch(&self.0.feed, ARCH);
            let answered = {
                let mut state = self.state();
                match checked {
                    Ok(newest) => {
                        if asked {
                            state.skipped = None;
                            state.status.asked = Some(Asked::Answered);
                        }
                        let newer = newest.filter(|release| {
                            offered(release, &self.0.current, state.skipped.as_ref())
                        });
                        // An installation under way keeps its release.
                        if (state.enabled || asked)
                            && !matches!(state.status.install, Install::Working(_))
                        {
                            if newer != state.status.available {
                                state.status.install = Install::Idle;
                            }
                            state.status.available = newer;
                        }
                        next = clock.now() + schedule.every;
                        Some(state.status.available.clone())
                    }
                    Err(reason) => {
                        eprintln!("attune-app: could not check for updates: {reason}");
                        if asked {
                            state.status.asked = Some(Asked::Failed(reason));
                        }
                        next = clock.now() + schedule.retry;
                        None
                    }
                }
            };
            self.changed();
            // Only an answer uses up the day, so a check made offline is
            // tried again within the hour.
            if let Some(available) = answered {
                let at = Timestamp::from_system(clock.wall());
                self.save("the update check", |s| {
                    s.last_update_check = Some(at);
                    s.update_available = available;
                    if asked {
                        s.skipped_version = None;
                    }
                });
            }
        }
    }
}

/// Whether `release` is worth offering to a build of version `current`:
/// a final release, newer than `current`, and newer than any skipped version.
fn offered(release: &Release, current: &Version, skipped: Option<&Version>) -> bool {
    !release.version.is_prerelease()
        && release.version > *current
        && skipped.is_none_or(|skipped| release.version > *skipped)
}

impl std::fmt::Display for Release {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Attune {}", self.version)
    }
}

/// An HTTP client for GitHub: the platform's TLS, no redirect from HTTPS to
/// plain HTTP, and answers of any status handed back.
fn agent(url: &str, read: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(url.starts_with("https://"))
        .http_status_as_error(false)
        .max_redirects(10)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(read))
        .build()
        .into()
}

/// GitHub asks every client for a User-Agent; this one names no version and
/// no machine.
const USER_AGENT: &str = "Attune";

/// The newest release the feed lists.
fn fetch(feed: &str, arch: &str) -> Result<Option<Release>, String> {
    let mut response = agent(feed, Duration::from_secs(30))
        .get(feed)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|_| "GitHub could not be reached".to_owned())?;
    match response.status().as_u16() {
        200 => {}
        // GitHub answers an exhausted limit with 403 or 429.
        403 | 429 => return Err("GitHub's request limit was reached".to_owned()),
        status => return Err(format!("GitHub answered with HTTP status {status}")),
    }
    let body = response
        .body_mut()
        .read_to_vec()
        .map_err(|_| "GitHub's answer could not be read".to_owned())?;
    newest(&body, arch)
}

/// Maximum update disk image size downloaded before aborting (512 MiB).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_DMG_BYTES: u64 = 512 * 1024 * 1024;

/// Downloads `url` into `path`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn download(url: &str, path: &std::path::Path) -> Result<(), String> {
    use std::io::Read;
    let fail = |error: &dyn std::fmt::Display| format!("The download failed: {error}");
    if !url.starts_with("https://")
        && !url.starts_with("http://127.0.0.1:")
        && !url.starts_with("http://[::1]:")
    {
        return Err(fail(&"the download URL must use HTTPS"));
    }
    let mut response = agent(url, Duration::from_secs(10 * 60))
        .get(url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| fail(&e))?;
    if response.status().as_u16() != 200 {
        return Err(fail(&format!("HTTP status {}", response.status().as_u16())));
    }
    let mut file = std::fs::File::create(path).map_err(|e| fail(&e))?;
    let mut limited = response.body_mut().as_reader().take(MAX_DMG_BYTES + 1);
    let written = std::io::copy(&mut limited, &mut file).map_err(|e| fail(&e))?;
    if written > MAX_DMG_BYTES {
        drop(file);
        std::fs::remove_file(path).ok();
        return Err(fail(&format!(
            "the disk image exceeds {MAX_DMG_BYTES} bytes"
        )));
    }
    file.sync_all().map_err(|e| fail(&e))
}

/// Installs `release` over the running app (`macos/update.rs`), saying
/// each step through `step`.
#[cfg(target_os = "macos")]
fn install(
    release: &Release,
    meeting_active: &dyn Fn() -> bool,
    step: &dyn Fn(String),
) -> Result<(), String> {
    use crate::macos::update::Installer;
    if meeting_active() {
        return Err(MEETING_ACTIVE.to_owned());
    }
    let url = release
        .disk_image
        .as_deref()
        .ok_or("The release has no disk image for this Mac.")?;
    let installer = Installer::for_running_app()?;
    let folder = tempfile_dir()?;
    let image = folder.join("update.dmg");
    let result = download(url, &image).and_then(|()| {
        step(format!("Checking and installing {release}…"));
        installer.install(&image, &release.version, meeting_active)
    });
    std::fs::remove_dir_all(&folder).ok();
    result?;
    installer.relaunch()
}

/// Updates install only on macOS; elsewhere the release page is offered.
#[cfg(not(target_os = "macos"))]
fn install(
    _release: &Release,
    _meeting_active: &dyn Fn() -> bool,
    _step: &dyn Fn(String),
) -> Result<(), String> {
    Err("Attune installs updates itself only on macOS.".to_owned())
}

/// Removes the copy an earlier update replaced, now that the new one runs.
pub fn finish_on_launch() {
    #[cfg(target_os = "macos")]
    crate::macos::update::finish_on_launch();
}

/// Why nothing installs while a meeting runs.
pub const MEETING_ACTIVE: &str =
    "Attune does not update while a meeting records. Try again when it has stopped.";

/// A new folder for the download in the system's temporary folder.
#[cfg(target_os = "macos")]
fn tempfile_dir() -> Result<PathBuf, String> {
    let folder = std::env::temp_dir().join(format!(
        "attune-update-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&folder).map_err(|e| format!("The download failed: {e}"))?;
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_order_by_semver() {
        let v = |text| Version::parse(text).unwrap();
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert!(v("0.0.12") < v("0.0.13-rc.1"));
        assert!(v("0.0.13-rc.1") < v("0.0.13-rc.2"));
        assert!(v("0.0.13-rc.2") < v("0.0.13-rc.10"));
        assert!(v("0.0.13-rc.10") < v("0.0.13"));
        assert!(v("0.0.13-alpha.1") < v("0.0.13-beta.1"));
        assert!(v("0.0.13-beta.1") < v("0.0.13-rc.1"));
        assert!(v("0.0.13-1") < v("0.0.13-rc.1"));
        assert!(v("0.0.13-rc") < v("0.0.13-rc.1"));
        assert!(v("0.0.13-rc.1") < v("0.0.13-rc.1.0"));
        assert_eq!(v("0.0.1").to_string(), "0.0.1");
        assert_eq!(v("0.0.13-rc.1").to_string(), "0.0.13-rc.1");
        assert_eq!(v("0.0.13-rc.1").short_string(), "0.0.13");
        assert!(!v("0.0.13").is_prerelease());
        assert!(v("0.0.13-rc.1").is_prerelease());
        for bad in [
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "",
            "1..3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-rc.",
            "1.2.3-.1",
            "1.2.3-rc..1",
            "1.2.3-rc.01",
            "1.2.3-rc_1",
            "1.2.3-rc 1",
            "1.2.3+build",
            "1.2.3-rc.1+build",
            "v1.2.3",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
        assert_eq!(Version::from_tag("v1.2.3"), Some(v("1.2.3")));
        assert_eq!(Version::from_tag("v0.0.13-rc.1"), Some(v("0.0.13-rc.1")));
        assert_eq!(Version::from_tag("1.2.3"), None, "tags start with v");
        assert_eq!(
            serde_json::to_string(&v("0.0.13-rc.1")).unwrap(),
            "\"0.0.13-rc.1\""
        );
        assert_eq!(
            serde_json::from_str::<Version>("\"0.0.13-rc.1\"").unwrap(),
            v("0.0.13-rc.1")
        );
    }

    #[test]
    fn newest_ignores_prerelease_flags_and_prerelease_tags() {
        let feed = serde_json::json!([
            {
                "tag_name": "v0.0.13-rc.1",
                "draft": false,
                "prerelease": true,
                "html_url": "https://example.invalid/v0.0.13-rc.1",
                "assets": []
            },
            {
                "tag_name": "v0.0.13-rc.2",
                "draft": false,
                "prerelease": false,
                "html_url": "https://example.invalid/v0.0.13-rc.2",
                "assets": []
            },
            {
                "tag_name": "v0.0.12",
                "draft": false,
                "prerelease": false,
                "html_url": "https://example.invalid/v0.0.12",
                "assets": []
            }
        ])
        .to_string();
        let found = newest(feed.as_bytes(), ARCH).unwrap().unwrap();
        assert_eq!(found.version, Version::parse("0.0.12").unwrap());
    }

    #[test]
    fn offered_enforces_semver_and_never_offers_prereleases() {
        let v = |text| Version::parse(text).unwrap();
        let rel = |text| Release {
            version: v(text),
            page: format!("https://example.invalid/v{text}"),
            disk_image: None,
            notes: String::new(),
        };
        assert!(!offered(&rel("0.0.13-rc.1"), &v("0.0.12"), None));
        assert!(!offered(&rel("0.0.13-rc.2"), &v("0.0.13-rc.1"), None));
        assert!(!offered(&rel("0.0.12"), &v("0.0.13-rc.1"), None));
        assert!(offered(&rel("0.0.13"), &v("0.0.13-rc.1"), None));
        assert!(offered(&rel("0.0.14"), &v("0.0.13-rc.1"), None));
        assert!(!offered(&rel("0.0.13"), &v("0.0.13"), None));
        assert!(!offered(
            &rel("0.0.13"),
            &v("0.0.13-rc.1"),
            Some(&v("0.0.13"))
        ));
        assert!(offered(
            &rel("0.0.14"),
            &v("0.0.13-rc.1"),
            Some(&v("0.0.13"))
        ));
    }

    #[test]
    fn download_rejects_non_https_remote_url() {
        let dir = tempfile::tempdir().unwrap();
        let err = download("http://example.com/attune.dmg", &dir.path().join("a.dmg")).unwrap_err();
        assert!(err.contains("HTTPS"), "{err}");
    }
}
