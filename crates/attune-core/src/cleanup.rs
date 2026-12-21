//! Transcript text as people read it: without fillers ("uh", "øhm") and
//! without words said twice in a row ("I I think", "the the"). Nothing is
//! reworded, so the text is still what was said.
//!
//! A saved meeting's transcript reads cleaned unless
//! the person shows the raw words; the text and Markdown exports and what
//! the language model reads after a meeting are cleaned; the saved
//! transcript and the JSON export keep every word the model heard.
//!
//! Hex strips English fillers from a dictation (`src/dictation/filler_words.rs`,
//! anomalyco/hex@3e69978e) and keeps "er" and "um" in other languages;
//! this list differs because it covers Danish too and leaves out "er"
//! (Danish for "is") itself.

/// Hesitations dropped wherever they stand, English and Danish. Not "er":
/// it is Danish for "is".
const FILLERS: [&str; 13] = [
    "uh", "uhm", "um", "umm", "erm", "ah", "hmm", "hm", "mm", "øh", "øhm", "æh", "æhm",
];

/// The longest run of words a repeat can be ("we can we can").
const LONGEST_REPEAT: usize = 3;

/// `text` without fillers and repeated words.
pub fn readable(text: &str) -> String {
    capitalized(&cleaned(text))
}

/// `text` as [`readable`] makes it, for words that go on from earlier ones
/// (a live passage's draft tail after its final words): its first word
/// keeps its case unless a filler opening a sentence handed it a capital.
pub fn readable_tail(text: &str) -> String {
    cleaned(text)
}

/// `text` without fillers and repeated words, its first letter as it was.
fn cleaned(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut kept: Vec<String> = Vec::with_capacity(words.len());
    // A filler that opened a sentence hands its capital to the next word.
    let mut capitalizes_next = false;
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        if FILLERS.contains(&core(word).as_str()) {
            // Keep the sentence end a filler carried: "so uh." stays a full stop.
            if let (Some(end), Some(last)) = (word.chars().last(), kept.last_mut())
                && ".?!".contains(end)
                && let Some(last_char) = last.chars().last()
                && !".?!".contains(last_char)
            {
                if ",;:".contains(last_char) {
                    last.pop();
                }
                last.push(end);
            }
            capitalizes_next |= word.chars().next().is_some_and(char::is_uppercase);
            index += 1;
            continue;
        }
        let repeated = (1..=LONGEST_REPEAT).find(|&length| {
            index + length <= words.len()
                && kept.len() >= length
                && words[index..index + length]
                    .iter()
                    .all(|w| core(w).chars().any(char::is_alphabetic))
                && kept[kept.len() - length..]
                    .iter()
                    .zip(&words[index..index + length])
                    .all(|(said, again)| core(said) == core(again))
        });
        if let Some(length) = repeated {
            // Keep the later copy's punctuation: "the the," leaves "the,".
            if let Some(end) = words[index + length - 1].chars().last()
                && !end.is_alphanumeric()
                && let Some(last) = kept.last_mut()
            {
                let trimmed = last.trim_end_matches(|c: char| !c.is_alphanumeric()).len();
                last.truncate(trimmed);
                last.push(end);
            }
            index += length;
            continue;
        }
        kept.push(if std::mem::take(&mut capitalizes_next) {
            capitalized(word)
        } else {
            word.to_string()
        });
        index += 1;
    }
    let joined = kept.join(" ");
    let mut result = joined.as_str();
    while let Some(rest) = result.strip_prefix([',', ';']) {
        result = rest.trim();
    }
    result.to_string()
}

/// A word without the punctuation around it, lowercased: "Q1 Q2" and
/// "ticket-101 ticket-102" are different words, not a repeat.
fn core(word: &str) -> String {
    word.trim_matches(is_punctuation).to_lowercase()
}

/// Punctuation as Foundation's `punctuationCharacters` has it: not symbols
/// such as `$`, `+` or `=`.
fn is_punctuation(c: char) -> bool {
    (c.is_ascii_punctuation() && !"$+<=>^`|~".contains(c)) || "…“”‘’«»–—¿¡„‚".contains(c)
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::{readable, readable_tail};

    #[test]
    fn fillers_leave_and_a_capital_they_opened_moves_on() {
        assert_eq!(
            readable("Um, so the price is nine thousand."),
            "So the price is nine thousand."
        );
        assert_eq!(
            readable("That is more than we budgeted, uh, for this year."),
            "That is more than we budgeted, for this year."
        );
        assert_eq!(readable("Øhm, det er fint."), "Det er fint.", "Danish");
    }

    #[test]
    fn a_filler_keeps_the_sentence_end_it_carried() {
        assert_eq!(readable("We could go, um."), "We could go.");
        assert_eq!(readable("We could go uh?"), "We could go?");
    }

    #[test]
    fn repeats_of_up_to_three_words_go_keeping_the_later_punctuation() {
        assert_eq!(readable("I I think so"), "I think so");
        assert_eq!(readable("the the, plan"), "The, plan");
        assert_eq!(readable("we can we can start"), "We can start");
        assert_eq!(
            readable("Go. Go."),
            "Go.",
            "punctuation around a word is ignored"
        );
    }

    #[test]
    fn different_words_and_danish_er_stay() {
        for text in [
            "Q1 Q2 numbers",
            "Ticket-101 ticket-102",
            "Det er godt.",
            "The umbrella is ahead.",
            "4 4 people",
            "",
        ] {
            assert_eq!(readable(text), text);
        }
    }

    #[test]
    fn the_first_letter_reads_capitalized() {
        assert_eq!(readable("and then we left"), "And then we left");
    }

    #[test]
    fn a_tail_keeps_its_first_words_case_unless_a_filler_opened_a_sentence() {
        assert_eq!(readable_tail("uh nine thousand"), "nine thousand");
        assert_eq!(readable("uh nine thousand"), "Nine thousand");
        assert_eq!(
            readable_tail("a year. Um, the the rest"),
            "a year. The rest"
        );
    }

    #[test]
    fn a_leading_comma_left_by_a_filler_goes() {
        assert_eq!(readable("uh , okay then"), "Okay then");
    }
}
