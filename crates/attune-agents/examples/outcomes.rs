//! Writes a transcript file's outcomes and summary on the real built-in
//! language model, as after an import: the file is loaded as Load
//! Transcript… loads it (`attune_core::import`) into a temporary meetings
//! folder, and the synthesis thread writes its outcomes through
//! `llama-server` and the model. With `--live-map` the meeting is mapped
//! first, as an import with the Live Map on is. Prints how far a meeting
//! read in parts has got as it goes, then how much of the server's context
//! each request took (from the server's log), the outcomes with
//! the passage each one's first evidence opens, the summary, the suggested
//! title and anything missing. The meeting's temporary folder is removed
//! at the end.
//!
//! ```sh
//! ATTUNE_LLAMA_SERVER=/path/to/llama-server cargo run --locked --release \
//!     -p attune-agents --example outcomes -- meeting.json gemma4-26B [--live-map] [--minutes N] \
//!     [--format ID] [--then ID,ID]
//! ```
//!
//! `--minutes N` keeps the turns that start in the first N minutes.
//! `--format ID` writes the summary in a built-in format
//! (`attune_core::outcomes::SummaryFormat::id`: standard, brief, detailed,
//! decisions-and-actions); `--then` writes it again in each format named, as
//! choosing one in the Summary tab does (`Synthesis::summarize`), printing
//! each. Use
//! synthetic or public transcripts only (`bench/long-meetings`). The model
//! must be downloaded; the example never downloads it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use attune_agents::{BuiltInModel, ModelServer, ServerSettings, Synthesis};
use attune_core::clock;
use attune_core::config::Config;
use attune_core::date::Timestamp;
use attune_core::export::clock;
use attune_core::import::{self, Setup};
use attune_core::meeting::SavedMeeting;
use attune_core::meeting_types::MeetingType;
use attune_core::outcomes::{Brief, Progress, SectionBody, SummaryFormat};
use attune_core::store::{self, MeetingStore};
use attune_core::transcript::MeetingId;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage =
        "usage: outcomes TRANSCRIPT MODEL [--live-map] [--minutes N] [--format ID] [--then ID,ID]";
    let (file, model) = match args.as_slice() {
        [file, model, ..] => (PathBuf::from(file), model),
        _ => return Err(usage.into()),
    };
    let model = BuiltInModel::named(model).ok_or(usage)?;
    let live_map = args.iter().any(|a| a == "--live-map");
    let minutes: Option<f64> = args
        .iter()
        .position(|a| a == "--minutes")
        .and_then(|i| args.get(i + 1)?.parse().ok());
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
    };
    let format_named = |id: &str| {
        SummaryFormat::BUILT_IN
            .into_iter()
            .find(|f| f.id() == id)
            .ok_or(format!("{id:?} is not a summary format"))
    };
    let format = value("--format").map_or(Ok(SummaryFormat::Standard), |id| format_named(id))?;
    let then: Vec<SummaryFormat> = value("--then")
        .map(|ids| ids.split(',').map(format_named).collect())
        .transpose()?
        .unwrap_or_default();

    let mut transcript = import::read(&file)?;
    if let Some(minutes) = minutes {
        transcript
            .turns
            .retain(|turn| turn.start.as_secs_f64() < minutes * 60.0);
    }
    let folder = std::env::temp_dir().join(format!("attune-outcomes-{}", std::process::id()));
    let store = MeetingStore::new(folder.join("Meetings"));
    let id = MeetingId::new();
    let now = Timestamp::from_unix(1_762_610_592);
    store
        .import_transcript(id, &transcript, &Setup::default(), now)
        .map_err(|e| e.to_string())?;
    let meeting = SavedMeeting::open(&store.folder(id)).ok_or("the meeting was not saved")??;
    let passages = meeting.passages();

    let log = folder.join("llama-server.log");
    let settings =
        ServerSettings::from_config(&Config::from_env(), log.clone()).map_err(|e| e.to_string())?;
    let server = Arc::new(ModelServer::new(settings));
    let synthesis = Synthesis::spawn(Arc::clone(&server), model, store.clone(), clock::system())
        .map_err(|e| e.to_string())?;
    println!(
        "{}: {} passages, {} on {}{}",
        file.display(),
        passages.len(),
        clock(meeting.duration()),
        model.id(),
        if live_map { ", Live Map on" } else { "" }
    );
    let time = clock::system();
    let started = time.now();
    synthesis.mapped(
        id,
        Brief {
            meeting_type: MeetingType::from_id("general"),
            agenda: Vec::new(),
            open_loops: Vec::new(),
            swift_package: None,
            unmapped: live_map,
            kept: Vec::new(),
            prior_identities: Vec::new(),
            summary_format: format,
        },
    );
    synthesis.finalized(id);
    let mut shown = String::new();
    let (written, summary) = loop {
        time.sleep(Duration::from_millis(500));
        let saved = store::read_outcomes(&store.folder(id));
        let summary = saved.as_ref().and_then(|s| s.summary().cloned());
        match saved.map(|o| o.progress) {
            Some(Progress::Writing { parts_read, parts }) => {
                let line = format!("{parts_read} of {parts} parts read");
                if line != shown {
                    println!(
                        "{:>6.0} s  {line}",
                        time.now().duration_since(started).as_secs_f64()
                    );
                    shown = line;
                }
            }
            Some(Progress::Written(written)) => break (written, summary),
            Some(Progress::Failed { reason }) => {
                synthesis.stop();
                return Err(format!("the outcomes failed: {reason}"));
            }
            Some(Progress::Pending) | None => {}
        }
    };
    let elapsed = time.now().duration_since(started);
    // The summary again in each format asked for, the outcomes as they are.
    let mut again = Vec::new();
    for format in then {
        let meeting =
            SavedMeeting::open(&store.folder(id)).ok_or("the meeting was not saved")??;
        let asked = time.now();
        synthesis.summarize(&meeting, format.clone());
        let (written, summary) = loop {
            time.sleep(Duration::from_millis(500));
            if let Some(saved) = store::read_outcomes(&store.folder(id))
                && saved.summary_writing().is_none()
            {
                let current = saved.summary().cloned();
                // Saved, and written in this format or failed.
                if let Progress::Written(written) = saved.progress
                    && (current.as_ref().map(|s| &s.format) == Some(&format)
                        || written.summary_failed.is_some())
                {
                    break (written, current);
                }
            }
        };
        again.push((format, time.now().duration_since(asked), written, summary));
    }
    synthesis.stop();
    server.shutdown();

    // llama-server says how much of its context each request took, the
    // prompt and the reply, as it lets the request go.
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let used: Vec<u64> = text
        .lines()
        .filter_map(|l| l.split("stop processing: n_tokens = ").nth(1))
        .filter_map(|rest| rest.split(',').next()?.trim().parse().ok())
        .collect();
    println!(
        "\n{} requests answered in {:.0} s; the context each took (prompt and reply, tokens), largest {}:",
        used.len(),
        elapsed.as_secs_f64(),
        used.iter().max().copied().unwrap_or(0)
    );
    let shown: Vec<String> = used.iter().map(u64::to_string).collect();
    println!("  {}", shown.join(" "));
    if live_map {
        let topics = store::read_topics(&store.folder(id));
        println!("{} topics mapped", topics.len());
    }
    println!("\nOUTCOMES ({})", written.outcomes.len());
    for o in &written.outcomes {
        let opens = o
            .evidence
            .first()
            .and_then(|t| passages.iter().find(|p| p.start == *t))
            .map(|p| p.text().chars().take(90).collect::<String>())
            .unwrap_or_default();
        let times: Vec<String> = o.evidence.iter().map(|t| clock(*t)).collect();
        println!(
            "- [{}] {}{} @ {}\n    opens: {opens}",
            o.kind.label(),
            o.title,
            o.owner
                .as_ref()
                .map(|w| format!(" (owner {w})"))
                .unwrap_or_default(),
            times.join(", ")
        );
    }
    println!(
        "\nSUMMARY ({})",
        summary
            .as_ref()
            .map(|s| s.format.clone())
            .unwrap_or_default()
            .name()
    );
    print_summary(summary.as_ref());
    println!("TITLE: {:?}", written.title);
    println!("MISSING: {:?}", written.missing);
    for (format, took, written, summary) in again {
        println!(
            "\nSUMMARY AGAIN AS {} ({:.0} s, {} outcomes unchanged: {})",
            format.name(),
            took.as_secs_f64(),
            written.outcomes.len(),
            written.summary_failed.as_deref().unwrap_or("written")
        );
        print_summary(summary.as_ref());
    }
    std::fs::remove_dir_all(&folder).ok();
    Ok(())
}

fn print_summary(summary: Option<&attune_core::outcomes::SummaryVersion>) {
    for section in summary.map_or(&[][..], |s| &s.sections[..]) {
        match &section.body {
            SectionBody::Written(text) => println!("## {}\n{text}\n", section.title),
            SectionBody::Outcomes(kind) => {
                println!("## {} <the {} outcomes>\n", section.title, kind.label())
            }
        }
    }
}
