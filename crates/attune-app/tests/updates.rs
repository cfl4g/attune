//! The update check against a fake release feed: a GitHub releases list
//! served over HTTP on this machine, read by the real worker thread, and
//! what the status item's menu then offers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use attune_app::permissions::Permissions;
use attune_app::settings::{FILE, Settings};
use attune_app::shell::{self, MenuEntry, StatusAction};
use attune_app::updates::{
    ARCH, Asked, Install, MEETING_ACTIVE, Schedule, Status, Updates, Version,
};
use attune_core::clock;
use attune_core::date::Timestamp;
use attune_core::session::Phase;

/// A releases feed on this machine: answers every request with `status`
/// and `body`, and keeps each request's head.
struct Feed {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Feed {
    fn serve(status: u16, body: &str) -> Feed {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/repos/owner/releases/releases?per_page=20",
            listener.local_addr().unwrap()
        );
        let body = body.to_owned();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut head = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                seen.lock().unwrap().push(head);
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .ok();
            }
        });
        Feed { url, requests }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// A release as GitHub lists it.
fn release(tag: &str, draft: bool, prerelease: bool, assets: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "tag_name": tag,
        "draft": draft,
        "prerelease": prerelease,
        "html_url": format!("https://github.com/owner/releases/releases/tag/{tag}"),
        "body": "Notes.",
        "assets": assets.iter().map(|name| serde_json::json!({
            "name": name,
            "browser_download_url": format!("https://github.com/owner/releases/releases/download/{tag}/{name}"),
        })).collect::<Vec<_>>(),
    })
}

fn feed_of(releases: Vec<serde_json::Value>) -> String {
    serde_json::Value::Array(releases).to_string()
}

const NOW: Schedule = Schedule {
    first: Duration::ZERO,
    every: Duration::from_secs(3_600),
    retry: Duration::from_secs(3_600),
};

fn current() -> Version {
    Version::parse("0.0.1").unwrap()
}

fn spawn(feed: &Feed, settings: Option<std::path::PathBuf>) -> Updates {
    Updates::spawn(feed.url.clone(), current(), settings, NOW, clock::system()).unwrap()
}

/// The daily check, an hour away: only a check the person asks for runs.
const LATER: Schedule = Schedule {
    first: Duration::from_secs(3_600),
    every: Duration::from_secs(24 * 3_600),
    retry: Duration::from_secs(3_600),
};

/// Waits up to five seconds for `done`.
fn until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..500 {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    done()
}

/// The menu's lines from Settings… to Quit, while the session is `phase`.
fn update_lines(phase: &Phase, status: &Status) -> Vec<(String, Option<StatusAction>)> {
    shell::menu(phase, &Permissions::GRANTED, Some(status), "Attune")
        .into_iter()
        .map(|entry| match entry {
            MenuEntry::Item { title, action } => (title, action),
            MenuEntry::Separator => ("—".to_owned(), None),
        })
        .skip_while(|(title, _)| title != "Settings…")
        .skip(1)
        .collect()
}

#[test]
fn updates_offer_the_newest_published_release_with_this_macs_disk_image() {
    let image = format!("attune-0.3.0-macos-{ARCH}.dmg");
    let feed = Feed::serve(
        200,
        &feed_of(vec![
            release("v9.0.0", true, false, &[]),
            release("v5.0.0", false, true, &[]),
            release("nightly", false, false, &[]),
            release("v0.2.0", false, false, &[]),
            release(
                "v0.3.0",
                false,
                false,
                &["attune-0.3.0-macos-other.dmg", &image],
            ),
            release("v0.0.1", false, false, &[]),
        ]),
    );
    let updates = spawn(&feed, None);
    assert!(until(|| updates.status().available.is_some()), "no offer");
    let release = updates.status().available.unwrap();
    assert_eq!(release.version, Version::parse("0.3.0").unwrap());
    assert_eq!(
        release.page,
        "https://github.com/owner/releases/releases/tag/v0.3.0"
    );
    assert_eq!(
        release.disk_image.as_deref(),
        Some(
            format!("https://github.com/owner/releases/releases/download/v0.3.0/{image}").as_str()
        )
    );
    // One request, which names neither the app's version nor the machine.
    let requests = feed.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("GET /repos/owner/releases/releases?per_page=20 "));
    let head = requests[0].to_ascii_lowercase();
    assert!(head.contains("\r\nuser-agent: attune\r\n"), "{head}");

    // The menu offers it between meetings, and not during one.
    let status = updates.status();
    assert_eq!(
        update_lines(&Phase::Idle, &status)[..6],
        [
            (
                "Check for Updates…".to_owned(),
                Some(StatusAction::CheckForUpdates)
            ),
            ("—".to_owned(), None),
            ("Attune 0.3.0 is available".to_owned(), None),
            (
                "Install Update and Restart".to_owned(),
                Some(StatusAction::InstallUpdate)
            ),
            (
                "What's New…".to_owned(),
                Some(StatusAction::OpenReleasePage)
            ),
            (
                "Skip This Version".to_owned(),
                Some(StatusAction::SkipUpdate)
            ),
        ]
    );
    // Without a disk image, only the notice, What's New… and Skip show.
    let mut no_dmg = status.clone();
    if let Some(release) = no_dmg.available.as_mut() {
        release.disk_image = None;
    }
    assert_eq!(
        update_lines(&Phase::Idle, &no_dmg)[..5],
        [
            (
                "Check for Updates…".to_owned(),
                Some(StatusAction::CheckForUpdates)
            ),
            ("—".to_owned(), None),
            ("Attune 0.3.0 is available".to_owned(), None),
            (
                "What's New…".to_owned(),
                Some(StatusAction::OpenReleasePage)
            ),
            (
                "Skip This Version".to_owned(),
                Some(StatusAction::SkipUpdate)
            ),
        ]
    );
    // While installing, the menu shows progress and What's New…, without
    // Install or Skip.
    let mut working = status.clone();
    working.install = Install::Working("Downloading Attune 0.3.0…".into());
    assert_eq!(
        update_lines(&Phase::Idle, &working)[..5],
        [
            (
                "Check for Updates…".to_owned(),
                Some(StatusAction::CheckForUpdates)
            ),
            ("—".to_owned(), None),
            ("Attune 0.3.0 is available".to_owned(), None),
            ("Downloading Attune 0.3.0…".to_owned(), None),
            (
                "What's New…".to_owned(),
                Some(StatusAction::OpenReleasePage)
            ),
        ]
    );
    assert!(
        !update_lines(&Phase::Recording, &status)
            .iter()
            .any(|(title, _)| title.contains("is available")),
        "no offer while a meeting records"
    );
    updates.stop();
}

#[test]
fn updates_offer_nothing_when_the_app_is_newest_or_github_refuses() {
    let feed = Feed::serve(200, &feed_of(vec![release("v0.0.1", false, false, &[])]));
    let updates = spawn(&feed, None);
    assert!(until(|| feed.requests().len() == 1));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        updates.status(),
        Status::default(),
        "this version is the newest"
    );
    updates.stop();

    let feed = Feed::serve(200, &feed_of(vec![release("v0.3.0", false, false, &[])]));
    let updates =
        Updates::spawn(feed.url.clone(), current(), None, LATER, clock::system()).unwrap();
    updates.check_now();
    assert!(until(|| updates.status().asked == Some(Asked::Answered)));
    assert_eq!(
        updates.status().report(&current()).as_deref(),
        Some("Attune 0.3.0 is available.")
    );
    updates.stop();

    let feed = Feed::serve(403, r#"{"message": "API rate limit exceeded"}"#);
    let updates = spawn(&feed, None);
    assert!(until(|| feed.requests().len() == 1));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        updates.status(),
        Status::default(),
        "a refused check offers nothing"
    );
    updates.stop();
}

#[test]
fn turning_the_check_off_stops_requests_and_is_saved() {
    let feed = Feed::serve(200, &feed_of(vec![release("v0.4.0", false, false, &[])]));
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    Settings::update(&path, |s| s.check_for_updates = Some(false)).unwrap();

    let updates = spawn(&feed, Some(path.clone()));
    assert!(!updates.enabled(), "the saved choice");
    thread::sleep(Duration::from_millis(300));
    assert!(feed.requests().is_empty(), "off: no request");

    updates.set_enabled(true);
    assert!(
        until(|| updates.status().available.is_some()),
        "on: it checks"
    );
    assert_eq!(feed.requests().len(), 1);
    assert_eq!(Settings::load(&path).check_for_updates, Some(true));

    updates.set_enabled(false);
    assert_eq!(updates.status().available, None, "off: the offer goes");
    assert_eq!(Settings::load(&path).check_for_updates, Some(false));
    updates.stop();
}

#[test]
fn install_refuses_during_a_meeting_and_outside_an_app_bundle() {
    let image = format!("attune-0.3.0-macos-{ARCH}.dmg");
    let feed = Feed::serve(
        200,
        &feed_of(vec![release("v0.3.0", false, false, &[&image])]),
    );
    let updates = spawn(&feed, None);
    assert!(until(|| updates.status().available.is_some()));
    let restarted = Arc::new(Mutex::new(false));
    let failed = |updates: &Updates| match updates.status().install {
        Install::Failed(reason) => Some(reason),
        _ => None,
    };

    let flag = restarted.clone();
    updates.install(|| true, move || *flag.lock().unwrap() = true);
    assert!(until(|| failed(&updates).is_some()));
    let reason = failed(&updates).unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(reason, MEETING_ACTIVE);
    }

    // This test runs from no app bundle: the release page is the way.
    let flag = restarted.clone();
    updates.install(|| false, move || *flag.lock().unwrap() = true);
    assert!(until(
        || failed(&updates).is_some_and(|r| r != MEETING_ACTIVE)
    ));
    let reason = failed(&updates).unwrap();
    assert!(
        reason.contains("not an installed app") || reason.contains("only on macOS"),
        "{reason}"
    );
    assert!(
        !*restarted.lock().unwrap(),
        "nothing restarts after a failure"
    );

    // The menu keeps the offer, with the reason and the release page.
    let lines = update_lines(&Phase::Idle, &updates.status());
    assert_eq!(lines[2].0, "Attune 0.3.0 is available");
    assert_eq!(lines[3], (format!("Not installed: {reason}"), None));
    assert_eq!(
        lines[4],
        (
            "What's New…".to_owned(),
            Some(StatusAction::OpenReleasePage)
        )
    );
    updates.stop();
}

#[test]
fn check_for_updates_reports_up_to_date_or_why_not_whatever_the_setting() {
    let feed = Feed::serve(200, &feed_of(vec![release("v0.0.1", false, false, &[])]));
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    Settings::update(&path, |s| s.check_for_updates = Some(false)).unwrap();
    let updates = Updates::spawn(
        feed.url.clone(),
        current(),
        Some(path),
        LATER,
        clock::system(),
    )
    .unwrap();
    let woken = Arc::new(Mutex::new(0));
    let count = woken.clone();
    updates.subscribe(move || *count.lock().unwrap() += 1);
    assert_eq!(updates.status().report(&current()), None, "nobody asked");

    updates.check_now();
    assert_eq!(updates.status().asked, Some(Asked::Checking));
    assert!(until(|| updates.status().asked == Some(Asked::Answered)));
    assert_eq!(
        feed.requests().len(),
        1,
        "checked though the setting is off"
    );
    assert_eq!(
        updates.status().report(&current()).as_deref(),
        Some("Attune 0.0.1 is up to date.")
    );
    assert!(
        until(|| *woken.lock().unwrap() >= 2),
        "listeners hear the check and its answer"
    );
    updates.stop();

    let feed = Feed::serve(200, &feed_of(vec![release("v0.3.0", false, false, &[])]));
    let updates =
        Updates::spawn(feed.url.clone(), current(), None, LATER, clock::system()).unwrap();
    updates.check_now();
    assert!(until(|| updates.status().asked == Some(Asked::Answered)));
    assert_eq!(
        updates.status().report(&current()).as_deref(),
        Some("Attune 0.3.0 is available.")
    );
    updates.stop();

    let feed = Feed::serve(403, r#"{"message": "API rate limit exceeded"}"#);
    let updates =
        Updates::spawn(feed.url.clone(), current(), None, LATER, clock::system()).unwrap();
    updates.check_now();
    assert!(until(|| matches!(
        updates.status().asked,
        Some(Asked::Failed(_))
    )));
    assert_eq!(
        updates.status().report(&current()).as_deref(),
        Some("Couldn't check for updates: GitHub's request limit was reached.")
    );
    updates.stop();
}

#[test]
fn skip_this_version_keeps_that_release_quiet_until_a_newer_one_or_a_check() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    let feed = Feed::serve(200, &feed_of(vec![release("v0.3.0", false, false, &[])]));
    let updates = spawn(&feed, Some(path.clone()));
    assert!(until(|| Settings::load(&path).update_available.is_some()));
    updates.skip();
    assert_eq!(updates.status().available, None, "skipped: the offer goes");
    let saved = Settings::load(&path);
    assert_eq!(saved.skipped_version, Version::parse("0.3.0"));
    assert_eq!(saved.update_available, None);
    updates.stop();

    // The next launch checks again and finds the same release: still quiet.
    // Remembered checks are cleared so it checks at once.
    Settings::update(&path, |s| s.last_update_check = None).unwrap();
    let updates = spawn(&feed, Some(path.clone()));
    // The worker saves the check once it has weighed the answer, so the
    // status is final when the file has it.
    assert!(until(|| Settings::load(&path).last_update_check.is_some()));
    assert_eq!(feed.requests().len(), 2);
    assert_eq!(
        updates.status().available,
        None,
        "the skipped one stays quiet"
    );
    // Asking offers it again, and forgets the skip. The status says so
    // before the file does.
    updates.check_now();
    assert!(until(|| updates.status().asked == Some(Asked::Answered)));
    assert_eq!(
        updates.status().available.map(|r| r.version),
        Version::parse("0.3.0")
    );
    assert!(
        until(|| Settings::load(&path).skipped_version.is_none()),
        "the skip is forgotten in settings.json"
    );
    updates.skip();
    updates.stop();

    // A newer release is offered, skip or not.
    Settings::update(&path, |s| s.last_update_check = None).unwrap();
    let newer = Feed::serve(200, &feed_of(vec![release("v0.4.0", false, false, &[])]));
    let updates = spawn(&newer, Some(path));
    assert!(until(|| updates.status().available.is_some()));
    assert_eq!(
        updates.status().available.map(|r| r.version),
        Version::parse("0.4.0")
    );
    updates.stop();
}

#[test]
fn the_last_check_and_its_release_are_remembered_across_launches() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE);
    let feed = Feed::serve(200, &feed_of(vec![release("v0.3.0", false, false, &[])]));
    let updates = spawn(&feed, Some(path.clone()));
    assert!(until(|| Settings::load(&path).update_available.is_some()));
    updates.stop();
    let saved = Settings::load(&path);
    let found = saved.update_available.clone().unwrap();
    assert_eq!(found.version, Version::parse("0.3.0").unwrap());
    assert_eq!(found.notes, "Notes.");
    let checked = saved.last_update_check.unwrap();
    let now = Timestamp::from_system(clock::system().wall());
    assert!(
        checked <= now && now.unix() - checked.unix() < 60,
        "{checked:?}"
    );

    // The next launch, within the day: the release is offered at once, and
    // GitHub is not asked again.
    let updates = spawn(&feed, Some(path.clone()));
    assert_eq!(updates.status().available, Some(found.clone()));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(feed.requests().len(), 1, "no second request the same day");
    updates.stop();

    // A day later it checks soon after launch; this build being the
    // release, it is offered no more.
    Settings::update(&path, |s| {
        s.last_update_check = Some(checked.shifted(-25 * 3_600));
    })
    .unwrap();
    let updates = Updates::spawn(
        feed.url.clone(),
        Version::parse("0.3.0").unwrap(),
        Some(path.clone()),
        NOW,
        clock::system(),
    )
    .unwrap();
    assert_eq!(
        updates.status().available,
        None,
        "not newer than this build"
    );
    assert!(until(|| feed.requests().len() == 2), "a day later: checked");
    updates.stop();
}

#[test]
fn final_release_is_never_offered_a_release_candidate() {
    let installed = Version::parse("0.0.12").unwrap();
    let feed = Feed::serve(
        200,
        &feed_of(vec![
            release("v0.0.13-rc.1", false, true, &[]),
            // Even a candidate mistakenly published without GitHub's prerelease flag is ignored.
            release("v0.0.13-rc.2", false, false, &[]),
            release("v0.0.12", false, false, &[]),
        ]),
    );
    let updates = Updates::spawn(
        feed.url.clone(),
        installed.clone(),
        None,
        LATER,
        clock::system(),
    )
    .unwrap();
    updates.check_now();
    assert!(until(|| updates.status().asked == Some(Asked::Answered)));
    assert_eq!(updates.status().available, None);
    assert_eq!(
        updates.status().report(&installed).as_deref(),
        Some("Attune 0.0.12 is up to date.")
    );
    updates.stop();
}

#[test]
fn release_candidate_is_offered_matching_or_newer_final_release_only() {
    let rc1 = Version::parse("0.0.13-rc.1").unwrap();

    // Only older finals and newer candidates in the feed: stay up to date.
    let rc_feed = Feed::serve(
        200,
        &feed_of(vec![
            release("v0.0.13-rc.2", false, true, &[]),
            release("v0.0.13-rc.3", false, false, &[]),
            release("v0.0.12", false, false, &[]),
        ]),
    );
    let updates = Updates::spawn(
        rc_feed.url.clone(),
        rc1.clone(),
        None,
        LATER,
        clock::system(),
    )
    .unwrap();
    updates.check_now();
    assert!(until(|| updates.status().asked == Some(Asked::Answered)));
    assert_eq!(updates.status().available, None);
    assert_eq!(
        updates.status().report(&rc1).as_deref(),
        Some("Attune 0.0.13-rc.1 is up to date.")
    );
    updates.stop();

    // Matching final release (0.0.13) is offered to 0.0.13-rc.1.
    let image = format!("attune-0.0.13-macos-{ARCH}.dmg");
    let matching_final = Feed::serve(
        200,
        &feed_of(vec![
            release("v0.0.13-rc.2", false, true, &[]),
            release("v0.0.13", false, false, &[&image]),
            release("v0.0.12", false, false, &[]),
        ]),
    );
    let updates = Updates::spawn(
        matching_final.url.clone(),
        rc1.clone(),
        None,
        NOW,
        clock::system(),
    )
    .unwrap();
    assert!(until(|| updates.status().available.is_some()));
    let found = updates.status().available.unwrap();
    assert_eq!(found.version, Version::parse("0.0.13").unwrap());
    assert!(found.disk_image.is_some());
    updates.stop();

    // A newer final release (0.0.14) is also offered to 0.0.13-rc.1.
    let newer_final = Feed::serve(200, &feed_of(vec![release("v0.0.14", false, false, &[])]));
    let updates = Updates::spawn(newer_final.url.clone(), rc1, None, NOW, clock::system()).unwrap();
    assert!(until(|| updates.status().available.is_some()));
    assert_eq!(
        updates.status().available.unwrap().version,
        Version::parse("0.0.14").unwrap()
    );
    updates.stop();
}
