//! Downloads and verifies the models into the models folder
//! (`ATTUNE_MODELS_DIR`, else the app's support directory) and prints their
//! paths: each language's live model and final pass (Parakeet Unified and
//! v3 for English; Nemotron 3.5, Whisper and Silero for Danish)
//! and both speaker models (Nemotron 3 Diarization and Sortformer). CI runs it before the tests, as Hex's CI
//! runs `hex model install`.

use attune_asr::catalog;
use attune_core::config::Config;

fn main() -> Result<(), attune_core::engine::EngineError> {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref())?;
    for artifact in [
        catalog::PARAKEET_UNIFIED_EN,
        catalog::PARAKEET_V3,
        catalog::NEMOTRON_3_5,
        catalog::WHISPER_TURBO,
        catalog::SILERO_VAD,
        catalog::NEMOTRON_DIAR,
        catalog::SORTFORMER_4SPK,
    ] {
        let path = catalog::ensure(&artifact, &directory)?;
        println!("{}", path.display());
    }
    Ok(())
}
