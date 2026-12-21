//! A meeting's transcript from its tracks: the microphone's ledger and, on
//! a call, the system audio's, merged into one list of turns and passages
//! by time, as Hex merges its "You" and "Them" tracks (`rolling_view` in
//! `src/meeting/transcript.rs`, anomalyco/hex@e8cbeb9).
//!
//! On a call without headphones the microphone hears the other side too, and
//! its recognizer writes those words a second time. Each microphone turn is
//! judged by the echo check ([`crate::echo`]) before it shows: while the
//! system audio was quiet over it, it shows at once; while the system audio
//! was talking, it waits until the check has both tracks' levels for a
//! little past its end, then shows unless it is echo. A turn once shown
//! never goes away; words a shown turn gains later are judged on their own.
//!
//! A meeting with only the microphone has no system levels, so every turn
//! shows as its ledger has it.
//!
//! A meeting continued after it was saved ([`TrackedTranscript::after`])
//! keeps its saved turns first, as they were, and the new capture's tracks
//! number their turns after them, on one timeline instead of an offset per
//! capture.

use std::collections::HashMap;
use std::time::Duration;

use crate::echo::{EchoEnvelope, Levels, TranscriptEntry, suppress_echo};
use crate::engine::{AudioKind, EngineEvent, SpeakerEvent};
use crate::ledger::{LedgerState, TranscriptLedger};
use crate::time::StreamTime;
use crate::transcript::{Passage, SpeakerId, SpeakerRemap, SpeakerSegment, Turn, TurnId, add_turn};

/// The system track's turn IDs come after this, so they never meet the
/// microphone's.
pub const SYSTEM_TURNS: TurnId = TurnId(1 << 40);

/// How far past a microphone turn's end both tracks' levels must reach
/// before the echo check judges it, and how far around it the other side's
/// words are compared: Hex's echo window (`ECHO_WINDOW_MS`).
pub const ECHO_SETTLE: Duration = Duration::from_millis(1_500);

/// Bleed lags the system audio that causes it and rings on after it (Hex's
/// reverberation allowance, `REVERB_FRAMES`): the system audio counts as
/// talking over a turn this long before it starts too.
const BLEED_LAG: Duration = Duration::from_millis(200);

/// What the echo check says about a stretch of microphone words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Show,
    Hide,
    Hold,
}

#[derive(Debug)]
pub struct TrackedTranscript {
    microphone: TranscriptLedger,
    /// From the system track's first decision on.
    system: Option<TranscriptLedger>,
    echo: EchoEnvelope,
    /// Microphone turns shown, and where each ended when last shown.
    shown: HashMap<TurnId, StreamTime>,
    /// Where the earliest microphone turn held for the echo check starts.
    held_from: Option<StreamTime>,
    /// The engines have flushed: every level and word is in.
    finished: bool,
    turns: Vec<Turn>,
    passages: Vec<Passage>,
    /// The index in `turns` of each passage's first turn.
    passage_first_turns: Vec<usize>,
    revision: u64,
    /// How many of `turns` are a continued meeting's saved ones, which
    /// come first and never change.
    earlier: usize,
    /// The saved meeting's speaker segments and remaps.
    earlier_speakers: LedgerState,
    /// The system track's ledger numbers its turns after this.
    system_after: TurnId,
}

impl Default for TrackedTranscript {
    fn default() -> Self {
        TrackedTranscript {
            microphone: TranscriptLedger::default(),
            system: None,
            echo: EchoEnvelope::default(),
            shown: HashMap::new(),
            held_from: None,
            finished: false,
            turns: Vec::new(),
            passages: Vec::new(),
            passage_first_turns: Vec::new(),
            revision: 0,
            earlier: 0,
            earlier_speakers: LedgerState::default(),
            system_after: SYSTEM_TURNS,
        }
    }
}

impl TrackedTranscript {
    pub fn new() -> Self {
        Self::default()
    }

    /// A transcript that continues a saved meeting: `earlier`'s turns come
    /// first, as saved, and never change; the new capture's tracks number
    /// their turns after the saved ones of the same track, so no ID is used
    /// twice. Its revision is one past a new transcript's, so the saved
    /// turns are news to whoever watches.
    pub fn after(earlier: &LedgerState) -> Self {
        let last = |system: bool| {
            earlier
                .turns
                .iter()
                .map(|t| t.id)
                .filter(|id| (*id > SYSTEM_TURNS) == system)
                .max()
        };
        let mut turns = earlier.turns.clone();
        turns.sort_by_key(Turn::start);
        let mut transcript = TrackedTranscript {
            microphone: TranscriptLedger::numbering_after(last(false).unwrap_or(TurnId(0))),
            system_after: last(true).unwrap_or(SYSTEM_TURNS),
            earlier: turns.len(),
            turns,
            earlier_speakers: LedgerState {
                turns: Vec::new(),
                segments: earlier.segments.clone(),
                remaps: earlier.remaps.clone(),
            },
            revision: 1,
            ..TrackedTranscript::default()
        };
        transcript.regroup(0);
        transcript
    }

    /// Applies one engine decision about `track`'s audio: the system
    /// audio's, or the microphone's (a mixed stream counts as the
    /// microphone). Returns whether the turns changed.
    pub fn apply(&mut self, track: AudioKind, event: &EngineEvent) -> bool {
        let changed = match track {
            AudioKind::System => {
                let after = self.system_after;
                let ledger = self
                    .system
                    .get_or_insert_with(|| TranscriptLedger::numbering_after(after));
                ledger.apply(event).then(|| ledger.changed_from())
            }
            AudioKind::Microphone | AudioKind::Mixed => self
                .microphone
                .apply(event)
                .then(|| self.microphone.changed_from()),
        };
        self.rebuild(changed)
    }

    /// The person says `remap.from` is `remap.into`'s voice: every word of
    /// `from` becomes `into`'s, before
    /// the merge and after it, on both tracks and in a continued meeting's
    /// saved turns, and the speaker engine's later segments for `from` are
    /// `into`'s too. Each ledger takes it as the speaker engine's remap,
    /// which keeps turn IDs where it can. Returns whether the turns changed.
    pub fn merge(&mut self, remap: SpeakerRemap) -> bool {
        let event = EngineEvent::Speaker(SpeakerEvent::Remap(remap));
        let mut changed = self
            .microphone
            .apply(&event)
            .then(|| self.microphone.changed_from());
        if let Some(system) = &mut self.system
            && system.apply(&event)
        {
            changed = earliest(changed, Some(system.changed_from()));
        }
        // Saved turns keep their shape; only their speaker changes.
        let mut earlier = false;
        for turn in &mut self.turns[..self.earlier] {
            if turn.speaker == Some(remap.from) {
                turn.speaker = Some(remap.into);
                earlier = true;
            }
        }
        if !earlier {
            return self.rebuild(changed);
        }
        self.rebuild(changed);
        self.regroup(0);
        self.revision += 1;
        true
    }

    /// Applies many decisions about the microphone track and rebuilds
    /// once: loading a recording or a long replay.
    pub fn apply_all<'a>(&mut self, events: impl IntoIterator<Item = &'a EngineEvent>) -> bool {
        let changed = self
            .microphone
            .apply_all(events)
            .then(|| self.microphone.changed_from());
        self.rebuild(changed)
    }

    /// Takes in both tracks' latest levels; turns held for the echo check
    /// may now show.
    pub fn hear(&mut self, levels: &Levels) -> bool {
        if levels.is_empty() {
            return false;
        }
        self.echo.add(levels);
        self.rebuild(self.held_from)
    }

    /// The audio has ended: drafts become final, every word's speaker is
    /// decided, and the echo check judges every held turn.
    pub fn finalize_drafts(&mut self) -> bool {
        self.finished = true;
        let mut changed = self.held_from;
        if self.microphone.finalize_drafts() {
            changed = earliest(changed, Some(self.microphone.changed_from()));
        }
        if let Some(system) = &mut self.system
            && system.finalize_drafts()
        {
            changed = earliest(changed, Some(system.changed_from()));
        }
        self.rebuild(changed)
    }

    /// Replaces everything with a saved transcript, which has one list of
    /// turns whatever its tracks were.
    pub fn load(&mut self, state: &LedgerState) {
        let revision = self.revision + 1;
        *self = TrackedTranscript::default();
        self.revision = revision;
        self.finished = true;
        self.microphone.load(state);
        self.rebuild(Some(StreamTime::ZERO));
    }

    /// What to save: the turns shown, the speaker segments behind them and
    /// the remaps. On a call, the microphone's "You" stands for the turns
    /// that showed rather than the whole track, so the final pass gives
    /// "You" only to words the person said.
    pub fn state(&self) -> LedgerState {
        let mut state = self.microphone.state();
        state.turns = self.turns.clone();
        // A continued meeting's saved speakers come first.
        state
            .segments
            .extend(self.earlier_speakers.segments.iter().copied());
        state.remaps = [self.earlier_speakers.remaps.clone(), state.remaps].concat();
        state.segments.retain(|s| s.speaker != SpeakerId::YOU);
        state.segments.extend(
            self.turns
                .iter()
                .filter(|t| t.id <= SYSTEM_TURNS && t.speaker == Some(SpeakerId::YOU))
                .map(|t| SpeakerSegment {
                    speaker: SpeakerId::YOU,
                    start: t.start(),
                    end: t.end(),
                }),
        );
        if let Some(system) = &self.system {
            let system = system.state();
            state.segments.extend(system.segments);
            state.remaps.extend(system.remaps);
        }
        state.segments.sort_by_key(|s| s.start);
        // A merge the person made is in every ledger: keep it once.
        let mut seen = Vec::with_capacity(state.remaps.len());
        state.remaps.retain(|remap| {
            let new = !seen.contains(remap);
            seen.push(*remap);
            new
        });
        state
    }

    /// Every turn shown, from both tracks, by start.
    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// The turns grouped into passages.
    pub fn passages(&self) -> &[Passage] {
        &self.passages
    }

    /// Who speaks now, by the latest decisions: of the voices the speaker
    /// engine hears (its open segments) and the voice of the last passage
    /// while its words are still being recognised, the one whose speech
    /// began last. `None` when neither says anyone speaks.
    ///
    /// The open segments come first because the newest words wait for
    /// their voice until the speaker engine reaches them (the ledger's
    /// pending turn): over the synthetic meeting the last passage was a
    /// draft without a voice at 207 of 345 decisions, so the draft alone
    /// showed the speaker 21% of the time they spoke. The draft passage
    /// still counts for "You" on a call: the microphone is "You" at once,
    /// and its segment, open from the first word to the last, says nothing
    /// about when the person speaks, so it is not heard here.
    pub fn speaking(&self) -> Option<SpeakerId> {
        let heard = std::iter::once(&self.microphone)
            .chain(&self.system)
            .flat_map(TranscriptLedger::hearing)
            .filter(|(speaker, _)| *speaker != SpeakerId::YOU);
        let draft = self
            .passages
            .last()
            .filter(|p| p.is_draft())
            .and_then(|p| Some((p.speaker?, p.start)));
        heard
            .chain(draft)
            .max_by_key(|&(_, began)| began)
            .map(|(speaker, _)| speaker)
    }

    /// The microphone's turns of which nothing shows: echo.
    pub fn microphone_turns_hidden(&self) -> usize {
        let shown = self.turns[self.earlier..]
            .iter()
            .filter(|t| t.id < SYSTEM_TURNS)
            .count();
        self.microphone.turns().len().saturating_sub(shown)
    }

    /// Counts changes to the turns.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Merges both tracks' turns again from `from` on (nothing when
    /// `None`); the turns before it are as they were. Returns whether the
    /// turns changed.
    fn rebuild(&mut self, from: Option<StreamTime>) -> bool {
        let Some(from) = from else {
            return false;
        };
        // A continued meeting's saved turns stay whatever `from` is.
        let kept = self.earlier + self.turns[self.earlier..].partition_point(|t| t.start() < from);
        let microphone = self.microphone.turns();
        let microphone = &microphone[microphone.partition_point(|t| t.start() < from)..];
        let system = self.system.as_ref().map_or(&[][..], |s| s.turns());
        let system = &system[system.partition_point(|t| t.start() < from)..];

        let mut shown = std::mem::take(&mut self.shown);
        let mut merged = Vec::with_capacity(microphone.len() + system.len());
        let mut held_from = None;
        let (mut mic, mut sys) = (microphone.iter().peekable(), system.iter().peekable());
        loop {
            // Ties go to the microphone, so a meeting with one track keeps
            // its ledger's order exactly.
            let take_mic = match (mic.peek(), sys.peek()) {
                (Some(m), Some(s)) => m.start() <= s.start(),
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_mic {
                let Some(turn) = mic.next() else { break };
                let (part, held) = self.judge(&mut shown, turn);
                if held {
                    held_from = held_from.or(Some(turn.start()));
                }
                merged.extend(part);
            } else if let Some(turn) = sys.next() {
                merged.push(turn.clone());
            }
        }
        self.shown = shown;
        // Turns held before `from` are still held.
        self.held_from = earliest(self.held_from.filter(|h| *h < from), held_from);

        let previous = &self.turns[kept..];
        let same = merged
            .iter()
            .zip(previous)
            .take_while(|(new, old)| new == old)
            .count();
        if same == merged.len() && same == previous.len() {
            return false;
        }
        self.turns.truncate(kept);
        self.turns.extend(merged);
        self.regroup(kept + same);
        self.revision += 1;
        true
    }

    /// What of a microphone turn shows now, and whether some of it waits
    /// for the echo check.
    fn judge(&self, shown: &mut HashMap<TurnId, StreamTime>, turn: &Turn) -> (Option<Turn>, bool) {
        let shown_until = shown.get(&turn.id).copied();
        let split = shown_until.map_or(0, |until| {
            turn.words.partition_point(|w| w.word.start < until)
        });
        let rest = &turn.words[split..];
        let Some(first) = rest.first() else {
            return (Some(turn.clone()), false);
        };
        let end = rest
            .iter()
            .map(|w| w.word.end)
            .max()
            .unwrap_or(first.word.end);
        let text = rest
            .iter()
            .map(|w| w.word.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let verdict = self.verdict(first.word.start, end, text);
        let part = |words: usize| {
            (words > 0).then(|| Turn {
                words: turn.words[..words].to_vec(),
                ..turn.clone()
            })
        };
        match verdict {
            Verdict::Show => {
                shown.insert(turn.id, turn.end());
                (Some(turn.clone()), false)
            }
            Verdict::Hide => (part(split), false),
            Verdict::Hold => (part(split), true),
        }
    }

    /// The echo check on microphone words from `start` to `end`.
    fn verdict(&self, start: StreamTime, end: StreamTime, text: String) -> Verdict {
        let system_heard = self.echo.heard_ms(AudioKind::System);
        // Only the microphone: nothing to echo.
        if system_heard == 0 && self.system.is_none() {
            return Verdict::Show;
        }
        let (start_ms, end_ms) = (millis(start), millis(end));
        let talking = self.echo.system_active(millis(start - BLEED_LAG), end_ms);
        if !talking && (self.finished || system_heard >= end_ms) {
            return Verdict::Show;
        }
        let heard = system_heard.min(self.echo.heard_ms(AudioKind::Microphone));
        if !self.finished && heard < end_ms + millis_of(ECHO_SETTLE) {
            return Verdict::Hold;
        }
        let window = millis_of(ECHO_SETTLE);
        let mut entries = vec![TranscriptEntry {
            source: AudioKind::Microphone,
            start_ms,
            end_ms,
            text,
        }];
        if let Some(system) = &self.system {
            entries.extend(
                system
                    .turns()
                    .iter()
                    .filter(|t| {
                        millis(t.start()) < end_ms + window
                            && start_ms.saturating_sub(window) < millis(t.end())
                    })
                    .map(|t| TranscriptEntry {
                        source: AudioKind::System,
                        start_ms: millis(t.start()),
                        end_ms: millis(t.end()),
                        text: t.final_text() + " " + &t.draft_text(),
                    }),
            );
        }
        let (_, dropped) = suppress_echo(entries, |start, end| self.echo.assess(start, end));
        if dropped > 0 {
            Verdict::Hide
        } else {
            Verdict::Show
        }
    }

    /// Regroups passages from the one holding turn `first` on.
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

fn earliest(a: Option<StreamTime>, b: Option<StreamTime>) -> Option<StreamTime> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn millis(time: StreamTime) -> u64 {
    time.as_micros() / 1_000
}

fn millis_of(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::echo::LevelMeter;
    use crate::engine::{AudioPacket, SpeakerEvent, SpeechEvent};
    use crate::transcript::Word;

    const MIC: AudioKind = AudioKind::Microphone;
    const SYSTEM: AudioKind = AudioKind::System;

    fn at(seconds: f64) -> StreamTime {
        StreamTime::from_secs_f64(seconds)
    }

    fn words(text: &str, start: f64, end: f64) -> EngineEvent {
        let list: Vec<&str> = text.split(' ').collect();
        let step = (end - start) / list.len() as f64;
        EngineEvent::Speech(SpeechEvent::Final(
            list.iter()
                .enumerate()
                .map(|(i, w)| {
                    let from = start + step * i as f64;
                    Word::new(*w, at(from), at(from + step * 0.8))
                })
                .collect(),
        ))
    }

    fn speaker(id: SpeakerId, start: f64, end: f64) -> EngineEvent {
        EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: vec![SpeakerSegment {
                speaker: id,
                start: at(start),
                end: at(end),
            }],
            open: Vec::new(),
        })
    }

    fn segment(id: SpeakerId, start: f64, end: f64) -> SpeakerSegment {
        SpeakerSegment {
            speaker: id,
            start: at(start),
            end: at(end),
        }
    }

    fn segments(closed: &[SpeakerSegment], open: &[SpeakerSegment]) -> EngineEvent {
        EngineEvent::Speaker(SpeakerEvent::Segments {
            closed: closed.to_vec(),
            open: open.to_vec(),
        })
    }

    #[test]
    fn speaking_is_whom_the_speaker_engine_hears_while_the_newest_words_wait() {
        let (one, two) = (SpeakerId(1), SpeakerId(2));
        let mut transcript = TrackedTranscript::new();
        transcript.apply(MIC, &segments(&[], &[segment(one, 0.0, 2.0)]));
        transcript.apply(MIC, &words("we still need a", 0.0, 2.8));
        let last = transcript.passages().last().unwrap();
        assert_eq!(
            (last.speaker, last.text().as_str()),
            (None, "a"),
            "the newest word waits for the speaker engine"
        );
        assert_eq!(transcript.speaking(), Some(one), "but its voice is heard");

        // Another voice begins: it speaks now, whoever the words were.
        transcript.apply(
            MIC,
            &segments(&[segment(one, 0.0, 2.9)], &[segment(two, 3.0, 3.6)]),
        );
        assert_eq!(transcript.speaking(), Some(two));

        // Nobody heard and every word settled: nobody speaks.
        transcript.apply(MIC, &segments(&[segment(two, 3.0, 3.8)], &[]));
        assert_eq!(transcript.speaking(), None);

        // Words still being recognised, with their voice: it speaks.
        transcript.apply(MIC, &segments(&[segment(two, 4.0, 4.6)], &[]));
        transcript.apply(
            MIC,
            &EngineEvent::Speech(SpeechEvent::Partial(vec![Word::new(
                "decision",
                at(4.0),
                at(4.5),
            )])),
        );
        assert_eq!(transcript.speaking(), Some(two));
    }

    #[test]
    fn speaking_on_a_call_ignores_yous_segment_open_all_call() {
        let mut transcript = TrackedTranscript::new();
        // The speaker worker keeps "You" open from the first word to the last.
        transcript.apply(MIC, &segments(&[], &[segment(SpeakerId::YOU, 0.0, 5.0)]));
        transcript.apply(MIC, &words("hello there", 1.0, 1.6));
        assert_eq!(transcript.speaking(), None, "You said it and stopped");

        transcript.apply(SYSTEM, &segments(&[], &[segment(SpeakerId(0), 2.0, 3.0)]));
        assert_eq!(transcript.speaking(), Some(SpeakerId(0)));
    }

    /// Both tracks' levels from `from` to `to` seconds, each track's
    /// amplitude given by the second it is at.
    struct Tracks {
        meter: LevelMeter,
        heard: f64,
    }

    impl Tracks {
        fn new() -> Self {
            Tracks {
                meter: LevelMeter::default(),
                heard: 0.0,
            }
        }

        fn until(
            &mut self,
            to: f64,
            microphone: impl Fn(f64) -> f32,
            system: impl Fn(f64) -> f32,
        ) -> Levels {
            while self.heard < to - 1e-9 {
                let second = self.heard;
                for (kind, amplitude) in [(MIC, microphone(second)), (SYSTEM, system(second))] {
                    self.meter.hear(&AudioPacket {
                        kind,
                        start: at(second),
                        sample_rate: 16_000,
                        samples: Arc::from(vec![amplitude; 160]),
                    });
                }
                self.heard = ((second + 0.01) * 100.0).round() / 100.0;
            }
            self.meter.take()
        }
    }

    fn rows(transcript: &TrackedTranscript) -> Vec<(String, String)> {
        transcript
            .passages()
            .iter()
            .map(|p| {
                let speaker = p.speaker.map_or(String::new(), |s| s.to_string());
                (speaker, p.text())
            })
            .collect()
    }

    fn row(speaker: &str, text: &str) -> (String, String) {
        (speaker.into(), text.into())
    }

    const QUIET: fn(f64) -> f32 = |_| 0.0;

    #[test]
    fn tracks_merge_by_time_with_their_own_ids() {
        let mut transcript = TrackedTranscript::new();
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 0.0, 1.2));
        transcript.apply(SYSTEM, &words("Hello there", 0.1, 1.0));
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 1.2, 2.5));
        transcript.apply(MIC, &words("Hi", 1.5, 2.0));
        transcript.hear(&Tracks::new().until(2.5, QUIET, |s| if s < 1.0 { 0.1 } else { 0.0 }));
        assert_eq!(
            rows(&transcript),
            [row("Speaker 1", "Hello there"), row("You", "Hi")]
        );
        let ids: Vec<TurnId> = transcript.turns().iter().map(|t| t.id).collect();
        assert!(ids[0] > SYSTEM_TURNS && ids[1] < SYSTEM_TURNS, "{ids:?}");
    }

    #[test]
    fn microphone_words_over_the_other_side_wait_for_the_echo_check_then_hide_if_echo() {
        let mut tracks = Tracks::new();
        let system = |s: f64| if s < 3.0 { 0.1 } else { 0.0 };
        let mut transcript = TrackedTranscript::new();
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 0.0, 3.0));
        transcript.apply(SYSTEM, &words("we ship on friday", 0.2, 2.0));
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 0.0, 6.0));
        // The microphone heard the call: its recognizer wrote it again.
        transcript.apply(MIC, &words("we ship on friday", 0.3, 2.1));
        transcript.hear(&tracks.until(2.5, QUIET, system));
        assert_eq!(
            rows(&transcript),
            [row("Speaker 1", "we ship on friday")],
            "held while the check has too little"
        );
        transcript.hear(&tracks.until(3.7, QUIET, system));
        assert_eq!(
            rows(&transcript),
            [row("Speaker 1", "we ship on friday")],
            "echo never shows"
        );
        // The person speaks once the other side is quiet: shown at once.
        transcript.apply(MIC, &words("sounds good", 4.0, 4.6));
        transcript.hear(&tracks.until(4.8, QUIET, system));
        assert_eq!(
            rows(&transcript),
            [
                row("Speaker 1", "we ship on friday"),
                row("You", "sounds good")
            ]
        );
    }

    #[test]
    fn the_person_talking_over_the_other_side_shows_once_checked() {
        let mut tracks = Tracks::new();
        let system = |_: f64| 0.1;
        let microphone = |s: f64| if (2.0..3.0).contains(&s) { 0.3 } else { 0.0 };
        let mut transcript = TrackedTranscript::new();
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 0.0, 6.0));
        transcript.apply(SYSTEM, &words("the plan is fine", 1.0, 4.0));
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 0.0, 6.0));
        transcript.apply(MIC, &words("I disagree", 2.0, 3.0));
        transcript.hear(&tracks.until(3.5, microphone, system));
        assert_eq!(rows(&transcript), [row("Speaker 1", "the plan is fine")]);
        transcript.hear(&tracks.until(4.6, microphone, system));
        assert_eq!(
            rows(&transcript),
            [
                row("Speaker 1", "the plan is fine"),
                row("You", "I disagree")
            ]
        );
    }

    #[test]
    fn a_shown_turn_never_hides_and_echo_it_gains_later_does_not_show() {
        let mut tracks = Tracks::new();
        let system = |s: f64| if s >= 1.0 { 0.1 } else { 0.0 };
        let mut transcript = TrackedTranscript::new();
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 0.0, 6.0));
        transcript.apply(MIC, &words("okay", 0.2, 0.5));
        transcript.hear(&tracks.until(1.0, QUIET, system));
        assert_eq!(rows(&transcript), [row("You", "okay")]);
        // The other side starts; the microphone hears it straight after.
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 1.0, 3.0));
        transcript.apply(SYSTEM, &words("next item", 1.0, 1.6));
        transcript.apply(MIC, &words("next item", 0.9, 1.6));
        transcript.hear(&tracks.until(1.5, QUIET, system));
        assert_eq!(
            rows(&transcript),
            [row("You", "okay"), row("Speaker 1", "next item")]
        );
        transcript.hear(&tracks.until(3.5, QUIET, system));
        assert_eq!(
            rows(&transcript),
            [row("You", "okay"), row("Speaker 1", "next item")]
        );
        transcript.finalize_drafts();
        assert_eq!(
            rows(&transcript),
            [row("You", "okay"), row("Speaker 1", "next item")]
        );
    }

    #[test]
    fn at_stop_every_held_turn_is_judged() {
        let mut transcript = TrackedTranscript::new();
        let mut tracks = Tracks::new();
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 0.0, 2.0));
        transcript.apply(SYSTEM, &words("hello", 0.2, 0.8));
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 0.0, 2.0));
        transcript.apply(MIC, &words("hello", 0.3, 0.9));
        transcript.hear(&tracks.until(1.0, QUIET, |_| 0.1));
        assert_eq!(rows(&transcript), [row("Speaker 1", "hello")]);
        transcript.finalize_drafts();
        assert_eq!(rows(&transcript), [row("Speaker 1", "hello")]);
    }

    #[test]
    fn a_saved_call_gives_you_only_to_the_turns_that_showed() {
        let mut transcript = TrackedTranscript::new();
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 0.0, 1.2));
        transcript.apply(SYSTEM, &words("Hello there", 0.1, 1.0));
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 0.0, 3.0));
        transcript.apply(MIC, &words("Hi", 1.5, 2.0));
        transcript.hear(&Tracks::new().until(3.0, QUIET, QUIET));
        transcript.finalize_drafts();
        let state = transcript.state();
        let you: Vec<_> = state
            .segments
            .iter()
            .filter(|s| s.speaker == SpeakerId::YOU)
            .collect();
        assert_eq!(you.len(), 1);
        assert_eq!(
            (you[0].start, you[0].end),
            (at(1.5), transcript.turns()[1].end())
        );
        assert_eq!(state.turns, transcript.turns());

        let mut loaded = TrackedTranscript::new();
        loaded.load(&state);
        assert_eq!(rows(&loaded), rows(&transcript));
    }

    #[test]
    fn a_merge_moves_a_voice_on_every_track_and_in_the_saved_turns() {
        // A saved call: Speaker 1 said "Saved words".
        let mut saved = TrackedTranscript::new();
        saved.apply(SYSTEM, &speaker(SpeakerId(0), 0.0, 1.2));
        saved.apply(SYSTEM, &words("Saved words", 0.1, 1.0));
        saved.finalize_drafts();
        // Continued: the person says "Hi", then a new voice "New words".
        let mut transcript = TrackedTranscript::after(&saved.state());
        transcript.apply(MIC, &speaker(SpeakerId::YOU, 3.0, 3.6));
        transcript.apply(MIC, &words("Hi", 3.1, 3.5));
        transcript.apply(SYSTEM, &speaker(SpeakerId(1), 5.0, 6.2));
        transcript.apply(SYSTEM, &words("New words", 5.1, 6.0));
        transcript.hear(&Tracks::new().until(8.0, QUIET, QUIET));
        assert_eq!(
            rows(&transcript),
            [
                row("Speaker 1", "Saved words"),
                row("You", "Hi"),
                row("Speaker 2", "New words")
            ]
        );
        let ids: Vec<TurnId> = transcript.turns().iter().map(|t| t.id).collect();

        let remap = SpeakerRemap {
            from: SpeakerId(0),
            into: SpeakerId(1),
        };
        assert!(transcript.merge(remap));
        assert_eq!(
            rows(&transcript),
            [
                row("Speaker 2", "Saved words"),
                row("You", "Hi"),
                row("Speaker 2", "New words")
            ],
            "the saved voice's words are the new voice's"
        );
        let after: Vec<TurnId> = transcript.turns().iter().map(|t| t.id).collect();
        assert_eq!(after, ids, "every turn keeps its ID");
        assert!(
            !transcript.merge(remap),
            "a merge that holds changes nothing"
        );

        // The speaker engine's later words for the merged voice follow it.
        transcript.apply(SYSTEM, &speaker(SpeakerId(0), 9.0, 10.2));
        transcript.apply(SYSTEM, &words("Later on", 9.1, 10.0));
        assert_eq!(
            rows(&transcript).last(),
            Some(&row("Speaker 2", "Later on"))
        );

        transcript.finalize_drafts();
        let state = transcript.state();
        assert_eq!(
            state.remaps,
            [remap],
            "saved once, though every ledger has it"
        );
        let mut loaded = TrackedTranscript::new();
        loaded.load(&state);
        assert_eq!(rows(&loaded), rows(&transcript));
    }
}
