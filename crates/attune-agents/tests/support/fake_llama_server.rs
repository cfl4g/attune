//! A stand-in for llama.cpp's `llama-server`, started by the tests exactly as
//! the app starts the real one. It takes the same arguments and serves the
//! same routes on the loopback port it is given, but its "model" (`--model`)
//! is a JSON script saying how to behave:
//!
//! ```json
//! {"load_ms": 200, "exit_on_start": false, "noise_bytes": 0,
//!  "replies": [{"text": ["Hel", "lo"], "delay_ms": 0, "finish": "stop",
//!               "status": 200, "message": "", "crash_after": null,
//!               "filler_bytes": 0, "logprobs": false}]}
//! ```
//!
//! - `/health` answers 503 until `load_ms` have passed, then 200.
//! - The nth chat request gets `replies[n]` (the last one repeats), counting
//!   across restarts of the fake, streamed as llama-server streams: chunked
//!   server-sent events, `delay_ms` between pieces, then a finish chunk with
//!   timings, then `[DONE]`. `crash_after: k` exits the process after k
//!   pieces; `status` other than 200 answers with an OpenAI-shaped error;
//!   `filler_bytes` streams that many more bytes of text.
//!
//! Beside the script it records what happened, for the tests to read:
//! `<script>.starts` (each start's arguments), `<script>.requests` (each chat
//! request's JSON body, one per line) and `<script>.events` (`done n` or
//! `disconnected n` per reply).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test peer: anything unexpected should end it loudly"
)]

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use attune_core::clock::{Clock, SystemClock};
use serde_json::{Value, json};

struct Fake {
    script: Value,
    path: PathBuf,
    api_key: Option<String>,
    started: Instant,
    /// Serialises the request counter, which lives in a file so it survives
    /// a crash and restart.
    counter: Mutex<()>,
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let value = |flag: &str| {
        arguments
            .iter()
            .position(|argument| argument == flag)
            .and_then(|at| arguments.get(at + 1))
            .unwrap_or_else(|| panic!("{flag} is missing"))
            .clone()
    };
    let opt_value = |flag: &str| {
        arguments
            .iter()
            .position(|argument| argument == flag)
            .and_then(|at| arguments.get(at + 1))
            .cloned()
    };
    assert_eq!(
        value("--host"),
        "127.0.0.1",
        "llama-server must listen on loopback"
    );
    assert!(
        opt_value("--api-key").is_none(),
        "API key must be passed via LLAMA_API_KEY env, not --api-key argv"
    );
    #[allow(
        clippy::disallowed_methods,
        reason = "test peer mimics llama-server reading LLAMA_API_KEY from its own environment"
    )]
    let api_key = std::env::var("LLAMA_API_KEY")
        .ok()
        .filter(|key| !key.is_empty());
    let port: u16 = value("--port").parse().unwrap();
    let path = PathBuf::from(value("--model"));
    if let Some(draft) = opt_value("--model-draft") {
        assert!(Path::new(&draft).exists(), "the draft head is missing");
    }
    let script: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record(&path, "starts", &arguments[1..].join(" "));
    if let Some(bytes) = script["noise_bytes"].as_u64() {
        let line = [b'.'; 1023];
        let mut stderr = std::io::stderr().lock();
        for _ in 0..bytes / 1024 {
            stderr.write_all(&line).unwrap();
            stderr.write_all(b"\n").unwrap();
        }
    }
    eprintln!("main: loading model {}", path.display());
    if script["exit_on_start"].as_bool() == Some(true) {
        eprintln!("error: failed to load model: the fake was told to fail");
        std::process::exit(1);
    }
    let fake = Arc::new(Fake {
        script,
        path,
        api_key,
        started: SystemClock.now(),
        counter: Mutex::new(()),
    });
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let fake = Arc::clone(&fake);
        thread::spawn(move || fake.serve(stream));
    }
}

fn record(script: &Path, what: &str, line: &str) {
    let mut name = script.as_os_str().to_owned();
    name.push(format!(".{what}"));
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(PathBuf::from(name))
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

impl Fake {
    fn serve(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).is_err() {
            return;
        }
        let mut length = 0;
        let mut authorization: Option<String> = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                } else if name.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_owned());
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let path = request_line.split_whitespace().nth(1).unwrap_or_default();
        let mut stream = stream;
        // Mirror llama-server: /health is public, while /v1/* endpoints require
        // `Authorization: Bearer <LLAMA_API_KEY>` when LLAMA_API_KEY is set.
        if path != "/health"
            && let Some(expected) = &self.api_key
        {
            let expected_header = format!("Bearer {expected}");
            if authorization.as_deref() != Some(expected_header.as_str()) {
                respond(
                    &mut stream,
                    401,
                    &json!({"error": {"code": 401, "message": "Invalid API Key"}}),
                );
                return;
            }
        }
        match path {
            "/health" => {
                let loaded = SystemClock.now() - self.started
                    >= Duration::from_millis(self.script["load_ms"].as_u64().unwrap_or(0));
                if loaded {
                    respond(&mut stream, 200, &json!({"status": "ok"}));
                } else {
                    respond(
                        &mut stream,
                        503,
                        &json!({"error": {"message": "Loading model"}}),
                    );
                }
            }
            "/v1/models" => {
                let id = self.path.file_name().unwrap().to_string_lossy();
                respond(&mut stream, 200, &json!({"data": [{"id": id}]}));
            }
            "/v1/chat/completions" => self.chat(&mut stream, &body),
            "/v1/systemone" => self.decide(&mut stream, &body),
            _ => respond(
                &mut stream,
                404,
                &json!({"error": {"message": "no such route"}}),
            ),
        }
    }

    fn decide(&self, stream: &mut TcpStream, body: &[u8]) {
        let request: Value = serde_json::from_slice(body).unwrap();
        let n = self.next_request(&request);
        let replies = self.script["replies"].as_array().unwrap();
        let reply = &replies[n.min(replies.len() - 1)];
        let delay = Duration::from_millis(reply["delay_ms"].as_u64().unwrap_or(0));
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if reply["crash_after"].as_u64().is_some() {
            std::process::exit(1);
        }
        let status = reply["status"].as_u64().unwrap_or(200) as u16;
        if status != 200 {
            let message = reply["message"].as_str().unwrap_or("failed");
            respond(
                stream,
                status,
                &json!({"error": {"code": status, "message": message}}),
            );
            record(&self.path, "events", &format!("done {n}"));
            return;
        }
        let answers = if reply.get("answers").is_some() {
            reply["answers"].clone()
        } else {
            reply.clone()
        };
        let tokens = reply["input_tokens"].as_u64().unwrap_or(250);
        respond(
            stream,
            200,
            &json!({"answers": answers, "usage": {"input_tokens": tokens}}),
        );
        record(&self.path, "events", &format!("done {n}"));
    }

    fn chat(&self, stream: &mut TcpStream, body: &[u8]) {
        let replies = self.script["replies"].as_array().unwrap();
        let decision_only = replies
            .iter()
            .any(|r| r.get("answers").is_some() && r.get("text").is_none());
        if decision_only {
            respond(
                stream,
                400,
                &json!({"error": {"code": 400, "message": "decision-only fake script"}}),
            );
            return;
        }
        let request: Value = serde_json::from_slice(body).unwrap();
        let n = self.next_request(&request);
        let reply = &replies[n.min(replies.len() - 1)];
        let status = reply["status"].as_u64().unwrap_or(200) as u16;
        if status != 200 {
            let message = reply["message"].as_str().unwrap_or("failed");
            respond(
                stream,
                status,
                &json!({"error": {"code": status, "message": message}}),
            );
            record(&self.path, "events", &format!("done {n}"));
            return;
        }
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).is_err() {
            record(&self.path, "events", &format!("disconnected {n}"));
            return;
        }
        let delay = Duration::from_millis(reply["delay_ms"].as_u64().unwrap_or(0));
        let logprobs = reply["logprobs"].as_bool() == Some(true);
        let mut pieces: Vec<String> = reply["text"]
            .as_array()
            .map(|pieces| {
                pieces
                    .iter()
                    .map(|piece| piece.as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        let filler = reply["filler_bytes"].as_u64().unwrap_or(0) as usize;
        pieces.extend(std::iter::repeat_n(
            "x".repeat(64 * 1024),
            filler / (64 * 1024),
        ));
        for (index, piece) in pieces.iter().enumerate() {
            if reply["crash_after"].as_u64() == Some(index as u64) {
                std::process::exit(1);
            }
            let mut choice =
                json!({"index": 0, "delta": {"content": piece}, "finish_reason": null});
            if logprobs {
                choice["logprobs"] = json!({"content": [{
                    "token": piece, "logprob": -0.25,
                    "top_logprobs": [{"token": piece, "logprob": -0.25}, {"token": "false", "logprob": -1.5}],
                }]});
            }
            if send_event(stream, &json!({"choices": [choice]})).is_err() {
                record(&self.path, "events", &format!("disconnected {n}"));
                return;
            }
            thread::sleep(delay);
        }
        let finish = reply["finish"].as_str().unwrap_or("stop");
        let last = json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
            "timings": {"prompt_n": 120, "cache_n": 80, "prompt_ms": 12.5, "predicted_n": pieces.len(), "predicted_ms": 40.0},
        });
        let sent = send_event(stream, &last)
            .and_then(|()| chunk(stream, b"data: [DONE]\n\n"))
            .and_then(|()| stream.write_all(b"0\r\n\r\n"));
        let event = if sent.is_ok() { "done" } else { "disconnected" };
        record(&self.path, "events", &format!("{event} {n}"));
    }

    fn next_request(&self, request: &Value) -> usize {
        let _counting = self.counter.lock().unwrap();
        let mut name = self.path.as_os_str().to_owned();
        name.push(".requests");
        let seen = std::fs::read_to_string(PathBuf::from(&name))
            .map(|text| text.lines().count())
            .unwrap_or(0);
        record(&self.path, "requests", &request.to_string());
        seen
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).ok();
    stream.write_all(body.as_bytes()).ok();
}

fn send_event(stream: &mut TcpStream, event: &Value) -> std::io::Result<()> {
    chunk(stream, format!("data: {event}\n\n").as_bytes())
}

fn chunk(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(format!("{:x}\r\n", bytes.len()).as_bytes())?;
    stream.write_all(bytes)?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}
