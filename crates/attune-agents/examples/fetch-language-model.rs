//! Downloads a built-in language or decision model into the models folder
//! (`ATTUNE_MODELS_DIR`, else the app's support directory), or verifies the
//! copy already there against its pinned size and SHA-256, and prints its
//! file path(s).
//!
//! ```sh
//! cargo run --locked --release -p attune-agents --example fetch-language-model -- h2o-lightning-4b
//! cargo run --locked --release -p attune-agents --example fetch-language-model -- gemma4-E4B
//! ```

use attune_agents::{BuiltInModel, DecisionModel, ModelError, ServedModel, catalog};
use attune_core::config::Config;

fn main() -> Result<(), ModelError> {
    let id = std::env::args().nth(1).unwrap_or_default();
    let model = BuiltInModel::named(&id)
        .map(ServedModel::Chat)
        .or_else(|| DecisionModel::named(&id).map(ServedModel::Decision))
        .ok_or_else(|| {
            let mut ids: Vec<&str> = BuiltInModel::ALL.iter().map(|m| m.id()).collect();
            ids.push(DecisionModel::H2OLightning4B.id());
            ModelError::Download(format!("name a model: {}", ids.join(" or ")))
        })?;
    let config = Config::from_env();
    let directory = attune_asr::catalog::models_dir(config.models_dir.as_deref())
        .map_err(|error| ModelError::Download(error.0))?;
    let files = catalog::ensure_served(model, &directory)?;
    println!("{}", files.weights.display());
    if let Some(draft) = files.draft {
        println!("{}", draft.display());
    }
    Ok(())
}
