//! The language a meeting is spoken in. It picks the speech models: the
//! live recognizer and the final pass (`attune-asr`). Each meeting keeps
//! its language in its record.

use serde::{Deserialize, Serialize};

/// A language Attune transcribes. Saved by its ISO 639-1 code (`"en"`,
/// `"da"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Language {
    /// What a meeting saved before languages existed was recorded in.
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "da")]
    Danish,
}

impl Language {
    /// Every language, in the order the window offers them.
    pub const ALL: [Language; 2] = [Language::English, Language::Danish];

    /// The ISO 639-1 code: `en`, `da`.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Danish => "da",
        }
    }

    /// The language's name in English.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Danish => "Danish",
        }
    }

    /// The language with this code (`en`, `da`, any case), if Attune has it.
    pub fn from_code(code: &str) -> Option<Language> {
        Language::ALL
            .into_iter()
            .find(|language| language.code().eq_ignore_ascii_case(code.trim()))
    }

    /// The language a new meeting starts in for a person whose system
    /// prefers `locale` (a BCP 47 tag such as `da-DK`, or a POSIX locale
    /// such as `da_DK.UTF-8`): Danish for Danish, English for everything
    /// else, which is what the speech models cover. Hex picks its speech
    /// model from the same primary subtag (`preferred_language` in
    /// `src/desktop/i18n.rs`, anomalyco/hex@e8cbeb9).
    pub fn for_locale(locale: &str) -> Language {
        let primary = locale.split(['-', '_', '.', '@']).next().unwrap_or("");
        Language::from_code(primary).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_for_locale_reads_the_primary_subtag() {
        assert_eq!(Language::for_locale("da-DK"), Language::Danish);
        assert_eq!(Language::for_locale("da_DK.UTF-8"), Language::Danish);
        assert_eq!(Language::for_locale("DA"), Language::Danish);
        assert_eq!(Language::for_locale("en-GB"), Language::English);
        // Languages Attune has no models for start in English.
        assert_eq!(Language::for_locale("sv-SE"), Language::English);
        assert_eq!(Language::for_locale("C"), Language::English);
        assert_eq!(Language::for_locale(""), Language::English);
    }

    #[test]
    fn language_saves_as_its_code() {
        assert_eq!(serde_json::to_string(&Language::Danish).unwrap(), "\"da\"");
        let read: Language = serde_json::from_str("\"en\"").unwrap();
        assert_eq!(read, Language::English);
        assert!(serde_json::from_str::<Language>("\"sv\"").is_err());
    }
}
