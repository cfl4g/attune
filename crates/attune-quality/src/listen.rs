//! The live pass: a meeting's audio through the real speech engine (and a
//! live diarizer), each decision recorded with the stream time it was made
//! at. The recorded files are the event files the replay tests read
//! (`attune_core::engine::TimedEvent`). Two paces:
//!
//! - [`Pace::RealTime`]: played through the real capture (fixtures in place
//!   of the devices: supervisor, resampler, timeline) as a meeting would be.
//!   Delays and missed packets are what this machine gives. The full run.
//! - [`Pace::Burst`]: the files fed straight to the engines in 10 ms
//!   packets, in order, each waiting for the engines to answer, as fast as
//!   they do. No packet is missed and each decision is stamped with the
//!   audio time it was made at, so the words, labels and their delays in
//!   audio time come out the same on any machine. The gate in `scripts/check`.
//!
//! Two ways to capture a call:
//!
//! - [`Capture::Mixed`]: microphone and system audio summed into one stream,
//!   one recognizer: what the app's session takes until it runs a
//!   recognizer per track (`attune_audio::Capture::mixed`).
//! - [`Capture::Tracks`]: what the app does. One capture keeps the tracks
//!   apart, as Hex keeps a meeting's two (`src/meeting/capture.rs`), and
//!   each track has its own recognizer: the speech engine runs one live
//!   stream at a time, so each gets its own engine and model.
//!
//! As the session's workers do (`attune-speech`, `attune-system-speech`,
//! `attune-speaker`), a thread per engine takes packets from its own bounded
//! queue in order and feeds the engine; the engines are prepared before
//! capture starts. With a [`Speakers`] choice, `attune-diar`'s live diarizer
//! with that backend and label policy hears the mixed stream, or, on two
//! tracks, runs inside the app's speaker worker
//! ([`attune_core::session::SpeakerWorker`]: on a call "You" on the
//! microphone and the diarizer on the system audio, from the start). Its
//! decisions are recorded per track they are about.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use attune_asr::{EngineSettings, LiveModel, SpeechEngine};
use attune_audio::fixture::Fixture;
use attune_audio::{Capture as Source, Input};
use attune_core::clock::Clock;
use attune_core::engine::{
    AudioKind, AudioPacket, AudioSource, Diarizer, EngineError, EngineEvent, PacketSink,
    SpeechRecognizer, TimedEvent,
};
use attune_core::language::Language;
use attune_core::session::{Input as SessionInput, SpeakerWorker, WORKER_QUEUE};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_diar::{LiveDiarizer, SpeakerEngine, UNLOAD_AFTER, model_named, policy_named};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    RealTime,
    Burst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Mixed,
    Tracks,
}

impl Capture {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "mixed" => Some(Capture::Mixed),
            "tracks" => Some(Capture::Tracks),
            _ => None,
        }
    }
}

/// One track's live pass.
/// A live speaker engine for each track: an `attune-diar` backend and label
/// policy by name (`attune_diar::MODELS`, `POLICIES`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Speakers {
    pub model: String,
    pub policy: String,
}

impl Speakers {
    /// `model:policy`, as the command line gives it.
    pub fn parse(spec: &str) -> Option<Self> {
        let (model, policy) = spec.split_once(':')?;
        model_named(model)?;
        policy_named(policy)?;
        Some(Speakers {
            model: model.into(),
            policy: policy.into(),
        })
    }

    fn diarizer(&self) -> Result<LiveDiarizer, EngineError> {
        let unknown = || EngineError(format!("no speaker backend {}:{}", self.model, self.policy));
        let model = model_named(&self.model).ok_or_else(unknown)?;
        let policy = policy_named(&self.policy).ok_or_else(unknown)?;
        Ok(LiveDiarizer::new(
            SpeakerEngine::spawn(model, UNLOAD_AFTER)?,
            policy,
        ))
    }
}

/// One track's live pass.
#[derive(Debug)]
pub struct Heard {
    /// "mixed", "microphone" or "system".
    pub name: String,
    /// The recognizer's decisions.
    pub events: Vec<TimedEvent>,
    /// The live diarizer's decisions, when one ran.
    pub speakers: Option<Vec<TimedEvent>>,
    pub stats: Stats,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    /// Loading and warming this track's engines before capture.
    pub prepare_ms: f64,
    /// Wall time inside the recognizer's `feed` and `flush`.
    pub inference_ms: f64,
    /// Wall time inside the diarizer's `feed` and `flush`.
    pub speaker_ms: Option<f64>,
    /// Packets a worker's queue was full for (it fell behind).
    pub missed_packets: u64,
    /// At real-time pace, the recognizer's longest lag: how long after a
    /// packet's last sample was due its recognizer was done with it.
    pub max_lag_ms: Option<f64>,
    /// The same for the speaker engine, when one ran.
    pub speaker_max_lag_ms: Option<f64>,
    pub audio_s: f64,
}

/// A decision about one track's audio.
type Decided = Vec<(AudioKind, EngineEvent)>;

/// What a worker thread feeds.
trait Engine: Send {
    fn feed(&mut self, packet: &AudioPacket) -> Result<Decided, EngineError>;
    fn flush(&mut self) -> Result<Decided, EngineError>;
}

/// A recognizer of one track: the packets of the others pass it by.
struct Speech<R> {
    recognizer: R,
    track: AudioKind,
}

impl<R: SpeechRecognizer> Speech<R> {
    fn tag(&self, events: Vec<attune_core::engine::SpeechEvent>) -> Decided {
        events
            .into_iter()
            .map(|e| (self.track, EngineEvent::Speech(e)))
            .collect()
    }
}

impl<R: SpeechRecognizer> Engine for Speech<R> {
    fn feed(&mut self, packet: &AudioPacket) -> Result<Decided, EngineError> {
        if (packet.kind == AudioKind::System) != (self.track == AudioKind::System) {
            return Ok(Vec::new());
        }
        let events = self.recognizer.feed(packet)?;
        Ok(self.tag(events))
    }
    fn flush(&mut self) -> Result<Decided, EngineError> {
        let events = self.recognizer.flush()?;
        Ok(self.tag(events))
    }
}

/// A diarizer over the one mixed stream.
struct Mixed<D>(D);

impl<D: Diarizer> Engine for Mixed<D> {
    fn feed(&mut self, packet: &AudioPacket) -> Result<Decided, EngineError> {
        Ok(tag_speakers(self.0.feed(packet)?))
    }
    fn flush(&mut self) -> Result<Decided, EngineError> {
        Ok(tag_speakers(self.0.flush()?))
    }
}

fn tag_speakers(events: Vec<attune_core::engine::SpeakerEvent>) -> Decided {
    events
        .into_iter()
        .map(|e| (AudioKind::Microphone, EngineEvent::Speaker(e)))
        .collect()
}

/// The app's speaker worker over both tracks; the levels it measures are
/// the scorer's to take from the audio again.
struct Routed(SpeakerWorker);

fn decisions(inputs: Vec<SessionInput>) -> Decided {
    inputs
        .into_iter()
        .filter_map(|input| match input {
            SessionInput::Engine(track, event) => Some((track, event)),
            _ => None,
        })
        .collect()
}

impl Engine for Routed {
    fn feed(&mut self, packet: &AudioPacket) -> Result<Decided, EngineError> {
        Ok(decisions(self.0.feed(packet)?))
    }
    fn flush(&mut self) -> Result<Decided, EngineError> {
        Ok(decisions(self.0.flush()?))
    }
}

/// A live diarizer that waits for every answer after each packet, so a
/// burst pass's labels do not depend on the machine's speed.
struct Settled(LiveDiarizer);

impl Diarizer for Settled {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.0.prepare()
    }
    fn feed(
        &mut self,
        packet: &AudioPacket,
    ) -> Result<Vec<attune_core::engine::SpeakerEvent>, EngineError> {
        let mut events = self.0.feed(packet)?;
        events.extend(self.0.settle()?);
        Ok(events)
    }
    fn flush(&mut self) -> Result<Vec<attune_core::engine::SpeakerEvent>, EngineError> {
        self.0.flush()
    }
}

/// The speaker engine for `capture`: over the mixed stream, or the app's
/// speaker worker over two tracks.
fn speaker_engine(
    capture: Capture,
    call: bool,
    diarizer: impl Diarizer + 'static,
) -> Box<dyn Engine> {
    match (capture, call) {
        (Capture::Mixed, _) => Box::new(Mixed(diarizer)),
        (Capture::Tracks, true) => Box::new(Routed(SpeakerWorker::call(Box::new(diarizer)))),
        (Capture::Tracks, false) => Box::new(Routed(SpeakerWorker::room(Box::new(diarizer)))),
    }
}

/// The recognizers' tracks: their names, and the packets each hears.
fn tracks(capture: Capture, call: bool) -> Vec<(String, AudioKind)> {
    match (capture, call) {
        (Capture::Mixed, _) => vec![("mixed".into(), AudioKind::Mixed)],
        (Capture::Tracks, true) => vec![
            ("microphone".into(), AudioKind::Microphone),
            ("system".into(), AudioKind::System),
        ],
        (Capture::Tracks, false) => vec![("microphone".into(), AudioKind::Microphone)],
    }
}

/// The speaker decisions about the track a recognizer hears.
fn about(track: AudioKind, speakers: &[(AudioKind, TimedEvent)]) -> Vec<TimedEvent> {
    let wanted = if track == AudioKind::System {
        AudioKind::System
    } else {
        AudioKind::Microphone
    };
    speakers
        .iter()
        .filter(|(kind, _)| *kind == wanted)
        .map(|(_, event)| event.clone())
        .collect()
}

/// What one worker did over a real-time pass.
struct Worked {
    events: Vec<(AudioKind, TimedEvent)>,
    /// Wall time inside the engine's `feed` and `flush`.
    busy: Duration,
    /// The longest time from a packet's last sample being due to the engine
    /// being done with it.
    lag: Duration,
}

type Worker = thread::JoinHandle<Result<Worked, EngineError>>;

/// Plays the meeting in `folder` (`microphone.wav`, and `system.wav` for a
/// call) once through capture and speech, as `capture` says, with speech
/// engines made from `settings` and, with `speakers`, a live diarizer.
pub fn listen(
    folder: &Path,
    capture: Capture,
    pace: Pace,
    settings: EngineSettings,
    speakers: Option<&Speakers>,
    clock: Arc<dyn Clock>,
) -> Result<Vec<Heard>, EngineError> {
    if pace == Pace::Burst {
        return burst(folder, capture, settings, speakers, clock);
    }
    let microphone = Fixture::open(&folder.join("microphone.wav"), clock.clone())?;
    let system_path = folder.join("system.wav");
    let system = system_path
        .exists()
        .then(|| Fixture::open(&system_path, clock.clone()))
        .transpose()?
        .map(|fixture| fixture.as_input(AudioKind::System));
    // Every file of a meeting has the same length; the fixture loops, so
    // the pass stops when its first round ends.
    let duration = wav_length(&folder.join("microphone.wav"))?;
    let call = system.is_some();
    let tracks = tracks(capture, call);
    let mut inputs: Vec<Box<dyn Input>> = vec![Box::new(microphone)];
    inputs.extend(system.map(|system| Box::new(system) as Box<dyn Input>));

    // Engines first, prepared, as the session prepares before capture.
    let began = clock.now();
    let mut recognizers = Vec::new();
    for (name, track) in &tracks {
        let speech = SpeechEngine::spawn(settings.clone(), clock.clone())?;
        // The test meetings are English.
        let mut recognizer =
            speech.recognizer(LiveModel::for_language(Language::English), Terms::default());
        recognizer.prepare()?;
        recognizers.push((name.clone(), *track, speech, recognizer));
    }
    let speaker = match speakers {
        Some(speakers) => {
            let mut diarizer = speakers.diarizer()?;
            diarizer.prepare()?;
            Some(speaker_engine(capture, call, diarizer))
        }
        None => None,
    };
    let prepare = clock.now() - began;

    // Every queue gets every packet, as the session's do.
    let queue = WORKER_QUEUE * inputs.len();
    let mut queues = Vec::new();
    let mut running = Vec::new();
    for (name, track, speech, recognizer) in recognizers {
        let (sender, packets) = sync_channel(queue);
        queues.push(sender);
        let worker = work(
            &name,
            Box::new(Speech { recognizer, track }),
            packets,
            duration,
            &clock,
        )?;
        running.push((name, track, speech, worker));
    }
    let speaker_worker = match speaker {
        Some(engine) => {
            let (sender, packets) = sync_channel(queue);
            queues.push(sender);
            Some(work("speaker", engine, packets, duration, &clock)?)
        }
        None => None,
    };
    let mut source = Source::new(inputs, clock.clone());
    if capture == Capture::Mixed {
        // One stream, the tracks summed.
        source = source.mixed();
    }
    let sink = PacketSink::new(queues);
    source.start(sink.clone())?;

    let join = |worker: Worker| {
        worker
            .join()
            .map_err(|_| EngineError("a worker panicked".into()))?
    };
    let mut speech_heard = Vec::new();
    for (name, track, speech, worker) in running {
        speech_heard.push((name, track, join(worker)?, speech));
    }
    let speaker_heard = speaker_worker.map(join).transpose()?;
    source.stop();
    let mut heard = Vec::new();
    for (index, (name, track, worked, speech)) in speech_heard.into_iter().enumerate() {
        drop(speech);
        // One speaker engine for the meeting: counted once.
        let speaker = speaker_heard.as_ref().filter(|_| index == 0);
        heard.push(Heard {
            name,
            events: worked.events.into_iter().map(|(_, event)| event).collect(),
            speakers: speaker_heard
                .as_ref()
                .map(|worked| about(track, &worked.events)),
            stats: Stats {
                prepare_ms: millis(prepare),
                inference_ms: millis(worked.busy),
                speaker_ms: speaker.map(|worked| millis(worked.busy)),
                missed_packets: sink.missed(),
                max_lag_ms: Some(millis(worked.lag)),
                speaker_max_lag_ms: speaker.map(|worked| millis(worked.lag)),
                audio_s: duration.as_secs_f64(),
            },
        });
    }
    Ok(heard)
}

fn work(
    name: &str,
    engine: Box<dyn Engine>,
    packets: Receiver<AudioPacket>,
    duration: StreamTime,
    clock: &Arc<dyn Clock>,
) -> Result<Worker, EngineError> {
    let clock = clock.clone();
    thread::Builder::new()
        .name(format!("attune-quality-{name}"))
        .spawn(move || hear(engine, packets, duration, &*clock))
        .map_err(|e| EngineError(format!("could not start a worker: {e}")))
}

/// One worker: feeds every packet until the meeting's audio has played
/// once, lets go of its queue, then flushes. Each decision is stamped with
/// the stream time it was made: the wall time since the stream's zero,
/// found from the first packet (delivered when its last sample is due).
fn hear(
    mut engine: Box<dyn Engine>,
    packets: Receiver<AudioPacket>,
    duration: StreamTime,
    clock: &dyn Clock,
) -> Result<Worked, EngineError> {
    let mut zero: Option<Instant> = None;
    let mut events = Vec::new();
    let mut busy = Duration::ZERO;
    let mut lag = Duration::ZERO;
    let stamp =
        |zero: Instant, now: Instant| StreamTime::ZERO + now.saturating_duration_since(zero);
    let mut ended = false;
    loop {
        let packet = match packets.recv_timeout(Duration::from_secs(5)) {
            Ok(packet) => packet,
            Err(RecvTimeoutError::Timeout) => {
                return Err(EngineError("capture stopped sending audio".into()));
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // The last window's other tracks follow its first.
        if ended && packet.start >= duration {
            break;
        }
        let arrived = clock.now();
        let zero = *zero.get_or_insert_with(|| arrived - packet.end().since(StreamTime::ZERO));
        let before = clock.now();
        let decided = engine.feed(&packet)?;
        let after = clock.now();
        busy += after - before;
        let at = stamp(zero, after);
        lag = lag.max(at.since(packet.end()));
        events.extend(
            decided
                .into_iter()
                .map(|(track, event)| (track, TimedEvent { at, event })),
        );
        ended |= packet.end() >= duration;
        if ended && packet.kind != AudioKind::Microphone {
            break;
        }
    }
    // The rest of the stream is not this pass's: capture misses nothing for
    // a queue nobody reads.
    drop(packets);
    let before = clock.now();
    let decided = engine.flush()?;
    let after = clock.now();
    busy += after - before;
    if let Some(zero) = zero {
        let at = stamp(zero, after);
        events.extend(
            decided
                .into_iter()
                .map(|(track, event)| (track, TimedEvent { at, event })),
        );
    }
    Ok(Worked { events, busy, lag })
}

/// One engine's decisions over a burst pass, its busy time and where the
/// audio ended.
type Pass = (Vec<(AudioKind, TimedEvent)>, Duration, StreamTime);

/// The burst pass: the meeting's files in 10 ms packets, a window's tracks
/// one after another as capture sends them, through each recognizer one
/// after another on one speech engine, then (settled after every packet, as
/// the speaker bench runs it) the speaker engine. A mixed track is the sum
/// of the inputs, as `Capture::mixed` makes it.
fn burst(
    folder: &Path,
    capture: Capture,
    settings: EngineSettings,
    speakers: Option<&Speakers>,
    clock: Arc<dyn Clock>,
) -> Result<Vec<Heard>, EngineError> {
    let microphone = read_wav(&folder.join("microphone.wav"))?;
    let system_path = folder.join("system.wav");
    let system = system_path
        .exists()
        .then(|| read_wav(&system_path))
        .transpose()?;
    let call = system.is_some();
    let tracks = tracks(capture, call);
    let audio: Vec<(AudioKind, Vec<f32>)> = match (capture, system) {
        (Capture::Mixed, Some(system)) => {
            let length = microphone.len().max(system.len());
            let sample = |track: &[f32], i: usize| track.get(i).copied().unwrap_or(0.0);
            let mixed = (0..length)
                .map(|i| sample(&microphone, i) + sample(&system, i))
                .collect();
            vec![(AudioKind::Mixed, mixed)]
        }
        (Capture::Mixed, None) => vec![(AudioKind::Microphone, microphone)],
        (Capture::Tracks, Some(system)) => vec![
            (AudioKind::Microphone, microphone),
            (AudioKind::System, system),
        ],
        (Capture::Tracks, None) => vec![(AudioKind::Microphone, microphone)],
    };
    const PACKET: usize = (SAMPLE_RATE / 100) as usize;
    let windows = audio
        .iter()
        .map(|(_, samples)| samples.len().div_ceil(PACKET))
        .max()
        .unwrap_or(0);
    let packets = (0..windows).flat_map(|window| {
        audio.iter().map(move |(kind, samples)| {
            let from = (window * PACKET).min(samples.len());
            let to = (from + PACKET).min(samples.len());
            AudioPacket {
                kind: *kind,
                start: StreamTime::ZERO.after_samples(window * PACKET, SAMPLE_RATE),
                sample_rate: SAMPLE_RATE,
                samples: Arc::from(&samples[from..to]),
            }
        })
    });
    // Every decision in audio time: when its packet ends.
    let run = |engine: &mut dyn Engine| -> Result<Pass, EngineError> {
        let (mut events, mut busy, mut at) = (Vec::new(), Duration::ZERO, StreamTime::ZERO);
        for packet in packets.clone() {
            if packet.samples.is_empty() {
                continue;
            }
            at = at.max(packet.end());
            let before = clock.now();
            let decided = engine.feed(&packet)?;
            busy += clock.now() - before;
            events.extend(
                decided
                    .into_iter()
                    .map(|(track, event)| (track, TimedEvent { at, event })),
            );
        }
        let before = clock.now();
        let decided = engine.flush()?;
        busy += clock.now() - before;
        events.extend(
            decided
                .into_iter()
                .map(|(track, event)| (track, TimedEvent { at, event })),
        );
        Ok((events, busy, at))
    };

    let speech = SpeechEngine::spawn(settings, clock.clone())?;
    let mut heard = Vec::new();
    for (name, track) in &tracks {
        let began = clock.now();
        // The test meetings are English.
        let mut recognizer =
            speech.recognizer(LiveModel::for_language(Language::English), Terms::default());
        recognizer.prepare()?;
        let prepare = clock.now() - began;
        let mut engine = Speech {
            recognizer,
            track: *track,
        };
        let (events, inference, end) = run(&mut engine)?;
        heard.push((name.clone(), *track, events, inference, prepare, end));
    }
    let speaker = match speakers {
        Some(speakers) => {
            let mut diarizer = Settled(speakers.diarizer()?);
            diarizer.prepare()?;
            let mut engine = speaker_engine(capture, call, diarizer);
            Some(run(engine.as_mut())?)
        }
        None => None,
    };
    Ok(heard
        .into_iter()
        .enumerate()
        .map(
            |(index, (name, track, events, inference, prepare, end))| Heard {
                name,
                events: events.into_iter().map(|(_, event)| event).collect(),
                speakers: speaker.as_ref().map(|(events, _, _)| about(track, events)),
                stats: Stats {
                    prepare_ms: millis(prepare),
                    inference_ms: millis(inference),
                    speaker_ms: speaker
                        .as_ref()
                        .filter(|_| index == 0)
                        .map(|(_, time, _)| millis(*time)),
                    missed_packets: 0,
                    max_lag_ms: None,
                    speaker_max_lag_ms: None,
                    audio_s: end.as_secs_f64(),
                },
            },
        )
        .collect())
}

/// The audio rate every engine takes.
pub const SAMPLE_RATE: u32 = 16_000;

/// A 16 kHz mono WAV as samples in -1..1. A burst pass has no resampler.
pub fn read_wav(path: &Path) -> Result<Vec<f32>, EngineError> {
    let fail = |e: hound::Error| EngineError(format!("could not read {}: {e}", path.display()));
    let mut reader = hound::WavReader::open(path).map_err(fail)?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE || spec.channels != 1 {
        return Err(EngineError(format!(
            "{} must be 16 kHz mono",
            path.display()
        )));
    }
    match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(fail),
        hound::SampleFormat::Int => {
            let scale = (1_i64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|s| s as f32 / scale))
                .collect::<Result<_, _>>()
                .map_err(fail)
        }
    }
}

/// How long a WAV file plays.
fn wav_length(path: &Path) -> Result<StreamTime, EngineError> {
    let reader = hound::WavReader::open(path)
        .map_err(|e| EngineError(format!("could not read {}: {e}", path.display())))?;
    Ok(StreamTime::ZERO.after_samples(reader.duration() as usize, reader.spec().sample_rate))
}

fn millis(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1_000_000.0).round() / 1_000.0
}
