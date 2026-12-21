//! `attune-quality`: the quality check's two steps from the command line.
//!
//! ```text
//! attune-quality listen <meeting> --capture mixed|tracks --out <dir> [--speakers model:policy] [--pace real-time|burst]
//!     Plays the meeting once at real-time pace through capture and speech
//!     (or, --pace burst, feeds its files to the engines as fast as they
//!     answer: no packet missed, delays in audio time)
//!     and, with --speakers, attune-diar's live diarizer: on a mixed
//!     stream, over it; on a call's two tracks, the app's speaker worker
//!     (`attune_core::session::SpeakerWorker`: "You" on the microphone,
//!     the diarizer on the other side, from the start).
//!     Writes <dir>/speech-<track>.jsonl (the recognizer's decisions) and
//!     <dir>/speakers-<track>.jsonl (the speaker decisions about the
//!     track), and prints one JSON line of statistics.
//!
//! attune-quality score <meeting> --track <name>=<speech>[,<speakers>] ... [--echo]
//!     Replays recorded decisions through the session's transcript and
//!     prints the scores as one JSON line. <speakers> is a recorded speaker
//!     event file, or `one` for "You" on that track. With --echo and tracks
//!     named microphone and system, both tracks' levels (the meeting's
//!     microphone.wav and system.wav) reach the echo check as in the app.
//! ```

use std::error::Error;
use std::path::{Path, PathBuf};

use attune_asr::{EngineSettings, catalog};
use attune_core::clock;
use attune_core::config::Config;
use attune_core::engine::{TimedEvent, parse_events};
use attune_quality::listen::{self, Capture, Pace, Speakers};
use attune_quality::reference::Reference;
use attune_quality::score::{self, CallAudio, Track};

fn main() {
    if let Err(error) = run(std::env::args().skip(1).collect()) {
        eprintln!("attune-quality: {error}");
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let (meeting, options) = rest.split_first().ok_or(USAGE)?;
    let meeting = PathBuf::from(meeting);
    match command.as_str() {
        "listen" => {
            let capture = option(options, "--capture")
                .and_then(|name| Capture::parse(&name))
                .ok_or("--capture mixed|tracks")?;
            let out = PathBuf::from(option(options, "--out").ok_or("--out <dir>")?);
            std::fs::create_dir_all(&out)?;
            let config = Config::from_env();
            let models = catalog::models_dir(config.models_dir.as_deref())?;
            let settings = EngineSettings::new(models);
            let speakers = match option(options, "--speakers") {
                Some(spec) => Some(Speakers::parse(&spec).ok_or(format!(
                    "--speakers model:policy, from {:?} and {:?}",
                    attune_diar::MODELS,
                    attune_diar::POLICIES
                ))?),
                None => None,
            };
            let pace = match option(options, "--pace").as_deref() {
                None | Some("real-time") => Pace::RealTime,
                Some("burst") => Pace::Burst,
                Some(other) => return Err(format!("--pace real-time|burst, not {other}").into()),
            };
            let heard = listen::listen(
                &meeting,
                capture,
                pace,
                settings,
                speakers.as_ref(),
                clock::system(),
            )?;
            let mut stats = serde_json::Map::new();
            for track in heard {
                let lines: Vec<String> = track
                    .events
                    .iter()
                    .map(serde_json::to_string)
                    .collect::<Result<_, _>>()?;
                std::fs::write(
                    out.join(format!("speech-{}.jsonl", track.name)),
                    lines.join("\n") + "\n",
                )?;
                if let Some(speakers) = &track.speakers {
                    let lines: Vec<String> = speakers
                        .iter()
                        .map(serde_json::to_string)
                        .collect::<Result<_, _>>()?;
                    std::fs::write(
                        out.join(format!("speakers-{}.jsonl", track.name)),
                        lines.join("\n") + "\n",
                    )?;
                }
                stats.insert(track.name, serde_json::to_value(track.stats)?);
            }
            println!("{}", serde_json::Value::Object(stats));
        }
        "score" => {
            let reference = Reference::read(&meeting.join("reference.tsv"))?;
            let mut tracks = Vec::new();
            for spec in values(options, "--track") {
                let (name, files) = spec
                    .split_once('=')
                    .ok_or("--track <name>=<speech>[,<speakers>]")?;
                let (speech, speakers) = match files.split_once(',') {
                    Some((speech, speakers)) => (speech, Some(speakers)),
                    None => (files, None),
                };
                let mut events = read_events(Path::new(speech))?;
                match speakers {
                    Some("one") => events.extend(score::one_speaker()),
                    Some(path) => events.extend(read_events(Path::new(path))?),
                    None => {}
                }
                tracks.push(Track {
                    name: name.to_string(),
                    events,
                });
            }
            if tracks.is_empty() {
                return Err(USAGE.into());
            }
            let call = if options.iter().any(|o| o == "--echo") {
                Some(CallAudio {
                    microphone: listen::read_wav(&meeting.join("microphone.wav"))?,
                    system: listen::read_wav(&meeting.join("system.wav"))?,
                })
            } else {
                None
            };
            let scored = score::score(&reference, &tracks, call.as_ref());
            println!("{}", serde_json::to_string(&scored)?);
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

const USAGE: &str = "usage: attune-quality listen <meeting> --capture mixed|tracks --out <dir> [--speakers model:policy] [--pace real-time|burst]\n       attune-quality score <meeting> --track <name>=<speech>[,<speakers>] ... [--echo]";

fn option(options: &[String], name: &str) -> Option<String> {
    values(options, name).into_iter().next()
}

fn values(options: &[String], name: &str) -> Vec<String> {
    options
        .windows(2)
        .filter(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .collect()
}

fn read_events(path: &Path) -> Result<Vec<TimedEvent>, Box<dyn Error>> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    Ok(parse_events(&text).map_err(|e| format!("{}: {e}", path.display()))?)
}
