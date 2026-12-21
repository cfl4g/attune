//! The name-change trace: which event changed a name that had been shown.
//!
//! ```text
//! cargo run --locked --release -p attune-quality --example name-trace -- \
//!     reference.tsv speech-mixed.jsonl speakers-mixed.jsonl
//! ```
//!
//! Replays a recorded pass (`attune-quality listen --capture mixed`: the
//! recognizer's and the speaker engine's decisions) through the real
//! transcript ledger in the order the quality check's scorer does, and
//! after each event compares what the window would show with what it showed
//! before. Two views, printed as one JSON object:
//!
//! - **Words**: a word whose text and times stayed the same but whose
//!   speaker changed: a shown name changed, which the agreed target forbids.
//!   Each comes with the event that changed it.
//! - **Frames**: the scorer's own measure (`relabelled`: the share of
//!   labelled 10 ms reference frames whose label changed after it showed),
//!   counted per kind of event that changed it. The trace checks that it
//!   reproduces the scorer's number, so the two views describe the same
//!   replay.
//!
//! `bench/quality/name_trace.sh` makes the pass and runs this on a recording
//! of `bench/recordings`.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::Path;
use std::process::ExitCode;

use attune_core::engine::{AudioKind, EngineEvent, TimedEvent, parse_events};
use attune_core::time::StreamTime;
use attune_core::tracks::TrackedTranscript;
use attune_core::transcript::SpeakerId;
use attune_quality::reference::{Frame, Reference};
use attune_quality::score::{self, Track};
use serde_json::{Value, json};

/// How many examples of each kind the output lists.
const EXAMPLES: usize = 40;

/// A shown word: its text and times identify it across events.
type WordKey = (StreamTime, StreamTime, String);

#[derive(Clone)]
struct Shown {
    key: WordKey,
    speaker: SpeakerId,
}

impl Shown {
    fn json(&self) -> Value {
        let (start, end, text) = &self.key;
        json!({
            "text": text,
            "start": start.as_secs_f64(),
            "end": end.as_secs_f64(),
            "speaker": self.speaker.0,
        })
    }
}

/// What one event changed.
struct Cause<'a> {
    at: StreamTime,
    /// Its place in the replay, counted from 0.
    index: usize,
    event: Option<&'a EngineEvent>,
}

impl Cause<'_> {
    fn kind(&self) -> &'static str {
        match self.event {
            Some(EngineEvent::Speaker(_)) => "speaker",
            Some(EngineEvent::Speech(_)) => "speech",
            None => "finalize",
        }
    }

    fn json(&self) -> Value {
        json!({
            "at": self.at.as_secs_f64(),
            "index": self.index,
            "kind": self.kind(),
            "event": self.event,
        })
    }
}

struct Trace {
    frames: Vec<Frame>,
    /// Each frame's label when last seen labelled.
    frame_last: Vec<Option<Shown>>,
    changed_frames: BTreeSet<usize>,
    frame_changes_by_kind: BTreeMap<&'static str, usize>,
    frame_examples: Vec<Value>,
    word_last: BTreeMap<WordKey, SpeakerId>,
    changed_words: BTreeSet<WordKey>,
    word_examples: Vec<Value>,
}

impl Trace {
    fn new(frames: Vec<Frame>) -> Self {
        Trace {
            frame_last: vec![None; frames.len()],
            frames,
            changed_frames: BTreeSet::new(),
            frame_changes_by_kind: BTreeMap::new(),
            frame_examples: Vec::new(),
            word_last: BTreeMap::new(),
            changed_words: BTreeSet::new(),
            word_examples: Vec::new(),
        }
    }

    fn see(&mut self, cause: &Cause, transcript: &TrackedTranscript) {
        let shown: Vec<Shown> = transcript
            .turns()
            .iter()
            .filter_map(|turn| turn.speaker.map(|speaker| (turn, speaker)))
            .flat_map(|(turn, speaker)| {
                turn.words.iter().map(move |word| Shown {
                    key: (word.word.start, word.word.end, word.word.text.clone()),
                    speaker,
                })
            })
            .collect();

        // Frames: a word covers the frames from its start to its end; a
        // frame changed when its newest word's label differs from the last
        // one seen and no word over it still has that label, as the scorer
        // counts it.
        let mut over = vec![Vec::new(); self.frames.len()];
        for (i, word) in shown.iter().enumerate() {
            if let Some(old) = self.word_last.insert(word.key.clone(), word.speaker)
                && old != word.speaker
            {
                self.changed_words.insert(word.key.clone());
                if self.word_examples.len() < EXAMPLES {
                    self.word_examples.push(json!({
                        "word": word.json(),
                        "previousSpeaker": old.0,
                        "cause": cause.json(),
                    }));
                }
            }
            let (start, end, _) = &word.key;
            let lo = self.frames.partition_point(|f| f.at < *start);
            let hi = self.frames.partition_point(|f| f.at < *end);
            for words in &mut over[lo..hi] {
                words.push(i);
            }
        }
        for (frame, words) in over.iter().enumerate() {
            let Some(&newest) = words.last() else {
                continue;
            };
            let current = &shown[newest];
            if let Some(previous) = &self.frame_last[frame]
                && previous.speaker != current.speaker
                && !words.iter().any(|w| shown[*w].speaker == previous.speaker)
            {
                self.changed_frames.insert(frame);
                *self.frame_changes_by_kind.entry(cause.kind()).or_default() += 1;
                if self.frame_examples.len() < EXAMPLES {
                    self.frame_examples.push(json!({
                        "frame": self.frames[frame].at.as_secs_f64(),
                        "previous": previous.json(),
                        "current": current.json(),
                        "cause": {"at": cause.at.as_secs_f64(), "index": cause.index, "kind": cause.kind()},
                    }));
                }
            }
            self.frame_last[frame] = Some(current.clone());
        }
    }
}

fn read_events(path: &str) -> Result<Vec<TimedEvent>, Box<dyn Error>> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("could not read {path}: {e}"))?;
    Ok(parse_events(&text).map_err(|e| format!("{path}: {e}"))?)
}

fn run(args: &[String]) -> Result<Value, Box<dyn Error>> {
    let [reference, speech, speakers] = args else {
        return Err("usage: name-trace reference.tsv speech.jsonl speakers.jsonl".into());
    };
    let reference = Reference::read(Path::new(reference))?;
    let mut events = read_events(speech)?;
    events.extend(read_events(speakers)?);
    // A stable sort by time: at the same time speech goes before speakers,
    // as the scorer orders one track's events.
    events.sort_by_key(|e| e.at);

    let mut trace = Trace::new(reference.frames());
    let mut transcript = TrackedTranscript::new();
    for (index, timed) in events.iter().enumerate() {
        if transcript.apply(AudioKind::Microphone, &timed.event) {
            let cause = Cause {
                at: timed.at,
                index,
                event: Some(&timed.event),
            };
            trace.see(&cause, &transcript);
        }
    }
    if transcript.finalize_drafts() {
        let cause = Cause {
            at: events.last().map_or(StreamTime::ZERO, |e| e.at),
            index: events.len(),
            event: None,
        };
        trace.see(&cause, &transcript);
    }

    let labelled = trace.frame_last.iter().filter(|f| f.is_some()).count();
    let relabelled = trace.changed_frames.len() as f64 / labelled.max(1) as f64;
    let scored = score::score(
        &reference,
        &[Track {
            name: "mixed".into(),
            events,
        }],
        None,
    );
    if (relabelled - scored.relabelled).abs() > 1e-12 {
        return Err(format!(
            "the trace counts {relabelled} relabelled, the scorer {}: they replayed differently",
            scored.relabelled
        )
        .into());
    }
    Ok(json!({
        "wordsThatChangedName": trace.changed_words.len(),
        "words": trace.word_examples,
        "relabelled": relabelled,
        "changedFrames": trace.changed_frames.len(),
        "labelledFrames": labelled,
        "frameChangesByEvent": trace.frame_changes_by_kind,
        "frames": trace.frame_examples,
    }))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("name-trace: {error}");
            ExitCode::FAILURE
        }
    }
}
