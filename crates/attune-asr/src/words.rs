//! Words with timings from the stream's token rows.
//!
//! A Parakeet stream reports token rows (text, start and end in 80 ms
//! encoder frames, confidence) but no word rows; only an offline run fills
//! those. So words are built here the way the engine builds them offline: a
//! token whose text starts with a space, or follows a token of only a space,
//! begins a word, and the following tokens continue it (" rem", "em",
//! "ber"). One difference: a word's end is
//! the end of its last token with a letter or digit. The model emits a
//! punctuation mark at the end of the chunk that holds it, up to a second
//! after the word ("agenda" 5.12 s, "." 6.32 s on the synthetic meeting), and
//! that time would push the word into the next speaker's turn. Hex reads the
//! spoken span the same way (`spoken_text_end_ms` in
//! `src/transcription/engine/streaming.rs`, anomalyco/hex@e8cbeb9).

use attune_core::time::StreamTime;
use attune_core::transcript::Word;
use serde::{Deserialize, Serialize};

/// One token row of a stream's snapshot, as the engine reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Token {
    pub text: String,
    /// Start and end in milliseconds from the start of the stream's audio.
    pub t0: i64,
    pub t1: i64,
    /// The model's confidence, 0 to 1; NaN when it gives none.
    #[serde(default = "no_confidence")]
    pub p: f32,
}

fn no_confidence() -> f32 {
    f32::NAN
}

impl From<&transcribe_cpp::Token> for Token {
    fn from(token: &transcribe_cpp::Token) -> Self {
        Token {
            text: token.text.clone(),
            t0: token.t0_ms,
            t1: token.t1_ms,
            p: token.p,
        }
    }
}

/// The words `tokens` spell, placed on the stream clock from `origin`, the
/// stream time of the stream's first sample. Confidence is the mean of the
/// word's token confidences.
pub(crate) fn words(tokens: &[Token], origin: StreamTime) -> Vec<Word> {
    let mut words: Vec<Building> = Vec::new();
    // A space can be a token of its own (before digits: " by", " ", "2",
    // "5"); it still ends the word before it.
    let mut after_space = false;
    for token in tokens {
        let starts_word = after_space || token.text.starts_with(char::is_whitespace);
        let text = token.text.trim();
        after_space = text.is_empty() || token.text.ends_with(char::is_whitespace);
        if text.is_empty() {
            continue;
        }
        match words.last_mut() {
            Some(word) if !starts_word => word.add(token, text),
            _ => words.push(Building::new(token, text)),
        }
    }
    words.into_iter().map(|word| word.finish(origin)).collect()
}

struct Building {
    text: String,
    start: i64,
    /// The end of the last token with a letter or digit, if any yet.
    spoken_end: Option<i64>,
    /// The end of the last token, for a word of punctuation alone.
    end: i64,
    confidence_sum: f32,
    confidences: u32,
}

impl Building {
    fn new(token: &Token, text: &str) -> Self {
        let mut word = Building {
            text: String::new(),
            start: token.t0,
            spoken_end: None,
            end: token.t1,
            confidence_sum: 0.0,
            confidences: 0,
        };
        word.add(token, text);
        word
    }

    fn add(&mut self, token: &Token, text: &str) {
        self.text.push_str(text);
        self.end = self.end.max(token.t1);
        if text.chars().any(char::is_alphanumeric) {
            self.spoken_end = Some(self.spoken_end.unwrap_or(token.t1).max(token.t1));
        }
        if token.p.is_finite() {
            self.confidence_sum += token.p;
            self.confidences += 1;
        }
    }

    fn finish(self, origin: StreamTime) -> Word {
        let at = |ms: i64| StreamTime::from_micros(origin.as_micros() + ms.max(0) as u64 * 1_000);
        let start = at(self.start);
        let end = at(self.spoken_end.unwrap_or(self.end)).max(start);
        let mut word = Word::new(self.text, start, end);
        if self.confidences > 0 {
            word.confidence = (self.confidence_sum / self.confidences as f32).clamp(0.0, 1.0);
        }
        word
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str, t0: i64, t1: i64, p: f32) -> Token {
        Token {
            text: text.into(),
            t0,
            t1,
            p,
        }
    }

    fn summary(words: &[Word]) -> Vec<(String, u64, u64)> {
        words
            .iter()
            .map(|w| {
                (
                    w.text.clone(),
                    w.start.as_micros() / 1_000,
                    w.end.as_micros() / 1_000,
                )
            })
            .collect()
    }

    #[test]
    fn words_join_subword_tokens_and_start_at_a_leading_space() {
        // Token rows as the stream reported them for the synthetic meeting.
        let tokens = [
            token(" If", 1360, 1440, 0.99),
            token(" I", 1520, 1600, 1.0),
            token(" rem", 1600, 1680, 1.0),
            token("em", 1600, 1680, 1.0),
            token("ber", 1600, 1680, 1.0),
            token(" cor", 2000, 2080, 1.0),
            token("re", 2080, 2160, 1.0),
            token("ct", 2080, 2160, 1.0),
            token("ly", 2080, 2160, 0.96),
        ];
        assert_eq!(
            summary(&words(&tokens, StreamTime::ZERO)),
            [
                ("If".into(), 1360, 1440),
                ("I".into(), 1520, 1600),
                ("remember".into(), 1600, 1680),
                ("correctly".into(), 2000, 2160),
            ]
        );
    }

    #[test]
    fn words_keep_punctuation_text_but_not_its_late_time() {
        let tokens = [
            token(" ag", 5120, 5200, 1.0),
            token("enda", 5200, 5280, 1.0),
            token(".", 6240, 6320, 0.9),
            token(" My", 6480, 6560, 1.0),
        ];
        assert_eq!(
            summary(&words(&tokens, StreamTime::ZERO)),
            [("agenda.".into(), 5120, 5280), ("My".into(), 6480, 6560)]
        );
    }

    #[test]
    fn words_are_placed_on_the_stream_clock_from_the_window_origin() {
        let tokens = [token(" Ask", 400, 480, 1.0)];
        let placed = words(&tokens, StreamTime::from_millis(12_000));
        assert_eq!(summary(&placed), [("Ask".into(), 12_400, 12_480)]);
    }

    #[test]
    fn words_average_token_confidence_and_skip_missing_values() {
        let tokens = [
            token(" off", 4560, 4640, 0.5),
            token("-", 4640, 4720, f32::NAN),
            token("site", 4800, 4880, 1.0),
        ];
        let built = words(&tokens, StreamTime::ZERO);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].text, "off-site");
        assert!((built[0].confidence - 0.75).abs() < 1e-6, "{built:?}");
    }

    #[test]
    fn words_split_at_a_space_token_before_digits() {
        // The stream spells "by 25 to 30" with the space as its own token
        // (FLEURS en 1904, `tests/fixtures`).
        let tokens = [
            token(" by", 7440, 7520, 1.0),
            token(" ", 7600, 7680, 1.0),
            token("2", 7680, 7760, 1.0),
            token("5", 7760, 7840, 1.0),
            token(" to", 8240, 8320, 1.0),
            token(" ", 8320, 8400, 1.0),
            token("3", 8400, 8480, 1.0),
            token("0", 8480, 8560, 1.0),
        ];
        assert_eq!(
            summary(&words(&tokens, StreamTime::ZERO)),
            [
                ("by".into(), 7440, 7520),
                ("25".into(), 7680, 7840),
                ("to".into(), 8240, 8320),
                ("30".into(), 8400, 8560),
            ]
        );
    }

    #[test]
    fn words_start_with_the_first_token_even_without_a_space() {
        let tokens = [token("Yes", 100, 180, 1.0), token(",", 180, 260, 1.0)];
        assert_eq!(
            summary(&words(&tokens, StreamTime::ZERO)),
            [("Yes,".into(), 100, 180)]
        );
    }
}
