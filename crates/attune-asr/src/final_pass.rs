//! The final pass: the transcript that is kept, made from a meeting's saved
//! audio after Stop, in the meeting's language, by the model its package
//! names (Automatic: Parakeet v3 for English, Whisper for Danish,
//! [`SpeechModel::automatic_final`]). The core's finisher
//! (`attune_core::finish`) runs it on its own thread as a
//! [`FinalTranscriber`]; `attune transcribe` runs it on a file.
//!
//! - **Parakeet v3** (English's Automatic), which finds the language
//!   itself. The audio is cut at pauses into pieces of 15 to 30 seconds,
//!   each run offline with token timings, and the words are built as the
//!   live recognizer builds them, so live and final words follow one rule.
//! - **Whisper large-v3 turbo** (Danish's Automatic, ADR 0005), told the
//!   language. Silero finds the speech, and its segments are joined into
//!   chunks of at most 30 s, cut only at pauses (transcribe.cpp's own 30 s
//!   windows cut through words); each chunk is one Whisper window, decoded
//!   alone without timestamp tokens and timed word by word by
//!   cross-attention alignment
//!   (`vendor/patches/transcribe.cpp/0003-whisper-word-timings.patch`).
//!
//! The meeting's terms bias Parakeet v3 and go into Whisper's prompt
//! ([`crate::vocabulary`]); then the whole meeting's words are spelled as
//! the person spells them.
//!
//! Before loading the model and before each piece it asks whether to go
//! on: the finisher waits there while a meeting is live, so the final pass
//! gives way to the live engine within one piece (Hex's background jobs,
//! `src/transcription/engine.rs`).
//!
//! A Danish meeting's live refinement ([`crate::refine`]) runs a final pass
//! of its own over each finished utterance. Every final pass gets its
//! models through one cache ([`shared`]), so the refinement and the
//! finisher hold one Whisper in memory between them (ADR 0005).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use attune_core::engine::EngineError;
use attune_core::finish::FinalTranscriber;
use attune_core::language::Language;
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::Word;

use crate::catalog::{self, Artifact};
use crate::engine::{load_model, new_session, quiet_logging};
use crate::segmenter::{FRAME_SAMPLES, PauseSegmenter};
use crate::vocabulary::Slot;
use crate::words::{Token, words};
use crate::{SAMPLE_RATE, SpeechModel};

const RATE: usize = SAMPLE_RATE as usize;
/// A piece ends at the first pause after this much audio...
const MIN_PIECE: usize = 15 * RATE;
/// ...and at this length without one.
const MAX_PIECE: usize = 30 * RATE;
/// Parakeet needs this much audio; shorter pieces are padded with silence
/// (Hex's `MINIMUM_PARAKEET_DURATION`).
const MIN_RUN: usize = RATE * 3 / 2;
/// The longest Whisper chunk: one Whisper window.
const MAX_CHUNK: usize = 30 * RATE;

/// The final pass's models, each loaded on first use and kept until the
/// finisher has nothing more queued.
pub struct FinalPass {
    models_dir: PathBuf,
    download: bool,
    /// The last run's model.
    model: Option<(SpeechModel, Arc<transcribe_cpp::Model>)>,
    /// Silero, for Whisper.
    vad: Option<Arc<transcribe_cpp::Model>>,
}

/// The models every final pass in this process has loaded and still holds,
/// by file.
type Loaded = Mutex<Vec<(PathBuf, Weak<transcribe_cpp::Model>)>>;
static LOADED: Loaded = Mutex::new(Vec::new());

/// The model in `path` from `cache` while anyone holds it, else loaded by
/// `load` and kept there for the next caller. Loads wait for each other, so
/// two callers never load one file twice.
fn shared<T>(
    cache: &Mutex<Vec<(PathBuf, Weak<T>)>>,
    path: &Path,
    load: impl FnOnce() -> Result<T, EngineError>,
) -> Result<Arc<T>, EngineError> {
    let mut loaded = cache.lock().unwrap_or_else(|e| e.into_inner());
    loaded.retain(|(_, model)| model.strong_count() > 0);
    if let Some(model) = loaded
        .iter()
        .find(|(file, _)| file == path)
        .and_then(|(_, model)| model.upgrade())
    {
        return Ok(model);
    }
    let model = Arc::new(load()?);
    loaded.push((path.to_path_buf(), Arc::downgrade(&model)));
    Ok(model)
}

impl FinalPass {
    /// The models from `models_dir`, downloaded on first use when
    /// `download` is set.
    pub fn new(models_dir: PathBuf, download: bool) -> Self {
        FinalPass {
            models_dir,
            download,
            model: None,
            vad: None,
        }
    }

    /// Loads `model`'s files, so the first run does not wait for them.
    pub(crate) fn load(&mut self, model: SpeechModel) -> Result<(), EngineError> {
        self.model(model)?;
        if model == SpeechModel::Whisper {
            self.vad()?;
        }
        Ok(())
    }

    /// Every word in `samples` (16 kHz mono, starting at stream time zero),
    /// spoken in `language`, recognized by `model` with `terms`. A model
    /// that cannot make `language`'s final transcript
    /// ([`SpeechModel::runs_final`]) is refused.
    pub fn transcribe_samples(
        &mut self,
        samples: &[f32],
        language: Language,
        model: SpeechModel,
        terms: &Terms,
    ) -> Result<Vec<Word>, EngineError> {
        self.run(samples, language, model, terms, &mut |_| true, None)
    }

    /// As [`transcribe_samples`](Self::transcribe_samples), ending as soon
    /// as `stop` is cancelled: before a piece, and inside one between two
    /// of the model's decode steps (transcribe.cpp's abort callback).
    pub(crate) fn transcribe_samples_until(
        &mut self,
        samples: &[f32],
        language: Language,
        model: SpeechModel,
        terms: &Terms,
        stop: &transcribe_cpp::CancelToken,
    ) -> Result<Vec<Word>, EngineError> {
        let proceed = &mut |_| !stop.is_cancelled();
        self.run(samples, language, model, terms, proceed, Some(stop))
    }

    /// As [`transcribe_samples`](Self::transcribe_samples), asking `proceed`
    /// before loading a model and before each piece, with the share of
    /// `samples` done; each piece's run ends early once `stop` is cancelled.
    fn run(
        &mut self,
        samples: &[f32],
        language: Language,
        model: SpeechModel,
        terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
        stop: Option<&transcribe_cpp::CancelToken>,
    ) -> Result<Vec<Word>, EngineError> {
        if !model.runs_final(language) {
            return Err(EngineError(format!(
                "{} cannot make a final transcript in {}",
                model.name(),
                language.name()
            )));
        }
        let words = match model {
            SpeechModel::Whisper => self.run_whisper(samples, language, terms, proceed, stop),
            _ => self.run_parakeet(samples, model, terms, proceed, stop),
        }?;
        Ok(terms.spell(words))
    }

    /// Parakeet v3 over pieces cut at pauses; it finds the language itself.
    fn run_parakeet(
        &mut self,
        samples: &[f32],
        parakeet: SpeechModel,
        terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
        stop: Option<&transcribe_cpp::CancelToken>,
    ) -> Result<Vec<Word>, EngineError> {
        let pieces = pieces(samples);
        if pieces.is_empty() {
            return Ok(Vec::new());
        }
        if !proceed(0.0) {
            return Err(stopped());
        }
        let model = self.model(parakeet)?;
        let options = Slot::of(&model).options(
            transcribe_cpp::RunOptions {
                timestamps: transcribe_cpp::TimestampKind::Token,
                ..Default::default()
            },
            terms,
            false,
        );
        let mut found = Vec::new();
        let share = |start: usize| start as f32 / samples.len() as f32;
        for (start, end) in pieces {
            if !proceed(share(start)) {
                return Err(stopped());
            }
            let mut piece = samples[start..end].to_vec();
            piece.resize(piece.len().max(MIN_RUN), 0.0);
            // A new session per run, so one long run's scratch is not kept
            // (Hex's `OfflineGgufSession::run`).
            let mut session = new_session(&model)?;
            if let Some(stop) = stop {
                session.set_cancel_token(stop);
            }
            let transcript = session
                .run(&piece, &options)
                .map_err(|e| EngineError(format!("the final pass failed: {e}")))?;
            let tokens: Vec<Token> = transcript.tokens.iter().map(Token::from).collect();
            let origin = StreamTime::ZERO.after_samples(start, SAMPLE_RATE);
            found.extend(words(&tokens, origin).into_iter().filter(|word| {
                // Padding is silence; nothing in it is a word of the meeting.
                word.start < StreamTime::ZERO.after_samples(end, SAMPLE_RATE)
            }));
        }
        Ok(found)
    }

    /// Whisper over Silero's speech, in chunks of at most 30 s, told the
    /// language, with aligned word timings.
    fn run_whisper(
        &mut self,
        samples: &[f32],
        language: Language,
        terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
        stop: Option<&transcribe_cpp::CancelToken>,
    ) -> Result<Vec<Word>, EngineError> {
        if samples.is_empty() {
            return Ok(Vec::new());
        }
        if !proceed(0.0) {
            return Err(stopped());
        }
        let vad = self.vad()?;
        let segments = vad
            .vad_session()
            .and_then(|mut session| session.run(samples, &transcribe_cpp::VadOptions::default()))
            .map_err(|e| EngineError(format!("could not find the speech in the recording: {e}")))?
            .segments
            .iter()
            .map(|segment| {
                let clamp = |sample: i64| {
                    usize::try_from(sample.max(0))
                        .unwrap_or(0)
                        .min(samples.len())
                };
                (clamp(segment.start_sample), clamp(segment.end_sample))
            })
            .filter(|(start, end)| end > start)
            .collect::<Vec<_>>();
        let chunks = chunks(&segments, MAX_CHUNK);
        if chunks.is_empty() {
            return Ok(Vec::new());
        }
        let model = self.model(SpeechModel::Whisper)?;
        let options = Slot::of(&model).options(
            transcribe_cpp::RunOptions {
                language: Some(language.code().to_string()),
                timestamps: transcribe_cpp::TimestampKind::Word,
                ..Default::default()
            },
            terms,
            false,
        );
        let mut found = Vec::new();
        let share = |start: usize| start as f32 / samples.len() as f32;
        for (start, end) in chunks {
            if !proceed(share(start)) {
                return Err(stopped());
            }
            let mut session = new_session(&model)?;
            if let Some(stop) = stop {
                session.set_cancel_token(stop);
            }
            let transcript = session
                .run(&samples[start..end], &options)
                .map_err(|e| EngineError(format!("the final pass failed: {e}")))?;
            let origin = StreamTime::ZERO.after_samples(start, SAMPLE_RATE);
            found.extend(aligned_words(&transcript, origin));
        }
        let speech: Vec<(StreamTime, StreamTime)> = segments
            .iter()
            .map(|&(start, end)| {
                (
                    StreamTime::ZERO.after_samples(start, SAMPLE_RATE),
                    StreamTime::ZERO.after_samples(end, SAMPLE_RATE),
                )
            })
            .collect();
        fit_to_speech(&mut found, &speech);
        Ok(found)
    }

    /// `wanted`, loaded in place of the last run's.
    fn model(&mut self, wanted: SpeechModel) -> Result<Arc<transcribe_cpp::Model>, EngineError> {
        if let Some((loaded, model)) = &self.model
            && *loaded == wanted
        {
            return Ok(model.clone());
        }
        self.model = None;
        let path = self.artifact(&wanted.artifact())?;
        let model = shared(&LOADED, &path, || load_model(&path))?;
        self.model = Some((wanted, model.clone()));
        Ok(model)
    }

    fn vad(&mut self) -> Result<Arc<transcribe_cpp::Model>, EngineError> {
        if let Some(vad) = &self.vad {
            return Ok(vad.clone());
        }
        let path = self.artifact(&catalog::SILERO_VAD)?;
        let vad = shared(&LOADED, &path, || {
            quiet_logging();
            // Silero is small; the CPU runs it, as Hex's speech detector does.
            transcribe_cpp::Model::load_with(
                &path,
                &transcribe_cpp::ModelOptions {
                    backend: transcribe_cpp::Backend::Cpu,
                    ..Default::default()
                },
            )
            .map_err(|e| EngineError(format!("could not load {}: {e}", catalog::SILERO_VAD.name)))
        })?;
        self.vad = Some(vad.clone());
        Ok(vad)
    }

    /// Where `artifact` is, downloading it first when allowed.
    fn artifact(&self, artifact: &Artifact) -> Result<PathBuf, EngineError> {
        if self.download {
            catalog::ensure(artifact, &self.models_dir)
        } else {
            catalog::installed(artifact, &self.models_dir).ok_or_else(|| {
                EngineError(format!(
                    "{} is not downloaded in {}",
                    artifact.name,
                    self.models_dir.display()
                ))
            })
        }
    }
}

/// Whisper's aligned words, placed on the stream clock from `origin`, the
/// stream time of the chunk's first sample. A word's confidence is the mean
/// of its tokens' probabilities.
fn aligned_words(transcript: &transcribe_cpp::Transcript, origin: StreamTime) -> Vec<Word> {
    let at = |ms: i64| StreamTime::from_micros(origin.as_micros() + ms.max(0) as u64 * 1_000);
    transcript
        .words
        .iter()
        .filter(|word| !word.text.trim().is_empty())
        .map(|word| {
            let start = at(word.t0_ms);
            let mut built = Word::new(word.text.trim(), start, at(word.t1_ms).max(start));
            let first = usize::try_from(word.first_token).unwrap_or(0);
            let count = usize::try_from(word.n_tokens).unwrap_or(0);
            let probabilities: Vec<f32> = transcript
                .tokens
                .get(first..first + count)
                .unwrap_or_default()
                .iter()
                .map(|token| token.p)
                .filter(|p| p.is_finite())
                .collect();
            if !probabilities.is_empty() {
                built.confidence = (probabilities.iter().sum::<f32>() / probabilities.len() as f32)
                    .clamp(0.0, 1.0);
            }
            built
        })
        .collect()
}

/// Keeps each word inside the stretch of `speech` (Silero's segments, in
/// order) it starts in. The alignment ends a word where the next begins, so
/// the last word before a pause would run through the pause, and the ledger
/// splits turns at pauses; the live recognizer places its words by the
/// speech in the audio the same way. A word starting in a pause moves to
/// where the speech after it starts, when that is before its end.
fn fit_to_speech(words: &mut [Word], speech: &[(StreamTime, StreamTime)]) {
    let mut segment = 0;
    for word in words {
        while speech
            .get(segment)
            .is_some_and(|&(_, end)| end <= word.start)
        {
            segment += 1;
        }
        let Some(&(start, end)) = speech.get(segment) else {
            break;
        };
        if word.start < start && start < word.end {
            word.start = start;
        }
        if word.start >= start {
            word.end = word.end.min(end).max(word.start);
        }
    }
}

/// Speech `segments` (sample ranges, in order) joined into chunks of at most
/// `max` samples, cut only between segments. A segment longer than `max` is
/// split evenly. After the harness that measured it
/// (`vad_chunks` in the Danish benchmark, `docs/danish.md`).
fn chunks(segments: &[(usize, usize)], max: usize) -> Vec<(usize, usize)> {
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in segments {
        let length = end - start;
        let parts = length.div_ceil(max).max(1);
        for part in 0..parts {
            let (from, to) = (
                start + length * part / parts,
                start + length * (part + 1) / parts,
            );
            match chunks.last_mut() {
                Some(last) if to - last.0 <= max => last.1 = to,
                _ => chunks.push((from, to)),
            }
        }
    }
    chunks
}

impl FinalTranscriber for FinalPass {
    /// Transcribes with the model `engine` names ([`SpeechModel::id`]): the
    /// one the meeting recorded. A package from before meetings recorded
    /// their engines names none, and one this build does not have (a newer
    /// build's) or that cannot make `language`'s final transcript is
    /// reported; either way the language's Automatic model runs.
    fn transcribe(
        &mut self,
        audio: &Path,
        language: Language,
        engine: Option<&str>,
        terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Word>, EngineError> {
        let named = engine.map(|id| (id, SpeechModel::named(id)));
        let model = match named {
            Some((_, Some(model))) if model.runs_final(language) => model,
            Some((id, _)) => {
                let automatic = SpeechModel::automatic_final(language);
                eprintln!(
                    "attune-asr: the meeting names {id:?}, which this build cannot run for {}; using {}",
                    language.name(),
                    automatic.name()
                );
                automatic
            }
            None => SpeechModel::automatic_final(language),
        };
        let samples = read_wav(audio)?;
        self.run(&samples, language, model, terms, proceed, None)
    }

    fn idle(&mut self) {
        self.model = None;
        self.vad = None;
    }
}

fn stopped() -> EngineError {
    EngineError("the final pass was stopped".into())
}

/// Maximum recording length loaded into RAM for a final pass: 12 hours at
/// 16 kHz (~2.76 GB mono f32). Longer files fail cleanly instead of OOMing.
const MAX_READ_WAV_FRAMES: u64 = 12 * 3600 * SAMPLE_RATE as u64;

/// A 16 kHz WAV's samples, its channels mixed to mono: a meeting's saved
/// recording (32-bit float, as the audio writer writes it) or any 16 kHz
/// file. Other rates are refused with what to do.
pub fn read_wav(path: &Path) -> Result<Vec<f32>, EngineError> {
    let fail =
        |error: hound::Error| EngineError(format!("could not read {}: {error}", path.display()));
    let mut reader = hound::WavReader::open(path).map_err(fail)?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE {
        return Err(EngineError(format!(
            "{} is {} Hz audio; the final pass takes {SAMPLE_RATE} Hz WAV files",
            path.display(),
            spec.sample_rate
        )));
    }
    if spec.channels == 0 || spec.channels > 8 {
        return Err(EngineError(format!(
            "{} has an unsupported channel count ({})",
            path.display(),
            spec.channels
        )));
    }
    let frames = u64::from(reader.duration());
    if frames > MAX_READ_WAV_FRAMES {
        return Err(EngineError(format!(
            "{} exceeds the maximum supported length for the final pass",
            path.display()
        )));
    }
    let channels = usize::from(spec.channels);
    let cap = usize::try_from(frames).unwrap_or(0);
    let mut mono = Vec::with_capacity(cap);
    match spec.sample_format {
        hound::SampleFormat::Float => {
            let mut sum = 0.0_f32;
            let mut count = 0_usize;
            for sample in reader.samples::<f32>() {
                sum += sample.map_err(fail)?;
                count += 1;
                if count == channels {
                    if mono.len() as u64 >= MAX_READ_WAV_FRAMES {
                        return Err(EngineError(format!(
                            "{} exceeds the maximum supported length for the final pass",
                            path.display()
                        )));
                    }
                    mono.push(sum / channels as f32);
                    sum = 0.0;
                    count = 0;
                }
            }
            if count > 0 {
                mono.push(sum / count as f32);
            }
        }
        hound::SampleFormat::Int => {
            let scale = (1_i64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            let mut sum = 0.0_f32;
            let mut count = 0_usize;
            for sample in reader.samples::<i32>() {
                sum += sample.map_err(fail)? as f32 / scale;
                count += 1;
                if count == channels {
                    if mono.len() as u64 >= MAX_READ_WAV_FRAMES {
                        return Err(EngineError(format!(
                            "{} exceeds the maximum supported length for the final pass",
                            path.display()
                        )));
                    }
                    mono.push(sum / channels as f32);
                    sum = 0.0;
                    count = 0;
                }
            }
            if count > 0 {
                mono.push(sum / count as f32);
            }
        }
    }
    Ok(mono)
}

/// `(start, end)` sample ranges covering `samples`: cut at the first pause
/// after [`MIN_PIECE`], or at [`MAX_PIECE`].
fn pieces(samples: &[f32]) -> Vec<(usize, usize)> {
    let mut segmenter = PauseSegmenter::default();
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut position = 0;
    for frame in samples.chunks(FRAME_SAMPLES) {
        position += frame.len();
        let paused = segmenter.push(frame).is_some();
        let length = position - start;
        if (paused && length >= MIN_PIECE) || length >= MAX_PIECE {
            pieces.push((start, position));
            start = position;
        }
    }
    if start < samples.len() {
        pieces.push((start, samples.len()));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segmenter::tests::utterance;

    fn seconds(pieces: &[(usize, usize)]) -> Vec<(f32, f32)> {
        pieces
            .iter()
            .map(|&(s, e)| (s as f32 / RATE as f32, e as f32 / RATE as f32))
            .collect()
    }

    #[test]
    fn shared_models_load_once_while_anyone_holds_them() {
        let cache = Mutex::new(Vec::new());
        let loads = std::cell::Cell::new(0);
        let load = || {
            loads.set(loads.get() + 1);
            Ok(loads.get())
        };
        let whisper = Path::new("whisper.gguf");
        let first = shared(&cache, whisper, load).unwrap();
        let second = shared(&cache, whisper, load).unwrap();
        assert!(Arc::ptr_eq(&first, &second), "the second caller shares it");
        let other = shared(&cache, Path::new("silero.gguf"), load).unwrap();
        assert_eq!((*first, *other), (1, 2), "another file is its own model");
        drop((first, second));
        assert_eq!(
            *shared(&cache, whisper, load).unwrap(),
            3,
            "freed once nobody held it, so loaded again"
        );
    }

    #[test]
    fn pieces_end_at_the_first_pause_after_fifteen_seconds() {
        // Sentences of 4 s with 1 s pauses: pauses complete at 4.6, 9.6, 14.6
        // and 19.6 s; the first past 15 s ends the piece.
        let audio = utterance(&[(4_000, 1_000); 5], -70.0);
        let found = seconds(&pieces(&audio));
        assert_eq!(found, [(0.0, 19.6), (19.6, 25.0)]);
    }

    #[test]
    fn pieces_end_at_thirty_seconds_without_a_pause() {
        let mut seed = 5;
        let audio = crate::segmenter::tests::noise(70_000, -20.0, &mut seed);
        let found = seconds(&pieces(&audio));
        assert_eq!(found, [(0.0, 30.0), (30.0, 60.0), (60.0, 70.0)]);
    }

    #[test]
    fn pieces_of_nothing_are_nothing() {
        assert!(pieces(&[]).is_empty());
    }

    #[test]
    fn chunks_join_speech_up_to_the_limit_and_cut_only_between_segments() {
        // Seconds, at a limit of 30 s: 0-10 and 12-25 fit together; 27-40
        // would make 40 s, so it starts the next chunk.
        let s = |seconds: usize| seconds * RATE;
        let segments = [(s(0), s(10)), (s(12), s(25)), (s(27), s(40))];
        assert_eq!(
            seconds(&chunks(&segments, s(30))),
            [(0.0, 25.0), (27.0, 40.0)]
        );
    }

    #[test]
    fn fit_to_speech_ends_a_word_where_its_speech_does() {
        let ms = StreamTime::from_millis;
        let word = |text: &str, start: u64, end: u64| Word::new(text, ms(start), ms(end));
        // Speech 1.0-2.0 s and 2.6-3.5 s. The aligner ran "parken." on to
        // where the next word starts, and started "Næste" in the pause.
        let mut words = vec![
            word("til", 1_500, 1_700),
            word("parken.", 1_700, 2_650),
            word("Næste", 2_500, 2_900),
            word("punkt", 2_900, 3_400),
        ];
        fit_to_speech(
            &mut words,
            &[(ms(1_000), ms(2_000)), (ms(2_600), ms(3_500))],
        );
        let spans: Vec<(u64, u64)> = words
            .iter()
            .map(|w| (w.start.as_micros() / 1_000, w.end.as_micros() / 1_000))
            .collect();
        assert_eq!(
            spans,
            [
                (1_500, 1_700),
                (1_700, 2_000),
                (2_600, 2_900),
                (2_900, 3_400)
            ],
            "the pause stays between the words"
        );
    }

    #[test]
    fn chunks_split_a_segment_longer_than_the_limit_evenly() {
        let s = |seconds: usize| seconds * RATE;
        // 70 s in three parts of 23.3 s, in samples.
        assert_eq!(
            chunks(&[(s(5), s(75))], s(30)),
            [(80_000, 453_333), (453_333, 826_666), (826_666, 1_200_000)]
        );
        assert!(chunks(&[], s(30)).is_empty());
    }
}
