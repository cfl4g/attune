//! The system-audio track from only the app a call runs in: Zoom, Teams,
//! Webex, Slack, Discord, or a browser with Google Meet in it.
//!
//! Which app: an app recording from an input is in a call, which also
//! finds a call in a
//! browser; before anyone joins, a single open call app is assumed; the app
//! recorded stays while it runs unless another app is in a call and it is
//! not; and detection repeats while recording, so a call joined later is
//! picked up. Only call apps and browsers count, so dictation and voice
//! assistants listening in the background don't.
//!
//! Which process belongs to which app is Hex's mapping
//! (`canonical_bundle_id_for` in `src/microphone_activity.rs`,
//! anomalyco/hex@e8cbeb9): helpers such as `com.google.Chrome.helper` and
//! Zoom's `us.zoom.caphost` belong to their app, and Safari plays through a
//! WebKit process told apart by its name. The tap is Hex's per-process tap
//! (`BrowserTap` in `src/audio/browser_media.rs`): a mono mixdown of the
//! app's processes. Attune asks Core Audio which processes have audio,
//! rather than which apps run, since only those can be tapped.
//!
//! The track never waits on the app: until a call app is found, and while
//! its tap delivers nothing (a tap of a few processes is silent while they
//! play nothing, as Hex's `BrowserTap` notes), the track is silence, paced
//! a little behind the clock. FaceTime is left out: its call audio runs in
//! `avconferenced`, not in the app; "all system audio" records it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use attune_core::clock::Clock;
use attune_core::engine::{AudioKind, EngineError};

use crate::capture::{Delivery, Input, Stream};

/// A Core Audio process, as the call-app input sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioProcess {
    /// Core Audio's process object: what a tap takes.
    pub object: u32,
    /// Its bundle identifier (`com.google.Chrome.helper`).
    pub bundle_id: String,
    /// Its name, read only where the bundle identifier can't tell the app
    /// (`com.apple.WebKit.GPU`).
    pub name: Option<String>,
    /// Whether it is recording from an input now.
    pub running_input: bool,
}

/// What the call-app input asks of the system: which processes have audio,
/// and a tap of some of them. Core Audio on macOS; a fake in tests.
pub trait Processes: Send + 'static {
    /// Every process with audio but Attune.
    fn list(&mut self) -> Result<Vec<AudioProcess>, String>;
    /// A mono tap of what `objects` play.
    fn tap(&mut self, objects: &[u32]) -> Result<Box<dyn Stream>, EngineError>;
}

/// The call apps: a process of one of these recording from an input is a
/// call (by Hex's canonical identifiers).
const CALL_APPS: [&str; 5] = [
    "us.zoom.xos",
    "com.microsoft.teams2",
    "com.webex.meetingmanager",
    "com.tinyspeck.slackmacgap",
    "com.hnc.Discord",
];

/// Bundle identifiers (lowercase) and the app they belong to, they and
/// anything under them (`<id>.helper`): Hex's table, for the call apps and
/// the browsers a call can run in. Any other process is no call app.
const OWNERS: [(&str, &str); 26] = [
    ("us.zoom.xos", "us.zoom.xos"),
    ("us.zoom.cpthost", "us.zoom.xos"),
    ("us.zoom.caphost", "us.zoom.xos"),
    ("us.zoom.aomhost", "us.zoom.xos"),
    ("us.zoom.zoomcefhelper", "us.zoom.xos"),
    ("us.zoom.zccimeetinghost", "us.zoom.xos"),
    ("us.zoom.zoomphone", "us.zoom.xos"),
    ("us.zoom.zoomhybridconf", "us.zoom.xos"),
    ("com.microsoft.teams2", "com.microsoft.teams2"),
    ("com.microsoft.teams", "com.microsoft.teams2"),
    ("com.webex.meetingmanager", "com.webex.meetingmanager"),
    ("com.cisco.webexmeetingsapp", "com.webex.meetingmanager"),
    // The current Webex app uses Spark's bundle id, helpers included.
    ("cisco-systems.spark", "com.webex.meetingmanager"),
    ("com.tinyspeck.slackmacgap", "com.tinyspeck.slackmacgap"),
    ("com.hnc.discord", "com.hnc.Discord"),
    ("com.google.chrome", "com.google.Chrome"),
    ("com.apple.safari", "com.apple.Safari"),
    ("com.microsoft.edgemac", "com.microsoft.edgemac"),
    ("company.thebrowser.browser", "company.thebrowser.Browser"),
    ("com.brave.browser", "com.brave.Browser"),
    ("org.mozilla.firefox", "org.mozilla.firefox"),
    ("org.mozilla.plugincontainer", "org.mozilla.firefox"),
    ("com.vivaldi.vivaldi", "com.vivaldi.Vivaldi"),
    ("com.operasoftware.opera", "com.operasoftware.Opera"),
    ("com.hnc.discordcanary", "com.hnc.Discord"),
    ("com.hnc.discordptb", "com.hnc.Discord"),
];

/// The call app or browser `process` belongs to, if any.
pub fn app_of(process: &AudioProcess) -> Option<&'static str> {
    let bundle = process.bundle_id.to_ascii_lowercase();
    // Safari plays through WebKit's GPU process, named after the app it
    // serves ("Safari Graphics and Media"); other apps' WebKit is not Safari.
    if bundle == "com.apple.webkit.gpu" {
        return process
            .name
            .as_deref()
            .is_some_and(|name| name.to_ascii_lowercase().starts_with("safari"))
            .then_some("com.apple.Safari");
    }
    OWNERS.iter().find_map(|(prefix, app)| {
        bundle
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            .then_some(*app)
    })
}

/// The name a person knows `app` by (Hex's `canonical_application_name`).
pub fn app_name(app: &str) -> &str {
    match app {
        "us.zoom.xos" => "Zoom",
        "com.microsoft.teams2" => "Microsoft Teams",
        "com.webex.meetingmanager" => "Webex",
        "com.tinyspeck.slackmacgap" => "Slack",
        "com.hnc.Discord" => "Discord",
        "com.google.Chrome" => "Google Chrome",
        "com.apple.Safari" => "Safari",
        "com.microsoft.edgemac" => "Microsoft Edge",
        "company.thebrowser.Browser" => "Arc",
        "com.brave.Browser" => "Brave Browser",
        "org.mozilla.firefox" => "Firefox",
        "com.vivaldi.Vivaldi" => "Vivaldi",
        "com.operasoftware.Opera" => "Opera",
        other => other,
    }
}

fn is_call_app(app: &str) -> bool {
    CALL_APPS.contains(&app)
}

/// The apps in a call: those with a process recording from an input, call
/// apps first.
pub fn in_call(processes: &[AudioProcess]) -> Vec<&'static str> {
    let mut apps = distinct(
        processes
            .iter()
            .filter(|process| process.running_input)
            .filter_map(app_of),
    );
    apps.sort_by_key(|app| !is_call_app(app));
    apps
}

/// Each app once, in the order first seen.
fn distinct(apps: impl Iterator<Item = &'static str>) -> Vec<&'static str> {
    let mut seen = Vec::new();
    for app in apps {
        if !seen.contains(&app) {
            seen.push(app);
        }
    }
    seen
}

/// The app to record: one in a call, a call app before a browser; else the
/// one call app open; else none.
pub fn choose(processes: &[AudioProcess]) -> Option<&'static str> {
    if let Some(&app) = in_call(processes).first() {
        return Some(app);
    }
    let open = distinct(
        processes
            .iter()
            .filter_map(app_of)
            .filter(|app| is_call_app(app)),
    );
    match open.as_slice() {
        [only] => Some(only),
        _ => None,
    }
}

/// The app to record next, given the one recorded now: it stays while it
/// has audio, unless another app is in a call and it is not.
pub fn follow(current: Option<&str>, processes: &[AudioProcess]) -> Option<&'static str> {
    if let Some(current) = current
        && let Some(app) = processes
            .iter()
            .filter_map(app_of)
            .find(|app| *app == current)
    {
        let calls = in_call(processes);
        if calls.is_empty() || calls.contains(&app) {
            return Some(app);
        }
    }
    choose(processes)
}

/// The process objects of `app`, in order.
fn objects_of(app: &str, processes: &[AudioProcess]) -> Vec<u32> {
    let mut objects: Vec<u32> = processes
        .iter()
        .filter(|process| app_of(process) == Some(app))
        .map(|process| process.object)
        .collect();
    objects.sort_unstable();
    objects
}

/// The system-audio track from the app a call runs in, following the call
/// from app to app. The supervisor asks [`Input::moved`] once a second; the
/// app or its processes changing reopens the tap.
pub struct CallApp<P: Processes> {
    processes: P,
    clock: Arc<dyn Clock>,
    /// The app tapped now and its process objects; `None` records silence.
    tapped: Option<(&'static str, Vec<u32>)>,
}

impl<P: Processes> CallApp<P> {
    pub fn new(processes: P, clock: Arc<dyn Clock>) -> Self {
        CallApp {
            processes,
            clock,
            tapped: None,
        }
    }

    /// What to tap now: the app to follow and its processes.
    fn target(&mut self) -> Result<Option<(&'static str, Vec<u32>)>, String> {
        let processes = self.processes.list()?;
        let current = self.tapped.as_ref().map(|(app, _)| *app);
        Ok(follow(current, &processes).map(|app| (app, objects_of(app, &processes))))
    }
}

impl<P: Processes> Input for CallApp<P> {
    fn kind(&self) -> AudioKind {
        AudioKind::System
    }

    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError> {
        let target = self.target().map_err(|error| {
            EngineError(format!("Could not list the apps playing audio: {error}"))
        })?;
        let tap = match &target {
            Some((app, objects)) => {
                let tap = self.processes.tap(objects)?;
                eprintln!("attune: recording {} and the microphone", app_name(app));
                Some(tap)
            }
            None => {
                if self.tapped.is_some() {
                    eprintln!("attune: the call app closed; recording the microphone only");
                }
                None
            }
        };
        self.tapped = target;
        Ok(Box::new(Continuous::new(tap, self.clock.clone())))
    }

    fn moved(&mut self) -> bool {
        // A listing that fails keeps what is tapped.
        self.target().is_ok_and(|target| target != self.tapped)
    }
}

/// How far behind the clock silence is filled: past any tap buffer still on
/// its way, well inside the timeline's 250 ms holdback.
const FILL_LAG: Duration = Duration::from_millis(100);
/// The longest a read waits before filling.
const FILL_STEP: Duration = Duration::from_millis(50);
/// The rate silence comes at without a tap.
const SILENCE_RATE: u32 = 16_000;

/// A tap, or none, that never leaves its track waiting: time the tap did not
/// deliver is silence once it is [`FILL_LAG`] old.
struct Continuous {
    tap: Option<Box<dyn Stream>>,
    clock: Arc<dyn Clock>,
    rate: u32,
    /// Where delivered audio, tapped or filled, ends.
    covered: Instant,
}

impl Continuous {
    fn new(tap: Option<Box<dyn Stream>>, clock: Arc<dyn Clock>) -> Self {
        let rate = tap.as_ref().map_or(SILENCE_RATE, |tap| tap.sample_rate());
        let covered = clock.now();
        Continuous {
            tap,
            clock,
            rate,
            covered,
        }
    }
}

impl Stream for Continuous {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn next(&mut self, timeout: Duration) -> Delivery {
        let wait = timeout.min(FILL_STEP);
        match &mut self.tap {
            Some(tap) => match tap.next(wait) {
                Delivery::Audio { samples, ended_at } => {
                    self.covered = self.covered.max(ended_at);
                    return Delivery::Audio { samples, ended_at };
                }
                Delivery::Failed(error) => return Delivery::Failed(error),
                Delivery::Nothing => {}
            },
            None => self.clock.sleep(wait),
        }
        let Some(until) = self.clock.now().checked_sub(FILL_LAG) else {
            return Delivery::Nothing;
        };
        let count = until
            .saturating_duration_since(self.covered)
            .as_micros()
            .saturating_mul(u128::from(self.rate))
            / 1_000_000;
        if count == 0 {
            return Delivery::Nothing;
        }
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        // End exactly where `count` samples from `covered` end, so the
        // fills join without rounding drift.
        let ended_at = self.covered + Duration::from_secs_f64(count as f64 / f64::from(self.rate));
        self.covered = ended_at;
        Delivery::Audio {
            samples: vec![0.0; count],
            ended_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(object: u32, bundle_id: &str, running_input: bool) -> AudioProcess {
        AudioProcess {
            object,
            bundle_id: bundle_id.into(),
            name: None,
            running_input,
        }
    }

    fn running(bundle_ids: &[&str]) -> Vec<AudioProcess> {
        bundle_ids
            .iter()
            .enumerate()
            .map(|(n, id)| process(n as u32 + 1, id, false))
            .collect()
    }

    fn with_input(mut processes: Vec<AudioProcess>, capturing: &[&str]) -> Vec<AudioProcess> {
        for (n, id) in capturing.iter().enumerate() {
            processes.push(process(100 + n as u32, id, true));
        }
        processes
    }

    #[test]
    fn the_app_recording_from_the_microphone_is_the_call() {
        let open = running(&[
            "com.microsoft.teams2",
            "com.google.Chrome",
            "com.apple.controlcenter",
        ]);
        // Google Meet in Chrome while Teams idles in the background.
        assert_eq!(
            choose(&with_input(open.clone(), &["com.google.Chrome.helper"])),
            Some("com.google.Chrome")
        );
        let safari = AudioProcess {
            name: Some("Safari Graphics and Media".into()),
            ..process(200, "com.apple.WebKit.GPU", true)
        };
        let mut meet_in_safari = open.clone();
        meet_in_safari.push(safari);
        assert_eq!(choose(&meet_in_safari), Some("com.apple.Safari"));
        // Mail's WebKit recording is not Safari, and not a call.
        let mail = AudioProcess {
            name: Some("Mail Graphics and Media".into()),
            ..process(201, "com.apple.WebKit.GPU", true)
        };
        assert_eq!(app_of(&mail), None);
        // A call app in a call goes before a browser in one.
        assert_eq!(
            choose(&with_input(
                open.clone(),
                &["com.google.Chrome.helper", "com.microsoft.teams2.helper"]
            )),
            Some("com.microsoft.teams2")
        );
        // Background listeners are not calls; with one call app open, it is assumed.
        assert_eq!(
            choose(&with_input(open.clone(), &["com.apple.controlcenter"])),
            Some("com.microsoft.teams2")
        );
        // Teams' helper apart from Teams is still one call app.
        let mut helpers = open.clone();
        helpers.push(process(8, "com.microsoft.teams2.helper", false));
        assert_eq!(choose(&helpers), Some("com.microsoft.teams2"));
        let mut two = open.clone();
        two.push(process(9, "us.zoom.xos", false));
        assert_eq!(choose(&two), None);
        assert_eq!(choose(&running(&["com.google.Chrome"])), None);
    }

    #[test]
    fn following_picks_up_a_call_that_starts_later_and_moves_with_it() {
        // Nothing to record until Teams opens.
        assert_eq!(follow(None, &running(&["com.google.Chrome"])), None);
        let open = running(&["com.google.Chrome", "com.microsoft.teams2"]);
        assert_eq!(follow(None, &open), Some("com.microsoft.teams2"));
        // Teams idles while the call happens in Google Meet.
        assert_eq!(
            follow(
                Some("com.microsoft.teams2"),
                &with_input(open.clone(), &["com.google.Chrome.helper"])
            ),
            Some("com.google.Chrome")
        );
        // Muting or a pause in the call keeps the app; quitting it lets go.
        assert_eq!(
            follow(Some("com.google.Chrome"), &open),
            Some("com.google.Chrome")
        );
        assert_eq!(
            follow(
                Some("com.google.Chrome"),
                &with_input(
                    open.clone(),
                    &["com.microsoft.teams2.helper", "com.google.Chrome.helper"]
                )
            ),
            Some("com.google.Chrome")
        );
        assert_eq!(
            follow(Some("us.zoom.xos"), &open),
            Some("com.microsoft.teams2")
        );
    }

    #[test]
    fn an_app_is_tapped_with_its_helpers_and_nothing_else() {
        let processes = vec![
            process(7, "us.zoom.xos", false),
            process(3, "us.zoom.caphost", true),
            process(5, "com.google.Chrome.helper", false),
            process(4, "us.zoomer.other", false),
        ];
        assert_eq!(objects_of("us.zoom.xos", &processes), vec![3, 7]);
    }
}
