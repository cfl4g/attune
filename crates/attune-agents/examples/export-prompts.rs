//! Exports exact runtime model requests and the deterministic prompt manifest
//! from Attune's production request builders.
//!
//! ```sh
//! # Print the prompt manifest (one SHA-256 hash per task):
//! cargo run --locked -p attune-agents --example export-prompts -- --manifest
//!
//! # Update crates/attune-agents/prompt_manifest.json in place:
//! cargo run --locked -p attune-agents --example export-prompts -- --write-manifest
//!
//! # Export exact runtime requests (JSONL) for a meetings.jsonl or fixture JSON:
//! cargo run --locked -p attune-agents --example export-prompts -- \
//!     crates/attune-agents/tests/fixtures/sales-call.json \
//!     [--tasks=synthesis_outcomes,live_alerts] [--model=e4b|26b] [--out=FILE]
//!
//! # Read meeting JSONL from stdin (for Python helpers):
//! cargo run --locked -p attune-agents --example export-prompts -- \
//!     --stdin [--tasks=...]
//! ```

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::path::Path;

use attune_agents::BuiltInModel;
use attune_agents::prompt_export::{
    ExportOptions, MANIFEST_RELATIVE_PATH, build_manifest, export_meeting,
};
use serde_json::Value;

fn main() -> Result<(), String> {
    let usage = "usage: export-prompts [--manifest | --write-manifest | (--stdin | MEETINGS_FILE) [--tasks=A,B] [--model=e4b|26b] [--out=FILE]]";
    let mut show_manifest = false;
    let mut write_manifest = false;
    let mut use_stdin = false;
    let mut out_path: Option<String> = None;
    let mut options = ExportOptions::default();
    let mut positional: Vec<String> = Vec::new();

    for arg in std::env::args().skip(1) {
        if arg == "--manifest" {
            show_manifest = true;
        } else if arg == "--write-manifest" {
            write_manifest = true;
        } else if arg == "--stdin" {
            use_stdin = true;
        } else if let Some(val) = arg.strip_prefix("--tasks=") {
            options.tasks = val
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect::<BTreeSet<_>>();
        } else if let Some(val) = arg.strip_prefix("--model=") {
            options.model = Some(match val {
                "e4b" | "gemma4-e4b" | "Gemma4E4B" => BuiltInModel::Gemma4E4B,
                "26b" | "gemma4-26b" | "Gemma4_26B" => BuiltInModel::Gemma4_26B,
                other => return Err(format!("unknown --model={other} (expected e4b or 26b)")),
            });
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out_path = Some(val.to_string());
        } else if arg == "--help" || arg == "-h" {
            println!("{usage}");
            return Ok(());
        } else if arg.starts_with("--") {
            return Err(format!("unknown option: {arg}\n{usage}"));
        } else {
            positional.push(arg);
        }
    }

    if show_manifest || write_manifest {
        let manifest = build_manifest();
        let mut encoded = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        encoded.push('\n');
        if write_manifest {
            let dest = Path::new(env!("CARGO_MANIFEST_DIR")).join("prompt_manifest.json");
            std::fs::write(&dest, &encoded)
                .map_err(|e| format!("failed to write {}: {e}", dest.display()))?;
            eprintln!("Wrote {MANIFEST_RELATIVE_PATH}");
        } else {
            print!("{encoded}");
        }
        return Ok(());
    }

    let meetings = if use_stdin {
        if !positional.is_empty() {
            return Err(format!("unexpected file argument with --stdin\n{usage}"));
        }
        let mut raw = String::new();
        io::stdin()
            .read_to_string(&mut raw)
            .map_err(|e| format!("stdin: {e}"))?;
        parse_meetings_text(&raw, "<stdin>")?
    } else {
        let path = match positional.as_slice() {
            [p] => p.as_str(),
            _ => return Err(usage.into()),
        };
        let raw = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        parse_meetings_text(&raw, path)?
    };

    let mut out_lines: Vec<String> = Vec::new();
    for meeting in &meetings {
        let records = export_meeting(meeting, &options)?;
        for rec in records {
            out_lines.push(serde_json::to_string(&rec).map_err(|e| e.to_string())?);
        }
    }

    if let Some(dest) = out_path {
        let dest_path = Path::new(&dest);
        if let Some(parent) = dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("{dest}: {e}"))?;
        }
        let file = std::fs::File::create(dest_path).map_err(|e| format!("{dest}: {e}"))?;
        let mut writer = BufWriter::new(file);
        for line in &out_lines {
            writeln!(writer, "{line}").map_err(|e| format!("{dest}: {e}"))?;
        }
        writer.flush().map_err(|e| format!("{dest}: {e}"))?;
    } else {
        let stdout = io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        for line in &out_lines {
            writeln!(writer, "{line}").map_err(|e| format!("stdout: {e}"))?;
        }
        writer.flush().map_err(|e| format!("stdout: {e}"))?;
    }
    Ok(())
}

/// Parses either a single JSON meeting object, a JSON array of meetings, or
/// newline-delimited JSONL of meeting objects.
fn parse_meetings_text(raw: &str, label: &str) -> Result<Vec<Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return match val {
            Value::Array(items) => Ok(items),
            Value::Object(_) => Ok(vec![val]),
            _ => Err(format!("{label}: expected JSON object, array, or JSONL")),
        };
    }
    let mut meetings = Vec::new();
    for (idx, line) in io::Cursor::new(raw.as_bytes()).lines().enumerate() {
        let line = line.map_err(|e| format!("{label}:{}: {e}", idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("{label}:{}: {e}", idx + 1))?;
        meetings.push(val);
    }
    Ok(meetings)
}
