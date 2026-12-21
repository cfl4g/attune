//! `attune`: the core without a window.
//!
//!   attune list                       the saved meetings, newest first: Attune
//!                                     meetings and the Swift Attune's (read only)
//!   attune show MEETING               one meeting's details and transcript
//!   attune export MEETING --format txt|md|json
//!                                     one meeting's transcript, to standard output
//!   attune export-audio MEETING FILE  one meeting's recording, its tracks mixed
//!                                     into one: M4A (AAC, macOS) or 16-bit WAV,
//!                                     as FILE's extension says
//!   attune transcribe WAV [--language en|da]
//!                                     the final pass on a 16 kHz WAV: Parakeet v3
//!                                     for English (the default), Whisper
//!                                     large-v3 turbo for Danish
//!   attune replay EVENTS.jsonl        play a recorded engine event file through a
//!                                     session and print the saved transcript
//!   attune synth PASSAGES             print a synthetic meeting as an event file
//!
//! MEETING is a meeting's ID or the first six or more characters of it, as
//! `attune list` shows. The meetings folder is `ATTUNE_MEETINGS_DIR`, else
//! `~/Documents/Attune/Meetings`; the Swift Attune's is
//! `ATTUNE_SWIFT_MEETINGS_DIR`, else `~/Documents/Attune/Sessions`.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use attune_core::audio_export::{self, AudioFormat};
use attune_core::config::Config;
use attune_core::engine::{AudioKind, EngineEvent, parse_events};
use attune_core::export::{self, Format};
use attune_core::fake::synthetic_meeting;
use attune_core::language::Language;
use attune_core::ledger::TranscriptLedger;
use attune_core::library::{Catalog, LibrarySnapshot, Roots};
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::session::{Input, Session};

const USAGE: &str = "usage: attune list
       attune show MEETING
       attune export MEETING --format txt|md|json
       attune export-audio MEETING FILE.m4a|FILE.wav
       attune transcribe WAV [--language en|da]
       attune replay EVENTS.jsonl
       attune synth PASSAGES";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = Config::from_env();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] => list(&config),
        ["show", meeting] => show(&config, meeting),
        ["export", meeting, "--format", format] | ["export", "--format", format, meeting] => {
            export_meeting(&config, meeting, format)
        }
        ["export-audio", meeting, file] => export_audio(&config, meeting, Path::new(file)),
        ["transcribe", wav] => transcribe(&config, Path::new(wav), Language::English),
        ["transcribe", wav, "--language", code] | ["transcribe", "--language", code, wav] => {
            language(code).and_then(|language| transcribe(&config, Path::new(wav), language))
        }
        ["replay", path] => replay(path),
        ["synth", count] => synth(count),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(text) => {
            let mut out = std::io::stdout().lock();
            // A closed pipe (`attune list | head`) is not an error worth a message.
            out.write_all(text.as_bytes()).ok();
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("attune: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Both meetings folders, read once.
fn library(config: &Config) -> Result<LibrarySnapshot, String> {
    let meetings = config
        .meetings_folder()
        .ok_or("no meetings folder: set ATTUNE_MEETINGS_DIR")?;
    let snapshot = Catalog::new(Roots {
        meetings,
        swift: config.swift_meetings_folder(),
    })
    .scan();
    for skipped in snapshot.skipped.iter() {
        eprintln!(
            "attune: skipped {}: {}",
            skipped.folder.display(),
            skipped.reason
        );
    }
    Ok(snapshot)
}

fn list(config: &Config) -> Result<String, String> {
    let snapshot = library(config)?;
    if snapshot.meetings.is_empty() {
        return Ok("No meetings.\n".into());
    }
    let mut out = format!("{} meetings, newest first:\n", snapshot.meetings.len());
    for meeting in snapshot.meetings.iter() {
        let id = meeting.id.0.to_string();
        let origin = match meeting.origin {
            Origin::Attune => "",
            Origin::Swift => " (Swift Attune)",
        };
        out.push_str(&format!(
            "{} · {} · {} · {} · {}{origin}\n",
            &id[..8],
            meeting.created_at.short(),
            export::clock(meeting.duration),
            meeting.status.label(),
            meeting.display_title(),
        ));
    }
    Ok(out)
}

/// The meeting `text` names, read in full.
fn open(config: &Config, text: &str) -> Result<SavedMeeting, String> {
    let snapshot = library(config)?;
    let summary = snapshot.find(text)?;
    SavedMeeting::open(&summary.folder)
        .ok_or_else(|| format!("{} is no longer a meeting", summary.folder.display()))?
}

fn show(config: &Config, text: &str) -> Result<String, String> {
    let meeting = open(config, text)?;
    let mut out = format!(
        "{}\n{} · {} · {}",
        meeting.display_title(),
        meeting.created_at.short(),
        export::clock(meeting.duration()),
        meeting.status.label(),
    );
    if meeting.origin == Origin::Swift {
        out.push_str(" · saved by the Swift Attune");
    }
    out.push_str(&format!("\n{}\n", meeting.id.0));
    if let Status::Failed(reason) = &meeting.status {
        out.push_str(&format!("The final pass failed: {reason}\n"));
    }
    out.push('\n');
    let passages = meeting.passages();
    if passages.is_empty() {
        out.push_str("No transcript.\n");
    }
    for passage in passages {
        out.push_str(&format!(
            "[{}] {}: {}\n",
            export::clock(passage.start),
            meeting.speaker_name(passage.speaker),
            passage.text()
        ));
    }
    Ok(out)
}

fn export_meeting(config: &Config, text: &str, format: &str) -> Result<String, String> {
    let format: Format = format.parse()?;
    let meeting = open(config, text)?;
    Ok(export::export(&meeting, format))
}

/// The meeting's recording to `file`, as Export Audio… writes it. A
/// meeting still recording is refused: its file is still being written.
fn export_audio(config: &Config, text: &str, file: &Path) -> Result<String, String> {
    AudioFormat::of(file)?;
    let meeting = open(config, text)?;
    if meeting.status == Status::Recording {
        return Err(format!(
            "{} is recording; export its audio once it stops",
            meeting.display_title()
        ));
    }
    let recording = meeting
        .recording
        .as_deref()
        .ok_or_else(|| format!("{} has no recording", meeting.display_title()))?;
    audio_export::export_audio(recording, file, &AtomicBool::new(false), &mut |_| {})
        .map_err(|error| error.to_string())?;
    Ok(String::new())
}

/// A `--language` value: `en` or `da`.
fn language(code: &str) -> Result<Language, String> {
    Language::from_code(code).ok_or_else(|| format!("unsupported language {code:?}; use en or da"))
}

/// The final pass on a file in `language`, through the same ledger rules as
/// a meeting: one line per passage, without speakers.
fn transcribe(config: &Config, wav: &Path, language: Language) -> Result<String, String> {
    let samples = attune_asr::read_wav(wav).map_err(|error| error.0)?;
    let models =
        attune_asr::catalog::models_dir(config.models_dir.as_deref()).map_err(|error| error.0)?;
    let words = attune_asr::FinalPass::new(models, true)
        .transcribe_samples(
            &samples,
            language,
            attune_asr::SpeechModel::automatic_final(language),
            &Default::default(),
        )
        .map_err(|error| error.0)?;
    let mut ledger = TranscriptLedger::new();
    ledger.promote(&words);
    Ok(ledger
        .passages()
        .iter()
        .map(|passage| format!("[{}] {}\n", export::clock(passage.start), passage.text()))
        .collect())
}

fn replay(path: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    let events = parse_events(&text).map_err(|error| format!("{path}: {error}"))?;
    Ok(transcript(events.into_iter().map(|e| e.event)))
}

/// The saved transcript a session makes of `events`: one line per passage.
fn transcript(events: impl IntoIterator<Item = EngineEvent>) -> String {
    let mut session = Session::recording();
    for event in events {
        drop(session.handle(Input::Engine(AudioKind::Microphone, event)));
    }
    session.finish();
    let mut out = String::new();
    for passage in session.snapshot().passages.iter() {
        let speaker = passage
            .speaker
            .map_or("Unknown speaker".to_string(), |s| s.to_string());
        out.push_str(&format!(
            "[{}] {speaker}: {}\n",
            passage.start,
            passage.text()
        ));
    }
    out
}

fn synth(count: &str) -> Result<String, String> {
    let count: usize = count
        .parse()
        .map_err(|_| format!("{count} is not a passage count"))?;
    let mut out = String::new();
    for event in synthetic_meeting(count) {
        let line = serde_json::to_string(&event).map_err(|error| error.to_string())?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_transcript_of_a_correction_shows_the_corrected_word() {
        let events = parse_events(
            r#"{"at": 1.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 0.0, "end": 2.0}]}}}
{"at": 1.0, "speech": {"final": [{"text": "ALPHA", "start": 0.5, "end": 0.9}]}}
{"at": 1.5, "speech": {"final": [{"text": "BRAVO", "start": 0.5, "end": 0.9}]}}"#,
        )
        .unwrap();
        assert_eq!(
            transcript(events.into_iter().map(|e| e.event)),
            "[0:00] Speaker 1: BRAVO\n"
        );
    }

    #[test]
    fn cli_synth_output_replays_to_the_same_passage_count() {
        let events = parse_events(&synth("12").unwrap()).unwrap();
        assert_eq!(
            transcript(events.into_iter().map(|e| e.event))
                .lines()
                .count(),
            12
        );
    }
}
