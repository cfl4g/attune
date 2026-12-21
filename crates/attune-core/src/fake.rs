//! Fake engines for tests, replays and the placeholder screen. No real
//! capture, speech or diarization: the audio is silence and the words come
//! from a script of [`TimedEvent`]s, released as the audio passes their time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::clock::Clock;
use crate::engine::{
    AudioKind, AudioPacket, AudioSource, Diarizer, EngineError, EngineEvent, PacketSink,
    SpeakerEvent, SpeechEvent, SpeechRecognizer, TimedEvent,
};
use crate::time::StreamTime;
use crate::transcript::{SpeakerId, SpeakerRemap, SpeakerSegment, Word};

/// The fake source's sample rate.
pub const SAMPLE_RATE: u32 = 16_000;

/// How fast a [`FakeAudioSource`] delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// 10 ms packets on the clock, as a device delivers them.
    RealTime,
    /// 100 ms packets as fast as the queues take them, for tests: it waits
    /// for room rather than miss a packet, so a slow worker still hears all
    /// of the audio.
    Burst,
}

/// Silence, stamped on the stream clock.
pub struct FakeAudioSource {
    pace: Pace,
    clock: Arc<dyn Clock>,
    /// Where delivery stops for good.
    duration: StreamTime,
    /// Where the next packet starts, kept across stop and start.
    position: Arc<AtomicU64>,
    /// The one track it sends: the microphone unless told otherwise.
    track: AudioKind,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl FakeAudioSource {
    pub fn new(pace: Pace, clock: Arc<dyn Clock>) -> Self {
        let duration = match pace {
            Pace::RealTime => StreamTime::from_millis(4 * 3_600 * 1_000),
            Pace::Burst => StreamTime::from_millis(10_000),
        };
        FakeAudioSource {
            pace,
            clock,
            duration,
            position: Arc::new(AtomicU64::new(0)),
            track: AudioKind::Microphone,
            running: None,
        }
    }

    /// Sends `track`'s packets instead of the microphone's: the system
    /// audio recorded without a microphone.
    pub fn track(mut self, track: AudioKind) -> Self {
        self.track = track;
        self
    }

    /// Stops delivering once the stream reaches `duration`.
    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = StreamTime::ZERO + duration;
        self
    }
}

impl AudioSource for FakeAudioSource {
    fn start(&mut self, sink: PacketSink) -> Result<(), EngineError> {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        let (pace, clock, duration, position, track) = (
            self.pace,
            self.clock.clone(),
            self.duration,
            self.position.clone(),
            self.track,
        );
        let stopping = stop.clone();
        let thread = thread::Builder::new()
            .name("attune-fake-audio".into())
            .spawn(move || {
                let packet_ms = if pace == Pace::RealTime { 10 } else { 100 };
                let samples: Arc<[f32]> =
                    Arc::from(vec![0.0; (SAMPLE_RATE as usize) * packet_ms / 1_000]);
                let began = clock.now();
                let first = position.load(Ordering::Acquire);
                while !stopping.load(Ordering::Acquire) {
                    let start = StreamTime::from_micros(position.load(Ordering::Acquire));
                    if start >= duration {
                        break;
                    }
                    let packet = AudioPacket {
                        kind: track,
                        start,
                        sample_rate: SAMPLE_RATE,
                        samples: samples.clone(),
                    };
                    let end = packet.end();
                    if pace == Pace::RealTime {
                        // Deliver when the packet's last sample is due, as a device does.
                        let due = began + end.since(StreamTime::from_micros(first));
                        let now = clock.now();
                        if due > now {
                            clock.sleep(due - now);
                        }
                    }
                    match pace {
                        Pace::RealTime => sink.send(packet),
                        Pace::Burst => sink.send_waiting(packet),
                    }
                    position.store(end.as_micros(), Ordering::Release);
                }
            })
            .map_err(|error| EngineError(format!("could not start fake audio: {error}")))?;
        self.running = Some((stop, thread));
        Ok(())
    }

    fn stop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            stop.store(true, Ordering::Release);
            // A panicked fake has nothing left to stop; its panic already printed.
            drop(thread.join());
        }
    }
}

impl Drop for FakeAudioSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An engine that plays back recorded decisions: each event is released by
/// the first packet that reaches its time, and `flush` releases the rest.
#[derive(Clone, Debug)]
pub struct Scripted<E> {
    events: Vec<(StreamTime, E)>,
    next: usize,
    prepare_error: Option<String>,
}

impl<E: Clone> Scripted<E> {
    fn new(mut events: Vec<(StreamTime, E)>) -> Self {
        events.sort_by_key(|(at, _)| *at);
        Scripted {
            events,
            next: 0,
            prepare_error: None,
        }
    }

    /// Makes `prepare` fail with `reason`, as a missing model would.
    pub fn failing_prepare(mut self, reason: &str) -> Self {
        self.prepare_error = Some(reason.into());
        self
    }

    fn prepare(&self) -> Result<(), EngineError> {
        match &self.prepare_error {
            Some(reason) => Err(EngineError(reason.clone())),
            None => Ok(()),
        }
    }

    fn until(&mut self, time: StreamTime) -> Vec<E> {
        let from = self.next;
        while self.next < self.events.len() && self.events[self.next].0 <= time {
            self.next += 1;
        }
        self.events[from..self.next]
            .iter()
            .map(|(_, e)| e.clone())
            .collect()
    }

    fn rest(&mut self) -> Vec<E> {
        let from = self.next;
        self.next = self.events.len();
        self.events[from..].iter().map(|(_, e)| e.clone()).collect()
    }
}

impl Scripted<SpeechEvent> {
    /// The speech events of a recording.
    pub fn speech(events: &[TimedEvent]) -> Self {
        Self::new(
            events
                .iter()
                .filter_map(|e| match &e.event {
                    EngineEvent::Speech(speech) => Some((e.at, speech.clone())),
                    EngineEvent::Speaker(_) => None,
                })
                .collect(),
        )
    }
}

impl Scripted<SpeakerEvent> {
    /// The speaker events of a recording.
    pub fn speaker(events: &[TimedEvent]) -> Self {
        Self::new(
            events
                .iter()
                .filter_map(|e| match &e.event {
                    EngineEvent::Speaker(speaker) => Some((e.at, speaker.clone())),
                    EngineEvent::Speech(_) => None,
                })
                .collect(),
        )
    }
}

impl SpeechRecognizer for Scripted<SpeechEvent> {
    fn prepare(&mut self) -> Result<(), EngineError> {
        Scripted::prepare(self)
    }
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError> {
        Ok(self.until(packet.end()))
    }
    fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError> {
        Ok(self.rest())
    }
}

impl Diarizer for Scripted<SpeakerEvent> {
    fn prepare(&mut self) -> Result<(), EngineError> {
        Scripted::prepare(self)
    }
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeakerEvent>, EngineError> {
        Ok(self.until(packet.end()))
    }
    fn flush(&mut self) -> Result<Vec<SpeakerEvent>, EngineError> {
        Ok(self.rest())
    }
}

/// Invented words for synthetic meetings. No real meeting text.
const VOCABULARY: &[&str] = &[
    "the", "plan", "for", "next", "week", "is", "to", "ship", "a", "first", "build", "we",
    "should", "check", "numbers", "again", "before", "review", "that", "sounds", "right", "and",
    "then", "move", "on", "agenda", "item", "two", "budget", "looks", "fine", "timeline", "is",
    "tight", "maybe", "split", "work", "between", "teams", "design", "notes", "are", "ready",
    "today",
];

/// A deterministic synthetic meeting of `passages` passages by four
/// speakers: for each, a speaker segment, a draft halfway, then the final
/// words. Feeds the placeholder screen, the long-transcript scene and the
/// frame probe.
pub fn synthetic_meeting(passages: usize) -> Vec<TimedEvent> {
    let mut random = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move |bound: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % bound
    };
    let mut events = Vec::with_capacity(passages * 3);
    let mut at = StreamTime::from_millis(300);
    let mut speaker = 0;
    for _ in 0..passages {
        speaker = (speaker + 1 + next(3) as u32) % 4;
        let count = 6 + next(18) as usize;
        let start = at;
        let mut words = Vec::with_capacity(count);
        for index in 0..count {
            let text = VOCABULARY[next(VOCABULARY.len() as u64) as usize];
            let mut text = text.to_string();
            if index == 0 {
                capitalize(&mut text);
            }
            if index + 1 == count {
                text.push('.');
            }
            let word_start = at;
            at = at + Duration::from_millis(280 + next(120));
            words.push(Word::new(text, word_start, at));
            at = at + Duration::from_millis(40);
        }
        let end = at;
        let segment = SpeakerSegment {
            speaker: SpeakerId(speaker),
            start,
            end,
        };
        let half = &words[..count / 2];
        events.push(TimedEvent {
            at: half.last().map_or(start, |w| w.end),
            event: EngineEvent::Speech(SpeechEvent::Partial(half.to_vec())),
        });
        events.push(TimedEvent {
            at: end,
            event: EngineEvent::Speaker(SpeakerEvent::Segments {
                closed: vec![segment],
                open: vec![],
            }),
        });
        events.push(TimedEvent {
            at: end + Duration::from_millis(200),
            event: EngineEvent::Speech(SpeechEvent::Final(words)),
        });
        at = at + Duration::from_millis(800);
    }
    events
}

/// How often a streaming recognizer and diarizer report while someone
/// speaks: Parakeet's 560 ms windows (the plan's speech worker).
const LIVE_WINDOW: Duration = Duration::from_millis(560);

/// A deterministic synthetic meeting about `length` long, reported the way
/// live engines report it rather than one final per passage: while someone
/// speaks, a partial and an open speaker segment every 560 ms window; at the
/// end of an utterance its final words, then its closed segment; now and
/// then a correction of an earlier word (as long or two words for one), a
/// pause over 0.6 s inside an utterance, a pause over 3 s between them, and
/// about every 20 minutes a voice the diarizer first hears as a new speaker
/// and remaps a few seconds later. Four speakers. Invented words only.
///
/// For benchmarks and tests of long meetings.
pub fn live_meeting(length: Duration) -> Vec<TimedEvent> {
    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move |bound: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % bound
    };
    let ms = Duration::from_millis;
    let meeting_end = StreamTime::ZERO + length;
    let split_every = Duration::from_secs(20 * 60);
    let mut next_split = StreamTime::ZERO + split_every;
    let mut split_label = 10;
    let mut events = Vec::new();
    let mut push = |at: StreamTime, event: EngineEvent| events.push(TimedEvent { at, event });
    let mut at = StreamTime::from_millis(500);
    let mut speaker = 0;
    let mut earlier: Option<Word> = None;
    while at < meeting_end {
        speaker = (speaker + 1 + next(3) as u32) % 4;
        let label = if at >= next_split {
            SpeakerId(split_label)
        } else {
            SpeakerId(speaker)
        };
        let start = at;
        let count = 4 + next(20) as usize;
        let mut words = Vec::with_capacity(count);
        for index in 0..count {
            let mut text = VOCABULARY[next(VOCABULARY.len() as u64) as usize].to_string();
            if index == 0 {
                capitalize(&mut text);
            }
            if index + 1 == count {
                text.push('.');
            }
            let word_start = at;
            at = at + ms(180 + next(250));
            words.push(Word::new(text, word_start, at));
            // Now and then a pause long enough to start a new turn.
            at = at
                + if next(8) == 0 {
                    ms(700 + next(800))
                } else {
                    ms(30 + next(150))
                };
        }
        let end = words.last().map_or(start, |w| w.end);

        let mut window = start + LIVE_WINDOW;
        while window < end + LIVE_WINDOW {
            let heard = window.min(end);
            let segment = SpeakerSegment {
                speaker: label,
                start,
                end: heard,
            };
            push(
                window,
                EngineEvent::Speaker(SpeakerEvent::Segments {
                    closed: vec![],
                    open: vec![segment],
                }),
            );
            let draft: Vec<Word> = words.iter().filter(|w| w.end <= heard).cloned().collect();
            push(
                window + ms(100),
                EngineEvent::Speech(SpeechEvent::Partial(draft)),
            );
            window = window + LIVE_WINDOW;
        }
        push(
            end + ms(300),
            EngineEvent::Speech(SpeechEvent::Final(words.clone())),
        );
        push(
            end + ms(700),
            EngineEvent::Speaker(SpeakerEvent::Segments {
                closed: vec![SpeakerSegment {
                    speaker: label,
                    start,
                    end,
                }],
                open: vec![],
            }),
        );
        if let Some(word) = earlier.take().filter(|_| next(5) == 0) {
            let text = VOCABULARY[next(VOCABULARY.len() as u64) as usize];
            let correction = if next(2) == 0 {
                vec![Word::new(text, word.start, word.end)]
            } else {
                let middle =
                    StreamTime::from_micros((word.start.as_micros() + word.end.as_micros()) / 2);
                vec![
                    Word::new(text, word.start, middle),
                    Word::new("again", middle, word.end),
                ]
            };
            push(
                end + ms(400),
                EngineEvent::Speech(SpeechEvent::Final(correction)),
            );
        }
        earlier = words.get(count / 2).cloned();
        if label != SpeakerId(speaker) {
            push(
                end + ms(5_000),
                EngineEvent::Speaker(SpeakerEvent::Remap(SpeakerRemap {
                    from: label,
                    into: SpeakerId(speaker),
                })),
            );
            split_label += 1;
            next_split = next_split + split_every;
        }
        at = end
            + if next(6) == 0 {
                ms(3_200 + next(2_000))
            } else {
                ms(150 + next(1_200))
            };
    }
    events.sort_by_key(|e| e.at);
    events
}

fn capitalize(text: &mut String) {
    if let Some(first) = text.get(..1) {
        let upper = first.to_uppercase();
        text.replace_range(..1, &upper);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::ledger::TranscriptLedger;
    use std::sync::mpsc::{Receiver, sync_channel};

    fn receive(packets: &Receiver<AudioPacket>) -> AudioPacket {
        packets.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    #[test]
    fn synthetic_meeting_gives_one_passage_per_turn_in_order() {
        let events = synthetic_meeting(50);
        let mut ledger = TranscriptLedger::new();
        ledger.apply_all(events.iter().map(|e| &e.event));
        let passages = ledger.passages();
        assert_eq!(passages.len(), 50);
        assert!(passages.windows(2).all(|p| p[0].end <= p[1].start));
        assert!(
            passages
                .iter()
                .all(|p| !p.is_draft() && p.speaker.is_some())
        );
        assert_eq!(synthetic_meeting(50), events, "the same meeting every time");
    }

    #[test]
    fn live_meeting_reports_as_live_engines_do_and_is_the_same_every_time() {
        let length = Duration::from_secs(30 * 60);
        let events = live_meeting(length);
        assert_eq!(live_meeting(length), events);
        assert!(events.windows(2).all(|e| e[0].at <= e[1].at));
        let count =
            |kind: fn(&EngineEvent) -> bool| events.iter().filter(|e| kind(&e.event)).count();
        assert!(count(|e| matches!(e, EngineEvent::Speech(SpeechEvent::Partial(_)))) > 1_000);
        assert!(count(|e| matches!(e, EngineEvent::Speaker(SpeakerEvent::Remap(_)))) >= 1);
        let mut ledger = TranscriptLedger::new();
        ledger.apply_all(events.iter().map(|e| &e.event));
        ledger.finalize_drafts();
        let passages = ledger.passages();
        assert!(passages.len() > 100);
        assert!(passages.iter().all(|p| !p.is_draft()));
        assert!(
            passages.iter().all(|p| p.speaker.is_some_and(|s| s.0 < 4)),
            "every voice the diarizer first heard as new was remapped"
        );
        let last = passages.last().unwrap().end;
        assert!(
            last >= StreamTime::ZERO + length
                && last < StreamTime::ZERO + length + Duration::from_secs(30)
        );
    }

    #[test]
    fn scripted_engine_releases_events_as_audio_passes_them() {
        let events = synthetic_meeting(2);
        let mut speech = Scripted::speech(&events);
        let packet = |start_ms: u64| AudioPacket {
            kind: AudioKind::Microphone,
            start: StreamTime::from_millis(start_ms),
            sample_rate: SAMPLE_RATE,
            samples: Arc::from(vec![0.0; 1_600]),
        };
        assert!(
            speech.feed(&packet(0)).unwrap().is_empty(),
            "nothing said in the first 100 ms"
        );
        let early = speech.feed(&packet(60_000)).unwrap();
        assert_eq!(early.len(), 4, "two partials and two finals by a minute in");
        assert!(speech.flush().unwrap().is_empty());
    }

    #[test]
    fn fake_audio_keeps_stream_time_across_stop_and_start() {
        let clock = Arc::new(ManualClock::new());
        let mut source =
            FakeAudioSource::new(Pace::Burst, clock).duration(Duration::from_millis(500));
        let (sender, packets) = sync_channel(64);
        source.start(PacketSink::new(vec![sender.clone()])).unwrap();
        source.stop();
        source.start(PacketSink::new(vec![sender])).unwrap();
        let starts: Vec<_> = (0..5).map(|_| receive(&packets).start).collect();
        source.stop();
        assert!(packets.try_recv().is_err(), "nothing past the duration");
        let expected: Vec<_> = (0..5).map(|i| StreamTime::from_millis(i * 100)).collect();
        assert_eq!(starts, expected, "no gap and no repeat across the pause");
    }

    #[test]
    fn fake_audio_burst_waits_for_a_slow_consumer_and_misses_nothing() {
        // A worker under load takes packets slower than a burst makes them.
        // The burst must wait for it, or the engine never hears the end of
        // the audio and a test's last words arrive only at Stop.
        let clock = Arc::new(ManualClock::new());
        let mut source = FakeAudioSource::new(Pace::Burst, clock).duration(Duration::from_secs(1));
        let (sender, packets) = sync_channel(2);
        let sink = PacketSink::new(vec![sender]);
        source.start(sink.clone()).unwrap();
        let mut starts = Vec::new();
        while let Ok(packet) = packets.recv_timeout(Duration::from_millis(500)) {
            starts.push(packet.start);
            thread::sleep(Duration::from_millis(20));
        }
        source.stop();
        assert_eq!(sink.missed(), 0);
        let expected: Vec<_> = (0..10).map(|i| StreamTime::from_millis(i * 100)).collect();
        assert_eq!(starts, expected, "every packet of the second arrives");
    }

    #[test]
    fn fake_audio_real_time_waits_on_its_clock() {
        let clock = Arc::new(ManualClock::new());
        let mut source =
            FakeAudioSource::new(Pace::RealTime, clock.clone()).duration(Duration::from_millis(50));
        let (sender, packets) = sync_channel(64);
        source.start(PacketSink::new(vec![sender])).unwrap();
        for _ in 0..5 {
            receive(&packets);
        }
        source.stop();
        assert_eq!(
            clock.elapsed(),
            Duration::from_millis(50),
            "paced by the clock it was given"
        );
    }
}
