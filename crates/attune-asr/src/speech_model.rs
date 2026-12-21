//! The speech models a meeting can be transcribed with, what each can do,
//! and which is Automatic for each role.
//!
//! A model plays one of two roles for a language: **live** (it streams, so
//! words show as they are spoken) or **final** (it transcribes the saved
//! recording after Stop). Only the combinations the code runs are offered:
//!
//! | Model | Live | Final | Languages |
//! | --- | --- | --- | --- |
//! | Parakeet Unified English | streams | — | English |
//! | Nemotron 3.5 | streams, with a language prompt | — | English, Danish |
//! | Parakeet v3 | — | offline | English, Danish |
//! | Whisper large-v3 turbo | — | offline, with Silero | English, Danish |
//!
//! Whisper does not stream; Parakeet v3 has no streaming shape here; the two
//! streaming models are not run offline by the final pass. Nemotron takes
//! the meeting's language as its prompt (`en-US`, `da-DK`, Hex's
//! `NEMOTRON_3_5_LOCALES`, `src/transcription/artifacts.rs`,
//! anomalyco/hex@e117dbe0). Parakeet v3 knows 25 European languages, Danish
//! among them, and finds the language itself; Whisper is told it.
//!
//! **Automatic** is the setup ADR 0005 chose and the project measures:
//! Parakeet Unified live and Parakeet v3 final for English, Nemotron 3.5
//! live (refined by Whisper) and Whisper final for Danish.

use attune_core::language::Language;

use crate::catalog::{self, Artifact};

/// A speech model Attune can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SpeechModel {
    /// Parakeet Unified English: streams, English only.
    ParakeetUnified,
    /// Nemotron 3.5: streams, with the language as its prompt.
    Nemotron,
    /// Parakeet v3: the final pass, finding the language itself.
    ParakeetV3,
    /// Whisper large-v3 turbo: the final pass, over Silero's speech.
    Whisper,
}

impl SpeechModel {
    /// Every model, in the order Settings lists them.
    pub const ALL: [SpeechModel; 4] = [
        SpeechModel::ParakeetUnified,
        SpeechModel::Nemotron,
        SpeechModel::ParakeetV3,
        SpeechModel::Whisper,
    ];

    /// The name `settings.json` and a meeting's package keep it by. Never
    /// changes once released.
    pub fn id(self) -> &'static str {
        match self {
            SpeechModel::ParakeetUnified => "parakeet-unified-en",
            SpeechModel::Nemotron => "nemotron-3.5",
            SpeechModel::ParakeetV3 => "parakeet-v3",
            SpeechModel::Whisper => "whisper-large-v3-turbo",
        }
    }

    /// The model with this [`id`](Self::id), if this build has it.
    pub fn named(id: &str) -> Option<SpeechModel> {
        SpeechModel::ALL.into_iter().find(|model| model.id() == id)
    }

    /// The model's file.
    pub fn artifact(self) -> Artifact {
        match self {
            SpeechModel::ParakeetUnified => catalog::PARAKEET_UNIFIED_EN,
            SpeechModel::Nemotron => catalog::NEMOTRON_3_5,
            SpeechModel::ParakeetV3 => catalog::PARAKEET_V3,
            SpeechModel::Whisper => catalog::WHISPER_TURBO,
        }
    }

    /// Its name as the window shows it.
    pub fn name(self) -> &'static str {
        self.artifact().name
    }

    /// Whether it recognizes `language`.
    pub fn knows(self, language: Language) -> bool {
        match self {
            SpeechModel::ParakeetUnified => language == Language::English,
            SpeechModel::Nemotron | SpeechModel::ParakeetV3 | SpeechModel::Whisper => true,
        }
    }

    /// Whether it can be the live model for `language`: it streams and
    /// knows the language.
    pub fn runs_live(self, language: Language) -> bool {
        matches!(self, SpeechModel::ParakeetUnified | SpeechModel::Nemotron) && self.knows(language)
    }

    /// Whether it can make `language`'s final transcript.
    pub fn runs_final(self, language: Language) -> bool {
        matches!(self, SpeechModel::ParakeetV3 | SpeechModel::Whisper) && self.knows(language)
    }

    /// The live model a meeting in `language` uses unless the person picks
    /// another (ADR 0005).
    pub fn automatic_live(language: Language) -> SpeechModel {
        match language {
            Language::English => SpeechModel::ParakeetUnified,
            Language::Danish => SpeechModel::Nemotron,
        }
    }

    /// The final-pass model a meeting in `language` uses unless the person
    /// picks another (ADR 0005).
    pub fn automatic_final(language: Language) -> SpeechModel {
        match language {
            Language::English => SpeechModel::ParakeetV3,
            Language::Danish => SpeechModel::Whisper,
        }
    }

    /// Every file it needs live in `language`, in the order it needs them.
    /// A Danish meeting's live words are refined by Whisper, which finds
    /// the speech with Silero ([`crate::refine`]), so those come too.
    pub fn live_files(self, language: Language) -> Vec<Artifact> {
        let mut files = vec![self.artifact()];
        if language == Language::Danish {
            files.extend(SpeechModel::Whisper.final_files());
        }
        files
    }

    /// Every file it needs to make a final transcript: Whisper also loads
    /// Silero, which cuts the recording at pauses.
    pub fn final_files(self) -> Vec<Artifact> {
        let mut files = vec![self.artifact()];
        if self == SpeechModel::Whisper {
            files.push(catalog::SILERO_VAD);
        }
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(language: Language) -> Vec<&'static str> {
        SpeechModel::ALL
            .into_iter()
            .filter(|model| model.runs_live(language))
            .map(SpeechModel::id)
            .collect()
    }

    fn finals(language: Language) -> Vec<&'static str> {
        SpeechModel::ALL
            .into_iter()
            .filter(|model| model.runs_final(language))
            .map(SpeechModel::id)
            .collect()
    }

    #[test]
    fn speech_models_offer_only_what_streams_live_and_only_what_knows_the_language() {
        assert_eq!(
            live(Language::English),
            ["parakeet-unified-en", "nemotron-3.5"]
        );
        // Parakeet Unified knows no Danish: Nemotron is Danish's only one.
        assert_eq!(live(Language::Danish), ["nemotron-3.5"]);
        assert_eq!(
            finals(Language::English),
            ["parakeet-v3", "whisper-large-v3-turbo"]
        );
        assert_eq!(
            finals(Language::Danish),
            ["parakeet-v3", "whisper-large-v3-turbo"]
        );
    }

    #[test]
    fn automatic_is_a_model_that_can_play_its_role() {
        for language in Language::ALL {
            assert!(SpeechModel::automatic_live(language).runs_live(language));
            assert!(SpeechModel::automatic_final(language).runs_final(language));
        }
    }

    #[test]
    fn a_speech_model_is_found_by_its_saved_name() {
        for model in SpeechModel::ALL {
            assert_eq!(SpeechModel::named(model.id()), Some(model));
        }
        assert_eq!(SpeechModel::named("whisper-danish"), None);
    }

    #[test]
    fn danish_live_needs_whisper_for_its_refinement() {
        let names = |files: Vec<Artifact>| files.iter().map(|a| a.name).collect::<Vec<_>>();
        assert_eq!(
            names(SpeechModel::Nemotron.live_files(Language::Danish)),
            ["Nemotron 3.5", "Whisper large-v3 turbo", "Silero VAD"]
        );
        assert_eq!(
            names(SpeechModel::Nemotron.live_files(Language::English)),
            ["Nemotron 3.5"]
        );
        assert_eq!(
            names(SpeechModel::Whisper.final_files()),
            ["Whisper large-v3 turbo", "Silero VAD"]
        );
        assert_eq!(
            names(SpeechModel::ParakeetV3.final_files()),
            ["Parakeet v3"]
        );
    }
}
