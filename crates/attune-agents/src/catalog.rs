//! The language models Attune downloads and serves itself:
//!
//! - Post-meeting chat models (`BuiltInModel`): Gemma 4 26B-A4B and Gemma 4
//!   E4B, each Q4_0 weights plus the multi-token prediction draft head.
//! - Live decision model (`DecisionModel`): H2O-Lightning-4B (Q4_K_M,
//!   Apache-2.0, single GGUF with no draft head), served at `/v1/systemone`
//!   for the Live Map and live alerts.
//!
//! The files are pinned by Hugging Face revision, size and SHA-256 and
//! downloaded into the same folder as the speech models, through the speech
//! models' resumable, verified download (`attune_asr::catalog`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use attune_asr::catalog::{self as download, Artifact};

use crate::error::ModelError;

/// A post-meeting chat model Attune serves on its own `llama-server`
/// (outcomes, summary, title). Settings picks between these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BuiltInModel {
    Gemma4_26B,
    Gemma4E4B,
}

/// The fixed live decision model Attune serves at `/v1/systemone` for the Live
/// Map, live alerts, and mapping saved meetings. Single GGUF, no draft head.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DecisionModel {
    H2OLightning4B,
}

/// Any model [`crate::ModelServer`] loads and serves: one at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ServedModel {
    Chat(BuiltInModel),
    Decision(DecisionModel),
}

impl From<BuiltInModel> for ServedModel {
    fn from(model: BuiltInModel) -> ServedModel {
        ServedModel::Chat(model)
    }
}

impl From<DecisionModel> for ServedModel {
    fn from(model: DecisionModel) -> ServedModel {
        ServedModel::Decision(model)
    }
}

impl ServedModel {
    pub fn id(self) -> &'static str {
        match self {
            ServedModel::Chat(model) => model.id(),
            ServedModel::Decision(model) => model.id(),
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ServedModel::Chat(model) => model.display_name(),
            ServedModel::Decision(model) => model.display_name(),
        }
    }

    pub fn named(id: &str) -> Option<ServedModel> {
        BuiltInModel::named(id)
            .map(ServedModel::Chat)
            .or_else(|| DecisionModel::named(id).map(ServedModel::Decision))
    }
}

/// Attune Lightning 4B v3.2 Q4_K_M weights (`cfl4g/attune-lightning-4b-gguf`,
/// fine-tune of `h2oai/h2o-lightning-4b`, Apache-2.0).
const H2O_LIGHTNING_4B_WEIGHTS: Artifact = Artifact {
    name: "Attune Lightning 4B v3.2",
    repository: "cfl4g/attune-lightning-4b-gguf",
    revision: "d1c3e97fe130de915d2d0c1f1ea35eab71183264",
    filename: "attune-lightning-4b-v3.2-Q4_K_M.gguf",
    bytes: 2_741_245_984,
    sha256: "0a76cb28ee1483e2104e94a21ebca0bd8f38307a7473e5ae292ea9bcee218831",
};

/// Previous Attune Lightning 4B v2 Q4_K_M weights, kept as an offline fallback
/// for users who already downloaded v2 before updating to v3.2. Never
/// downloaded or deleted automatically.
const H2O_LIGHTNING_4B_FALLBACK: Artifact = Artifact {
    name: "Attune Lightning 4B v2",
    repository: "cfl4g/attune-lightning-4b-gguf",
    revision: "b03104733b4b59a0599748fb1ece45a06827b949",
    filename: "attune-lightning-4b-v2-Q4_K_M.gguf",
    bytes: 2_741_245_984,
    sha256: "d72cce428db3b64a55f6c877cf34c96e224db3e4155e4fa414715ab3e4497f74",
};

/// Gemma 4 26B-A4B weights (`google/gemma-4-26B-A4B-it-qat-q4_0-gguf`).
const GEMMA4_26B_WEIGHTS: Artifact = Artifact {
    name: "Gemma 4 26B-A4B",
    repository: "google/gemma-4-26B-A4B-it-qat-q4_0-gguf",
    revision: "d1c082be9cf3c8a514acf63b8761f4b41935842e",
    filename: "gemma-4-26B_q4_0-it.gguf",
    bytes: 14_439_363_584,
    sha256: "3eca3b8f6d7baf218a7dd6bba5fb59a56ee25fe2d567b6f5f589b4f697eca51d",
};

/// Its draft head (`ggml-org/gemma-4-26B-A4B-it-GGUF`), which raised the
/// 26B's generation from 31 to 52 tokens per second when it was measured.
const GEMMA4_26B_DRAFT: Artifact = Artifact {
    name: "Gemma 4 26B-A4B draft head",
    repository: "ggml-org/gemma-4-26B-A4B-it-GGUF",
    revision: "9cf8c8db0f83fb4582f15381f8fb1a7c1b0b9ca2",
    filename: "mtp-gemma-4-26B-A4B-it-Q4_0.gguf",
    bytes: 251_939_520,
    sha256: "e00b0ce326d03d8f6f6972ad2320fe90b6ff25a3da5fc51bec15efe283052aa2",
};

/// Attune Gemma 4 E4B v2 Q4_0 weights (`cfl4g/attune-gemma4-e4b-gguf`,
/// fine-tune of `google/gemma-4-E4B-it` distilled from Gemma 4 31B, Gemma license).
const GEMMA4_E4B_WEIGHTS: Artifact = Artifact {
    name: "Attune Gemma 4 E4B v2",
    repository: "cfl4g/attune-gemma4-e4b-gguf",
    revision: "213ae4e9a240cd41fd9d9138fa51b94b4e450ff5",
    filename: "attune-gemma4-e4b-v2-Q4_0.gguf",
    bytes: 5_163_127_712,
    sha256: "d06f71d473860d681ae237ddf94fc0ea1985a4e67443746e81019dcd97f9ff5e",
};

/// Its draft head (`ggml-org/gemma-4-E4B-it-GGUF`).
const GEMMA4_E4B_DRAFT: Artifact = Artifact {
    name: "Gemma 4 E4B draft head",
    repository: "ggml-org/gemma-4-E4B-it-GGUF",
    revision: "27cd6836f8e2a6e5e6b57ea0e77fa72490706985",
    filename: "mtp-gemma-4-E4B-it-Q4_0.gguf",
    bytes: 59_678_240,
    sha256: "d19a11e4fd5019967d9296f77f4d3e139c8903909f70c3a9cf009c9af4b9b88d",
};

/// The post-meeting built-in model `attune-synthesis` runs on, shared with
/// Settings, which changes it. Each job reads it as it starts, so a change
/// applies from the next one; the server swaps models on the next request
/// for the other model (`ModelServer`). The live decision model is fixed
/// (`DecisionModel::H2OLightning4B`).
#[derive(Clone, Debug)]
pub struct ChosenModel(Arc<Mutex<BuiltInModel>>);

impl ChosenModel {
    pub fn new(model: BuiltInModel) -> ChosenModel {
        ChosenModel(Arc::new(Mutex::new(model)))
    }

    /// The model a meeting or a job starting now runs on.
    pub fn get(&self) -> BuiltInModel {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, model: BuiltInModel) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = model;
    }
}

impl From<BuiltInModel> for ChosenModel {
    fn from(model: BuiltInModel) -> ChosenModel {
        ChosenModel::new(model)
    }
}

/// Room a computer keeps for the system, Attune and the speech models beside
/// the served model.
pub const MEMORY_HEADROOM: u64 = 8_000_000_000;

impl BuiltInModel {
    pub const ALL: [BuiltInModel; 2] = [BuiltInModel::Gemma4_26B, BuiltInModel::Gemma4E4B];
    /// The converged post-meeting model.
    pub const RECOMMENDED: BuiltInModel = BuiltInModel::Gemma4E4B;

    pub fn id(self) -> &'static str {
        match self {
            BuiltInModel::Gemma4_26B => "gemma4-26B",
            BuiltInModel::Gemma4E4B => "gemma4-E4B",
        }
    }

    /// The model with this ID, in any case.
    pub fn named(id: &str) -> Option<BuiltInModel> {
        Self::ALL
            .into_iter()
            .find(|model| model.id().eq_ignore_ascii_case(id))
    }

    pub fn display_name(self) -> &'static str {
        self.weights().name
    }

    pub fn weights(self) -> Artifact {
        match self {
            BuiltInModel::Gemma4_26B => GEMMA4_26B_WEIGHTS,
            BuiltInModel::Gemma4E4B => GEMMA4_E4B_WEIGHTS,
        }
    }

    pub fn draft(self) -> Artifact {
        match self {
            BuiltInModel::Gemma4_26B => GEMMA4_26B_DRAFT,
            BuiltInModel::Gemma4E4B => GEMMA4_E4B_DRAFT,
        }
    }

    pub fn download_bytes(self) -> u64 {
        self.weights().bytes + self.draft().bytes
    }

    /// What the server takes while a meeting runs, as measured with the
    /// 32,768-token context the server starts with.
    pub fn memory_bytes(self) -> u64 {
        match self {
            BuiltInModel::Gemma4_26B => 16_500_000_000,
            // 6 GB, and 1.3 GB more for the full-size sliding-window cache.
            BuiltInModel::Gemma4E4B => 7_300_000_000,
        }
    }

    /// Whether a computer with `physical_memory` bytes runs the model beside
    /// the rest of a meeting.
    pub fn fits(self, physical_memory: u64) -> bool {
        physical_memory >= self.memory_bytes() + MEMORY_HEADROOM
    }

    /// The converged post-meeting model (Gemma 4 E4B) when the computer has
    /// the memory for it (from 15.3 GB), else none.
    pub fn suggested(physical_memory: u64) -> Option<BuiltInModel> {
        BuiltInModel::Gemma4E4B
            .fits(physical_memory)
            .then_some(BuiltInModel::Gemma4E4B)
    }

    /// Whether `llama-server` keeps every position of the sliding-window
    /// layers (`--swa-full`). Chat models run post-meeting synthesis only (not
    /// Live Map), so keeping native sliding windows saves ~580 MB RAM on E4B
    /// (measured 6,165 MB -> 5,586 MB at 32k Q8 KV).
    pub fn keeps_full_sliding_window_cache(self) -> bool {
        match self {
            BuiltInModel::Gemma4_26B | BuiltInModel::Gemma4E4B => false,
        }
    }
}

impl DecisionModel {
    /// The live decision model every meeting runs on.
    pub const LIVE: DecisionModel = DecisionModel::H2OLightning4B;
    pub const ALL: [DecisionModel; 1] = [DecisionModel::H2OLightning4B];

    pub fn id(self) -> &'static str {
        match self {
            DecisionModel::H2OLightning4B => "h2o-lightning-4b",
        }
    }

    pub fn named(id: &str) -> Option<DecisionModel> {
        Self::ALL
            .into_iter()
            .find(|model| model.id().eq_ignore_ascii_case(id))
    }

    pub fn display_name(self) -> &'static str {
        self.weights().name
    }

    pub fn weights(self) -> Artifact {
        match self {
            DecisionModel::H2OLightning4B => H2O_LIGHTNING_4B_WEIGHTS,
        }
    }

    /// Previous verified release accepted as an offline fallback until the
    /// current weights are downloaded.
    pub fn fallback_weights(self) -> Option<Artifact> {
        match self {
            DecisionModel::H2OLightning4B => Some(H2O_LIGHTNING_4B_FALLBACK),
        }
    }

    pub fn download_bytes(self) -> u64 {
        self.weights().bytes
    }

    /// Resident memory measured on Apple Silicon with `-c 8192 -np 1 --cache-ram 1024`.
    pub fn memory_bytes(self) -> u64 {
        match self {
            DecisionModel::H2OLightning4B => 4_400_000_000,
        }
    }

    pub fn fits(self, physical_memory: u64) -> bool {
        physical_memory >= self.memory_bytes() + MEMORY_HEADROOM
    }
}

/// The file(s) `llama-server` loads for a model: weights, plus the draft head
/// for chat models (`None` for the decision model).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFiles {
    pub weights: PathBuf,
    pub draft: Option<PathBuf>,
}

/// Optional env-var overrides pointing directly at local GGUF files, for
/// testing fine-tuned models without touching verified stock downloads.
pub const CHAT_MODEL_ENV: &str = "ATTUNE_CHAT_MODEL";
pub const DECISION_MODEL_ENV: &str = "ATTUNE_DECISION_MODEL";

fn override_from_value(var: &str, value: Option<String>) -> Option<Result<ModelFiles, ModelError>> {
    let raw = value?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        Some(Ok(ModelFiles {
            weights: path,
            draft: None,
        }))
    } else {
        Some(Err(ModelError::Download(format!(
            "{var} does not point to a file: {}",
            path.display()
        ))))
    }
}

#[allow(clippy::disallowed_methods)]
fn env_override(var: &str) -> Option<Result<ModelFiles, ModelError>> {
    override_from_value(var, std::env::var(var).ok())
}

/// The post-meeting model's files in `directory`, if both are downloaded and
/// verified. Costs two `stat`s and two small reads, not a hash.
pub fn installed(model: BuiltInModel, directory: &Path) -> Option<ModelFiles> {
    if let Some(result) = env_override(CHAT_MODEL_ENV) {
        return result.ok();
    }
    Some(ModelFiles {
        weights: download::installed(&model.weights(), directory)?,
        draft: Some(download::installed(&model.draft(), directory)?),
    })
}

fn resolve_decision_in(
    primary: &Artifact,
    fallback: Option<&Artifact>,
    directory: &Path,
) -> Option<ModelFiles> {
    if let Some(weights) = download::installed(primary, directory) {
        return Some(ModelFiles {
            weights,
            draft: None,
        });
    }
    let weights = download::installed(fallback?, directory)?;
    Some(ModelFiles {
        weights,
        draft: None,
    })
}

/// The decision model's current file in `directory`, if downloaded and verified.
pub fn installed_decision(model: DecisionModel, directory: &Path) -> Option<ModelFiles> {
    if let Some(result) = env_override(DECISION_MODEL_ENV) {
        return result.ok();
    }
    Some(ModelFiles {
        weights: download::installed(&model.weights(), directory)?,
        draft: None,
    })
}

/// The decision model's previous fallback file in `directory`, if downloaded
/// and verified.
pub fn installed_decision_fallback(model: DecisionModel, directory: &Path) -> Option<ModelFiles> {
    let fallback = model.fallback_weights()?;
    Some(ModelFiles {
        weights: download::installed(&fallback, directory)?,
        draft: None,
    })
}

/// The decision model's file to serve from `directory`: the current weights
/// when verified, else a verified fallback release so existing offline users
/// keep working until they update.
pub fn installed_decision_or_fallback(
    model: DecisionModel,
    directory: &Path,
) -> Option<ModelFiles> {
    if let Some(result) = env_override(DECISION_MODEL_ENV) {
        return result.ok();
    }
    resolve_decision_in(
        &model.weights(),
        model.fallback_weights().as_ref(),
        directory,
    )
}

/// Any served model's current files in `directory`, if downloaded and verified.
pub fn installed_served(model: impl Into<ServedModel>, directory: &Path) -> Option<ModelFiles> {
    match model.into() {
        ServedModel::Chat(chat) => installed(chat, directory),
        ServedModel::Decision(decision) => installed_decision(decision, directory),
    }
}

/// Any served model's files to run from `directory`, accepting a verified
/// decision-model fallback while the current release is not yet downloaded.
pub fn installed_served_or_fallback(
    model: impl Into<ServedModel>,
    directory: &Path,
) -> Option<ModelFiles> {
    match model.into() {
        ServedModel::Chat(chat) => installed(chat, directory),
        ServedModel::Decision(decision) => installed_decision_or_fallback(decision, directory),
    }
}

/// The post-meeting model's files in `directory`, downloading what is missing
/// first. A download resumes where an earlier one stopped and is checked
/// against its size and SHA-256 before it is used. Blocks for as long as the
/// download takes: call it from background work.
pub fn ensure(model: BuiltInModel, directory: &Path) -> Result<ModelFiles, ModelError> {
    if let Some(result) = env_override(CHAT_MODEL_ENV) {
        return result;
    }
    let fetch = |artifact: Artifact| {
        download::ensure(&artifact, directory).map_err(|error| ModelError::Download(error.0))
    };
    Ok(ModelFiles {
        weights: fetch(model.weights())?,
        draft: Some(fetch(model.draft())?),
    })
}

/// The decision model's file in `directory`, downloading it if missing.
pub fn ensure_decision(model: DecisionModel, directory: &Path) -> Result<ModelFiles, ModelError> {
    if let Some(result) = env_override(DECISION_MODEL_ENV) {
        return result;
    }
    let weights = download::ensure(&model.weights(), directory)
        .map_err(|error| ModelError::Download(error.0))?;
    Ok(ModelFiles {
        weights,
        draft: None,
    })
}

/// Any served model's files in `directory`, downloading what is missing.
pub fn ensure_served(
    model: impl Into<ServedModel>,
    directory: &Path,
) -> Result<ModelFiles, ModelError> {
    match model.into() {
        ServedModel::Chat(chat) => ensure(chat, directory),
        ServedModel::Decision(decision) => ensure_decision(decision, directory),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_finds_a_model_by_its_id_in_any_case() {
        assert_eq!(
            BuiltInModel::named("GEMMA4-e4b"),
            Some(BuiltInModel::Gemma4E4B)
        );
        assert_eq!(
            BuiltInModel::named("gemma4-26B"),
            Some(BuiltInModel::Gemma4_26B)
        );
        assert_eq!(BuiltInModel::named("gemma4-2B"), None);
    }

    #[test]
    fn suggested_follows_the_memory_thresholds() {
        // Converged on Gemma 4 E4B from 15.3 GB, else none.
        assert_eq!(
            BuiltInModel::suggested(32 << 30),
            Some(BuiltInModel::Gemma4E4B)
        );
        assert_eq!(
            BuiltInModel::suggested(15_300_000_000),
            Some(BuiltInModel::Gemma4E4B)
        );
        assert_eq!(BuiltInModel::suggested(8 << 30), None);
    }

    #[test]
    fn decision_model_is_separate_from_chat_models_and_has_pinned_weights() {
        assert_eq!(BuiltInModel::named("h2o-lightning-4b"), None);
        assert_eq!(
            DecisionModel::named("H2O-LIGHTNING-4B"),
            Some(DecisionModel::H2OLightning4B)
        );
        assert_eq!(
            ServedModel::named("h2o-lightning-4b"),
            Some(ServedModel::Decision(DecisionModel::H2OLightning4B))
        );
        let artifact = DecisionModel::H2OLightning4B.weights();
        assert_eq!(artifact.name, "Attune Lightning 4B v3.2");
        assert_eq!(artifact.repository, "cfl4g/attune-lightning-4b-gguf");
        assert_eq!(
            artifact.revision,
            "d1c3e97fe130de915d2d0c1f1ea35eab71183264"
        );
        assert_eq!(artifact.filename, "attune-lightning-4b-v3.2-Q4_K_M.gguf");
        assert_eq!(artifact.bytes, 2_741_245_984);
        assert_eq!(
            artifact.sha256,
            "0a76cb28ee1483e2104e94a21ebca0bd8f38307a7473e5ae292ea9bcee218831"
        );
        let fallback = DecisionModel::H2OLightning4B.fallback_weights().unwrap();
        assert_eq!(fallback.name, "Attune Lightning 4B v2");
        assert_eq!(fallback.repository, "cfl4g/attune-lightning-4b-gguf");
        assert_eq!(
            fallback.revision,
            "b03104733b4b59a0599748fb1ece45a06827b949"
        );
        assert_eq!(fallback.filename, "attune-lightning-4b-v2-Q4_K_M.gguf");
        assert_eq!(fallback.bytes, 2_741_245_984);
        assert_eq!(
            fallback.sha256,
            "d72cce428db3b64a55f6c877cf34c96e224db3e4155e4fa414715ab3e4497f74"
        );
    }

    #[test]
    fn env_override_returns_local_file_without_draft_and_rejects_missing_path() {
        assert!(override_from_value(CHAT_MODEL_ENV, None).is_none());
        assert!(override_from_value(CHAT_MODEL_ENV, Some("   ".into())).is_none());

        let missing = override_from_value(
            DECISION_MODEL_ENV,
            Some("/nonexistent/attune-test-model.gguf".into()),
        );
        assert!(matches!(missing, Some(Err(ModelError::Download(_)))));

        let file = std::env::temp_dir().join(format!(
            "attune-catalog-override-{}.gguf",
            std::process::id()
        ));
        std::fs::write(&file, b"gguf").unwrap();
        let found = override_from_value(CHAT_MODEL_ENV, Some(file.to_string_lossy().into_owned()));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            found.unwrap().unwrap(),
            ModelFiles {
                weights: file,
                draft: None,
            }
        );
    }

    #[test]
    fn installed_is_none_until_both_files_are_verified() {
        let directory =
            std::env::temp_dir().join(format!("attune-agents-catalog-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        // A file of the wrong size, with no verification receipt, is not
        // an installed model.
        std::fs::write(directory.join(GEMMA4_E4B_DRAFT.filename), b"not a model").unwrap();
        assert_eq!(installed(BuiltInModel::Gemma4E4B, &directory), None);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    fn write_verified(dir: &Path, artifact: &Artifact, content: &[u8]) -> PathBuf {
        let path = dir.join(artifact.filename);
        std::fs::write(&path, content).unwrap();
        let modified_ns = std::fs::metadata(&path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let mut receipt_name = path.as_os_str().to_owned();
        receipt_name.push(".verified.json");
        let receipt = serde_json::json!({
            "bytes": artifact.bytes,
            "sha256": artifact.sha256,
            "modified_ns": modified_ns,
        });
        std::fs::write(PathBuf::from(receipt_name), receipt.to_string()).unwrap();
        path
    }

    #[test]
    fn decision_fallback_covers_v32_v2_neither_and_corrupt_or_partial_v32() {
        let dir = std::env::temp_dir().join(format!(
            "attune-agents-decision-fallback-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let v32 = Artifact {
            name: "Attune Lightning 4B v3.2",
            repository: "cfl4g/attune-lightning-4b-gguf",
            revision: "rev-v32",
            filename: "test-v3.2.gguf",
            bytes: 11,
            sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        };
        let v2 = Artifact {
            name: "Attune Lightning 4B v2",
            repository: "cfl4g/attune-lightning-4b-gguf",
            revision: "rev-v2",
            filename: "test-v2.gguf",
            bytes: 9,
            sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        };

        // 1. Neither installed -> None (NotInstalled).
        assert_eq!(resolve_decision_in(&v32, Some(&v2), &dir), None);

        // 2. Unverified/corrupt v2 alone -> rejected (same integrity checks).
        std::fs::write(dir.join(v2.filename), b"corrupt").unwrap();
        assert_eq!(resolve_decision_in(&v32, Some(&v2), &dir), None);

        // 3. Only verified v2 installed -> falls back to v2; strict v3.2 check stays None.
        let v2_path = write_verified(&dir, &v2, b"v2-bytes!");
        assert_eq!(download::installed(&v32, &dir), None);
        assert_eq!(
            resolve_decision_in(&v32, Some(&v2), &dir),
            Some(ModelFiles {
                weights: v2_path.clone(),
                draft: None,
            })
        );

        // 4. Partial or corrupt v3.2 download alongside verified v2 -> still falls back to v2.
        std::fs::write(dir.join(format!("{}.partial", v32.filename)), b"partial").unwrap();
        std::fs::write(dir.join(v32.filename), b"bad-v32").unwrap();
        assert_eq!(download::installed(&v32, &dir), None);
        assert_eq!(
            resolve_decision_in(&v32, Some(&v2), &dir),
            Some(ModelFiles {
                weights: v2_path.clone(),
                draft: None,
            })
        );

        // 5. Verified v3.2 installed alongside v2 -> prefers v3.2 and leaves v2 intact.
        let v32_path = write_verified(&dir, &v32, b"v32-bytes!!");
        assert_eq!(
            resolve_decision_in(&v32, Some(&v2), &dir),
            Some(ModelFiles {
                weights: v32_path.clone(),
                draft: None,
            })
        );
        assert!(v2_path.exists(), "v2 must never be deleted automatically");

        // 6. Only verified v3.2 installed -> uses v3.2.
        std::fs::remove_file(&v2_path).unwrap();
        assert_eq!(
            resolve_decision_in(&v32, Some(&v2), &dir),
            Some(ModelFiles {
                weights: v32_path,
                draft: None,
            })
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
