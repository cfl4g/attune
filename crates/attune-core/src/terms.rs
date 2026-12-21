//! A meeting's terms: the names, products and jargon the person spells a
//! certain way ("Ledgerline", "Tallybook", "Mølleby Bryghus").
//!
//! Recognition takes them two ways. The speech engines that can are biased
//! toward them (`attune_asr`: Parakeet's vocabulary rescoring, Whisper's
//! context prompt, as Hex feeds its vocabulary in
//! `src/transcription/gguf_session.rs`, anomalyco/hex@c84998d). Then every
//! recognizer's words are spelled as the person spells them
//! ([`Terms::spell`]), which catches what biasing
//! leaves in another case, hyphenation or split into words.
//!
//! A meeting's package keeps the terms it was recorded with
//! (`meeting.json`), so the final pass and a recovered meeting use them too.

use serde::{Deserialize, Serialize};

use crate::transcript::Word;

/// A meeting's terms, within these limits: at most
/// 30, each at most 40 characters, 600 in
/// all as the prompts list them, each once whatever its case.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<String>", into = "Vec<String>")]
pub struct Terms(Vec<String>);

impl Terms {
    pub const MAX_TERMS: usize = 30;
    pub const MAX_TERM: usize = 40;
    /// All terms together, joined by ", ".
    pub const MAX_TOTAL: usize = 600;
    /// A term shorter than this, in letters and digits, is never spelled
    /// in: "AI" would turn every "ai" into it.
    const MIN_KEY: usize = 3;
    /// The most words a spoken term can come out as ("type safe" for
    /// "TypeSafe").
    const MAX_RUN: usize = 4;

    /// `terms` cut to the limits: runs of whitespace become one space, each
    /// is cut to [`MAX_TERM`](Self::MAX_TERM) characters, empty and
    /// repeated ones are dropped, and the list ends before the one that
    /// would pass [`MAX_TOTAL`](Self::MAX_TOTAL).
    pub fn new<S: AsRef<str>>(terms: impl IntoIterator<Item = S>) -> Terms {
        let mut seen = std::collections::HashSet::new();
        let mut total = 0;
        let kept = terms
            .into_iter()
            .map(|term| cut(term.as_ref(), Self::MAX_TERM))
            .filter(|term| !term.is_empty() && seen.insert(term.to_lowercase()))
            .take(Self::MAX_TERMS)
            .take_while(|term| {
                total += term.chars().count() + 2;
                total - 2 <= Self::MAX_TOTAL
            })
            .collect();
        Terms(kept)
    }

    /// The terms in `text`, separated by commas or new lines, as the
    /// person types them.
    pub fn parse(text: &str) -> Terms {
        Terms::new(text.split([',', '\n']))
    }

    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `words` with each term spelled as the person spells it: a word that
    /// matches a term but for case,
    /// hyphens and other punctuation becomes the term, and so does a run of
    /// up to four words that matches it word for word, counting the parts of
    /// "TypeSafe" as words, so "type safe," becomes one word "TypeSafe,"
    /// from the first word's start to the last one's end, but "quill on"
    /// never becomes "Quillon". Punctuation around it stays; nothing else
    /// changes.
    pub fn spell(&self, words: Vec<Word>) -> Vec<Word> {
        let keyed: Vec<(String, usize, &str)> = self
            .0
            .iter()
            .map(|term| (key(term), parts(term), term.as_str()))
            .filter(|(key, _, _)| key.chars().count() >= Self::MIN_KEY)
            .collect();
        if keyed.is_empty() {
            return words;
        }
        let mut spelled = Vec::with_capacity(words.len());
        let mut index = 0;
        while index < words.len() {
            let longest = Self::MAX_RUN.min(words.len() - index);
            let found = (1..=longest).rev().find_map(|length| {
                let run = &words[index..index + length];
                let run_key: String = run.iter().map(|w| key(&w.text)).collect();
                keyed
                    .iter()
                    .find(|(key, parts, _)| *key == run_key && (length == 1 || length == *parts))
                    .map(|(_, _, term)| (length, *term))
            });
            let Some((length, term)) = found else {
                spelled.push(words[index].clone());
                index += 1;
                continue;
            };
            let run = &words[index..index + length];
            let (first, last) = (&run[0], &run[length - 1]);
            let leading: String = first
                .text
                .chars()
                .take_while(|c| !c.is_alphanumeric())
                .collect();
            let trailing: String = {
                let mut tail: Vec<char> = last
                    .text
                    .chars()
                    .rev()
                    .take_while(|c| !c.is_alphanumeric())
                    .collect();
                tail.reverse();
                tail.into_iter().collect()
            };
            spelled.push(Word {
                text: format!("{leading}{term}{trailing}"),
                start: first.start,
                end: last.end,
                confidence: run.iter().map(|w| w.confidence).fold(1.0, f32::min),
            });
            index += length;
        }
        spelled
    }
}

impl From<Vec<String>> for Terms {
    fn from(terms: Vec<String>) -> Terms {
        Terms::new(terms)
    }
}

impl From<Terms> for Vec<String> {
    fn from(terms: Terms) -> Vec<String> {
        terms.0
    }
}

impl std::fmt::Display for Terms {
    /// As the person types them: "Ledgerline, Tallybook".
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join(", "))
    }
}

/// What a word or term is compared by: its letters and digits, lower case.
fn key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// How many words a term is: split at spaces, hyphens and a lower-case
/// letter followed by a capital ("TypeSafe" is two).
fn parts(term: &str) -> usize {
    let mut count = 0;
    let mut previous: Option<char> = None;
    for c in term.chars() {
        let starts = c.is_alphanumeric()
            && previous
                .is_none_or(|p| !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()));
        if starts {
            count += 1;
        }
        previous = Some(c);
    }
    count
}

fn cut(text: &str, limit: usize) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    words
        .chars()
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::StreamTime;

    /// One word per second from `text`, split at spaces.
    fn words(text: &str) -> Vec<Word> {
        text.split(' ')
            .enumerate()
            .map(|(i, w)| {
                let start = StreamTime::from_secs_f64(i as f64);
                Word::new(w, start, StreamTime::from_secs_f64(i as f64 + 0.5))
            })
            .collect()
    }

    fn text(words: &[Word]) -> String {
        words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn meeting_terms() -> Terms {
        Terms::new(["TypeSafe", "Quillon", "Mølleby Bryghus", "AI"])
    }

    #[test]
    fn spell_writes_a_term_for_a_word_or_a_run_that_spells_it() {
        let terms = meeting_terms();
        let spelled = terms.spell(words("We moved to type safe, then quillon."));
        assert_eq!(text(&spelled), "We moved to TypeSafe, then Quillon.");
        assert_eq!(
            text(&terms.spell(words("Hos mølleby-bryghus bruger de ai."))),
            "Hos Mølleby Bryghus bruger de ai.",
            "a hyphenated word matches a two-word term; a two-letter term is left alone"
        );
    }

    #[test]
    fn spell_leaves_words_that_only_share_letters_with_a_term() {
        let terms = meeting_terms();
        let said = "The types are safe and quill on top.";
        assert_eq!(text(&terms.spell(words(said))), said);
        assert_eq!(
            text(&Terms::default().spell(words("type safe"))),
            "type safe"
        );
    }

    #[test]
    fn spell_gives_a_run_the_first_words_start_and_the_last_words_end() {
        let spelled = meeting_terms().spell(words("so type safe"));
        assert_eq!(spelled.len(), 2);
        assert_eq!(spelled[1].text, "TypeSafe");
        assert_eq!(spelled[1].start, StreamTime::from_secs_f64(1.0));
        assert_eq!(spelled[1].end, StreamTime::from_secs_f64(2.5));
    }

    #[test]
    fn new_cuts_terms_to_the_limits_and_drops_repeats() {
        let long = "x".repeat(60);
        let terms = Terms::parse(&format!(" Ledgerline ,ledgerline,\n Tally   book, ,{long}"));
        assert_eq!(terms.as_slice()[..2], ["Ledgerline", "Tally book"]);
        assert_eq!(terms.as_slice()[2].chars().count(), Terms::MAX_TERM);
        let many = Terms::new((0..50).map(|i| format!("Term{i}")));
        assert_eq!(many.as_slice().len(), Terms::MAX_TERMS);
        let wide = Terms::new((0..30).map(|i| format!("{i:0>38}")));
        // 15 terms of 38 characters and their separators fill 598 of 600.
        assert_eq!(wide.as_slice().len(), 15);
        assert_eq!(wide.to_string().chars().count(), 15 * 38 + 14 * 2);
    }
}
