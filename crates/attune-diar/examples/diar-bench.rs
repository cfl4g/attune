//! The speaker bench's runner: one backend and one label policy over a
//! 16 kHz WAV, as the live app runs them, then the final pass. Prints one
//! JSON object for `bench/diar/score.py` and `bench/diar/probe.py`.
//!
//! ```text
//! cargo run --locked --release -p attune-diar --example diar-bench -- \
//!     [--model one-voice] [--policy stable] [--cuts 30,60.3,90.7] meeting.wav
//! ```
//!
//! The live run plays the file in 10 ms packets through a `LiveDiarizer` on
//! the speaker engine, as the session's speaker worker does, and after each
//! packet waits for the engine to answer (`LiveDiarizer::settle`), so what
//! shows when does not depend on how busy the machine is: each change is
//! placed at the audio time of its packet plus the time the engine took
//! (`lagMs`), as the bake-off harness placed Attune's updates. `final` is
//! what the live path shows at the end; `finalPass` is the model over the
//! whole file, aligned to the live speakers as the app's final pass does
//! (`finalPassKeptLive` when it kept the live speakers instead).
//! `--cuts` also runs the live path on prefixes of the file, for the prefix
//! probe: labels a backend has shown should not change with more audio.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use attune_core::clock::{self, Clock};
use attune_core::engine::{AudioKind, AudioPacket, Diarizer, SpeakerEvent};
use attune_core::speakers::SpeakerMap;
use attune_core::time::StreamTime;
use attune_core::transcript::SpeakerSegment;
use attune_diar::{
    LiveDiarizer, MODELS, POLICIES, SAMPLE_RATE, SpeakerEngine, UNLOAD_AFTER, final_speakers,
    model_named, policy_named,
};
use serde_json::{Value, json};

const PACKET: usize = 160;

struct Args {
    model: String,
    policy: String,
    cuts: Vec<f64>,
    wav: String,
}

fn parse() -> Result<Args, String> {
    let mut args = Args {
        model: "one-voice".into(),
        policy: "stable".into(),
        cuts: Vec::new(),
        wav: String::new(),
    };
    let mut given = std::env::args().skip(1);
    while let Some(arg) = given.next() {
        let mut value = |name: &str| given.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--model" => args.model = value("--model")?,
            "--policy" => args.policy = value("--policy")?,
            "--cuts" => {
                args.cuts = value("--cuts")?
                    .split(',')
                    .map(|cut| {
                        cut.trim()
                            .parse::<f64>()
                            .map_err(|e| format!("--cuts: {e}"))
                    })
                    .collect::<Result<_, _>>()?;
            }
            wav if !wav.starts_with("--") && args.wav.is_empty() => args.wav = wav.into(),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.wav.is_empty() {
        return Err(format!(
            "usage: diar-bench [--model {}] [--policy {}] [--cuts S,S,...] meeting.wav",
            MODELS.join("|"),
            POLICIES.join("|")
        ));
    }
    Ok(args)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("diar-bench: {error}");
            ExitCode::FAILURE
        }
    }
}

fn millis(clock: &dyn Clock, since: Instant) -> f64 {
    clock.now().saturating_duration_since(since).as_secs_f64() * 1_000.0
}

fn run() -> Result<(), String> {
    let args = parse()?;
    let clock = clock::system();
    let samples = attune_asr::read_wav(args.wav.as_ref()).map_err(|e| e.0)?;
    let model = model_named(&args.model).ok_or(format!(
        "no model {}; there are {}",
        args.model,
        MODELS.join(", ")
    ))?;
    if policy_named(&args.policy).is_none() {
        return Err(format!(
            "no policy {}; there are {}",
            args.policy,
            POLICIES.join(", ")
        ));
    }
    let engine = SpeakerEngine::spawn(model, UNLOAD_AFTER).map_err(|e| e.0)?;
    let started = clock.now();
    engine.prepare().map_err(|e| e.0)?;
    let load_ms = millis(clock.as_ref(), started);

    let live = live_run(&engine, &args.policy, &samples, clock.as_ref())?;
    let started = clock.now();
    let spans = engine.diarize(samples.clone()).map_err(|e| e.0)?;
    let final_pass_ms = millis(clock.as_ref(), started);
    let shown = live.shown.segments();
    let aligned = final_speakers(&spans, &shown);
    let kept_live = aligned.is_none();
    let final_pass = aligned.unwrap_or(shown);

    let mut prefixes = Vec::new();
    for cut in &args.cuts {
        let end = ((cut * f64::from(SAMPLE_RATE)) as usize).min(samples.len());
        let prefix = live_run(&engine, &args.policy, &samples[..end], clock.as_ref())?;
        prefixes.push(json!({"cut": cut, "final": spans_json(&prefix.shown.segments())}));
    }
    engine.shut_down();

    let output = json!({
        "model": args.model,
        "policy": args.policy,
        "audioSeconds": samples.len() as f64 / f64::from(SAMPLE_RATE),
        "loadMs": load_ms,
        "liveMs": live.millis,
        "finalPassMs": final_pass_ms,
        "updates": live.updates,
        "final": spans_json(&live.shown.segments()),
        "finalPass": spans_json(&final_pass),
        "finalPassKeptLive": kept_live,
        "prefixes": prefixes,
    });
    println!("{output}");
    Ok(())
}

struct Live {
    updates: Vec<Value>,
    shown: Shown,
    millis: f64,
}

fn live_run(
    engine: &SpeakerEngine,
    policy: &str,
    samples: &[f32],
    clock: &dyn Clock,
) -> Result<Live, String> {
    let policy = policy_named(policy).ok_or("no such policy")?;
    let mut diarizer = LiveDiarizer::new(engine.clone(), policy);
    diarizer.prepare().map_err(|e| e.0)?;
    let mut shown = Shown::default();
    let mut updates = Vec::new();
    let began = clock.now();
    let mut heard = StreamTime::ZERO;
    for (index, chunk) in samples.chunks(PACKET).enumerate() {
        let packet = AudioPacket {
            kind: AudioKind::Mixed,
            start: StreamTime::ZERO.after_samples(index * PACKET, SAMPLE_RATE),
            sample_rate: SAMPLE_RATE,
            samples: Arc::from(chunk),
        };
        heard = packet.end();
        let started = clock.now();
        let mut events = diarizer.feed(&packet).map_err(|e| e.0)?;
        events.extend(diarizer.settle().map_err(|e| e.0)?);
        let lag = millis(clock, started);
        updates.extend(shown.update(&events, heard, lag));
    }
    let started = clock.now();
    let events = diarizer.flush().map_err(|e| e.0)?;
    let lag = millis(clock, started);
    updates.extend(shown.update(&events, heard, lag));
    Ok(Live {
        updates,
        shown,
        millis: millis(clock, began),
    })
}

/// What the live path shows: its speaker segments as the ledger keeps them
/// (closed ones added, open ones replaced, history replacing what came
/// before it, remaps followed).
#[derive(Default)]
struct Shown {
    closed: Vec<SpeakerSegment>,
    open: Vec<SpeakerSegment>,
    speakers: SpeakerMap,
}

impl Shown {
    /// Applies `events` decided once the audio reached `heard`, `lag_ms`
    /// after it, and returns the scorer's update: the labels shown from the
    /// earliest change to `heard`.
    fn update(&mut self, events: &[SpeakerEvent], heard: StreamTime, lag_ms: f64) -> Option<Value> {
        let from = events.iter().map(|event| self.apply(event)).min()?;
        let to = heard.max(from);
        let spans: Vec<SpeakerSegment> = self
            .segments()
            .into_iter()
            .filter(|s| s.end > from && s.start < to)
            .map(|s| SpeakerSegment {
                start: s.start.max(from),
                end: s.end.min(to),
                ..s
            })
            .collect();
        Some(json!({
            "at": heard.as_secs_f64(),
            "lagMs": lag_ms,
            "from": from.as_secs_f64(),
            "to": to.as_secs_f64(),
            "spans": spans_json(&spans),
        }))
    }

    /// Applies one event; returns the earliest time it can change.
    fn apply(&mut self, event: &SpeakerEvent) -> StreamTime {
        match event {
            SpeakerEvent::Segments { closed, open } => {
                let from = closed
                    .iter()
                    .chain(open)
                    .chain(&self.open)
                    .map(|s| s.start)
                    .min()
                    .unwrap_or(StreamTime::ZERO);
                self.closed.extend(closed.iter().copied());
                self.open = open.clone();
                from
            }
            SpeakerEvent::Remap(remap) => {
                self.speakers.remap(*remap);
                StreamTime::ZERO
            }
            SpeakerEvent::History { segments, until } => {
                let after = |s: &SpeakerSegment| {
                    (s.end > *until).then(|| SpeakerSegment {
                        start: s.start.max(*until),
                        ..*s
                    })
                };
                let kept: Vec<SpeakerSegment> = self.closed.iter().filter_map(after).collect();
                self.closed = segments
                    .iter()
                    .filter(|s| s.start < *until)
                    .map(|s| SpeakerSegment {
                        end: s.end.min(*until),
                        ..*s
                    })
                    .chain(kept)
                    .collect();
                self.open = self.open.iter().filter_map(after).collect();
                StreamTime::ZERO
            }
        }
    }

    /// Every segment shown, its speaker resolved, sorted by start.
    fn segments(&self) -> Vec<SpeakerSegment> {
        let mut all: Vec<SpeakerSegment> = self
            .closed
            .iter()
            .chain(&self.open)
            .map(|s| SpeakerSegment {
                speaker: self.speakers.resolve(s.speaker),
                ..*s
            })
            .collect();
        all.sort_by_key(|s| s.start);
        all
    }
}

fn spans_json(segments: &[SpeakerSegment]) -> Vec<Value> {
    segments
        .iter()
        .map(|s| {
            json!({
                "speaker": s.speaker.0,
                "start": s.start.as_secs_f64(),
                "end": s.end.as_secs_f64(),
            })
        })
        .collect()
}
