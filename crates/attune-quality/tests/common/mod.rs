//! What the gate and the real-time smoke test share: the meeting and the
//! speech model.

use std::path::Path;

use attune_asr::{EngineSettings, catalog};
use attune_core::config::{self, Config, REQUIRE_MODEL};

/// The live test's fixture: 17.2 s, two invented voices.
pub const AUDIO: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../attune-app/tests/fixtures/synthetic-meeting.wav"
);
/// Its reference and recorded Sortformer labels.
pub const MEETING: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/two-voices");

/// A meeting folder holding the fixture as its microphone.
pub fn meeting() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    std::fs::copy(AUDIO, folder.path().join("microphone.wav")).unwrap();
    assert!(Path::new(MEETING).join("reference.tsv").exists());
    folder
}

/// The live model's settings, or `None` (with a message) when the model is
/// not there and not required.
pub fn settings() -> Option<EngineSettings> {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    let required = config::flag(REQUIRE_MODEL);
    if !required && catalog::installed(&catalog::PARAKEET_UNIFIED_EN, &directory).is_none() {
        eprintln!(
            "skipped: {} is not in {}; set {REQUIRE_MODEL}=1 to download it",
            catalog::PARAKEET_UNIFIED_EN.name,
            directory.display()
        );
        return None;
    }
    let mut settings = EngineSettings::new(directory);
    settings.download = required;
    Some(settings)
}
