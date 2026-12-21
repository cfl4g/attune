//! Runs a transcribe.cpp speaker model over one 16 kHz mono WAV and prints
//! JSON: the speaker spans of the whole file and, with `--cuts`, of each
//! prefix that ends at a cut (to check that earlier labels never change).
//!
//!   tcpp-diar <sortformer-low|sortformer-high|sortformer-vhigh|multitalker>
//!             <model.gguf> <meeting.wav> <metal|cpu> [--threads N] [--cuts S,S,..]
//!
//! Model loading follows Hex (src/transcription/local_transcriber.rs):
//! explicit backend, memory-mapped weights, one session per run.
use serde_json::{Value, json};
use std::time::Instant;
use transcribe_cpp::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (mode, model_path, wav_path, backend) = (&args[1], &args[2], &args[3], &args[4]);
    let mut threads = 0;
    let mut cuts: Vec<f64> = vec![];
    let mut i = 5;
    while i < args.len() {
        match args[i].as_str() {
            "--threads" => { threads = args[i + 1].parse().expect("threads"); i += 2 }
            "--cuts" => { cuts = args[i + 1].split(',').map(|s| s.parse().expect("cut")).collect(); i += 2 }
            other => panic!("unknown argument {other}"),
        }
    }
    disable_logging();
    let mut wav = hound::WavReader::open(wav_path).expect("wav");
    assert_eq!(wav.spec().sample_rate, 16000);
    assert_eq!(wav.spec().channels, 1);
    let pcm: Vec<f32> = wav.samples::<i16>().map(|s| s.expect("sample") as f32 / 32768.0).collect();

    let t = Instant::now();
    let backend = match backend.as_str() { "metal" => Backend::Metal, "cpu" => Backend::Cpu, b => panic!("backend {b}") };
    let model = Model::load_with(model_path, &ModelOptions { backend, ..Default::default() }).expect("load");
    let device = model.device().expect("device").kind.to_string();
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;

    let run = |pcm: &[f32]| -> Value {
        match mode.as_str() {
            "multitalker" => {
                let diarize = if std::env::var("BENCH_NO_DIARIZE").is_ok() { Diarize::Off } else { Diarize::On };
                let options = RunOptions { diarize, timestamps: TimestampKind::Word, ..Default::default() };
                let mut session = model.session_with(&SessionOptions { n_threads: threads, ..Default::default() }).expect("session");
                let r = session.run(pcm, &options).expect("run");
                // Each segment carries a speaker; words point at their segment.
                let segs: Vec<Value> = r.segments.iter().map(|s| json!({"speaker": s.speaker_id, "start": s.t0_ms as f64 / 1000.0, "end": s.t1_ms as f64 / 1000.0, "text": s.text})).collect();
                let words: Vec<Value> = r.words.iter().map(|w| json!({"speaker": r.segments.get(w.seg_index as usize).map(|s| s.speaker_id).unwrap_or(0), "start": w.t0_ms as f64 / 1000.0, "end": w.t1_ms as f64 / 1000.0, "text": w.text})).collect();
                let turns: Vec<Value> = r.speaker_segments.iter().map(|s| json!({"speaker": s.speaker_id, "start": s.t0_ms as f64 / 1000.0, "end": s.t1_ms as f64 / 1000.0})).collect();
                json!({"segments": segs, "words": words, "speakerSegments": turns, "text": r.text})
            }
            _ => {
                let preset = match mode.as_str() {
                    "sortformer-low" => SortformerPreset::LowLatency,
                    "sortformer-high" => SortformerPreset::HighLatency,
                    "sortformer-vhigh" => SortformerPreset::VeryHighLatency,
                    m => panic!("mode {m}"),
                };
                let options = DiarizeOptions { family: Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions { preset: Some(preset) })) };
                let mut session = model.diarize_session_with(&DiarizeSessionOptions { n_threads: threads }).expect("session");
                let segs = session.run(pcm, &options).expect("diarize");
                let segs: Vec<Value> = segs.iter().map(|s| json!({"speaker": s.speaker_id, "start": s.t0_ms as f64 / 1000.0, "end": s.t1_ms as f64 / 1000.0})).collect();
                json!({"segments": segs})
            }
        }
    };

    // Warm up on the first 8 s, as the panel's harness did, so shader
    // compilation and first-use allocation are not in the timed run.
    let t = Instant::now();
    run(&pcm[..128_000.min(pcm.len())]);
    let warm_ms = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    let full = run(&pcm);
    let elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mut prefixes = vec![];
    for cut in cuts {
        let n = ((cut * 16000.0) as usize).min(pcm.len());
        let t = Instant::now();
        let out = run(&pcm[..n]);
        prefixes.push(json!({"cut": cut, "elapsedMs": t.elapsed().as_secs_f64() * 1000.0, "output": out}));
    }
    println!("{}", json!({"mode": mode, "device": device, "threads": threads, "audioSeconds": pcm.len() as f64 / 16000.0,
        "loadMs": load_ms, "warmMs": warm_ms, "elapsedMs": elapsed_ms, "output": full, "prefixes": prefixes}));
}
