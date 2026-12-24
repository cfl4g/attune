//! The speaker backend: transcribe.cpp's streaming Sortformer, with either
//! of two checkpoints ([`Checkpoint`]). A label it shows never changes.
//!
//! - [`Checkpoint::Nemotron`], Nemotron 3 Diarization (Streaming Sortformer
//!   v3), knows eight voices: the app's on a Mac. It runs live at NVIDIA's
//!   published low-latency preset (chunks of 0.72 s with 0.32 s of
//!   look-ahead), which needs a GPU to keep up; it has no published preset
//!   for the CPU.
//! - [`Checkpoint::FourVoices`], Streaming Sortformer 4-speaker v2.1, knows
//!   four: the app's on Linux and Windows, as the speaker bake-off
//!   recommends, because it has a preset the CPU keeps up with.
//! - The models are pinned by SHA-256 ([`catalog::NEMOTRON_DIAR`],
//!   [`catalog::SORTFORMER_4SPK`]) and downloaded on
//!   [`prepare`](SpeakerModel::prepare), as the speech models are.
//! - It loads on the best device ggml finds (`Backend::Auto`). The
//!   four-voice checkpoint picks its live preset by whether that device is
//!   a `Gpu` or `Igpu`: with a GPU (Metal, Vulkan) the low-latency
//!   preset, labels about 1 s after speech; on the CPU only the
//!   high-latency one, labels about 5 s after speech, because low latency
//!   needs about four cores there to keep up (the bake-off: 1,096 CPU-s for
//!   300 s of audio, against 81). The presets gave the same agreement
//!   within 5 points on every bake-off meeting.
//! - Live audio goes through transcribe.cpp's push-audio diarization stream
//!   (raw delta probabilities exposed by
//!   `vendor/patches/transcribe.cpp/0003-diarize-stream-probs.patch`): each
//!   frame (80 ms for the four-voice checkpoint, 10 ms for Nemotron) gets
//!   each voice's activity once the chunk holding it and its look-ahead have
//!   been fed, and never changes after. Live spans use Schmitt-trigger
//!   hysteresis (`ONSET = 0.58`, `OFFSET = 0.40`) and a `160 ms` minimum onset
//!   gate to suppress borderline probability ping-pong between close voices.
//! - Offline runs (the final pass) use the very-high-latency preset (30.4 s
//!   of look-ahead for both checkpoints), the cheapest per audio second, on
//!   a second session, so they can run while a
//!   live stream is open.

use std::path::PathBuf;

use attune_asr::catalog;
use attune_core::engine::EngineError;
use attune_core::time::StreamTime;
use transcribe_cpp::{
    Backend, DeviceType, DiarizeExtension, DiarizeFrames, DiarizeOptions, DiarizeSession, Model,
    ModelOptions, Nemotron3DiarDiarizeOptions, Nemotron3DiarPreset, OwnedDiarizeStream,
    SortformerDiarizeOptions, SortformerPreset,
};

use crate::SAMPLE_RATE;
use crate::model::{SpeakerModel, StreamUpdate, Voice, VoiceSpan};

/// Audio batched before crossing FFI into `transcribe_cpp::DiarizeStream`
/// (160 ms at 16 kHz, well below Sortformer's 480–720 ms chunk size). Cuts
/// FFI calls and frame reads by ~16x at 10 ms capture cadence.
const LIVE_BATCH_SAMPLES: usize = 160 * (SAMPLE_RATE as usize / 1_000);

/// Audio streamed while preparing: enough for the first chunks of either
/// live preset, so the device builds its kernels before the first meeting
/// (the speech engine prewarms the same way, `PREWARM_SAMPLES`).
const PREWARM_SAMPLES: usize = 8 * SAMPLE_RATE as usize;

/// The model the backend runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checkpoint {
    /// Streaming Sortformer 4-speaker v2.1, live at this latency.
    FourVoices(Latency),
    /// Nemotron 3 Diarization: eight voices, live at its low-latency preset.
    Nemotron,
}

impl Checkpoint {
    /// The speaker models a person can choose, in the order Settings lists
    /// them.
    pub const CHOICES: [Checkpoint; 2] =
        [Checkpoint::Nemotron, Checkpoint::FourVoices(Latency::Auto)];

    /// The name `settings.json`, a meeting's package and
    /// `ATTUNE_SPEAKER_MODEL` know it by ([`crate::MODELS`]). Never changes
    /// once released.
    pub fn id(self) -> &'static str {
        match self {
            Checkpoint::Nemotron => "nemotron",
            Checkpoint::FourVoices(_) => "sortformer",
        }
    }

    /// The choice with this [`id`](Self::id), if this build has it.
    pub fn named(id: &str) -> Option<Checkpoint> {
        Checkpoint::CHOICES.into_iter().find(|c| c.id() == id)
    }

    /// Its name as the window shows it.
    pub fn name(self) -> &'static str {
        match self {
            Checkpoint::Nemotron => "Nemotron 3",
            Checkpoint::FourVoices(_) => "Sortformer",
        }
    }

    /// How many voices it tells apart.
    pub fn voices(self) -> usize {
        match self {
            Checkpoint::Nemotron => 8,
            Checkpoint::FourVoices(_) => 4,
        }
    }

    /// Its model file.
    pub fn artifact(self) -> catalog::Artifact {
        match self {
            Checkpoint::FourVoices(_) => catalog::SORTFORMER_4SPK,
            Checkpoint::Nemotron => catalog::NEMOTRON_DIAR,
        }
    }

    /// Whether it needs a GPU to keep up with a meeting live: Nemotron has
    /// no preset the CPU keeps up with. After a meeting any device runs
    /// either, at the offline preset.
    pub fn needs_gpu_live(self) -> bool {
        self == Checkpoint::Nemotron
    }

    /// Whether this build can run it live: one that needs a GPU only on a
    /// Mac, where Metal is the GPU every build has (ADR 0006).
    pub fn runs_live_here(self) -> bool {
        !self.needs_gpu_live() || cfg!(target_os = "macos")
    }

    /// The one meetings use unless the person picks another, live and
    /// after (ADR 0006): on a Mac, where Metal runs it live, Nemotron 3,
    /// which keeps up to eight voices apart; elsewhere the four-voice
    /// Sortformer, whose high-latency preset the CPU keeps up with.
    pub fn automatic() -> Checkpoint {
        if Checkpoint::Nemotron.runs_live_here() {
            Checkpoint::Nemotron
        } else {
            Checkpoint::FourVoices(Latency::Auto)
        }
    }
}

/// When the four-voice checkpoint's live stream decides its labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Latency {
    /// By device: [`Low`](Self::Low) with a GPU, [`High`](Self::High) on
    /// the CPU only.
    Auto,
    /// Chunks of 0.48 s with 0.56 s of look-ahead.
    Low,
    /// Chunks of 9.92 s with 0.08 s of look-ahead.
    High,
}

/// What the backend loads and how.
#[derive(Clone, Debug)]
pub struct SortformerSettings {
    /// Where models are downloaded and kept; `None` for the app's folder
    /// (`ATTUNE_MODELS_DIR`, else the support directory:
    /// [`catalog::models_dir`]), found when the model loads.
    pub models_dir: Option<PathBuf>,
    /// Download the model on first use. Off, a missing model fails
    /// `prepare`.
    pub download: bool,
    pub checkpoint: Checkpoint,
}

impl SortformerSettings {
    /// The app's models folder, downloading on first use.
    pub fn app(checkpoint: Checkpoint) -> Self {
        SortformerSettings {
            models_dir: None,
            download: true,
            checkpoint,
        }
    }
}

/// transcribe.cpp's streaming Sortformer behind [`SpeakerModel`], with the
/// checkpoint its settings name.
pub struct Sortformer {
    settings: SortformerSettings,
    loaded: Option<Loaded>,
    /// True once Metal/ggml kernels were prewarmed in this process; reloading
    /// after an idle unload skips the 8 s silence burn.
    warmed: bool,
}

struct Loaded {
    live_options: DiarizeOptions,
    /// The live session while no stream is open.
    idle: Option<DiarizeSession>,
    stream: Option<Live>,
    /// The session offline runs use, allocated lazily on the first offline run
    /// so live meetings do not hold a second session's Metal/ggml scratch.
    offline: Option<DiarizeSession>,
    // Last: the sessions keep the model alive, so it goes with them.
    model: Model,
}

/// One live stream and what has been read from it.
struct Live {
    stream: OwnedDiarizeStream,
    labels: Labels,
    /// Last non-zero frame duration and speaker count reported by the stream,
    /// kept so a zero-frame flush still closes open spans with the right times.
    frame_ms: f64,
    n_speakers: usize,
    /// Samples buffered until [`LIVE_BATCH_SAMPLES`] accumulate (flushed on
    /// `finish`).
    pending: Vec<f32>,
    /// The open spans of the last read: what a feed that only adds to the
    /// batch reports, so speech still going on is not withdrawn between
    /// model steps.
    open: Vec<VoiceSpan>,
}

impl Sortformer {
    pub fn new(settings: SortformerSettings) -> Self {
        Sortformer {
            settings,
            loaded: None,
            warmed: false,
        }
    }

    /// The live preset of the loaded model, once prepared: what the device
    /// called for, or the one asked for.
    pub fn live_latency(&self) -> Option<Latency> {
        let loaded = self.loaded.as_ref()?;
        Some(match &loaded.live_options.family {
            Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions {
                preset: Some(SortformerPreset::LowLatency),
            }))
            | Some(DiarizeExtension::Nemotron3Diar(Nemotron3DiarDiarizeOptions {
                preset: Some(Nemotron3DiarPreset::LowLatency),
            })) => Latency::Low,
            _ => Latency::High,
        })
    }

    fn loaded(&mut self) -> Result<&mut Loaded, EngineError> {
        self.loaded
            .as_mut()
            .ok_or_else(|| EngineError("the speaker model is not loaded".into()))
    }

    fn live(&mut self) -> Result<&mut Live, EngineError> {
        self.loaded()?
            .stream
            .as_mut()
            .ok_or_else(|| EngineError("no speaker stream is open".into()))
    }

    fn load(&self) -> Result<Loaded, EngineError> {
        let settings = &self.settings;
        let directory = match &settings.models_dir {
            Some(directory) => directory.clone(),
            None => {
                let config = attune_core::config::Config::from_env();
                catalog::models_dir(config.models_dir.as_deref())?
            }
        };
        let artifact = &settings.checkpoint.artifact();
        let path = if settings.download {
            catalog::ensure(artifact, &directory)?
        } else {
            catalog::installed(artifact, &directory).ok_or_else(|| {
                EngineError(format!(
                    "{} is not downloaded in {}",
                    artifact.name,
                    directory.display()
                ))
            })?
        };
        quiet_logging();
        let model = Model::load_with(
            &path,
            &ModelOptions {
                backend: Backend::Auto,
                ..Default::default()
            },
        )
        .map_err(|e| failed("could not load the speaker model", e))?;
        let gpu = model
            .device()
            .is_ok_and(|device| matches!(device.device_type, DeviceType::Gpu | DeviceType::Igpu));
        let latency = match settings.checkpoint {
            Checkpoint::FourVoices(Latency::Auto) if gpu => Latency::Low,
            Checkpoint::FourVoices(Latency::Auto) => Latency::High,
            Checkpoint::FourVoices(chosen) => chosen,
            Checkpoint::Nemotron => Latency::Low,
        };
        let live_options = live_options(settings.checkpoint, latency);
        let session = || {
            model
                .diarize_session()
                .map_err(|e| failed("could not open a speaker session", e))
        };
        Ok(Loaded {
            live_options,
            idle: Some(session()?),
            stream: None,
            offline: None,
            model,
        })
    }
}

impl SpeakerModel for Sortformer {
    fn files(&self) -> Vec<catalog::Artifact> {
        vec![self.settings.checkpoint.artifact()]
    }

    fn prepare(&mut self) -> Result<(), EngineError> {
        let loaded = self.load()?;
        self.loaded = Some(loaded);
        if self.warmed {
            return Ok(());
        }
        // Prewarm: silence through a live stream of the meeting's shape.
        self.begin(StreamTime::ZERO)?;
        let warmed = self
            .feed(&vec![0.0; PREWARM_SAMPLES])
            .and_then(|_| self.finish());
        warmed
            .map(|_| {
                self.warmed = true;
            })
            .map_err(|e| EngineError(format!("could not prewarm the speaker model: {e}")))
    }

    fn unload(&mut self) {
        self.loaded = None;
    }

    fn begin(&mut self, start: StreamTime) -> Result<(), EngineError> {
        let loaded = self.loaded()?;
        let session = match (loaded.idle.take(), loaded.stream.take()) {
            (Some(session), _) => session,
            (None, Some(live)) => live.stream.into_session(),
            (None, None) => return Err(EngineError("the speaker session was lost".into())),
        };
        let stream = session
            .into_stream(&loaded.live_options)
            .map_err(|e| failed("could not start the speaker stream", e))?;
        loaded.stream = Some(Live {
            stream,
            labels: Labels::new(start),
            frame_ms: 0.0,
            n_speakers: 0,
            pending: Vec::with_capacity(LIVE_BATCH_SAMPLES),
            open: Vec::new(),
        });
        Ok(())
    }

    fn feed(&mut self, samples: &[f32]) -> Result<StreamUpdate, EngineError> {
        let live = self.live()?;
        live.pending.extend_from_slice(samples);
        if live.pending.len() < LIVE_BATCH_SAMPLES {
            // No model step yet: nothing closed, the same speech still open.
            return Ok(StreamUpdate {
                closed: Vec::new(),
                open: live.open.clone(),
            });
        }
        let batch = std::mem::replace(&mut live.pending, Vec::with_capacity(LIVE_BATCH_SAMPLES));
        let frames = live
            .stream
            .feed_probs(&batch)
            .map_err(|e| failed("speaker detection failed", e))?;
        Ok(live.apply(frames, false))
    }

    fn finish(&mut self) -> Result<StreamUpdate, EngineError> {
        let loaded = self.loaded()?;
        let mut live = loaded
            .stream
            .take()
            .ok_or_else(|| EngineError("no speaker stream is open".into()))?;
        let pending = std::mem::take(&mut live.pending);
        let mut update = StreamUpdate::default();
        let finished = (|| -> Result<(), EngineError> {
            if !pending.is_empty() {
                let frames = live
                    .stream
                    .feed_probs(&pending)
                    .map_err(|e| failed("speaker detection failed", e))?;
                let partial = live.apply(frames, false);
                update.closed.extend(partial.closed);
            }
            let frames = live
                .stream
                .flush_probs()
                .map_err(|e| failed("speaker detection failed", e))?;
            let final_update = live.apply(frames, true);
            update.closed.extend(final_update.closed);
            update.closed.sort_by_key(|span| (span.start, span.voice));
            Ok(())
        })();
        loaded.idle = Some(live.stream.into_session());
        finished.map(|()| update)
    }

    fn diarize(&mut self, samples: &[f32]) -> Result<Vec<VoiceSpan>, EngineError> {
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        let offline_opts = offline_options(self.settings.checkpoint);
        let loaded = self.loaded()?;
        if loaded.offline.is_none() {
            loaded.offline = Some(
                loaded
                    .model
                    .diarize_session()
                    .map_err(|e| failed("could not open a speaker session", e))?,
            );
        }
        let offline = loaded
            .offline
            .as_mut()
            .ok_or_else(|| EngineError("the speaker session was lost".into()))?;
        let segments = offline
            .run(samples, &offline_opts)
            .map_err(|e| failed("speaker detection failed", e))?;
        let mut spans: Vec<VoiceSpan> = segments
            .iter()
            .filter(|segment| segment.speaker_id >= 1 && segment.t1_ms > segment.t0_ms)
            .map(|segment| VoiceSpan {
                voice: Voice(segment.speaker_id.unsigned_abs() - 1),
                start: StreamTime::from_millis(segment.t0_ms.unsigned_abs()),
                end: StreamTime::from_millis(segment.t1_ms.unsigned_abs()),
            })
            .collect();
        spans.sort_by_key(|span| (span.start, span.voice));
        Ok(spans)
    }
}

impl Live {
    /// Applies newly decided frames as spans; `last` closes every voice still
    /// speaking.
    fn apply(&mut self, frames: DiarizeFrames, last: bool) -> StreamUpdate {
        if frames.frame_ms > 0.0 {
            self.frame_ms = frames.frame_ms;
        }
        if frames.n_speakers > 0 {
            self.n_speakers = frames.n_speakers;
        }
        if frames.is_empty() && !last {
            return StreamUpdate {
                closed: Vec::new(),
                open: self.open.clone(),
            };
        }
        let update = self
            .labels
            .add(&frames.probs, self.n_speakers, self.frame_ms, last);
        self.open.clone_from(&update.open);
        update
    }
}

/// Schmitt-trigger onset threshold: an inactive voice must exceed this
/// probability to start a span, preventing borderline (~0.5) chatter from
/// splitting an active speaker's turn.
const ONSET: f32 = 0.58;
/// Schmitt-trigger offset threshold: an already-speaking voice stays active
/// until its probability falls below this value.
const OFFSET: f32 = 0.40;
/// Minimum duration (ms) a voice must remain active before its span is
/// emitted, suppressing single-syllable mid-sentence blips while backdating
/// confirmed turns to their true onset frame.
const MIN_ON_MS: f64 = 160.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceState {
    Silent,
    /// Crossed [`ONSET`] at `start`, waiting to accumulate [`MIN_ON_MS`]
    /// before emitting.
    Pending {
        start: usize,
    },
    /// Confirmed speaking since `start`; stays active until below [`OFFSET`].
    Active {
        start: usize,
    },
}

/// Turns frames of voice activity into spans using Schmitt-trigger hysteresis
/// ([`ONSET`] / [`OFFSET`]) and a [`MIN_ON_MS`] onset gate so borderline
/// probability chatter does not ping-pong between similar voices. Closed spans
/// are reported once; a confirmed voice still speaking is reported open to the
/// end of the decided frames, every time, so an update with no new frames
/// repeats the last one's open spans.
#[derive(Debug)]
struct Labels {
    origin: StreamTime,
    /// Frames read so far.
    frames: usize,
    /// Per-voice hysteresis state.
    speaking: Vec<VoiceState>,
}

impl Labels {
    fn new(origin: StreamTime) -> Self {
        Labels {
            origin,
            frames: 0,
            speaking: Vec::new(),
        }
    }

    fn time(&self, frame: usize, frame_ms: f64) -> StreamTime {
        let micros = (frame as f64 * frame_ms * 1000.0).round() as u64;
        StreamTime::from_micros(self.origin.as_micros() + micros)
    }

    fn span(&self, voice: usize, from: usize, to: usize, frame_ms: f64) -> VoiceSpan {
        VoiceSpan {
            voice: Voice(voice as u32),
            start: self.time(from, frame_ms),
            end: self.time(to, frame_ms),
        }
    }

    /// Adds frames (row-major, `voices` columns) and returns what they
    /// decided.
    fn add(&mut self, probs: &[f32], voices: usize, frame_ms: f64, last: bool) -> StreamUpdate {
        let mut update = StreamUpdate::default();
        if voices == 0 {
            return update;
        }
        let min_frames = if frame_ms > 0.0 {
            (MIN_ON_MS / frame_ms).ceil().max(1.0) as usize
        } else {
            1
        };
        self.speaking.resize(voices, VoiceState::Silent);
        for row in probs.chunks_exact(voices) {
            let frame = self.frames;
            for (voice, &probability) in row.iter().enumerate() {
                match self.speaking[voice] {
                    VoiceState::Silent => {
                        if probability > ONSET {
                            if min_frames <= 1 {
                                self.speaking[voice] = VoiceState::Active { start: frame };
                            } else {
                                self.speaking[voice] = VoiceState::Pending { start: frame };
                            }
                        }
                    }
                    VoiceState::Pending { start } => {
                        if probability < OFFSET {
                            // Brief blip below minimum duration: discard.
                            self.speaking[voice] = VoiceState::Silent;
                        } else if frame + 1 - start >= min_frames {
                            self.speaking[voice] = VoiceState::Active { start };
                        }
                    }
                    VoiceState::Active { start } => {
                        if probability < OFFSET {
                            update.closed.push(self.span(voice, start, frame, frame_ms));
                            self.speaking[voice] = VoiceState::Silent;
                        }
                    }
                }
            }
            self.frames += 1;
        }
        for voice in 0..voices {
            if let VoiceState::Active { start } = self.speaking[voice] {
                let span = self.span(voice, start, self.frames, frame_ms);
                if last {
                    update.closed.push(span);
                    self.speaking[voice] = VoiceState::Silent;
                } else {
                    update.open.push(span);
                }
            } else if last {
                self.speaking[voice] = VoiceState::Silent;
            }
        }
        update.closed.sort_by_key(|span| (span.start, span.voice));
        update
    }
}

fn live_options(checkpoint: Checkpoint, latency: Latency) -> DiarizeOptions {
    let family = match checkpoint {
        Checkpoint::Nemotron => DiarizeExtension::Nemotron3Diar(Nemotron3DiarDiarizeOptions {
            preset: Some(Nemotron3DiarPreset::LowLatency),
        }),
        Checkpoint::FourVoices(_) => {
            let preset = match latency {
                Latency::Low => SortformerPreset::LowLatency,
                Latency::High | Latency::Auto => SortformerPreset::HighLatency,
            };
            DiarizeExtension::Sortformer(SortformerDiarizeOptions {
                preset: Some(preset),
            })
        }
    };
    DiarizeOptions {
        family: Some(family),
    }
}

fn offline_options(checkpoint: Checkpoint) -> DiarizeOptions {
    let family = match checkpoint {
        Checkpoint::Nemotron => DiarizeExtension::Nemotron3Diar(Nemotron3DiarDiarizeOptions {
            preset: Some(Nemotron3DiarPreset::VeryHighLatency),
        }),
        Checkpoint::FourVoices(_) => DiarizeExtension::Sortformer(SortformerDiarizeOptions {
            preset: Some(SortformerPreset::VeryHighLatency),
        }),
    };
    DiarizeOptions {
        family: Some(family),
    }
}

fn failed(what: &str, error: transcribe_cpp::Error) -> EngineError {
    EngineError(format!("{what}: {error}"))
}

/// transcribe.cpp logs every load and run to stderr; turn it off unless
/// diagnosing (`attune_asr`'s engine does the same).
fn quiet_logging() {
    static QUIET: std::sync::Once = std::sync::Once::new();
    QUIET.call_once(transcribe_cpp::disable_logging);
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 80.0;

    fn span(voice: u32, from: u64, to: u64) -> VoiceSpan {
        VoiceSpan {
            voice: Voice(voice),
            start: StreamTime::from_millis(1_000 + from),
            end: StreamTime::from_millis(1_000 + to),
        }
    }

    #[test]
    fn labels_use_hysteresis_and_suppress_short_blips() {
        let mut labels = Labels::new(StreamTime::from_millis(1_000));
        // Frame 0: silent. Frames 1-2: voice 0 crosses ONSET for 160 ms -> confirmed open.
        // Frame 2: voice 1 crosses ONSET (80 ms so far -> pending, not yet emitted).
        let first = labels.add(&[0.1, 0.0, 0.9, 0.2, 0.7, 0.65], 2, FRAME, false);
        assert_eq!(first.closed, vec![]);
        assert_eq!(first.open, vec![span(0, 80, 240)]);

        // Frame 3: voice 0 dips to 0.45 (above OFFSET 0.40 -> stays open!),
        // voice 1 stays high (now 160 ms -> confirmed open, backdated to 160 ms).
        let second = labels.add(&[0.45, 0.9], 2, FRAME, false);
        assert_eq!(second.closed, vec![]);
        assert_eq!(second.open, vec![span(0, 80, 320), span(1, 160, 320)]);

        // Frame 4: voice 0 drops below OFFSET (0.35) -> closes cleanly.
        let third = labels.add(&[0.35, 0.8], 2, FRAME, false);
        assert_eq!(third.closed, vec![span(0, 80, 320)]);
        assert_eq!(third.open, vec![span(1, 160, 400)]);
    }

    #[test]
    fn labels_discard_brief_single_frame_blips() {
        let mut labels = Labels::new(StreamTime::from_millis(1_000));
        // Voice 0 spikes above ONSET for only 80 ms (< 160 ms) then drops below OFFSET.
        let update = labels.add(&[0.7, 0.1, 0.2, 0.1], 2, FRAME, false);
        assert_eq!(update.closed, vec![]);
        assert_eq!(update.open, vec![]);
    }

    #[test]
    fn labels_without_new_frames_repeat_the_open_spans() {
        let mut labels = Labels::new(StreamTime::from_millis(1_000));
        let first = labels.add(&[0.9, 0.0, 0.9, 0.0], 2, FRAME, false);
        assert_eq!(first.open, vec![span(0, 0, 160)]);
        let again = labels.add(&[], 2, FRAME, false);
        assert_eq!(
            again,
            StreamUpdate {
                closed: vec![],
                open: first.open
            }
        );
    }

    #[test]
    fn labels_close_every_span_at_the_end() {
        let mut labels = Labels::new(StreamTime::from_millis(1_000));
        labels.add(&[0.9, 0.0, 0.9, 0.8], 2, FRAME, false);
        let last = labels.add(&[0.9, 0.8], 2, FRAME, true);
        assert_eq!(last.closed, vec![span(0, 0, 240), span(1, 80, 240)]);
        assert_eq!(last.open, vec![]);
    }
}
