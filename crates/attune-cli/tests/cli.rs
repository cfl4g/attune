//! The `attune` binary's output on synthetic meetings: an Attune package
//! in format version 1 and an old Swift Attune package, both checked in
//! under `crates/attune-core/tests/fixtures`. Outputs are compared with
//! golden files in `tests/golden`; `ATTUNE_UPDATE_GOLDENS=1` rewrites them.
//! Look at every changed golden before committing it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use attune_core::config::{self, Config, MEETINGS_DIR, REQUIRE_MODEL, SWIFT_MEETINGS_DIR};
use attune_core::notes::Note;
use attune_core::store::MeetingStore;
use attune_core::transcript::MeetingId;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../attune-core/tests/fixtures")
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_folder(&path, &target);
        } else if path.extension().is_some_and(|e| e == "json") {
            fs::copy(&path, &target).unwrap();
        }
    }
}

/// Both meetings folders, filled with the synthetic packages.
struct Folders {
    dir: tempfile::TempDir,
}

impl Folders {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_folder(&fixtures().join("attune"), &dir.path().join("Meetings"));
        copy_folder(&fixtures().join("swift"), &dir.path().join("Sessions"));
        Folders { dir }
    }

    fn empty() -> Self {
        Folders {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn attune(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_attune"))
            .args(args)
            .env(MEETINGS_DIR, self.dir.path().join("Meetings"))
            .env(SWIFT_MEETINGS_DIR, self.dir.path().join("Sessions"))
            .output()
            .unwrap()
    }
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "attune failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    assert!(!output.status.success(), "attune should have failed");
    String::from_utf8(output.stderr.clone()).unwrap()
}

/// Compares `actual` with `tests/golden/<name>`, or rewrites it.
fn golden(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if config::flag(config::UPDATE_GOLDENS) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "no golden {}; run with ATTUNE_UPDATE_GOLDENS=1",
            path.display()
        )
    });
    assert_eq!(actual, expected, "{name} differs from its golden");
}

#[test]
fn cli_list_shows_both_apps_meetings_newest_first() {
    golden("list.txt", &stdout(&Folders::new().attune(&["list"])));
}

#[test]
fn cli_list_of_no_meetings_says_so() {
    assert_eq!(
        stdout(&Folders::empty().attune(&["list"])),
        "No meetings.\n"
    );
}

/// With no folder configured, meetings are read from
/// `~/Documents/Attune/Meetings`, and the Swift Attune's from
/// `~/Documents/Attune/Sessions`. Packages the person moves there by hand
/// from `~/Documents/Attune RS/Meetings`, the folder the app saved in before
/// it took the name Attune, read as they did from a configured folder.
#[test]
fn cli_reads_meetings_moved_by_hand_into_the_default_folder() {
    let home = tempfile::tempdir().unwrap();
    let documents = home.path().join("Documents");
    // On Linux, `dirs::document_dir()` reads `$XDG_CONFIG_HOME/user-dirs.dirs`
    // (defaulting to `$HOME/.config/user-dirs.dirs`) and returns `None` if it
    // is absent. macOS ignores it and resolves `$HOME/Documents` directly.
    let xdg_config = home.path().join(".config");
    fs::create_dir_all(&xdg_config).unwrap();
    fs::write(
        xdg_config.join("user-dirs.dirs"),
        "XDG_DOCUMENTS_DIR=\"$HOME/Documents\"\n",
    )
    .unwrap();
    let attune = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_attune"))
            .args(args)
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove(MEETINGS_DIR)
            .env_remove(SWIFT_MEETINGS_DIR)
            .output()
            .unwrap()
    };
    let old = documents.join("Attune RS").join("Meetings");
    copy_folder(&fixtures().join("attune"), &old);
    // The old folder is not read.
    assert_eq!(stdout(&attune(&["list"])), "No meetings.\n");

    let new = documents.join("Attune").join("Meetings");
    fs::create_dir_all(&new).unwrap();
    for entry in fs::read_dir(&old).unwrap() {
        let package = entry.unwrap().path();
        fs::rename(&package, new.join(package.file_name().unwrap())).unwrap();
    }
    copy_folder(
        &fixtures().join("swift"),
        &documents.join("Attune").join("Sessions"),
    );
    golden("list.txt", &stdout(&attune(&["list"])));
    golden("show.txt", &stdout(&attune(&["show", "0c5e7a"])));
}

#[test]
fn cli_show_prints_a_meeting_by_id_prefix() {
    let folders = Folders::new();
    golden("show.txt", &stdout(&folders.attune(&["show", "0c5e7a"])));
    golden(
        "show-swift.txt",
        &stdout(&folders.attune(&["show", "6F9619FF-8B86-4011-B42D-00C04FC964FF"])),
    );
}

#[test]
fn cli_exports_text_markdown_and_json() {
    let folders = Folders::new();
    // Planning keeps two notes typed while it recorded (`notes.json`
    // version 1); one more is added after the meeting, with no time.
    let store = MeetingStore::new(folders.dir.path().join("Meetings"));
    let planning: MeetingId =
        serde_json::from_str("\"0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a\"").unwrap();
    store
        .add_note(planning, Note::new(None, "Share the floor plan").unwrap())
        .unwrap();
    golden(
        "export.txt",
        &stdout(&folders.attune(&["export", "0c5e7a1b", "--format", "txt"])),
    );
    golden(
        "export.md",
        &stdout(&folders.attune(&["export", "6f9619ff", "--format", "md"])),
    );
    // Planning's summary and outcomes come before its transcript.
    golden(
        "export-outcomes.md",
        &stdout(&folders.attune(&["export", "0c5e7a1b", "--format", "md"])),
    );
    golden(
        "export.json",
        &stdout(&folders.attune(&["export", "--format", "json", "7d4b2a"])),
    );
    golden(
        "export-notes.json",
        &stdout(&folders.attune(&["export", "--format", "json", "0c5e7a1b"])),
    );
    let json: serde_json::Value = serde_json::from_str(&stdout(
        &folders.attune(&["export", "7d4b2a", "--format", "json"]),
    ))
    .unwrap();
    assert_eq!(json["status"], "live");
    assert_eq!(json["passages"][0]["speaker"], "Speaker 1");
}

#[test]
fn cli_explains_what_it_cannot_do() {
    let folders = Folders::new();
    assert_eq!(
        stderr(&folders.attune(&["show", "ffffff"])),
        "attune: no meeting has the ID \"ffffff\"; `attune list` shows them\n"
    );
    assert_eq!(
        stderr(&folders.attune(&["export", "0c5e7a", "--format", "pdf"])),
        "attune: \"pdf\" is not a format: use txt, md or json\n"
    );
    assert!(stderr(&folders.attune(&["frobnicate"])).starts_with("attune: usage: attune list"));
}

#[test]
fn cli_export_audio_mixes_a_meetings_recording_into_one_file() {
    let folders = Folders::new();
    let store = MeetingStore::new(folders.dir.path().join("Meetings"));
    let planning: MeetingId =
        serde_json::from_str("\"0c5e7a1b-3d2f-4e8a-9b6c-1f0e2d3c4b5a\"").unwrap();
    // A call's recording as the audio writer keeps it: the microphone, then
    // the other side, one second each, at 0.25 and -0.5.
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(store.audio_path(planning), spec).unwrap();
    for i in 0..32_000 {
        let (microphone, system) = if i < 16_000 { (0.25, 0.0) } else { (0.0, -0.5) };
        writer.write_sample(microphone as f32).unwrap();
        writer.write_sample(system as f32).unwrap();
    }
    writer.finalize().unwrap();
    let out = folders.dir.path().join("Planning.wav");

    let output = folders.attune(&["export-audio", "0c5e7a", out.to_str().unwrap()]);
    assert_eq!(stdout(&output), "");

    let mut wav = hound::WavReader::open(&out).unwrap();
    let spec = wav.spec();
    assert_eq!(
        (spec.channels, spec.sample_rate, spec.bits_per_sample),
        (1, 16_000, 16)
    );
    let samples: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
    assert_eq!(samples.len(), 32_000);
    assert_eq!(
        (samples[0], samples[31_999]),
        (8_192, -16_384),
        "each side at its level"
    );

    // What it cannot do, it says.
    assert_eq!(
        stderr(&folders.attune(&["export-audio", "0c5e7a", "Planning.mp3"])),
        "attune: Planning.mp3: name the file .m4a or .wav\n"
    );
    assert_eq!(
        stderr(&folders.attune(&["export-audio", "7d4b2a", "Live.wav"])),
        "attune: Untitled meeting has no recording\n"
    );
}

#[test]
fn cli_transcribe_refuses_audio_that_is_not_16_khz() {
    let folders = Folders::empty();
    let wav = folders.dir.path().join("cd.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    for _ in 0..4_410 {
        writer.write_sample(0_i16).unwrap();
    }
    writer.finalize().unwrap();
    let error = stderr(&folders.attune(&["transcribe", wav.to_str().unwrap()]));
    assert!(
        error.ends_with("is 44100 Hz audio; the final pass takes 16000 Hz WAV files\n"),
        "{error}"
    );
}

/// The real final pass on the public FLEURS clip; runs where Parakeet v3 is
/// installed or `ATTUNE_REQUIRE_MODEL` is set (CI).
#[test]
fn cli_transcribe_runs_the_final_pass_on_a_file() {
    let config = Config::from_env();
    let models = attune_asr::catalog::models_dir(config.models_dir.as_deref()).unwrap();
    if !config::flag(REQUIRE_MODEL)
        && attune_asr::catalog::installed(&attune_asr::catalog::PARAKEET_V3, &models).is_none()
    {
        eprintln!("skipped: Parakeet v3 is not in {}", models.display());
        return;
    }
    let clip = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../attune-asr/tests/fixtures/fleurs-en.wav");
    let out = stdout(&Folders::empty().attune(&["transcribe", clip.to_str().unwrap()]));
    // One passage from the start of the clip; v3 may write the numbers its
    // own way ("25-30"), so only the words around them are checked.
    assert!(
        out.starts_with("[00:00:00] However, due to the slow communication channels"),
        "{out}"
    );
    assert!(out.contains("could lag behind by"), "{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
}
