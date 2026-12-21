//! Capture: supervised inputs, one timeline, a track per input.
//!
//! After Hex's meeting capture (`src/meeting/capture.rs`,
//! anomalyco/hex@e8cbeb9). Each input (the microphone, the system audio, or
//! the WAV fixture standing in for a device) runs on its own supervisor
//! thread, which opens it, resamples what it delivers to 16 kHz and hands it
//! on. An input that fails or stops delivering is dropped and reopened with
//! bounded backoff for as long as capture runs, so losing one device never
//! stops the other. When the device the input would choose changes (the
//! system default moved, the saved microphone came back) the supervisor opens
//! the new one before dropping the old.
//!
//! A pacer thread puts the inputs' buffers on one timeline ([`Timeline`]) and,
//! as each 10 ms window comes due, sends the [`PacketSink`] one packet per
//! track (the microphone's, then the system audio's, with the same start) and
//! the audio writer the same window. Nothing downstream can make it wait.
//! [`Capture::mixed`] sends one summed packet per window instead, for a
//! consumer that takes a single stream; the recording keeps the tracks.
//!
//! Where it differs from Hex: Hex's supervisor opens the device on its thread
//! and reports failures only to the log; here the first open of each input is
//! waited for, so `start` fails with the device's own error (no microphone,
//! permission denied) instead of recording silence. Hex stamps each packet
//! with its own capture time and lines the tracks up later; here the
//! timeline lines them up before they go out, so every consumer gets them
//! aligned.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use attune_core::clock::Clock;
use attune_core::engine::{AudioKind, AudioPacket, AudioSource, EngineError, PacketSink};
use attune_core::time::StreamTime;

use crate::resample::To16k;
use crate::timeline::{self, Timeline};
use crate::writer::{AudioWriter, WriterQueue};

/// Hex's reopen backoff: half a second, doubling to five.
const RETRY_INITIAL: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// How long a supervisor waits for audio before checking on things.
const POLL: Duration = Duration::from_millis(100);
/// Devices deliver silence continuously; this long without a buffer means
/// the device or tap stopped (Hex's `STALL_TIMEOUT`).
const STALL: Duration = Duration::from_secs(3);
/// How often a supervisor asks whether its input would now choose another
/// device.
const ROUTE_CHECK: Duration = Duration::from_secs(1);
/// How often the pacer lets out what is due.
const TICK: Duration = Duration::from_millis(40);

/// One kind of capture as the supervisor sees it: something it can open, and
/// open again after a failure. The microphone, the system audio, the WAV
/// fixture, or a fake device in tests.
pub trait Input: Send + 'static {
    /// Which track this input records: its packets carry this kind unless
    /// the capture is [mixed](Capture::mixed).
    fn kind(&self) -> AudioKind;
    /// Opens the device this input should use now. Called on the supervisor
    /// thread, which keeps the stream. The error says what the person can do
    /// about it (no device, permission missing).
    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError>;
    /// Whether `open` would now choose a different device from the one it
    /// last opened: the system default changed, or the saved device returned.
    fn moved(&mut self) -> bool {
        false
    }
}

/// An open device.
pub trait Stream {
    /// The rate its samples come at.
    fn sample_rate(&self) -> u32;
    /// Waits up to `timeout` for the next buffer.
    fn next(&mut self, timeout: Duration) -> Delivery;
}

/// What a stream delivered.
#[derive(Debug, PartialEq)]
pub enum Delivery {
    /// Mono samples at the stream's rate, the last one captured at `ended_at`
    /// on the capture's clock.
    Audio {
        samples: Vec<f32>,
        ended_at: Instant,
    },
    /// Nothing arrived in time.
    Nothing,
    /// The device failed; the stream is finished.
    Failed(String),
}

/// What a supervisor tells the pacer.
enum Message {
    /// A buffer of 16 kHz audio.
    Audio {
        kind: AudioKind,
        samples: Vec<f32>,
        ended_at: Instant,
    },
    /// The input opened (true) or failed (false); windows wait for a live
    /// input's audio (`Timeline::set_live`).
    Live(AudioKind, bool),
}

/// Microphone and system audio as one [`AudioSource`]: a track per kind of
/// input, lined up window by window.
pub struct Capture {
    clock: Arc<dyn Clock>,
    /// The tracks, in the order each window's packets go out.
    tracks: Vec<AudioKind>,
    /// Sends each window's tracks summed into one packet.
    mixed: bool,
    /// The inputs, while no supervisor holds them.
    inputs: Vec<Box<dyn Input>>,
    running: Option<Running>,
    /// Where the next packet starts: stream time continues across stop and
    /// start.
    position: StreamTime,
    writer: Option<AudioWriter>,
    /// Something went wrong while running that the next `start` reports.
    trouble: Option<EngineError>,
}

/// A supervisor thread; it hands its input back when it ends.
type Supervisor = JoinHandle<Box<dyn Input>>;

struct Running {
    stop: Arc<AtomicBool>,
    supervisors: Vec<Supervisor>,
    pacer: JoinHandle<StreamTime>,
}

impl Capture {
    /// Captures `inputs`, a track per kind: each window goes out as one
    /// packet per track, the microphone's first. Inputs of one kind share
    /// its track.
    pub fn new(inputs: Vec<Box<dyn Input>>, clock: Arc<dyn Clock>) -> Self {
        let mut tracks: Vec<AudioKind> = inputs.iter().map(|input| input.kind()).collect();
        tracks.sort();
        tracks.dedup();
        Capture {
            clock,
            tracks,
            mixed: false,
            inputs,
            running: None,
            position: StreamTime::ZERO,
            writer: None,
            trouble: None,
        }
    }

    /// Sends each window as one packet, its tracks summed
    /// ([`AudioKind::Mixed`] when there are several), for a consumer that
    /// takes one stream. The recording still
    /// keeps a channel per track.
    pub fn mixed(mut self) -> Self {
        self.mixed = true;
        self
    }

    /// The tracks, in the order each window's packets go out.
    pub fn tracks(&self) -> &[AudioKind] {
        &self.tracks
    }

    /// Also saves every window, as it goes out, to a new WAV file at `path`
    /// with a channel per track in [`tracks`](Self::tracks) order. The file
    /// is flushed at each `stop` and finished when the capture is dropped.
    /// Fails if the file exists.
    pub fn record_to(mut self, path: &Path) -> Result<Self, EngineError> {
        let channels = u16::try_from(self.tracks.len().max(1)).unwrap_or(u16::MAX);
        self.writer = Some(AudioWriter::create(path, channels)?);
        Ok(self)
    }

    /// Continues the WAV recording at `path` that [`record_to`] made, a
    /// saved meeting's: every window is added after its samples, fit to
    /// its channels, and stream time continues where it ends. Fails if the
    /// file is missing or not such a recording.
    ///
    /// [`record_to`]: Self::record_to
    pub fn continue_recording(mut self, path: &Path) -> Result<Self, EngineError> {
        let (writer, end) = AudioWriter::resume(path)?;
        self.writer = Some(writer);
        self.position = end;
        Ok(self)
    }

    fn start_supervisors(
        &mut self,
        stop: &Arc<AtomicBool>,
        buffers: &Sender<Message>,
    ) -> Result<(Vec<Supervisor>, Instant), EngineError> {
        let (ready, opened) = mpsc::channel();
        let mut supervisors = Vec::new();
        let mut inputs = std::mem::take(&mut self.inputs).into_iter();
        while let Some(input) = inputs.next() {
            let thread_name = format!("attune-capture-{}", name(input.kind()));
            let (thread_stop, thread_buffers, thread_ready, clock) = (
                stop.clone(),
                buffers.clone(),
                ready.clone(),
                self.clock.clone(),
            );
            let spawned = thread::Builder::new().name(thread_name).spawn(move || {
                supervise(input, &thread_ready, &thread_buffers, &thread_stop, &*clock)
            });
            match spawned {
                Ok(supervisor) => supervisors.push(supervisor),
                Err(error) => {
                    stop.store(true, Ordering::Release);
                    self.inputs.extend(inputs);
                    self.take_back(supervisors);
                    // The input that could not start went with its thread.
                    self.trouble.get_or_insert(EngineError(
                        "an audio input was lost when its thread could not start".into(),
                    ));
                    return Err(EngineError(format!("could not start capture: {error}")));
                }
            }
        }
        drop(ready);
        // Each input's first open, so a missing device or permission fails
        // Record rather than recording silence.
        let mut failure = None;
        let mut last_open = None;
        for _ in 0..supervisors.len() {
            match opened.recv() {
                Ok(Ok(at)) => last_open = last_open.max(Some(at)),
                Ok(Err(error)) => {
                    failure.get_or_insert(error);
                }
                Err(_) => {
                    failure.get_or_insert(EngineError("a capture thread stopped".into()));
                }
            }
        }
        if let Some(error) = failure {
            stop.store(true, Ordering::Release);
            self.take_back(supervisors);
            return Err(error);
        }
        Ok((supervisors, last_open.unwrap_or_else(|| self.clock.now())))
    }

    /// Joins stopped supervisors and keeps their inputs for the next start.
    fn take_back(&mut self, supervisors: Vec<Supervisor>) {
        for supervisor in supervisors {
            match supervisor.join() {
                Ok(input) => self.inputs.push(input),
                Err(_) => {
                    self.trouble
                        .get_or_insert(EngineError("a capture thread panicked".into()));
                }
            }
        }
    }
}

impl AudioSource for Capture {
    fn start(&mut self, sink: PacketSink) -> Result<(), EngineError> {
        self.stop();
        if let Some(trouble) = self.trouble.take() {
            return Err(trouble);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (buffers, arriving) = mpsc::channel();
        let (supervisors, last_open) = self.start_supervisors(&stop, &buffers)?;
        drop(buffers);
        // The timeline starts once every input is open: a permission prompt
        // can hold an open for a long time. It starts
        // when the last open returned on its supervisor's thread, not when
        // this thread heard of it: on a busy computer that can be much later,
        // and the audio captured in between would fall before the start.
        let timeline = Timeline::new(last_open, self.position, &self.tracks);
        let (clock, writer, mixed) = (
            self.clock.clone(),
            self.writer.as_ref().map(AudioWriter::queue),
            self.mixed,
        );
        let out = Out {
            sink,
            writer,
            mixed,
        };
        let pacer = thread::Builder::new()
            .name("attune-capture".into())
            .spawn(move || pace(timeline, &arriving, &out, &*clock));
        match pacer {
            Ok(pacer) => {
                self.running = Some(Running {
                    stop,
                    supervisors,
                    pacer,
                });
                Ok(())
            }
            Err(error) => {
                stop.store(true, Ordering::Release);
                self.take_back(supervisors);
                Err(EngineError(format!("could not start capture: {error}")))
            }
        }
    }

    fn stop(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        running.stop.store(true, Ordering::Release);
        // The supervisors close their devices; when the last one is gone the
        // pacer lets out everything they delivered and ends.
        self.take_back(running.supervisors);
        match running.pacer.join() {
            Ok(position) => self.position = position,
            Err(_) => {
                self.trouble
                    .get_or_insert(EngineError("the capture thread panicked".into()));
            }
        }
        if let Some(writer) = &self.writer
            && let Err(error) = writer.flush()
        {
            self.trouble.get_or_insert(error);
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
        if let Some(writer) = self.writer.take()
            && let Err(error) = writer.finish()
        {
            eprintln!("attune: {error}");
        }
    }
}

fn name(kind: AudioKind) -> &'static str {
    match kind {
        AudioKind::Microphone => "microphone",
        AudioKind::System => "system",
        AudioKind::Mixed => "mixed",
    }
}

/// Where the pacer sends each window.
struct Out {
    sink: PacketSink,
    writer: Option<WriterQueue>,
    mixed: bool,
}

impl Out {
    fn send(&self, window: Vec<AudioPacket>) {
        if let Some(writer) = &self.writer {
            writer.write(window.clone());
        }
        if self.mixed {
            if let Some(packet) = timeline::mix(window) {
                self.sink.send(packet);
            }
        } else {
            for packet in window {
                self.sink.send(packet);
            }
        }
    }
}

/// The pacer: every tick, puts what arrived on the timeline and sends the
/// windows that are due. When every supervisor has gone, sends the rest and
/// returns where the stream continues.
fn pace(
    mut timeline: Timeline,
    arriving: &Receiver<Message>,
    out: &Out,
    clock: &dyn Clock,
) -> StreamTime {
    let mut tick = clock.now();
    loop {
        tick += TICK;
        let now = clock.now();
        if tick > now {
            clock.sleep(tick - now);
        }
        let finished = loop {
            match arriving.try_recv() {
                Ok(Message::Audio {
                    kind,
                    samples,
                    ended_at,
                }) => {
                    timeline.ingest(kind, samples, ended_at);
                }
                Ok(Message::Live(kind, live)) => timeline.set_live(kind, live),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        let windows = if finished {
            timeline.finish()
        } else {
            timeline.drain(clock.now())
        };
        for window in windows {
            out.send(window);
        }
        if finished {
            return timeline.position();
        }
    }
}

/// Runs one input until `stop`: opens it, forwards its audio at 16 kHz, and
/// reopens it after a failure. Reports the first open on `ready`, with when
/// it returned. Returns the input so the next start can open it again.
fn supervise(
    mut input: Box<dyn Input>,
    ready: &Sender<Result<Instant, EngineError>>,
    buffers: &Sender<Message>,
    stop: &AtomicBool,
    clock: &dyn Clock,
) -> Box<dyn Input> {
    let kind = input.kind();
    let mut stream = match input.open() {
        Ok(stream) => {
            let opened_at = clock.now();
            buffers.send(Message::Live(kind, true)).ok();
            // start() is waiting for this; it can't have gone.
            ready.send(Ok(opened_at)).ok();
            Some(stream)
        }
        Err(error) => {
            ready.send(Err(error)).ok();
            return input;
        }
    };
    let mut delay = RETRY_INITIAL;
    while !stop.load(Ordering::Acquire) {
        if let Some(live) = stream.take() {
            delay = RETRY_INITIAL;
            if let Err(error) = forward(&mut *input, live, buffers, stop, clock) {
                eprintln!("attune: the {} {error}; reopening it", name(kind));
                // Its gap is silence; nothing more is coming from it.
                buffers.send(Message::Live(kind, false)).ok();
            }
            if stop.load(Ordering::Acquire) {
                break;
            }
        }
        match input.open() {
            Ok(opened) => {
                buffers.send(Message::Live(kind, true)).ok();
                stream = Some(opened);
                continue;
            }
            Err(error) => {
                eprintln!("attune: could not reopen the {}: {error}", name(kind));
            }
        }
        let resume_at = clock.now() + delay;
        while clock.now() < resume_at && !stop.load(Ordering::Acquire) {
            clock.sleep(POLL.min(resume_at - clock.now()));
        }
        delay = (delay * 2).min(RETRY_MAX);
    }
    input
}

/// Forwards one open stream's audio until `stop` (Ok) or a failure (the
/// reason). Follows the input to another device when it moves. At `stop` it
/// first sends what the device already captured, so a thread that fell
/// behind loses nothing.
fn forward(
    input: &mut dyn Input,
    mut live: Box<dyn Stream>,
    buffers: &Sender<Message>,
    stop: &AtomicBool,
    clock: &dyn Clock,
) -> Result<(), String> {
    let kind = input.kind();
    let mut resample = To16k::new(live.sample_rate())?;
    let mut last_audio = clock.now();
    let mut route_checked = clock.now();
    while !stop.load(Ordering::Acquire) {
        if clock.now() - route_checked >= ROUTE_CHECK {
            route_checked = clock.now();
            // Open the device it now resolves to before dropping the old
            // one; if that fails, keep the old one (Hex's `follow_route`).
            if input.moved()
                && let Ok(next) = input.open()
                && let Ok(next_resample) = To16k::new(next.sample_rate())
            {
                // Send what the old device delivered while the new one
                // opened, so the switch leaves no gap.
                while let Delivery::Audio { samples, ended_at } = live.next(Duration::ZERO) {
                    if !send(kind, &mut resample, &samples, ended_at, buffers)? {
                        return Ok(());
                    }
                }
                live = next;
                resample = next_resample;
                last_audio = clock.now();
            }
        }
        match live.next(POLL) {
            Delivery::Audio { samples, ended_at } => {
                last_audio = clock.now();
                if !send(kind, &mut resample, &samples, ended_at, buffers)? {
                    return Ok(());
                }
            }
            Delivery::Nothing if clock.now() - last_audio > STALL => {
                return Err("stopped delivering audio".into());
            }
            Delivery::Nothing => {}
            Delivery::Failed(error) => return Err(error),
        }
    }
    while let Delivery::Audio { samples, ended_at } = live.next(Duration::ZERO) {
        if !send(kind, &mut resample, &samples, ended_at, buffers)? {
            break;
        }
    }
    Ok(())
}

/// Resamples one buffer and hands it to the pacer. False once the pacer has
/// gone.
fn send(
    kind: AudioKind,
    resample: &mut To16k,
    samples: &[f32],
    ended_at: Instant,
    buffers: &Sender<Message>,
) -> Result<bool, String> {
    let samples = resample.push(samples)?;
    let buffer = Message::Audio {
        kind,
        samples,
        ended_at: ended_at - resample.held_back(),
    };
    Ok(buffers.send(buffer).is_ok())
}
