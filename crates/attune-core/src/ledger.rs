//! The live transcript: engine decisions in, turns with stable IDs and the
//! passages a transcript shows out.
//!
//! Each change works out the first word it can
//! affect and re-assembles turns only from the turn before that word, then
//! regroups passages
//! only from the passage holding the first changed turn. Turns and passages
//! before them are left as they are, so an update costs about the same two
//! hours into a meeting as two minutes into it.

use std::collections::HashSet;
use std::time::Duration;

use crate::engine::{EngineEvent, SpeakerEvent, SpeechEvent};
use crate::speakers::SpeakerMap;
use crate::time::StreamTime;
use crate::transcript::{
    LedgerWord, Passage, SpeakerId, SpeakerRemap, SpeakerSegment, Stability, Turn, TurnId, Word,
    add_turn,
};

/// A pause longer than this starts a new turn.
pub const MAXIMUM_TURN_GAP: Duration = Duration::from_millis(600);

/// A draft word that ends no later than this after the latest final word
/// repeats audio already committed, and is dropped: only words ending more
/// than 20 ms after the last committed end are kept.
const COMMITTED_SLACK: Duration = Duration::from_millis(20);

/// A word as the ledger keeps it: what a turn shows, and the speaker it
/// first showed under.
#[derive(Clone, Debug, PartialEq)]
struct Heard {
    word: Word,
    stability: Stability,
    /// Set by the first rebuild that shows the word under a speaker. The
    /// word keeps that speaker, resolved through remaps, whatever later
    /// segments say, and so does a word that replaces it with the same
    /// text and times: a name never moves once shown. A history
    /// (the final pass deciding the speakers again) clears it.
    shown: Option<SpeakerId>,
}

impl Heard {
    fn new(word: Word, stability: Stability) -> Self {
        Heard {
            word,
            stability,
            shown: None,
        }
    }

    fn ledger_word(&self) -> LedgerWord {
        LedgerWord {
            word: self.word.clone(),
            stability: self.stability,
        }
    }
}

/// The speaker a removed word showed under, for a word that replaces it
/// with the same text and times.
fn shown_before(removed: &[Heard], word: &Word) -> Option<SpeakerId> {
    removed
        .iter()
        .find(|old| {
            old.word.start == word.start && old.word.end == word.end && old.word.text == word.text
        })
        .and_then(|old| old.shown)
}

/// What a ledger keeps between meetings and launches: its turns with their
/// IDs, every speaker segment and the accepted remaps. A meeting package
/// stores it; [`TranscriptLedger::load`] rebuilds the same ledger from it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LedgerState {
    pub turns: Vec<Turn>,
    /// Closed and open segments, sorted by start.
    pub segments: Vec<SpeakerSegment>,
    pub remaps: Vec<SpeakerRemap>,
}

/// How far the speaker engine has decided who spoke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decided {
    /// Up to this stream time: the latest end of a segment or history it
    /// sent. Nothing yet at first.
    Until(StreamTime),
    /// Everywhere: the engine has flushed, or the ledger was loaded.
    All,
}

impl Default for Decided {
    fn default() -> Self {
        Decided::Until(StreamTime::ZERO)
    }
}

/// One meeting's words, speaker segments, turns and passages.
#[derive(Clone, Debug, Default)]
pub struct TranscriptLedger {
    /// Sorted by start; words with equal starts in the order they arrived.
    words: Vec<Heard>,
    /// The longest word, which bounds searches by end time.
    longest_word: Duration,
    /// No draft word starts earlier; `None` when there are no drafts.
    drafts_from: Option<StreamTime>,
    /// Where the latest final word ends.
    committed_end: StreamTime,
    /// Closed and open segments, sorted by start, then speaker
    /// ([`by_start`]), so a tie between two voices goes the same way
    /// whatever order their segments arrived or closed in.
    segments: Vec<SpeakerSegment>,
    /// The open segments in `segments`, which the next update replaces.
    open: Vec<SpeakerSegment>,
    /// The longest segment, which bounds the speaker search.
    longest_segment: Duration,
    /// How far the speaker engine has decided. A word ending later has no
    /// speaker yet, so a label never shows before the engine reached it.
    decided: Decided,
    speakers: SpeakerMap,
    turns: Vec<Turn>,
    /// The index in `words` of each turn's first word.
    turn_first_words: Vec<usize>,
    passages: Vec<Passage>,
    /// The index in `turns` of each passage's first turn.
    passage_first_turns: Vec<usize>,
    next_turn: u64,
    /// No turn that starts before this changed in the last change.
    changed_from: StreamTime,
    /// Counts changes to the turns.
    revision: u64,
}

impl TranscriptLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// A ledger whose turn IDs come after `first`, so the turns of a
    /// meeting's two tracks never share an ID.
    pub fn numbering_after(first: TurnId) -> Self {
        TranscriptLedger {
            next_turn: first.0,
            ..Self::default()
        }
    }

    /// Where the last change to the turns began: every turn that starts
    /// earlier is as it was before it.
    pub fn changed_from(&self) -> StreamTime {
        self.changed_from
    }

    /// Applies one engine decision. Returns whether the turns changed.
    pub fn apply(&mut self, event: &EngineEvent) -> bool {
        let first = self.absorb(event);
        self.rebuild(first)
    }

    /// Applies many decisions and rebuilds once, for loading a recording.
    /// Same words as applying them one by one; a word's speaker comes from
    /// the segments at the end, since none showed in between to hold one.
    pub fn apply_all<'a>(&mut self, events: impl IntoIterator<Item = &'a EngineEvent>) -> bool {
        // Each event leaves the words before its first change as they were,
        // so the words before the earliest of them are unchanged throughout.
        let first = events
            .into_iter()
            .filter_map(|event| self.absorb(event))
            .min();
        self.rebuild(first)
    }

    /// Makes every draft word final: the audio has ended and nothing will
    /// replace them.
    pub fn finalize_drafts(&mut self) -> bool {
        // The speaker engine has flushed too: words it never reached take
        // the nearest speaker.
        let mut first = self.decide_all();
        let Some(from) = self.drafts_from.take() else {
            return self.rebuild(first);
        };
        let start = self.words.partition_point(|w| w.word.start < from);
        for (index, word) in self.words.iter_mut().enumerate().skip(start) {
            if word.stability == Stability::Draft {
                word.stability = Stability::Final;
                self.committed_end = self.committed_end.max(word.word.end);
                first = min_option(first, Some(index));
            }
        }
        self.rebuild(first)
    }

    /// The final pass: every word, draft or final, is replaced by `words`
    /// (all final), and the turns are assembled again with the speaker
    /// segments the ledger has. A rebuilt turn keeps the ID of the turn it
    /// continues, by the rule corrections follow, so what cites a live turn
    /// stays attached. Returns whether the turns changed.
    pub fn promote(&mut self, words: &[Word]) -> bool {
        let mut words: Vec<Word> = words.iter().filter_map(cleaned).collect();
        words.sort_by_key(|w| w.start);
        self.longest_word = words
            .iter()
            .map(|w| w.end.since(w.start))
            .max()
            .unwrap_or_default();
        self.committed_end = words
            .iter()
            .map(|w| w.end)
            .max()
            .unwrap_or(StreamTime::ZERO);
        self.drafts_from = None;
        self.decided = Decided::All;
        self.words = words.into_iter().map(final_word).collect();
        self.rebuild(Some(0))
    }

    /// What to save to rebuild this ledger later ([`load`](Self::load)).
    /// Drafts are saved as they are; a saved meeting has none after Stop.
    pub fn state(&self) -> LedgerState {
        LedgerState {
            turns: self.turns.clone(),
            segments: self.segments.clone(),
            remaps: self.speakers.remaps().collect(),
        }
    }

    /// Replaces everything with a saved state, as one change to the turns.
    /// Every saved segment counts as closed, and every word's speaker as
    /// decided: a saved meeting's engines have finished. Turns keep their
    /// saved IDs and new turns get IDs after the highest.
    pub fn load(&mut self, state: &LedgerState) {
        let revision = self.revision + 1;
        *self = TranscriptLedger::default();
        self.revision = revision;
        // A saved meeting's speakers are all decided.
        self.decided = Decided::All;
        for remap in &state.remaps {
            self.speakers.remap(*remap);
        }
        self.segments = state.segments.clone();
        self.segments.sort_by_key(by_start);
        self.longest_segment = self
            .segments
            .iter()
            .map(|s| s.end.since(s.start))
            .max()
            .unwrap_or_default();
        for turn in &state.turns {
            self.turn_first_words.push(self.words.len());
            // A saved word showed under its turn's speaker.
            self.words.extend(turn.words.iter().map(|w| Heard {
                shown: turn.speaker,
                ..Heard::new(w.word.clone(), w.stability)
            }));
        }
        for word in &self.words {
            self.longest_word = self.longest_word.max(word.word.end.since(word.word.start));
            match word.stability {
                Stability::Final => self.committed_end = self.committed_end.max(word.word.end),
                Stability::Draft => {
                    let start = word.word.start;
                    self.drafts_from = Some(self.drafts_from.map_or(start, |d| d.min(start)));
                }
            }
        }
        self.next_turn = state.turns.iter().map(|t| t.id.0).max().unwrap_or(0);
        self.turns = state.turns.clone();
        self.regroup(0);
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// The turns grouped into passages (`group_passages` of the turns).
    pub fn passages(&self) -> &[Passage] {
        &self.passages
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn speakers(&self) -> &SpeakerMap {
        &self.speakers
    }

    /// The voices the speaker engine hears at its latest decision (its open
    /// segments), each with where its speech began, through the remaps.
    pub fn hearing(&self) -> impl Iterator<Item = (SpeakerId, StreamTime)> + '_ {
        self.open
            .iter()
            .map(|segment| (self.speakers.resolve(segment.speaker), segment.start))
    }

    /// Takes in one decision. Returns the index of the first word whose turn
    /// may have changed: every word before it, and its speaker, is as it
    /// was. `None` when no turn can have changed.
    fn absorb(&mut self, event: &EngineEvent) -> Option<usize> {
        match event {
            EngineEvent::Speech(SpeechEvent::Partial(words)) => self.partial(words),
            EngineEvent::Speech(SpeechEvent::Final(words)) => self.commit(words, Vec::new()),
            EngineEvent::Speech(SpeechEvent::Replace { from, to, words }) => {
                let (first, removed) = self.remove_between(*from, *to);
                min_option(first, self.commit(words, removed))
            }
            EngineEvent::Speaker(event) => {
                let reached = self.reach(event);
                let changed = match event {
                    SpeakerEvent::Segments { closed, open } => self.add_segments(closed, open),
                    SpeakerEvent::Remap(remap) => self.remap(*remap),
                    SpeakerEvent::History { segments, until } => {
                        self.replace_history(segments, *until)
                    }
                };
                min_option(changed, reached)
            }
        }
    }

    /// Moves the speaker engine's reach to the end of what `event` decided.
    /// Returns the first word that now has a speaker and had none.
    fn reach(&mut self, event: &SpeakerEvent) -> Option<usize> {
        let Decided::Until(until) = self.decided else {
            return None;
        };
        let reached = match event {
            SpeakerEvent::Segments { closed, open } => {
                closed.iter().chain(open).map(|s| s.end).max()?
            }
            SpeakerEvent::Remap(_) => return None,
            SpeakerEvent::History { until, .. } => *until,
        };
        if reached <= until {
            return None;
        }
        self.decided = Decided::Until(reached);
        let first = self.first_word_ending_after(until);
        (first < self.words.len()).then_some(first)
    }

    /// Every speaker is decided from now on. Returns the first word that
    /// had none for want of one.
    fn decide_all(&mut self) -> Option<usize> {
        let Decided::Until(until) = std::mem::replace(&mut self.decided, Decided::All) else {
            return None;
        };
        let first = self.first_word_ending_after(until);
        (first < self.words.len()).then_some(first)
    }

    /// Replaces every draft word with `words`, less those that repeat
    /// committed audio.
    fn partial(&mut self, words: &[Word]) -> Option<usize> {
        let (removed, old_drafts) = self.remove_drafts();
        let committed = self.committed_end + COMMITTED_SLACK;
        let mut drafts: Vec<Heard> = words
            .iter()
            .filter_map(cleaned)
            .filter(|word| word.end > committed)
            .map(|word| Heard {
                shown: shown_before(&old_drafts, &word),
                ..Heard::new(word, Stability::Draft)
            })
            .collect();
        drafts.sort_by_key(|w| w.word.start);
        self.drafts_from = drafts.first().map(|w| w.word.start);
        let mut inserted = None;
        for draft in drafts {
            self.longest_word = self
                .longest_word
                .max(draft.word.end.since(draft.word.start));
            let at = self
                .words
                .partition_point(|w| w.word.start <= draft.word.start);
            inserted = Some(inserted.map_or(at, |first: usize| first.min(at)));
            self.words.insert(at, draft);
        }
        min_option(removed, inserted)
    }

    /// Removes the draft words. Returns the index the first one had, and
    /// the drafts.
    fn remove_drafts(&mut self) -> (Option<usize>, Vec<Heard>) {
        let Some(from) = self.drafts_from.take() else {
            return (None, Vec::new());
        };
        let start = self.words.partition_point(|w| w.word.start < from);
        let Some(offset) = self.words[start..]
            .iter()
            .position(|w| w.stability == Stability::Draft)
        else {
            return (None, Vec::new());
        };
        let tail = self.words.split_off(start + offset);
        let (finals, drafts) = tail
            .into_iter()
            .partition(|w| w.stability == Stability::Final);
        self.words.extend::<Vec<Heard>>(finals);
        (Some(start + offset), drafts)
    }

    /// Removes every word, draft or final, whose middle lies from `from`
    /// until `to` (`SpeechEvent::Replace`). Returns the index the first one
    /// had, and the words removed.
    fn remove_between(&mut self, from: StreamTime, to: StreamTime) -> (Option<usize>, Vec<Heard>) {
        let inside = |w: &Heard| {
            let middle = w.word.start + w.word.end.since(w.word.start) / 2;
            from <= middle && middle < to
        };
        // A word whose middle is in the range starts at most one word's
        // length before it.
        let lower = self
            .words
            .partition_point(|w| w.word.start < from - self.longest_word);
        let upper = self.words.partition_point(|w| w.word.start < to);
        let Some(offset) = self.words[lower..upper].iter().position(inside) else {
            return (None, Vec::new());
        };
        let first = lower + offset;
        let (removed, kept): (Vec<Heard>, Vec<Heard>) =
            self.words.drain(first..upper).partition(inside);
        self.words.splice(first..first, kept);
        (Some(first), removed)
    }

    /// Adds final words; each replaces every word, draft or final, whose
    /// time it overlaps (`SpeechEvent::Final`). `removed` are words a
    /// replace took out first; an added word with the same text and times
    /// as one it replaces keeps the speaker that one showed under.
    fn commit(&mut self, words: &[Word], mut removed: Vec<Heard>) -> Option<usize> {
        let mut added: Vec<Word> = words.iter().filter_map(cleaned).collect();
        added.sort_by_key(|w| w.start);
        let first_start = added.first()?.start;
        let last_end = added.iter().map(|w| w.end).max()?;
        let longest_added = added
            .iter()
            .map(|w| w.end.since(w.start))
            .max()
            .unwrap_or_default();

        // Only words starting in this range can overlap an added word.
        let lower = self
            .words
            .partition_point(|w| w.word.start < first_start - self.longest_word);
        let upper = self.words.partition_point(|w| w.word.start <= last_end);
        let overlaps_added = |old: &Word| {
            let candidates = added.partition_point(|new| new.start <= old.end);
            added[..candidates]
                .iter()
                .rev()
                .take_while(|new| new.start + longest_added >= old.start)
                .any(|new| new.overlaps(old))
        };

        removed.extend(
            self.words[lower..upper]
                .iter()
                .filter(|old| old.shown.is_some() && overlaps_added(&old.word))
                .cloned(),
        );
        let replacing = |new: &Word| Heard {
            shown: shown_before(&removed, new),
            ..final_word(new.clone())
        };

        let mut merged = Vec::with_capacity(upper - lower + added.len());
        let mut first = None;
        let mut new_words = added.iter().peekable();
        for old in &self.words[lower..upper] {
            while let Some(new) = new_words.next_if(|new| new.start < old.word.start) {
                first.get_or_insert(lower + merged.len());
                merged.push(replacing(new));
            }
            if overlaps_added(&old.word) {
                first.get_or_insert(lower + merged.len());
            } else {
                merged.push(old.clone());
            }
        }
        for new in new_words {
            first.get_or_insert(lower + merged.len());
            merged.push(replacing(new));
        }
        self.words.splice(lower..upper, merged);
        self.longest_word = self.longest_word.max(longest_added);
        self.committed_end = self.committed_end.max(last_end);
        first
    }

    /// Adds closed segments and replaces the open ones.
    fn add_segments(
        &mut self,
        closed: &[SpeakerSegment],
        open: &[SpeakerSegment],
    ) -> Option<usize> {
        if closed.is_empty() && self.open == open {
            return None;
        }
        let removed = std::mem::replace(&mut self.open, open.to_vec());
        for segment in &removed {
            let from = self.segments.partition_point(|s| s.start < segment.start);
            if let Some(offset) = self.segments[from..]
                .iter()
                .take_while(|s| s.start == segment.start)
                .position(|s| s == segment)
            {
                self.segments.remove(from + offset);
            }
        }
        let mut added: Vec<SpeakerSegment> = closed.iter().chain(open).copied().collect();
        added.sort_by_key(by_start);
        let start = added.iter().chain(&removed).map(|s| s.start).min()?;
        // A word that ends before both the changed segments and the end of
        // an earlier segment keeps its speaker: that segment overlaps it or
        // is nearer to it than any changed one.
        let earlier_end = self.latest_end_before(start);
        for segment in added {
            self.longest_segment = self.longest_segment.max(segment.end.since(segment.start));
            let at = self
                .segments
                .partition_point(|s| by_start(s) <= by_start(&segment));
            self.segments.insert(at, segment);
        }
        let first = match earlier_end {
            Some(end) => self.first_word_ending_after(end.min(start)),
            None => 0,
        };
        (first < self.words.len()).then_some(first)
    }

    /// Replaces every segment before `until` with `history`; a segment
    /// crossing `until` keeps its part after it. Open segments keep only
    /// their part after `until`,
    /// and the next update still replaces them.
    fn replace_history(&mut self, history: &[SpeakerSegment], until: StreamTime) -> Option<usize> {
        let after = |segment: &SpeakerSegment| {
            (segment.end > until).then(|| SpeakerSegment {
                start: segment.start.max(until),
                ..*segment
            })
        };
        let mut replaced: Vec<SpeakerSegment> = history
            .iter()
            .filter_map(|segment| {
                let end = segment.end.min(until);
                (end > segment.start).then_some(SpeakerSegment { end, ..*segment })
            })
            .collect();
        // The kept segments all start at `until` or later, and the replaced
        // ones end by then; those cut at `until` all start there.
        replaced.extend(self.segments.iter().filter_map(after));
        replaced.sort_by_key(by_start);
        self.open = self.open.iter().filter_map(after).collect();
        let previous = std::mem::replace(&mut self.segments, replaced);
        self.longest_segment = self
            .segments
            .iter()
            .map(|s| s.end.since(s.start))
            .max()
            .unwrap_or_default();

        // Most of the history is often as it was; words before its first
        // change keep their speaker, as in `add_segments`.
        let unchanged = previous
            .iter()
            .zip(&self.segments)
            .take_while(|(old, new)| old == new)
            .count();
        if unchanged == previous.len() && unchanged == self.segments.len() {
            return None;
        }
        let start = [previous.get(unchanged), self.segments.get(unchanged)]
            .into_iter()
            .flatten()
            .map(|s| s.start)
            .min()?;
        let first = match self.segments[..unchanged].iter().map(|s| s.end).max() {
            Some(end) => self.first_word_ending_after(end.min(start)),
            None => 0,
        };
        // The history decides these words' speakers again.
        let decided = self.words.partition_point(|w| w.word.start < until);
        for word in self.words.get_mut(first..decided).into_iter().flatten() {
            word.shown = None;
        }
        (first < self.words.len()).then_some(first)
    }

    /// The latest end of a segment starting before `time`.
    fn latest_end_before(&self, time: StreamTime) -> Option<StreamTime> {
        let before = self.segments.partition_point(|s| s.start < time);
        let mut latest: Option<StreamTime> = None;
        for segment in self.segments[..before].iter().rev() {
            // No segment is longer than the longest, so none further back
            // can end later.
            if latest.is_some_and(|latest| segment.start + self.longest_segment < latest) {
                break;
            }
            latest = latest.max(Some(segment.end));
        }
        latest
    }

    /// The index of the first word, by start, that ends after `time`.
    fn first_word_ending_after(&self, time: StreamTime) -> usize {
        let from = self
            .words
            .partition_point(|w| w.word.start < time - self.longest_word);
        self.words[from..]
            .iter()
            .position(|w| w.word.end > time)
            .map_or(self.words.len(), |offset| from + offset)
    }

    /// Records that two IDs are one voice; the turns of the voice that
    /// moved are rebuilt, from its first one.
    fn remap(&mut self, remap: SpeakerRemap) -> Option<usize> {
        let moved = self.speakers.resolve(remap.from);
        if moved == self.speakers.resolve(remap.into) {
            return None;
        }
        self.speakers.remap(remap);
        // Every turn's speaker is resolved through the map as it was when
        // the turn was built, and each remap rebuilds the turns it moves, so
        // the turns that change are exactly those labelled `moved`.
        let turn = self.turns.iter().position(|t| t.speaker == Some(moved))?;
        Some(self.turn_first_words[turn])
    }

    /// The speaker whose segment overlaps the word most, else the nearest
    /// one, through remaps; `None` without segments. Ties go to the segment
    /// earlier in the segments' order (start, then speaker), as a full scan
    /// would resolve them. Only
    /// segments starting within the longest segment's length before the
    /// word can overlap it, so a binary search finds them.
    fn speaker_of(&self, word: &Word) -> Option<SpeakerId> {
        let mut best: Option<(Duration, SpeakerId)> = None;
        for (overlap, segment) in self.overlapping(word) {
            if best.is_none_or(|(most, _)| overlap > most) {
                best = Some((overlap, segment.speaker));
            }
        }
        let speaker = match best {
            Some((_, speaker)) => speaker,
            None => self.nearest_segment(word)?.speaker,
        };
        Some(self.speakers.resolve(speaker))
    }

    /// The segments that overlap the word, in start order, with how much.
    fn overlapping<'a>(
        &'a self,
        word: &'a Word,
    ) -> impl Iterator<Item = (Duration, &'a SpeakerSegment)> + 'a {
        let from = self
            .segments
            .partition_point(|s| s.start < word.start - self.longest_segment);
        let to = self.segments.partition_point(|s| s.start < word.end);
        self.segments[from..to.max(from)]
            .iter()
            .map(|segment| (segment.overlap(word.start, word.end), segment))
            .filter(|(overlap, _)| !overlap.is_zero())
    }

    /// Whether the speaker changes inside the word: segments of two
    /// speakers overlap it.
    fn crosses_speakers(&self, word: &Word) -> bool {
        let mut speakers = self
            .overlapping(word)
            .map(|(_, segment)| self.speakers.resolve(segment.speaker));
        let first = speakers.next();
        speakers.any(|speaker| Some(speaker) != first)
    }

    /// The segment nearest the word's middle; ties to the earlier in order.
    fn nearest_segment(&self, word: &Word) -> Option<&SpeakerSegment> {
        let middle = StreamTime::from_micros((word.start.as_micros() + word.end.as_micros()) / 2);
        let after = self.segments.partition_point(|s| s.start <= middle);
        let mut best: Option<(Duration, usize)> = None;
        for (index, segment) in self.segments[..after].iter().enumerate().rev() {
            if let Some((distance, _)) = best
                && segment.start + self.longest_segment + distance < middle
            {
                break;
            }
            let distance = middle.since(segment.end);
            if best.is_none_or(|(nearest, _)| distance <= nearest) {
                best = Some((distance, index));
            }
        }
        if let Some(next) = self.segments.get(after) {
            let distance = next.start.since(middle);
            if best.is_none_or(|(nearest, _)| distance < nearest) {
                best = Some((distance, after));
            }
        }
        best.map(|(_, index)| &self.segments[index])
    }

    /// Re-assembles turns from the last turn that starts before word
    /// `first`. Assembly
    /// folds words left to right, so turns made only of earlier words come
    /// out the same and keep their IDs. Returns whether the turns changed.
    fn rebuild(&mut self, first: Option<usize>) -> bool {
        let Some(first) = first else {
            return false;
        };
        // Restart at the last turn whose first word is unchanged, so it
        // still starts a turn; without one, start over.
        let unchanged = self.turn_first_words.partition_point(|&w| w < first);
        let kept = unchanged.saturating_sub(1);
        let from_word = if unchanged > 0 {
            self.turn_first_words[kept]
        } else {
            0
        };
        let (mut rebuilt, first_words, pending) = self.assemble(from_word);
        self.assign_ids(&mut rebuilt, kept, pending);
        // Every word now shown under a speaker keeps it.
        for (turn, &first) in rebuilt.iter().zip(&first_words) {
            if let Some(speaker) = turn.speaker {
                for word in &mut self.words[first..first + turn.words.len()] {
                    word.shown.get_or_insert(speaker);
                }
            }
        }

        let previous = &self.turns[kept..];
        let same = rebuilt
            .iter()
            .zip(previous)
            .take_while(|(new, old)| new == old)
            .count();
        if same == rebuilt.len() && same == previous.len() {
            return false;
        }
        self.changed_from = [previous.get(same), rebuilt.get(same)]
            .into_iter()
            .flatten()
            .map(Turn::start)
            .min()
            .unwrap_or_default();
        self.turns.truncate(kept);
        self.turns.extend(rebuilt);
        self.turn_first_words.truncate(kept);
        self.turn_first_words.extend(first_words);
        self.regroup(kept + same);
        self.revision += 1;
        true
    }

    /// The index of the first word whose speaker is not decided: the first,
    /// by start, that ends after the speaker engine's reach, or an earlier
    /// draft word that the speaker changes inside. It and every later word
    /// wait in the pending turn.
    ///
    /// Such a draft word goes to the speaker who covers most of it, and the
    /// recognizer's final word for the same sound often starts or ends
    /// elsewhere, which can hand it to the other speaker: a label that
    /// jumps. So it waits for its final word, which keeps its times.
    fn pending_from(&self) -> usize {
        let undecided = match self.decided {
            Decided::Until(until) => self.first_word_ending_after(until),
            Decided::All => return self.words.len(),
        };
        let Some(drafts_from) = self.drafts_from else {
            return undecided;
        };
        let start = self
            .words
            .partition_point(|w| w.word.start < drafts_from)
            .min(undecided);
        self.words[start..undecided]
            .iter()
            .position(|w| {
                w.stability == Stability::Draft
                    && w.shown.is_none()
                    && self.crosses_speakers(&w.word)
            })
            .map_or(undecided, |offset| start + offset)
    }

    /// Folds the words from `from` into turns: a turn is one speaker with no
    /// pause over [`MAXIMUM_TURN_GAP`]. Words whose speaker is not decided
    /// yet ([`pending_from`](Self::pending_from)) form one last turn without
    /// a speaker, so no label shows on them before the speaker engine has
    /// reached them. Returns the turns, with placeholder IDs, the index of
    /// each one's first word, and whether the last is that pending turn.
    fn assemble(&self, from: usize) -> (Vec<Turn>, Vec<usize>, bool) {
        let mut turns: Vec<Turn> = Vec::new();
        let mut first_words = Vec::new();
        let mut end = StreamTime::ZERO;
        let pending = self.pending_from().max(from);
        for (index, word) in self.words[..pending].iter().enumerate().skip(from) {
            let speaker = match word.shown {
                Some(shown) => Some(self.speakers.resolve(shown)),
                None => self.speaker_of(&word.word),
            };
            match turns.last_mut() {
                Some(turn)
                    if turn.speaker == speaker
                        && word.word.start.since(end) <= MAXIMUM_TURN_GAP =>
                {
                    turn.words.push(word.ledger_word());
                    end = end.max(word.word.end);
                }
                _ => {
                    turns.push(Turn {
                        id: TurnId(0),
                        speaker,
                        words: vec![word.ledger_word()],
                    });
                    first_words.push(index);
                    end = word.word.end;
                }
            }
        }
        let has_pending = pending < self.words.len();
        if has_pending {
            turns.push(Turn {
                id: TurnId(0),
                speaker: None,
                words: self.words[pending..]
                    .iter()
                    .map(Heard::ledger_word)
                    .collect(),
            });
            first_words.push(pending);
        }
        (turns, first_words, has_pending)
    }

    /// Gives each rebuilt turn the ID of the turn from `kept` on that it
    /// continues: the one by the same speaker
    /// it overlaps most, else one with exactly its span, else a new ID. A
    /// turn whose words were corrected or whose speaker changed keeps its ID.
    /// A turn without a speaker counts as the same speaker as any, so the
    /// first speaker segments don't renumber the rows.
    ///
    /// The pending turn (the last, when `pending`) takes the next unused ID
    /// without using it up, and no rebuilt turn continues the previous
    /// pending one. So words waiting for their speaker cost no ID, the
    /// numbering does not depend on how often the engines report, and a new
    /// speaker's first turn keeps the ID its row had while pending.
    fn assign_ids(&mut self, rebuilt: &mut [Turn], kept: usize, pending: bool) {
        let (rebuilt, pending_turn) = match rebuilt.split_last_mut() {
            Some((last, decided)) if pending => (decided, Some(last)),
            _ => (rebuilt, None),
        };
        let previous = &self.turns[kept..];
        let spans: Vec<(StreamTime, StreamTime)> =
            previous.iter().map(|t| (t.start(), t.end())).collect();
        // Only turns starting within the longest previous turn before this
        // one can overlap it; both lists are sorted by start.
        let longest = spans
            .iter()
            .map(|(start, end)| end.since(*start))
            .max()
            .unwrap_or_default();
        let mut claimed: HashSet<TurnId> = HashSet::new();
        // IDs above this are the previous pending turn's.
        let assigned = self.next_turn;
        for turn in rebuilt {
            let (start, end) = (turn.start(), turn.end());
            let lower = spans.partition_point(|(s, _)| *s < start - longest);
            let upper = spans.partition_point(|(s, _)| *s <= end).max(lower);
            let mut same_span = None;
            let mut best: Option<(Duration, TurnId)> = None;
            for (old, (old_start, old_end)) in
                previous[lower..upper].iter().zip(&spans[lower..upper])
            {
                if claimed.contains(&old.id) || old.id.0 > assigned {
                    continue;
                }
                if (*old_start, *old_end) == (start, end) && same_span.is_none() {
                    same_span = Some(old.id);
                }
                let shared = end.min(*old_end).since(start.max(*old_start));
                // A turn heard before any speaker was reported had none; its
                // first speaker is not a change of speaker.
                let same_speaker = old
                    .speaker
                    .is_none_or(|s| Some(self.speakers.resolve(s)) == turn.speaker);
                if same_speaker && !shared.is_zero() && best.is_none_or(|(most, _)| shared > most) {
                    best = Some((shared, old.id));
                }
            }
            turn.id = match best.map(|(_, id)| id).or(same_span) {
                Some(id) => id,
                None => {
                    self.next_turn += 1;
                    TurnId(self.next_turn)
                }
            };
            claimed.insert(turn.id);
        }
        if let Some(turn) = pending_turn {
            turn.id = TurnId(self.next_turn + 1);
        }
    }

    /// Regroups passages from the one holding turn `first`; the passages
    /// before it are made only of earlier turns and stay as they are.
    fn regroup(&mut self, first: usize) {
        let started = self.passage_first_turns.partition_point(|&t| t < first);
        let kept = started.saturating_sub(1);
        let from_turn = if started > 0 {
            self.passage_first_turns[kept]
        } else {
            0
        };
        self.passages.truncate(kept);
        self.passage_first_turns.truncate(kept);
        for (index, turn) in self.turns.iter().enumerate().skip(from_turn) {
            if add_turn(&mut self.passages, turn) {
                self.passage_first_turns.push(index);
            }
        }
    }
}

/// The word with surrounding whitespace trimmed, or `None` if nothing is
/// left.
fn cleaned(word: &Word) -> Option<Word> {
    let text = word.text.trim();
    if text.is_empty() {
        return None;
    }
    let mut word = word.clone();
    if text.len() != word.text.len() {
        word.text = text.to_string();
    }
    Some(word)
}

fn final_word(word: Word) -> Heard {
    Heard::new(word, Stability::Final)
}

/// The segments' order: by start, then speaker.
fn by_start(segment: &SpeakerSegment) -> (StreamTime, SpeakerId) {
    (segment.start, segment.speaker)
}

fn min_option(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Where the last word ends; zero for an empty transcript.
pub fn transcript_end(turns: &[Turn]) -> StreamTime {
    turns
        .iter()
        .map(Turn::end)
        .max()
        .unwrap_or(StreamTime::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::group_passages;

    fn word(text: &str, start_ms: u64, end_ms: u64) -> Word {
        Word::new(
            text,
            StreamTime::from_millis(start_ms),
            StreamTime::from_millis(end_ms),
        )
    }

    fn final_(words: Vec<Word>) -> EngineEvent {
        EngineEvent::Speech(SpeechEvent::Final(words))
    }

    fn partial(words: Vec<Word>) -> EngineEvent {
        EngineEvent::Speech(SpeechEvent::Partial(words))
    }

    fn segment(speaker: u32, start_ms: u64, end_ms: u64) -> SpeakerSegment {
        SpeakerSegment {
            speaker: SpeakerId(speaker),
            start: StreamTime::from_millis(start_ms),
            end: StreamTime::from_millis(end_ms),
        }
    }

    fn segments(closed: Vec<SpeakerSegment>) -> EngineEvent {
        EngineEvent::Speaker(SpeakerEvent::Segments {
            closed,
            open: vec![],
        })
    }

    fn texts(ledger: &TranscriptLedger) -> Vec<String> {
        ledger.passages().iter().map(Passage::text).collect()
    }

    #[test]
    fn ledger_corrected_final_keeps_the_turn_and_shows_the_new_word() {
        // The plan's regression: a correction of the same length must show.
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![word("ALPHA", 0, 500)]));
        let id = ledger.turns()[0].id;
        assert!(ledger.apply(&final_(vec![word("BRAVO", 0, 500)])));
        assert_eq!(texts(&ledger), ["BRAVO"]);
        assert_eq!(ledger.turns()[0].id, id, "the turn keeps its ID");
    }

    #[test]
    fn ledger_partial_replaces_the_previous_partial_whole() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![word("Hello", 0, 400)]));
        ledger.apply(&partial(vec![word("wor", 500, 700)]));
        ledger.apply(&partial(vec![
            word("world", 500, 800),
            word("again", 850, 1_000),
        ]));
        let passage = &ledger.passages()[0];
        assert_eq!(passage.final_text, "Hello");
        assert_eq!(passage.draft_text, "world again");
    }

    #[test]
    fn ledger_final_replaces_the_drafts_it_covers() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&partial(vec![
            word("wurld", 0, 400),
            word("tail", 500, 700),
        ]));
        ledger.apply(&final_(vec![word("world", 0, 450)]));
        let passage = &ledger.passages()[0];
        assert_eq!(passage.final_text, "world");
        assert_eq!(passage.draft_text, "tail", "drafts it does not cover stay");
    }

    #[test]
    fn ledger_splits_turns_at_long_pauses_and_speaker_changes() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&segments(vec![
            segment(0, 0, 2_000),
            segment(1, 2_000, 4_000),
        ]));
        ledger.apply(&final_(vec![
            word("one", 0, 300),
            word("two", 1_000, 1_300),
            word("three", 2_100, 2_400),
        ]));
        let turns = ledger.turns();
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].speaker, Some(SpeakerId(0)));
        assert_eq!(turns[2].speaker, Some(SpeakerId(1)));
        assert_eq!(
            texts(&ledger),
            ["one two", "three"],
            "same-speaker turns share a passage"
        );
    }

    fn history(segments: Vec<SpeakerSegment>, until_ms: u64) -> EngineEvent {
        EngineEvent::Speaker(SpeakerEvent::History {
            segments,
            until: StreamTime::from_millis(until_ms),
        })
    }

    /// A word every half second from 0.1 s, each 0.3 s long.
    fn words_until(end_ms: u64) -> EngineEvent {
        final_(
            (100..end_ms)
                .step_by(500)
                .map(|start| word("w", start, start + 300))
                .collect(),
        )
    }

    fn turn_shape(ledger: &TranscriptLedger) -> Vec<(u32, usize)> {
        ledger
            .turns()
            .iter()
            .map(|t| (t.speaker.map_or(u32::MAX, |s| s.0), t.words.len()))
            .collect()
    }

    #[test]
    fn ledger_history_relabels_only_words_before_its_end() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&words_until(20_000));
        ledger.apply(&segments(vec![
            segment(0, 0, 12_000),
            segment(1, 12_000, 20_000),
        ]));
        ledger.apply(&history(
            vec![segment(0, 0, 5_000), segment(2, 5_000, 30_000)],
            10_000,
        ));
        assert_eq!(
            turn_shape(&ledger),
            [(0, 10), (2, 10), (0, 4), (1, 16)],
            "the old segment keeps its part after the history's end"
        );
        let (full, _, _) = ledger.assemble(0);
        assert_eq!(content(ledger.turns()), content(&full));
    }

    #[test]
    fn ledger_history_keeps_the_id_of_a_turn_whose_speaker_changes() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&words_until(10_000));
        ledger.apply(&segments(vec![
            segment(0, 0, 5_000),
            segment(1, 5_000, 10_000),
        ]));
        let before: Vec<TurnId> = ledger.turns().iter().map(|t| t.id).collect();
        ledger.apply(&history(
            vec![segment(2, 0, 5_000), segment(1, 5_000, 10_000)],
            10_000,
        ));
        let speakers: Vec<_> = ledger.turns().iter().map(|t| t.speaker).collect();
        assert_eq!(speakers, [Some(SpeakerId(2)), Some(SpeakerId(1))]);
        let after: Vec<TurnId> = ledger.turns().iter().map(|t| t.id).collect();
        assert_eq!(after, before);
    }

    #[test]
    fn ledger_history_trims_open_segments_and_the_next_update_replaces_them() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&words_until(8_000));
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![segment(0, 0, 4_000)],
            open: vec![segment(1, 4_000, 8_000)],
        }));
        ledger.apply(&history(vec![segment(3, 0, 6_000)], 6_000));
        assert_eq!(turn_shape(&ledger), [(3, 12), (1, 4)]);
        // The open segment's remaining part is still open: the next update
        // replaces it rather than adding to it.
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![],
            open: vec![segment(0, 6_000, 8_000)],
        }));
        assert_eq!(
            turn_shape(&ledger),
            [(3, 12), (1, 4)],
            "shown words keep their speaker"
        );
        assert_eq!(ledger.state().segments.len(), 2, "{:?}", ledger.state());
    }

    #[test]
    fn ledger_history_that_changes_nothing_keeps_the_revision() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&words_until(4_000));
        ledger.apply(&segments(vec![segment(0, 0, 4_000)]));
        let revision = ledger.revision();
        assert!(!ledger.apply(&history(vec![segment(0, 0, 4_000)], 4_000)));
        assert_eq!(ledger.revision(), revision);
    }

    #[test]
    fn ledger_remap_moves_words_and_keeps_turn_ids() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&segments(vec![
            segment(0, 0, 1_000),
            segment(1, 1_000, 2_000),
        ]));
        ledger.apply(&final_(vec![
            word("first", 0, 500),
            word("second", 1_100, 1_500),
        ]));
        let second = ledger.turns()[1].id;
        assert_eq!(ledger.passages().len(), 2);
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Remap(SpeakerRemap {
            from: SpeakerId(1),
            into: SpeakerId(0),
        })));
        assert_eq!(ledger.turns()[0].speaker, Some(SpeakerId(0)));
        assert_eq!(texts(&ledger), ["first second"], "one voice, one passage");
        assert_ne!(
            ledger.turns()[0].id,
            second,
            "the merged turn keeps the earlier ID"
        );
    }

    /// The words and their speakers, as the window labels them.
    fn labelled(ledger: &TranscriptLedger) -> Vec<(String, Option<u32>)> {
        ledger
            .turns()
            .iter()
            .flat_map(|t| {
                t.words
                    .iter()
                    .map(move |w| (w.word.text.clone(), t.speaker.map(|s| s.0)))
            })
            .collect()
    }

    #[test]
    fn ledger_draft_word_across_a_speaker_change_waits_for_its_final_word() {
        // From the quality check's room-4 meeting: the draft "I" crosses a
        // change from speaker 2 to 1 and is mostly 1's; its final word ends
        // earlier and is mostly 2's. Shown at once, its label would jump.
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![word("what", 700, 860)]));
        ledger.apply(&partial(vec![word("I", 860, 1180)]));
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![segment(2, 0, 1000)],
            open: vec![segment(1, 1000, 1480)],
        }));
        let what = || ("what".to_string(), Some(2));
        let i = |speaker| ("I".to_string(), speaker);
        assert_eq!(labelled(&ledger), [what(), i(None)], "the draft waits");
        ledger.apply(&final_(vec![word("I", 860, 1020)]));
        assert_eq!(labelled(&ledger), [what(), i(Some(2))]);
    }

    #[test]
    fn ledger_draft_word_of_one_speaker_shows_its_label_at_once() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&partial(vec![word("I", 860, 980)]));
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![segment(2, 0, 1000)],
            open: vec![segment(1, 1000, 1480)],
        }));
        assert_eq!(labelled(&ledger), [("I".to_string(), Some(2))]);
    }

    #[test]
    fn ledger_open_segments_are_replaced_by_the_next_update() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![word("hi", 0, 300)]));
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![],
            open: vec![segment(2, 0, 300)],
        }));
        assert_eq!(labelled(&ledger), [("hi".to_string(), Some(2))]);
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![segment(1, 0, 300)],
            open: vec![],
        }));
        assert_eq!(ledger.state().segments, [segment(1, 0, 300)]);
        assert_eq!(
            labelled(&ledger),
            [("hi".to_string(), Some(2))],
            "the shown word keeps its speaker"
        );
        ledger.apply(&final_(vec![word("hey", 0, 300)]));
        assert_eq!(
            labelled(&ledger),
            [("hey".to_string(), Some(1))],
            "a new word over the same time takes the segment that replaced the open one"
        );
    }

    /// Plays `events` one at a time. Returns every change of a shown
    /// word's speaker, against the speaker it last showed under, while the
    /// word kept its text and times; a word that lost its name and got
    /// another counts.
    fn moved_words(ledger: &mut TranscriptLedger, events: &[EngineEvent]) -> Vec<String> {
        let mut last: Vec<(Word, SpeakerId)> = Vec::new();
        let mut moved = Vec::new();
        for event in events {
            ledger.apply(event);
            for turn in ledger.turns() {
                let Some(speaker) = turn.speaker else {
                    continue;
                };
                for word in turn.words.iter().map(|w| &w.word) {
                    let same = |(old, _): &&mut (Word, SpeakerId)| {
                        (&old.text, old.start, old.end) == (&word.text, word.start, word.end)
                    };
                    match last.iter_mut().find(same) {
                        Some((_, was)) if *was != speaker => {
                            moved.push(format!("{} {was} -> {speaker}", word.text));
                            *was = speaker;
                        }
                        Some(_) => {}
                        None => last.push((word.clone(), speaker)),
                    }
                }
            }
        }
        moved
    }

    fn open(segments: Vec<SpeakerSegment>) -> EngineEvent {
        EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![],
            open: segments,
        })
    }

    #[test]
    fn ledger_tie_goes_to_the_lower_numbered_voice_whatever_the_order() {
        // Two voices' open segments cover the word equally; one closes
        // while the other stays open, as in the real tie in
        // `tests/fixtures/notsofar-32020-tie.jsonl`.
        for (first, second) in [(0, 3), (3, 0)] {
            let mut ledger = TranscriptLedger::new();
            let moved = moved_words(
                &mut ledger,
                &[
                    final_(vec![word("tied", 200, 700)]),
                    open(vec![segment(first, 0, 800), segment(second, 0, 800)]),
                    EngineEvent::Speaker(SpeakerEvent::Segments {
                        closed: vec![segment(second, 0, 900)],
                        open: vec![segment(first, 0, 1_200)],
                    }),
                ],
            );
            assert_eq!(moved, Vec::<String>::new());
            assert_eq!(labelled(&ledger), [("tied".to_string(), Some(0))]);
            // Decided once, at the end, the same way.
            let mut batched = TranscriptLedger::new();
            batched.apply_all(&[
                final_(vec![word("tied", 200, 700)]),
                EngineEvent::Speaker(SpeakerEvent::Segments {
                    closed: vec![segment(second, 0, 900)],
                    open: vec![segment(first, 0, 1_200)],
                }),
            ]);
            assert_eq!(labelled(&batched), [("tied".to_string(), Some(0))]);
        }
    }

    #[test]
    fn ledger_shown_word_keeps_its_speaker_when_a_later_segment_covers_it_more() {
        let mut ledger = TranscriptLedger::new();
        let moved = moved_words(
            &mut ledger,
            &[
                final_(vec![word("mine", 600, 900)]),
                open(vec![segment(0, 0, 1_000)]),
                // The engine hears a second voice there after all.
                segments(vec![segment(0, 0, 500), segment(1, 500, 1_000)]),
            ],
        );
        assert_eq!(moved, Vec::<String>::new());
        assert_eq!(labelled(&ledger), [("mine".to_string(), Some(0))]);
    }

    #[test]
    fn ledger_shown_word_keeps_the_nearest_speaker_when_a_nearer_segment_arrives() {
        let mut ledger = TranscriptLedger::new();
        let moved = moved_words(
            &mut ledger,
            &[
                segments(vec![segment(0, 0, 500), segment(1, 3_000, 4_000)]),
                final_(vec![word("gap", 1_200, 1_500)]),
                segments(vec![segment(1, 1_100, 1_600)]),
            ],
        );
        assert_eq!(moved, Vec::<String>::new());
        assert_eq!(labelled(&ledger), [("gap".to_string(), Some(0))]);
    }

    #[test]
    fn ledger_shown_draft_keeps_its_speaker_when_a_second_voice_crosses_it() {
        // Shown at once, as one voice's; a segment of another voice that
        // arrives later and crosses it must not send it, and the words
        // after it, back to waiting without a name.
        let mut ledger = TranscriptLedger::new();
        let moved = moved_words(
            &mut ledger,
            &[
                partial(vec![word("so", 100, 400), word("then", 500, 900)]),
                open(vec![segment(0, 0, 1_000)]),
                segments(vec![segment(0, 0, 450), segment(1, 450, 1_000)]),
            ],
        );
        assert_eq!(moved, Vec::<String>::new());
        assert_eq!(
            labelled(&ledger),
            [("so".to_string(), Some(0)), ("then".to_string(), Some(0))]
        );
    }

    #[test]
    fn ledger_revision_with_the_same_text_and_times_keeps_the_speaker() {
        let mut ledger = TranscriptLedger::new();
        let later = segments(vec![segment(0, 0, 600), segment(1, 600, 1_200)]);
        let moved = moved_words(
            &mut ledger,
            &[
                partial(vec![word("I", 500, 900)]),
                open(vec![segment(0, 0, 1_200)]),
                later.clone(),
                // The recognizer repeats its draft, makes it final, and
                // hears the stretch again: the same word each time.
                partial(vec![word("I", 500, 900)]),
                final_(vec![word("I", 500, 900)]),
                EngineEvent::Speech(SpeechEvent::Replace {
                    from: StreamTime::from_millis(400),
                    to: StreamTime::from_millis(1_000),
                    words: vec![word("I", 500, 900)],
                }),
            ],
        );
        assert_eq!(moved, Vec::<String>::new());
        assert_eq!(labelled(&ledger), [("I".to_string(), Some(0))]);
        ledger.apply(&final_(vec![word("I", 650, 900)]));
        assert_eq!(
            labelled(&ledger),
            [("I".to_string(), Some(1))],
            "a word with other times is a new word, with the speaker of most of it"
        );
    }

    #[test]
    fn ledger_loaded_word_keeps_the_speaker_it_was_saved_with() {
        let mut original = TranscriptLedger::new();
        original.apply(&final_(vec![word("saved", 100, 400)]));
        original.apply(&segments(vec![segment(2, 250, 500)]));
        let mut loaded = TranscriptLedger::new();
        loaded.load(&original.state());
        let moved = moved_words(
            &mut loaded,
            &[
                segments(vec![segment(1, 0, 400)]),
                final_(vec![word("on", 600, 800)]),
            ],
        );
        assert_eq!(moved, Vec::<String>::new());
        assert_eq!(labelled(&loaded)[0], ("saved".to_string(), Some(2)));
    }

    #[test]
    fn ledger_finds_the_speaker_of_a_long_earlier_segment() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&segments(vec![
            segment(0, 0, 60_000),
            segment(1, 10_000, 11_000),
            segment(1, 59_500, 61_000),
        ]));
        ledger.apply(&final_(vec![
            word("late", 50_000, 50_400),
            word("edge", 59_600, 60_400),
        ]));
        let speakers: Vec<_> = ledger.turns().iter().map(|t| t.speaker).collect();
        assert_eq!(speakers, [Some(SpeakerId(0)), Some(SpeakerId(1))]);
    }

    #[test]
    fn ledger_unchanged_input_is_no_change() {
        let mut ledger = TranscriptLedger::new();
        assert!(ledger.apply(&final_(vec![word("same", 0, 300)])));
        let revision = ledger.revision();
        assert!(!ledger.apply(&final_(vec![word("same", 0, 300)])));
        assert_eq!(ledger.revision(), revision);
    }

    #[test]
    fn ledger_finalize_drafts_commits_them() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&partial(vec![word("pending", 0, 300)]));
        assert!(ledger.finalize_drafts());
        let passage = &ledger.passages()[0];
        assert_eq!(
            (passage.final_text.as_str(), passage.is_draft()),
            ("pending", false)
        );
    }

    #[test]
    fn ledger_correction_of_another_length_keeps_the_turn() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![
            word("Status", 0, 400),
            word("ALPHA", 500, 900),
        ]));
        let id = ledger.turns()[0].id;
        ledger.apply(&final_(vec![
            word("BRAVO", 500, 700),
            word("CHARLIE", 700, 900),
        ]));
        assert_eq!(texts(&ledger), ["Status BRAVO CHARLIE"]);
        ledger.apply(&final_(vec![word("DELTA", 450, 950)]));
        assert_eq!(texts(&ledger), ["Status DELTA"]);
        assert_eq!(ledger.turns()[0].id, id, "the turn keeps its ID");
    }

    #[test]
    fn ledger_replace_swaps_every_word_in_its_range_and_keeps_turns_and_speakers() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&segments(vec![
            segment(0, 0, 2_000),
            segment(1, 2_500, 5_000),
        ]));
        // The draft of the second utterance: a stray word in a pause the
        // new words leave alone, and the last word still a partial.
        ledger.apply(&final_(vec![
            word("Godmorgen", 0, 900),
            word("alle.", 1_000, 1_800),
            word("Vi", 2_500, 2_700),
            word("ser", 2_700, 3_000),
            word("øh", 3_300, 3_400),
            word("på", 3_600, 3_800),
        ]));
        ledger.apply(&partial(vec![word("tallen", 3_800, 4_400)]));
        let ids: Vec<TurnId> = ledger.turns().iter().map(|t| t.id).collect();
        assert!(ledger.apply(&EngineEvent::Speech(SpeechEvent::Replace {
            from: StreamTime::from_millis(2_050),
            to: StreamTime::from_millis(6_000),
            words: vec![
                word("Vi", 2_500, 2_700),
                word("ser", 2_700, 3_000),
                word("på", 3_500, 3_800),
                word("tallene.", 3_800, 4_500),
            ],
        })));
        let turns: Vec<_> = ledger
            .turns()
            .iter()
            .map(|t| (t.id, t.speaker, t.final_text(), t.draft_text()))
            .collect();
        assert_eq!(
            turns,
            [
                (
                    ids[0],
                    Some(SpeakerId(0)),
                    "Godmorgen alle.".to_string(),
                    String::new()
                ),
                (
                    ids[1],
                    Some(SpeakerId(1)),
                    "Vi ser på tallene.".to_string(),
                    String::new()
                ),
            ],
            "the words before the range stay, the stray word and the draft go, \
             and both turns keep their IDs and speakers"
        );
    }

    #[test]
    fn ledger_keeps_one_copy_of_a_word_that_returns_with_a_later_end() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![word("hel", 0, 80)]));
        ledger.apply(&final_(vec![
            word("hello", 0, 280),
            word("world", 400, 600),
        ]));
        assert_eq!(texts(&ledger), ["hello world"]);
    }

    #[test]
    fn ledger_drops_draft_words_that_repeat_committed_audio() {
        // A partial can reach back over words already final; only words
        // ending after the committed end are kept.
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![
            word("Hello", 0, 400),
            word("world", 500, 900),
        ]));
        ledger.apply(&partial(vec![
            word("world", 510, 910),
            word("how", 1_000, 1_200),
        ]));
        let passage = &ledger.passages()[0];
        assert_eq!(passage.final_text, "Hello world");
        assert_eq!(passage.draft_text, "how");
    }

    #[test]
    fn ledger_word_between_segments_takes_the_nearest_speaker() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![word("before", 0, 300)]));
        assert_eq!(ledger.turns()[0].speaker, None, "no speech reported yet");
        ledger.apply(&segments(vec![
            segment(0, 500, 1_000),
            segment(1, 3_000, 4_000),
        ]));
        ledger.apply(&final_(vec![
            word("gap", 1_200, 1_500),
            word("late", 2_600, 2_900),
        ]));
        let speakers: Vec<_> = ledger.turns().iter().map(|t| t.speaker).collect();
        assert_eq!(
            speakers,
            [Some(SpeakerId(0)), Some(SpeakerId(0)), Some(SpeakerId(1))]
        );
        assert_eq!(texts(&ledger), ["before gap", "late"]);
    }

    #[test]
    fn ledger_relabels_words_when_segments_arrive_later() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&final_(vec![
            word("Hello", 0, 400),
            word("there", 500, 900),
            word("Hi", 1_200, 1_500),
        ]));
        let first = ledger.turns()[0].id;
        ledger.apply(&segments(vec![
            segment(0, 0, 1_000),
            segment(1, 1_100, 2_000),
        ]));
        let turns: Vec<_> = ledger
            .turns()
            .iter()
            .map(|t| (t.speaker, t.final_text()))
            .collect();
        assert_eq!(
            turns,
            [
                (Some(SpeakerId(0)), "Hello there".to_string()),
                (Some(SpeakerId(1)), "Hi".to_string())
            ]
        );
        assert_eq!(
            ledger.turns()[0].id,
            first,
            "a new speaker keeps the turn's ID"
        );
    }

    #[test]
    fn ledger_overlapping_segments_choose_the_greatest_overlap_in_any_order() {
        for closed in [
            vec![segment(0, 0, 600), segment(1, 500, 1_000)],
            vec![segment(1, 500, 1_000), segment(0, 0, 600)],
        ] {
            let mut ledger = TranscriptLedger::new();
            ledger.apply(&segments(closed));
            ledger.apply(&final_(vec![word("Hello", 400, 900)]));
            assert_eq!(ledger.turns()[0].speaker, Some(SpeakerId(1)));
        }
    }

    /// A small deterministic generator for the randomized checks.
    struct Random(u64);

    impl Random {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound
        }

        fn between(&mut self, low: u64, high: u64) -> u64 {
            low + self.below(high - low + 1)
        }
    }

    /// The speaker lookup as a full scan does it: the
    /// segment overlapping most (the first such), else the nearest to the
    /// word's middle (the first such), over every segment in order.
    fn full_scan_speaker(segments: &[SpeakerSegment], word: &Word) -> Option<SpeakerId> {
        let mut best: Option<&SpeakerSegment> = None;
        for segment in segments {
            let overlap = segment.overlap(word.start, word.end);
            if best.is_none_or(|b| overlap > b.overlap(word.start, word.end)) {
                best = Some(segment);
            }
        }
        if let Some(best) = best.filter(|b| !b.overlap(word.start, word.end).is_zero()) {
            return Some(best.speaker);
        }
        let middle = (word.start.as_micros() + word.end.as_micros()) / 2;
        let distance = |s: &SpeakerSegment| {
            let (start, end) = (s.start.as_micros(), s.end.as_micros());
            if middle < start {
                start - middle
            } else {
                middle.saturating_sub(end)
            }
        };
        let mut nearest: Option<&SpeakerSegment> = None;
        for segment in segments {
            if nearest.is_none_or(|n| distance(segment) < distance(n)) {
                nearest = Some(segment);
            }
        }
        nearest.map(|s| s.speaker)
    }

    #[test]
    fn ledger_speaker_lookup_matches_a_full_scan_of_the_segments() {
        let mut random = Random(0x5EED_1234_ABCD_0001);
        for _ in 0..20 {
            let mut ledger = TranscriptLedger::new();
            let mut start = 0;
            let mut closed = Vec::new();
            for _ in 0..200 {
                start += random.below(2_000);
                let speaker = random.below(4) as u32;
                closed.push(segment(speaker, start, start + random.between(100, 6_000)));
            }
            ledger.apply(&segments(closed));
            for _ in 0..600 {
                let start = random.below(start + 10_000);
                let w = word("w", start, start + random.below(800));
                assert_eq!(
                    ledger.speaker_of(&w),
                    full_scan_speaker(&ledger.segments, &w),
                    "{w:?}"
                );
            }
        }
    }

    /// What a word list must be after each event, kept the simplest way:
    /// whole-list filters and a stable sort, as the first version of the
    /// ledger kept it.
    #[derive(Default)]
    struct ReferenceWords {
        words: Vec<LedgerWord>,
        committed_end: StreamTime,
    }

    impl ReferenceWords {
        fn apply(&mut self, event: &EngineEvent) {
            let tidy = |words: &[Word]| -> Vec<Word> {
                words
                    .iter()
                    .filter(|w| !w.text.trim().is_empty())
                    .map(|w| Word::new(w.text.trim(), w.start, w.end))
                    .collect()
            };
            match event {
                EngineEvent::Speech(SpeechEvent::Partial(words)) => {
                    self.words.retain(|w| w.stability == Stability::Final);
                    let committed = self.committed_end + COMMITTED_SLACK;
                    let mut drafts = tidy(words);
                    drafts.retain(|w| w.end > committed);
                    drafts.sort_by_key(|w| w.start);
                    self.words.extend(drafts.into_iter().map(|word| LedgerWord {
                        word,
                        stability: Stability::Draft,
                    }));
                }
                EngineEvent::Speech(SpeechEvent::Replace { from, to, words }) => {
                    self.words.retain(|old| {
                        let middle = old.word.start + old.word.end.since(old.word.start) / 2;
                        middle < *from || *to <= middle
                    });
                    self.apply(&final_(words.clone()));
                }
                EngineEvent::Speech(SpeechEvent::Final(words)) => {
                    let mut added = tidy(words);
                    added.sort_by_key(|w| w.start);
                    self.words
                        .retain(|old| !added.iter().any(|new| new.overlaps(&old.word)));
                    for word in added {
                        self.committed_end = self.committed_end.max(word.end);
                        self.words.push(LedgerWord {
                            word,
                            stability: Stability::Final,
                        });
                    }
                }
                EngineEvent::Speaker(_) => {}
            }
            self.words.sort_by_key(|w| w.word.start);
        }
    }

    /// One random engine decision near `now` (milliseconds), shaped like
    /// live engines' output: words mostly in order, sometimes resent with a
    /// later end; corrections back in time; diarization that lags, leaves
    /// gaps and arrives out of order; open segments; drafts; remaps.
    fn random_event(
        random: &mut Random,
        step: u64,
        now: &mut u64,
        heard: &mut u64,
        existing: &[SpeakerSegment],
    ) -> EngineEvent {
        match random.below(11) {
            0..=3 => {
                let back = if random.below(2) == 0 { 300 } else { 0 };
                let count = random.between(1, 4);
                let words = (0..count)
                    .map(|index| {
                        let start = (*now + index * 300).saturating_sub(back);
                        word(
                            &format!("w{step}x{index}"),
                            start,
                            start + random.between(100, 350),
                        )
                    })
                    .collect();
                *now += count * 300 + if random.below(2) == 0 { 1_000 } else { 0 };
                final_(words)
            }
            4 => {
                let count = random.below(4);
                let words = (0..count)
                    .map(|index| {
                        let start = (*now + index * 250).saturating_sub(400);
                        word(&format!("d{step}x{index}"), start, start + 200)
                    })
                    .collect();
                partial(words)
            }
            5 | 6 => {
                let start = (*heard + random.below(3_500)).saturating_sub(2_000);
                let end = start + random.between(200, 2_000);
                *heard = (*heard).max(end);
                segments(vec![segment(random.below(4) as u32, start, end)])
            }
            7 => {
                let open = (0..random.below(3))
                    .map(|_| {
                        let start = heard.saturating_sub(random.below(4_000));
                        let end = (start + 100).max(now.saturating_sub(random.below(1_000)));
                        segment(random.below(4) as u32, start, end)
                    })
                    .collect();
                EngineEvent::Speaker(SpeakerEvent::Segments {
                    closed: vec![],
                    open,
                })
            }
            8 => {
                let start = now.saturating_sub(random.below(6_000));
                let words = if random.below(2) == 0 {
                    vec![word(&format!("fixed{step}"), start, start + 400)]
                } else {
                    vec![
                        word(&format!("fixed{step}"), start, start + 200),
                        word("again", start + 200, start + 400),
                    ]
                };
                if random.below(2) == 0 {
                    final_(words)
                } else {
                    // A stretch heard again, sometimes with nothing in it.
                    let from = start.saturating_sub(random.below(1_000));
                    let to = start + random.between(400, 3_000);
                    let words = if random.below(4) == 0 { vec![] } else { words };
                    EngineEvent::Speech(SpeechEvent::Replace {
                        from: StreamTime::from_millis(from),
                        to: StreamTime::from_millis(to),
                        words,
                    })
                }
            }
            9 => EngineEvent::Speaker(SpeakerEvent::Remap(SpeakerRemap {
                from: SpeakerId(random.below(4) as u32),
                into: SpeakerId(random.below(4) as u32),
            })),
            // A re-run's history: speakers decided again up to a point
            // behind the latest audio. Like a real re-run it mostly repeats
            // the segments the ledger has, up to a random point.
            _ => {
                let until = heard.saturating_sub(random.below(3_000));
                let same = random.below(existing.len() as u64 + 1) as usize;
                let mut history: Vec<SpeakerSegment> = existing[..same].to_vec();
                let mut start = history
                    .iter()
                    .map(|s| s.end.as_micros() / 1_000)
                    .max()
                    .unwrap_or(0);
                while start < until {
                    let end = start + random.between(300, 3_000);
                    history.push(segment(random.below(4) as u32, start, end));
                    start = end + random.below(500);
                }
                EngineEvent::Speaker(SpeakerEvent::History {
                    segments: history,
                    until: StreamTime::from_millis(until),
                })
            }
        }
    }

    /// The turns' content without their IDs.
    fn content(turns: &[Turn]) -> Vec<(Option<SpeakerId>, Vec<LedgerWord>)> {
        turns.iter().map(|t| (t.speaker, t.words.clone())).collect()
    }

    #[test]
    fn ledger_incremental_rebuild_matches_a_full_assembly() {
        for seed in 1..=10 {
            let mut random = Random(0xA77E_0000_0000_0000 + seed);
            let mut ledger = TranscriptLedger::new();
            let mut reference = ReferenceWords::default();
            let mut events = Vec::new();
            let (mut now, mut heard) = (0, 0);
            for step in 0..300 {
                let event = random_event(&mut random, step, &mut now, &mut heard, &ledger.segments);
                ledger.apply(&event);
                reference.apply(&event);
                let words: Vec<LedgerWord> = ledger.words.iter().map(Heard::ledger_word).collect();
                assert_eq!(words, reference.words, "seed {seed} step {step}: words");
                let (full, _, _) = ledger.assemble(0);
                assert_eq!(
                    content(ledger.turns()),
                    content(&full),
                    "seed {seed} step {step}: turns differ from a full assembly"
                );
                assert_eq!(
                    ledger.passages(),
                    group_passages(ledger.turns()),
                    "seed {seed} step {step}: passages"
                );
                let ids: HashSet<TurnId> = ledger.turns().iter().map(|t| t.id).collect();
                assert_eq!(
                    ids.len(),
                    ledger.turns().len(),
                    "seed {seed} step {step}: IDs"
                );
                events.push(event);
            }
            ledger.finalize_drafts();
            let mut batched = TranscriptLedger::new();
            batched.apply_all(&events);
            batched.finalize_drafts();
            assert_eq!(
                content(batched.turns()),
                content(ledger.turns()),
                "seed {seed}: apply_all"
            );
        }
    }

    #[test]
    fn ledger_shown_word_keeps_its_speaker_under_random_live_events() {
        let shown = |ledger: &TranscriptLedger| -> Vec<(Word, SpeakerId)> {
            ledger
                .turns()
                .iter()
                .filter_map(|t| Some((t.speaker?, t)))
                .flat_map(|(speaker, t)| t.words.iter().map(move |w| (w.word.clone(), speaker)))
                .collect()
        };
        for seed in 1..=10 {
            let mut random = Random(0x5A3E_0000_0000_0000 + seed);
            let mut ledger = TranscriptLedger::new();
            let (mut now, mut heard) = (0, 0);
            let mut kept = 0;
            for step in 0..300 {
                let event = random_event(&mut random, step, &mut now, &mut heard, &ledger.segments);
                let before = shown(&ledger);
                ledger.apply(&event);
                for (word, speaker) in shown(&ledger) {
                    let Some((_, was)) = before.iter().find(|(old, _)| {
                        (&old.text, old.start, old.end) == (&word.text, word.start, word.end)
                    }) else {
                        continue;
                    };
                    // A history decides the speakers before its end again,
                    // and a remap merges two voices: the allowed changes.
                    if let EngineEvent::Speaker(SpeakerEvent::History { until, .. }) = &event
                        && word.start < *until
                    {
                        continue;
                    }
                    assert_eq!(
                        speaker,
                        ledger.speakers.resolve(*was),
                        "seed {seed} step {step}: {word:?} after {event:?}"
                    );
                    kept += 1;
                }
            }
            assert!(kept > 1_000, "seed {seed}: only {kept} checks");
        }
    }

    #[test]
    fn ledger_loaded_from_its_state_continues_as_the_original_would() {
        for seed in 1..=5 {
            let mut random = Random(0x10AD_0000_0000_0000 + seed);
            let mut original = TranscriptLedger::new();
            let (mut now, mut heard) = (0, 0);
            for step in 0..200 {
                let event =
                    random_event(&mut random, step, &mut now, &mut heard, &original.segments);
                original.apply(&event);
            }
            // A saved meeting has ended: its speakers are all decided.
            original.finalize_drafts();
            let mut loaded = TranscriptLedger::new();
            loaded.apply(&final_(vec![word("stale", 0, 100)]));
            let before = loaded.revision();
            loaded.load(&original.state());
            assert!(loaded.revision() > before, "loading is a change");
            assert_eq!(loaded.turns(), original.turns(), "seed {seed}: turns");
            assert_eq!(loaded.passages(), original.passages(), "seed {seed}");
            // Its words, speakers and IDs behave the same from here on.
            for step in 200..300 {
                let event =
                    random_event(&mut random, step, &mut now, &mut heard, &original.segments);
                assert_eq!(original.apply(&event), loaded.apply(&event));
                assert_eq!(loaded.turns(), original.turns(), "seed {seed} step {step}");
            }
            assert_eq!(loaded.passages(), original.passages(), "seed {seed}");
        }
    }

    #[test]
    fn ledger_promote_replaces_every_word_and_keeps_the_turns_it_continues() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&segments(vec![
            segment(0, 0, 2_000),
            segment(1, 3_000, 6_000),
        ]));
        ledger.apply(&final_(vec![
            word("helo", 100, 400),
            word("wrld", 500, 900),
            word("um", 1_400, 1_500),
            word("bye", 3_100, 3_500),
        ]));
        let ids: Vec<TurnId> = ledger.turns().iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 2, "{:?}", ledger.turns());

        // The final pass hears the first turn better, finds nothing in the
        // "um", and hears a new sentence later by the second voice.
        assert!(ledger.promote(&[
            word("Hello", 80, 420),
            word("world.", 480, 950),
            word("Bye.", 3_080, 3_520),
            word("Again", 5_000, 5_400),
        ]));
        let turns = ledger.turns();
        assert_eq!(
            turns
                .iter()
                .map(|t| (t.id, t.speaker, t.final_text()))
                .collect::<Vec<_>>(),
            [
                (ids[0], Some(SpeakerId(0)), "Hello world.".to_string()),
                (ids[1], Some(SpeakerId(1)), "Bye.".to_string()),
                (TurnId(3), Some(SpeakerId(1)), "Again".to_string()),
            ],
            "corrected turns keep their IDs; the new one gets the next"
        );
        assert!(
            !ledger.promote(&[
                word("Hello", 80, 420),
                word("world.", 480, 950),
                word("Bye.", 3_080, 3_520),
                word("Again", 5_000, 5_400),
            ]),
            "the same words again change nothing"
        );
    }

    #[test]
    fn ledger_promote_without_live_turns_numbers_new_ones_and_drops_drafts() {
        let mut ledger = TranscriptLedger::new();
        ledger.apply(&partial(vec![word("dra", 0, 300)]));
        ledger.promote(&[word("Draft", 0, 300), word("gone.", 2_000, 2_400)]);
        let turns = ledger.turns();
        assert_eq!(texts(&ledger), ["Draft gone."]);
        assert!(turns.iter().all(|t| t.draft_text().is_empty()));
        assert!(
            ledger.promote(&[]),
            "an empty final pass empties the transcript"
        );
        assert!(ledger.turns().is_empty() && ledger.passages().is_empty());
    }
}
