//! Meetings that were not recorded here: recordings made elsewhere and
//! transcripts saved elsewhere, each made into a meeting package as the
//! new-meeting card sets it up ([`Setup`]).
//!
//! - **Recordings**: the files, decoded and
//!   joined into one 16 kHz recording by `attune_audio::import`, become the
//!   package's `audio.wav`, and the meeting is saved [`Stage::Live`] with no
//!   words yet, so the final pass, which runs on saved audio, transcribes it
//!   and tells its speakers apart, and recovery finishes it after a quit.
//!   As Hex imports an audio file (`src/meeting/import.rs`,
//!   anomalyco/hex@6fa9f18b): the meeting is written as a recording's would
//!   be, and the existing final pass does the rest.
//! - **Transcripts**: Attune Markdown and Attune JSON, which Attune's
//!   own exports also are close enough to be read as; the meeting is saved
//!   [`Stage::Final`],
//!   since there is no audio for a final pass.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::date::Timestamp;
use crate::language::Language;
use crate::ledger::LedgerState;
use crate::store::{Claim, MeetingDetails, MeetingDocument, MeetingStore, Stage, StoreError};
use crate::terms::Terms;
use crate::time::StreamTime;
use crate::transcript::{
    LedgerWord, MeetingId, SpeakerId, SpeakerSegment, Stability, Turn, TurnId, Word,
};

/// What the person chose on the new-meeting card for the meeting an import
/// makes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Setup {
    /// Empty leaves the import's own title, if it has one.
    pub title: String,
    pub location: String,
    pub context: String,
    pub language: Language,
    pub terms: Terms,
    pub project: Option<uuid::Uuid>,
    /// The engines an imported recording's final pass runs (its final
    /// speech and speakers), which its package keeps; `None` leaves them
    /// to the final pass's Automatic ones. A loaded transcript has none.
    pub engines: Option<crate::store::MeetingEngines>,
}

/// A transcript as a file holds it: whole turns of text, each by a speaker
/// as the file names them, with the times the file gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub title: String,
    /// What the file says it was spoken in, when it says.
    pub language: Option<Language>,
    /// When it was recorded, if the file says; else when the file was made.
    pub created_at: Option<Timestamp>,
    pub turns: Vec<SpokenTurn>,
}

/// One turn of a loaded transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct SpokenTurn {
    pub speaker: String,
    pub start: StreamTime,
    /// Where it ends: the file's, or the next turn's start.
    pub end: StreamTime,
    pub text: String,
}

/// The extensions Load Transcript… offers.
pub const TRANSCRIPT_EXTENSIONS: [&str; 3] = ["md", "markdown", "json"];

/// Reads the transcript in `path`: Attune Markdown (`.md`, `.markdown`) or
/// JSON (`.json`). A file without
/// its own date is dated by when the file was made.
pub fn read(path: &Path) -> Result<Transcript, String> {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let bytes = fs::read(path).map_err(|error| format!("could not read {name}: {error}"))?;
    let text =
        String::from_utf8(bytes).map_err(|_| "the transcript is not UTF-8 text".to_string())?;
    let mut transcript = match extension.as_str() {
        "md" | "markdown" => markdown(&text),
        "json" => json(&text),
        _ => Err("choose an Attune Markdown or JSON transcript".to_string()),
    }?;
    if transcript.turns.is_empty() {
        return Err(format!("no transcript passages were found in {name}"));
    }
    if transcript.created_at.is_none() {
        transcript.created_at = fs::metadata(path)
            .and_then(|m| m.created().or_else(|_| m.modified()))
            .ok()
            .map(Timestamp::from_system);
    }
    Ok(transcript)
}

/// An Attune Markdown transcript (Attune's Markdown export is one):
/// `# Title`, `- Language: en`,
/// `- Duration: 00:12:00`, then a turn per `**Speaker** · 00:01:02` line
/// with its text under it.
pub fn markdown(text: &str) -> Result<Transcript, String> {
    let lines: Vec<&str> = text.lines().collect();
    let value = |name: &str| {
        let prefix = format!("- {name}: ");
        lines
            .iter()
            .find_map(|line| line.strip_prefix(prefix.as_str()))
            .map(str::trim)
    };
    let title = lines
        .iter()
        .find_map(|line| line.strip_prefix("# "))
        .map(str::trim)
        .filter(|title| *title != "Transcript")
        .unwrap_or_default()
        .to_string();
    let declared = value("Duration").and_then(clock);
    // Attune's export writes `2026-10-21 09:00 UTC`; a localized date
    // (`3 Nov 2026 at 09:40`) is not read.
    let created_at = value("Recorded").and_then(|recorded| {
        let utc = recorded.strip_suffix(" UTC")?;
        Timestamp::parse(&format!("{}:00Z", utc.replacen(' ', "T", 1)))
    });
    let mut parsed: Vec<(String, StreamTime, String)> = Vec::new();
    let mut current: Option<(String, StreamTime, Vec<&str>)> = None;
    let mut close = |current: Option<(String, StreamTime, Vec<&str>)>| {
        if let Some((speaker, start, body)) = current {
            let text = body.join("\n").trim().to_string();
            if !text.is_empty() {
                parsed.push((speaker, start, text));
            }
        }
    };
    for line in &lines {
        if let Some((speaker, start)) = turn_header(line) {
            close(current.take());
            current = Some((speaker, start, Vec::new()));
        } else if let Some((_, _, body)) = &mut current {
            body.push(line);
        }
    }
    close(current);
    let last = parsed.last().map(|(_, start, _)| *start);
    let duration = declared.max(last).unwrap_or(StreamTime::ZERO);
    let nexts: Vec<Option<StreamTime>> = parsed
        .iter()
        .skip(1)
        .map(|(_, start, _)| Some(*start))
        .chain([None])
        .collect();
    let turns = parsed
        .into_iter()
        .zip(nexts)
        .map(|((speaker, start, text), next)| SpokenTurn {
            speaker,
            start,
            end: next.unwrap_or(duration).max(start),
            text,
        })
        .collect();
    Ok(Transcript {
        title,
        language: value("Language").and_then(Language::from_code),
        created_at,
        turns,
    })
}

/// `**Speaker** · 00:01:02` (or `01:02`): a turn's speaker and start.
fn turn_header(line: &str) -> Option<(String, StreamTime)> {
    let rest = line.strip_prefix("**")?;
    let (speaker, time) = rest.split_once("** · ")?;
    if speaker.is_empty() {
        return None;
    }
    Some((speaker.to_string(), clock(time)?))
}

/// `MM:SS` or `HH:MM:SS`, each part a number.
fn clock(text: &str) -> Option<StreamTime> {
    let parts: Vec<f64> = text
        .trim()
        .split(':')
        .map(|part| {
            part.parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
        })
        .collect::<Option<_>>()?;
    let seconds = match parts.as_slice() {
        [minutes, seconds] => minutes * 60.0 + seconds,
        [hours, minutes, seconds] => hours * 3_600.0 + minutes * 60.0 + seconds,
        _ => return None,
    };
    Some(StreamTime::from_secs_f64(seconds))
}

/// A JSON transcript: Attune JSON (turns each with its speaker's source
/// label, which the metadata's participants name) or Attune's JSON
/// export (passages by name).
pub fn json(text: &str) -> Result<Transcript, String> {
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default, alias = "createdAt")]
        created_at: Option<String>,
        #[serde(default)]
        metadata: Option<Metadata>,
        #[serde(default)]
        turns: Vec<FileTurn>,
        #[serde(default)]
        passages: Vec<FileTurn>,
    }
    #[derive(Deserialize)]
    struct Metadata {
        #[serde(default)]
        title: String,
        #[serde(default)]
        participants: HashMap<String, String>,
    }
    #[derive(Deserialize)]
    struct FileTurn {
        speaker: String,
        start: StreamTime,
        end: StreamTime,
        text: String,
    }
    let file: File = serde_json::from_str(text)
        .map_err(|error| format!("could not read the transcript JSON: {error}"))?;
    let (title, participants) = match file.metadata {
        Some(metadata) => (metadata.title, metadata.participants),
        None => (file.title.unwrap_or_default(), HashMap::new()),
    };
    let mut turns = file.turns;
    turns.extend(file.passages);
    Ok(Transcript {
        title,
        language: file.language.as_deref().and_then(Language::from_code),
        created_at: file.created_at.as_deref().and_then(Timestamp::parse),
        turns: turns
            .into_iter()
            .filter(|turn| !turn.text.trim().is_empty())
            .map(|turn| SpokenTurn {
                speaker: participants
                    .get(&turn.speaker)
                    .cloned()
                    .unwrap_or(turn.speaker),
                end: turn.end.max(turn.start),
                start: turn.start,
                text: turn.text.trim().to_string(),
            })
            .collect(),
    })
}

/// How long a word lasts when the file gives a turn no length.
const WORD: f64 = 0.3;

impl Transcript {
    /// The transcript as the ledger keeps one: a turn per turn, its words
    /// spread evenly over its time (a file has no word times), a voice per
    /// name in the order they first speak ("You" is the person at this
    /// computer), and a speaker segment per turn. Returns the names that
    /// differ from a voice's own label ("Speaker N").
    fn ledger(&self) -> (LedgerState, Vec<(SpeakerId, String)>) {
        let mut voices: Vec<(String, SpeakerId)> = Vec::new();
        let mut state = LedgerState::default();
        for (index, turn) in self.turns.iter().enumerate() {
            let speaker = match voices.iter().find(|(name, _)| *name == turn.speaker) {
                Some((_, id)) => *id,
                None => {
                    let id = if turn.speaker == SpeakerId::YOU.to_string() {
                        SpeakerId::YOU
                    } else {
                        let others = voices.iter().filter(|(_, v)| *v != SpeakerId::YOU);
                        SpeakerId(u32::try_from(others.count()).unwrap_or(u32::MAX - 1))
                    };
                    voices.push((turn.speaker.clone(), id));
                    id
                }
            };
            let texts: Vec<&str> = turn.text.split_whitespace().collect();
            let count = texts.len().max(1) as f64;
            let start = turn.start.as_secs_f64();
            let mut length = turn.end.as_secs_f64() - start;
            if length <= 0.0 {
                length = WORD * count;
            }
            let words: Vec<LedgerWord> = texts
                .iter()
                .enumerate()
                .map(|(n, text)| LedgerWord {
                    word: Word::new(
                        *text,
                        StreamTime::from_secs_f64(start + length * n as f64 / count),
                        StreamTime::from_secs_f64(start + length * (n + 1) as f64 / count),
                    ),
                    stability: Stability::Final,
                })
                .collect();
            let Some(last) = words.last() else {
                continue;
            };
            state.segments.push(SpeakerSegment {
                speaker,
                start: turn.start,
                end: last.word.end,
            });
            state.turns.push(Turn {
                id: TurnId(index as u64 + 1),
                speaker: Some(speaker),
                words,
            });
        }
        let names = voices
            .into_iter()
            .filter(|(name, id)| *name != id.to_string())
            .map(|(name, id)| (id, name))
            .collect();
        (state, names)
    }
}

impl MeetingStore {
    /// Makes meeting `id` of recordings made elsewhere: `audio` (a 16 kHz
    /// WAV, the recordings decoded and joined) is moved into a new package
    /// as its recording, and the meeting is saved [`Stage::Live`] with no
    /// words, dated `created_at`, set up as `setup` says. Hand it to the
    /// final pass next (`Finisher::finish`); recovery does after a quit.
    /// On failure nothing is left: the package is removed, `audio` stays.
    pub fn import_recordings(
        &self,
        id: MeetingId,
        created_at: Timestamp,
        audio: &Path,
        setup: &Setup,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.make(id, created_at, setup.language, now, |claim, document| {
            let target = claim.audio_path();
            fs::rename(audio, &target).map_err(|error| StoreError::Io {
                path: target,
                error,
            })?;
            document.set_details(&MeetingDetails::new(
                &setup.title,
                &setup.location,
                &setup.context,
            ));
            document.terms = setup.terms.clone();
            document.project = setup.project;
            document.engines = setup.engines.clone();
            document.stage = Stage::Live;
            Ok(())
        })
    }

    /// Makes meeting `id` of a transcript saved elsewhere, saved
    /// [`Stage::Final`]: its turns, its voices named as the file names
    /// them, its title unless the card gave one, its language if it says
    /// (else the card's), and the card's terms and project. Dated by the
    /// transcript, or `now`. On failure nothing is left.
    pub fn import_transcript(
        &self,
        id: MeetingId,
        transcript: &Transcript,
        setup: &Setup,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let created_at = transcript.created_at.unwrap_or(now);
        let language = transcript.language.unwrap_or(setup.language);
        self.make(id, created_at, language, now, |_, document| {
            let (state, names) = transcript.ledger();
            document.set_transcript(&state);
            for (speaker, name) in names {
                document.rename_speaker(speaker, &name);
            }
            let title = setup.title.trim();
            let title = if title.is_empty() {
                transcript.title.trim()
            } else {
                title
            };
            document.set_details(&MeetingDetails::new(title, &setup.location, &setup.context));
            document.terms = setup.terms.clone();
            document.project = setup.project;
            document.stage = Stage::Final;
            Ok(())
        })
    }

    /// Creates meeting `id`'s package, lets `fill` change its first
    /// document, and saves it; removes the package if any step fails, so a
    /// failed import leaves nothing for recovery to find.
    fn make(
        &self,
        id: MeetingId,
        created_at: Timestamp,
        language: Language,
        now: Timestamp,
        fill: impl FnOnce(&Claim, &mut MeetingDocument) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let claim = self.create(id, created_at, language)?;
        let made = claim.read().and_then(|document| {
            let mut document = document.ok_or_else(|| StoreError::Io {
                path: claim.folder().join(crate::store::DOCUMENT),
                error: std::io::ErrorKind::NotFound.into(),
            })?;
            fill(&claim, &mut document)?;
            claim.save(&mut document, now)
        });
        if made.is_err() {
            // Ours alone: created above and still claimed.
            fs::remove_dir_all(claim.folder()).ok();
        }
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> StreamTime {
        StreamTime::from_secs_f64(seconds)
    }

    #[test]
    fn markdown_reads_turns_title_and_language() {
        let text = "# Launch sync\n\n- Source: `/tmp/a.caf`\n- Language: da\n- Recorded: 3 Nov 2026 at 09:40\n- Duration: 00:00:20\n- Participants: Ada, Grace\n\n## Context / agenda\n\nThe launch\n\n**Ada** · 00:00:00\n\nGood morning.\n\n**Grace** · 00:05\n\nCan we move it?\nTo Thursday.\n\n**Ada** · 00:00:12\n\n\n";
        let transcript = markdown(text).unwrap();
        assert_eq!(transcript.title, "Launch sync");
        assert_eq!(transcript.language, Some(Language::Danish));
        assert_eq!(transcript.created_at, None);
        // The last header has no text, so it is no turn; the one before
        // it ends at the declared duration.
        assert_eq!(
            transcript.turns,
            [
                SpokenTurn {
                    speaker: "Ada".into(),
                    start: at(0.0),
                    end: at(5.0),
                    text: "Good morning.".into()
                },
                SpokenTurn {
                    speaker: "Grace".into(),
                    start: at(5.0),
                    end: at(20.0),
                    text: "Can we move it?\nTo Thursday.".into()
                },
            ]
        );
    }

    #[test]
    fn markdown_reads_attune_exports_date_and_leaves_transcript_untitled() {
        let text = "# Transcript\n\n- Recorded: 2026-10-21 09:00 UTC\n- Duration: 00:00:21\n\n## Summary\n\n### Overview\n\nNot a turn.\n\n## Transcript\n\n**Speaker 1** · 00:00:00\n\nHello there.\n";
        let transcript = markdown(text).unwrap();
        assert_eq!(transcript.title, "");
        assert_eq!(
            transcript.created_at,
            Timestamp::parse("2026-10-21T09:00:00Z")
        );
        assert_eq!(transcript.turns.len(), 1);
        assert_eq!(transcript.turns[0].end, at(21.0));
    }

    #[test]
    fn json_reads_turns_with_their_participants_names() {
        let text = r#"{"source":"/tmp/a.caf","language":"en","createdAt":"2026-11-03T09:40:00Z",
            "duration":9,"processingTime":1,"words":[],"rawText":"",
            "metadata":{"title":"Board","location":"","notes":"","participants":{"Speaker 1":"Ada"}},
            "turns":[{"id":"7D4B2A90-6E1C-4F3D-8A5B-9C0D1E2F3A4B","speaker":"Speaker 1","start":0.5,"end":4,"text":" Hello. ","confidence":1},
                     {"id":"8D4B2A90-6E1C-4F3D-8A5B-9C0D1E2F3A4B","speaker":"Speaker 2","start":4,"end":9,"text":"Hi.","confidence":0.9}]}"#;
        let transcript = json(text).unwrap();
        assert_eq!(transcript.title, "Board");
        assert_eq!(transcript.language, Some(Language::English));
        assert_eq!(
            transcript.created_at,
            Timestamp::parse("2026-11-03T09:40:00Z")
        );
        let speakers: Vec<&str> = transcript
            .turns
            .iter()
            .map(|t| t.speaker.as_str())
            .collect();
        assert_eq!(speakers, ["Ada", "Speaker 2"]);
        assert_eq!(transcript.turns[0].text, "Hello.");
    }

    #[test]
    fn ledger_spreads_words_over_each_turn_and_names_voices_by_first_speech() {
        let transcript = Transcript {
            turns: vec![
                SpokenTurn {
                    speaker: "Grace".into(),
                    start: at(0.0),
                    end: at(2.0),
                    text: "one two".into(),
                },
                SpokenTurn {
                    speaker: "You".into(),
                    start: at(2.0),
                    end: at(2.0),
                    text: "three".into(),
                },
                SpokenTurn {
                    speaker: "Speaker 2".into(),
                    start: at(3.0),
                    end: at(4.0),
                    text: "four".into(),
                },
            ],
            ..Transcript::default()
        };
        let (state, names) = transcript.ledger();
        let words: Vec<(&str, f64, f64)> = state
            .turns
            .iter()
            .flat_map(|t| &t.words)
            .map(|w| {
                (
                    w.word.text.as_str(),
                    w.word.start.as_secs_f64(),
                    w.word.end.as_secs_f64(),
                )
            })
            .collect();
        assert_eq!(
            words,
            [
                ("one", 0.0, 1.0),
                ("two", 1.0, 2.0),
                ("three", 2.0, 2.3),
                ("four", 3.0, 4.0)
            ]
        );
        let speakers: Vec<Option<SpeakerId>> = state.turns.iter().map(|t| t.speaker).collect();
        assert_eq!(
            speakers,
            [Some(SpeakerId(0)), Some(SpeakerId::YOU), Some(SpeakerId(1))]
        );
        // "Speaker 2" is voice 1's own label; only Grace needs a name.
        assert_eq!(names, [(SpeakerId(0), "Grace".to_string())]);
    }
}
