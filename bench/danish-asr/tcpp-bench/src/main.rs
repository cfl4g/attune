//! Danish ASR benchmark runner on transcribe.cpp.
//!
//! Reads a manifest (JSONL: id, wav, text, seconds, optional onset_ms) of
//! 16 kHz mono WAV files and writes one JSONL row per utterance plus a
//! summary JSON line on stdout.
//!
//! - `offline`: one `Session::run` per file (the final pass), optionally
//!   split at Silero VAD pauses into chunks of at most `--chunk-s`.
//! - `stream`: one stream per file, fed `--feed-ms` slices. With `--realtime`
//!   each slice is fed when it would have arrived from a microphone, so the
//!   first-text time includes compute. Without it, slices go in as fast as
//!   possible and only the audio position of the first text is meaningful.
//! - `onsets`: Silero VAD speech onset per file, for the latency measure.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use transcribe_cpp::{
    Backend, CommitPolicy, Model, ModelOptions, ParakeetStreamOptions, RunOptions, StreamExtension,
    StreamOptions, TimestampKind, VadOptions,
};

const RATE: usize = 16_000;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum BackendArg {
    Auto,
    Cpu,
    Metal,
    Vulkan,
}

impl From<BackendArg> for Backend {
    fn from(value: BackendArg) -> Self {
        match value {
            BackendArg::Auto => Backend::Auto,
            BackendArg::Cpu => Backend::Cpu,
            BackendArg::Metal => Backend::Metal,
            BackendArg::Vulkan => Backend::Vulkan,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum TimestampArg {
    None,
    Segment,
}

#[derive(clap::Args)]
struct Common {
    #[arg(long)]
    model: PathBuf,
    #[arg(long)]
    manifest: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// Language hint passed to the model ("da" for Whisper/Canary, "da-DK" for Nemotron).
    #[arg(long)]
    language: Option<String>,
    #[arg(long, value_enum, default_value = "auto")]
    backend: BackendArg,
    /// Only the first N manifest rows.
    #[arg(long)]
    limit: Option<usize>,
    /// Free-form label copied into the summary.
    #[arg(long, default_value = "")]
    label: String,
}

#[derive(Subcommand)]
enum Command {
    Offline {
        #[command(flatten)]
        common: Common,
        /// Silero VAD GGUF; when set, files are split at pauses into chunks of at most --chunk-s.
        #[arg(long)]
        vad: Option<PathBuf>,
        #[arg(long, default_value_t = 30.0)]
        chunk_s: f64,
        /// Timestamp mode: none (text only, as Attune runs the fine-tune) or segment.
        #[arg(long, value_enum, default_value = "none")]
        timestamps: TimestampArg,
    },
    Stream {
        #[command(flatten)]
        common: Common,
        /// Cache-aware right context in encoder frames (Nemotron: 0, 3, 6 or 13).
        #[arg(long)]
        att_right: Option<i32>,
        #[arg(long, default_value_t = 80)]
        feed_ms: usize,
        #[arg(long)]
        realtime: bool,
    },
    Onsets {
        #[arg(long)]
        vad: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Deserialize, Serialize, Clone)]
struct Row {
    id: String,
    wav: PathBuf,
    text: String,
    seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    onset_ms: Option<f64>,
}

fn read_manifest(path: &PathBuf, limit: Option<usize>) -> Vec<Row> {
    let file = BufReader::new(File::open(path).expect("open manifest"));
    let rows = file
        .lines()
        .map(|line| line.expect("read manifest"))
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Row>(&line).expect("parse manifest row"));
    match limit {
        Some(n) => rows.take(n).collect(),
        None => rows.collect(),
    }
}

fn read_wav(path: &PathBuf) -> Vec<f32> {
    let mut reader = hound::WavReader::open(path).expect("open wav");
    let spec = reader.spec();
    assert_eq!(spec.sample_rate as usize, RATE, "{path:?} is not 16 kHz");
    assert_eq!(spec.channels, 1, "{path:?} is not mono");
    match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.expect("sample") as f32 / scale).collect()
        }
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| s.expect("sample")).collect(),
    }
}

fn has_word(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

fn load(common: &Common) -> (Model, f64) {
    let started = Instant::now();
    let options = ModelOptions { backend: common.backend.into(), ..Default::default() };
    let model = Model::load_with(&common.model, &options).expect("load model");
    (model, started.elapsed().as_secs_f64() * 1000.0)
}

/// Silero speech segments merged greedily into chunks of at most `max_s`,
/// cut only at pauses; a single segment longer than `max_s` is split evenly.
fn vad_chunks(vad: &mut transcribe_cpp::VadSession, pcm: &[f32], max_s: f64) -> Vec<(usize, usize)> {
    let max = (max_s * RATE as f64) as usize;
    let result = vad.run(pcm, &VadOptions::default()).expect("vad run");
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    for segment in result.segments {
        let (start, end) = (segment.start_sample.max(0) as usize, (segment.end_sample as usize).min(pcm.len()));
        let mut pieces = vec![];
        let n = (end - start).div_ceil(max).max(1);
        for i in 0..n {
            pieces.push((start + (end - start) * i / n, start + (end - start) * (i + 1) / n));
        }
        for (s, e) in pieces {
            match chunks.last_mut() {
                Some(last) if e - last.0 <= max => last.1 = e,
                _ => chunks.push((s, e)),
            }
        }
    }
    chunks
}

fn offline(common: Common, vad_path: Option<PathBuf>, chunk_s: f64, timestamps: TimestampArg) {
    let rows = read_manifest(&common.manifest, common.limit);
    let (model, load_ms) = load(&common);
    let caps = model.capabilities().expect("capabilities");
    let mut vad_model_session = vad_path.map(|p| {
        let m = Model::load(&p).expect("load vad");
        let s = m.vad_session().expect("vad session");
        (m, s)
    });
    let mut session = model.session().expect("session");
    let options = RunOptions {
        language: common.language.clone(),
        timestamps: match timestamps {
            TimestampArg::None => TimestampKind::None,
            TimestampArg::Segment => TimestampKind::Segment,
        },
        ..Default::default()
    };
    // Warm-up on the first file (not counted), so no measured file pays shader compiles.
    let warm = Instant::now();
    if let Some(row) = rows.first() {
        let _ = session.run(&read_wav(&row.wav), &options);
    }
    let warm_ms = warm.elapsed().as_secs_f64() * 1000.0;

    let mut out = BufWriter::new(File::create(&common.out).expect("create out"));
    let (mut audio_s, mut compute_s, mut errors) = (0.0, 0.0, 0usize);
    for row in &rows {
        let pcm = read_wav(&row.wav);
        audio_s += pcm.len() as f64 / RATE as f64;
        let started = Instant::now();
        let text = match vad_model_session.as_mut() {
            Some((_, vad)) => {
                let mut parts = vec![];
                for (s, e) in vad_chunks(vad, &pcm, chunk_s) {
                    match session.run(&pcm[s..e], &options) {
                        Ok(t) => parts.push(t.text.trim().to_string()),
                        Err(error) => {
                            errors += 1;
                            eprintln!("{}: chunk {s}..{e}: {error}", row.id);
                        }
                    }
                }
                parts.join(" ")
            }
            None => match session.run(&pcm, &options) {
                Ok(t) => t.text.trim().to_string(),
                Err(error) => {
                    errors += 1;
                    eprintln!("{}: {error}", row.id);
                    String::new()
                }
            },
        };
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        compute_s += ms / 1000.0;
        let line = serde_json::json!({"id": row.id, "text": text, "compute_ms": round(ms), "audio_s": row.seconds});
        writeln!(out, "{line}").unwrap();
    }
    let summary = serde_json::json!({
        "mode": "offline", "label": common.label, "model": common.model, "language": common.language,
        "vad_chunking": vad_model_session.is_some(), "max_audio_ms": caps.max_audio_ms,
        "files": rows.len(), "errors": errors, "load_ms": round(load_ms), "warm_ms": round(warm_ms),
        "audio_s": round(audio_s), "compute_s": round(compute_s), "x_realtime": round(audio_s / compute_s),
    });
    println!("{summary}");
}

fn stream(common: Common, att_right: Option<i32>, feed_ms: usize, realtime: bool) {
    let rows = read_manifest(&common.manifest, common.limit);
    let (model, load_ms) = load(&common);
    assert!(model.capabilities().expect("capabilities").supports_streaming, "model does not stream");
    let mut session = model.session().expect("session");
    let run = RunOptions { language: common.language.clone(), ..Default::default() };
    let stream_options = StreamOptions {
        commit_policy: CommitPolicy::Auto,
        family: att_right.map(|r| StreamExtension::ParakeetStream(ParakeetStreamOptions { att_context_right: Some(r) })),
        ..Default::default()
    };
    let feed = feed_ms * RATE / 1000;

    // Warm-up stream on the first file (not counted).
    if let Some(row) = rows.first() {
        let mut s = session.stream(&run, &stream_options).expect("stream begin");
        for chunk in read_wav(&row.wav).chunks(feed) {
            s.feed(chunk).expect("feed");
        }
        s.finalize().expect("finalize");
    }

    let mut out = BufWriter::new(File::create(&common.out).expect("create out"));
    let (mut audio_s, mut feed_s, mut finalize_s) = (0.0, 0.0, 0.0);
    let mut latencies = vec![];
    let mut feed_times: Vec<f64> = vec![]; // ms per feed call, every file
    for row in &rows {
        let pcm = read_wav(&row.wav);
        audio_s += pcm.len() as f64 / RATE as f64;
        let mut s = session.stream(&run, &stream_options).expect("stream begin");
        let t0 = Instant::now();
        let mut first: Option<(f64, f64)> = None; // (wall ms since start, audio ms fed)
        let mut fed = 0usize;
        for (k, chunk) in pcm.chunks(feed).enumerate() {
            if realtime {
                let due = Duration::from_secs_f64(((k * feed + chunk.len()) as f64) / RATE as f64);
                if let Some(wait) = due.checked_sub(t0.elapsed()) {
                    sleep(wait);
                }
            }
            let started = Instant::now();
            s.feed(chunk).expect("feed");
            let took = started.elapsed().as_secs_f64();
            feed_s += took;
            feed_times.push(took * 1000.0);
            fed += chunk.len();
            if first.is_none() && has_word(&s.text().full) {
                first = Some((t0.elapsed().as_secs_f64() * 1000.0, fed as f64 * 1000.0 / RATE as f64));
            }
        }
        let started = Instant::now();
        s.finalize().expect("finalize");
        finalize_s += started.elapsed().as_secs_f64();
        let text = s.text().full.trim().to_string();
        let onset = row.onset_ms;
        let latency = match (first, onset) {
            (Some((wall, audio)), Some(on)) => Some(if realtime { wall - on } else { audio - on }),
            _ => None,
        };
        if let Some(l) = latency {
            latencies.push(l);
        }
        let line = serde_json::json!({
            "id": row.id, "text": text, "audio_s": row.seconds, "onset_ms": onset,
            "first_text_wall_ms": first.map(|f| round(f.0)), "first_text_audio_ms": first.map(|f| round(f.1)),
            "first_text_latency_ms": latency.map(round),
        });
        writeln!(out, "{line}").unwrap();
    }
    latencies.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| latencies.get(((latencies.len() as f64 - 1.0) * p).round() as usize).copied().map(round);
    feed_times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let fpct = |p: f64| feed_times.get(((feed_times.len() as f64 - 1.0) * p).round() as usize).copied().map(round);
    let over = feed_times.iter().filter(|&&t| t > feed_ms as f64).count();
    let summary = serde_json::json!({
        "mode": "stream", "label": common.label, "model": common.model, "language": common.language,
        "att_right": att_right, "feed_ms": feed_ms, "realtime": realtime, "files": rows.len(),
        "load_ms": round(load_ms), "audio_s": round(audio_s), "feed_compute_s": round(feed_s),
        "finalize_s": round(finalize_s), "x_realtime": round(audio_s / (feed_s + finalize_s)),
        "latency_ms": {"n": latencies.len(), "p50": pct(0.5), "p90": pct(0.9), "min": pct(0.0), "max": pct(1.0)},
        "feed_call_ms": {"n": feed_times.len(), "p50": fpct(0.5), "p90": fpct(0.9), "p99": fpct(0.99), "max": fpct(1.0), "over_feed_ms": over},
    });
    println!("{summary}");
}

fn onsets(vad: PathBuf, manifest: PathBuf, out_path: PathBuf) {
    let rows = read_manifest(&manifest, None);
    let model = Model::load(&vad).expect("load vad");
    let mut session = model.vad_session().expect("vad session");
    let mut out = BufWriter::new(File::create(&out_path).expect("create out"));
    for mut row in rows {
        let pcm = read_wav(&row.wav);
        let result = session.run(&pcm, &VadOptions::default()).expect("vad run");
        row.onset_ms = result.segments.first().map(|s| round(s.start_sample as f64 * 1000.0 / RATE as f64));
        writeln!(out, "{}", serde_json::to_string(&row).unwrap()).unwrap();
    }
}

fn round(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn main() {
    match Cli::parse().command {
        Command::Offline { common, vad, chunk_s, timestamps } => offline(common, vad, chunk_s, timestamps),
        Command::Stream { common, att_right, feed_ms, realtime } => stream(common, att_right, feed_ms, realtime),
        Command::Onsets { vad, manifest, out } => onsets(vad, manifest, out),
    }
}
