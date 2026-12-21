//! Correcting a saved meeting's transcript by hand: a passage's words
//! rewritten, or the passage moved to another voice.
//!
//! Every correction is one [`TranscriptEdit`]: the turns as the window
//! showed them, and the turns that take their place. The store saves it
//! only while those turns are still in the meeting as shown
//! ([`crate::store::MeetingStore::edit_transcript`]), and undoing it is the
//! same edit the other way round ([`TranscriptEdit::undo`]). The meeting
//! records the stretch of time each correction covers ([`Correction`]), and
//! a final pass in the meeting's language keeps the words there as the
//! person left them, none where they deleted some
//! ([`crate::store::MeetingDocument::set_final_transcript`]). The
//! stretches are kept apart from the turns because a deleted word leaves
//! no turn behind to say where it was.
//!
//! The time rule ([`TranscriptEdit::words`]): the passage's words and the
//! corrected text are compared as words between spaces (a recognized
//! word and the punctuation after it, "Hello" ",", read as the one word
//! "Hello," as the transcript shows them), by their longest common
//! sequence.
//!
//! - A word left as it was keeps its times, its confidence and its turn.
//! - A run of changed words that replaces as many words takes their times
//!   one for one ("Jon" to "John" keeps the word's time).
//! - A run that replaces a different number of words shares the time from
//!   the first replaced word's start to the last one's end evenly.
//! - Words added between two words share the pause between them evenly,
//!   or sit at the instant they meet when there is none.
//! - A changed word is the person's, so its confidence is 1.
//!
//! So every word has a time inside the passage, in order: search, jumping
//! to a passage, playback and exports find the corrected words where the
//! old ones were. Changed words go to the turn of the first word they
//! replace (an added word to the turn of the word before it), and a turn
//! left without words is gone.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::store::SavedTurn;
use crate::time::StreamTime;
use crate::transcript::{SpeakerId, Word, closes};

/// A stretch of the recording whose transcript the person corrected: from
/// the first word of the passage a correction changed to the end of its
/// last, before or after it ([`TranscriptEdit::span`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correction {
    pub start: StreamTime,
    pub end: StreamTime,
}

impl Correction {
    /// Whether `word` shares any time with the stretch, as
    /// [`Word::overlaps`] counts it.
    pub fn covers(&self, word: &Word) -> bool {
        word.overlaps(&Word::new("", self.start, self.end))
    }
}

/// A correction of a saved meeting's transcript: the turns `seen`, as the
/// window showed them, become `turns`. `turns` reuse IDs of `seen` only, and
/// may be empty (every word of the passage deleted).
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptEdit {
    pub seen: Vec<SavedTurn>,
    pub turns: Vec<SavedTurn>,
    /// It takes back the correction that made `seen` from `turns`, whose
    /// record of the stretch goes with it.
    pub undo: bool,
}

impl TranscriptEdit {
    /// The passage made of the turns `seen` reads `text` instead, by the
    /// time rule in this module's documentation. `None` when `text` says
    /// what the passage says, or there are no turns.
    pub fn words(seen: Vec<SavedTurn>, text: &str) -> Option<TranscriptEdit> {
        let old = tokens(&seen);
        let new: Vec<&str> = text.split_whitespace().collect();
        let hunks = differences(&old, &new);
        if seen.is_empty() || hunks.is_empty() {
            return None;
        }
        let mut words: Vec<Vec<Word>> = vec![Vec::new(); seen.len()];
        let mut at = 0;
        for hunk in hunks.iter().chain(std::iter::once(&Hunk::END)) {
            let end = hunk.old.start.min(old.len());
            for token in &old[at..end] {
                words[token.turn].extend(token.words.iter().cloned());
            }
            if hunk.old.start > old.len() {
                break;
            }
            at = hunk.old.end;
            let typed = &new[hunk.new.clone()];
            if typed.is_empty() {
                continue;
            }
            let replaced = &old[hunk.old.clone()];
            if replaced.len() == typed.len() {
                for (token, text) in replaced.iter().zip(typed) {
                    words[token.turn].push(Word::new(*text, token.start(), token.end()));
                }
                continue;
            }
            let (turn, start, end) = match replaced {
                [first, ..] => (
                    first.turn,
                    first.start(),
                    replaced.iter().map(Token::end).max().unwrap_or(first.end()),
                ),
                [] => {
                    let before = hunk.old.start.checked_sub(1).map(|i| &old[i]);
                    let after = old.get(hunk.old.start);
                    let Some(next_to) = before.or(after) else {
                        continue;
                    };
                    let start = before.map_or(next_to.start(), Token::end);
                    let end = after.map_or(start, Token::start).max(start);
                    (next_to.turn, start, end)
                }
            };
            for (k, text) in typed.iter().enumerate() {
                let (from, to) = share(start, end, k, typed.len());
                words[turn].push(Word::new(*text, from, to));
            }
        }
        let turns = seen
            .iter()
            .zip(words)
            .filter(|(_, words)| !words.is_empty())
            .map(|(turn, mut words)| {
                words.sort_by_key(|w| w.start);
                SavedTurn {
                    id: turn.id,
                    speaker: turn.speaker,
                    words,
                }
            })
            .collect();
        Some(TranscriptEdit {
            seen,
            turns,
            undo: false,
        })
    }

    /// The passage made of the turns `seen` was said by `speaker`: every
    /// turn moves to that voice, its words as they are. `None` when it is
    /// that voice's already, or there are no turns.
    pub fn speaker(seen: Vec<SavedTurn>, speaker: SpeakerId) -> Option<TranscriptEdit> {
        if seen.iter().all(|turn| turn.speaker == Some(speaker)) {
            return None;
        }
        let turns = seen
            .iter()
            .map(|turn| SavedTurn {
                speaker: Some(speaker),
                ..turn.clone()
            })
            .collect();
        Some(TranscriptEdit {
            seen,
            turns,
            undo: false,
        })
    }

    /// The edit that undoes this one, once it is saved: its turns become
    /// the ones it replaced, and its stretch is no longer corrected.
    pub fn undo(&self) -> TranscriptEdit {
        TranscriptEdit {
            seen: self.turns.clone(),
            turns: self.seen.clone(),
            undo: !self.undo,
        }
    }

    /// The stretch it corrects: from the earliest word of its turns, before
    /// or after, to the end of the latest. `None` when it has no words.
    pub fn span(&self) -> Option<Correction> {
        let words = || self.seen.iter().chain(&self.turns).flat_map(|t| &t.words);
        let start = words().map(|w| w.start).min()?;
        let end = words().map(|w| w.end).max()?;
        Some(Correction { start, end })
    }
}

/// One word between spaces as the transcript shows it: a recognized word
/// and the closing punctuation after it in its turn.
struct Token {
    text: String,
    words: Vec<Word>,
    /// Its turn, by index in the passage.
    turn: usize,
}

impl Token {
    fn start(&self) -> StreamTime {
        self.words.first().map_or(StreamTime::ZERO, |w| w.start)
    }

    fn end(&self) -> StreamTime {
        self.words
            .iter()
            .map(|w| w.end)
            .max()
            .unwrap_or(StreamTime::ZERO)
    }
}

/// The passage's words as the transcript joins them
/// ([`crate::transcript::Passage::final_text`]).
fn tokens(turns: &[SavedTurn]) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    for (index, turn) in turns.iter().enumerate() {
        for word in &turn.words {
            match tokens.last_mut() {
                Some(last) if last.turn == index && closes(&word.text) => {
                    last.text.push_str(&word.text);
                    last.words.push(word.clone());
                }
                _ => tokens.push(Token {
                    text: word.text.clone(),
                    words: vec![word.clone()],
                    turn: index,
                }),
            }
        }
    }
    tokens
}

/// Old words `old` became new words `new`.
#[derive(Clone, Debug, PartialEq)]
struct Hunk {
    old: std::ops::Range<usize>,
    new: std::ops::Range<usize>,
}

impl Hunk {
    /// Past every word: what the loop copies the last unchanged words up to.
    const END: Hunk = Hunk {
        old: usize::MAX..usize::MAX,
        new: 0..0,
    };
}

/// Where `new` differs from `old`, by their longest common sequence, in
/// order.
fn differences(old: &[Token], new: &[&str]) -> Vec<Hunk> {
    let (n, m) = (old.len(), new.len());
    // common[i][j]: the longest common sequence of old[i..] and new[j..].
    let mut common = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            common[i][j] = if old[i].text == new[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut open: Option<Hunk> = None;
    while i < n || j < m {
        if i < n && j < m && old[i].text == new[j] {
            hunks.extend(open.take());
            i += 1;
            j += 1;
            continue;
        }
        let hunk = open.get_or_insert(Hunk {
            old: i..i,
            new: j..j,
        });
        if j == m || (i < n && common[i + 1][j] >= common[i][j + 1]) {
            i += 1;
            hunk.old.end = i;
        } else {
            j += 1;
            hunk.new.end = j;
        }
    }
    hunks.extend(open);
    hunks
}

/// The `k`th of `count` even shares of `start` to `end`.
fn share(start: StreamTime, end: StreamTime, k: usize, count: usize) -> (StreamTime, StreamTime) {
    let length = end.since(start).as_micros();
    let at = |k: usize| start + Duration::from_micros((length * k as u128 / count as u128) as u64);
    (at(k), at(k + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::TurnId;

    fn word(text: &str, start_ms: u64, end_ms: u64) -> Word {
        Word {
            confidence: 0.5,
            ..Word::new(
                text,
                StreamTime::from_millis(start_ms),
                StreamTime::from_millis(end_ms),
            )
        }
    }

    fn turn(id: u64, words: Vec<Word>) -> SavedTurn {
        SavedTurn {
            id: TurnId(id),
            speaker: Some(SpeakerId(0)),
            words,
        }
    }

    fn ms(word: &Word) -> (&str, u64, u64) {
        (
            word.text.as_str(),
            word.start.as_micros() / 1000,
            word.end.as_micros() / 1000,
        )
    }

    fn meet_jon() -> Vec<SavedTurn> {
        vec![turn(
            1,
            vec![
                word("Meet", 0, 400),
                word("Jon", 500, 900),
                word("at", 1_000, 1_200),
                word("ten", 1_300, 1_800),
                word(".", 1_800, 1_800),
            ],
        )]
    }

    #[test]
    fn words_one_for_one_reuses_the_replaced_words_times_and_keeps_the_rest() {
        let edit = TranscriptEdit::words(meet_jon(), "Meet John at ten.").unwrap();
        let words = &edit.turns[0].words;
        let shown: Vec<_> = words.iter().map(ms).collect();
        assert_eq!(
            shown,
            [
                ("Meet", 0, 400),
                ("John", 500, 900),
                ("at", 1_000, 1_200),
                ("ten", 1_300, 1_800),
                (".", 1_800, 1_800),
            ]
        );
        // Unchanged words are the recognizer's, the changed one the person's.
        assert_eq!(words[0].confidence, 0.5);
        assert_eq!(words[1].confidence, 1.0);
        assert_eq!(
            edit.span(),
            Some(Correction {
                start: StreamTime::ZERO,
                end: StreamTime::from_millis(1_800)
            })
        );
    }

    #[test]
    fn words_spread_a_run_of_another_length_over_the_replaced_span() {
        let edit = TranscriptEdit::words(meet_jon(), "Meet Jonas Smith at ten.").unwrap();
        let shown: Vec<_> = edit.turns[0].words.iter().map(ms).collect();
        // "Jon" was 500 to 900; "Jonas Smith" replaces it, sharing it evenly.
        assert_eq!(
            shown,
            [
                ("Meet", 0, 400),
                ("Jonas", 500, 700),
                ("Smith", 700, 900),
                ("at", 1_000, 1_200),
                ("ten", 1_300, 1_800),
                (".", 1_800, 1_800),
            ]
        );
    }

    #[test]
    fn words_added_between_two_share_the_pause_and_deleted_ones_go() {
        let edit = TranscriptEdit::words(meet_jon(), "Meet Jon, please, ten.").unwrap();
        let shown: Vec<_> = edit.turns[0].words.iter().map(ms).collect();
        // "Jon" became "Jon," (one for one), "at" became "please," (one
        // for one); nothing is added between words.
        assert_eq!(
            shown,
            [
                ("Meet", 0, 400),
                ("Jon,", 500, 900),
                ("please,", 1_000, 1_200),
                ("ten", 1_300, 1_800),
                (".", 1_800, 1_800),
            ]
        );
        let edit = TranscriptEdit::words(meet_jon(), "Meet Jon today at ten.").unwrap();
        let shown: Vec<_> = edit.turns[0].words.iter().map(ms).collect();
        assert_eq!(shown[2], ("today", 900, 1_000), "the pause after Jon");
        let edit = TranscriptEdit::words(meet_jon(), "Meet at ten.").unwrap();
        let texts: Vec<_> = edit.turns[0]
            .words
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        assert_eq!(texts, ["Meet", "at", "ten", "."]);
    }

    #[test]
    fn words_reads_closing_punctuation_with_its_word() {
        // "ten" "." shows as "ten."; changing it to "ten?" replaces both
        // words with one over their time.
        let edit = TranscriptEdit::words(meet_jon(), "Meet Jon at ten?").unwrap();
        let shown: Vec<_> = edit.turns[0].words.iter().map(ms).collect();
        assert_eq!(shown[3], ("ten?", 1_300, 1_800));
        assert_eq!(shown.len(), 4);
    }

    #[test]
    fn words_unchanged_or_only_respaced_is_no_edit() {
        assert_eq!(TranscriptEdit::words(meet_jon(), "Meet Jon at ten."), None);
        assert_eq!(
            TranscriptEdit::words(meet_jon(), "  Meet Jon\nat   ten. "),
            None
        );
        assert_eq!(TranscriptEdit::words(Vec::new(), "Hello"), None);
    }

    #[test]
    fn words_keep_each_turn_and_drop_one_left_empty() {
        let seen = vec![
            turn(1, vec![word("Good", 0, 300), word("morning", 300, 800)]),
            turn(2, vec![word("um", 1_500, 1_700)]),
            turn(3, vec![word("team", 2_400, 2_900)]),
        ];
        let edit = TranscriptEdit::words(seen.clone(), "Good morning team").unwrap();
        let ids: Vec<_> = edit.turns.iter().map(|t| t.id).collect();
        assert_eq!(ids, [TurnId(1), TurnId(3)], "turn 2 lost its only word");
        assert_eq!(edit.turns[0], seen[0], "an untouched turn is as it was");
        assert_eq!(edit.turns[1], seen[2]);
        // Every word deleted: no turns, the passage is gone, and its
        // stretch is still the one corrected.
        let gone = TranscriptEdit::words(seen, "").unwrap();
        assert!(gone.turns.is_empty());
        assert_eq!(
            gone.span().map(|s| (s.start, s.end)),
            Some((StreamTime::ZERO, StreamTime::from_millis(2_900)))
        );
    }

    #[test]
    fn speaker_moves_every_turn_and_undo_swaps_back() {
        let seen = meet_jon();
        let edit = TranscriptEdit::speaker(seen.clone(), SpeakerId(3)).unwrap();
        assert_eq!(edit.turns[0].speaker, Some(SpeakerId(3)));
        assert_eq!(edit.turns[0].words, seen[0].words);
        assert_eq!(TranscriptEdit::speaker(seen.clone(), SpeakerId(0)), None);
        let undo = edit.undo();
        assert_eq!(undo.seen, edit.turns);
        assert_eq!(undo.turns, seen);
        assert!(undo.undo);
        assert_eq!(undo.span(), edit.span());
    }
}
