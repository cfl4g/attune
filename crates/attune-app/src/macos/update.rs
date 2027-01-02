//! Installing an update over the running app: the new copy is
//! unpacked beside the installed bundle (same volume), its identifier,
//! version and code signature are checked, and the two bundles swap in one
//! step (`renamex_np` with `RENAME_SWAP`). The old bundle waits beside the
//! new one until the new one launches and removes it.
//!
//! Attune checks the running app's own designated requirement: its identifier
//! and signing certificate, which macOS keys the microphone and
//! screen-recording grants to, so an update keeps them. An ad-hoc copy has no
//! certificate to match, so it never updates itself. Attune's releases are the
//! DMGs `scripts/package-app.sh` makes, mounted with `hdiutil`.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::updates::Version;

/// Pauses between retries when `hdiutil attach` reports
/// `Resource temporarily unavailable` (starting point: 0.5 + 1 + 2 + 4 + 8 + 14 = 29.5 s).
const ATTACH_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(14),
];

const HDIUTIL_BUSY: &str = "Resource temporarily unavailable";

/// Unpacked updates, and after a swap the replaced bundle, live in
/// `.<name>-update-<version>` beside the installed bundle.
fn staging_prefix(bundle: &Path) -> String {
    let name = bundle
        .file_stem()
        .map_or_else(|| "Attune".into(), |name| name.to_string_lossy());
    format!(".{name}-update-")
}

/// Installs releases over one bundle.
pub struct Installer {
    bundle: PathBuf,
    identifier: String,
    /// The code requirement a new copy must satisfy.
    requirement: String,
}

impl Installer {
    /// For the running app: its bundle, identifier and designated
    /// requirement. Fails, with what to do instead, outside a bundle or for
    /// an ad-hoc signed copy.
    pub fn for_running_app() -> Result<Installer, String> {
        let bundle = running_bundle().ok_or(
            "This copy of Attune is not an installed app, so it cannot replace itself. \
             Download the update from its release page.",
        )?;
        Ok(Installer {
            identifier: plist_value(&bundle, "CFBundleIdentifier")?,
            requirement: designated_requirement(&bundle)?,
            bundle,
        })
    }

    /// Replaces the bundle with the app in `disk_image` once it is
    /// `version`, carries the same identifier and satisfies the requirement.
    /// `meeting_active` is asked again just before the swap. On any failure
    /// the installed bundle is untouched and the staging folder is gone.
    pub fn install(
        &self,
        disk_image: &Path,
        version: &Version,
        meeting_active: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let parent = self
            .bundle
            .parent()
            .ok_or("The app has no folder to update in.")?;
        let staging = parent.join(format!("{}{version}", staging_prefix(&self.bundle)));
        if staging.exists() {
            fs::remove_dir_all(&staging).map_err(|e| e.to_string())?;
        }
        // Creating the folder is the check that this user may replace the
        // app here: not a read-only volume or a translocated copy.
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&staging)
                .map_err(|error| {
                    format!(
                        "Attune cannot replace itself in {}: {error}. \
                         Download the update from its release page.",
                        parent.display()
                    )
                })?;
        }
        let result = self.stage_and_swap(disk_image, &staging, version, meeting_active);
        if result.is_err() {
            fs::remove_dir_all(&staging).ok();
        }
        result
    }

    fn stage_and_swap(
        &self,
        disk_image: &Path,
        staging: &Path,
        version: &Version,
        meeting_active: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let mount = staging.join("image");
        attach_disk_image(disk_image, &mount, meeting_active)?;
        let copied = app_in(&mount).and_then(|app| {
            verify(&app, &self.identifier, version, &self.requirement)?;
            let staged = staging.join(app.file_name().unwrap_or_default());
            run(Command::new("/usr/bin/ditto").arg(&app).arg(&staged))?;
            Ok(staged)
        });
        // Detached whether or not the copy worked.
        detach_mount(&mount);
        let staged = copied?;
        verify(&staged, &self.identifier, version, &self.requirement)?;
        if meeting_active() {
            return Err(crate::updates::MEETING_ACTIVE.to_owned());
        }
        swap(&staged, &self.bundle)
    }

    /// Opens the installed bundle once this process has exited, since only
    /// one copy runs at a time; the caller then quits.
    pub fn relaunch(&self) -> Result<(), String> {
        Command::new("/bin/sh")
            .args([
                "-c",
                "while kill -0 \"$ATTUNE_PID\" 2>/dev/null; do sleep 0.2; done; \
                 exec /usr/bin/open \"$ATTUNE_BUNDLE\"",
            ])
            .env("ATTUNE_PID", std::process::id().to_string())
            .env("ATTUNE_BUNDLE", &self.bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(drop)
            .map_err(|e| format!("Attune could not restart: {e}"))
    }
}

/// Removes what an earlier update left beside the running bundle: the
/// replaced copy once the new one runs, or a staging folder never swapped
/// in.
pub fn finish_on_launch() {
    if let Some(bundle) = running_bundle() {
        remove_staging(&bundle);
    }
}

fn remove_staging(bundle: &Path) {
    let (Some(parent), prefix) = (bundle.parent(), staging_prefix(bundle)) else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix)
            && let Err(error) = fs::remove_dir_all(entry.path())
        {
            eprintln!(
                "attune-app: could not remove an earlier update {}: {error}",
                entry.path().display()
            );
        }
    }
}

/// The running `.app`, when this executable is inside one.
fn running_bundle() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = executable.parent()?.parent()?.parent()?;
    (bundle.extension().is_some_and(|e| e == "app") && bundle.join("Contents/Info.plist").is_file())
        .then(|| bundle.to_path_buf())
}

/// The app at the top of a mounted disk image (real directory, never a symlink).
fn app_in(mount: &Path) -> Result<PathBuf, String> {
    fs::read_dir(mount)
        .map_err(|e| e.to_string())?
        .flatten()
        .find(|entry| {
            entry.file_type().is_ok_and(|t| t.is_dir())
                && entry.path().extension().is_some_and(|e| e == "app")
        })
        .map(|entry| entry.path())
        .ok_or_else(|| "The disk image holds no app.".to_owned())
}

/// `bundle`'s designated requirement, as `codesign` states it. An ad-hoc
/// signature's is its own code hash, which no other build satisfies.
fn designated_requirement(bundle: &Path) -> Result<String, String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["--display", "--requirements", "-"])
        .arg(bundle)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run codesign: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let requirement = text
        .lines()
        .find_map(|line| line.strip_prefix("designated => "))
        .map(str::trim)
        .filter(|_| output.status.success());
    match requirement {
        Some(requirement) if !requirement.starts_with("cdhash") => Ok(requirement.to_owned()),
        _ => Err(
            "This copy of Attune is not signed with a certificate, so the update's \
             signature cannot be checked against it. Download the update from its release page."
                .to_owned(),
        ),
    }
}

/// Checks the staged bundle's identifier, version and code signature
/// against `requirement` before anything runs from it.
fn verify(
    bundle: &Path,
    identifier: &str,
    version: &Version,
    requirement: &str,
) -> Result<(), String> {
    let found = plist_value(bundle, "CFBundleIdentifier")?;
    if found != identifier {
        return Err(format!("The update is {found}, not {identifier}."));
    }
    let short = plist_value(bundle, "CFBundleShortVersionString")?;
    let (actual_text, actual_version) = match plist_value(bundle, "AttuneVersion") {
        Ok(full) => {
            let parsed = Version::parse(&full);
            if parsed.as_ref().is_none_or(|v| v.short_string() != short) {
                return Err(format!(
                    "The disk image holds mismatched versions ({short} / {full}), not {version}."
                ));
            }
            (full, parsed)
        }
        Err(_) => (short.clone(), Version::parse(&short)),
    };
    if actual_version.as_ref() != Some(version) {
        return Err(format!(
            "The disk image holds version {actual_text}, not {version}."
        ));
    }
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={requirement}"))
        .arg(bundle))
    .map_err(|_| {
        "The update is not signed by the same certificate as this copy of Attune. \
         Nothing was replaced."
            .to_owned()
    })
}

/// A value of `bundle`'s Info.plist.
fn plist_value(bundle: &Path, key: &str) -> Result<String, String> {
    let output = Command::new("/usr/libexec/PlistBuddy")
        .arg("-c")
        .arg(format!("Print :{key}"))
        .arg(bundle.join("Contents/Info.plist"))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("The app's Info.plist has no {key}."));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Exchanges the two bundles in one step: afterwards `installed` holds the
/// update and `update` the previous copy.
fn swap(update: &Path, installed: &Path) -> Result<(), String> {
    let path = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let (from, to) = (path(update)?, path(installed)?);
    // SAFETY: both strings are NUL-terminated and outlive the call, which
    // only reads them.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(format!(
            "The app could not be replaced: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Runs `command`; its error output on failure.
fn run(command: &mut Command) -> Result<(), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Mounts `disk_image` at `mount`, retrying transient
/// `Resource temporarily unavailable` failures from `hdiutil`.
fn attach_disk_image(
    disk_image: &Path,
    mount: &Path,
    meeting_active: &dyn Fn() -> bool,
) -> Result<(), String> {
    attach_with_retry(
        ATTACH_RETRY_DELAYS,
        meeting_active,
        &mut std::thread::sleep,
        &mut || {
            run(Command::new("/usr/bin/hdiutil")
                .args([
                    "attach",
                    "-nobrowse",
                    "-readonly",
                    "-noautoopen",
                    "-mountpoint",
                ])
                .arg(mount)
                .arg(disk_image))
        },
        &mut || {
            detach_mount(mount);
            if mount.exists() {
                fs::remove_dir_all(mount).ok();
            }
        },
    )
}

fn detach_mount(mount: &Path) {
    run(Command::new("/usr/bin/hdiutil")
        .args(["detach", "-force"])
        .arg(mount))
    .ok();
}

fn attach_with_retry(
    delays: &[Duration],
    cancelled: &dyn Fn() -> bool,
    sleep: &mut dyn FnMut(Duration),
    attach: &mut dyn FnMut() -> Result<(), String>,
    cleanup: &mut dyn FnMut(),
) -> Result<(), String> {
    let mut delays = delays.iter().copied();
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        match attach() {
            Ok(()) => return Ok(()),
            Err(error) => {
                cleanup();
                if !error.contains(HDIUTIL_BUSY) {
                    return Err(format!("The disk image could not be opened: {error}"));
                }
                let Some(delay) = delays.next() else {
                    return Err(format!("The disk image could not be opened: {error}"));
                };
                if cancelled() {
                    return Err(crate::updates::MEETING_ACTIVE.to_owned());
                }
                eprintln!(
                    "attune-app: hdiutil attach busy (attempt {attempt}), retrying in {}ms: {error}",
                    delay.as_millis()
                );
                sleep(delay);
                if cancelled() {
                    return Err(crate::updates::MEETING_ACTIVE.to_owned());
                }
            }
        }
    }
}

#[cfg(test)]
impl Installer {
    fn new(bundle: PathBuf, identifier: &str, requirement: &str) -> Installer {
        Installer {
            bundle,
            identifier: identifier.to_owned(),
            requirement: requirement.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "com.example.attune-update-test";

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// A minimal ad-hoc signed `Attune.app` of `identifier` and
    /// `version` in `root`, with strictly numeric `CFBundleShortVersionString`
    /// and full `AttuneVersion`, as `scripts/build-app.sh` writes them.
    fn bundle(root: &Path, identifier: &str, version: &str) -> PathBuf {
        let short = Version::parse(version)
            .map(|parsed| parsed.short_string())
            .unwrap_or_else(|| version.to_owned());
        bundle_with_versions(root, identifier, &short, Some(version))
    }

    fn bundle_with_versions(
        root: &Path,
        identifier: &str,
        short_version: &str,
        full_version: Option<&str>,
    ) -> PathBuf {
        let bundle = root.join("Attune.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::copy("/usr/bin/true", bundle.join("Contents/MacOS/attune-app")).unwrap();
        let full_entry = full_version
            .map(|v| format!("<key>AttuneVersion</key><string>{v}</string>"))
            .unwrap_or_default();
        fs::write(
            bundle.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                 <key>CFBundleIdentifier</key><string>{identifier}</string>\
                 <key>CFBundleExecutable</key><string>attune-app</string>\
                 <key>CFBundleShortVersionString</key><string>{short_version}</string>\
                 {full_entry}\
                 </dict></plist>"
            ),
        )
        .unwrap();
        run(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--identifier", identifier])
            .arg(&bundle))
        .unwrap();
        bundle
    }

    /// A disk image holding `app`, as `scripts/package-app.sh` makes one.
    fn disk_image(app: &Path, out: &Path) -> PathBuf {
        let image = out.join("update.dmg");
        run(Command::new("/usr/bin/hdiutil")
            .args([
                "create",
                "-quiet",
                "-format",
                "UDZO",
                "-volname",
                "Attune",
                "-srcfolder",
            ])
            .arg(app.parent().unwrap())
            .arg(&image))
        .unwrap();
        image
    }

    fn version_of(bundle: &Path) -> String {
        plist_value(bundle, "AttuneVersion")
            .unwrap_or_else(|_| plist_value(bundle, "CFBundleShortVersionString").unwrap())
    }

    fn requirement() -> String {
        format!("identifier \"{ID}\"")
    }

    #[test]
    fn only_the_expected_identity_version_and_signature_pass() {
        let root = tempfile::tempdir().unwrap();
        let app = bundle(root.path(), ID, "0.2.0");
        verify(&app, ID, &v("0.2.0"), &requirement()).unwrap();
        assert!(verify(&app, ID, &v("0.2.1"), &requirement()).is_err());
        assert!(verify(&app, "com.example.other", &v("0.2.0"), &requirement()).is_err());
        // A requirement the signature does not meet.
        let other = "identifier \"com.example.other\"";
        assert!(verify(&app, ID, &v("0.2.0"), other).is_err());
        // A changed bundle no longer satisfies its own signature.
        fs::write(app.join("Contents/MacOS/attune-app"), b"tampered").unwrap();
        let error = verify(&app, ID, &v("0.2.0"), &requirement()).unwrap_err();
        assert!(
            error.contains("not signed by the same certificate"),
            "{error}"
        );
    }

    #[test]
    fn verify_distinguishes_prerelease_from_final_with_same_short_version() {
        let root = tempfile::tempdir().unwrap();
        let rc = bundle(&root.path().join("rc"), ID, "0.0.13-rc.1");
        assert_eq!(
            plist_value(&rc, "CFBundleShortVersionString").unwrap(),
            "0.0.13"
        );
        verify(&rc, ID, &v("0.0.13-rc.1"), &requirement()).unwrap();
        let err = verify(&rc, ID, &v("0.0.13"), &requirement()).unwrap_err();
        assert!(err.contains("0.0.13-rc.1"), "{err}");
        assert!(err.contains("not 0.0.13"), "{err}");
        assert!(verify(&rc, ID, &v("0.0.13-rc.2"), &requirement()).is_err());

        // A bundle with inconsistent short and full versions is refused.
        let mismatched =
            bundle_with_versions(&root.path().join("bad"), ID, "0.0.12", Some("0.0.13"));
        let err = verify(&mismatched, ID, &v("0.0.13"), &requirement()).unwrap_err();
        assert!(err.contains("mismatched versions"), "{err}");

        // Legacy final bundles without AttuneVersion still verify against a final release.
        let legacy = bundle_with_versions(&root.path().join("legacy"), ID, "0.0.13", None);
        verify(&legacy, ID, &v("0.0.13"), &requirement()).unwrap();
        assert!(verify(&legacy, ID, &v("0.0.13-rc.1"), &requirement()).is_err());
    }

    #[test]
    fn an_ad_hoc_copy_has_no_certificate_to_check_an_update_against() {
        let root = tempfile::tempdir().unwrap();
        let app = bundle(root.path(), ID, "0.1.0");
        let error = designated_requirement(&app).unwrap_err();
        assert!(error.contains("not signed with a certificate"), "{error}");
        let unsigned = root.path().join("Plain.app");
        fs::create_dir_all(&unsigned).unwrap();
        assert!(designated_requirement(&unsigned).is_err());
    }

    #[test]
    fn install_swaps_in_the_update_and_launch_removes_the_old_copy() {
        let root = tempfile::tempdir().unwrap();
        let applications = root.path().join("Applications");
        let installed = bundle(&applications, ID, "0.1.0");
        let image = disk_image(&bundle(&root.path().join("new"), ID, "0.2.0"), root.path());

        let installer = Installer::new(installed.clone(), ID, &requirement());
        installer.install(&image, &v("0.2.0"), &|| false).unwrap();
        assert_eq!(version_of(&installed), "0.2.0");
        let staging = applications.join(".Attune-update-0.2.0");
        assert_eq!(
            version_of(&staging.join("Attune.app")),
            "0.1.0",
            "the old copy waits beside the new one"
        );
        assert!(
            !staging.join("image").join("Attune.app").exists(),
            "detached"
        );

        remove_staging(&installed);
        assert!(!staging.exists());
        assert_eq!(version_of(&installed), "0.2.0");
    }

    #[test]
    fn install_replaces_nothing_on_a_wrong_version_or_during_a_meeting() {
        let root = tempfile::tempdir().unwrap();
        let applications = root.path().join("Applications");
        let installed = bundle(&applications, ID, "0.1.0");
        let image = disk_image(&bundle(&root.path().join("new"), ID, "0.2.0"), root.path());
        let installer = Installer::new(installed.clone(), ID, &requirement());

        let error = installer
            .install(&image, &v("0.3.0"), &|| false)
            .unwrap_err();
        assert!(error.contains("not 0.3.0"), "{error}");
        let error = installer
            .install(&image, &v("0.2.0"), &|| true)
            .unwrap_err();
        assert_eq!(error, crate::updates::MEETING_ACTIVE);

        assert_eq!(version_of(&installed), "0.1.0");
        let left: Vec<_> = fs::read_dir(&applications)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            left,
            vec![std::ffi::OsString::from("Attune.app")],
            "no staging left"
        );
    }

    #[test]
    fn app_in_rejects_symlink_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside");
        let mount = dir.path().join("mount");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&mount).unwrap();
        std::os::unix::fs::symlink(&target, mount.join("Attune.app")).unwrap();
        assert!(app_in(&mount).is_err(), "app_in must reject symlinks");
    }

    #[test]
    fn attach_retries_on_busy_then_succeeds() {
        let mut attempts = 0usize;
        let mut cleanups = 0usize;
        let mut slept = Vec::new();
        let result = attach_with_retry(
            ATTACH_RETRY_DELAYS,
            &|| false,
            &mut |d| slept.push(d),
            &mut || {
                attempts += 1;
                if attempts < 3 {
                    Err("hdiutil: attach failed - Resource temporarily unavailable".to_owned())
                } else {
                    Ok(())
                }
            },
            &mut || cleanups += 1,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(attempts, 3);
        assert_eq!(cleanups, 2);
        assert_eq!(slept, &ATTACH_RETRY_DELAYS[..2]);
    }

    #[test]
    fn attach_gives_up_after_retry_limit() {
        let mut attempts = 0usize;
        let mut cleanups = 0usize;
        let mut slept = Vec::new();
        let busy = "hdiutil: attach failed - Resource temporarily unavailable";
        let result = attach_with_retry(
            ATTACH_RETRY_DELAYS,
            &|| false,
            &mut |d| slept.push(d),
            &mut || {
                attempts += 1;
                Err(busy.to_owned())
            },
            &mut || cleanups += 1,
        );
        assert_eq!(
            result,
            Err(format!("The disk image could not be opened: {busy}"))
        );
        assert_eq!(attempts, ATTACH_RETRY_DELAYS.len() + 1);
        assert_eq!(cleanups, ATTACH_RETRY_DELAYS.len() + 1);
        assert_eq!(slept, ATTACH_RETRY_DELAYS);
        let total: Duration = slept.iter().copied().sum();
        assert!(
            total >= Duration::from_secs(25) && total <= Duration::from_secs(30),
            "expected ~30s total retry budget, got {total:?}"
        );
    }

    #[test]
    fn attach_fails_immediately_on_non_busy_error() {
        let mut attempts = 0usize;
        let mut cleanups = 0usize;
        let mut slept = Vec::new();
        let other = "hdiutil: attach failed - no mountable file systems";
        let result = attach_with_retry(
            ATTACH_RETRY_DELAYS,
            &|| false,
            &mut |d| slept.push(d),
            &mut || {
                attempts += 1;
                Err(other.to_owned())
            },
            &mut || cleanups += 1,
        );
        assert_eq!(
            result,
            Err(format!("The disk image could not be opened: {other}"))
        );
        assert_eq!(attempts, 1);
        assert_eq!(cleanups, 1);
        assert!(slept.is_empty());
    }

    #[test]
    fn attach_stops_retrying_when_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // Cancelled before sleeping between attempts.
        let mut attempts = 0usize;
        let mut cleanups = 0usize;
        let mut slept = Vec::new();
        let result = attach_with_retry(
            ATTACH_RETRY_DELAYS,
            &|| true,
            &mut |d| slept.push(d),
            &mut || {
                attempts += 1;
                Err("hdiutil: attach failed - Resource temporarily unavailable".to_owned())
            },
            &mut || cleanups += 1,
        );
        assert_eq!(result, Err(crate::updates::MEETING_ACTIVE.to_owned()));
        assert_eq!(attempts, 1);
        assert_eq!(cleanups, 1);
        assert!(slept.is_empty());

        // Cancelled during the pause before the next attempt.
        let cancelled = AtomicBool::new(false);
        let mut attempts = 0usize;
        let mut cleanups = 0usize;
        let mut slept = Vec::new();
        let result = attach_with_retry(
            ATTACH_RETRY_DELAYS,
            &|| cancelled.load(Ordering::Relaxed),
            &mut |d| {
                slept.push(d);
                cancelled.store(true, Ordering::Relaxed);
            },
            &mut || {
                attempts += 1;
                Err("hdiutil: attach failed - Resource temporarily unavailable".to_owned())
            },
            &mut || cleanups += 1,
        );
        assert_eq!(result, Err(crate::updates::MEETING_ACTIVE.to_owned()));
        assert_eq!(attempts, 1);
        assert_eq!(cleanups, 1);
        assert_eq!(slept, &ATTACH_RETRY_DELAYS[..1]);
    }
}
