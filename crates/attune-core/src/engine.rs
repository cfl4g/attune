//! The contracts between the session and its engines: audio sources,
//! the speech recognizer and the diarizer.
//!
//! Each engine runs on a thread of its own that owns it and feeds it audio in
//! order (Hex's `src/transcription/engine.rs` owns its model the same way).
//! The traits are synchronous: `feed` takes one packet and returns what the
//! engine decided, so an engine is a plain value that tests drive directly.
//! The session's owner thread (`session::spawn`) does the threading.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};

use serde::{Deserialize, Serialize};

use crate::time::StreamTime;
use crate::transcript::{SpeakerRemap, SpeakerSegment, Word};

/// Which track a packet belongs to.
///
/// A call is two tracks, as Hex records one (`src/meeting/capture.rs`,
/// anomalyco/hex@e8cbeb9): the microphone (the person at this computer) and
/// the system audio (the other side). Capture sends each 10 ms window as one
/// packet per track, all with the same start and length, the microphone's
/// first, in this order; a track whose device gave nothing for a stretch is
/// silence there, so the tracks always line up. A meeting with only the
/// microphone has only its track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioKind {
    Microphone,
    /// What the Mac plays: the other side of a call.
    System,
    /// A window's tracks summed into one packet,
    /// for a consumer that takes one stream: capture sends it only when
    /// asked to mix (`attune_audio::Capture::mixed`).
    Mixed,
}

/// A run of mono PCM samples and where it starts in stream time.
///
/// Sources mix to mono before sending, as Hex's capture does. Samples are
/// shared, so one packet reaches every consumer without a copy.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioPacket {
    pub kind: AudioKind,
    pub start: StreamTime,
    pub sample_rate: u32,
    pub samples: Arc<[f32]>,
}

impl AudioPacket {
    /// Where the packet's last sample ends.
    pub fn end(&self) -> StreamTime {
        self.start
            .after_samples(self.samples.len(), self.sample_rate)
    }
}

/// Where a source sends its packets: one bounded queue per consumer (speech
/// worker, speaker worker, and in wave 1 the audio writer).
///
/// Sending never blocks. A consumer whose queue is full misses the packet and
/// the miss is counted, so a slow model can never stall capture (the plan's
/// "capture supervisors are never blocked by anything downstream"). Cloning a
/// sink shares its queues and its count. When every clone is dropped the
/// queues close, which tells the workers the audio has ended.
#[derive(Clone, Debug)]
pub struct PacketSink {
    consumers: Vec<SyncSender<AudioPacket>>,
    missed: Arc<AtomicU64>,
}

impl PacketSink {
    pub fn new(consumers: Vec<SyncSender<AudioPacket>>) -> Self {
        PacketSink {
            consumers,
            missed: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Offers `packet` to every consumer without waiting.
    pub fn send(&self, packet: AudioPacket) {
        for consumer in &self.consumers {
            match consumer.try_send(packet.clone()) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                Err(TrySendError::Full(_)) => {
                    self.missed.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    /// Gives `packet` to every consumer, waiting for room in each queue.
    /// Only for fake sources that run faster than real time
    /// ([`crate::fake::Pace::Burst`]): real capture must never wait.
    pub(crate) fn send_waiting(&self, packet: AudioPacket) {
        for consumer in &self.consumers {
            // A consumer that has gone needs nothing more.
            consumer.send(packet.clone()).ok();
        }
    }

    /// Packets a consumer missed because its queue was full.
    pub fn missed(&self) -> u64 {
        self.missed.load(Ordering::Relaxed)
    }
}

/// Why an engine could not do what was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineError(pub String);

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EngineError {}

/// Produces timestamped audio: a microphone, the system's output, a WAV
/// fixture, or a fake.
///
/// A source delivers from a thread it owns. Stream time continues across
/// `stop` and `start`: a paused meeting has no gap on the stream clock.
pub trait AudioSource: Send {
    /// Starts delivering packets to `sink`. Calling it while running replaces
    /// the sink.
    fn start(&mut self, sink: PacketSink) -> Result<(), EngineError>;
    /// Stops delivering and drops the source's sink. No packet arrives after
    /// it returns. Calling it while stopped does nothing.
    fn stop(&mut self);
}

/// What a speech recognizer decides about the audio so far.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeechEvent {
    /// The live hypothesis for audio not yet final. It replaces the previous
    /// partial whole: words missing from it are gone.
    Partial(Vec<Word>),
    /// Committed words. Each replaces every earlier word, draft or final,
    /// whose time it overlaps. A correction of committed text is a final
    /// over the same time (a word returning with the same start replaces
    /// the shorter one).
    Final(Vec<Word>),
    /// The audio from `from` to `to` heard again (live refinement, Danish):
    /// every word, draft or final, whose middle lies in it is removed, and
    /// `words` are added as a final, so even a draft word the new words do
    /// not overlap goes.
    Replace {
        from: StreamTime,
        to: StreamTime,
        words: Vec<Word>,
    },
}

/// A streaming recognizer: audio in, words with timings out.
pub trait SpeechRecognizer: Send {
    /// Loads and warms the model, so the first words of a meeting don't wait
    /// on it. The session calls it before capture starts.
    fn prepare(&mut self) -> Result<(), EngineError>;
    /// Takes the next packet, in stream order, and returns any new decisions.
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError>;
    /// The audio has ended: makes everything final and returns it.
    fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError>;
}

/// What a diarizer decides about who spoke when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeakerEvent {
    /// Speech that has ended (`closed`), and speech still going on up to the
    /// diarizer's latest frame (`open`). Open segments replace the previous
    /// update's open segments; closed ones are added. Without open segments a
    /// new speaker's words would go to the previous one until they pause.
    Segments {
        #[serde(default)]
        closed: Vec<SpeakerSegment>,
        #[serde(default)]
        open: Vec<SpeakerSegment>,
    },
    /// A later finding that two IDs are one voice.
    Remap(SpeakerRemap),
    /// Speakers decided again for the earlier audio: `segments` replace
    /// every segment, closed or open, before `until`. A segment that crosses
    /// `until` keeps its part after it, and the part of a new segment after
    /// `until` is dropped. A
    /// diarizer that re-runs over the meeting so far sends it, and the final
    /// pass replaces the whole meeting's speakers with it.
    History {
        segments: Vec<SpeakerSegment>,
        until: StreamTime,
    },
}

/// A streaming diarizer: audio in, speaker segments, remaps and history out.
pub trait Diarizer: Send {
    /// Loads and warms the model. Today's Attune stalls 4.4 s on its first
    /// diarization step two seconds into a meeting; preparing first avoids it.
    fn prepare(&mut self) -> Result<(), EngineError>;
    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeakerEvent>, EngineError>;
    fn flush(&mut self) -> Result<Vec<SpeakerEvent>, EngineError>;
}

/// Any engine's decision, as the session receives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineEvent {
    Speech(SpeechEvent),
    Speaker(SpeakerEvent),
}

/// An engine event and the stream time it was decided at: one line of a
/// recorded event file (JSON Lines), which replay tests and the fake engines
/// play back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimedEvent {
    pub at: StreamTime,
    #[serde(flatten)]
    pub event: EngineEvent,
}

/// Reads a recorded event file: one [`TimedEvent`] per line, blank lines and
/// lines starting with `#` skipped. Errors name the line.
pub fn parse_events(text: &str) -> Result<Vec<TimedEvent>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|error| format!("line {}: {error}", index + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::SpeakerId;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn packet_sink_counts_a_full_queue_and_never_blocks() {
        let (fast, fast_rx) = sync_channel(4);
        let (slow, _slow_rx) = sync_channel(1);
        let sink = PacketSink::new(vec![fast, slow]);
        let packet = AudioPacket {
            kind: AudioKind::Microphone,
            start: StreamTime::ZERO,
            sample_rate: 16_000,
            samples: Arc::from(vec![0.0; 160]),
        };
        for _ in 0..3 {
            sink.send(packet.clone());
        }
        assert_eq!(
            fast_rx.try_iter().count(),
            3,
            "the fast consumer got every packet"
        );
        assert_eq!(sink.missed(), 2, "the slow consumer missed two");
    }

    #[test]
    fn audio_packet_end_follows_its_samples() {
        let packet = AudioPacket {
            kind: AudioKind::System,
            start: StreamTime::from_millis(500),
            sample_rate: 16_000,
            samples: Arc::from(vec![0.0; 1_600]),
        };
        assert_eq!(packet.end(), StreamTime::from_millis(600));
    }

    #[test]
    fn parse_events_reads_recorded_lines() {
        let events = parse_events(
            r#"# a comment
{"at": 1.0, "speech": {"final": [{"text": "ALPHA", "start": 0.5, "end": 0.9}]}}

{"at": 1.2, "speaker": {"remap": {"from": 1, "into": 0}}}"#,
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].event,
            EngineEvent::Speech(SpeechEvent::Final(vec![Word::new(
                "ALPHA",
                StreamTime::from_millis(500),
                StreamTime::from_millis(900)
            )]))
        );
        assert_eq!(
            events[1].event,
            EngineEvent::Speaker(SpeakerEvent::Remap(SpeakerRemap {
                from: SpeakerId(1),
                into: SpeakerId(0)
            }))
        );
    }

    #[test]
    fn parse_events_names_the_bad_line() {
        let error = parse_events("{\"at\": 1.0, \"speech\": {\"final\": []}}\n{oops").unwrap_err();
        assert!(error.starts_with("line 2:"), "{error}");
    }
}
