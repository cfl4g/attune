//! How a model takes a meeting's terms, after Hex's `VocabularySlot` and
//! `with_vocabulary` (`src/transcription/gguf_session.rs`,
//! `src/dictation/vocabulary.rs`, anomalyco/hex@c84998d):
//!
//! - Parakeet (Parakeet Unified and Nemotron live, Parakeet v3 in the final
//!   pass) is biased toward them: the terms go in the run's vocabulary with
//!   Parakeet's vocabulary extension, and the engine writes a term in place
//!   of the heard words only where the audio supports it (an offline RNN-T
//!   run decodes the term beside the greedy path; streams and TDT heads
//!   rescore the greedy words).
//! - Whisper (the Danish final pass) reads them as its context prompt, as
//!   many as fit in 500 characters, in whole-clip runs only.
//!
//! A warm-up never takes them (Hex's `RunKind::takes_vocabulary`).
//! Whatever the model does, the words are then spelled as the person spells
//! the terms (`Terms::spell`).

use attune_core::terms::Terms;

/// How readily Parakeet swaps heard words for a term that sounds like them,
/// in nats per piece of the term: Hex's default ("Normal",
/// `VocabularyBoost::nats`), which Hex measured on real recordings
/// (`docs/research/vocabulary-boost-results.md`).
pub const BOOST: f32 = 2.5;
/// The most of the terms Whisper's prompt carries, in characters: its slot
/// holds 223 tokens and an overlong prompt loses its first terms (Hex's
/// `prompt_chars`).
const WHISPER_PROMPT_CHARS: usize = 500;

/// How a loaded model takes terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// Parakeet's vocabulary rescoring, a run extension.
    Bias,
    /// The context prompt, up to this many characters.
    Prompt(usize),
    /// Neither: only the spelling applies.
    None,
}

impl Slot {
    /// What `model` accepts (Hex's `VocabularySlot::of`).
    pub(crate) fn of(model: &transcribe_cpp::Model) -> Slot {
        let architecture = model.arch();
        if architecture == "parakeet"
            && model.accepts_ext(
                transcribe_cpp::ExtSlot::Run,
                transcribe_cpp::sys::TRANSCRIBE_EXT_KIND_PARAKEET_VOCABULARY,
            )
        {
            return Slot::Bias;
        }
        if architecture == "whisper" && model.supports(transcribe_cpp::Feature::ContextPrompt) {
            return Slot::Prompt(WHISPER_PROMPT_CHARS);
        }
        Slot::None
    }

    /// `options` with `terms` added the way this model takes them. A
    /// stream takes no prompt (Hex's `with_vocabulary`).
    pub(crate) fn options(
        self,
        options: transcribe_cpp::RunOptions,
        terms: &Terms,
        stream: bool,
    ) -> transcribe_cpp::RunOptions {
        if terms.is_empty() {
            return options;
        }
        match self {
            Slot::Bias if options.family.is_none() => transcribe_cpp::RunOptions {
                vocabulary: terms.as_slice().to_vec(),
                family: Some(transcribe_cpp::RunExtension::ParakeetVocabulary(
                    transcribe_cpp::ParakeetVocabularyOptions {
                        boost: Some(BOOST),
                        sounds_like: Vec::new(),
                    },
                )),
                ..options
            },
            Slot::Prompt(max_chars) if !stream && options.prompt.is_none() => {
                transcribe_cpp::RunOptions {
                    prompt: Some(prompt(terms, max_chars)),
                    ..options
                }
            }
            _ => options,
        }
    }
}

/// The leading terms that fit in `max_chars`, joined by ", " (Hex's
/// `prompt_for`).
fn prompt(terms: &Terms, max_chars: usize) -> String {
    let mut chars = 0;
    let mut kept = Vec::new();
    for term in terms.as_slice() {
        chars += if kept.is_empty() { 0 } else { 2 } + term.chars().count();
        if chars > max_chars {
            break;
        }
        kept.push(term.as_str());
    }
    kept.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bias_adds_the_terms_and_parakeets_extension() {
        let terms = Terms::new(["Ledgerline", "Tallybook"]);
        let options = Slot::Bias.options(transcribe_cpp::RunOptions::default(), &terms, true);
        assert_eq!(options.vocabulary, ["Ledgerline", "Tallybook"]);
        assert!(matches!(
            options.family,
            Some(transcribe_cpp::RunExtension::ParakeetVocabulary(ref bias)) if bias.boost == Some(BOOST)
        ));
    }

    #[test]
    fn a_prompt_takes_the_terms_that_fit_and_never_goes_to_a_stream() {
        let terms = Terms::new(["Ledgerline", "Tallybook", "Hollowmere"]);
        let options =
            Slot::Prompt(22).options(transcribe_cpp::RunOptions::default(), &terms, false);
        assert_eq!(options.prompt.as_deref(), Some("Ledgerline, Tallybook"));
        let streamed =
            Slot::Prompt(500).options(transcribe_cpp::RunOptions::default(), &terms, true);
        assert_eq!(streamed.prompt, None);
    }

    #[test]
    fn no_terms_leave_the_options_as_they_were() {
        let plain = transcribe_cpp::RunOptions::default();
        assert_eq!(
            Slot::Bias.options(plain.clone(), &Terms::default(), false),
            plain
        );
    }
}
