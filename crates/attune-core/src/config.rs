//! The one module that reads the environment (clippy.toml forbids
//! `std::env::var` elsewhere). Binaries call [`Config::from_env`] once at
//! startup and pass the values down.

use std::path::PathBuf;

/// Plays this WAV file at real-time pace instead of opening an audio device.
/// Synthetic or public audio only: never a real meeting.
pub const AUDIO_FIXTURE: &str = "ATTUNE_AUDIO_FIXTURE";
/// With [`AUDIO_FIXTURE`], plays this second WAV file as the system audio, the
/// other side of a call, so a call's two tracks are two files. Synthetic or
/// public audio only.
pub const SYSTEM_AUDIO_FIXTURE: &str = "ATTUNE_SYSTEM_AUDIO_FIXTURE";
/// Plays this text file as the heart-rate sensor instead of opening Bluetooth:
/// one `SECONDS BPM` point per line, seconds counted from app start, joined by
/// straight lines and held at the last point. Invented data only.
pub const HEART_RATE_FIXTURE: &str = "ATTUNE_HEART_RATE_FIXTURE";
/// Golden screenshot tests rewrite their reference PNGs instead of comparing.
pub const UPDATE_GOLDENS: &str = "ATTUNE_UPDATE_GOLDENS";
/// Golden tests fail instead of skipping when no GPU adapter is found (CI).
pub const REQUIRE_GPU: &str = "ATTUNE_REQUIRE_GPU";
/// Where speech models are kept instead of the app's support directory
/// (`Attune/Models` in the platform's data directory).
pub const MODELS_DIR: &str = "ATTUNE_MODELS_DIR";
/// Tests that run a real speech model fail instead of skipping when the model
/// is not downloaded (CI, which downloads it first).
pub const REQUIRE_MODEL: &str = "ATTUNE_REQUIRE_MODEL";
/// Skips macOS speech, diarization, and real-time tests that require hardware
/// Metal acceleration (set only on virtualized GitHub macOS runners; host-mode
/// macOS runners leave this unset).
pub const SKIP_METAL_TESTS: &str = "ATTUNE_SKIP_METAL_TESTS";
/// The `llama-server` executable that serves the built-in language models
/// when the app has no bundled copy.
pub const LLAMA_SERVER: &str = "ATTUNE_LLAMA_SERVER";
/// Where Attune keeps its meetings instead of `~/Documents/Attune/Meetings`.
pub const MEETINGS_DIR: &str = "ATTUNE_MEETINGS_DIR";
/// Where the Swift Attune's meetings are read from instead of
/// `~/Documents/Attune/Sessions`.
/// Tests point it at synthetic packages, never at real meetings.
pub const SWIFT_MEETINGS_DIR: &str = "ATTUNE_SWIFT_MEETINGS_DIR";
/// The speaker backend to record with, by name (`attune_diar::MODELS`), for
/// testing one that is not the platform's default.
pub const SPEAKER_MODEL: &str = "ATTUNE_SPEAKER_MODEL";

/// What the environment asks of this process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// [`AUDIO_FIXTURE`]: the WAV that stands in for every capture device.
    pub audio_fixture: Option<PathBuf>,
    /// [`SYSTEM_AUDIO_FIXTURE`]: the WAV that stands in for the system audio
    /// beside [`AUDIO_FIXTURE`].
    pub system_audio_fixture: Option<PathBuf>,
    /// [`HEART_RATE_FIXTURE`]: the file that stands in for the heart-rate sensor.
    pub heart_rate_fixture: Option<PathBuf>,
    /// [`MODELS_DIR`]: where speech models are downloaded and loaded from.
    pub models_dir: Option<PathBuf>,
    /// [`LLAMA_SERVER`]: the `llama-server` to run instead of looking for one.
    pub llama_server: Option<PathBuf>,
    /// The directories in `PATH`, in order: where helper programs such as
    /// `llama-server` are looked for when the app bundle has none.
    pub search_path: Vec<PathBuf>,
    /// [`MEETINGS_DIR`]: where meeting packages are kept.
    pub meetings_dir: Option<PathBuf>,
    /// [`SWIFT_MEETINGS_DIR`]: where the Swift Attune's meetings are read from.
    pub swift_meetings_dir: Option<PathBuf>,
    /// [`SPEAKER_MODEL`]: the speaker backend to record with.
    pub speaker_model: Option<String>,
    /// The POSIX locale (`LC_ALL`, else `LC_MESSAGES`, else `LANG`): the
    /// system's language where the platform has no other way to say it.
    pub locale: Option<String>,
}

impl Config {
    pub fn from_env() -> Self {
        Config {
            audio_fixture: value(AUDIO_FIXTURE).map(PathBuf::from),
            system_audio_fixture: value(SYSTEM_AUDIO_FIXTURE).map(PathBuf::from),
            heart_rate_fixture: value(HEART_RATE_FIXTURE).map(PathBuf::from),
            models_dir: value(MODELS_DIR).map(PathBuf::from),
            llama_server: value(LLAMA_SERVER).map(PathBuf::from),
            search_path: value("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default(),
            meetings_dir: value(MEETINGS_DIR).map(PathBuf::from),
            swift_meetings_dir: value(SWIFT_MEETINGS_DIR).map(PathBuf::from),
            speaker_model: value(SPEAKER_MODEL).and_then(|name| name.into_string().ok()),
            locale: ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(value)
                .map(|locale| locale.to_string_lossy().into_owned()),
        }
    }

    /// The meetings folder: [`MEETINGS_DIR`], else `Attune/Meetings` in
    /// the person's Documents. `None` without a home folder.
    pub fn meetings_folder(&self) -> Option<PathBuf> {
        self.meetings_dir.clone().or_else(|| {
            dirs::document_dir().map(|documents| documents.join("Attune").join("Meetings"))
        })
    }

    /// The Swift Attune's sessions folder, read only: [`SWIFT_MEETINGS_DIR`],
    /// else its default, `Attune/Sessions` in Documents.
    pub fn swift_meetings_folder(&self) -> Option<PathBuf> {
        self.swift_meetings_dir.clone().or_else(|| {
            dirs::document_dir().map(|documents| documents.join("Attune").join("Sessions"))
        })
    }
}

/// Whether `name` is enabled in the environment, for test-harness switches
/// such as [`UPDATE_GOLDENS`] and [`REQUIRE_MODEL`]. Unset, empty, `"0"`,
/// `"false"`, `"no"`, and `"off"` (ASCII case-insensitive, ignoring
/// surrounding whitespace) are off; any other value is on.
pub fn flag(name: &str) -> bool {
    flag_enabled(value(name).as_deref())
}

fn flag_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let Some(text) = value.to_str() else {
        return !value.is_empty();
    };
    let trimmed = text.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
}

#[allow(
    clippy::disallowed_methods,
    reason = "the config module is the one reader"
)]
fn value(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn flag_treats_unset_empty_and_falsy_values_as_off() {
        assert!(!flag_enabled(None));
        for off in [
            "", "   ", "0", " 0 ", "false", "FALSE", "False", "no", "NO", "off", "Off",
        ] {
            assert!(!flag_enabled(Some(OsStr::new(off))), "{off:?} must be off");
        }
        for on in ["1", " 1 ", "true", "TRUE", "yes", "on", "anything"] {
            assert!(flag_enabled(Some(OsStr::new(on))), "{on:?} must be on");
        }
    }
}
