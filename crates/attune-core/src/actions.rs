//! Tracked actions: one durable local list across every meeting, separate
//! from each meeting's `outcomes.json`.
//!
//! Each [`TrackedAction`] has a stable [`ActionId`] and zero or more
//! [`ActionSource`] links back to meetings (each keeping the source passage
//! times when known and a snapshot of the meeting's title and start time so
//! removing a meeting never leaves a dead link).
//!
//! Storage lives in `<meetings>/.actions/actions.json` behind an exclusive
//! lock (`active.lock`), written atomically through a synced temporary file
//! and directory sync ([`crate::store::write_atomically`]). Every write
//! reloads the current file first; a damaged file or one saved by a newer
//! version of Attune is never silently overwritten.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::date::{Day, Timestamp};
use crate::meeting::SavedMeeting;
use crate::outcomes::{Due, Outcome, OutcomeId};
use crate::speakers::with_names;
use crate::store::{self, StoreError};
use crate::time::StreamTime;
use crate::transcript::MeetingId;

/// Hidden folder inside the meetings root holding the actions store.
pub const FOLDER: &str = ".actions";
/// File name of the versioned actions store.
pub const FILE: &str = "actions.json";
/// Format identifier recorded in every `actions.json`.
pub const FORMAT: &str = "attune-rs actions";
/// Current format version written by this build.
/// - 1: tracked actions (`actions`).
/// - 2: adds `dismissed` review items (`DismissedOutcome`). Written as version
///   1 while `dismissed` is empty (identical to v1 on disk) and version 2 once
///   any dismissal is present, so older builds (such as 0.0.12, which ignore
///   unknown fields in version 1) refuse to overwrite version 2 and never
///   silently drop dismissed items.
pub const VERSION: u32 = 2;

/// Serializes writes to the actions store within this process.
static ACTIONS_WRITE: Mutex<()> = Mutex::new(());

/// Stable identifier of one tracked action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionId(pub Uuid);

impl ActionId {
    pub fn new() -> Self {
        ActionId(Uuid::new_v4())
    }
}

impl Default for ActionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable identifier of one dismissed review item, used for undo and restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DismissId(pub Uuid);

impl DismissId {
    pub fn new() -> Self {
        DismissId(Uuid::new_v4())
    }
}

impl Default for DismissId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DismissId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An extracted meeting action item the person dismissed from "To review".
///
/// Kept in `actions.json` rather than the meeting's `outcomes.json` so
/// read-only Swift meetings can be dismissed too and dismissing never removes
/// the outcome from the meeting's own Follow-up tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissedOutcome {
    pub id: DismissId,
    pub meeting: MeetingId,
    /// Snapshot of the meeting's title when dismissed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub meeting_title: String,
    /// Persistent ID of the outcome when known (stamped on writable Attune meetings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_id: Option<OutcomeId>,
    /// Display title (with speaker names resolved) shown in undo/restore UI.
    pub title: String,
    /// Snapshot of the extracted owner when dismissed (resolved to names).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Stream times of the cited passages in that meeting, sorted and deduped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<StreamTime>,
    /// Normalized titles of the outcome when dismissed (raw, suggested, resolved).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_titles: Vec<String>,
    pub dismissed_at: Timestamp,
}

impl DismissedOutcome {
    fn matches_titles(&self, candidates: &[String]) -> bool {
        candidates
            .iter()
            .any(|candidate| self.matched_titles.iter().any(|t| t == candidate))
    }
}

/// Payload for dismissing an extracted meeting action item from "To review".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DismissOutcome {
    pub id: DismissId,
    pub meeting: MeetingId,
    pub meeting_title: String,
    pub outcome_id: Option<OutcomeId>,
    pub title: String,
    pub owner: Option<String>,
    pub evidence: Vec<StreamTime>,
    pub matched_titles: Vec<String>,
}

impl DismissOutcome {
    /// Builds a dismissal payload from a saved meeting and one of its action
    /// items, resolving speaker references `{P1}` to their current names.
    pub fn from_meeting(meeting: &SavedMeeting, outcome: &Outcome) -> Self {
        let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let title = named(&outcome.title).trim().to_string();
        let owner = clean_owner(outcome.owner.as_deref().map(named));
        let mut matched_titles = Vec::new();
        push_unique_title(&mut matched_titles, &outcome.title);
        if let Some(suggested) = &outcome.suggested_title {
            push_unique_title(&mut matched_titles, suggested);
        }
        push_unique_title(&mut matched_titles, &title);
        DismissOutcome {
            id: DismissId::new(),
            meeting: meeting.id,
            meeting_title: meeting.title.clone(),
            outcome_id: outcome.id,
            title,
            owner,
            evidence: sorted_evidence(&outcome.evidence),
            matched_titles,
        }
    }
}

/// Both halves stored in `actions.json`: tracked actions and dismissed review items.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionsData {
    pub actions: Vec<TrackedAction>,
    pub dismissed: Vec<DismissedOutcome>,
}

/// Normalizes an outcome title for case-insensitive matching within a meeting.
pub fn normalize_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A link from a tracked action back to a meeting that raised or mentioned it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSource {
    pub meeting: MeetingId,
    /// Snapshot of the meeting's title when linked, shown if the meeting is
    /// later removed.
    pub meeting_title: String,
    /// Snapshot of when the meeting started.
    pub meeting_at: Timestamp,
    /// Persistent IDs of the meeting's outcomes linked to this tracked action.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outcome_ids: Vec<OutcomeId>,
    /// Snapshot of the extracted owner when linked (resolved to names), kept
    /// separate from edits to the tracked action for legacy matching and
    /// disambiguation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Stream times of the cited passages in that meeting, in meeting order.
    /// Empty when the action had no passage timestamp (e.g. an after-meeting note).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<StreamTime>,
    /// Normalized titles of extracted outcomes in this meeting that refer to
    /// this tracked action, used for legacy meetings without outcome IDs and
    /// ambiguous-duplicate detection on regeneration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_titles: Vec<String>,
    pub linked_at: Timestamp,
}

impl ActionSource {
    /// Builds a source link for an extracted outcome in `meeting`.
    pub fn from_outcome(meeting: &SavedMeeting, outcome: &Outcome, linked_at: Timestamp) -> Self {
        let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let mut matched_titles = Vec::new();
        push_unique_title(&mut matched_titles, &outcome.title);
        if let Some(suggested) = &outcome.suggested_title {
            push_unique_title(&mut matched_titles, suggested);
        }
        let resolved = named(&outcome.title);
        push_unique_title(&mut matched_titles, &resolved);
        let owner = clean_owner(outcome.owner.as_deref().map(named));
        ActionSource {
            meeting: meeting.id,
            meeting_title: meeting.title.clone(),
            meeting_at: meeting.created_at,
            outcome_ids: outcome.id.into_iter().collect(),
            owner,
            evidence: outcome.evidence.clone(),
            matched_titles,
            linked_at,
        }
    }

    /// Display title fallback when the meeting is no longer in the library.
    pub fn display_meeting_title(&self) -> &str {
        if self.meeting_title.trim().is_empty() {
            "Untitled meeting"
        } else {
            &self.meeting_title
        }
    }

    /// Merges additional outcome IDs, evidence times and matched titles from the same meeting.
    fn merge_from(&mut self, other: &ActionSource) {
        if !other.meeting_title.trim().is_empty() {
            self.meeting_title = other.meeting_title.clone();
        }
        for &id in &other.outcome_ids {
            if !self.outcome_ids.contains(&id) {
                self.outcome_ids.push(id);
            }
        }
        if self.owner.is_none() {
            self.owner = other.owner.clone();
        }
        for &time in &other.evidence {
            if !self.evidence.contains(&time) {
                self.evidence.push(time);
            }
        }
        self.evidence.sort();
        for title in &other.matched_titles {
            push_unique_title(&mut self.matched_titles, title);
        }
    }

    fn matches_titles(&self, candidates: &[String]) -> bool {
        candidates
            .iter()
            .any(|candidate| self.matched_titles.iter().any(|t| t == candidate))
    }
}

/// One durable action in the master actions list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedAction {
    pub id: ActionId,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(flatten)]
    pub due: Option<Due>,
    /// Local calendar day of the meeting where a [`Due::Said`] phrase was spoken,
    /// so relative phrases keep resolving to the right date even if that meeting
    /// is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_reference_day: Option<Day>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ActionSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_to_reminders: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
}

impl TrackedAction {
    /// Resolves the due date against `due_reference_day` (or `fallback` if none).
    pub fn due_day(&self, fallback: Day) -> Option<Day> {
        let anchor = self.due_reference_day.unwrap_or(fallback);
        self.due.as_ref()?.day(anchor)
    }

    /// Whether this action links to `meeting`.
    pub fn has_meeting(&self, meeting: MeetingId) -> bool {
        self.sources.iter().any(|s| s.meeting == meeting)
    }

    /// Whether `meeting` is the only source linked to this action.
    pub fn is_sole_source(&self, meeting: MeetingId) -> bool {
        !self.sources.is_empty() && self.sources.iter().all(|s| s.meeting == meeting)
    }

    /// The source link for `meeting`, if any.
    pub fn source_for(&self, meeting: MeetingId) -> Option<&ActionSource> {
        self.sources.iter().find(|s| s.meeting == meeting)
    }

    /// Converts this tracked action into an [`Outcome`] view for meeting-level
    /// surfaces (Reminders export, carry-over, summary listing), using `meeting`'s
    /// evidence times when linked.
    pub fn as_outcome_for(&self, meeting: MeetingId) -> Outcome {
        let source = self.source_for(meeting);
        let id = source.and_then(|s| s.outcome_ids.first().copied());
        let evidence = source.map(|s| s.evidence.clone()).unwrap_or_default();
        Outcome {
            id,
            kind: crate::outcomes::OutcomeKind::ActionItem,
            title: self.title.clone(),
            owner: self.owner.clone(),
            due: self.due.clone(),
            evidence,
            done: self.done,
            removed: false,
            edited: true,
            suggested_title: None,
            suggested_kind: None,
            sent_to_reminders: self.sent_to_reminders,
        }
    }
}

/// How one extracted meeting action item relates to the durable tracked
/// actions for that meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutcomeResolution<'a> {
    /// Definitely the same action: linked by persistent [`OutcomeId`], or
    /// matched unambiguously one-to-one on regeneration or legacy data.
    Tracked(&'a TrackedAction),
    /// Ambiguous overlap with one or more existing tracked actions in this
    /// meeting (for example one passage yielding two actions, or only the
    /// title or only part of the evidence agreeing). Must not be merged
    /// automatically or silently offered as new.
    Ambiguous(Vec<&'a TrackedAction>),
    /// Clearly distinct from every tracked action in this meeting.
    Untracked,
}

/// Full resolution of a meeting's extracted action items against every tracked
/// action linked to that meeting.
#[derive(Clone, Debug)]
pub struct MeetingResolution<'a> {
    /// One entry per extracted action item, in the same order.
    pub outcomes: Vec<OutcomeResolution<'a>>,
    /// Tracked actions linked to this meeting that did not match any extracted
    /// outcome (e.g. omitted on regeneration or linked manually). Always kept
    /// visible so regeneration never hides a tracked action.
    pub unmatched_tracked: Vec<&'a TrackedAction>,
}

fn sorted_evidence(evidence: &[StreamTime]) -> Vec<StreamTime> {
    let mut out = evidence.to_vec();
    out.sort();
    out.dedup();
    out
}

fn ev_overlaps(a: &[StreamTime], b: &[StreamTime]) -> bool {
    !a.is_empty() && !b.is_empty() && a.iter().any(|t| b.contains(t))
}

fn owners_conflict(a: Option<&str>, b: Option<&str>) -> bool {
    match (
        a.map(normalize_title).filter(|s| !s.is_empty()),
        b.map(normalize_title).filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// True when both sides carry persistent [`OutcomeId`]s and they disagree.
fn outcome_id_conflicts(a: Option<OutcomeId>, b: Option<OutcomeId>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

/// True when `outcome_id` is present and `source_ids` is non-empty without
/// containing `outcome_id`.
fn source_ids_conflict(outcome_id: Option<OutcomeId>, source_ids: &[OutcomeId]) -> bool {
    matches!(outcome_id, Some(id) if !source_ids.is_empty() && !source_ids.contains(&id))
}

/// Resolves every extracted action item in `meeting` against `actions`.
///
/// 1. Matches persistent [`OutcomeId`]s directly (no text matching).
/// 2. Matches remaining items unambiguously one-to-one when:
///    - (2a) normalized title, exact evidence set, and compatible owner all
///      agree uniquely on both sides, or
///    - (2b) exact non-empty evidence set and compatible owner agree and no
///      other extracted or tracked action for the meeting touches any of those
///      passages (covering reworded regeneration).
/// 3. Flags any remaining unmatched extracted item whose evidence overlaps an
///    unmatched tracked action — or whose title agrees with a compatible owner
///    — as [`OutcomeResolution::Ambiguous`] instead of auto-merging or silently
///    offering it as new.
pub fn resolve_meeting_outcomes<'a>(
    actions: &'a [TrackedAction],
    meeting: MeetingId,
    extracted: &[Outcome],
    resolve_speaker: impl Fn(&str) -> String,
) -> MeetingResolution<'a> {
    let meeting_actions: Vec<(&'a TrackedAction, &'a ActionSource)> = actions
        .iter()
        .filter_map(|a| a.source_for(meeting).map(|s| (a, s)))
        .collect();

    if extracted.is_empty() {
        return MeetingResolution {
            outcomes: Vec::new(),
            unmatched_tracked: meeting_actions.into_iter().map(|(a, _)| a).collect(),
        };
    }

    let e_titles: Vec<Vec<String>> = extracted
        .iter()
        .map(|o| {
            let mut list = outcome_title_candidates(o);
            let resolved = resolve_speaker(&o.title);
            push_unique_title(&mut list, &resolved);
            list
        })
        .collect();
    let e_owners: Vec<Option<String>> = extracted
        .iter()
        .map(|o| clean_owner(o.owner.as_deref().map(&resolve_speaker)))
        .collect();
    let e_ev: Vec<Vec<StreamTime>> = extracted
        .iter()
        .map(|o| sorted_evidence(&o.evidence))
        .collect();

    let t_owners: Vec<Option<String>> = meeting_actions
        .iter()
        .map(|(a, s)| {
            s.owner
                .clone()
                .or_else(|| a.owner.clone())
                .map(|o| resolve_speaker(&o))
        })
        .collect();
    let t_ev: Vec<Vec<StreamTime>> = meeting_actions
        .iter()
        .map(|(_, s)| sorted_evidence(&s.evidence))
        .collect();

    let mut resolved: Vec<Option<OutcomeResolution<'a>>> = vec![None; extracted.len()];
    let mut t_matched = vec![false; meeting_actions.len()];

    // Stage 1: persistent OutcomeId exact match.
    for (ei, outcome) in extracted.iter().enumerate() {
        let Some(oid) = outcome.id else {
            continue;
        };
        if let Some((ti, (action, _))) = meeting_actions
            .iter()
            .enumerate()
            .find(|(_, (_, s))| s.outcome_ids.contains(&oid))
        {
            resolved[ei] = Some(OutcomeResolution::Tracked(action));
            t_matched[ti] = true;
        }
    }

    let present_ids: Vec<OutcomeId> = extracted.iter().filter_map(|o| o.id).collect();
    let t_has_present_id: Vec<bool> = meeting_actions
        .iter()
        .map(|(_, s)| s.outcome_ids.iter().any(|id| present_ids.contains(id)))
        .collect();

    // Stage 2a: exact (title, evidence, compatible owner) strictly 1-to-1 among unmatched.
    // A recorded OutcomeId only blocks field fallback when that ID still belongs to an
    // outcome currently in the meeting; a stale ID (e.g. an item omitted in one summary
    // version and rediscovered with a fresh ID in a later version) may match by fields.
    let mut exact_pairs = Vec::new();
    for ei in 0..extracted.len() {
        if resolved[ei].is_some() {
            continue;
        }
        for ti in 0..meeting_actions.len() {
            if t_matched[ti] || t_has_present_id[ti] {
                continue;
            }
            let (_, source) = meeting_actions[ti];
            if source.matches_titles(&e_titles[ei])
                && e_ev[ei] == t_ev[ti]
                && !owners_conflict(e_owners[ei].as_deref(), t_owners[ti].as_deref())
            {
                exact_pairs.push((ei, ti));
            }
        }
    }
    for &(ei, ti) in &exact_pairs {
        let e_deg = exact_pairs.iter().filter(|&&(e, _)| e == ei).count();
        let t_deg = exact_pairs.iter().filter(|&&(_, t)| t == ti).count();
        if e_deg == 1 && t_deg == 1 {
            resolved[ei] = Some(OutcomeResolution::Tracked(meeting_actions[ti].0));
            t_matched[ti] = true;
        }
    }

    // Stage 2b: unambiguous 1-to-1 reworded match on exact same non-empty evidence
    // with compatible owners, when no other extracted or tracked action touches those passages.
    for ei in 0..extracted.len() {
        if resolved[ei].is_some() || e_ev[ei].is_empty() {
            continue;
        }
        let extracted_touching = (0..extracted.len())
            .filter(|&k| ev_overlaps(&e_ev[k], &e_ev[ei]))
            .count();
        if extracted_touching != 1 {
            continue;
        }
        let tracked_touching: Vec<usize> = (0..meeting_actions.len())
            .filter(|&k| ev_overlaps(&t_ev[k], &e_ev[ei]))
            .collect();
        if tracked_touching.len() != 1 {
            continue;
        }
        let ti = tracked_touching[0];
        if t_matched[ti] || t_has_present_id[ti] {
            continue;
        }
        if e_ev[ei] == t_ev[ti]
            && !owners_conflict(e_owners[ei].as_deref(), t_owners[ti].as_deref())
        {
            // Never match on evidence alone if either side's title matches a
            // different tracked action or extracted outcome in this meeting
            // (e.g. citations swapped on regeneration).
            let extracted_title_matches_other_tracked = (0..meeting_actions.len()).any(|k| {
                if k == ti {
                    return false;
                }
                let (other_action, other_source) = meeting_actions[k];
                let other_title = normalize_title(&other_action.title);
                other_source.matches_titles(&e_titles[ei])
                    || (!other_title.is_empty() && e_titles[ei].contains(&other_title))
            });
            let (action, source) = meeting_actions[ti];
            let tracked_title = normalize_title(&action.title);
            let tracked_title_matches_other_extracted = (0..extracted.len()).any(|k| {
                k != ei
                    && (source.matches_titles(&e_titles[k])
                        || (!tracked_title.is_empty() && e_titles[k].contains(&tracked_title)))
            });
            if !extracted_title_matches_other_tracked && !tracked_title_matches_other_extracted {
                resolved[ei] = Some(OutcomeResolution::Tracked(action));
                t_matched[ti] = true;
            }
        }
    }

    // Stage 3: detect ambiguous overlap against still-unmatched tracked actions.
    let outcomes = resolved
        .into_iter()
        .enumerate()
        .map(|(ei, existing)| {
            if let Some(res) = existing {
                return res;
            }
            let mut candidates = Vec::new();
            for ti in 0..meeting_actions.len() {
                if t_matched[ti] {
                    continue;
                }
                let (action, source) = meeting_actions[ti];
                let overlaps = ev_overlaps(&e_ev[ei], &t_ev[ti]);
                let title_only = source.matches_titles(&e_titles[ei])
                    && !owners_conflict(e_owners[ei].as_deref(), t_owners[ti].as_deref());
                if overlaps || title_only {
                    candidates.push(action);
                }
            }
            if candidates.is_empty() {
                OutcomeResolution::Untracked
            } else {
                OutcomeResolution::Ambiguous(candidates)
            }
        })
        .collect();

    let unmatched_tracked = meeting_actions
        .into_iter()
        .enumerate()
        .filter_map(|(ti, (action, _))| (!t_matched[ti]).then_some(action))
        .collect();

    MeetingResolution {
        outcomes,
        unmatched_tracked,
    }
}

/// Matches extracted action items in `meeting` against `dismissed` entries for
/// that meeting, returning `Some(entry)` ONLY when an extracted item is
/// definitely the same one that was dismissed:
///
/// 1. Persistent [`OutcomeId`] exact match.
/// 2. Strict 1-to-1 exact match on `(matched_titles, evidence, compatible owner)`.
/// 3. Strict 1-to-1 reworded match on exact same non-empty evidence set with
///    compatible owner when no other extracted, dismissed, or tracked action for
///    the meeting touches those passages and no title swaps with another item.
///
/// Ambiguous overlaps (e.g. a single passage splitting into two actions or
/// swapped citations on regeneration) return `None` so new or uncertain items
/// are never silently hidden.
pub fn resolve_meeting_dismissals<'a>(
    actions: &[TrackedAction],
    dismissed: &'a [DismissedOutcome],
    meeting: MeetingId,
    extracted: &[Outcome],
    resolve_speaker: impl Fn(&str) -> String,
) -> Vec<Option<&'a DismissedOutcome>> {
    if extracted.is_empty() {
        return Vec::new();
    }
    let meeting_dismissed: Vec<&'a DismissedOutcome> =
        dismissed.iter().filter(|d| d.meeting == meeting).collect();
    if meeting_dismissed.is_empty() {
        return vec![None; extracted.len()];
    }
    let meeting_actions: Vec<(&TrackedAction, &ActionSource)> = actions
        .iter()
        .filter_map(|a| a.source_for(meeting).map(|s| (a, s)))
        .collect();

    let e_titles: Vec<Vec<String>> = extracted
        .iter()
        .map(|o| {
            let mut list = outcome_title_candidates(o);
            let resolved = resolve_speaker(&o.title);
            push_unique_title(&mut list, &resolved);
            list
        })
        .collect();
    let e_owners: Vec<Option<String>> = extracted
        .iter()
        .map(|o| clean_owner(o.owner.as_deref().map(&resolve_speaker)))
        .collect();
    let e_ev: Vec<Vec<StreamTime>> = extracted
        .iter()
        .map(|o| sorted_evidence(&o.evidence))
        .collect();

    let d_owners: Vec<Option<String>> = meeting_dismissed
        .iter()
        .map(|d| d.owner.as_deref().map(&resolve_speaker))
        .collect();
    let d_ev: Vec<Vec<StreamTime>> = meeting_dismissed
        .iter()
        .map(|d| sorted_evidence(&d.evidence))
        .collect();
    let t_ev: Vec<Vec<StreamTime>> = meeting_actions
        .iter()
        .map(|(_, s)| sorted_evidence(&s.evidence))
        .collect();

    let mut matched: Vec<Option<&'a DismissedOutcome>> = vec![None; extracted.len()];
    let mut d_used = vec![false; meeting_dismissed.len()];

    // Stage 1: persistent OutcomeId exact match.
    for (ei, outcome) in extracted.iter().enumerate() {
        let Some(oid) = outcome.id else {
            continue;
        };
        if let Some((di, &entry)) = meeting_dismissed
            .iter()
            .enumerate()
            .find(|(di, d)| !d_used[*di] && d.outcome_id == Some(oid))
        {
            matched[ei] = Some(entry);
            d_used[di] = true;
        }
    }

    let present_ids: Vec<OutcomeId> = extracted.iter().filter_map(|o| o.id).collect();
    let d_has_present_id: Vec<bool> = meeting_dismissed
        .iter()
        .map(|d| d.outcome_id.is_some_and(|id| present_ids.contains(&id)))
        .collect();

    // Stage 2a: strict 1-to-1 exact (title, evidence, compatible owner) match.
    // A recorded OutcomeId only blocks field fallback when that ID still belongs to
    // an outcome currently in the meeting; stale IDs may match strictly by fields.
    let mut exact_pairs = Vec::new();
    for ei in 0..extracted.len() {
        if matched[ei].is_some() {
            continue;
        }
        for di in 0..meeting_dismissed.len() {
            if d_used[di] || d_has_present_id[di] {
                continue;
            }
            if meeting_dismissed[di].matches_titles(&e_titles[ei])
                && e_ev[ei] == d_ev[di]
                && !owners_conflict(e_owners[ei].as_deref(), d_owners[di].as_deref())
            {
                exact_pairs.push((ei, di));
            }
        }
    }
    for &(ei, di) in &exact_pairs {
        let e_deg = exact_pairs.iter().filter(|&&(e, _)| e == ei).count();
        let d_deg = exact_pairs.iter().filter(|&&(_, d)| d == di).count();
        if e_deg == 1 && d_deg == 1 {
            matched[ei] = Some(meeting_dismissed[di]);
            d_used[di] = true;
        }
    }

    // Stage 2b: unambiguous 1-to-1 reworded match on exact same non-empty
    // evidence with compatible owners, when no other extracted, dismissed, or
    // tracked action touches those passages and no titles swap.
    for ei in 0..extracted.len() {
        if matched[ei].is_some() || e_ev[ei].is_empty() {
            continue;
        }
        let extracted_touching = (0..extracted.len())
            .filter(|&k| ev_overlaps(&e_ev[k], &e_ev[ei]))
            .count();
        if extracted_touching != 1 {
            continue;
        }
        let tracked_touching = t_ev.iter().filter(|ev| ev_overlaps(ev, &e_ev[ei])).count();
        if tracked_touching != 0 {
            continue;
        }
        let dismissed_touching: Vec<usize> = (0..meeting_dismissed.len())
            .filter(|&k| ev_overlaps(&d_ev[k], &e_ev[ei]))
            .collect();
        if dismissed_touching.len() != 1 {
            continue;
        }
        let di = dismissed_touching[0];
        if d_used[di] || d_has_present_id[di] {
            continue;
        }
        if e_ev[ei] == d_ev[di]
            && !owners_conflict(e_owners[ei].as_deref(), d_owners[di].as_deref())
        {
            let extracted_title_matches_other = (0..meeting_dismissed.len())
                .any(|k| k != di && meeting_dismissed[k].matches_titles(&e_titles[ei]))
                || meeting_actions.iter().any(|(a, s)| {
                    let a_title = normalize_title(&a.title);
                    s.matches_titles(&e_titles[ei])
                        || (!a_title.is_empty() && e_titles[ei].contains(&a_title))
                });
            let entry = meeting_dismissed[di];
            let dismissed_title_matches_other_extracted =
                (0..extracted.len()).any(|k| k != ei && entry.matches_titles(&e_titles[k]));
            if !extracted_title_matches_other && !dismissed_title_matches_other_extracted {
                matched[ei] = Some(entry);
                d_used[di] = true;
            }
        }
    }

    matched
}

/// Finds the tracked action that unambiguously corresponds to `outcome` in
/// `meeting` (by persistent [`OutcomeId`], or unambiguous one-to-one evidence
/// match). Never collapses distinct outcomes on title equality alone.
pub fn find_for_outcome<'a>(
    actions: &'a [TrackedAction],
    meeting: MeetingId,
    outcome: &Outcome,
) -> Option<&'a TrackedAction> {
    let resolution =
        resolve_meeting_outcomes(actions, meeting, std::slice::from_ref(outcome), |s| {
            s.to_string()
        });
    match resolution.outcomes.into_iter().next() {
        Some(OutcomeResolution::Tracked(action)) => Some(action),
        _ => None,
    }
}

fn outcome_title_candidates(outcome: &Outcome) -> Vec<String> {
    let mut out = Vec::new();
    push_unique_title(&mut out, &outcome.title);
    if let Some(suggested) = &outcome.suggested_title {
        push_unique_title(&mut out, suggested);
    }
    out
}

fn push_unique_title(list: &mut Vec<String>, raw: &str) {
    let normalized = normalize_title(raw);
    if !normalized.is_empty() && !list.contains(&normalized) {
        list.push(normalized);
    }
}

fn clean_owner(owner: Option<String>) -> Option<String> {
    owner
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn clean_due(due: Option<Due>) -> Option<Due> {
    match due {
        Some(Due::Said(words)) if words.trim().is_empty() => None,
        Some(Due::Said(words)) => Some(Due::Said(words.trim().to_string())),
        other => other,
    }
}

/// Fields for creating a manual tracked action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAction {
    pub title: String,
    pub owner: Option<String>,
    pub due: Option<Due>,
    pub due_reference_day: Option<Day>,
    pub project: Option<Uuid>,
}

/// Extracted meeting action being accepted into the master actions list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptOutcome {
    pub meeting: MeetingId,
    pub meeting_title: String,
    pub meeting_at: Timestamp,
    pub meeting_day: Day,
    pub project: Option<Uuid>,
    pub outcome_id: Option<OutcomeId>,
    pub title: String,
    pub owner: Option<String>,
    pub due: Option<Due>,
    pub done: bool,
    pub sent_to_reminders: Option<Timestamp>,
    pub evidence: Vec<StreamTime>,
    pub matched_titles: Vec<String>,
    /// True when the user explicitly chose "Add as new" on an ambiguous match,
    /// bypassing the ambiguity guard while still deduplicating exact IDs.
    pub force_new: bool,
}

impl AcceptOutcome {
    /// Builds an acceptance payload from a saved meeting and one of its action
    /// items, resolving speaker references `{P1}` to their current names.
    pub fn from_meeting(meeting: &SavedMeeting, outcome: &Outcome, meeting_day: Day) -> Self {
        let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
        let title = named(&outcome.title).trim().to_string();
        let owner = outcome.owner.as_deref().map(named);
        let mut matched_titles = Vec::new();
        push_unique_title(&mut matched_titles, &outcome.title);
        if let Some(suggested) = &outcome.suggested_title {
            push_unique_title(&mut matched_titles, suggested);
        }
        push_unique_title(&mut matched_titles, &title);
        AcceptOutcome {
            meeting: meeting.id,
            meeting_title: meeting.title.clone(),
            meeting_at: meeting.created_at,
            meeting_day,
            project: meeting.project,
            outcome_id: outcome.id,
            title,
            owner: clean_owner(owner),
            due: clean_due(outcome.due.clone()),
            done: outcome.done,
            sent_to_reminders: outcome.sent_to_reminders,
            evidence: outcome.evidence.clone(),
            matched_titles,
            force_new: false,
        }
    }

    /// Marks this acceptance as an explicit "Add as new" choice for an
    /// ambiguous candidate.
    pub fn as_new(mut self) -> Self {
        self.force_new = true;
        self
    }

    fn as_outcome(&self) -> Outcome {
        Outcome {
            id: self.outcome_id,
            kind: crate::outcomes::OutcomeKind::ActionItem,
            title: self.title.clone(),
            owner: self.owner.clone(),
            due: self.due.clone(),
            evidence: self.evidence.clone(),
            done: self.done,
            removed: false,
            edited: false,
            suggested_title: self.matched_titles.first().cloned(),
            suggested_kind: None,
            sent_to_reminders: self.sent_to_reminders,
        }
    }
}

/// A change applied to an existing tracked action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionEdit {
    /// Edits all fields from the Actions page. A blank title keeps the current title.
    Update {
        title: String,
        owner: Option<String>,
        due: Option<Due>,
        due_reference_day: Option<Day>,
        project: Option<Uuid>,
    },
    /// Edits title, owner and due from a meeting card, preserving the action's project.
    UpdateFromMeeting {
        title: String,
        owner: Option<String>,
        due: Option<Due>,
        due_reference_day: Option<Day>,
    },
    /// Marks the action complete or reopens it.
    SetDone(bool),
    /// Records that the action was sent to Reminders at this time.
    SentToReminders(Timestamp),
    /// Attaches another meeting link (or merges evidence into an existing link
    /// for that meeting).
    LinkSource(ActionSource),
    /// Detaches a meeting's source link from this action.
    UnlinkMeeting(MeetingId),
}

#[derive(Deserialize)]
struct Header {
    format: String,
    version: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ActionsFile {
    format: String,
    version: u32,
    revision: u64,
    actions: Vec<TrackedAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dismissed: Vec<DismissedOutcome>,
}

impl ActionsFile {
    fn empty() -> Self {
        ActionsFile {
            format: FORMAT.to_string(),
            version: VERSION,
            revision: 0,
            actions: Vec::new(),
            dismissed: Vec::new(),
        }
    }
}

/// Durable local store for tracked actions (`<meetings>/.actions/actions.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionStore {
    folder: PathBuf,
}

impl ActionStore {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        ActionStore {
            folder: folder.into(),
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn file_path(&self) -> PathBuf {
        self.folder.join(FILE)
    }

    /// Reads every tracked action from disk. Returns an empty list when no
    /// store file exists yet. Returns [`StoreError::Unreadable`] when the file
    /// is damaged or was written by a newer version of Attune.
    pub fn read(&self) -> Result<Vec<TrackedAction>, StoreError> {
        Ok(self.load()?.actions)
    }

    /// Reads both tracked actions and dismissed review items from disk.
    pub fn read_all(&self) -> Result<ActionsData, StoreError> {
        let file = self.load()?;
        Ok(ActionsData {
            actions: file.actions,
            dismissed: file.dismissed,
        })
    }

    /// Adds a manual action and persists it atomically. Refuses a blank title.
    pub fn add(&self, new: NewAction, now: Timestamp) -> Result<TrackedAction, StoreError> {
        let title = new.title.trim().to_string();
        if title.is_empty() {
            return Err(StoreError::Unreadable {
                path: self.file_path(),
                reason: "an action needs a title".into(),
            });
        }
        let due = clean_due(new.due);
        let due_reference_day = match &due {
            Some(Due::Said(_)) => new.due_reference_day,
            _ => None,
        };
        let action = TrackedAction {
            id: ActionId::new(),
            title,
            done: false,
            owner: clean_owner(new.owner),
            due,
            due_reference_day,
            project: new.project,
            sources: Vec::new(),
            sent_to_reminders: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };
        self.mutate(|file| {
            file.actions.push(action.clone());
            Ok((true, action))
        })
    }

    /// Accepts an extracted meeting action. Returns `(action, true)` when a new
    /// tracked action was created, or `(existing, false)` without modifying the
    /// list when the same meeting outcome is already tracked.
    pub fn accept(
        &self,
        item: AcceptOutcome,
        now: Timestamp,
    ) -> Result<(TrackedAction, bool), StoreError> {
        self.mutate(|file| {
            let pruned = prune_dismissed_for_accept(&mut file.dismissed, &item);
            if let Some(existing) = find_existing_for_accept(&file.actions, &item) {
                return Ok((pruned, (existing.clone(), false)));
            }
            let action = build_from_accept(item, now)?;
            file.actions.push(action.clone());
            Ok((true, (action, true)))
        })
    }

    /// Accepts every clear unaccepted action in `items` in one atomic write.
    /// Items already tracked or ambiguously overlapping an existing tracked
    /// action for the same meeting are skipped without creating duplicates.
    pub fn accept_all(
        &self,
        items: Vec<AcceptOutcome>,
        now: Timestamp,
    ) -> Result<Vec<TrackedAction>, StoreError> {
        self.mutate(|file| {
            let mut added = Vec::new();
            let mut pruned = false;
            // Resolve each meeting's batch together so multi-action passages
            // are detected as ambiguous rather than auto-matched one by one.
            let mut idx = 0;
            while idx < items.len() {
                let meeting = items[idx].meeting;
                let mut batch = Vec::new();
                while idx < items.len() && items[idx].meeting == meeting {
                    batch.push(items[idx].clone());
                    idx += 1;
                }
                let synthetic: Vec<Outcome> = batch.iter().map(AcceptOutcome::as_outcome).collect();
                let resolutions: Vec<bool> = {
                    let res = resolve_meeting_outcomes(&file.actions, meeting, &synthetic, |s| {
                        s.to_string()
                    });
                    res.outcomes
                        .into_iter()
                        .zip(batch.iter())
                        .map(|(r, item)| {
                            item.force_new || matches!(r, OutcomeResolution::Untracked)
                        })
                        .collect()
                };
                for (item, is_clear) in batch.into_iter().zip(resolutions) {
                    if !is_clear {
                        continue;
                    }
                    if item.title.trim().is_empty() {
                        continue;
                    }
                    // Batch resolution already excluded tracked and ambiguous items;
                    // deduplicate exact ID/field repeats within the batch without
                    // losing multi-action passage context.
                    if find_existing_for_accept(&file.actions, &item.clone().as_new()).is_some() {
                        pruned |= prune_dismissed_for_accept(&mut file.dismissed, &item);
                        continue;
                    }
                    pruned |= prune_dismissed_for_accept(&mut file.dismissed, &item);
                    let action = build_from_accept(item, now)?;
                    file.actions.push(action.clone());
                    added.push(action);
                }
            }
            Ok((!added.is_empty() || pruned, added))
        })
    }

    /// Dismisses an extracted meeting action item so it stays hidden from
    /// "To review" across restarts and unambiguous regenerations.
    pub fn dismiss(
        &self,
        item: DismissOutcome,
        now: Timestamp,
    ) -> Result<(DismissedOutcome, bool), StoreError> {
        self.mutate(|file| {
            let ev = sorted_evidence(&item.evidence);
            let mut titles = Vec::new();
            for t in &item.matched_titles {
                push_unique_title(&mut titles, t);
            }
            push_unique_title(&mut titles, &item.title);
            let owner = clean_owner(item.owner);

            if let Some(existing) = file.dismissed.iter_mut().find(|d| {
                if d.meeting != item.meeting || outcome_id_conflicts(item.outcome_id, d.outcome_id)
                {
                    return false;
                }
                (item.outcome_id.is_some() && d.outcome_id == item.outcome_id)
                    || (d.matches_titles(&titles)
                        && sorted_evidence(&d.evidence) == ev
                        && !owners_conflict(owner.as_deref(), d.owner.as_deref()))
            }) {
                // Keep the latest ID so a duplicate click's Undo button still
                // targets the record on disk cleanly.
                let changed = existing.id != item.id
                    || (existing.outcome_id.is_none() && item.outcome_id.is_some());
                existing.id = item.id;
                if existing.outcome_id.is_none() {
                    existing.outcome_id = item.outcome_id;
                }
                return Ok((changed, (existing.clone(), false)));
            }

            let record = DismissedOutcome {
                id: item.id,
                meeting: item.meeting,
                meeting_title: item.meeting_title,
                outcome_id: item.outcome_id,
                title: item.title.trim().to_string(),
                owner,
                evidence: ev,
                matched_titles: titles,
                dismissed_at: now,
            };
            file.dismissed.push(record.clone());
            Ok((true, (record, true)))
        })
    }

    /// Restores a previously dismissed review item by its [`DismissId`].
    /// Returns `true` if the dismissal existed and was removed.
    pub fn undismiss(&self, id: DismissId) -> Result<bool, StoreError> {
        self.mutate(|file| {
            let before = file.dismissed.len();
            file.dismissed.retain(|d| d.id != id);
            let removed = file.dismissed.len() != before;
            Ok((removed, removed))
        })
    }

    /// Verifies that the actions store can be locked, read by this build, and
    /// written to without modifying `actions.json` or touching any pre-existing
    /// file in the folder.
    pub fn check_writable(&self) -> Result<(), StoreError> {
        let _guard = ACTIONS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        store::owner_only_dir(&self.folder, true)?;
        let _lock = self.acquire_lock()?;
        let _ = self.load()?;
        let probe = self
            .folder
            .join(format!(".{FILE}.probe-{}", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&probe).map_err(|error| StoreError::Io {
            path: probe.clone(),
            error,
        })?;
        drop(file);
        fs::remove_file(&probe).map_err(|error| StoreError::Io { path: probe, error })?;
        Ok(())
    }

    /// Applies `edit` to tracked action `id` and persists atomically.
    pub fn edit(
        &self,
        id: ActionId,
        edit: &ActionEdit,
        now: Timestamp,
    ) -> Result<TrackedAction, StoreError> {
        self.mutate(|file| {
            let pruned = match edit {
                ActionEdit::LinkSource(source) => {
                    prune_dismissed_for_source(&mut file.dismissed, source)
                }
                _ => false,
            };
            let Some(action) = file.actions.iter_mut().find(|a| a.id == id) else {
                return Err(StoreError::NoSuchAction);
            };
            let changed = apply_edit(action, edit, now) || pruned;
            Ok((changed, action.clone()))
        })
    }

    /// Deletes tracked action `id`. Returns `true` if it existed and was removed.
    pub fn delete(&self, id: ActionId) -> Result<bool, StoreError> {
        self.mutate(|file| {
            let before = file.actions.len();
            file.actions.retain(|a| a.id != id);
            let removed = file.actions.len() != before;
            Ok((removed, removed))
        })
    }

    /// Deletes every tracked action whose sole source is `meeting` (leaving
    /// actions also linked to other meetings intact). Returns how many were
    /// removed. Called only when the user explicitly opts in during meeting
    /// deletion.
    pub fn delete_for_meeting(&self, meeting: MeetingId) -> Result<usize, StoreError> {
        self.mutate(|file| {
            let before = file.actions.len();
            file.actions.retain(|a| !a.is_sole_source(meeting));
            let removed = before - file.actions.len();
            Ok((removed > 0, removed))
        })
    }

    fn load(&self) -> Result<ActionsFile, StoreError> {
        let path = self.file_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ActionsFile::empty());
            }
            Err(error) => return Err(StoreError::Io { path, error }),
        };
        let unreadable = |reason: String| StoreError::Unreadable {
            path: path.clone(),
            reason,
        };
        let header: Header =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
        if header.format != FORMAT {
            return Err(unreadable(format!(
                "not an Attune actions file ({:?})",
                header.format
            )));
        }
        if header.version > VERSION {
            return Err(unreadable(format!(
                "saved by a newer Attune (format version {})",
                header.version
            )));
        }
        serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))
    }

    /// Loads, mutates and atomically rewrites `actions.json` under both an
    /// in-process mutex and an exclusive advisory lock file. Never overwrites
    /// an unreadable or newer-version file.
    fn mutate<R>(
        &self,
        change: impl FnOnce(&mut ActionsFile) -> Result<(bool, R), StoreError>,
    ) -> Result<R, StoreError> {
        let _guard = ACTIONS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        store::owner_only_dir(&self.folder, true)?;
        let _lock = self.acquire_lock()?;
        // Always load from disk first: refuses to overwrite a damaged or newer file.
        let mut file = self.load()?;
        let (changed, result) = change(&mut file)?;
        if !changed {
            return Ok(result);
        }
        file.format = FORMAT.to_string();
        // Write version 1 when `dismissed` is empty (omitted from JSON) so
        // older builds like 0.0.12 can keep reading and writing without loss;
        // write version 2 once any dismissal is stored so older builds refuse
        // to overwrite it and never silently drop dismissed items.
        file.version = if file.dismissed.is_empty() {
            1
        } else {
            VERSION
        };
        file.revision += 1;
        let path = self.file_path();
        let mut bytes =
            serde_json::to_vec_pretty(&file).map_err(|error| StoreError::Unreadable {
                path,
                reason: error.to_string(),
            })?;
        bytes.push(b'\n');
        store::write_atomically(&self.folder, FILE, &bytes)?;
        Ok(result)
    }

    fn acquire_lock(&self) -> Result<File, StoreError> {
        let path = self.folder.join(store::LOCK);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(&path).map_err(|error| StoreError::Io {
            path: path.clone(),
            error,
        })?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => StoreError::Busy(self.folder.clone()),
            fs::TryLockError::Error(error) => StoreError::Io { path, error },
        })?;
        Ok(lock)
    }
}

fn prune_dismissed_for_accept(dismissed: &mut Vec<DismissedOutcome>, item: &AcceptOutcome) -> bool {
    let ev = sorted_evidence(&item.evidence);
    let mut titles = item.matched_titles.clone();
    push_unique_title(&mut titles, &item.title);
    let before = dismissed.len();
    dismissed.retain(|d| {
        if d.meeting != item.meeting {
            return true;
        }
        if let (Some(a), Some(b)) = (item.outcome_id, d.outcome_id) {
            return a != b;
        }
        !(d.matches_titles(&titles)
            && sorted_evidence(&d.evidence) == ev
            && !owners_conflict(item.owner.as_deref(), d.owner.as_deref()))
    });
    dismissed.len() != before
}

fn prune_dismissed_for_source(
    dismissed: &mut Vec<DismissedOutcome>,
    source: &ActionSource,
) -> bool {
    let ev = sorted_evidence(&source.evidence);
    let before = dismissed.len();
    dismissed.retain(|d| {
        if d.meeting != source.meeting {
            return true;
        }
        if source_ids_conflict(d.outcome_id, &source.outcome_ids) {
            return true;
        }
        if let Some(did) = d.outcome_id
            && source.outcome_ids.contains(&did)
        {
            return false;
        }
        !(d.matches_titles(&source.matched_titles)
            && sorted_evidence(&d.evidence) == ev
            && !owners_conflict(source.owner.as_deref(), d.owner.as_deref()))
    });
    dismissed.len() != before
}

fn find_existing_for_accept<'a>(
    actions: &'a [TrackedAction],
    item: &AcceptOutcome,
) -> Option<&'a TrackedAction> {
    if item.force_new {
        if let Some(oid) = item.outcome_id {
            return actions.iter().find(|action| {
                action
                    .source_for(item.meeting)
                    .is_some_and(|s| s.outcome_ids.contains(&oid))
            });
        }
        let mut candidates = item.matched_titles.clone();
        push_unique_title(&mut candidates, &item.title);
        let ev = sorted_evidence(&item.evidence);
        return actions.iter().find(|action| {
            action.source_for(item.meeting).is_some_and(|source| {
                source.matches_titles(&candidates)
                    && sorted_evidence(&source.evidence) == ev
                    && !owners_conflict(
                        item.owner.as_deref(),
                        source.owner.as_deref().or(action.owner.as_deref()),
                    )
            })
        });
    }
    let outcome = item.as_outcome();
    find_for_outcome(actions, item.meeting, &outcome)
}

fn build_from_accept(item: AcceptOutcome, now: Timestamp) -> Result<TrackedAction, StoreError> {
    let title = item.title.trim().to_string();
    if title.is_empty() {
        return Err(StoreError::Unreadable {
            path: PathBuf::from(FILE),
            reason: "an action needs a title".into(),
        });
    }
    let due = clean_due(item.due);
    let due_reference_day = match &due {
        Some(Due::Said(_)) => Some(item.meeting_day),
        _ => None,
    };
    let mut matched_titles = Vec::new();
    for t in &item.matched_titles {
        push_unique_title(&mut matched_titles, t);
    }
    push_unique_title(&mut matched_titles, &title);
    let owner = clean_owner(item.owner);
    let mut evidence = item.evidence;
    evidence.sort();
    evidence.dedup();
    Ok(TrackedAction {
        id: ActionId::new(),
        title,
        done: item.done,
        owner: owner.clone(),
        due,
        due_reference_day,
        project: item.project,
        sources: vec![ActionSource {
            meeting: item.meeting,
            meeting_title: item.meeting_title,
            meeting_at: item.meeting_at,
            outcome_ids: item.outcome_id.into_iter().collect(),
            owner,
            evidence,
            matched_titles,
            linked_at: now,
        }],
        sent_to_reminders: item.sent_to_reminders,
        created_at: now,
        updated_at: now,
        completed_at: item.done.then_some(now),
    })
}

fn apply_edit(action: &mut TrackedAction, edit: &ActionEdit, now: Timestamp) -> bool {
    match edit {
        ActionEdit::Update {
            title,
            owner,
            due,
            due_reference_day,
            project,
        } => {
            let next_title = match title.trim() {
                "" => action.title.clone(),
                t => t.to_string(),
            };
            let next_owner = clean_owner(owner.clone());
            let next_due = clean_due(due.clone());
            let next_ref = match &next_due {
                Some(Due::Said(_)) => (*due_reference_day).or(action.due_reference_day),
                _ => None,
            };
            if next_title == action.title
                && next_owner == action.owner
                && next_due == action.due
                && next_ref == action.due_reference_day
                && *project == action.project
            {
                return false;
            }
            action.title = next_title;
            action.owner = next_owner;
            action.due = next_due;
            action.due_reference_day = next_ref;
            action.project = *project;
            action.updated_at = now;
            true
        }
        ActionEdit::UpdateFromMeeting {
            title,
            owner,
            due,
            due_reference_day,
        } => {
            let next_title = match title.trim() {
                "" => action.title.clone(),
                t => t.to_string(),
            };
            let next_owner = clean_owner(owner.clone());
            let next_due = clean_due(due.clone());
            let next_ref = match &next_due {
                Some(Due::Said(_)) => (*due_reference_day).or(action.due_reference_day),
                _ => None,
            };
            if next_title == action.title
                && next_owner == action.owner
                && next_due == action.due
                && next_ref == action.due_reference_day
            {
                return false;
            }
            action.title = next_title;
            action.owner = next_owner;
            action.due = next_due;
            action.due_reference_day = next_ref;
            action.updated_at = now;
            true
        }
        ActionEdit::SetDone(done) => {
            if action.done == *done {
                return false;
            }
            action.done = *done;
            action.completed_at = if *done { Some(now) } else { None };
            action.updated_at = now;
            true
        }
        ActionEdit::SentToReminders(at) => {
            if action.sent_to_reminders == Some(*at) {
                return false;
            }
            action.sent_to_reminders = Some(*at);
            action.updated_at = now;
            true
        }
        ActionEdit::LinkSource(source) => {
            if let Some(existing) = action
                .sources
                .iter_mut()
                .find(|s| s.meeting == source.meeting)
            {
                let before = existing.clone();
                existing.merge_from(source);
                if *existing == before {
                    return false;
                }
            } else {
                let mut added = source.clone();
                added.evidence.sort();
                added.evidence.dedup();
                action.sources.push(added);
            }
            action.updated_at = now;
            true
        }
        ActionEdit::UnlinkMeeting(meeting) => {
            let before = action.sources.len();
            action.sources.retain(|s| s.meeting != *meeting);
            if action.sources.len() == before {
                return false;
            }
            action.updated_at = now;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    fn day(y: i64, m: i64, d: i64) -> Day {
        Day::from_civil(y, m, d).unwrap()
    }

    fn sample_accept(meeting: MeetingId, title: &str, secs: f64) -> AcceptOutcome {
        AcceptOutcome {
            meeting,
            meeting_title: "Planning".into(),
            meeting_at: ts("2026-11-02T10:00:00Z"),
            meeting_day: day(2026, 11, 2),
            project: None,
            outcome_id: None,
            title: title.into(),
            owner: Some("Grace".into()),
            due: Some(Due::Said("by Friday".into())),
            done: false,
            sent_to_reminders: None,
            evidence: vec![StreamTime::from_secs_f64(secs)],
            matched_titles: vec![normalize_title(title)],
            force_new: false,
        }
    }

    #[test]
    fn restart_preserves_actions_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        let store = ActionStore::new(&folder);
        let m1 = MeetingId::new();
        let m2 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        let (accepted, created) = store
            .accept(sample_accept(m1, "Draft the café opening budget", 5.0), now)
            .unwrap();
        assert!(created);
        store
            .edit(
                accepted.id,
                &ActionEdit::LinkSource(ActionSource {
                    meeting: m2,
                    meeting_title: "Follow-up".into(),
                    meeting_at: ts("2026-11-09T10:00:00Z"),
                    outcome_ids: Vec::new(),
                    owner: None,
                    evidence: vec![StreamTime::from_secs_f64(12.0)],
                    matched_titles: vec!["check café budget".into()],
                    linked_at: ts("2026-11-09T10:30:00Z"),
                }),
                ts("2026-11-09T10:30:00Z"),
            )
            .unwrap();

        // Simulate restart: brand-new ActionStore handle on the same folder.
        let restarted = ActionStore::new(&folder);
        let loaded = restarted.read().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, accepted.id);
        assert_eq!(loaded[0].title, "Draft the café opening budget");
        assert_eq!(loaded[0].sources.len(), 2);
        assert_eq!(loaded[0].sources[0].meeting, m1);
        assert_eq!(loaded[0].sources[1].meeting, m2);
        assert_eq!(
            loaded[0].due_day(day(2026, 12, 1)),
            Some(day(2026, 11, 6)),
            "relative due date keeps original meeting day even on a later fallback day"
        );
    }

    #[test]
    fn double_accept_and_accept_all_never_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        let (first, created1) = store
            .accept(sample_accept(m1, "Draft the café opening budget", 5.0), now)
            .unwrap();
        assert!(created1);
        let (second, created2) = store
            .accept(sample_accept(m1, "draft the café opening budget", 5.0), now)
            .unwrap();
        assert!(!created2);
        assert_eq!(first.id, second.id);
        assert_eq!(store.read().unwrap().len(), 1);

        // Even after the title is edited on the Actions page, re-accepting the
        // original extracted outcome matches its `matched_titles` and does not duplicate.
        store
            .edit(
                first.id,
                &ActionEdit::Update {
                    title: "Finalize café budget".into(),
                    owner: Some("Grace".into()),
                    due: Some(Due::On(day(2026, 11, 14))),
                    due_reference_day: None,
                    project: None,
                },
                ts("2026-11-03T09:00:00Z"),
            )
            .unwrap();
        let added = store
            .accept_all(
                vec![
                    sample_accept(m1, "Draft the café opening budget", 5.0),
                    sample_accept(m1, "Confirm espresso machine delivery", 20.0),
                ],
                ts("2026-11-03T09:05:00Z"),
            )
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].title, "Confirm espresso machine delivery");
        assert_eq!(store.read().unwrap().len(), 2);
    }

    #[test]
    fn damaged_file_is_refused_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        let damaged = b"{not valid json";
        fs::write(folder.join(FILE), damaged).unwrap();

        let store = ActionStore::new(&folder);
        assert!(matches!(store.read(), Err(StoreError::Unreadable { .. })));
        let err = store.add(
            NewAction {
                title: "Must not overwrite".into(),
                owner: None,
                due: None,
                due_reference_day: None,
                project: None,
            },
            ts("2026-11-02T10:30:00Z"),
        );
        assert!(matches!(err, Err(StoreError::Unreadable { .. })));
        assert_eq!(fs::read(folder.join(FILE)).unwrap(), damaged);
    }

    #[test]
    fn newer_version_file_is_refused_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        let future = serde_json::json!({
            "format": FORMAT,
            "version": VERSION + 1,
            "revision": 7,
            "actions": []
        });
        let bytes = serde_json::to_vec_pretty(&future).unwrap();
        fs::write(folder.join(FILE), &bytes).unwrap();

        let store = ActionStore::new(&folder);
        match store.read() {
            Err(StoreError::Unreadable { reason, .. }) => {
                assert!(reason.contains("newer Attune"), "{reason}");
            }
            other => panic!("expected newer-version Unreadable error, got {other:?}"),
        }
        let err = store.add(
            NewAction {
                title: "Must not overwrite newer version".into(),
                owner: None,
                due: None,
                due_reference_day: None,
                project: None,
            },
            ts("2026-11-02T10:30:00Z"),
        );
        assert!(matches!(err, Err(StoreError::Unreadable { .. })));
        assert_eq!(fs::read(folder.join(FILE)).unwrap(), bytes);
    }

    #[test]
    fn interrupted_write_leftover_tmp_does_not_damage_existing_actions() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        let store = ActionStore::new(&folder);
        let now = ts("2026-11-02T10:30:00Z");

        let saved = store
            .add(
                NewAction {
                    title: "Send supplier quote".into(),
                    owner: Some("Ada".into()),
                    due: Some(Due::On(day(2026, 11, 10))),
                    due_reference_day: None,
                    project: None,
                },
                now,
            )
            .unwrap();

        // Simulate a crash or full disk mid-write that left a truncated .tmp file.
        fs::write(folder.join(format!("{FILE}.tmp")), b"{\"format\":\"attune").unwrap();

        let loaded = store.read().unwrap();
        assert_eq!(loaded, vec![saved.clone()]);

        // A subsequent write cleanly replaces the .tmp file and updates actions.json.
        let updated = store
            .edit(
                saved.id,
                &ActionEdit::SetDone(true),
                ts("2026-11-03T10:00:00Z"),
            )
            .unwrap();
        assert!(updated.done);
        assert!(store.read().unwrap()[0].done);
    }

    #[test]
    fn edits_from_actions_page_and_meeting_update_same_record() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let project = Uuid::new_v4();
        let now = ts("2026-11-02T10:30:00Z");

        let mut accept = sample_accept(m1, "Draft budget", 5.0);
        accept.project = Some(project);
        let (action, _) = store.accept(accept, now).unwrap();

        // Edit from meeting view: keeps project, updates due date.
        let from_meeting = store
            .edit(
                action.id,
                &ActionEdit::UpdateFromMeeting {
                    title: "Draft Q4 budget".into(),
                    owner: Some("Grace".into()),
                    due: Some(Due::On(day(2026, 11, 20))),
                    due_reference_day: None,
                },
                ts("2026-11-03T08:00:00Z"),
            )
            .unwrap();
        assert_eq!(from_meeting.project, Some(project));
        assert_eq!(from_meeting.due, Some(Due::On(day(2026, 11, 20))));

        // Edit from Actions page: marks complete, then reopens, then changes project.
        let done = store
            .edit(
                action.id,
                &ActionEdit::SetDone(true),
                ts("2026-11-04T08:00:00Z"),
            )
            .unwrap();
        assert!(done.done);
        assert_eq!(done.completed_at, Some(ts("2026-11-04T08:00:00Z")));

        let reopened = store
            .edit(
                action.id,
                &ActionEdit::SetDone(false),
                ts("2026-11-05T08:00:00Z"),
            )
            .unwrap();
        assert!(!reopened.done);
        assert_eq!(reopened.completed_at, None);

        let all = store.read().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, action.id);
        assert_eq!(all[0].title, "Draft Q4 budget");
        assert_eq!(all[0].due, Some(Due::On(day(2026, 11, 20))));
    }

    #[test]
    fn delete_for_meeting_only_removes_actions_linked_to_that_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let m2 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        store
            .accept(sample_accept(m1, "From meeting A", 5.0), now)
            .unwrap();
        let (from_b, _) = store
            .accept(sample_accept(m2, "From meeting B", 8.0), now)
            .unwrap();
        let manual = store
            .add(
                NewAction {
                    title: "Manual task".into(),
                    owner: None,
                    due: None,
                    due_reference_day: None,
                    project: None,
                },
                now,
            )
            .unwrap();

        let removed = store.delete_for_meeting(m1).unwrap();
        assert_eq!(removed, 1);
        let remaining = store.read().unwrap();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().any(|a| a.id == from_b.id));
        assert!(remaining.iter().any(|a| a.id == manual.id));
    }

    #[test]
    fn resolve_meeting_outcomes_flags_ambiguous_cases_and_accept_all_skips_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        // Tracked action citing two passages [10s, 30s].
        let mut initial = sample_accept(m1, "Draft budget", 10.0);
        initial.evidence = vec![
            StreamTime::from_secs_f64(10.0),
            StreamTime::from_secs_f64(30.0),
        ];
        let (tracked, created) = store.accept(initial, now).unwrap();
        assert!(created);

        // Case 1: partial evidence only [10s] with reworded title -> Ambiguous,
        // and tracked action remains in unmatched_tracked (never dropped).
        let partial = Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Prepare budget".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(10.0)],
        );
        let all = store.read().unwrap();
        let res = resolve_meeting_outcomes(&all, m1, &[partial], |s| s.to_string());
        assert_eq!(
            res.outcomes,
            vec![OutcomeResolution::Ambiguous(vec![&all[0]])]
        );
        assert_eq!(res.unmatched_tracked, vec![&all[0]]);

        // Case 2: title-only match (disjoint evidence [90s], compatible owner) -> Ambiguous.
        let title_only = Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Draft budget".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(90.0)],
        );
        let res = resolve_meeting_outcomes(&all, m1, &[title_only], |s| s.to_string());
        assert_eq!(
            res.outcomes,
            vec![OutcomeResolution::Ambiguous(vec![&all[0]])]
        );

        // Case 3: regeneration omits the action completely -> still in unmatched_tracked.
        let res = resolve_meeting_outcomes(&all, m1, &[], |s| s.to_string());
        assert_eq!(res.unmatched_tracked, vec![&all[0]]);

        // Case 4: accept_all skips ambiguous items and accepts only clear items.
        let added = store
            .accept_all(
                vec![
                    sample_accept(m1, "Prepare budget", 10.0), // partial evidence overlap -> ambiguous
                    sample_accept(m1, "Book signage", 80.0),   // clear -> accepted
                ],
                now,
            )
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].title, "Book signage");
        assert_eq!(store.read().unwrap().len(), 2);

        // Case 5: force_new ("Add as new") explicitly creates a new action for an ambiguous item.
        let (forced, created) = store
            .accept(sample_accept(m1, "Prepare budget", 10.0).as_new(), now)
            .unwrap();
        assert!(created);
        assert_ne!(forced.id, tracked.id);
        assert_eq!(store.read().unwrap().len(), 3);
    }

    #[test]
    fn resolve_meeting_outcomes_does_not_swap_identities_when_evidence_exchanges() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        // Before: "Send contract" cites A (10s), "Prepare budget" cites B (20s), same owner.
        // Mark "Send contract" completed so a swap would show the wrong completion state.
        let (contract, _) = store
            .accept(sample_accept(m1, "Send contract", 10.0), now)
            .unwrap();
        store
            .edit(contract.id, &ActionEdit::SetDone(true), now)
            .unwrap();
        let (budget, _) = store
            .accept(sample_accept(m1, "Prepare budget", 20.0), now)
            .unwrap();

        // After regeneration (older meeting without IDs, or fresh IDs after carry_over_ids):
        // "Prepare budget" cites A (10s), "Send contract" cites B (20s).
        let extracted = vec![
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Prepare budget".into(),
                Some("Grace".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            ),
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Send contract".into(),
                Some("Grace".into()),
                None,
                vec![StreamTime::from_secs_f64(20.0)],
            ),
        ];

        let all = store.read().unwrap();
        let res = resolve_meeting_outcomes(&all, m1, &extracted, |s| s.to_string());
        assert!(
            matches!(&res.outcomes[0], OutcomeResolution::Ambiguous(_)),
            "Prepare budget citing A must be ambiguous, not swapped to Send contract: {:?}",
            res.outcomes[0]
        );
        assert!(
            matches!(&res.outcomes[1], OutcomeResolution::Ambiguous(_)),
            "Send contract citing B must be ambiguous, not swapped to Prepare budget: {:?}",
            res.outcomes[1]
        );
        assert_eq!(res.unmatched_tracked.len(), 2);
        assert!(
            res.unmatched_tracked
                .iter()
                .find(|a| a.id == contract.id)
                .unwrap()
                .done
        );
        assert!(
            !res.unmatched_tracked
                .iter()
                .find(|a| a.id == budget.id)
                .unwrap()
                .done
        );

        // Also verify the persistent-ID regeneration path (carry_over_ids followed by
        // resolve_meeting_outcomes) with one action completed.
        let id_dir = tempfile::tempdir().unwrap();
        let id_store = ActionStore::new(id_dir.path().join(FOLDER));
        let id_contract = OutcomeId::new();
        let id_budget = OutcomeId::new();
        let mut a1 = sample_accept(m1, "Send contract", 10.0);
        a1.outcome_id = Some(id_contract);
        let (t_contract, _) = id_store.accept(a1, now).unwrap();
        id_store
            .edit(t_contract.id, &ActionEdit::SetDone(true), now)
            .unwrap();
        let mut a2 = sample_accept(m1, "Prepare budget", 20.0);
        a2.outcome_id = Some(id_budget);
        let (t_budget, _) = id_store.accept(a2, now).unwrap();

        let prior = vec![
            crate::outcomes::OutcomeIdentity {
                id: id_contract,
                kind: crate::outcomes::OutcomeKind::ActionItem,
                title: "Send contract".into(),
                owner: Some("Grace".into()),
                evidence: vec![StreamTime::from_secs_f64(10.0)],
            },
            crate::outcomes::OutcomeIdentity {
                id: id_budget,
                kind: crate::outcomes::OutcomeKind::ActionItem,
                title: "Prepare budget".into(),
                owner: Some("Grace".into()),
                evidence: vec![StreamTime::from_secs_f64(20.0)],
            },
        ];
        let mut regen = extracted;
        crate::outcomes::carry_over_ids(&prior, &mut regen);
        assert_ne!(regen[0].id, Some(id_contract));
        assert_ne!(regen[1].id, Some(id_budget));
        let all_id = id_store.read().unwrap();
        let res_id = resolve_meeting_outcomes(&all_id, m1, &regen, |s| s.to_string());
        assert!(matches!(
            &res_id.outcomes[0],
            OutcomeResolution::Ambiguous(_)
        ));
        assert!(matches!(
            &res_id.outcomes[1],
            OutcomeResolution::Ambiguous(_)
        ));
        assert!(
            res_id
                .unmatched_tracked
                .iter()
                .find(|a| a.id == t_contract.id)
                .unwrap()
                .done
        );
        assert!(
            !res_id
                .unmatched_tracked
                .iter()
                .find(|a| a.id == t_budget.id)
                .unwrap()
                .done
        );
    }

    #[test]
    fn check_writable_leaves_existing_probe_file_untouched_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        let old_probe = folder.join(format!("{FILE}.probe"));
        let sentinel = b"keep this user file intact";
        fs::write(&old_probe, sentinel).unwrap();

        let store = ActionStore::new(&folder);
        store.check_writable().unwrap();

        assert_eq!(
            fs::read(&old_probe)
                .expect("pre-existing actions.json.probe must not be deleted or overwritten"),
            sentinel
        );
        let leftovers: Vec<String> = fs::read_dir(&folder)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".probe-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temporary probe files should remain: {leftovers:?}"
        );
    }

    #[test]
    fn same_passage_second_outcome_stays_plain_untracked_once_first_is_matched() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        // One passage (10s) yields two real actions by the same owner.
        let id1 = OutcomeId::new();
        let id2 = OutcomeId::new();
        let mut accept_first = sample_accept(m1, "Draft the budget", 10.0);
        accept_first.outcome_id = Some(id1);
        let (tracked_first, _) = store.accept(accept_first, now).unwrap();

        let extracted = vec![
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Draft the budget".into(),
                Some("Grace".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            )
            .with_id(id1),
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Book the venue".into(),
                Some("Grace".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            )
            .with_id(id2),
        ];

        let all = store.read().unwrap();
        let res = resolve_meeting_outcomes(&all, m1, &extracted, |s| s.to_string());
        assert_eq!(res.outcomes[0], OutcomeResolution::Tracked(&all[0]));
        assert_eq!(
            res.outcomes[1],
            OutcomeResolution::Untracked,
            "second real action on the same passage must stay plain Untracked, not Ambiguous"
        );
        assert!(res.unmatched_tracked.is_empty());

        // Accept all accepts the second action cleanly alongside the already-tracked first one.
        let mut item1 = sample_accept(m1, "Draft the budget", 10.0);
        item1.outcome_id = Some(id1);
        let mut item2 = sample_accept(m1, "Book the venue", 10.0);
        item2.outcome_id = Some(id2);
        let added = store.accept_all(vec![item1, item2], now).unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].title, "Book the venue");
        assert_ne!(added[0].id, tracked_first.id);
    }

    fn sample_dismiss(meeting: MeetingId, title: &str, secs: f64) -> DismissOutcome {
        DismissOutcome {
            id: DismissId::new(),
            meeting,
            meeting_title: "Planning".into(),
            outcome_id: None,
            title: title.into(),
            owner: Some("Grace".into()),
            evidence: vec![StreamTime::from_secs_f64(secs)],
            matched_titles: vec![normalize_title(title)],
        }
    }

    #[test]
    fn dismiss_persists_across_restart_undismiss_restores_and_accept_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        let store = ActionStore::new(&folder);
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        let payload = sample_dismiss(m1, "Order café napkins", 15.0);
        let dismiss_id = payload.id;
        let (saved, created) = store.dismiss(payload, now).unwrap();
        assert!(created);
        assert_eq!(saved.id, dismiss_id);

        // Restart: dismissed item survives.
        let restarted = ActionStore::new(&folder);
        let data = restarted.read_all().unwrap();
        assert!(data.actions.is_empty());
        assert_eq!(data.dismissed.len(), 1);
        assert_eq!(data.dismissed[0].id, dismiss_id);

        // Undismiss removes it.
        assert!(restarted.undismiss(dismiss_id).unwrap());
        assert!(restarted.read_all().unwrap().dismissed.is_empty());

        // Dismiss again, then accept the same outcome -> dismissal is pruned cleanly.
        let payload2 = sample_dismiss(m1, "Order café napkins", 15.0);
        restarted.dismiss(payload2, now).unwrap();
        assert_eq!(restarted.read_all().unwrap().dismissed.len(), 1);
        restarted
            .accept(sample_accept(m1, "Order café napkins", 15.0), now)
            .unwrap();
        let after = restarted.read_all().unwrap();
        assert_eq!(after.actions.len(), 1);
        assert!(after.dismissed.is_empty());
    }

    #[test]
    fn format_v1_loads_and_v2_protects_dismissed_from_older_v0_0_12() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE);

        // 1. Existing v0.0.12 (format version 1) file with no `dismissed` key loads cleanly.
        let v1_json = serde_json::json!({
            "format": FORMAT,
            "version": 1,
            "revision": 3,
            "actions": []
        });
        fs::write(&path, serde_json::to_vec_pretty(&v1_json).unwrap()).unwrap();
        let store = ActionStore::new(&folder);
        let loaded = store.read_all().unwrap();
        assert!(loaded.actions.is_empty());
        assert!(loaded.dismissed.is_empty());

        // 2. Adding an action without any dismissals keeps version 1 and omits `dismissed`,
        //    so v0.0.12 can keep reading and writing without silent loss.
        let now = ts("2026-11-02T10:30:00Z");
        store
            .add(
                NewAction {
                    title: "Check lease".into(),
                    owner: None,
                    due: None,
                    due_reference_day: None,
                    project: None,
                },
                now,
            )
            .unwrap();
        let raw_v1: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw_v1["version"], 1);
        assert!(raw_v1.get("dismissed").is_none());

        // 3. Dismissing an item writes version 2 so v0.0.12 (which enforces
        //    header.version <= 1) refuses to read/overwrite instead of silently
        //    dropping `dismissed`.
        let m1 = MeetingId::new();
        let d = sample_dismiss(m1, "Buy plants", 22.0);
        let dismiss_id = d.id;
        store.dismiss(d, now).unwrap();
        let raw_v2: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw_v2["version"], 2);
        assert_eq!(raw_v2["dismissed"].as_array().unwrap().len(), 1);

        // 4. Restoring the last dismissed item returns to version 1 cleanly.
        store.undismiss(dismiss_id).unwrap();
        let raw_back: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw_back["version"], 1);
        assert!(raw_back.get("dismissed").is_none());
    }

    #[test]
    fn resolve_meeting_dismissals_keeps_definite_matches_hidden_and_surfaces_uncertain_ones() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m1 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        // Dismiss a single-passage action at 10s (no persistent ID: Swift / legacy case).
        let (d1, _) = store
            .dismiss(sample_dismiss(m1, "Draft café flyer", 10.0), now)
            .unwrap();
        let data = store.read_all().unwrap();

        // Case 1: exact match after restart -> suppressed.
        let exact = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Draft café flyer".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(10.0)],
        )];
        let res = resolve_meeting_dismissals(&data.actions, &data.dismissed, m1, &exact, |s| {
            s.to_string()
        });
        assert_eq!(res[0].map(|d| d.id), Some(d1.id));

        // Case 2: regeneration rewords the single action on passage 10s -> definitely same -> suppressed.
        let reworded = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Design the opening flyer".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(10.0)],
        )];
        let res = resolve_meeting_dismissals(&data.actions, &data.dismissed, m1, &reworded, |s| {
            s.to_string()
        });
        assert_eq!(res[0].map(|d| d.id), Some(d1.id));

        // Case 3: regeneration splits passage 10s into two different actions -> NOT definitely same -> both shown.
        let split = vec![
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Design the opening flyer".into(),
                Some("Grace".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            ),
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Print 500 flyers".into(),
                Some("Grace".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            ),
        ];
        let res = resolve_meeting_dismissals(&data.actions, &data.dismissed, m1, &split, |s| {
            s.to_string()
        });
        assert_eq!(res, vec![None, None]);

        // Case 4: conflicting owner on reworded single passage -> NOT definitely same -> shown.
        let different_owner = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Design the opening flyer".into(),
            Some("Ada".into()),
            None,
            vec![StreamTime::from_secs_f64(10.0)],
        )];
        let res =
            resolve_meeting_dismissals(&data.actions, &data.dismissed, m1, &different_owner, |s| {
                s.to_string()
            });
        assert_eq!(res, vec![None]);

        // Case 5: persistent OutcomeId matches even if wording, owner, and evidence changed.
        let oid = OutcomeId::new();
        let mut with_id = sample_dismiss(m1, "Call roaster", 30.0);
        with_id.outcome_id = Some(oid);
        let (d2, _) = store.dismiss(with_id, now).unwrap();
        let data = store.read_all().unwrap();
        let carried = vec![
            Outcome::found(
                crate::outcomes::OutcomeKind::ActionItem,
                "Follow up with coffee roaster".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(31.0)],
            )
            .with_id(oid),
        ];
        let res = resolve_meeting_dismissals(&data.actions, &data.dismissed, m1, &carried, |s| {
            s.to_string()
        });
        assert_eq!(res[0].map(|d| d.id), Some(d2.id));
    }

    #[test]
    fn distinct_outcome_ids_with_identical_fields_stay_independent_on_dismiss_reload_undo_accept_and_link()
     {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        let store = ActionStore::new(&folder);
        let m1 = MeetingId::new();
        let m2 = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        let id_a = OutcomeId::new();
        let id_b = OutcomeId::new();

        // Two distinct outcomes in one meeting with different persistent IDs
        // but identical title, evidence, and owner.
        let outcome_a = Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Send the report".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(10.0)],
        )
        .with_id(id_a);
        let outcome_b = Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Send the report".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(10.0)],
        )
        .with_id(id_b);

        // 1. Dismiss A, then dismiss B: must keep two separate dismissal records.
        let mut dismiss_a = sample_dismiss(m1, "Send the report", 10.0);
        dismiss_a.outcome_id = Some(id_a);
        let dismiss_a_id = dismiss_a.id;
        let (_, created_a) = store.dismiss(dismiss_a, now).unwrap();
        assert!(created_a);

        let mut dismiss_b = sample_dismiss(m1, "Send the report", 10.0);
        dismiss_b.outcome_id = Some(id_b);
        let dismiss_b_id = dismiss_b.id;
        let (saved_b, created_b) = store.dismiss(dismiss_b, now).unwrap();
        assert!(
            created_b,
            "dismissing B with a different OutcomeId must create a new record, not collapse onto A"
        );
        assert_eq!(saved_b.id, dismiss_b_id);
        assert_eq!(saved_b.outcome_id, Some(id_b));

        // 2. Reload from disk: both A and B are dismissed and stay hidden.
        let reloaded = ActionStore::new(&folder);
        let data = reloaded.read_all().unwrap();
        assert_eq!(data.dismissed.len(), 2);
        let res_both = resolve_meeting_dismissals(
            &data.actions,
            &data.dismissed,
            m1,
            &[outcome_a.clone(), outcome_b.clone()],
            |s| s.to_string(),
        );
        assert_eq!(res_both[0].map(|d| d.id), Some(dismiss_a_id));
        assert_eq!(res_both[1].map(|d| d.id), Some(dismiss_b_id));

        // 3. Undo B: B becomes visible again while A stays hidden.
        assert!(reloaded.undismiss(dismiss_b_id).unwrap());
        let after_undo = reloaded.read_all().unwrap();
        assert_eq!(after_undo.dismissed.len(), 1);
        assert_eq!(after_undo.dismissed[0].id, dismiss_a_id);
        assert_eq!(after_undo.dismissed[0].outcome_id, Some(id_a));

        let res_after_undo = resolve_meeting_dismissals(
            &after_undo.actions,
            &after_undo.dismissed,
            m1,
            &[outcome_a.clone(), outcome_b.clone()],
            |s| s.to_string(),
        );
        assert_eq!(res_after_undo[0].map(|d| d.id), Some(dismiss_a_id));
        assert_eq!(res_after_undo[1], None);

        // 4. Linking B to another tracked action must NOT prune A's dismissal.
        let (other_action, _) = reloaded
            .accept(sample_accept(m2, "Unrelated action", 50.0), now)
            .unwrap();
        reloaded
            .edit(
                other_action.id,
                &ActionEdit::LinkSource(ActionSource {
                    meeting: m1,
                    meeting_title: "Planning".into(),
                    meeting_at: now,
                    outcome_ids: vec![id_b],
                    owner: Some("Grace".into()),
                    evidence: vec![StreamTime::from_secs_f64(10.0)],
                    matched_titles: vec!["send the report".into()],
                    linked_at: now,
                }),
                now,
            )
            .unwrap();
        let after_link = reloaded.read_all().unwrap();
        assert_eq!(
            after_link.dismissed.len(),
            1,
            "linking outcome B must not prune outcome A's dismissal"
        );
        assert_eq!(after_link.dismissed[0].outcome_id, Some(id_a));

        // 5. With both A and B present in the meeting, B resolves to Tracked(other_action)
        //    while A stays Untracked, and accepting A (with the UI's resolved as_new())
        //    creates a separate tracked action and prunes A's dismissal cleanly.
        let both_res = resolve_meeting_outcomes(
            &after_link.actions,
            m1,
            &[outcome_a.clone(), outcome_b.clone()],
            |s| s.to_string(),
        );
        assert_eq!(both_res.outcomes[0], OutcomeResolution::Untracked);
        assert!(matches!(
            both_res.outcomes[1],
            OutcomeResolution::Tracked(a) if a.id == other_action.id
        ));
        let mut accept_a = sample_accept(m1, "Send the report", 10.0);
        accept_a.outcome_id = Some(id_a);
        let (tracked_a, created_tracked_a) = reloaded.accept(accept_a.as_new(), now).unwrap();
        assert!(created_tracked_a);
        assert_ne!(tracked_a.id, other_action.id);
        // Accepting A prunes A's dismissal cleanly.
        assert!(reloaded.read_all().unwrap().dismissed.is_empty());
    }

    #[test]
    fn stale_outcome_id_reappearing_after_omission_matches_accepted_and_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        let store = ActionStore::new(dir.path().join(FOLDER));
        let m_accepted = MeetingId::new();
        let m_dismissed = MeetingId::new();
        let now = ts("2026-11-02T10:30:00Z");

        // --- Accepted item: v1 (id_1) -> v2 (omitted) -> v3 (reappears with fresh id_2) ---
        let id_1 = OutcomeId::new();
        let mut accept_v1 = sample_accept(m_accepted, "Send supplier quote", 15.0);
        accept_v1.outcome_id = Some(id_1);
        let (tracked_x, created) = store.accept(accept_v1, now).unwrap();
        assert!(created);

        // Version 2 leaves X out, so prior_identities only carries an unrelated item.
        let prior_v2 = vec![crate::outcomes::OutcomeIdentity {
            id: OutcomeId::new(),
            kind: crate::outcomes::OutcomeKind::ActionItem,
            title: "Book catering".into(),
            owner: Some("Ada".into()),
            evidence: vec![StreamTime::from_secs_f64(60.0)],
        }];

        // Version 3 finds X again; carry_over_ids assigns a fresh ID != id_1.
        let mut v3_accepted = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Send supplier quote".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(15.0)],
        )];
        crate::outcomes::carry_over_ids(&prior_v2, &mut v3_accepted);
        let id_2 = v3_accepted[0].id.expect("carry_over_ids stamps fresh ID");
        assert_ne!(id_2, id_1);

        let all = store.read().unwrap();
        let res = resolve_meeting_outcomes(&all, m_accepted, &v3_accepted, |s| s.to_string());
        assert!(
            matches!(res.outcomes[0], OutcomeResolution::Tracked(a) if a.id == tracked_x.id),
            "stale recorded ID must still match the returned accepted item: {:?}",
            res.outcomes[0]
        );
        assert!(res.unmatched_tracked.is_empty());

        // Accepting the returned X (either single accept or accept_all) must NOT create a duplicate.
        let mut accept_v3 = sample_accept(m_accepted, "Send supplier quote", 15.0);
        accept_v3.outcome_id = Some(id_2);
        let (existing, created_dup) = store.accept(accept_v3.clone(), now).unwrap();
        assert!(!created_dup);
        assert_eq!(existing.id, tracked_x.id);
        assert_eq!(store.read().unwrap().len(), 1);

        let added_batch = store.accept_all(vec![accept_v3], now).unwrap();
        assert!(added_batch.is_empty());
        assert_eq!(store.read().unwrap().len(), 1);

        // Reworded version 3 on the same sole passage also matches (Stage 2b).
        let mut v3_reworded = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Email the supplier quote".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(15.0)],
        )];
        crate::outcomes::carry_over_ids(&prior_v2, &mut v3_reworded);
        let res_reworded =
            resolve_meeting_outcomes(&all, m_accepted, &v3_reworded, |s| s.to_string());
        assert!(
            matches!(res_reworded.outcomes[0], OutcomeResolution::Tracked(a) if a.id == tracked_x.id),
            "reworded returned item with stale recorded ID must still resolve as Tracked: {:?}",
            res_reworded.outcomes[0]
        );

        // --- Dismissed item: v1 (id_z1) -> v2 (omitted) -> v3 (reappears with fresh id_z2) ---
        let id_z1 = OutcomeId::new();
        let mut dismiss_v1 = sample_dismiss(m_dismissed, "Order cafe napkins", 25.0);
        dismiss_v1.outcome_id = Some(id_z1);
        let (saved_dismiss, created_d) = store.dismiss(dismiss_v1, now).unwrap();
        assert!(created_d);

        let mut v3_dismissed = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Order cafe napkins".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(25.0)],
        )];
        crate::outcomes::carry_over_ids(&[], &mut v3_dismissed);
        let id_z2 = v3_dismissed[0].id.expect("carry_over_ids stamps fresh ID");
        assert_ne!(id_z2, id_z1);

        let data = store.read_all().unwrap();
        let d_res = resolve_meeting_dismissals(
            &data.actions,
            &data.dismissed,
            m_dismissed,
            &v3_dismissed,
            |s| s.to_string(),
        );
        assert_eq!(
            d_res[0].map(|d| d.id),
            Some(saved_dismiss.id),
            "stale recorded ID must keep the returned dismissed item hidden from To review"
        );

        // Reworded version 3 on the same sole passage also stays dismissed (Stage 2b).
        let mut v3_dismissed_reworded = vec![Outcome::found(
            crate::outcomes::OutcomeKind::ActionItem,
            "Order extra cafe napkins".into(),
            Some("Grace".into()),
            None,
            vec![StreamTime::from_secs_f64(25.0)],
        )];
        crate::outcomes::carry_over_ids(&[], &mut v3_dismissed_reworded);
        let d_res_reworded = resolve_meeting_dismissals(
            &data.actions,
            &data.dismissed,
            m_dismissed,
            &v3_dismissed_reworded,
            |s| s.to_string(),
        );
        assert_eq!(
            d_res_reworded[0].map(|d| d.id),
            Some(saved_dismiss.id),
            "reworded returned dismissed item on same sole passage must stay hidden"
        );
    }
}
