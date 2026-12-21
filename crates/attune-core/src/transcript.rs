//! What a meeting's transcript is made of: words with timings, turns with
//! stable IDs, speakers, and the passages a transcript screen shows.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::time::StreamTime;

/// One meeting, durable across saves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MeetingId(pub uuid::Uuid);

impl MeetingId {
    pub fn new() -> Self {
        MeetingId(uuid::Uuid::new_v4())
    }
}

impl Default for MeetingId {
    fn default() -> Self {
        Self::new()
    }
}

/// A turn's identity within its meeting. The ledger hands them out in order
/// and keeps a turn's ID while its words are corrected or its speaker changes,
/// so notes, claims and outcomes that cite a turn stay attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TurnId(pub u64);

/// A passage's identity: the ID of its first turn. A passage is derived from
/// turns, so its ID is too; nothing keeps it in step by hand. It is the row
/// key the transcript list uses, so a row keeps its place, scroll anchor and
/// measured height while its text changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PassageId(pub TurnId);

impl fmt::Display for PassageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "p{}", self.0.0)
    }
}

/// A voice the speaker worker tells apart. Stable for the meeting: when the
/// worker later decides two IDs are one voice it says so with a
/// [`SpeakerRemap`] rather than renumbering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SpeakerId(pub u32);

impl SpeakerId {
    /// The person at this computer: on a call, the microphone track's one
    /// voice, as Hex labels it (`src/meeting/transcript.rs`,
    /// anomalyco/hex@e8cbeb9). Never a diarizer's ID.
    pub const YOU: SpeakerId = SpeakerId(u32::MAX);
}

impl fmt::Display for SpeakerId {
    /// "Speaker 1" for ID 0, a voice's label until it is named, and "You"
    /// for [`SpeakerId::YOU`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == SpeakerId::YOU {
            f.write_str("You")
        } else {
            write!(f, "Speaker {}", self.0 + 1)
        }
    }
}

/// Whether the recognizer may still change a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stability {
    /// Part of the recognizer's live hypothesis; the next update replaces it.
    Draft,
    /// Committed. Only a later final word over the same time replaces it.
    Final,
}

/// One recognized word and when it was said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub start: StreamTime,
    pub end: StreamTime,
    /// 0 to 1, as the recognizer reports it.
    #[serde(default = "full_confidence")]
    pub confidence: f32,
}

fn full_confidence() -> f32 {
    1.0
}

impl Word {
    pub fn new(text: impl Into<String>, start: StreamTime, end: StreamTime) -> Self {
        Word {
            text: text.into(),
            start,
            end,
            confidence: 1.0,
        }
    }

    /// Whether the two words share any time. Zero-length words overlap a word
    /// that contains their instant.
    pub fn overlaps(&self, other: &Word) -> bool {
        if self.start == self.end || other.start == other.end {
            return self.start <= other.end && other.start <= self.end;
        }
        self.start < other.end && other.start < self.end
    }
}

/// A word as the ledger holds it: its text and timing, and whether it is final.
#[derive(Clone, Debug, PartialEq)]
pub struct LedgerWord {
    pub word: Word,
    pub stability: Stability,
}

/// Consecutive words by one speaker without a long pause: the unit that
/// evidence cites. Its words are never empty and are sorted by start.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub id: TurnId,
    /// `None` until the speaker worker reports any speech. A word no segment
    /// overlaps takes the speaker of the nearest one.
    pub speaker: Option<SpeakerId>,
    pub words: Vec<LedgerWord>,
}

impl Turn {
    pub fn start(&self) -> StreamTime {
        self.words
            .first()
            .map_or(StreamTime::ZERO, |w| w.word.start)
    }

    pub fn end(&self) -> StreamTime {
        self.words
            .iter()
            .map(|w| w.word.end)
            .max()
            .unwrap_or(StreamTime::ZERO)
    }

    /// Final words, joined by spaces.
    pub fn final_text(&self) -> String {
        join(
            self.words
                .iter()
                .filter(|w| w.stability == Stability::Final),
        )
    }

    /// Draft words, joined by spaces.
    pub fn draft_text(&self) -> String {
        join(
            self.words
                .iter()
                .filter(|w| w.stability == Stability::Draft),
        )
    }
}

fn join<'a>(words: impl Iterator<Item = &'a LedgerWord>) -> String {
    let mut text = String::new();
    for word in words {
        append_word(&mut text, &word.word.text);
    }
    text
}

/// Whether `word` is punctuation that closes what comes before it, so
/// the transcript shows it with no space before ("Hello, world!").
pub(crate) fn closes(word: &str) -> bool {
    word.chars()
        .next()
        .is_some_and(|c| ".,!?;:%)]}\u{bb}".contains(c))
}

/// Appends `word` after a space, except punctuation that closes what comes
/// before it ([`closes`]).
fn append_word(text: &mut String, word: &str) {
    if !text.is_empty() && !closes(word) {
        text.push(' ');
    }
    text.push_str(word);
}

/// Speech by one voice over a stretch of stream time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerSegment {
    pub speaker: SpeakerId,
    pub start: StreamTime,
    pub end: StreamTime,
}

impl SpeakerSegment {
    /// How long this segment and `[start, end)` share.
    pub fn overlap(&self, start: StreamTime, end: StreamTime) -> Duration {
        let from = self.start.max(start);
        let to = self.end.min(end);
        to.since(from)
    }
}

/// The speaker worker's later finding that `from` is `into`'s voice. Every
/// word labelled `from`, before and after the remap, belongs to `into`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpeakerRemap {
    pub from: SpeakerId,
    pub into: SpeakerId,
}

/// Consecutive turns by one speaker shown as one row: the live transcript
/// starts a turn at every
/// pause over 0.6 s, so without grouping a sentence breaks into fragments.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Passage {
    pub id: PassageId,
    pub speaker: Option<SpeakerId>,
    pub start: StreamTime,
    pub end: StreamTime,
    pub turns: Vec<TurnId>,
    /// The passage's final words.
    pub final_text: String,
    /// Words the recognizer may still change, shown after the final ones.
    pub draft_text: String,
}

impl Passage {
    /// A longer pause by the same speaker starts a new passage.
    pub const MAXIMUM_PAUSE: Duration = Duration::from_secs(3);
    /// A passage longer than this starts a new one, so monologues stay readable.
    pub const MAXIMUM_LENGTH: Duration = Duration::from_secs(30);

    /// Everything the passage says, final words first.
    pub fn text(&self) -> String {
        let mut text = self.final_text.clone();
        if !self.draft_text.is_empty() {
            append_word(&mut text, &self.draft_text);
        }
        text
    }

    pub fn is_draft(&self) -> bool {
        !self.draft_text.is_empty()
    }
}

/// Groups turns, sorted by start, into passages.
pub fn group_passages(turns: &[Turn]) -> Vec<Passage> {
    let mut passages = Vec::new();
    for turn in turns {
        add_turn(&mut passages, turn);
    }
    passages
}

/// Adds the next turn to `passages`: to the last passage when it continues
/// it, else as a new one. Returns whether it started a new passage. The
/// ledger regroups only a meeting's tail with it.
pub(crate) fn add_turn(passages: &mut Vec<Passage>, turn: &Turn) -> bool {
    let (start, end) = (turn.start(), turn.end());
    let joins = passages.last().is_some_and(|last| {
        last.speaker == turn.speaker
            && start.since(last.end) <= Passage::MAXIMUM_PAUSE
            && end.since(last.start) <= Passage::MAXIMUM_LENGTH
    });
    let (final_text, draft_text) = (turn.final_text(), turn.draft_text());
    match passages.last_mut() {
        Some(last) if joins => {
            last.end = last.end.max(end);
            last.turns.push(turn.id);
            append(&mut last.final_text, &final_text);
            append(&mut last.draft_text, &draft_text);
            false
        }
        _ => {
            passages.push(Passage {
                id: PassageId(turn.id),
                speaker: turn.speaker,
                start,
                end,
                turns: vec![turn.id],
                final_text,
                draft_text,
            });
            true
        }
    }
}

fn append(text: &mut String, more: &str) {
    if more.is_empty() {
        return;
    }
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(more);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: u64, speaker: u32, start_ms: u64, end_ms: u64, text: &str) -> Turn {
        Turn {
            id: TurnId(id),
            speaker: Some(SpeakerId(speaker)),
            words: vec![LedgerWord {
                word: Word::new(
                    text,
                    StreamTime::from_millis(start_ms),
                    StreamTime::from_millis(end_ms),
                ),
                stability: Stability::Final,
            }],
        }
    }

    #[test]
    fn group_passages_joins_one_speakers_turns_across_short_pauses() {
        let passages = group_passages(&[
            turn(0, 0, 0, 1_000, "Good"),
            turn(1, 0, 2_000, 3_000, "morning"),
            turn(2, 1, 3_500, 4_000, "Hi"),
        ]);
        assert_eq!(passages.len(), 2);
        assert_eq!(passages[0].id, PassageId(TurnId(0)));
        assert_eq!(passages[0].text(), "Good morning");
        assert_eq!(passages[0].turns, vec![TurnId(0), TurnId(1)]);
        assert_eq!(passages[1].text(), "Hi");
    }

    #[test]
    fn group_passages_splits_after_a_long_pause_or_a_long_passage() {
        let passages = group_passages(&[
            turn(0, 0, 0, 1_000, "one"),
            turn(1, 0, 4_100, 5_000, "two"),
            turn(2, 0, 6_000, 34_200, "three"),
        ]);
        let texts: Vec<_> = passages.iter().map(Passage::text).collect();
        assert_eq!(texts, ["one", "two", "three"]);
    }

    #[test]
    fn passage_text_puts_draft_words_after_final_ones() {
        let mut t = turn(0, 0, 0, 500, "settled");
        t.words.push(LedgerWord {
            word: Word::new(
                "maybe",
                StreamTime::from_millis(600),
                StreamTime::from_millis(900),
            ),
            stability: Stability::Draft,
        });
        let passage = &group_passages(&[t])[0];
        assert_eq!(passage.final_text, "settled");
        assert_eq!(passage.draft_text, "maybe");
        assert_eq!(passage.text(), "settled maybe");
        assert!(passage.is_draft());
    }

    #[test]
    fn turn_text_puts_no_space_before_closing_punctuation() {
        let words = [("Hello", 0), (",", 200), ("world", 300), ("!", 600)];
        let t = Turn {
            id: TurnId(0),
            speaker: None,
            words: words
                .iter()
                .map(|(text, start_ms)| LedgerWord {
                    word: Word::new(
                        *text,
                        StreamTime::from_millis(*start_ms),
                        StreamTime::from_millis(start_ms + 100),
                    ),
                    stability: Stability::Final,
                })
                .collect(),
        };
        assert_eq!(t.final_text(), "Hello, world!");
    }

    #[test]
    fn speaker_ids_display_from_one() {
        assert_eq!(SpeakerId(0).to_string(), "Speaker 1");
    }
}
