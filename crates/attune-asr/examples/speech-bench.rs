//! The speech benchmark: plays `ATTUNE_AUDIO_FIXTURE` once at real-time pace
//! through the app's audio source and the live recognizer, as a meeting
//! would, and prints one JSON line:
//!
//! - `prepare_ms`: load and prewarm before the meeting (cold on first run).
//! - `first_words_ms`: from the fixture's speech onset (its first sample
//!   louder than -40 dBFS, the threshold `scripts/synthetic-meeting.py` trims
//!   at) to the first event with a word, as the session would receive it.
//! - `inference_ms`: wall time spent inside `feed` and `flush`.
//! - `realtime_factor`: audio seconds over inference seconds.
//! - `words`, `missed_packets` (a queue that filled: the recognizer fell
//!   behind), `text` (what the transcript shows at the end: the events
//!   through the ledger).
//! - `refined` (Danish): how many utterances live refinement replaced, and
//!   how long after each one's speech ended (its last refined word) and
//!   after it was cut (its end) the refined words came out: median, 90th
//!   percentile and most, in ms. Each one is also on stderr.
//!
//! `--language da` runs the Danish live model (Nemotron 3.5) instead of the
//! English one, refined by Whisper when it is in the models folder; the
//! fixture must then be Danish speech. A models folder without Whisper
//! gives the draft alone.
//!
//! `scripts/bench-speech` runs it three times with the synthetic meeting and
//! adds memory. Use synthetic or public-dataset audio only.

use std::error::Error;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::Duration;

use attune_asr::{EngineSettings, LiveModel, SAMPLE_RATE, SpeechEngine, catalog};
use attune_core::clock;
use attune_core::config::{AUDIO_FIXTURE, Config};
use attune_core::engine::{AudioSource, EngineEvent, PacketSink, SpeechEvent, SpeechRecognizer};
use attune_core::language::Language;
use attune_core::ledger::TranscriptLedger;
use attune_core::session::WORKER_QUEUE;
use attune_core::time::StreamTime;

fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let language = match args.as_slice() {
        [] => Language::English,
        [flag, code] if flag == "--language" => {
            Language::from_code(code).ok_or_else(|| format!("unsupported language {code:?}"))?
        }
        _ => return Err("usage: speech-bench [--language en|da]".into()),
    };
    let fixture = config
        .audio_fixture
        .clone()
        .ok_or_else(|| format!("set {AUDIO_FIXTURE} to a 16 kHz WAV of synthetic speech"))?;
    let (duration, onset) = measure(&fixture)?;
    let clock = clock::system();

    let models = catalog::models_dir(config.models_dir.as_deref())?;
    let engine = SpeechEngine::spawn(EngineSettings::new(models), clock.clone())?;
    let mut recognizer = engine.recognizer(LiveModel::for_language(language), Default::default());
    let began = clock.now();
    recognizer.prepare()?;
    let prepare = clock.now() - began;

    let mut source = attune_audio::open(
        &config,
        clock.clone(),
        &attune_audio::CaptureOptions::default(),
    )?;
    let (queue, packets) = sync_channel(WORKER_QUEUE);
    let sink = PacketSink::new(vec![queue]);
    source.start(sink.clone())?;

    let mut anchor = None;
    let mut first_words = None;
    let mut inference = Duration::ZERO;
    let mut ledger = TranscriptLedger::new();
    // Each refinement's speech end, cut, and when it came out.
    let mut refinements: Vec<(StreamTime, StreamTime, std::time::Instant)> = Vec::new();
    let mut take = |events: Vec<SpeechEvent>, at: std::time::Instant, first: &mut Option<_>| {
        for event in events {
            let words = match &event {
                SpeechEvent::Final(words) | SpeechEvent::Partial(words) => words,
                SpeechEvent::Replace { to, words, .. } => {
                    if let Some(last) = words.last() {
                        refinements.push((last.end, *to, at));
                    }
                    words
                }
            };
            if first.is_none() && !words.is_empty() {
                *first = Some(at);
            }
            ledger.apply(&EngineEvent::Speech(event));
        }
    };
    loop {
        let packet = match packets.recv_timeout(Duration::from_secs(5)) {
            Ok(packet) => packet,
            Err(RecvTimeoutError::Timeout) => return Err("the audio fixture stopped".into()),
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let arrived = clock.now();
        // The wall time of stream time zero: the fixture delivers each packet
        // when its last sample is due.
        anchor.get_or_insert_with(|| arrived - packet.end().since(StreamTime::ZERO));
        let before = clock.now();
        let events = recognizer.feed(&packet)?;
        let after = clock.now();
        inference += after - before;
        take(events, after, &mut first_words);
        if packet.end() >= duration {
            source.stop();
            break;
        }
    }
    let before = clock.now();
    let events = recognizer.flush()?;
    let after = clock.now();
    inference += after - before;
    take(events, after, &mut first_words);

    let zero = anchor.ok_or("the audio fixture sent nothing")?;
    let first_words_ms =
        first_words.map(|at| (at - zero).as_secs_f64() * 1_000.0 - onset.as_secs_f64() * 1_000.0);
    let audio = duration.as_secs_f64();
    ledger.finalize_drafts();
    let words = ledger
        .turns()
        .iter()
        .map(|turn| turn.words.len())
        .sum::<usize>();
    let text = ledger
        .turns()
        .iter()
        .map(|turn| turn.final_text())
        .collect::<Vec<_>>()
        .join(" ");
    let after = |time: fn(&(StreamTime, StreamTime, std::time::Instant)) -> StreamTime| {
        let mut delays: Vec<f64> = refinements
            .iter()
            .map(|refinement| {
                let due = time(refinement).since(StreamTime::ZERO);
                (refinement.2 - zero).as_secs_f64() * 1_000.0 - due.as_secs_f64() * 1_000.0
            })
            .collect();
        delays.sort_by(f64::total_cmp);
        let at = |share: f64| {
            delays
                .get(((delays.len() as f64 - 1.0) * share).round() as usize)
                .copied()
                .map(round)
        };
        serde_json::json!({"p50": at(0.5), "p90": at(0.9), "max": at(1.0)})
    };
    // Each refinement on stderr, to explain the slow ones.
    for (speech_end, cut, at) in &refinements {
        let out = (*at - zero).as_secs_f64();
        eprintln!(
            "refined: cut at {:.2} s, speech ended {:.2} s, out at {out:.2} s ({:.0} ms after the cut)",
            cut.as_secs_f64(),
            speech_end.as_secs_f64(),
            (out - cut.as_secs_f64()) * 1_000.0
        );
    }
    let refined = serde_json::json!({
        "utterances": refinements.len(),
        "after_speech_ms": after(|r| r.0),
        "after_cut_ms": after(|r| r.1),
    });
    let report = serde_json::json!({
        "language": language.code(),
        "audio_s": round(audio),
        "onset_s": round(onset.as_secs_f64()),
        "prepare_ms": round(prepare.as_secs_f64() * 1_000.0),
        "first_words_ms": first_words_ms.map(round),
        "inference_ms": round(inference.as_secs_f64() * 1_000.0),
        "realtime_factor": round(audio / inference.as_secs_f64()),
        "words": words,
        "missed_packets": sink.missed(),
        "refined": refined,
        "text": text,
    });
    println!("{report}");
    Ok(())
}

/// The fixture's length and the stream time of its first sample louder than
/// -40 dBFS (300 of 32,768).
fn measure(path: &std::path::Path) -> Result<(StreamTime, StreamTime), Box<dyn Error>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE || spec.channels != 1 || spec.bits_per_sample != 16 {
        return Err(format!("{} must be 16 kHz mono 16-bit", path.display()).into());
    }
    let samples = reader.samples::<i16>().collect::<Result<Vec<_>, _>>()?;
    let loud = samples
        .iter()
        .position(|sample| sample.unsigned_abs() > 300)
        .ok_or("the fixture holds no speech")?;
    Ok((
        StreamTime::ZERO.after_samples(samples.len(), SAMPLE_RATE),
        StreamTime::ZERO.after_samples(loud, SAMPLE_RATE),
    ))
}

fn round(value: f64) -> f64 {
    (value * 1_000.0).round() / 1_000.0
}
