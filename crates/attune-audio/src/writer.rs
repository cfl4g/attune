//! The audio writer: saves the captured stream to a WAV file as it arrives,
//! on its own thread, so a crash never loses a recording.
//!
//! As Hex's meeting writer (`write_tracks` in `src/meeting.rs`,
//! anomalyco/hex@e8cbeb9): 32-bit float WAV, the file readable only by its
//! owner, synced to disk when it is finished, a missed stretch padded with
//! silence so the file stays on the stream's timeline. Where Hex writes each
//! track to a file of its own (`microphone.wav`, `system.wav`), this writes
//! one file with a channel per track, the microphone's first (a recording
//! of the system audio alone is its one channel): the tracks stay
//! lined up sample for sample, the meeting keeps one recording, and a reader
//! that mixes channels to mono (the final pass's) still hears the whole
//! meeting. Beyond Hex, the WAV header is brought up to date whenever the
//! queue runs empty, so the file on disk is always a complete WAV of
//! everything written so far. It refuses to overwrite an existing file. A
//! saved meeting that is
//! continued has its recording continued instead ([`AudioWriter::resume`]):
//! the new windows follow the old samples in the same file, in its channel
//! layout. The meeting package
//! (`attune_core::store`) decides where the file lives.

use std::fs::{File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};

use attune_core::engine::{AudioKind, AudioPacket, EngineError};
use attune_core::time::StreamTime;

use crate::SAMPLE_RATE;

/// Windows the writer's queue holds: about 10 s of 10 ms windows, so a slow
/// disk has time to catch up before anything is missed.
const QUEUE: usize = 1_024;

enum Message {
    /// One window: a packet per track, all with the same start.
    Window(Vec<AudioPacket>),
    /// Answers once everything before it is on disk.
    Flush(SyncSender<Result<(), EngineError>>),
}

/// What a finished recording holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub path: PathBuf,
    /// Samples in each channel, at 16 kHz.
    pub samples: u64,
    /// Of those, silence written where windows were missed.
    pub padded: u64,
}

/// Writes one recording. Dropping it without [`AudioWriter::finish`] still
/// finishes the file, but its errors go unreported.
pub struct AudioWriter {
    queue: WriterQueue,
    thread: Option<JoinHandle<Result<Recorded, EngineError>>>,
}

/// Where packets go to be written; capture holds one. Writing never waits.
#[derive(Clone)]
pub struct WriterQueue {
    sender: SyncSender<Message>,
    missed: Arc<AtomicU64>,
}

impl WriterQueue {
    /// Queues one window: a packet per channel, in channel order, all with
    /// the same start and length. A full queue misses it; the file gets
    /// silence there.
    pub fn write(&self, window: Vec<AudioPacket>) {
        match self.sender.try_send(Message::Window(window)) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                self.missed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl AudioWriter {
    /// Creates `path`, a recording of `channels` tracks, and starts the
    /// writer thread. Fails if the file exists.
    pub fn create(path: &Path, channels: u16) -> Result<Self, EngineError> {
        let fail = |error: &dyn std::fmt::Display| {
            EngineError(format!(
                "could not create the recording {}: {error}",
                path.display()
            ))
        };
        let file = owner_only(OpenOptions::new().write(true).create_new(true))
            .open(path)
            .map_err(|error| fail(&error))?;
        let spec = hound::WavSpec {
            channels: channels.max(1),
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let wav = hound::WavWriter::new(BufWriter::new(file), spec).map_err(|e| fail(&e))?;
        Self::start(wav, path, false, &fail)
    }

    /// Continues the recording at `path`, which this writer made: new
    /// windows follow its samples. Returns where it ends, which is where the
    /// stream continues. Windows of other tracks than its channels are fit
    /// to them: a one-channel file takes them summed, and in a file of two
    /// each track goes to its own channel (the microphone's first) and a
    /// channel without a track gets silence. Fails if the file is missing or not such a
    /// recording.
    pub fn resume(path: &Path) -> Result<(Self, StreamTime), EngineError> {
        let fail = |error: &dyn std::fmt::Display| {
            EngineError(format!(
                "could not continue the recording {}: {error}",
                path.display()
            ))
        };
        let wav = hound::WavWriter::append(path).map_err(|e| fail(&e))?;
        let spec = wav.spec();
        if spec.sample_rate != SAMPLE_RATE || spec.sample_format != hound::SampleFormat::Float {
            return Err(fail(&"it is not a 16 kHz float recording"));
        }
        let samples = u64::from(wav.duration());
        let end = StreamTime::from_micros(samples * 1_000_000 / u64::from(SAMPLE_RATE));
        let writer = Self::start(wav, path, true, &fail)?;
        Ok((writer, end))
    }

    fn start(
        wav: Wav,
        path: &Path,
        fit: bool,
        fail: &dyn Fn(&dyn std::fmt::Display) -> EngineError,
    ) -> Result<Self, EngineError> {
        let (sender, messages) = mpsc::sync_channel(QUEUE);
        let path = path.to_path_buf();
        let thread = thread::Builder::new()
            .name("attune-audio-writer".into())
            .spawn(move || write(wav, path, fit, &messages))
            .map_err(|error| fail(&error))?;
        Ok(AudioWriter {
            queue: WriterQueue {
                sender,
                missed: Arc::new(AtomicU64::new(0)),
            },
            thread: Some(thread),
        })
    }

    pub fn queue(&self) -> WriterQueue {
        self.queue.clone()
    }

    /// Windows the queue was too full to take.
    pub fn missed(&self) -> u64 {
        self.queue.missed.load(Ordering::Relaxed)
    }

    /// Waits until everything queued so far is in the file and the file is
    /// on disk.
    pub fn flush(&self) -> Result<(), EngineError> {
        let (answer, answered) = mpsc::sync_channel(1);
        let gone = || EngineError("the audio writer has stopped".into());
        self.queue
            .sender
            .send(Message::Flush(answer))
            .map_err(|_| gone())?;
        answered.recv().map_err(|_| gone())?
    }

    /// Writes what is queued, completes the file and syncs it to disk. Every
    /// [`WriterQueue`] must be dropped first, or this waits for them.
    pub fn finish(mut self) -> Result<Recorded, EngineError> {
        self.close()
    }

    fn close(&mut self) -> Result<Recorded, EngineError> {
        let Some(thread) = self.thread.take() else {
            return Err(EngineError("the recording is already finished".into()));
        };
        // Dropping our sender ends the thread's queue once the clones are gone.
        let (closed, _) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.queue.sender, closed));
        thread
            .join()
            .map_err(|_| EngineError("the audio writer panicked".into()))?
    }
}

impl Drop for AudioWriter {
    fn drop(&mut self) {
        if self.thread.is_some() {
            // Nobody is left to tell; the file is still completed.
            drop(self.close());
        }
    }
}

#[cfg(unix)]
fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600)
}

#[cfg(not(unix))]
fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    options
}

type Wav = hound::WavWriter<BufWriter<File>>;

/// The writer thread.
fn write(
    mut wav: Wav,
    path: PathBuf,
    fit: bool,
    messages: &Receiver<Message>,
) -> Result<Recorded, EngineError> {
    let fail = |error: &dyn std::fmt::Display| {
        EngineError(format!(
            "could not write the recording {}: {error}",
            path.display()
        ))
    };
    // A continued recording's samples so far are on the timeline already.
    let mut recorded = Recorded {
        path: path.clone(),
        samples: u64::from(wav.duration()),
        padded: 0,
    };
    // The first failure; later packets are dropped and every flush reports it.
    let mut failure: Option<EngineError> = None;
    let mut dirty = false;
    loop {
        let message = match messages.try_recv() {
            Ok(message) => message,
            Err(TryRecvError::Empty) => {
                // Caught up: bring the header up to date, so the file on disk
                // is a whole WAV if the app dies now.
                if dirty
                    && failure.is_none()
                    && let Err(error) = wav.flush()
                {
                    failure = Some(fail(&error));
                }
                match messages.recv() {
                    Ok(message) => message,
                    Err(_) => break,
                }
            }
            Err(TryRecvError::Disconnected) => break,
        };
        match message {
            Message::Window(window) => {
                if failure.is_none()
                    && let Err(error) = append(&mut wav, &mut recorded, &window, fit)
                {
                    failure = Some(fail(&error));
                }
                dirty = true;
            }
            Message::Flush(answer) => {
                if failure.is_none()
                    && let Err(error) = wav.flush().map_err(|e| fail(&e)).and_then(|()| sync(&path))
                {
                    failure = Some(error);
                }
                dirty = false;
                answer.send(failure.clone().map_or(Ok(()), Err)).ok();
            }
        }
    }
    if let Some(failure) = failure {
        return Err(failure);
    }
    wav.finalize().map_err(|error| fail(&error))?;
    sync(&path)?;
    Ok(recorded)
}

/// Adds one window where it belongs on the stream's timeline, its tracks
/// interleaved: silence first for any windows missed before it, and nothing
/// twice. With `fit`, a window of other tracks than the file's channels is
/// fit to them (summed into one channel, or each track in its own channel
/// and silence for a missing one).
fn append(
    wav: &mut Wav,
    recorded: &mut Recorded,
    window: &[AudioPacket],
    fit: bool,
) -> Result<(), String> {
    let channels = usize::from(wav.spec().channels);
    let Some(first) = window.first() else {
        return Ok(());
    };
    if window.len() != channels && !fit {
        return Err(format!(
            "a window of {} tracks in a {channels}-channel recording",
            window.len()
        ));
    }
    for packet in window {
        if packet.sample_rate != SAMPLE_RATE {
            return Err(format!(
                "a {} Hz packet in a {SAMPLE_RATE} Hz recording",
                packet.sample_rate
            ));
        }
        if packet.start != first.start || packet.samples.len() != first.samples.len() {
            return Err("the tracks of a window do not line up".into());
        }
    }
    let start = (first.start.as_micros() * u64::from(SAMPLE_RATE) + 500_000) / 1_000_000;
    let gap = start.saturating_sub(recorded.samples);
    for _ in 0..gap * channels as u64 {
        wav.write_sample(0.0_f32).map_err(|e| e.to_string())?;
    }
    recorded.padded += gap;
    recorded.samples += gap;
    let overlap = recorded.samples.saturating_sub(start) as usize;
    for index in overlap..first.samples.len() {
        for channel in 0..channels {
            let sample = if window.len() == channels {
                window[channel].samples[index]
            } else if channels == 1 {
                window.iter().map(|packet| packet.samples[index]).sum()
            } else {
                window
                    .iter()
                    .find(|packet| track_channel(packet.kind) == channel)
                    .map_or(0.0, |packet| packet.samples[index])
            };
            wav.write_sample(sample).map_err(|e| e.to_string())?;
        }
        recorded.samples += 1;
    }
    Ok(())
}

/// The channel a track has in a recording of two: the microphone's first,
/// as capture sends them. A continued call recorded with the system audio
/// alone keeps it in its own channel.
fn track_channel(kind: AudioKind) -> usize {
    match kind {
        AudioKind::Microphone | AudioKind::Mixed => 0,
        AudioKind::System => 1,
    }
}

/// Syncs the file's data to disk (Hex's `sync_file`).
fn sync(path: &Path) -> Result<(), EngineError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| {
            EngineError(format!(
                "could not save the recording {} to disk: {error}",
                path.display()
            ))
        })
}
