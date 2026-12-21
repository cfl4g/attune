//! [`DiarizeSession`] — the DIARIZE role (who spoke when), from [`Model::diarize_session`].
//! Threading, lifetime, and compute-lock rules are those of [`Session`](crate::Session).

use std::borrow::BorrowMut;
use std::os::raw::c_void;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use transcribe_cpp_sys as sys;

use crate::cancel::{abort_trampoline, CancelToken};
use crate::error::{check, Result};
use crate::family::DiarizeExtension;
use crate::model::{Model, ModelInner};
use crate::result::{SpeakerSegment, Timings};
use crate::session::clamp_len;

/// Why a diarize call is refused while an ASR stream holds the model.
const BUSY: &str = "a stream is active on this model; finish or drop it before diarize run()";

/// Static facts about a diarization model ([`Model::diarize_info`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiarizeInfo {
    /// Input PCM rate (16000).
    pub sample_rate: i32,
    /// `speaker_id` is in `[1, max_speakers]`.
    pub max_speakers: i32,
}

/// Options for creating a diarization session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct DiarizeSessionOptions {
    /// CPU threads for ops that run on CPU; 0 = library default.
    pub n_threads: i32,
}

/// Per-run diarization parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct DiarizeOptions {
    /// Optional family-specific extension (e.g. the Sortformer preset).
    pub family: Option<DiarizeExtension>,
}

/// A diarization session.
pub struct DiarizeSession {
    ptr: *mut sys::transcribe_diarize_session,
    // Keeps the native model alive and carries the per-model compute lock.
    model: Arc<ModelInner>,
    // Keeps the abort callback's userdata alive while installed.
    cancel: Option<Arc<AtomicBool>>,
}

impl std::fmt::Debug for DiarizeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiarizeSession").finish_non_exhaustive()
    }
}

// SAFETY: as for `Session` — `&mut self` on the mutating calls keeps use to
// one thread at a time; deliberately NOT Sync.
unsafe impl Send for DiarizeSession {}

impl Drop for DiarizeSession {
    fn drop(&mut self) {
        unsafe { sys::transcribe_diarize_session_free(self.ptr) };
    }
}

impl DiarizeSession {
    pub(crate) fn new(model: &Model, options: &DiarizeSessionOptions) -> Result<DiarizeSession> {
        let mut params: sys::transcribe_diarize_session_params = unsafe { std::mem::zeroed() };
        unsafe { sys::transcribe_diarize_session_params_init(&mut params) };
        params.n_threads = options.n_threads;

        let mut out: *mut sys::transcribe_diarize_session = std::ptr::null_mut();
        let status =
            unsafe { sys::transcribe_diarize_session_init(model.inner.ptr, &params, &mut out) };
        check(status, "diarize session init")?;
        debug_assert!(!out.is_null());

        Ok(DiarizeSession {
            ptr: out,
            model: Arc::clone(&model.inner),
            cancel: None,
        })
    }

    /// Install a [`CancelToken`] so an in-flight run can be aborted from
    /// another thread (the run then returns [`Error::Aborted`](crate::Error)).
    /// Replaces any previously installed token.
    pub fn set_cancel_token(&mut self, token: &CancelToken) {
        let flag = Arc::clone(&token.flag);
        let userdata = Arc::as_ptr(&flag) as *mut c_void;
        unsafe {
            sys::transcribe_diarize_set_abort_callback(self.ptr, Some(abort_trampoline), userdata)
        };
        self.cancel = Some(flag);
    }

    /// Remove any installed cancel token.
    pub fn clear_cancel_token(&mut self) {
        unsafe { sys::transcribe_diarize_set_abort_callback(self.ptr, None, std::ptr::null_mut()) };
        self.cancel = None;
    }

    /// Diarize one recording of 16 kHz mono float32 PCM. Returns the speaker
    /// segments, grouped by speaker and time-ordered within a speaker;
    /// segments of different speakers may overlap.
    pub fn run(&mut self, pcm: &[f32], options: &DiarizeOptions) -> Result<Vec<SpeakerSegment>> {
        let n = clamp_len(pcm.len())?;
        let family = options.family.as_ref().map(DiarizeExtension::materialize);
        let mut params: sys::transcribe_diarize_params = unsafe { std::mem::zeroed() };
        unsafe { sys::transcribe_diarize_params_init(&mut params) };
        params.family = family.as_ref().map_or(std::ptr::null(), |f| f.ext_ptr());

        let status = self.model.with_compute(Some(BUSY), |_| unsafe {
            sys::transcribe_diarize_run(self.ptr, pcm.as_ptr(), n, &params)
        })?;
        check(status, "diarize run")?;

        let count = unsafe { sys::transcribe_diarize_n_segments(self.ptr) };
        Ok((0..count)
            .map(|i| {
                let mut raw: sys::transcribe_speaker_segment = unsafe { std::mem::zeroed() };
                unsafe { sys::transcribe_speaker_segment_init(&mut raw) };
                let _ = unsafe { sys::transcribe_diarize_get_segment(self.ptr, i, &mut raw) };
                SpeakerSegment::from_raw(&raw)
            })
            .collect())
    }

    /// Start a push-audio stream: feed audio as it arrives and read the
    /// frames decided so far ([`DiarizeStream`]). `options` picks the
    /// operating point as for [`run`](Self::run). Discards any earlier
    /// stream or run result of this session.
    ///
    /// Unlike an ASR [`Stream`](crate::Stream), a diarize stream does not
    /// hold the model between calls: its state lives in this session, and
    /// each begin, feed and finalize takes the model's compute lock for that
    /// call only. Runs and streams on other sessions of the same model can
    /// interleave with it (for example an offline run while a live stream is
    /// open).
    pub fn stream(&mut self, options: &DiarizeOptions) -> Result<DiarizeStream<&mut Self>> {
        self.begin_stream(options)?;
        Ok(DiarizeStream { session: self })
    }

    /// As [`stream`](Self::stream), for a caller that keeps the stream
    /// between calls (an engine that feeds it from a loop it does not own):
    /// the stream owns the session, and
    /// [`into_session`](DiarizeStream::into_session) hands it back. On error
    /// the session is dropped.
    pub fn into_stream(self, options: &DiarizeOptions) -> Result<DiarizeStream<Self>> {
        self.begin_stream(options)?;
        Ok(DiarizeStream { session: self })
    }

    fn begin_stream(&self, options: &DiarizeOptions) -> Result<()> {
        let family = options.family.as_ref().map(DiarizeExtension::materialize);
        let mut params: sys::transcribe_diarize_params = unsafe { std::mem::zeroed() };
        unsafe { sys::transcribe_diarize_params_init(&mut params) };
        params.family = family.as_ref().map_or(std::ptr::null(), |f| f.ext_ptr());
        let status = self.model.with_compute(Some(BUSY), |_| unsafe {
            sys::transcribe_diarize_stream_begin(self.ptr, &params)
        })?;
        check(status, "diarize stream begin")
    }

    /// Model load time plus the last run's stage timings (`decode_ms` is 0).
    pub fn timings(&self) -> Timings {
        let mut raw: sys::transcribe_timings = unsafe { std::mem::zeroed() };
        unsafe { sys::transcribe_timings_init(&mut raw) };
        let _ = unsafe { sys::transcribe_diarize_get_timings(self.ptr, &mut raw) };
        Timings::from_raw(&raw)
    }
}

/// Where a [`DiarizeStream`] stands ([`DiarizeStream::status`]).
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiarizeStreamStatus {
    /// Between begin and finalize, and no feed has failed.
    pub active: bool,
    /// Finalize succeeded: every frame of the audio is decided.
    pub finalized: bool,
    /// Columns per frame: speaker IDs `1..=n_speakers`.
    pub n_speakers: usize,
    /// Frames decided since begin. A decided frame never changes.
    pub n_frames: usize,
    /// Duration of one frame (80 ms for Sortformer); frame `i` covers
    /// `[i * frame_ms, (i + 1) * frame_ms)`.
    pub frame_ms: f64,
    /// Samples fed since begin.
    pub samples_fed: i64,
}

/// Decided frames of a [`DiarizeStream`] ([`DiarizeStream::frames`]): each
/// speaker's activity probability per frame. A speaker is active in a frame
/// when its probability is above 0.5, the rule
/// [`DiarizeSession::run`] turns into segments.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiarizeFrames {
    /// Index of the first frame here since the stream began.
    pub first: usize,
    /// Columns per frame: speaker IDs `1..=n_speakers`.
    pub n_speakers: usize,
    /// Row-major `[frames, n_speakers]`.
    pub probs: Vec<f32>,
}

impl DiarizeFrames {
    /// Number of frames held.
    pub fn len(&self) -> usize {
        self.probs.len().checked_div(self.n_speakers).unwrap_or(0)
    }

    /// Whether no frame is held.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The probabilities of frame `first + i`, one per speaker.
    pub fn frame(&self, i: usize) -> &[f32] {
        &self.probs[i * self.n_speakers..(i + 1) * self.n_speakers]
    }
}

/// A push-audio diarization stream, from [`DiarizeSession::stream`] (which
/// borrows the session) or [`DiarizeSession::into_stream`] (which owns it):
/// feed 16 kHz mono PCM as it arrives; each feed decides every chunk of
/// frames the new audio completes (with the model's look-ahead), and
/// [`finalize`](Self::finalize) decides the rest. After finalize the frames
/// equal those [`DiarizeSession::run`] gives for the whole audio, up to float
/// rounding in the feature front end.
pub struct DiarizeStream<S: BorrowMut<DiarizeSession>> {
    session: S,
}

impl<S: BorrowMut<DiarizeSession>> std::fmt::Debug for DiarizeStream<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiarizeStream")
            .field("status", &self.status())
            .finish()
    }
}

impl DiarizeStream<DiarizeSession> {
    /// Returns the session, for another stream or run. The decided frames
    /// stay in the session until then.
    pub fn into_session(self) -> DiarizeSession {
        self.session
    }
}

impl<S: BorrowMut<DiarizeSession>> DiarizeStream<S> {
    /// Feed 16 kHz mono float32 PCM. Runs every chunk it completes before it
    /// returns. A failed feed (including cancellation) ends the stream.
    pub fn feed(&mut self, pcm: &[f32]) -> Result<()> {
        let n = clamp_len(pcm.len())?;
        let session = self.session.borrow();
        let status = session.model.with_compute(Some(BUSY), |_| unsafe {
            sys::transcribe_diarize_stream_feed(session.ptr, pcm.as_ptr(), n)
        })?;
        check(status, "diarize stream feed")
    }

    /// End the input and decide the remaining frames.
    pub fn finalize(&mut self) -> Result<()> {
        let session = self.session.borrow();
        let status = session.model.with_compute(Some(BUSY), |_| unsafe {
            sys::transcribe_diarize_stream_finalize(session.ptr)
        })?;
        check(status, "diarize stream finalize")
    }

    /// Where the stream stands.
    pub fn status(&self) -> DiarizeStreamStatus {
        let raw = raw_status(self.session.borrow().ptr);
        DiarizeStreamStatus {
            active: raw.active != 0,
            finalized: raw.finalized != 0,
            n_speakers: usize::try_from(raw.n_speakers).unwrap_or(0),
            n_frames: usize::try_from(raw.n_frames).unwrap_or(0),
            frame_ms: raw.frame_ms,
            samples_fed: raw.n_samples_fed,
        }
    }

    /// The decided frames from `first` on (empty when `first` is at or past
    /// the decided count).
    pub fn frames(&self, first: usize) -> Result<DiarizeFrames> {
        let status = self.status();
        let first = first.min(status.n_frames);
        let count = status.n_frames - first;
        let mut probs = vec![0.0f32; count * status.n_speakers];
        if count > 0 {
            check(
                unsafe {
                    sys::transcribe_diarize_stream_get_frames(
                        self.session.borrow().ptr,
                        clamp_len(first)?,
                        clamp_len(count)?,
                        probs.as_mut_ptr(),
                    )
                },
                "diarize stream frames",
            )?;
        }
        Ok(DiarizeFrames {
            first,
            n_speakers: status.n_speakers,
            probs,
        })
    }

    /// Model load time plus this stream's accumulated stage timings.
    pub fn timings(&self) -> Timings {
        self.session.borrow().timings()
    }
}

fn raw_status(
    ptr: *const sys::transcribe_diarize_session,
) -> sys::transcribe_diarize_stream_status {
    let mut raw: sys::transcribe_diarize_stream_status = unsafe { std::mem::zeroed() };
    unsafe { sys::transcribe_diarize_stream_status_init(&mut raw) };
    let _ = unsafe { sys::transcribe_diarize_stream_get_status(ptr, &mut raw) };
    raw
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use std::sync::Mutex;

    #[test]
    fn run_is_busy_while_a_stream_holds_the_lease() {
        // Null native handles (both frees are NULL no-ops): the Busy check runs
        // under the lock before any native call.
        let mut session = DiarizeSession {
            ptr: std::ptr::null_mut(),
            model: Arc::new(ModelInner {
                ptr: std::ptr::null_mut(),
                compute_lock: Mutex::new(true),
            }),
            cancel: None,
        };
        let err = session
            .run(&[0.0; 160], &DiarizeOptions::default())
            .unwrap_err();
        let Error::Busy(msg) = err else {
            panic!("expected Busy, got {err:?}");
        };
        assert_eq!(
            msg,
            "a stream is active on this model; finish or drop it before diarize run()"
        );
    }
}
