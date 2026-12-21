//! `frame-report FILE [--gate]`: reads a frame probe log
//! (`attune-app --frame-probe FILE`) or a Rune trace (`--native --trace FILE`)
//! and prints dropped frames, p50, p95, p99 and worst frame time. With
//! `--gate`, exits 1 unless no frame dropped and the worst fits the refresh.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use attune_app::probe::{Report, parse_log};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (path, gate) = match args.as_slice() {
        [path] => (path, false),
        [path, flag] if flag == "--gate" => (path, true),
        _ => {
            eprintln!("usage: frame-report FILE [--gate]");
            return ExitCode::FAILURE;
        }
    };
    let parsed = std::fs::read_to_string(path)
        .map_err(|error| error.to_string())
        .and_then(|text| parse_log(&text));
    let (header, frames) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("frame-report: {path}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let report = Report::from_frames(&frames, header.hz);
    println!("{report}");
    if gate && !report.meets_gate() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
