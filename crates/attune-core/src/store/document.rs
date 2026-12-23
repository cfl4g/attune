//! `meeting.json`: what a meeting package says about its meeting, version 7.
//!
//! An ID, dates, a revision that each save increments, a title, optional
//! location and context, the
//! language it was recorded in, where the meeting is in its life, the
//! transcript and the stretches of it the person corrected, the names the
//! person gave its voices, the terms it was
//! recorded with, its project, whether speaker detection was off, and the
//! engines it was made with. It
//! keeps the transcript as the ledger does (turns of timed words, the speaker
//! segments and remaps), so the final pass and any later reassembly follow
//! the ledger's rules from what is saved.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::correction::{Correction, TranscriptEdit};
use crate::date::Timestamp;
use crate::engine::{EngineEvent, SpeakerEvent};
use crate::language::Language;
use crate::ledger::{LedgerState, TranscriptLedger};
use crate::terms::Terms;
use crate::time::StreamTime;
use crate::transcript::{
    LedgerWord, MeetingId, SpeakerId, SpeakerRemap, SpeakerSegment, Stability, Turn, TurnId, Word,
};

/// What every Attune `meeting.json` says it is. It names the format, not the
/// app, and keeps the spelling every saved package has.
pub const FORMAT: &str = "attune-rs meeting";
/// The version this build writes; it reads this one and older.
///
/// - 1: the first.
/// - 2: adds `language`. A version 1 document has none and was recorded in
///   English, the only language then.
/// - 3: adds `speaker_names`, the names the person gave voices. An older
///   document has none: every voice is "Speaker N".
/// - 4: adds `terms`, the names and jargon the meeting was recognized with
///   ([`Terms`]), which its final pass takes too. An older document has
///   none.
/// - 5: adds `project`, the project the meeting is filed in, and
///   `one_voice`, set when speaker detection was off. An older document
///   has no project. Speaker detection is always on now: `one_voice` is
///   no longer written, and a document that has it reads as if it had
///   not, so its final pass finds the speakers. `engines`
///   ([`MeetingEngines`]) came later in the same version, so a build from
///   before it still reads the meeting and passes over the field (and
///   drops it if it saves the meeting); a document without it was made
///   before meetings recorded their engines.
/// - 6: adds `corrections`, the stretches of the recording whose words or
///   voices the person corrected by hand ([`crate::correction`]), which a
///   final pass in the meeting's language keeps
///   ([`MeetingDocument::set_final_transcript`]). An older document has
///   none.
/// - 7: adds `location` (one line, at most [`MAX_LOCATION`] characters) and
///   `context` (at most [`MAX_CONTEXT`] characters), what the person wrote
///   about where the meeting takes place and its background context. An
///   older document has neither.
/// - 8: adds `pinned` and `archived`.
/// - 9: adds `speaker_name_confidence`, the 0..=100 confidence score for
///   automatically assigned speaker names (absent for manual names).
pub const VERSION: u32 = 9;

/// At most this many characters in a meeting's location (one line).
pub const MAX_LOCATION: usize = 120;
/// At most this many characters in a meeting's background context.
pub const MAX_CONTEXT: usize = 2_000;

/// A meeting's editable details: its title, where it takes place (one line,
/// at most [`MAX_LOCATION`] characters) and its background context (at most
/// [`MAX_CONTEXT`] characters).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeetingDetails {
    pub title: String,
    pub location: String,
    pub context: String,
}

impl MeetingDetails {
    /// Normalizes `title`, `location` and `context` to their stored limits:
    /// `title` is trimmed, `location` becomes one line with collapsed
    /// whitespace cut to [`MAX_LOCATION`] characters, and `context` keeps
    /// line breaks (normalized to `\n`) trimmed and cut to [`MAX_CONTEXT`]
    /// characters.
    pub fn new(title: &str, location: &str, context: &str) -> Self {
        MeetingDetails {
            title: title.trim().to_string(),
            location: normalize_location(location),
            context: normalize_context(context),
        }
    }

    /// Returns a normalized copy of these details.
    pub fn normalized(&self) -> Self {
        Self::new(&self.title, &self.location, &self.context)
    }
}

/// Normalizes a location to a single line of at most [`MAX_LOCATION`]
/// characters, collapsing runs of whitespace.
pub(crate) fn normalize_location(text: &str) -> String {
    let mut out = String::new();
    let mut chars = 0;
    for word in text.split_whitespace() {
        let sep = usize::from(!out.is_empty());
        if chars + sep >= MAX_LOCATION {
            break;
        }
        if sep == 1 {
            out.push(' ');
            chars += 1;
        }
        for ch in word.chars() {
            if chars >= MAX_LOCATION {
                break;
            }
            out.push(ch);
            chars += 1;
        }
    }
    out.trim_end().to_string()
}

/// Normalizes multi-line context: converts `\r\n` and `\r` to `\n`, trims
/// outer whitespace, and cuts to [`MAX_CONTEXT`] characters.
pub(crate) fn normalize_context(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    trimmed
        .chars()
        .take(MAX_CONTEXT)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// The engines a meeting was made with, by the names `attune-asr`
/// (`SpeechModel::id`) and `attune-diar` (`Checkpoint::id`) give them: the
/// speech model that heard it live and the one that makes its final
/// transcript, and the speaker models live and after the meeting. A role
/// that did not run is absent: the live ones for an imported recording,
/// the speaker ones in a meeting recorded with speaker detection off
/// (whose final pass runs the Automatic one), the speakers after the
/// meeting on a call (it keeps its live speakers). A continued meeting
/// keeps those of its latest recording, whose final pass runs over the
/// whole of it. The final pass runs the ones named here, so a choice made
/// in Settings while a meeting records applies from the next one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingEngines {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_speech: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_speech: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_speakers: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_speakers: Option<String>,
}

/// Where a meeting is in its life, as saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Stage {
    /// Being recorded: written when the meeting starts. Found on disk with
    /// nobody holding the package's lock, the recording was interrupted.
    Recording,
    /// The recording was interrupted and no transcript was saved; the final
    /// pass recovers one from the audio.
    Interrupted,
    /// Saved at Stop with the live transcript; the final pass is to run.
    Live,
    /// The final pass replaced the live transcript.
    Final,
    /// The final pass could not run; the transcript is what was saved before.
    Failed { reason: String },
}

impl Stage {
    /// Whether the final pass is still to run.
    pub fn awaits_final_pass(&self) -> bool {
        matches!(self, Stage::Interrupted | Stage::Live)
    }
}

/// One turn as saved: its ID, its voice, and its words, all final.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedTurn {
    pub id: TurnId,
    pub speaker: Option<SpeakerId>,
    pub words: Vec<Word>,
}

impl SavedTurn {
    /// Where its first word starts.
    pub fn start(&self) -> StreamTime {
        self.words.first().map_or(StreamTime::ZERO, |w| w.start)
    }

    /// Where its last word ends.
    pub fn end(&self) -> StreamTime {
        self.words
            .iter()
            .map(|w| w.end)
            .max()
            .unwrap_or(StreamTime::ZERO)
    }
}

/// Who spoke when, as the diarizer reported it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedSpeakers {
    #[serde(default)]
    pub segments: Vec<SpeakerSegment>,
    #[serde(default)]
    pub remaps: Vec<SpeakerRemap>,
}

/// The contents of `meeting.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeetingDocument {
    /// Always [`FORMAT`].
    pub format: String,
    pub version: u32,
    pub id: MeetingId,
    /// The revision on disk; each save writes the next one. A save based on
    /// an older revision is refused, so a newer edit is never overwritten.
    pub revision: u64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Empty until the person names the meeting.
    #[serde(default)]
    pub title: String,
    /// Where the meeting takes place (one line, at most [`MAX_LOCATION`]
    /// characters). Empty before version 7.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    /// Background context for the meeting (at most [`MAX_CONTEXT`]
    /// characters). Empty before version 7.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context: String,
    /// What the meeting was recorded in, which picks its final pass's model.
    /// English in a version 1 document.
    #[serde(default)]
    pub language: Language,
    pub stage: Stage,
    #[serde(default)]
    pub turns: Vec<SavedTurn>,
    #[serde(default)]
    pub speakers: SavedSpeakers,
    /// The names the person gave voices; a voice without one is
    /// "Speaker N". Empty before
    /// version 3.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub speaker_names: BTreeMap<SpeakerId, String>,
    /// Confidence (0..=100) for automatically assigned speaker names; absent
    /// for manually named speakers. Empty before version 9.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub speaker_name_confidence: BTreeMap<SpeakerId, u8>,
    /// The terms recognition was given, live and in the final pass. Empty
    /// before version 4.
    #[serde(default, skip_serializing_if = "Terms::is_empty")]
    pub terms: Terms,
    /// The project the meeting is filed in ([`crate::projects::Project`]),
    /// by ID; the package never moves. None before version 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<uuid::Uuid>,
    /// The engines it was made with; `None` for a meeting made before
    /// meetings recorded them, or a loaded transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engines: Option<MeetingEngines>,
    /// Where the person corrected the transcript, in the meeting's
    /// language: one entry per correction saved, in the order saved. None
    /// before version 6.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corrections: Vec<Correction>,
    /// Pinned to the top of the sidebar. False before version 8.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Archived out of Recents and Projects while remaining searchable. False
    /// before version 8.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl MeetingDocument {
    /// A new meeting's document, not yet saved (revision 0).
    pub fn new(id: MeetingId, created_at: Timestamp, language: Language) -> Self {
        MeetingDocument {
            format: FORMAT.to_string(),
            version: VERSION,
            id,
            revision: 0,
            created_at,
            updated_at: created_at,
            title: String::new(),
            location: String::new(),
            context: String::new(),
            language,
            stage: Stage::Recording,
            turns: Vec::new(),
            speakers: SavedSpeakers::default(),
            speaker_names: BTreeMap::new(),
            speaker_name_confidence: BTreeMap::new(),
            terms: Terms::default(),
            project: None,
            engines: None,
            corrections: Vec::new(),
            pinned: false,
            archived: false,
        }
    }

    /// The meeting's editable details as kept in this document.
    pub fn details(&self) -> MeetingDetails {
        MeetingDetails {
            title: self.title.clone(),
            location: self.location.clone(),
            context: self.context.clone(),
        }
    }

    /// Sets the meeting's title, location and context (normalized to their
    /// limits). Returns whether anything changed.
    pub fn set_details(&mut self, details: &MeetingDetails) -> bool {
        let normalized = details.normalized();
        if self.title == normalized.title
            && self.location == normalized.location
            && self.context == normalized.context
        {
            return false;
        }
        self.title = normalized.title;
        self.location = normalized.location;
        self.context = normalized.context;
        true
    }

    /// Normalizes `location` and `context` to their limits (at load or save).
    pub(crate) fn normalize_details(&mut self) {
        self.location = normalize_location(&self.location);
        self.context = normalize_context(&self.context);
    }

    /// Names voice `speaker`: the name is
    /// trimmed, and an empty one takes the name away, so the voice is
    /// "Speaker N" again. Any manual edit clears automatic-naming confidence.
    pub fn rename_speaker(&mut self, speaker: SpeakerId, name: &str) {
        crate::speakers::rename(&mut self.speaker_names, speaker, name);
        self.speaker_name_confidence.remove(&speaker);
    }

    /// Automatically names voice `speaker` with `confidence` (0..=100) unless
    /// it is `You`, was manually named, or already has an automatic name with
    /// at least as high confidence. Returns whether the document changed.
    pub fn auto_rename_speaker(&mut self, speaker: SpeakerId, name: &str, confidence: u8) -> bool {
        if speaker == SpeakerId::YOU {
            return false;
        }
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let confidence = confidence.min(100);
        if self.speaker_names.contains_key(&speaker) {
            match self.speaker_name_confidence.get(&speaker).copied() {
                None => return false, // manually named
                Some(existing) if existing >= confidence => return false,
                Some(_) => {}
            }
        }
        crate::speakers::rename(&mut self.speaker_names, speaker, trimmed);
        if self.speaker_names.contains_key(&speaker) {
            self.speaker_name_confidence.insert(speaker, confidence);
            true
        } else {
            false
        }
    }

    /// Applies verified post-meeting automatic speaker names for `eligible`
    /// voices: a checked post-meeting name may replace an earlier live
    /// auto-name regardless of confidence. A live auto-name on a speaker
    /// omitted from `names` is kept unless a checked post-meeting name gives
    /// that same name (case-insensitively) to another speaker. Never modifies
    /// `You` or manually named speakers, and never assigns a name already held
    /// by a manually named speaker. Returns whether the document changed.
    pub fn replace_auto_speaker_names(
        &mut self,
        eligible: &[SpeakerId],
        names: &[(SpeakerId, String, u8)],
    ) -> bool {
        let manual_names: HashSet<String> = self
            .speaker_names
            .iter()
            .filter(|(id, _)| {
                **id == SpeakerId::YOU || !self.speaker_name_confidence.contains_key(id)
            })
            .map(|(_, name)| name.trim().to_lowercase())
            .collect();

        let eligible_set: HashSet<SpeakerId> = eligible.iter().copied().collect();
        let mut proposed: HashMap<SpeakerId, (&str, u8)> = HashMap::new();
        for (speaker, name, confidence) in names {
            if *speaker == SpeakerId::YOU || !eligible_set.contains(speaker) {
                continue;
            }
            let manually_named = self.speaker_names.contains_key(speaker)
                && !self.speaker_name_confidence.contains_key(speaker);
            if manually_named {
                continue;
            }
            let trimmed = name.trim();
            if trimmed.is_empty() || manual_names.contains(&trimmed.to_lowercase()) {
                continue;
            }
            proposed.insert(*speaker, (trimmed, (*confidence).min(100)));
        }

        let claimed_names: HashSet<String> = proposed
            .values()
            .map(|(name, _)| name.to_lowercase())
            .collect();

        let mut changed = false;
        for &speaker in eligible {
            if speaker == SpeakerId::YOU {
                continue;
            }
            let manually_named = self.speaker_names.contains_key(&speaker)
                && !self.speaker_name_confidence.contains_key(&speaker);
            if manually_named {
                continue;
            }
            if let Some(&(trimmed, confidence)) = proposed.get(&speaker) {
                let prev_name = self.speaker_names.get(&speaker).cloned();
                let prev_conf = self.speaker_name_confidence.get(&speaker).copied();
                crate::speakers::rename(&mut self.speaker_names, speaker, trimmed);
                if let Some(saved_name) = self.speaker_names.get(&speaker) {
                    self.speaker_name_confidence.insert(speaker, confidence);
                    if prev_name.as_deref() != Some(saved_name.as_str())
                        || prev_conf != Some(confidence)
                    {
                        changed = true;
                    }
                }
            } else if let Some(existing) = self.speaker_names.get(&speaker)
                && claimed_names.contains(&existing.trim().to_lowercase())
            {
                // Another speaker received this checked post-meeting name:
                // clear the colliding stale live auto-name.
                self.speaker_names.remove(&speaker);
                self.speaker_name_confidence.remove(&speaker);
                changed = true;
            }
        }
        changed
    }

    /// The person says `from` and `into` are one voice: every word of
    /// `from` becomes `into`'s, the turns
    /// are assembled again by the ledger's rules (a merge, as a diarizer's
    /// remap, keeps each turn's ID where it can), and `into` keeps its own
    /// name. Returns false, changing nothing, when either voice does not
    /// speak in the meeting or they are the same voice.
    pub fn merge_speakers(&mut self, from: SpeakerId, into: SpeakerId) -> bool {
        let speaks = |voice| self.turns.iter().any(|turn| turn.speaker == Some(voice));
        if from == into || !speaks(from) || !speaks(into) {
            return false;
        }
        let mut ledger = TranscriptLedger::new();
        ledger.load(&self.transcript());
        ledger.apply(&EngineEvent::Speaker(SpeakerEvent::Remap(SpeakerRemap {
            from,
            into,
        })));
        self.set_transcript(&ledger.state());
        self.speaker_names.remove(&from);
        self.speaker_name_confidence.remove(&from);
        true
    }

    /// Takes the transcript from a ledger's state. Draft words are saved as
    /// final: a saved meeting's audio has ended.
    pub fn set_transcript(&mut self, state: &LedgerState) {
        self.turns = state
            .turns
            .iter()
            .map(|turn| SavedTurn {
                id: turn.id,
                speaker: turn.speaker,
                words: turn.words.iter().map(|w| w.word.clone()).collect(),
            })
            .collect();
        self.speakers = SavedSpeakers {
            segments: state.segments.clone(),
            remaps: state.remaps.clone(),
        };
    }

    /// Takes the final pass's transcript, keeping the person's corrections:
    /// over each corrected stretch ([`Self::corrections`]) the turns stay as
    /// they are (words, voice and ID, and no words where the person deleted
    /// them), and the pass's words that share its time are dropped; the
    /// pass's words elsewhere and its speaker segments replace the rest. A
    /// turn a corrected stretch cuts is split around it, a later part
    /// taking a new ID, so turns stay in time order. Only a pass in the
    /// language the corrections were made in finds any: changing the
    /// language takes them away ([`set_language`](Self::set_language)).
    pub fn set_final_transcript(&mut self, state: &LedgerState) {
        let before = std::mem::take(&mut self.turns);
        self.set_transcript(state);
        if self.corrections.is_empty() {
            return;
        }
        // The corrected stretches, joined where they overlap.
        let mut spans: Vec<Correction> = self.corrections.clone();
        spans.sort_by_key(|span| span.start);
        let mut merged: Vec<Correction> = Vec::new();
        for span in spans {
            match merged.last_mut() {
                Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
                _ => merged.push(span),
            }
        }
        let covered = |word: &Word| merged.iter().any(|span| span.covers(word));
        // Which stretch a word starts after: a part of a turn never spans
        // two, so the pass's words and the kept ones never interleave.
        let region = |word: &Word| merged.partition_point(|span| span.start <= word.start);
        let mut next_id = before
            .iter()
            .chain(&self.turns)
            .map(|turn| turn.id.0)
            .max()
            .unwrap_or(0);
        let mut used: HashSet<TurnId> = HashSet::new();
        let mut turns = Vec::new();
        let kept = before.into_iter().map(|turn| (turn, true));
        let passed = std::mem::take(&mut self.turns)
            .into_iter()
            .map(|turn| (turn, false));
        // The kept turns first, so they keep their IDs.
        for (turn, keep) in kept.chain(passed) {
            let mut part: Option<SavedTurn> = None;
            for word in turn.words {
                if covered(&word) != keep {
                    turns.extend(part.take());
                    continue;
                }
                if part
                    .as_ref()
                    .and_then(|p| p.words.last())
                    .is_some_and(|last| region(last) != region(&word))
                {
                    turns.extend(part.take());
                }
                part.get_or_insert_with(|| {
                    let id = if used.insert(turn.id) {
                        turn.id
                    } else {
                        next_id += 1;
                        TurnId(next_id)
                    };
                    SavedTurn {
                        id,
                        speaker: turn.speaker,
                        words: Vec::new(),
                    }
                })
                .words
                .push(word);
            }
            turns.extend(part);
        }
        turns.sort_by_key(SavedTurn::start);
        self.turns = turns;
    }

    /// Records the meeting in `language` from now on, as Transcribe Again
    /// and Continue in another language do before its next final pass. A
    /// correction belongs to the language it was made in: when the
    /// language changes the corrections are forgotten, so that pass
    /// replaces the corrected words too.
    pub fn set_language(&mut self, language: Language) {
        if self.language != language {
            self.corrections.clear();
        }
        self.language = language;
    }

    /// Replaces the turns `edit.seen` with `edit.turns`, keeps the turns in
    /// time order, and records the stretch corrected (an undo takes its
    /// record back). Returns false, changing nothing, unless every turn in
    /// `seen` is in the meeting exactly as seen, its voice and words: a
    /// correction is made only to the transcript the person corrected. The
    /// new turns may take only IDs of the turns they replace, so no other
    /// turn's ID is taken.
    pub fn edit_transcript(&mut self, edit: &TranscriptEdit) -> bool {
        let found = edit
            .seen
            .iter()
            .all(|seen| self.turns.iter().any(|turn| turn == seen));
        let own_ids = edit
            .turns
            .iter()
            .all(|turn| edit.seen.iter().any(|seen| seen.id == turn.id));
        let Some(span) = edit.span() else {
            return false;
        };
        if !found || !own_ids {
            return false;
        }
        self.turns.retain(|turn| !edit.seen.contains(turn));
        self.turns.extend(edit.turns.iter().cloned());
        self.turns.sort_by_key(SavedTurn::start);
        if edit.undo {
            if let Some(at) = self.corrections.iter().rposition(|c| *c == span) {
                self.corrections.remove(at);
            }
        } else {
            self.corrections.push(span);
        }
        true
    }

    /// The transcript as a ledger loads it ([`crate::ledger::TranscriptLedger::load`]).
    pub fn transcript(&self) -> LedgerState {
        LedgerState {
            turns: self
                .turns
                .iter()
                .map(|turn| Turn {
                    id: turn.id,
                    speaker: turn.speaker,
                    words: turn
                        .words
                        .iter()
                        .map(|word| LedgerWord {
                            word: word.clone(),
                            stability: Stability::Final,
                        })
                        .collect(),
                })
                .collect(),
            segments: self.speakers.segments.clone(),
            remaps: self.speakers.remaps.clone(),
        }
    }

    /// Where the last word ends: the meeting's length as the library shows
    /// it.
    pub fn duration(&self) -> StreamTime {
        self.turns
            .iter()
            .flat_map(|turn| turn.words.iter().map(|word| word.end))
            .max()
            .unwrap_or(StreamTime::ZERO)
    }
}

/// The two fields read before the rest, so a newer file is refused with a
/// clear reason instead of a parse error.
#[derive(Deserialize)]
pub(super) struct Header {
    pub format: String,
    pub version: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_document() -> MeetingDocument {
        MeetingDocument::new(
            MeetingId::new(),
            Timestamp::from_unix(1_762_610_592),
            Language::English,
        )
    }

    #[test]
    fn replace_auto_speaker_names_supersedes_live_guesses_and_protects_manual_names() {
        let mut doc = empty_document();
        // Live pass guessed:
        // - Speaker 1 = Sarah (95) -> will be replaced by checked David (85)
        // - Speaker 2 = Marcus (90) -> omitted from post-meeting, no collision -> kept
        // - Speaker 4 = David (92) -> omitted from post-meeting, collides with Speaker 1's David -> cleared
        // User manually named Speaker 3 = Elena.
        assert!(doc.auto_rename_speaker(SpeakerId(0), "Sarah", 95));
        assert!(doc.auto_rename_speaker(SpeakerId(1), "Marcus", 90));
        doc.rename_speaker(SpeakerId(2), "Elena");
        assert!(doc.auto_rename_speaker(SpeakerId(3), "David", 92));

        let eligible = vec![
            SpeakerId(0),
            SpeakerId(1),
            SpeakerId(2),
            SpeakerId(3),
            SpeakerId(4),
        ];
        let post_names = vec![
            (SpeakerId(0), "David".into(), 85),
            (SpeakerId(2), "Wrong".into(), 99),
            (SpeakerId(4), "elena".into(), 92),
            (SpeakerId::YOU, "Alex".into(), 95),
        ];
        assert!(doc.replace_auto_speaker_names(&eligible, &post_names));

        assert_eq!(
            doc.speaker_names.get(&SpeakerId(0)).map(String::as_str),
            Some("David"),
            "checked post-meeting result supersedes higher-confidence live auto-name"
        );
        assert_eq!(doc.speaker_name_confidence.get(&SpeakerId(0)), Some(&85));

        assert_eq!(
            doc.speaker_names.get(&SpeakerId(1)).map(String::as_str),
            Some("Marcus"),
            "unmentioned live auto-name without collision is preserved"
        );
        assert_eq!(doc.speaker_name_confidence.get(&SpeakerId(1)), Some(&90));

        assert!(
            !doc.speaker_names.contains_key(&SpeakerId(3)),
            "stale live auto-name colliding with a checked name on another speaker is cleared"
        );
        assert!(!doc.speaker_name_confidence.contains_key(&SpeakerId(3)));

        assert_eq!(
            doc.speaker_names.get(&SpeakerId(2)).map(String::as_str),
            Some("Elena"),
            "manually named speaker is never overwritten"
        );
        assert!(
            !doc.speaker_name_confidence.contains_key(&SpeakerId(2)),
            "manually named speaker keeps no auto-confidence entry"
        );

        assert!(
            !doc.speaker_names.contains_key(&SpeakerId(4)),
            "name colliding with a manually named speaker is rejected"
        );
        assert!(!doc.speaker_names.contains_key(&SpeakerId::YOU));
    }
}
