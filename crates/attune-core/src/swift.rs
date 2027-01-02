//! Old meetings from the Swift Attune, read only: its session packages
//! (`MeetingSession.swift`) hold a `session.json` (`MeetingSessionRecord`,
//! schema 3 and older). Nothing here writes to them, takes their lock, or
//! marks them interrupted as the Swift app's own `open` does.
//!
//! The transcript is shown as the Swift app shows it: raw turns with the
//! person's corrections applied, each speaker by its participant's name
//! (`MeetingSessionSnapshot.project`). Each Swift turn becomes one Attune
//! turn holding its whole text. Swift names turns by UUID; Attune numbers
//! them, so the turns sorted by start get `TurnId(1)`, `TurnId(2)`, … and the
//! meeting keeps the map both ways (`docs/architecture.md`, Domain types).
//!
//! What the Swift app wrote about the meeting comes too, as Attune keeps
//! it: the Live Map's topics (`LiveMap.topics`) placed on the meeting by
//! time as [`Topic`]s, its loops still open or parked, and the rest of the
//! map ([`MapDetails`]: the loops it closed, the themes, the agenda's
//! progress), the outcomes with
//! what the person did to them (`MeetingOutcome`: done, removed, edited,
//! with the title the model wrote; the removed ones kept so that outcomes
//! written again leave them out, as Swift's `merge` does) and the latest summary
//! (`GeneratedMeetingSummary`, split into sections as the Swift
//! `SummaryDocument.parts` does), with the meeting type and agenda they were
//! written for. The Swift app moves their evidence onto the final
//! transcript (`evidenceReplacements`), and so does this. Its Participant
//! References (`{P3}`, numbered by participant) become Attune ones
//! (numbered by voice). Each of these is read leniently: one this build
//! cannot read is left out, and the meeting still opens.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

use crate::date::Timestamp;
use crate::language::Language;
use crate::meeting_types::MeetingType;
use crate::outcomes::{
    Brief, Due, LeftOpen, LoopKind, Made, Outcome, OutcomeKind, SectionBody, SummaryFormat,
    SummarySection, SummaryVersion, Written,
};
use crate::speakers;
use crate::time::StreamTime;
use crate::topics::{self, AgendaProgress, ClosedLoop, MapDetails, Theme, Topic};
use crate::transcript::{LedgerWord, MeetingId, SpeakerId, Stability, Turn, TurnId, Word};

/// The document in each Swift package.
pub const DOCUMENT: &str = "session.json";
/// The newest `MeetingSessionRecord.currentSchemaVersion` this reads.
pub const SCHEMA_VERSION: u32 = 3;
/// Where the Swift app's owner holds its `flock` (`MeetingPackageOwnership`).
pub const LOCK: &str = ".attune/session.lock";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    schema_version: u32,
    id: Uuid,
    created_at: Timestamp,
    #[serde(default)]
    lifecycle: String,
    #[serde(default)]
    metadata: Option<Metadata>,
    #[serde(default)]
    participants: Vec<Participant>,
    #[serde(default)]
    raw_turns: Vec<RawTurn>,
    #[serde(default)]
    corrections: Vec<Correction>,
    #[serde(default)]
    language: String,
    #[serde(default, deserialize_with = "lenient")]
    live_map: Option<LiveMap>,
    #[serde(default, deserialize_with = "lenient")]
    outcomes: Vec<SwiftOutcome>,
    #[serde(default, deserialize_with = "lenient")]
    summaries: Vec<Summary>,
    #[serde(default, deserialize_with = "lenient")]
    meeting_type: Option<SwiftType>,
    #[serde(default, deserialize_with = "lenient")]
    agenda: Option<Vec<AgendaItem>>,
    /// A live turn's UUID → the final turn it became.
    #[serde(default, deserialize_with = "lenient")]
    evidence_replacements: Option<HashMap<Uuid, Uuid>>,
    #[serde(default, rename = "projectID", deserialize_with = "lenient")]
    project_id: Option<Uuid>,
}

/// A part of the record this build may not read: `T`'s default when it
/// cannot, so the transcript still opens.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

#[derive(Default, Deserialize)]
struct LiveMap {
    #[serde(default)]
    topics: Vec<LiveTopic>,
    #[serde(default)]
    loops: Vec<OpenLoop>,
    #[serde(default, deserialize_with = "lenient")]
    themes: Vec<LiveTheme>,
    #[serde(default, deserialize_with = "lenient")]
    agenda: Option<Vec<SwiftProgress>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveTheme {
    theme: String,
    #[serde(rename = "turnIDs")]
    turn_ids: Vec<Uuid>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
struct SwiftProgress {
    id: String,
    #[serde(default, rename = "discussedTurnIDs")]
    discussed: Vec<Uuid>,
    #[serde(default, rename = "doneTurnIDs")]
    done: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveTopic {
    label: String,
    #[serde(rename = "turnIDs")]
    turn_ids: Vec<Uuid>,
    #[serde(default)]
    summary: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenLoop {
    id: String,
    kind: String,
    text: String,
    status: String,
    #[serde(rename = "turnIDs")]
    turn_ids: Vec<Uuid>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default, rename = "closingTurnIDs")]
    closing_turn_ids: Vec<Uuid>,
    #[serde(default)]
    is_user_edited: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwiftOutcome {
    kind: String,
    title: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    due_date: Option<String>,
    #[serde(rename = "evidenceTurnIDs")]
    evidence_turn_ids: Vec<Uuid>,
    #[serde(default)]
    is_removed: bool,
    #[serde(default)]
    is_done: bool,
    #[serde(default)]
    is_user_edited: bool,
    #[serde(default)]
    suggested_title: Option<String>,
    /// Before outcomes were edited in place: "approved" kept as the
    /// person's, "rejected" removed (Swift `LegacyReviewStatus`).
    #[serde(default)]
    review_status: Option<String>,
}

#[derive(Deserialize)]
struct Summary {
    content: String,
    #[serde(default)]
    layout: Option<Vec<LayoutSection>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LayoutSection {
    title: String,
    #[serde(default)]
    outcome_kind: Option<String>,
}

#[derive(Deserialize)]
struct SwiftType {
    id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgendaItem {
    #[serde(default)]
    id: Option<String>,
    topic: String,
    #[serde(default)]
    done_when: Option<String>,
}

/// The Swift built-in meeting types' IDs (`MeetingType.general` and the
/// others in `MeetingTypes.swift`) and Attune's names for them
/// ([`MeetingType::id`]). A type the person made in
/// the Swift app reads as General.
const TYPES: [(&str, &str); 4] = [
    ("6F1C2D0B-8A51-4E0B-9B57-3E0F2B6C4A10", "general"),
    ("2B7E9C41-55D3-4F6A-8E21-9C0D4A7B3E22", "one-on-one"),
    ("C5A1E0F7-3D92-4B48-A6C3-1E8F2D9B7A33", "hr-conversation"),
    ("8D4F6B2A-7E13-4C95-B0D8-5A2C9E1F6B44", "sales-call"),
];

#[derive(Deserialize)]
struct Metadata {
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Participant {
    id: Uuid,
    display_name: String,
    #[serde(default)]
    source_labels: Vec<String>,
    /// Its Participant Reference, `{P<reference>}` in written text.
    #[serde(default)]
    reference: u32,
    #[serde(default)]
    merged_references: Vec<u32>,
}

#[derive(Deserialize)]
struct RawTurn {
    /// Older transcripts had none; Swift makes one up on each read.
    #[serde(default)]
    id: Option<Uuid>,
    speaker: String,
    start: f64,
    end: f64,
    text: String,
    #[serde(default = "full_confidence")]
    confidence: f32,
}

fn full_confidence() -> f32 {
    1.0
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Correction {
    #[serde(rename = "turnID")]
    turn_id: Uuid,
    #[serde(default)]
    text: Option<String>,
    #[serde(default, rename = "participantID")]
    participant_id: Option<Uuid>,
}

/// One Swift meeting as Attune shows it ([`crate::meeting::SavedMeeting`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SwiftMeeting {
    pub id: MeetingId,
    pub title: String,
    pub created_at: Timestamp,
    /// `MeetingSessionLifecycle`: `ready`, `interrupted`, `recording`, …
    pub lifecycle: String,
    pub turns: Vec<Turn>,
    /// Each voice's name: the participant's, else the Swift label.
    pub speakers: BTreeMap<SpeakerId, String>,
    /// The Swift UUID of each turn, indexed by `TurnId - 1`.
    pub turn_uuids: Vec<Option<Uuid>>,
    pub language: Language,
    /// The Live Map's topics, placed on the meeting.
    pub topics: Vec<Topic>,
    /// The type, the agenda and the loops still open or parked.
    pub brief: Brief,
    /// The loops it closed, the themes and the agenda's progress.
    pub map: MapDetails,
    /// The outcomes, when the Swift app wrote them or a summary.
    pub written: Option<Written>,
    /// Its latest summary, as the first version.
    pub summary: Option<SummaryVersion>,
    /// The Swift Project the meeting belongs to.
    pub project: Option<Uuid>,
}

/// Reads the Swift package in `folder`.
pub(crate) fn read(folder: &Path) -> Result<SwiftMeeting, String> {
    let path = folder.join(DOCUMENT);
    let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: not a Swift Attune meeting: {error}", path.display()))?;
    if record.schema_version > SCHEMA_VERSION {
        return Err(format!(
            "{}: saved by a newer Swift Attune (schema {})",
            path.display(),
            record.schema_version
        ));
    }
    Ok(project(record))
}

/// Whether the Swift app holds the package now (read-only lock check on
/// Swift's lock file; never created).
pub fn in_progress(folder: &Path) -> bool {
    let Ok(file) = fs::File::open(folder.join(LOCK)) else {
        return false;
    };
    matches!(file.try_lock_shared(), Err(fs::TryLockError::WouldBlock))
}

/// Raw turns with corrections, each speaker by participant (Swift
/// `MeetingSessionSnapshot.project`), as Attune turns.
fn project(record: Record) -> SwiftMeeting {
    let corrections: HashMap<Uuid, &Correction> =
        record.corrections.iter().map(|c| (c.turn_id, c)).collect();
    let by_id: HashMap<Uuid, &Participant> =
        record.participants.iter().map(|p| (p.id, p)).collect();
    let mut by_label: HashMap<&str, &Participant> = HashMap::new();
    for participant in &record.participants {
        for label in &participant.source_labels {
            // The first participant with a label keeps it, as Swift's
            // `uniquingKeysWith: { first, _ in first }`.
            by_label.entry(label.as_str()).or_insert(participant);
        }
    }

    let mut raw: Vec<&RawTurn> = record.raw_turns.iter().collect();
    raw.sort_by(|a, b| a.start.total_cmp(&b.start));
    // Each turn's stretch of the meeting, by UUID, for what cites it.
    let spans: HashMap<Uuid, (StreamTime, StreamTime)> = raw
        .iter()
        .filter_map(|turn| Some((turn.id?, span(turn))))
        .collect();

    // A voice per participant, else per label, numbered as they first speak.
    let mut voices: HashMap<String, SpeakerId> = HashMap::new();
    let mut speakers = BTreeMap::new();
    let mut turns = Vec::new();
    let mut turn_uuids = Vec::new();
    for (index, turn) in raw.into_iter().enumerate() {
        let correction = turn.id.and_then(|id| corrections.get(&id));
        let participant = correction
            .and_then(|c| c.participant_id)
            .and_then(|id| by_id.get(&id))
            .or_else(|| by_label.get(turn.speaker.as_str()));
        let (key, name) = match participant {
            Some(p) => (p.id.to_string(), p.display_name.clone()),
            None => (format!("label:{}", turn.speaker), turn.speaker.clone()),
        };
        let next = SpeakerId(voices.len() as u32);
        let speaker = *voices.entry(key).or_insert(next);
        speakers.entry(speaker).or_insert(name);
        let text = correction
            .and_then(|c| c.text.clone())
            .unwrap_or_else(|| turn.text.clone());
        let (start, end) = span(turn);
        let mut word = Word::new(text.trim(), start, end);
        word.confidence = turn.confidence;
        turns.push(Turn {
            id: TurnId(index as u64 + 1),
            speaker: Some(speaker),
            words: vec![LedgerWord {
                word,
                stability: Stability::Final,
            }],
        });
        turn_uuids.push(turn.id);
    }

    // What a Participant Reference becomes: the voice's own reference, the
    // name of a participant who never spoke, or "someone" (Swift
    // `unknownParticipant`).
    let mut references: HashMap<u32, String> = HashMap::new();
    for participant in &record.participants {
        let written = match voices.get(&participant.id.to_string()) {
            Some(&voice) => speakers::reference(Some(voice)),
            None => participant.display_name.clone(),
        };
        for number in std::iter::once(participant.reference)
            .chain(participant.merged_references.iter().copied())
        {
            references.entry(number).or_insert_with(|| written.clone());
        }
    }
    let text = |text: &str| {
        speakers::replace_references(text.trim(), |number| {
            references
                .get(&number)
                .cloned()
                .unwrap_or_else(|| "someone".into())
        })
    };
    // Where a cited turn is now: through the final pass's replacements, as
    // the Swift `remapEvidence`, to a turn that still exists.
    let replacements = record.evidence_replacements.unwrap_or_default();
    let resolve = |cited: &[Uuid]| -> Vec<(StreamTime, StreamTime)> {
        let mut found: Vec<(StreamTime, StreamTime)> = cited
            .iter()
            .filter_map(|&id| {
                let mut current = id;
                for _ in 0..=replacements.len() {
                    if spans.contains_key(&current) {
                        break;
                    }
                    current = *replacements.get(&current)?;
                }
                spans.get(&current).copied()
            })
            .collect();
        found.sort();
        found.dedup();
        found
    };
    let starts = |cited: &[Uuid]| -> Vec<StreamTime> {
        resolve(cited).into_iter().map(|(start, _)| start).collect()
    };

    let map = record.live_map.unwrap_or_default();
    // Each turn's topic, then the visits as the window shows them.
    let mut labelled: Vec<(StreamTime, StreamTime, usize)> = map
        .topics
        .iter()
        .enumerate()
        .flat_map(|(index, topic)| {
            resolve(&topic.turn_ids)
                .into_iter()
                .map(move |(start, end)| (start, end, index))
        })
        .collect();
    labelled.sort();
    labelled.dedup_by_key(|(start, end, _)| (*start, *end));
    let topics = topics::lanes(&labelled)
        .into_iter()
        .map(|(index, visits)| Topic {
            label: map.topics[index].label.trim().to_string(),
            summary: map.topics[index].summary.as_deref().map(text),
            visits,
        })
        .collect();

    let open_loops = map
        .loops
        .iter()
        .filter(|l| l.status == "open" || l.status == "parked")
        .filter_map(|l| {
            let raised = starts(&l.turn_ids);
            (!raised.is_empty()).then(|| LeftOpen {
                id: l.id.clone(),
                kind: LoopKind::from_code(&l.kind).unwrap_or(LoopKind::Question),
                text: text(&l.text),
                raised,
            })
        })
        .collect();
    let agenda_items: Vec<AgendaItem> = record
        .agenda
        .unwrap_or_default()
        .into_iter()
        .filter(|item| !item.topic.trim().is_empty())
        .collect();
    let brief = Brief {
        meeting_type: MeetingType::from_id(
            record
                .meeting_type
                .and_then(|t| {
                    TYPES
                        .iter()
                        .find(|(id, _)| Uuid::parse_str(id).ok() == Some(t.id))
                })
                .map_or("general", |(_, name)| name),
        ),
        agenda: agenda_items
            .iter()
            // As the Live Map hands the agenda over (`LiveMapper`).
            .map(|item| match item.done_when.as_deref().map(str::trim) {
                Some(done_when) if !done_when.is_empty() => {
                    format!("{} — done when: {done_when}", item.topic.trim())
                }
                _ => item.topic.trim().to_string(),
            })
            .collect(),
        open_loops,
        swift_package: None,
        unmapped: false,
        kept: Vec::new(),
        prior_identities: Vec::new(),
        summary_format: SummaryFormat::Standard,
    };

    // The rest of the map. The agenda's items are numbered as the brief
    // lists them ("A1" for its first line), whatever IDs the Swift app gave.
    let numbered: Vec<&str> = agenda_items
        .iter()
        .map(|item| item.id.as_deref().unwrap_or_default())
        .collect();
    let details = MapDetails {
        closed_loops: map
            .loops
            .iter()
            .filter(|l| l.status == "closed")
            .filter_map(|l| {
                let raised = starts(&l.turn_ids);
                (!raised.is_empty()).then(|| ClosedLoop {
                    id: l.id.clone(),
                    kind: LoopKind::from_code(&l.kind).unwrap_or(LoopKind::Question),
                    text: text(&l.text),
                    raised,
                    outcome: l.outcome.as_deref().map(text),
                    closed: starts(&l.closing_turn_ids),
                    by_person: l.is_user_edited,
                })
            })
            .collect(),
        themes: map
            .themes
            .iter()
            .enumerate()
            .filter_map(|(index, theme)| {
                let said = starts(&theme.turn_ids);
                (!said.is_empty()).then(|| Theme {
                    id: theme
                        .id
                        .clone()
                        .unwrap_or_else(|| format!("T{}", index + 1)),
                    text: text(&theme.theme),
                    said,
                })
            })
            .collect(),
        agenda: map
            .agenda
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter_map(|progress| {
                let at = numbered.iter().position(|id| *id == progress.id)?;
                Some(AgendaProgress {
                    id: format!("A{}", at + 1),
                    discussed: starts(&progress.discussed),
                    done: starts(&progress.done),
                })
            })
            .collect(),
    };

    let outcomes: Vec<Outcome> = record
        .outcomes
        .iter()
        .filter_map(|o| {
            let evidence = starts(&o.evidence_turn_ids);
            let kind = OutcomeKind::from(o.kind.clone());
            let action = kind == OutcomeKind::ActionItem;
            let said = |field: &Option<String>| {
                field
                    .as_deref()
                    .map(text)
                    .filter(|value| action && !value.is_empty())
            };
            let title = text(&o.title);
            let review = o.review_status.as_deref();
            let edited = o.is_user_edited || review == Some("approved");
            (!evidence.is_empty()).then(|| Outcome {
                id: None,
                owner: said(&o.owner),
                due: said(&o.due_date).map(Due::Said),
                done: action && o.is_done,
                removed: o.is_removed || review == Some("rejected"),
                edited,
                suggested_title: o
                    .suggested_title
                    .as_deref()
                    .map(text)
                    .filter(|suggested| edited && *suggested != title),
                suggested_kind: None,
                sent_to_reminders: None,
                title,
                kind,
                evidence,
            })
        })
        .collect();
    let summary = record
        .summaries
        .last()
        .map(|s| summary_sections(&text(&s.content), s.layout.as_deref()));
    let written = (!outcomes.is_empty() || summary.is_some()).then(|| Written {
        outcomes,
        ..Written::default()
    });
    let summary = summary.map(|sections| SummaryVersion {
        at: None,
        made: Made::Written,
        format: SummaryFormat::Standard,
        sections,
    });

    SwiftMeeting {
        id: MeetingId(record.id),
        title: record.metadata.map(|m| m.title).unwrap_or_default(),
        created_at: record.created_at,
        lifecycle: record.lifecycle,
        turns,
        speakers,
        turn_uuids,
        language: Language::from_code(&record.language).unwrap_or_default(),
        topics,
        brief,
        map: details,
        written,
        summary,
        project: record.project_id,
    }
}

/// A raw turn's stretch of the meeting.
fn span(turn: &RawTurn) -> (StreamTime, StreamTime) {
    (
        StreamTime::from_secs_f64(turn.start.max(0.0)),
        StreamTime::from_secs_f64(turn.end.max(turn.start).max(0.0)),
    )
}

/// The summary's sections, as the Swift `SummaryDocument.parts` orders
/// them: what comes before the first `## ` heading, then the layout's
/// sections (a listing section lists the outcomes of its kind; another
/// takes the written section of its title), then the sections the model
/// added. Without a layout, the written sections in order.
fn summary_sections(markdown: &str, layout: Option<&[LayoutSection]>) -> Vec<SummarySection> {
    let mut preamble = Vec::new();
    let mut chunks: Vec<(String, Vec<&str>)> = Vec::new();
    for line in markdown.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            chunks.push((title.trim().to_string(), Vec::new()));
        } else if let Some((_, lines)) = chunks.last_mut() {
            lines.push(line);
        } else {
            preamble.push(line);
        }
    }
    let body = |lines: &[&str]| lines.join("\n").trim().to_string();
    let mut sections = Vec::new();
    let preamble = body(&preamble);
    if !preamble.is_empty() {
        sections.push(SummarySection {
            title: String::new(),
            body: SectionBody::Written(preamble),
        });
    }
    for section in layout.unwrap_or_default() {
        if let Some(kind) = &section.outcome_kind {
            sections.push(SummarySection {
                title: section.title.clone(),
                body: SectionBody::Outcomes(OutcomeKind::from(kind.clone())),
            });
        } else if let Some(at) = chunks
            .iter()
            .position(|(title, _)| normalized(title) == normalized(&section.title))
        {
            let (title, lines) = chunks.remove(at);
            sections.push(SummarySection {
                title,
                body: SectionBody::Written(body(&lines)),
            });
        }
    }
    sections.extend(chunks.into_iter().map(|(title, lines)| SummarySection {
        body: SectionBody::Written(body(&lines)),
        title,
    }));
    sections
}

/// "2. Action Items:" and "Action items" are one section (Swift
/// `SummaryDocument.normalized`).
fn normalized(title: &str) -> String {
    let lower = title.trim().to_lowercase();
    let numbered = lower
        .find(|c: char| !c.is_ascii_digit())
        .filter(|&at| at > 0 && lower[at..].starts_with(['.', ')']))
        .map_or(lower.as_str(), |at| lower[at + 1..].trim_start());
    numbered.trim_end_matches(':').trim().to_string()
}
