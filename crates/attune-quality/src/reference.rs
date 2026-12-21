//! What was said in a test meeting: `reference.tsv`, one utterance per line
//! with its speaker, the input it was heard on, its start and end (from its
//! first to its last loud sample, seconds), its kind and its text. Written by
//! `bench/quality/make_meetings.py` and `ami_excerpt.py`.

use std::collections::BTreeMap;
use std::path::Path;

use attune_core::time::StreamTime;

use crate::text;

/// Which input of a call an utterance was spoken into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// In the room: the microphone.
    Microphone,
    /// The far side of a call: the system audio.
    System,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Utterance {
    pub speaker: String,
    pub input: Input,
    pub start: StreamTime,
    pub end: StreamTime,
    pub text: String,
}

/// Every utterance of one meeting, by start.
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub utterances: Vec<Utterance>,
}

/// The length of a frame in the frame-based measures.
pub const FRAME_MICROS: u64 = 10_000;

/// A 10 ms frame where exactly one person speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Its middle.
    pub at: StreamTime,
    /// Index into [`Reference::speakers`].
    pub speaker: usize,
}

impl Reference {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        Self::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Reads the TSV. Columns are found by name; `track` may be missing (an
    /// older file: everything on the microphone) and `text` may be empty.
    pub fn parse(tsv: &str) -> Result<Self, String> {
        let mut lines = tsv.lines().filter(|line| !line.trim().is_empty());
        let header: Vec<&str> = lines.next().ok_or("no header")?.split('\t').collect();
        let column = |name: &str| header.iter().position(|c| *c == name);
        let need = |name: &str| column(name).ok_or(format!("no {name} column"));
        let (speaker, start, end) = (need("speaker")?, need("start")?, need("end")?);
        let (track, text) = (column("track"), column("text"));
        let mut utterances = Vec::new();
        for (index, line) in lines.enumerate() {
            let fields: Vec<&str> = line.split('\t').collect();
            let field = |at: usize| fields.get(at).copied().unwrap_or("");
            let seconds = |at: usize| {
                field(at)
                    .parse::<f64>()
                    .map_err(|_| format!("line {}: bad time {:?}", index + 2, field(at)))
            };
            let input = match track.map(field) {
                None | Some("microphone") | Some("") => Input::Microphone,
                Some("system") => Input::System,
                Some(other) => return Err(format!("line {}: unknown track {other}", index + 2)),
            };
            utterances.push(Utterance {
                speaker: field(speaker).to_string(),
                input,
                start: StreamTime::from_secs_f64(seconds(start)?),
                end: StreamTime::from_secs_f64(seconds(end)?),
                text: text.map(field).unwrap_or("").to_string(),
            });
        }
        utterances.sort_by_key(|u| u.start);
        Ok(Reference { utterances })
    }

    /// Every speaker, sorted by name.
    pub fn speakers(&self) -> Vec<String> {
        let mut names: Vec<String> = self.utterances.iter().map(|u| u.speaker.clone()).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Every word, normalised ([`text::words`]), utterance by utterance in
    /// order of start.
    pub fn words(&self) -> Vec<String> {
        self.utterances
            .iter()
            .flat_map(|u| text::words(&u.text))
            .collect()
    }

    /// Each speaker's words in order of start.
    pub fn words_by_speaker(&self) -> BTreeMap<String, Vec<String>> {
        let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for utterance in &self.utterances {
            by.entry(utterance.speaker.clone())
                .or_default()
                .extend(text::words(&utterance.text));
        }
        by
    }

    /// The 10 ms frames inside exactly one utterance (frames where two
    /// people speak at once have no single right answer and are left out).
    pub fn frames(&self) -> Vec<Frame> {
        let speakers = self.speakers();
        let end = self.utterances.iter().map(|u| u.end).max();
        let Some(end) = end else { return Vec::new() };
        let count = end.as_micros().div_ceil(FRAME_MICROS) as usize;
        // Who speaks in each frame: none, one (index), or several.
        let mut who: Vec<Option<Option<usize>>> = vec![None; count];
        for utterance in &self.utterances {
            let speaker = speakers.iter().position(|s| *s == utterance.speaker);
            let first = utterance.start.as_micros().div_ceil(FRAME_MICROS) as usize;
            let last = (utterance.end.as_micros() / FRAME_MICROS) as usize;
            for slot in who.iter_mut().take(last).skip(first) {
                *slot = match *slot {
                    None => Some(speaker),
                    Some(other) if other == speaker => Some(other),
                    Some(_) => Some(None),
                };
            }
        }
        who.iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let speaker = (*slot)??;
                Some(Frame {
                    at: StreamTime::from_micros(index as u64 * FRAME_MICROS + FRAME_MICROS / 2),
                    speaker,
                })
            })
            .collect()
    }

    /// The length of the meeting's speech: the latest end.
    pub fn end(&self) -> StreamTime {
        self.utterances
            .iter()
            .map(|u| u.end)
            .max()
            .unwrap_or(StreamTime::ZERO)
    }
}
