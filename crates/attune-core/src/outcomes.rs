//! What a meeting came to, written after its final pass: the outcomes
//! (action items, decisions, open questions, risks and the meeting type's
//! own kinds), each citing the passages it came from, and the summary
//! under the meeting type's sections. The saved meeting's side panel and
//! the Markdown export read this; `attune_agents::Synthesis` writes it
//! (`outcomes.json`, [`crate::store::MeetingStore::save_outcomes`]).
//!
//! Outcomes cite the meeting by
//! stream time, as topics do ([`crate::topics`]): the start of each passage
//! they came from, found again on the saved transcript with
//! [`crate::topics::passage_at`]. Speakers in the text are the references
//! the model wrote, `{P1}` ([`crate::speakers::with_names`] puts names in),
//! so a voice named later shows by its name.
//!
//! The file also keeps what only the live meeting knew and the passes
//! need ([`Brief`]): the meeting type, the agenda and the loops the Live
//! Map left open at Stop. It is written with the brief at Stop, before the
//! final pass, so a meeting whose outcomes a quit cut short is found again
//! at the next launch.
//!
//! The person marks an outcome done, removes it, rewrites its title,
//! owner, due date or kind, or sends an action item to Reminders
//! ([`OutcomeEdit`]). What they did survives the outcomes being written
//! again: [`merge`] keeps their outcomes and drops a new one that repeats
//! one of them.
//!
//! A due date is kept as said ("by Friday", [`Due::Said`]) until the person
//! sets one ([`Due::On`]); a said one that names a date is read as that
//! date from the meeting's day ([`Due::day`], [`crate::date::Day::read`]).
//!
//! The summary is written in a format the person chooses
//! ([`SummaryFormat`]): the meeting type's sections, or one of the
//! built-in formats.
//!
//! Every summary the meeting has had is kept, oldest first
//! ([`MeetingOutcomes::summaries`], [`SummaryVersion`]): each one the model
//! wrote, each hand edit of a section, and each earlier one the person
//! made current again ([`SummaryEdit`]). The last is the summary shown,
//! exported and searched. Nothing is pruned: a version is a few kilobytes
//! of text, so a meeting edited a hundred times keeps well under a
//! megabyte. The history sits beside the outcomes' progress, not in it, so
//! writing the outcomes again, which starts from pending, keeps it.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::date::{Day, Timestamp};
use crate::meeting_types::MeetingType;
pub use crate::summary_formats::SummaryFormat;
use crate::time::StreamTime;

/// Persistent identifier of one outcome within its meeting, so tracked actions
/// and regenerated extractions refer to an outcome without depending on text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OutcomeId(pub Uuid);

impl OutcomeId {
    pub fn new() -> Self {
        OutcomeId(Uuid::new_v4())
    }
}

impl Default for OutcomeId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for OutcomeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One of the four kinds every meeting has, or a kind the meeting's type
/// looks for, by the name the type gives it.
/// Saved as its label: "Action item", "Decision", "Open question",
/// "Risk / blocker", or the type's name for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum OutcomeKind {
    ActionItem,
    Decision,
    OpenQuestion,
    Risk,
    Custom(String),
}

impl OutcomeKind {
    /// The kinds every meeting extracts, in the order they are shown.
    pub const CORE: [OutcomeKind; 4] = [
        OutcomeKind::ActionItem,
        OutcomeKind::Decision,
        OutcomeKind::OpenQuestion,
        OutcomeKind::Risk,
    ];

    /// "Action item", or a custom kind's name.
    pub fn label(&self) -> &str {
        match self {
            OutcomeKind::ActionItem => "Action item",
            OutcomeKind::Decision => "Decision",
            OutcomeKind::OpenQuestion => "Open question",
            OutcomeKind::Risk => "Risk / blocker",
            OutcomeKind::Custom(name) => name,
        }
    }

    /// A group of this kind's title: "Action items", or a custom kind's
    /// name.
    pub fn group_title(&self) -> &str {
        match self {
            OutcomeKind::ActionItem => "Action items",
            OutcomeKind::Decision => "Decisions",
            OutcomeKind::OpenQuestion => "Open questions",
            OutcomeKind::Risk => "Risks",
            OutcomeKind::Custom(name) => name,
        }
    }
}

impl From<String> for OutcomeKind {
    fn from(label: String) -> Self {
        Self::CORE
            .into_iter()
            .find(|kind| kind.label() == label)
            .unwrap_or(OutcomeKind::Custom(label))
    }
}

impl From<OutcomeKind> for String {
    fn from(kind: OutcomeKind) -> Self {
        kind.label().to_string()
    }
}

/// When an action item is due.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Due {
    /// As said, in the model's words ("by Friday"): saved as `due`.
    #[serde(rename = "due")]
    Said(String),
    /// A date the person set: saved as `due_on`, `2026-11-14`.
    #[serde(rename = "due_on")]
    On(Day),
}

impl Due {
    /// The date it names: the person's, or the one the words name counted
    /// from `said_on`, the meeting's day ("Friday", "14 Nov"); `None` for
    /// words that name no one date ("next sprint").
    pub fn day(&self, said_on: Day) -> Option<Day> {
        match self {
            Due::Said(words) => Day::read(words, said_on),
            Due::On(day) => Some(*day),
        }
    }
}

impl fmt::Display for Due {
    /// The words as said, or the date as `2026-11-14`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Due::Said(words) => f.write_str(words),
            Due::On(day) => day.fmt(f),
        }
    }
}

impl From<String> for Due {
    fn from(words: String) -> Self {
        Due::Said(words)
    }
}

impl From<&str> for Due {
    fn from(words: &str) -> Self {
        Due::Said(words.to_string())
    }
}

/// One thing the meeting came to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// Persistent identifier within this meeting. Absent in older saved
    /// meetings written before outcome IDs existed, which still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<OutcomeId>,
    pub kind: OutcomeKind,
    /// At most about 12 words, as the model wrote it.
    pub title: String,
    /// Who took it on, as said; action items only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The deadline as said, or the date the person set; action items
    /// only. A file written before dates were set holds only `due`.
    #[serde(flatten)]
    pub due: Option<Due>,
    /// The start of each passage it came from, in meeting order; never
    /// empty. The first places it in the meeting.
    pub evidence: Vec<StreamTime>,
    /// An action item the person has carried out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// The person removed it: never shown, kept so that writing the
    /// outcomes again cannot bring it back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    /// The person made it (an action item from a live loop) or rewrote it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// The title as the model wrote it, once the person rewrote it, so
    /// that a new extraction finding it again is known for the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_title: Option<String>,
    /// The kind the model gave it, once the person changed it (an open
    /// question made an action item), for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_kind: Option<OutcomeKind>,
    /// When the person last sent it to Reminders: sending it again asks
    /// first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_to_reminders: Option<Timestamp>,
}

/// A change the person makes to an outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutcomeEdit {
    /// Marks an action item done, or not done.
    Done(bool),
    Remove,
    /// Its fields as the person left them in its card.
    Revise(Revision),
    /// It was added to Reminders at this time.
    SentToReminders(Timestamp),
}

/// An outcome's fields as the person edits them in its card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub kind: OutcomeKind,
    /// A blank title leaves the title as it was.
    pub title: String,
    /// A blank owner is no owner.
    pub owner: Option<String>,
    pub due: Option<Due>,
}

impl Revision {
    /// `outcome`'s fields as they are: the card's starting point.
    pub fn of(outcome: &Outcome) -> Revision {
        Revision {
            kind: outcome.kind.clone(),
            title: outcome.title.clone(),
            owner: outcome.owner.clone(),
            due: outcome.due.clone(),
        }
    }
}

impl Outcome {
    /// An outcome as the model found it, nothing done to it yet.
    pub fn found(
        kind: OutcomeKind,
        title: String,
        owner: Option<String>,
        due: Option<String>,
        evidence: Vec<StreamTime>,
    ) -> Outcome {
        Outcome {
            id: None,
            kind,
            title,
            owner,
            due: due.map(Due::Said),
            evidence,
            done: false,
            removed: false,
            edited: false,
            suggested_title: None,
            suggested_kind: None,
            sent_to_reminders: None,
        }
    }

    /// Gives this outcome persistent identifier `id`.
    pub fn with_id(mut self, id: OutcomeId) -> Self {
        self.id = Some(id);
        self
    }

    /// The person made it, marked it done, removed it, rewrote it or sent
    /// it to Reminders: what writing the outcomes again keeps.
    pub fn is_the_persons(&self) -> bool {
        self.done || self.removed || self.edited || self.sent_to_reminders.is_some()
    }

    /// The date it is due, counted from `meeting_day` when it is due as
    /// said ([`Due::day`]).
    pub fn due_day(&self, meeting_day: Day) -> Option<Day> {
        self.due.as_ref()?.day(meeting_day)
    }

    /// Applies `edit`; false when it changes nothing.
    pub fn apply(&mut self, edit: &OutcomeEdit) -> bool {
        match edit {
            OutcomeEdit::Done(done) => {
                if self.done == *done {
                    return false;
                }
                self.done = *done;
            }
            OutcomeEdit::Remove => {
                if self.removed {
                    return false;
                }
                self.removed = true;
            }
            OutcomeEdit::Revise(revision) => return self.revise(revision),
            OutcomeEdit::SentToReminders(at) => self.sent_to_reminders = Some(*at),
        }
        true
    }

    /// Takes the card's fields; false when they are as they were. The
    /// model's title and kind are kept beside the person's the first time
    /// each changes, unless the person made the outcome.
    fn revise(&mut self, revision: &Revision) -> bool {
        let title = match revision.title.trim() {
            "" => self.title.clone(),
            title => title.to_string(),
        };
        let owner = revision
            .owner
            .as_deref()
            .map(str::trim)
            .filter(|owner| !owner.is_empty())
            .map(str::to_string);
        let due = match &revision.due {
            Some(Due::Said(words)) if words.trim().is_empty() => None,
            due => due.clone(),
        };
        if title == self.title
            && owner == self.owner
            && due == self.due
            && revision.kind == self.kind
        {
            return false;
        }
        let the_models =
            !self.edited || self.suggested_title.is_some() || self.suggested_kind.is_some();
        if the_models && title != self.title && self.suggested_title.is_none() {
            self.suggested_title = Some(self.title.clone());
        }
        if the_models && revision.kind != self.kind && self.suggested_kind.is_none() {
            self.suggested_kind = Some(self.kind.clone());
        }
        self.kind = revision.kind.clone();
        self.title = title;
        self.owner = owner;
        self.due = due;
        self.edited = true;
        true
    }

    /// Kind and title as shown, and as the model wrote them, ignoring case:
    /// the same outcome found again.
    fn keys(&self) -> [(OutcomeKind, String); 2] {
        let model_kind = self.suggested_kind.as_ref().unwrap_or(&self.kind);
        let model_title = self.suggested_title.as_ref().unwrap_or(&self.title);
        [
            (self.kind.clone(), self.title.to_lowercase()),
            (model_kind.clone(), model_title.to_lowercase()),
        ]
    }
}

/// Identity snapshot of a previously written outcome, kept in [`Brief`] while
/// outcomes are written again so unambiguous one-to-one matches keep their
/// [`OutcomeId`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeIdentity {
    pub id: OutcomeId,
    pub kind: OutcomeKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<StreamTime>,
}

fn norm_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn norm_evidence(evidence: &[StreamTime]) -> Vec<StreamTime> {
    let mut out = evidence.to_vec();
    out.sort();
    out.dedup();
    out
}

fn ev_overlaps(a: &[StreamTime], b: &[StreamTime]) -> bool {
    !a.is_empty() && !b.is_empty() && a.iter().any(|t| b.contains(t))
}

fn ev_disjoint(a: &[StreamTime], b: &[StreamTime]) -> bool {
    !a.is_empty() && !b.is_empty() && !ev_overlaps(a, b)
}

fn owners_conflict(a: Option<&str>, b: Option<&str>) -> bool {
    match (
        a.map(norm_text).filter(|s| !s.is_empty()),
        b.map(norm_text).filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// Assigns a fresh [`OutcomeId`] to every outcome in `outcomes` that lacks one.
pub fn ensure_ids(outcomes: &mut [Outcome]) {
    for outcome in outcomes {
        if outcome.id.is_none() {
            outcome.id = Some(OutcomeId::new());
        }
    }
}

/// Carries [`OutcomeId`]s from `prior` onto newly `extracted` outcomes only
/// when the match is unambiguous and one-to-one, then assigns fresh IDs to
/// every remaining outcome without one.
///
/// Pass 1 matches identical `(kind, normalized title, exact evidence)` with
/// compatible owners when unique on both sides. Pass 2 matches reworded titles
/// of the same kind on exact same non-empty evidence with compatible owners
/// only when no other prior or extracted outcome of that kind shares any of
/// those passages. Ambiguous cases (e.g. one passage yielding two outcomes, or
/// only title / partial evidence agreeing) receive fresh IDs so they are never
/// merged silently.
pub fn carry_over_ids(prior: &[OutcomeIdentity], extracted: &mut [Outcome]) {
    if prior.is_empty() {
        ensure_ids(extracted);
        return;
    }
    let p_norm: Vec<(String, Vec<StreamTime>)> = prior
        .iter()
        .map(|p| (norm_text(&p.title), norm_evidence(&p.evidence)))
        .collect();
    let e_norm: Vec<(String, Vec<StreamTime>)> = extracted
        .iter()
        .map(|e| (norm_text(&e.title), norm_evidence(&e.evidence)))
        .collect();

    let mut p_used = vec![false; prior.len()];
    let mut e_used = vec![false; extracted.len()];

    // Pre-mark outcomes that already carry a known prior ID.
    for (ei, outcome) in extracted.iter().enumerate() {
        if let Some(id) = outcome.id {
            e_used[ei] = true;
            if let Some(pi) = prior.iter().position(|p| p.id == id) {
                p_used[pi] = true;
            }
        }
    }

    // Pass 1: exact (kind, title, evidence) with compatible owners, strictly 1-to-1.
    let mut exact_pairs = Vec::new();
    for pi in 0..prior.len() {
        if p_used[pi] {
            continue;
        }
        for ei in 0..extracted.len() {
            if e_used[ei] {
                continue;
            }
            if prior[pi].kind == extracted[ei].kind
                && !p_norm[pi].0.is_empty()
                && p_norm[pi].0 == e_norm[ei].0
                && p_norm[pi].1 == e_norm[ei].1
                && !owners_conflict(prior[pi].owner.as_deref(), extracted[ei].owner.as_deref())
            {
                exact_pairs.push((pi, ei));
            }
        }
    }
    for &(pi, ei) in &exact_pairs {
        let p_deg = exact_pairs.iter().filter(|&&(p, _)| p == pi).count();
        let e_deg = exact_pairs.iter().filter(|&&(_, e)| e == ei).count();
        if p_deg == 1 && e_deg == 1 {
            extracted[ei].id = Some(prior[pi].id);
            p_used[pi] = true;
            e_used[ei] = true;
        }
    }

    // Pass 2: reworded title with exact same non-empty evidence and compatible
    // owners, only when that evidence set is strictly 1-to-1 across the entire
    // prior and extracted lists for that kind.
    for pi in 0..prior.len() {
        if p_used[pi] || p_norm[pi].1.is_empty() {
            continue;
        }
        let kind = &prior[pi].kind;
        let p_ev = &p_norm[pi].1;
        let prior_touching = (0..prior.len())
            .filter(|&k| prior[k].kind == *kind && ev_overlaps(&p_norm[k].1, p_ev))
            .count();
        if prior_touching != 1 {
            continue;
        }
        let extracted_touching: Vec<usize> = (0..extracted.len())
            .filter(|&k| extracted[k].kind == *kind && ev_overlaps(&e_norm[k].1, p_ev))
            .collect();
        if extracted_touching.len() != 1 {
            continue;
        }
        let ei = extracted_touching[0];
        if e_used[ei] {
            continue;
        }
        if e_norm[ei].1 == *p_ev
            && !owners_conflict(prior[pi].owner.as_deref(), extracted[ei].owner.as_deref())
        {
            // Never carry over on evidence alone if either side's title matches a
            // different outcome of the same kind (e.g. swapped citations).
            let extracted_title_matches_other_prior = !e_norm[ei].0.is_empty()
                && (0..prior.len())
                    .any(|k| k != pi && prior[k].kind == *kind && p_norm[k].0 == e_norm[ei].0);
            let prior_title_matches_other_extracted = !p_norm[pi].0.is_empty()
                && (0..extracted.len())
                    .any(|k| k != ei && extracted[k].kind == *kind && e_norm[k].0 == p_norm[pi].0);
            if !extracted_title_matches_other_prior && !prior_title_matches_other_extracted {
                extracted[ei].id = Some(prior[pi].id);
                p_used[pi] = true;
                e_used[ei] = true;
            }
        }
    }

    ensure_ids(extracted);
}

/// A new extraction merged into the outcomes saved before: the person's
/// are kept ([`Outcome::is_the_persons`]),
/// the model's untouched ones are replaced, and a new one that matches a kept
/// one by [`OutcomeId`], or (for legacy outcomes without IDs) by kind, title
/// and compatible evidence/owner, is dropped.
pub fn merge(existing: &[Outcome], extracted: Vec<Outcome>) -> Vec<Outcome> {
    let kept: Vec<Outcome> = existing
        .iter()
        .filter(|o| o.is_the_persons())
        .cloned()
        .collect();
    let kept_ids: HashSet<OutcomeId> = kept.iter().filter_map(|o| o.id).collect();
    let new: Vec<Outcome> = extracted
        .into_iter()
        .filter(|o| {
            if let Some(id) = o.id
                && kept_ids.contains(&id)
            {
                return false;
            }
            let key = (o.kind.clone(), o.title.to_lowercase());
            !kept.iter().any(|k| {
                // If both carry distinct persistent IDs, never collapse them by title.
                if k.id.is_some() && o.id.is_some() && k.id != o.id {
                    return false;
                }
                k.keys().contains(&key)
                    && !ev_disjoint(&k.evidence, &o.evidence)
                    && !owners_conflict(k.owner.as_deref(), o.owner.as_deref())
            })
        })
        .collect();
    kept.into_iter().chain(new).collect()
}

/// One section of the summary, in the order the format gives them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummarySection {
    pub title: String,
    pub body: SectionBody,
}

/// How a summary came to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "made", rename_all = "snake_case")]
pub enum Made {
    /// The model wrote it, in its version's format.
    Written,
    /// The person edited a section of the one before it.
    Edited,
    /// The person made version `from` (counted from 0) current again.
    Restored { from: usize },
}

/// One summary a meeting has had.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryVersion {
    /// When it was made; `None` for the summary a meeting had before
    /// versions were kept, whose time no file recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Timestamp>,
    #[serde(flatten)]
    pub made: Made,
    /// The format its sections are in: the one it was written in, or that
    /// of the version it was edited or restored from. Absent is Standard.
    #[serde(default, skip_serializing_if = "SummaryFormat::is_standard")]
    pub format: SummaryFormat,
    pub sections: Vec<SummarySection>,
}

/// A change the person makes to the summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummaryEdit {
    /// The text of section `section`, one the model wrote, as the person
    /// typed it. A section listing outcomes is not edited here: it shows
    /// the Outcomes list, where its items are edited.
    Section { section: usize, text: String },
    /// Makes version `version` current again, as a new version.
    Restore(usize),
}

/// What a summary section holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionBody {
    /// Markdown the model wrote under the heading.
    Written(String),
    /// The meeting's outcomes of this kind, listed from [`Written::outcomes`]
    /// so the summary never disagrees with the Outcomes list.
    Outcomes(OutcomeKind),
}

/// The kind of a loop the Live Map left open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopKind {
    Question,
    Parked,
    Disagreement,
}

impl LoopKind {
    pub const ALL: [LoopKind; 3] = [LoopKind::Question, LoopKind::Parked, LoopKind::Disagreement];

    /// As the model writes it.
    pub fn code(self) -> &'static str {
        match self {
            LoopKind::Question => "question",
            LoopKind::Parked => "parked",
            LoopKind::Disagreement => "disagreement",
        }
    }

    pub fn from_code(code: &str) -> Option<LoopKind> {
        Self::ALL.into_iter().find(|kind| kind.code() == code)
    }
}

/// A loop still open or parked when the meeting stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOpen {
    /// The Live Map's ID ("L2").
    pub id: String,
    pub kind: LoopKind,
    pub text: String,
    /// The start of each passage that raised it.
    pub raised: Vec<StreamTime>,
}

/// What the passes need that only the live meeting knew.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brief {
    /// The type the meeting ran with: a built-in kept by its ID (an
    /// unknown one reads as General), one of the person's whole, so the
    /// passes and Continue still read it after the person edits or deletes
    /// it ([`crate::meeting_types::stored`]).
    #[serde(with = "crate::meeting_types::stored")]
    pub meeting_type: MeetingType,
    /// The agenda the person typed, one line per item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agenda: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_loops: Vec<LeftOpen>,
    /// For an old Swift Attune meeting: its package, which the passes read
    /// the transcript from and never write. Its outcomes are kept in a
    /// folder of their own in the meetings folder, named by its ID and
    /// holding only `outcomes.json`. `None` for an Attune meeting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swift_package: Option<PathBuf>,
    /// No Live Map heard the meeting (it was imported, with the Live Map
    /// on): the passes map its saved transcript first, saving its topics
    /// and adding the loops it leaves open.
    /// False once mapped, and in a file written before imports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmapped: bool,
    /// The outcomes the person made or changed that the passes must keep
    /// ([`merge`]): action items made from loops while the meeting
    /// recorded, and, while the outcomes are written again, those the
    /// person had marked done, removed or rewritten. Empty once written:
    /// they are among the outcomes then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Outcome>,
    /// Identities of the previously written outcomes while outcomes are written
    /// again, so unambiguous one-to-one matches carry over their [`OutcomeId`].
    /// Empty once written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_identities: Vec<OutcomeIdentity>,
    /// The format the summary is written in next, and is being written in
    /// while it differs from [`MeetingOutcomes::summary_format`]. Absent is
    /// Standard, as every summary was before formats.
    #[serde(default, skip_serializing_if = "SummaryFormat::is_standard")]
    pub summary_format: SummaryFormat,
}

/// The outcomes, once written, and how their summary's writing went (the
/// summary itself is among [`MeetingOutcomes::summaries`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub outcomes: Vec<Outcome>,
    /// A title the model suggests for a meeting that had none of its own,
    /// written with them: offered to the person, never set on its own.
    /// Absent in a file written before suggestions, which still reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What a long meeting's outcomes and summary leave out, for the person
    /// to read beside them: the parts of the meeting the model could not
    /// read, or the summary it could not write, and why. Written again
    /// (Try again) to fill it in. Absent when nothing is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
    /// Why the summary could not be written again in the format last
    /// chosen; the summary before it stays. Absent once one is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_failed: Option<String>,
    /// A long meeting's parts, as the model summed each up, from where each
    /// starts: what its summary is written from, in any format, without
    /// reading the parts again. Empty for a meeting read whole, and in a
    /// file written before formats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<PartSummary>,
}

/// A part of a long meeting, as the model summed it up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartSummary {
    /// Where the part starts.
    pub from: StreamTime,
    pub text: String,
}

impl Written {
    /// The outcomes a person sees: every one but those they removed.
    pub fn shown(&self) -> impl Iterator<Item = &Outcome> {
        self.outcomes.iter().filter(|o| !o.removed)
    }

    /// The outcomes shown, grouped as shown and exported: the core kinds,
    /// then the meeting type's kinds in the order they first occur; a kind
    /// with none is left out.
    pub fn groups(&self) -> Vec<(&OutcomeKind, Vec<&Outcome>)> {
        let mut kinds: Vec<&OutcomeKind> = OutcomeKind::CORE.iter().collect();
        for outcome in self.shown() {
            if !kinds.contains(&&outcome.kind) {
                kinds.push(&outcome.kind);
            }
        }
        kinds
            .into_iter()
            .filter_map(|kind| {
                let matching: Vec<&Outcome> = self.of_kind(kind).collect();
                (!matching.is_empty()).then_some((kind, matching))
            })
            .collect()
    }

    /// The outcomes shown of one kind, in the order they were found.
    pub fn of_kind<'a>(&'a self, kind: &'a OutcomeKind) -> impl Iterator<Item = &'a Outcome> {
        self.shown().filter(move |o| &o.kind == kind)
    }

    /// Applies `edit` to the first outcome equal to `seen` (the outcome as
    /// the person saw it). False when none is, as when the outcomes were
    /// written again meanwhile.
    pub fn edit(&mut self, seen: &Outcome, edit: &OutcomeEdit) -> bool {
        let found = self.outcomes.iter_mut().find(|o| *o == seen);
        found.map(|o| o.apply(edit)).is_some()
    }
}

/// Where a meeting's outcomes are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Progress {
    /// To be written once the final transcript is in.
    Pending,
    /// A meeting too long for one request, being written in parts:
    /// `parts_read` of its `parts` are read. Written from the start again
    /// after a quit, as a pending one is.
    Writing {
        parts_read: u32,
        parts: u32,
    },
    Written(Written),
    /// They could not be written; the reason a person can read. Not retried
    /// on its own.
    Failed {
        reason: String,
    },
}

/// The contents of a meeting's `outcomes.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingOutcomes {
    pub brief: Brief,
    pub progress: Progress,
    /// Every summary the meeting has had, oldest first; the last is the
    /// current one. Kept while the outcomes are written again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summaries: Vec<SummaryVersion>,
}

impl MeetingOutcomes {
    /// Outcomes with no summary yet.
    pub fn new(brief: Brief, progress: Progress) -> MeetingOutcomes {
        MeetingOutcomes {
            brief,
            progress,
            summaries: Vec::new(),
        }
    }

    /// The current summary: the last version.
    pub fn summary(&self) -> Option<&SummaryVersion> {
        self.summaries.last()
    }

    /// The format the current summary is in; Standard without one.
    pub fn summary_format(&self) -> SummaryFormat {
        self.summary().map(|s| s.format.clone()).unwrap_or_default()
    }

    /// The format the summary is being written in again, while it is: the
    /// person chose another for a meeting whose outcomes are written.
    pub fn summary_writing(&self) -> Option<SummaryFormat> {
        match &self.progress {
            Progress::Written(_) if self.summary_format() != self.brief.summary_format => {
                Some(self.brief.summary_format.clone())
            }
            _ => None,
        }
    }

    /// A summary the model wrote in `format` at `at`, made current; the
    /// one before stays among the earlier versions.
    pub fn add_summary(
        &mut self,
        format: SummaryFormat,
        sections: Vec<SummarySection>,
        at: Timestamp,
    ) {
        self.summaries.push(SummaryVersion {
            at: Some(at),
            made: Made::Written,
            format,
            sections,
        });
    }

    /// Applies the person's `edit` at `at`, made as version `seen` was
    /// current. False when another version is current now (the summary
    /// was written again meanwhile), or the edit names no section the
    /// model wrote or no version. An edit that changes nothing adds no
    /// version.
    pub fn edit_summary(&mut self, seen: usize, edit: &SummaryEdit, at: Timestamp) -> bool {
        let Some(current) = self
            .summaries
            .last()
            .filter(|_| seen + 1 == self.summaries.len())
        else {
            return false;
        };
        let next = match edit {
            SummaryEdit::Section { section, text } => {
                let Some(SectionBody::Written(before)) =
                    current.sections.get(*section).map(|s| &s.body)
                else {
                    return false;
                };
                if before == text {
                    return true;
                }
                let mut sections = current.sections.clone();
                sections[*section].body = SectionBody::Written(text.clone());
                SummaryVersion {
                    at: Some(at),
                    made: Made::Edited,
                    format: current.format.clone(),
                    sections,
                }
            }
            SummaryEdit::Restore(version) => {
                if *version == seen {
                    return true;
                }
                let Some(earlier) = self.summaries.get(*version) else {
                    return false;
                };
                // Its format is the one asked for now, or the synthesis
                // would take it for a format still to be written.
                self.brief.summary_format = earlier.format.clone();
                SummaryVersion {
                    at: Some(at),
                    made: Made::Restored { from: *version },
                    ..earlier.clone()
                }
            }
        };
        self.summaries.push(next);
        true
    }

    /// Applies `edit` to `seen`, one of the written outcomes as the person
    /// saw it. False when they are not written, or `seen` is no longer
    /// among them.
    pub fn edit(&mut self, seen: &Outcome, edit: &OutcomeEdit) -> bool {
        match &mut self.progress {
            Progress::Written(written) => written.edit(seen, edit),
            Progress::Pending | Progress::Writing { .. } | Progress::Failed { .. } => false,
        }
    }

    /// The outcomes the person made or changed, which the passes keep when
    /// they write the outcomes again: among those written, else in the
    /// brief (while they are written, or after that failed).
    pub fn the_persons(&self) -> Vec<Outcome> {
        match &self.progress {
            Progress::Written(written) => written
                .outcomes
                .iter()
                .filter(|o| o.is_the_persons())
                .cloned()
                .collect(),
            Progress::Pending | Progress::Writing { .. } | Progress::Failed { .. } => {
                self.brief.kept.clone()
            }
        }
    }

    /// Persistent identities of the outcomes written so far (including removed
    /// ones so regeneration keeps recognizing them), to carry over on
    /// regeneration when a new extraction matches unambiguously one-to-one.
    pub fn prior_identities(&self) -> Vec<OutcomeIdentity> {
        match &self.progress {
            Progress::Written(written) => written
                .outcomes
                .iter()
                .filter_map(|o| {
                    let id = o.id?;
                    Some(OutcomeIdentity {
                        id,
                        kind: o.suggested_kind.clone().unwrap_or_else(|| o.kind.clone()),
                        title: o.suggested_title.clone().unwrap_or_else(|| o.title.clone()),
                        owner: o.owner.clone(),
                        evidence: o.evidence.clone(),
                    })
                })
                .collect(),
            Progress::Pending | Progress::Writing { .. } | Progress::Failed { .. } => {
                self.brief.prior_identities.clone()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(kind: OutcomeKind, title: &str) -> Outcome {
        Outcome::found(
            kind,
            title.into(),
            None,
            None,
            vec![StreamTime::from_secs_f64(1.0)],
        )
    }

    fn edited(mut outcome: Outcome, edit: OutcomeEdit) -> Outcome {
        assert!(outcome.apply(&edit), "{edit:?} changes {outcome:?}");
        outcome
    }

    /// `outcome` with only its title changed in the card.
    fn retitle(outcome: &Outcome, title: &str) -> OutcomeEdit {
        OutcomeEdit::Revise(Revision {
            title: title.into(),
            ..Revision::of(outcome)
        })
    }

    #[test]
    fn merge_keeps_the_persons_outcomes_and_drops_the_same_ones_found_again() {
        let contract = outcome(OutcomeKind::ActionItem, "Send the contract");
        let existing = vec![
            edited(contract.clone(), OutcomeEdit::Done(true)),
            edited(
                outcome(OutcomeKind::Decision, "Launch on Thursday"),
                retitle(
                    &outcome(OutcomeKind::Decision, "Launch on Thursday"),
                    "Launch on Thursday the 12th",
                ),
            ),
            edited(outcome(OutcomeKind::Risk, "Rain"), OutcomeEdit::Remove),
            // Untouched: the new extraction replaces it.
            outcome(OutcomeKind::OpenQuestion, "Who pays?"),
        ];
        let extracted = vec![
            // Found again, in another case: the person's stays.
            outcome(OutcomeKind::ActionItem, "send the contract"),
            // Found again under the title the model first gave.
            outcome(OutcomeKind::Decision, "Launch on Thursday"),
            outcome(OutcomeKind::Risk, "Rain"),
            outcome(OutcomeKind::OpenQuestion, "Who pays for the venue?"),
            // The same title as a kept one, another kind: new.
            outcome(OutcomeKind::Decision, "Send the contract"),
        ];
        let merged = merge(&existing, extracted);
        let shown: Vec<(&str, bool, bool)> = merged
            .iter()
            .map(|o| (o.title.as_str(), o.done, o.removed))
            .collect();
        assert_eq!(
            shown,
            [
                ("Send the contract", true, false),
                ("Launch on Thursday the 12th", false, false),
                ("Rain", false, true),
                ("Who pays for the venue?", false, false),
                ("Send the contract", false, false),
            ]
        );
        assert_eq!(
            merged[1].suggested_title.as_deref(),
            Some("Launch on Thursday")
        );
    }

    #[test]
    fn edits_mark_rewrite_and_remove_and_the_removed_are_not_shown() {
        let first = outcome(OutcomeKind::ActionItem, "Send the contract");
        let mut written = Written {
            outcomes: vec![first.clone(), outcome(OutcomeKind::Decision, "Go")],
            ..Written::default()
        };
        assert!(written.edit(&first, &retitle(&first, "  Send it  ")));
        let rewritten = written.outcomes[0].clone();
        assert_eq!(rewritten.title, "Send it");
        assert_eq!(
            rewritten.suggested_title.as_deref(),
            Some("Send the contract")
        );
        // A second rewrite keeps what the model wrote.
        assert!(written.edit(&rewritten, &retitle(&rewritten, "Send it today")));
        assert_eq!(
            written.outcomes[0].suggested_title.as_deref(),
            Some("Send the contract")
        );
        // An empty title changes nothing; an outcome no longer there is
        // not found.
        let current = written.outcomes[0].clone();
        assert!(written.edit(&current, &retitle(&current, " ")));
        assert_eq!(written.outcomes[0], current);
        assert!(!written.edit(&first, &OutcomeEdit::Done(true)));
        assert!(written.edit(&current, &OutcomeEdit::Done(true)));
        assert!(written.outcomes[0].done);

        let decision = written.outcomes[1].clone();
        assert!(written.edit(&decision, &OutcomeEdit::Remove));
        assert_eq!(written.shown().count(), 1);
        let groups: Vec<&str> = written
            .groups()
            .iter()
            .map(|(kind, _)| kind.group_title())
            .collect();
        assert_eq!(groups, ["Action items"]);
    }

    #[test]
    fn revising_sets_owner_due_and_kind_and_merge_still_knows_the_models_outcome() {
        let question = outcome(OutcomeKind::OpenQuestion, "Which supplier do we call?");
        let friday = Day::from_civil(2026, 11, 13).unwrap();
        // Made an action item, with an owner and a date, the title as it was.
        let made = edited(
            question.clone(),
            OutcomeEdit::Revise(Revision {
                kind: OutcomeKind::ActionItem,
                owner: Some("  Ada ".into()),
                due: Some(Due::On(friday)),
                ..Revision::of(&question)
            }),
        );
        assert_eq!(made.kind, OutcomeKind::ActionItem);
        assert_eq!(made.owner.as_deref(), Some("Ada"));
        assert_eq!(made.due, Some(Due::On(friday)));
        assert_eq!(made.suggested_kind, Some(OutcomeKind::OpenQuestion));
        assert_eq!(made.suggested_title, None, "the title is the model's still");
        assert!(made.is_the_persons());
        // The same fields again change nothing; a blank owner is none.
        let mut same = made.clone();
        assert!(!same.apply(&OutcomeEdit::Revise(Revision::of(&made))));
        let unowned = edited(
            made.clone(),
            OutcomeEdit::Revise(Revision {
                owner: Some(" ".into()),
                ..Revision::of(&made)
            }),
        );
        assert_eq!(unowned.owner, None);
        // A title rewritten after keeps the model's kind and title both.
        let rewritten = edited(made.clone(), retitle(&made, "Call the supplier"));
        assert_eq!(
            rewritten.suggested_title.as_deref(),
            Some("Which supplier do we call?")
        );
        assert_eq!(rewritten.suggested_kind, Some(OutcomeKind::OpenQuestion));

        // Found again as the model first wrote it: the person's stays alone.
        let merged = merge(
            &[rewritten],
            vec![
                outcome(OutcomeKind::OpenQuestion, "which supplier do we call?"),
                outcome(OutcomeKind::Decision, "Use the local supplier"),
            ],
        );
        let titles: Vec<&str> = merged.iter().map(|o| o.title.as_str()).collect();
        assert_eq!(titles, ["Call the supplier", "Use the local supplier"]);

        // One the person made from a loop keeps no model's title.
        let mut from_loop = outcome(OutcomeKind::ActionItem, "Check the VAT rules");
        from_loop.edited = true;
        let renamed = edited(from_loop.clone(), retitle(&from_loop, "Check Dutch VAT"));
        assert_eq!(renamed.suggested_title, None);
    }

    #[test]
    fn a_due_date_is_said_until_the_person_sets_one_and_said_ones_read_from_the_meetings_day() {
        // Wednesday 11 November 2026.
        let meeting_day = Day::from_civil(2026, 11, 11).unwrap();
        let said = |words: &str| Due::Said(words.into()).day(meeting_day);
        assert_eq!(said("by Friday"), Day::from_civil(2026, 11, 13));
        assert_eq!(said("before the supplier call"), None);
        let set = Day::from_civil(2026, 12, 1).unwrap();
        assert_eq!(Due::On(set).day(meeting_day), Some(set));

        // On disk: as said under `due`, as set under `due_on`.
        let mut item = outcome(OutcomeKind::ActionItem, "Send it");
        item.due = Some("by Friday".into());
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["due"], "by Friday");
        assert!(json.get("due_on").is_none());
        item.due = Some(Due::On(set));
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["due_on"], "2026-12-01");
        assert!(json.get("due").is_none());
        let read: Outcome = serde_json::from_value(json).unwrap();
        assert_eq!(read, item);
    }

    #[test]
    fn sending_to_reminders_is_the_persons_and_is_kept() {
        let item = outcome(OutcomeKind::ActionItem, "Send the contract");
        let at = Timestamp::from_unix(1_762_900_000);
        let sent = edited(item.clone(), OutcomeEdit::SentToReminders(at));
        assert_eq!(sent.sent_to_reminders, Some(at));
        let merged = merge(std::slice::from_ref(&sent), vec![item]);
        assert_eq!(merged, [sent]);
    }

    #[test]
    fn summary_formats_save_by_id_and_an_unknown_one_reads_as_standard() {
        assert_eq!(
            serde_json::to_string(&SummaryFormat::DecisionsAndActions).unwrap(),
            r#""decisions-and-actions""#
        );
        for format in SummaryFormat::BUILT_IN {
            assert_eq!(SummaryFormat::from_id(format.id()), format);
        }
        let read: SummaryFormat = serde_json::from_str(r#""haiku""#).unwrap();
        assert_eq!(read, SummaryFormat::Standard);
        // A brief and a written summary from before formats are Standard,
        // and nothing is being written again.
        let old = MeetingOutcomes::new(
            serde_json::from_str(r#"{"meeting_type":"general"}"#).unwrap(),
            Progress::Written(serde_json::from_str(r#"{"outcomes":[]}"#).unwrap()),
        );
        assert_eq!(old.brief.summary_format, SummaryFormat::Standard);
        assert_eq!(old.summary_writing(), None);
        let mut asked = old.clone();
        asked.brief.summary_format = SummaryFormat::Brief;
        assert_eq!(asked.summary_writing(), Some(SummaryFormat::Brief));
        let json = serde_json::to_value(&old.brief).unwrap();
        assert!(json.get("summary_format").is_none(), "{json}");
    }

    fn written_section(title: &str, text: &str) -> SummarySection {
        SummarySection {
            title: title.into(),
            body: SectionBody::Written(text.into()),
        }
    }

    fn texts(version: &SummaryVersion) -> Vec<String> {
        version
            .sections
            .iter()
            .map(|s| match &s.body {
                SectionBody::Written(text) => text.clone(),
                SectionBody::Outcomes(kind) => format!("<{}>", kind.label()),
            })
            .collect()
    }

    #[test]
    fn summary_edits_and_restores_add_versions_and_keep_every_earlier_one() {
        let at = |s: i64| Timestamp::from_unix(1_762_900_000 + s);
        let mut outcomes =
            MeetingOutcomes::new(Brief::default(), Progress::Written(Written::default()));
        assert_eq!(outcomes.summary(), None);
        outcomes.add_summary(
            SummaryFormat::Standard,
            vec![
                written_section("Overview", "We met."),
                SummarySection {
                    title: "Action items".into(),
                    body: SectionBody::Outcomes(OutcomeKind::ActionItem),
                },
            ],
            at(0),
        );
        // A section rewritten: a new version, edited by hand, the listing
        // section as it was.
        let edit = SummaryEdit::Section {
            section: 0,
            text: "We met and agreed.".into(),
        };
        assert!(outcomes.edit_summary(0, &edit, at(10)));
        let current = outcomes.summary().unwrap();
        assert_eq!(current.made, Made::Edited);
        assert_eq!(current.at, Some(at(10)));
        assert_eq!(texts(current), ["We met and agreed.", "<Action item>"]);
        assert_eq!(texts(&outcomes.summaries[0]), ["We met.", "<Action item>"]);
        // The same words again change nothing; a listing section, a
        // section not there and a version no longer current are refused.
        assert!(outcomes.edit_summary(1, &edit, at(11)));
        assert_eq!(outcomes.summaries.len(), 2);
        let listing = SummaryEdit::Section {
            section: 1,
            text: "- Send it".into(),
        };
        assert!(!outcomes.edit_summary(1, &listing, at(12)));
        let missing = SummaryEdit::Section {
            section: 5,
            text: "x".into(),
        };
        assert!(!outcomes.edit_summary(1, &missing, at(12)));
        assert!(
            !outcomes.edit_summary(0, &edit, at(12)),
            "seen when 0 was current"
        );
        assert_eq!(outcomes.summaries.len(), 2);

        // Written again in another format, then the first restored: a new
        // version, its format asked for, nothing lost.
        outcomes.brief.summary_format = SummaryFormat::Brief;
        outcomes.add_summary(
            SummaryFormat::Brief,
            vec![written_section("In brief", "- Met")],
            at(20),
        );
        assert_eq!(outcomes.summary_writing(), None);
        assert!(outcomes.edit_summary(2, &SummaryEdit::Restore(1), at(30)));
        let restored = outcomes.summary().unwrap();
        assert_eq!(restored.made, Made::Restored { from: 1 });
        assert_eq!(restored.at, Some(at(30)));
        assert_eq!(restored.format, SummaryFormat::Standard);
        assert_eq!(texts(restored), ["We met and agreed.", "<Action item>"]);
        assert_eq!(outcomes.brief.summary_format, SummaryFormat::Standard);
        assert_eq!(outcomes.summary_writing(), None);
        assert_eq!(outcomes.summaries.len(), 4);
        // Restoring the current one, or one not there, adds nothing.
        assert!(outcomes.edit_summary(3, &SummaryEdit::Restore(3), at(31)));
        assert!(!outcomes.edit_summary(3, &SummaryEdit::Restore(9), at(31)));
        assert_eq!(outcomes.summaries.len(), 4);

        // On disk and back, as saved.
        let json = serde_json::to_value(&outcomes).unwrap();
        assert_eq!(json["summaries"][1]["made"], "edited");
        assert_eq!(json["summaries"][3]["made"], "restored");
        assert_eq!(json["summaries"][3]["from"], 1);
        assert_eq!(json["summaries"][2]["format"], "brief");
        assert_eq!(json["summaries"][1]["at"], "2025-11-11T22:26:50Z");
        let read: MeetingOutcomes = serde_json::from_value(json).unwrap();
        assert_eq!(read, outcomes);
    }

    #[test]
    fn an_outcome_without_the_persons_marks_reads_and_writes_as_before() {
        let json = r#"{"kind":"Decision","title":"Go","evidence":[1.0]}"#;
        let read: Outcome = serde_json::from_str(json).unwrap();
        assert_eq!(read, outcome(OutcomeKind::Decision, "Go"));
        assert_eq!(serde_json::to_string(&read).unwrap(), json);
        // An action item as written before dates were set: due as said.
        let json = r#"{"kind":"Action item","title":"Send it","owner":"{P1}","due":"by Friday","evidence":[1.0],"done":true}"#;
        let read: Outcome = serde_json::from_str(json).unwrap();
        assert_eq!(read.due, Some(Due::Said("by Friday".into())));
        assert!(read.done);
        assert_eq!(serde_json::to_string(&read).unwrap(), json);
    }

    #[test]
    fn kinds_save_as_their_labels_and_unknown_labels_are_the_types_own() {
        let json =
            serde_json::to_string(&[OutcomeKind::Risk, OutcomeKind::Custom("Pain point".into())])
                .unwrap();
        assert_eq!(json, r#"["Risk / blocker","Pain point"]"#);
        let read: Vec<OutcomeKind> = serde_json::from_str(&json).unwrap();
        assert_eq!(
            read,
            [OutcomeKind::Risk, OutcomeKind::Custom("Pain point".into())]
        );
    }

    #[test]
    fn groups_put_the_core_kinds_first_then_the_types_kinds_as_they_occur() {
        let written = Written {
            outcomes: vec![
                outcome(OutcomeKind::Custom("Objection".into()), "Too dear"),
                outcome(OutcomeKind::Decision, "Pilot the UK entity"),
                outcome(OutcomeKind::Custom("Budget".into()), "Nine thousand"),
                outcome(OutcomeKind::ActionItem, "Send the contract"),
                outcome(OutcomeKind::Custom("Objection".into()), "No time"),
            ],
            ..Written::default()
        };
        let groups: Vec<(String, usize)> = written
            .groups()
            .iter()
            .map(|(kind, items)| (kind.group_title().to_string(), items.len()))
            .collect();
        assert_eq!(
            groups,
            [
                ("Action items".to_string(), 1),
                ("Decisions".to_string(), 1),
                ("Objection".to_string(), 2),
                ("Budget".to_string(), 1),
            ]
        );
    }

    #[test]
    fn carry_over_ids_preserves_unambiguous_one_to_one_and_splits_ambiguous() {
        let id_budget = OutcomeId::new();
        let id_report_a = OutcomeId::new();
        let id_report_b = OutcomeId::new();
        let id_split = OutcomeId::new();
        let id_partial = OutcomeId::new();

        let prior = vec![
            OutcomeIdentity {
                id: id_budget,
                kind: OutcomeKind::ActionItem,
                title: "Draft budget".into(),
                owner: Some("Ada".into()),
                evidence: vec![StreamTime::from_secs_f64(10.0)],
            },
            OutcomeIdentity {
                id: id_report_a,
                kind: OutcomeKind::ActionItem,
                title: "Send the report".into(),
                owner: Some("Ada".into()),
                evidence: vec![StreamTime::from_secs_f64(20.0)],
            },
            OutcomeIdentity {
                id: id_report_b,
                kind: OutcomeKind::ActionItem,
                title: "Send the report".into(),
                owner: Some("Ben".into()),
                evidence: vec![StreamTime::from_secs_f64(30.0)],
            },
            OutcomeIdentity {
                id: id_split,
                kind: OutcomeKind::ActionItem,
                title: "Book venue and catering".into(),
                owner: Some("Ada".into()),
                evidence: vec![StreamTime::from_secs_f64(40.0)],
            },
            OutcomeIdentity {
                id: id_partial,
                kind: OutcomeKind::ActionItem,
                title: "Review legal terms".into(),
                owner: Some("Ben".into()),
                evidence: vec![
                    StreamTime::from_secs_f64(50.0),
                    StreamTime::from_secs_f64(60.0),
                ],
            },
        ];

        let mut extracted = vec![
            // Reworded title, identical 1-to-1 evidence -> carries over id_budget.
            Outcome::found(
                OutcomeKind::ActionItem,
                "Prepare the budget".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            ),
            // Same title, distinct owners and evidence -> each keeps its own ID.
            Outcome::found(
                OutcomeKind::ActionItem,
                "Send the report".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(20.0)],
            ),
            Outcome::found(
                OutcomeKind::ActionItem,
                "Send the report".into(),
                Some("Ben".into()),
                None,
                vec![StreamTime::from_secs_f64(30.0)],
            ),
            // One passage split into two actions -> ambiguous, BOTH get fresh IDs.
            Outcome::found(
                OutcomeKind::ActionItem,
                "Book the venue".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(40.0)],
            ),
            Outcome::found(
                OutcomeKind::ActionItem,
                "Book catering".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(40.0)],
            ),
            // Partial evidence only -> ambiguous, gets a fresh ID.
            Outcome::found(
                OutcomeKind::ActionItem,
                "Check contract wording".into(),
                Some("Ben".into()),
                None,
                vec![StreamTime::from_secs_f64(50.0)],
            ),
        ];

        carry_over_ids(&prior, &mut extracted);
        assert_eq!(extracted[0].id, Some(id_budget));
        assert_eq!(extracted[1].id, Some(id_report_a));
        assert_eq!(extracted[2].id, Some(id_report_b));
        assert!(extracted[3].id.is_some() && extracted[3].id != Some(id_split));
        assert!(extracted[4].id.is_some() && extracted[4].id != Some(id_split));
        assert_ne!(extracted[3].id, extracted[4].id);
        assert!(extracted[5].id.is_some() && extracted[5].id != Some(id_partial));
    }

    #[test]
    fn carry_over_ids_does_not_swap_when_evidence_exchanges_between_titles() {
        let id_contract = OutcomeId::new();
        let id_budget = OutcomeId::new();

        let prior = vec![
            OutcomeIdentity {
                id: id_contract,
                kind: OutcomeKind::ActionItem,
                title: "Send contract".into(),
                owner: Some("Ada".into()),
                evidence: vec![StreamTime::from_secs_f64(10.0)],
            },
            OutcomeIdentity {
                id: id_budget,
                kind: OutcomeKind::ActionItem,
                title: "Prepare budget".into(),
                owner: Some("Ada".into()),
                evidence: vec![StreamTime::from_secs_f64(20.0)],
            },
        ];

        // Regeneration swaps citations A (10s) and B (20s) between the two titles.
        let mut extracted = vec![
            Outcome::found(
                OutcomeKind::ActionItem,
                "Prepare budget".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(10.0)],
            ),
            Outcome::found(
                OutcomeKind::ActionItem,
                "Send contract".into(),
                Some("Ada".into()),
                None,
                vec![StreamTime::from_secs_f64(20.0)],
            ),
        ];

        carry_over_ids(&prior, &mut extracted);
        assert!(
            extracted[0].id.is_some()
                && extracted[0].id != Some(id_contract)
                && extracted[0].id != Some(id_budget),
            "Prepare budget citing A must get a fresh ID instead of swapping to Send contract's ID"
        );
        assert!(
            extracted[1].id.is_some()
                && extracted[1].id != Some(id_contract)
                && extracted[1].id != Some(id_budget),
            "Send contract citing B must get a fresh ID instead of swapping to Prepare budget's ID"
        );
        assert_ne!(extracted[0].id, extracted[1].id);
    }
}
