//! The in-app frame-timing probe.
//!
//! Screen capture undercounts frames at 120 Hz (the research panel's
//! finding), so smoothness is measured from inside the app. The probe has
//! three parts:
//!
//! - [`ScrollProbe`]: a scripted scroll of the transcript, gliding up and
//!   back down on Rune's own scroll springs, driven from `poll`, so it runs
//!   the same in a window and headless.
//! - [`log`]: in a window, one [`FrameRecord`] per drawn frame from
//!   `App::on_frame_encoded`: when encoding started and finished, and the
//!   display link's target refresh. Run with Rune's `--native --trace FILE`
//!   too and that trace adds `present_ms`, when Metal put each frame on screen.
//! - [`Report`]: dropped frames, p50, p95, p99 and worst frame time, from a
//!   probe log or a Rune trace (`frame-report`), or from headless CPU times.
//!
//! The meeting probe (`attune-app --meeting-probe`) measures at meeting pace
//! instead: the real engines on the WAV fixture, behind a long [`History`],
//! and the person's own input, posted to the window by
//! `scripts/meeting-probe`. Each logged frame also holds the transcript's
//! scroll offset and when the last input arrived, from which
//! [`InputLatency`] finds how soon each movement the person started showed.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use attune_core::engine::{
    AudioPacket, Diarizer, EngineError, EngineEvent, SpeakerEvent, SpeechEvent, SpeechRecognizer,
    TimedEvent,
};
use attune_core::fake::synthetic_meeting;
use attune_core::session::{EngineFactory, Engines};
use attune_core::time::StreamTime;
use attune_core::transcript::SpeakerSegment;
use rune::{Spring, Tx};
use serde::{Deserialize, Serialize};

use crate::screen::{ScrollAt, keys};

/// How many passages the probe's transcript has: the plan's gate.
pub const PROBE_PASSAGES: usize = 2_000;
/// Passages still to come once the probe starts: live words keep arriving
/// for minutes, well past the scripted scroll.
pub const PROBE_LIVE_PASSAGES: usize = 60;

/// The probe's meeting as engine events: `before` passages decided at the
/// start of the stream, then `live` passages whose words arrive one by one
/// as a streaming recognizer sends them, each word a new partial over an
/// open speaker segment, then the final words and the closed segment. Live
/// words start a second into the stream. Invented words only.
pub fn probe_meeting(before: usize, live: usize) -> Vec<TimedEvent> {
    let meeting = synthetic_meeting(before + live);
    // `synthetic_meeting` gives each passage three events in order: a
    // partial, its speaker segment, its final words.
    let (early, late) = meeting.split_at((3 * before).min(meeting.len()));
    let mut events: Vec<TimedEvent> = early
        .iter()
        .map(|e| TimedEvent {
            at: StreamTime::ZERO,
            event: e.event.clone(),
        })
        .collect();
    // From where the first live passage's speech starts, less a second.
    let shift = late
        .iter()
        .find_map(|e| match &e.event {
            EngineEvent::Speaker(SpeakerEvent::Segments { closed, .. }) => {
                closed.first().map(|s| s.start)
            }
            _ => None,
        })
        .map_or(0, |start| start.as_micros().saturating_sub(1_000_000));
    let at = |t: StreamTime| StreamTime::from_micros(t.as_micros().saturating_sub(shift));
    for passage in late.chunks(3) {
        let [_, segment, last] = passage else {
            continue;
        };
        let (
            EngineEvent::Speaker(SpeakerEvent::Segments { closed, .. }),
            EngineEvent::Speech(SpeechEvent::Final(words)),
        ) = (&segment.event, &last.event)
        else {
            continue;
        };
        let Some(segment) = closed.first() else {
            continue;
        };
        for (index, word) in words.iter().enumerate() {
            let open = SpeakerSegment {
                end: word.end,
                ..*segment
            };
            events.push(TimedEvent {
                at: at(word.end),
                event: EngineEvent::Speaker(SpeakerEvent::Segments {
                    closed: Vec::new(),
                    open: vec![open],
                }),
            });
            events.push(TimedEvent {
                at: at(word.end),
                event: EngineEvent::Speech(SpeechEvent::Partial(words[..=index].to_vec())),
            });
        }
        events.push(TimedEvent {
            at: at(segment.end),
            event: EngineEvent::Speaker(SpeakerEvent::Segments {
                closed: closed.clone(),
                open: Vec::new(),
            }),
        });
        events.push(TimedEvent {
            at: at(last.at),
            event: last.event.clone(),
        });
    }
    // Stable: events at the same time keep their order.
    events.sort_by_key(|e| e.at);
    events
}

/// A long meeting's history ahead of the live audio, for the meeting probe:
/// the first `passages` of [`probe_meeting`], decided as the first packet
/// arrives, and the live audio moved along the stream clock to start a few
/// seconds after them, so its words begin new rows below. Invented words
/// only.
#[derive(Clone, Debug)]
pub struct History {
    passages: usize,
    speech: Vec<SpeechEvent>,
    speaker: Vec<SpeakerEvent>,
    shift: Duration,
}

impl History {
    pub fn new(passages: usize) -> History {
        let mut speech = Vec::new();
        let mut speaker = Vec::new();
        let mut end = StreamTime::ZERO;
        for event in probe_meeting(passages, 0) {
            match event.event {
                EngineEvent::Speech(event) => {
                    if let SpeechEvent::Final(words) = &event {
                        end = words.iter().fold(end, |end, word| end.max(word.end));
                    }
                    speech.push(event);
                }
                EngineEvent::Speaker(event) => speaker.push(event),
            }
        }
        History {
            passages,
            speech,
            speaker,
            // Past a passage's 3 s pause, so live words start a new row.
            shift: end.since(StreamTime::ZERO) + Duration::from_secs(5),
        }
    }

    /// How many rows the history holds.
    pub fn passages(&self) -> usize {
        self.passages
    }

    /// How far along the stream clock the live audio moves.
    pub fn shift(&self) -> Duration {
        self.shift
    }

    /// Each meeting `engines` makes, behind this history.
    pub fn before(self, mut engines: EngineFactory) -> EngineFactory {
        Box::new(move |meeting, language, recording| {
            let made = engines(meeting, language, recording)?;
            Ok(Engines {
                audio: made.audio,
                speech: made.speech.wrap_first(|engine| {
                    Box::new(AfterHistory {
                        history: self.speech.clone(),
                        shift: self.shift,
                        engine,
                    })
                }),
                speaker: Box::new(AfterHistory {
                    history: self.speaker.clone(),
                    shift: self.shift,
                    engine: made.speaker,
                }),
                terms: made.terms,
                title: made.title,
                location: made.location,
                context: made.context,
                project: made.project,
                made_with: made.made_with,
            })
        })
    }
}

/// An engine that sends a history first and hears the live audio after it.
struct AfterHistory<E, V> {
    history: Vec<V>,
    shift: Duration,
    engine: E,
}

impl<E, V> AfterHistory<E, V> {
    /// The history, the first time; and `packet` moved past it.
    fn take(&mut self, packet: &AudioPacket) -> (Vec<V>, AudioPacket) {
        let moved = AudioPacket {
            start: packet.start + self.shift,
            ..packet.clone()
        };
        (std::mem::take(&mut self.history), moved)
    }
}

impl SpeechRecognizer for AfterHistory<Box<dyn SpeechRecognizer>, SpeechEvent> {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.engine.prepare()
    }
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError> {
        let (mut events, packet) = self.take(packet);
        events.extend(self.engine.feed(&packet)?);
        Ok(events)
    }
    fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError> {
        self.engine.flush()
    }
}

impl Diarizer for AfterHistory<Box<dyn Diarizer>, SpeakerEvent> {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.engine.prepare()
    }
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeakerEvent>, EngineError> {
        let (mut events, packet) = self.take(packet);
        events.extend(self.engine.feed(&packet)?);
        Ok(events)
    }
    fn flush(&mut self) -> Result<Vec<SpeakerEvent>, EngineError> {
        self.engine.flush()
    }
}

/// What a [`ScrollProbe`] tick did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeStep {
    Waiting,
    Started,
    Scrolling,
    Finished,
    Done,
}

/// A scripted scroll: once the transcript holds `ready_at` passages and
/// `settle` has passed, `rounds` times glide up `viewports` screens on one
/// spring (a fling), rest, glide back down to the end, rest. Each glide is
/// one continuous motion on Rune's clock, as a trackpad fling is, and runs
/// without committing the view. Words that arrive meanwhile move the end;
/// each glide down goes to the end wherever it has got to.
#[derive(Clone, Debug)]
pub struct ScrollProbe {
    settle: f64,
    glide: f64,
    rest: f64,
    viewports: f32,
    rounds: u32,
    ready_at: usize,
    /// The scroll view it glides: the live transcript, or a saved one.
    key: &'static str,
    began: Option<f64>,
    /// Glides issued so far.
    issued: u32,
    /// Where the first glide started: the end of the transcript.
    home: f32,
    finished: bool,
}

impl Default for ScrollProbe {
    fn default() -> Self {
        ScrollProbe {
            settle: 0.5,
            glide: 1.2,
            rest: 0.3,
            viewports: 15.0,
            rounds: 2,
            ready_at: 0,
            key: keys::TRANSCRIPT,
            began: None,
            issued: 0,
            home: 0.0,
            finished: false,
        }
    }
}

impl ScrollProbe {
    /// No scripted scroll: logs frames for `seconds` once ready, while the
    /// person (or `scripts/meeting-probe`) scrolls.
    pub fn watching(seconds: f64) -> Self {
        ScrollProbe {
            settle: seconds,
            rounds: 0,
            ..ScrollProbe::default()
        }
    }

    /// Waits for the transcript to hold `passages` before the script starts.
    pub fn ready_at(mut self, passages: usize) -> Self {
        self.ready_at = passages;
        self
    }

    /// Glides the scroll view keyed `key` instead of the live transcript.
    pub fn scrolling(mut self, key: &'static str) -> Self {
        self.key = key;
        self
    }

    /// How long the script runs once ready, in seconds.
    pub fn duration(&self) -> f64 {
        self.settle + f64::from(2 * self.rounds) * (self.glide + self.rest)
    }

    /// Runs from `poll` with the app clock (seconds), where the transcript
    /// is scrolled, and how many passages it holds: starts each glide when
    /// it is due and asks to be woken for the next.
    pub fn tick(&mut self, clock: f64, at: ScrollAt, passages: usize, tx: &mut Tx) -> ProbeStep {
        if self.finished {
            return ProbeStep::Done;
        }
        if passages < self.ready_at || at.viewport <= 0.0 {
            // Not ready, or the view hasn't reported where the transcript is.
            tx.wake_after(Duration::from_millis(50));
            return ProbeStep::Waiting;
        }
        let first = self.began.is_none();
        let began = *self.began.get_or_insert(clock);
        let elapsed = clock - began;
        let leg = self.glide + self.rest;
        let mut step = ProbeStep::Waiting;
        if first && self.rounds == 0 {
            // Nothing scripted: the log starts as soon as it is ready.
            step = ProbeStep::Started;
        }
        while self.issued < 2 * self.rounds {
            let due = self.settle + f64::from(self.issued) * leg;
            if due > elapsed {
                break;
            }
            if self.issued == 0 {
                self.home = at.offset;
                step = ProbeStep::Started;
            }
            // Down goes to the end however far words grow it during the
            // glide: Rune clamps the target to the content each frame, and a
            // glide that lands on the end follows it again.
            let target = if self.issued.is_multiple_of(2) {
                (self.home - self.viewports * at.viewport).max(0.0)
            } else {
                f32::MAX
            };
            tx.scroll_to_with(self.key, 0.0, target, Spring::new(self.glide as f32, 0.0));
            self.issued += 1;
        }
        if step == ProbeStep::Waiting && self.issued > 0 {
            step = ProbeStep::Scrolling;
        }
        let end = self.duration();
        if elapsed >= end {
            self.finished = true;
            return ProbeStep::Finished;
        }
        let next = self.settle + f64::from(self.issued) * leg;
        tx.wake_after(Duration::from_secs_f64(
            (next.min(end) - elapsed).max(0.001),
        ));
        step
    }
}

/// One frame as the probe log or a Rune `--native --trace` line has it. Times
/// are milliseconds on one clock; only the ones the source knows are set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameRecord {
    /// When encoding finished (Rune's trace: CPU submission).
    pub t: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<f64>,
    /// The display link's target refresh for this frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ms: Option<f64>,
    /// When the frame reached the screen (Rune's trace, macOS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present_ms: Option<f64>,
    /// The gap since the previous presented frame, only when that frame
    /// asked for this one right away (Rune's trace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present_dt_ms: Option<f64>,
    /// Where the transcript was scrolled in this frame, in points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<f64>,
    /// When the window last took an input event before this frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_ms: Option<f64>,
    /// The meeting was recording in this frame.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recording: bool,
    /// The end of the latest live word this frame showed, in seconds of the
    /// meeting's audio, while the transcript followed the latest words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_s: Option<f64>,
}

/// How soon the transcript moved after the person scrolled or clicked: for
/// each movement that starts within [`InputLatency::CAUSED`] of an input,
/// from the input to the display-link target of the first frame that moved.
/// The bar: that frame is the first one drawn after the input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputLatency {
    /// Movements an input started.
    pub movements: usize,
    /// Of those, how many moved in the first frame drawn after the input.
    pub on_next_frame: usize,
    /// From the input to the first moved frame's target, in ms.
    pub ms: Spread,
}

impl InputLatency {
    /// A movement starting this long after an input is the input's doing;
    /// later ones are the transcript following new words.
    pub const CAUSED: f64 = 250.0;

    pub fn from_frames(frames: &[FrameRecord]) -> InputLatency {
        let mut latencies = Vec::new();
        let mut on_next_frame = 0;
        let mut moving = false;
        for (index, pair) in frames.windows(2).enumerate() {
            let (Some(before), Some(now)) = (pair[0].offset, pair[1].offset) else {
                continue;
            };
            let moved = (now - before).abs() > 0.01;
            let started = moved && !moving;
            moving = moved;
            let frame = &pair[1];
            let Some(input) = frame.input_ms else {
                continue;
            };
            let shown = frame.target_ms.unwrap_or(frame.t);
            if !started || shown - input > Self::CAUSED {
                continue;
            }
            latencies.push(shown - input);
            // A frame begun after the input but before this one: it waited.
            let waited = frames[..=index]
                .iter()
                .any(|f| f.started_ms.unwrap_or(f.t) > input);
            if !waited {
                on_next_frame += 1;
            }
        }
        InputLatency {
            movements: latencies.len(),
            on_next_frame,
            ms: Spread::of(&latencies),
        }
    }
}

impl std::fmt::Display for InputLatency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} movements started by input, {} on the next frame; input to that frame's refresh: p50 {:.1} ms, worst {:.1} ms",
            self.movements, self.on_next_frame, self.ms.p50, self.ms.worst
        )
    }
}

/// The first line of a probe log, as of a Rune trace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogHeader {
    pub hz: f64,
    pub clock: String,
}

/// Nearest-rank percentiles of a set of frame times, in ms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spread {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub worst: f64,
}

impl Spread {
    pub fn of(values: &[f64]) -> Spread {
        let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
        sorted.sort_by(f64::total_cmp);
        let rank = |p: f64| {
            if sorted.is_empty() {
                return 0.0;
            }
            let index = ((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1;
            sorted[index]
        };
        Spread {
            p50: rank(0.50),
            p95: rank(0.95),
            p99: rank(0.99),
            worst: rank(1.0),
        }
    }
}

/// What "frame time" means in a [`Report`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// Rune's trace: when Metal put each frame on screen.
    PresentedInterval,
    /// The display link's target refresh of consecutive frames.
    TargetInterval,
    /// When consecutive frames finished encoding.
    EncodeInterval,
    /// Headless: CPU time to update, build, lay out and paint one frame.
    HeadlessCpu,
}

impl Measure {
    fn name(self) -> &'static str {
        match self {
            Measure::PresentedInterval => "presented interval",
            Measure::TargetInterval => "display-link target interval",
            Measure::EncodeInterval => "encode interval",
            Measure::HeadlessCpu => "headless CPU time per frame",
        }
    }
}

/// What the probe measured.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// What "frame time" means here.
    pub measure: Measure,
    pub frames: usize,
    pub refresh_hz: f64,
    /// Frames the display had to show twice: refreshes with no new frame.
    pub dropped: usize,
    pub frame_ms: Spread,
}

impl Report {
    pub fn budget_ms(&self) -> f64 {
        1_000.0 / self.refresh_hz
    }

    /// From a window's frames: the time between consecutive frames on the
    /// best clock the records have (presented, else display-link target,
    /// else encoded). An interval over 1.5 refreshes dropped
    /// `round(interval / refresh) - 1` frames.
    pub fn from_frames(frames: &[FrameRecord], refresh_hz: f64) -> Report {
        let (measure, intervals) = if frames.iter().any(|f| f.present_dt_ms.is_some()) {
            // Rune writes it only between frames drawn back to back.
            (
                Measure::PresentedInterval,
                frames.iter().filter_map(|f| f.present_dt_ms).collect(),
            )
        } else if frames.iter().any(|f| f.target_ms.is_some()) {
            // A frame without a target was drawn at once after the window
            // rested; the gap before it is idle time, not a drop.
            let paced = frames
                .windows(2)
                .filter_map(|pair| Some(pair[1].target_ms? - pair[0].target_ms?));
            (Measure::TargetInterval, paced.collect())
        } else {
            (Measure::EncodeInterval, gaps(frames.iter().map(|f| f.t)))
        };
        // A display faster than the reported rate (a 144 Hz monitor reported
        // as 60) shows in the frames themselves.
        let median = Spread::of(&intervals).p50;
        let refresh_hz = if median > 0.0 {
            refresh_hz.max((1_000.0 / median).round())
        } else {
            refresh_hz
        };
        let period = 1_000.0 / refresh_hz;
        let dropped = intervals
            .iter()
            .filter(|&&gap| gap > 1.5 * period)
            .map(|&gap| ((gap / period).round() as usize).saturating_sub(1))
            .sum();
        Report {
            measure,
            frames: frames.len(),
            refresh_hz,
            dropped,
            frame_ms: Spread::of(&intervals),
        }
    }

    /// From headless frames: each frame's CPU time (update, view, layout,
    /// paint). A frame over the refresh budget would miss its refresh.
    /// Leaves out the GPU, presentation and the window server.
    pub fn from_cpu(cpu_ms: &[f64], refresh_hz: f64) -> Report {
        let budget = 1_000.0 / refresh_hz;
        Report {
            measure: Measure::HeadlessCpu,
            frames: cpu_ms.len(),
            refresh_hz,
            dropped: cpu_ms.iter().filter(|&&ms| ms > budget).count(),
            frame_ms: Spread::of(cpu_ms),
        }
    }

    /// The plan's gate: no dropped frames, and the worst frame in budget.
    /// For CPU time the budget is one refresh; an interval between frames
    /// is in budget until it reaches the 1.5 refreshes that count as a drop.
    pub fn meets_gate(&self) -> bool {
        let limit = match self.measure {
            Measure::HeadlessCpu => self.budget_ms(),
            _ => 1.5 * self.budget_ms(),
        };
        self.dropped == 0 && self.frame_ms.worst <= limit
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = &self.frame_ms;
        write!(
            f,
            "{} frames at {:.0} Hz ({}): dropped {}, p50 {:.2} ms, p95 {:.2} ms, p99 {:.2} ms, worst {:.2} ms (budget {:.2} ms)",
            self.frames,
            self.refresh_hz,
            self.measure.name(),
            self.dropped,
            s.p50,
            s.p95,
            s.p99,
            s.worst,
            self.budget_ms()
        )
    }
}

fn gaps(times: impl Iterator<Item = f64>) -> Vec<f64> {
    let times: Vec<f64> = times.collect();
    times.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

/// Reads a probe log or a Rune `--native --trace` file: a header line with
/// `hz`, then one frame per line.
pub fn parse_log(text: &str) -> Result<(LogHeader, Vec<FrameRecord>), String> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = lines.next().ok_or("the log is empty")?;
    let header: LogHeader =
        serde_json::from_str(header).map_err(|error| format!("header: {error}"))?;
    let frames = lines
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|error| format!("frame line {}: {error}", index + 2))
        })
        .collect::<Result<Vec<FrameRecord>, String>>()?;
    Ok((header, frames))
}

/// The window's frame log while a probe runs. It lives on the main thread,
/// where both `poll` and `on_frame_encoded` run.
pub mod log {
    use super::*;
    use std::time::Instant;

    struct Log {
        path: PathBuf,
        /// The first logged frame's encode time: the log's zero.
        origin: Option<Instant>,
        refresh_hz: Option<f64>,
        recording: bool,
        frames: Vec<FrameRecord>,
    }

    thread_local! {
        static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
    }

    /// Asks for frames to be logged to `path` while the probe scrolls.
    pub fn configure(path: PathBuf) {
        LOG.with(|log| {
            *log.borrow_mut() = Some(Log {
                path,
                origin: None,
                refresh_hz: None,
                recording: false,
                frames: Vec::new(),
            })
        });
    }

    pub(crate) fn start() {
        LOG.with(|log| {
            if let Some(log) = log.borrow_mut().as_mut() {
                log.recording = true;
            }
        });
    }

    /// One drawn frame, from `App::on_frame_encoded`: when encoding
    /// started and finished, and the display link's target refresh.
    pub fn frame(
        encoded: Instant,
        started: Option<Instant>,
        target: Option<Instant>,
        refresh_hz: Option<f64>,
    ) {
        LOG.with(|log| {
            if let Some(log) = log.borrow_mut().as_mut()
                && log.recording
            {
                let origin = *log.origin.get_or_insert(encoded);
                let ms = |at: Instant| match at.checked_duration_since(origin) {
                    Some(after) => after.as_secs_f64() * 1_000.0,
                    None => -(origin.duration_since(at).as_secs_f64() * 1_000.0),
                };
                log.refresh_hz = log.refresh_hz.or(refresh_hz);
                log.frames.push(FrameRecord {
                    t: ms(encoded),
                    started_ms: started.map(ms),
                    target_ms: target.map(ms),
                    ..FrameRecord::default()
                });
            }
        });
    }

    /// Starts logging now, before the probe is ready.
    pub fn start_now() {
        start();
    }

    /// After a frame was drawn: where the transcript was scrolled in it,
    /// when the window last took input (`rune::last_input`), whether the
    /// meeting was recording, and where its latest shown word ends.
    pub fn drawn(offset: f32, last_input: Option<Instant>, recording: bool, words_s: Option<f64>) {
        LOG.with(|log| {
            if let Some(log) = log.borrow_mut().as_mut()
                && log.recording
                && let Some(origin) = log.origin
                && let Some(frame) = log.frames.last_mut()
            {
                frame.offset = Some(f64::from(offset));
                frame.recording = recording;
                frame.words_s = words_s;
                frame.input_ms = last_input.map(|at| match at.checked_duration_since(origin) {
                    Some(after) => after.as_secs_f64() * 1_000.0,
                    None => -(origin.duration_since(at).as_secs_f64() * 1_000.0),
                });
            }
        });
    }

    /// Ends the log, writes it and returns its report; `None` when no log
    /// was configured (a headless run). Called once the probe finishes.
    pub(crate) fn finish() -> Option<Result<(Report, InputLatency), String>> {
        let log = LOG.with(|log| log.borrow_mut().take())?;
        Some(write(log))
    }

    fn write(log: Log) -> Result<(Report, InputLatency), String> {
        let hz = log.refresh_hz.unwrap_or(120.0);
        let header = LogHeader {
            hz,
            clock: "native".into(),
        };
        let mut text = serde_json::to_string(&header).map_err(|e| e.to_string())?;
        for frame in &log.frames {
            text.push('\n');
            text.push_str(&serde_json::to_string(frame).map_err(|e| e.to_string())?);
        }
        text.push('\n');
        std::fs::write(&log.path, text).map_err(|e| format!("{}: {e}", log.path.display()))?;
        Ok((
            Report::from_frames(&log.frames, hz),
            InputLatency::from_frames(&log.frames),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::session::Session;

    #[test]
    fn probe_meeting_opens_with_its_passages_then_adds_words_one_by_one() {
        let events = probe_meeting(20, 3);
        let (before, live): (Vec<_>, Vec<_>) =
            events.iter().partition(|e| e.at == StreamTime::ZERO);
        assert_eq!(before.len(), 60, "three decisions per early passage");
        assert!(
            events.windows(2).all(|w| w[0].at <= w[1].at),
            "in time order"
        );
        assert!(
            live[0].at >= StreamTime::from_millis(1_000),
            "live words wait a second"
        );
        // Each partial adds one word to the one before, until the final.
        let partials: Vec<usize> = live
            .iter()
            .filter_map(|e| match &e.event {
                EngineEvent::Speech(SpeechEvent::Partial(words)) => Some(words.len()),
                _ => None,
            })
            .take_while(|&n| n > 0)
            .collect();
        assert!(partials.len() >= 6);
        assert!(
            partials.windows(2).take(5).all(|w| w[1] == w[0] + 1),
            "{partials:?}"
        );

        // The session makes the same passages of it as of the plain meeting.
        let snapshot = |events: &[TimedEvent]| {
            let mut session = Session::recording();
            session.replay(events.iter().map(|e| &e.event));
            session.finish();
            session.snapshot().passages
        };
        assert_eq!(snapshot(&events), snapshot(&synthetic_meeting(23)));
    }

    /// A recognizer that hears one word in its first packet, where the
    /// packet is on the stream clock.
    struct Echo(bool);

    impl SpeechRecognizer for Echo {
        fn prepare(&mut self) -> Result<(), EngineError> {
            Ok(())
        }
        fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError> {
            let heard = std::mem::replace(&mut self.0, true);
            Ok(if heard {
                Vec::new()
            } else {
                vec![SpeechEvent::Final(vec![
                    attune_core::transcript::Word::new("live", packet.start, packet.end()),
                ])]
            })
        }
        fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn history_comes_first_and_the_live_audio_after_it_in_a_row_of_its_own() {
        use attune_core::clock::SystemClock;
        use attune_core::fake::{FakeAudioSource, Pace, Scripted};
        let history = History::new(20);
        let shift = history.shift();
        let mut engines = history.before(Box::new(|_meeting, _language, _recording| {
            Ok(Engines {
                audio: Box::new(FakeAudioSource::new(
                    Pace::Burst,
                    std::sync::Arc::new(SystemClock),
                )),
                speech: attune_core::session::Recognizers::Microphone(Box::new(Echo(false))),
                speaker: Box::new(Scripted::speaker(&[])),
                terms: Default::default(),
                title: String::new(),
                location: String::new(),
                context: String::new(),
                project: None,
                made_with: None,
            })
        }));
        let mut made = engines(
            attune_core::transcript::MeetingId::new(),
            attune_core::language::Language::English,
            attune_core::session::Recording::New,
        )
        .unwrap();
        let packet = AudioPacket {
            kind: attune_core::engine::AudioKind::Mixed,
            start: StreamTime::ZERO,
            sample_rate: 16_000,
            samples: std::sync::Arc::from(vec![0.0; 160]),
        };
        let attune_core::session::Recognizers::Microphone(speech) = &mut made.speech else {
            panic!("the history's meeting is a room");
        };
        let mut events: Vec<EngineEvent> = Vec::new();
        events.extend(
            made.speaker
                .feed(&packet)
                .unwrap()
                .into_iter()
                .map(EngineEvent::Speaker),
        );
        events.extend(
            speech
                .feed(&packet)
                .unwrap()
                .into_iter()
                .map(EngineEvent::Speech),
        );
        // The history goes only once.
        assert!(speech.feed(&packet).unwrap().is_empty());

        let mut session = Session::recording();
        session.replay(&events);
        session.finish();
        let passages = session.snapshot().passages;
        assert_eq!(passages.len(), 21, "{passages:?}");
        let live = &passages[20];
        assert_eq!(live.text(), "live");
        assert_eq!(live.start, StreamTime::ZERO + shift);
        assert!(passages[19].end < live.start - Duration::from_secs(3));
    }

    #[test]
    fn input_latency_counts_movements_an_input_started_and_whether_they_waited() {
        let frame = |started: f64, offset: f64, input: Option<f64>| FrameRecord {
            t: started + 1.0,
            started_ms: Some(started),
            target_ms: Some(started + 10.0),
            offset: Some(offset),
            input_ms: input,
            ..Default::default()
        };
        let frames = [
            frame(0.0, 100.0, None),
            // Following new words: moves with no input.
            frame(8.3, 110.0, None),
            frame(16.7, 110.0, None),
            // A scroll at 20 ms moves the next frame begun after it.
            frame(25.0, 90.0, Some(20.0)),
            frame(33.3, 80.0, Some(20.0)),
            frame(41.7, 80.0, Some(20.0)),
            // A click at 45 ms: the next frame stays, the one after moves.
            frame(50.0, 80.0, Some(45.0)),
            frame(58.3, 200.0, Some(45.0)),
        ];
        let latency = InputLatency::from_frames(&frames);
        assert_eq!((latency.movements, latency.on_next_frame), (2, 1));
        assert_eq!(latency.ms.p50, 15.0);
        assert!((latency.ms.worst - 23.3).abs() < 1e-9, "{latency}");
    }

    fn frames_at(times: &[f64]) -> Vec<FrameRecord> {
        times
            .iter()
            .map(|&t| FrameRecord {
                target_ms: Some(t),
                t,
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn report_counts_refreshes_missed_between_frames() {
        // 120 Hz: 8.33 ms apart, with one 25 ms gap (two refreshes missed).
        let frames = frames_at(&[0.0, 8.333, 16.667, 41.667, 50.0]);
        let report = Report::from_frames(&frames, 120.0);
        assert_eq!(report.measure, Measure::TargetInterval);
        assert_eq!(report.dropped, 2);
        assert!((report.frame_ms.worst - 25.0).abs() < 1e-6);
        assert!(!report.meets_gate());
    }

    #[test]
    fn report_ignores_the_idle_gap_before_an_unpaced_frame() {
        let mut frames = frames_at(&[0.0, 8.333, 16.667]);
        // The window rested, then drew at once on input: no display-link target.
        frames.push(FrameRecord {
            t: 300.0,
            ..Default::default()
        });
        frames.extend(frames_at(&[308.333, 316.667]));
        let report = Report::from_frames(&frames, 120.0);
        assert_eq!(report.dropped, 0, "{report}");
        assert!(report.meets_gate());
    }

    #[test]
    fn report_infers_a_faster_display_from_its_intervals() {
        let times: Vec<f64> = (0..100).map(|i| f64::from(i) * 1_000.0 / 144.0).collect();
        let report = Report::from_frames(&frames_at(&times), 60.0);
        assert_eq!(report.refresh_hz, 144.0);
        assert_eq!(report.dropped, 0);
    }

    #[test]
    fn report_of_an_even_cadence_meets_the_gate() {
        let times: Vec<f64> = (0..240).map(|i| f64::from(i) * 1_000.0 / 120.0).collect();
        let report = Report::from_frames(&frames_at(&times), 120.0);
        assert_eq!(report.dropped, 0);
        assert!(report.meets_gate(), "{report}");
    }

    #[test]
    fn report_prefers_present_intervals_from_a_rune_trace() {
        let (header, frames) = parse_log(
            r#"{"hz": 120, "clock": "native", "platform": "rune"}
{"t": 1.0, "n": 1, "target_ms": 8.3, "present_ms": 9.0}
{"t": 9.4, "n": 1, "target_ms": 16.7, "present_ms": 17.3, "present_dt_ms": 8.3}
{"t": 30.1, "n": 1, "target_ms": 33.3, "present_ms": 34.0, "present_dt_ms": 16.7}"#,
        )
        .unwrap();
        assert_eq!(header.hz, 120.0);
        let report = Report::from_frames(&frames, header.hz);
        assert_eq!(report.measure, Measure::PresentedInterval);
        assert_eq!((report.frames, report.dropped), (3, 1));
    }

    #[test]
    fn spread_uses_nearest_rank() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        let spread = Spread::of(&values);
        assert_eq!(
            (spread.p50, spread.p95, spread.p99, spread.worst),
            (50.0, 95.0, 99.0, 100.0)
        );
    }

    #[test]
    fn cpu_report_counts_frames_over_budget() {
        let report = Report::from_cpu(&[2.0, 3.0, 9.0, 4.0], 120.0);
        assert_eq!(report.dropped, 1);
        assert_eq!(report.frame_ms.worst, 9.0);
        assert!(!report.meets_gate());
        assert!(Report::from_cpu(&[2.0, 3.0, 8.0], 120.0).meets_gate());
    }
}
