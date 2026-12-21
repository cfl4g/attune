//! The live recognizer: 16 kHz packets in, words with timings out, as the
//! `SpeechRecognizer` contract defines them.
//!
//! The audio is cut into windows, each streamed through a fresh engine
//! stream; each window's words are placed on the stream clock from the time
//! of its first sample. Where a window ends is the live model's
//! ([`Windows`]):
//!
//! - Parakeet Unified (English): at a pause found by [`PauseSegmenter`], or
//!   at 25 s, as Hex streams another app's audio
//!   (`src/transcription/stream.rs`, anomalyco/hex@e8cbeb9).
//! - Nemotron (Danish): at the first pause after 60 s, or at 120 s. Its
//!   cache-aware stream carries what it heard across pauses, and every new
//!   stream starts cold: cut at each pause, FLEURS Danish came out at 32.5 %
//!   word errors and 60 of 930 sentences drifting into another language;
//!   streamed whole, 29.9 % and 44, as in the benchmark. The limit keeps a
//!   stream's token list,
//!   which every update reads, from growing through a long meeting.
//!
//! How the stream's words become events. Parakeet's buffered stream decodes
//! with greedy RNN-T and carries its decoder state from chunk to chunk, so
//! text it has emitted never changes: over the synthetic meeting's 2 minutes
//! (192 updates) the stream never reported tentative text. Only the last word
//! can still grow, when the next chunk adds a subword ("off" then
//! "off-site"). So after each update:
//!
//! - every word followed by another is final: `SpeechEvent::Final` with the
//!   words not sent before;
//! - the last word is the partial: `SpeechEvent::Partial`, sent when it
//!   changed;
//! - when a window ends, the stream is finalized and its remaining words are
//!   final, and an empty partial clears the draft.
//!
//! The meeting's terms. The stream is biased toward them
//! ([`crate::vocabulary`]), but transcribe.cpp rescores a stream's words
//! against its vocabulary only when the stream is finalized, and spelling a
//! term said as two words needs both. So every event's words are spelled
//! as they go, and when a window ends its words are spelled again whole:
//! if that differs from what was sent, the window's words go again as one
//! final, which replaces the earlier words over the same time (the
//! contract's correction). A term thus shows as heard at first and as the
//! person spells it at the next pause.
//!
//! Where the words are placed. A token's time is the 80 ms encoder frame that
//! emitted it, not the span of its speech: on the synthetic meeting a
//! sentence's first word started a median 0.53 s after its speech did (0.31
//! to 0.61 s), and words inside a sentence were 80 ms blips with up to 0.8 s
//! between them, so the ledger split 11 of 29 sentences into two turns at a
//! comma (its 0.6 s turn gap) and 16 of 29 rows showed another second than
//! their speech's. So each word's start moves back to where its speech began
//! ([`place`]), found in the audio by the pause segmenter's own speech test
//! ([`SpeechRuns`]), and each word's end on to where that speech stops.
//!
//! Danish live words are then refined ([`crate::refine`]): each utterance,
//! once it ends ([`Utterances`]), goes to a background thread that hears it
//! again with the final pass's Whisper, and its words come back as a
//! `SpeechEvent::Replace` over the utterance's time, in the first `feed`
//! after they are ready (or at `flush`, which waits a few seconds at most).
//! When Whisper falls behind, older utterances are skipped and keep their
//! draft ([`crate::refine::WAITING`]). From then on
//! the live model's words in a refined stretch are not sent: its last word
//! only becomes final when the next one comes, and a window's end can send
//! its words again, which would put the draft back.

use std::time::Duration;

use attune_core::engine::{AudioPacket, EngineError, SpeechEvent, SpeechRecognizer};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::Word;

use crate::SAMPLE_RATE;
use crate::engine::{EngineStream, EngineStreams};
use crate::refine::{Hearing, Refined, Refiner};
use crate::segmenter::{FRAME_SAMPLES, PauseSegmenter, SpeechRuns, Utterances};
use crate::words::{Token, words};

/// Where a live model's windows end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Windows {
    /// A pause ends a window this long or longer.
    pub shortest: Duration,
    /// A window ends here even without a pause.
    pub longest: Duration,
}

impl Windows {
    /// Every pause ends a window, and none outlasts 25 s (Hex's
    /// `MAX_WINDOW_SAMPLES`).
    pub(crate) const AT_PAUSES: Windows = Windows {
        shortest: Duration::ZERO,
        longest: Duration::from_secs(25),
    };
    /// The first pause after a minute ends a window, and none outlasts two.
    pub(crate) const LONG: Windows = Windows {
        shortest: Duration::from_secs(60),
        longest: Duration::from_secs(120),
    };

    fn samples(duration: Duration) -> usize {
        (duration.as_millis() as usize) * (SAMPLE_RATE as usize / 1_000)
    }
}
/// How far back [`place`] may move a word's start: the model's first word
/// came up to 0.61 s after its speech on the synthetic meeting.
const REACH: Duration = Duration::from_secs(1);
/// Audio kept while idle (no open stream) so a soft consonant onset right
/// before energy crosses [`SILENCE_RMS`] is fed into the new stream intact.
const PREROLL_SAMPLES: usize = 400 * (SAMPLE_RATE as usize / 1_000);
/// Samples batched before waking `attune-speech-engine` (100 ms at 16 kHz,
/// well below the 560 ms chunk size). Cuts cross-thread round-trips and C++
/// FFI calls by ~10x without adding latency.
const FEED_BATCH_SAMPLES: usize = 100 * (SAMPLE_RATE as usize / 1_000);
/// -55 dBFS RMS: below this level (digital silence, muted mic, quiet room)
/// no live speech stream is opened on the GPU.
const SILENCE_RMS: f32 = 0.001_778_279_4;

/// True when `samples` are quieter than [`SILENCE_RMS`] (-55 dBFS).
fn is_silent(samples: &[f32]) -> bool {
    if samples.is_empty() {
        return true;
    }
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    !power.is_finite() || power.sqrt() < SILENCE_RMS
}

/// Where the recognizer gets streams: the engine thread, or a fake in tests.
pub(crate) trait Streams: Send {
    fn prepare(&mut self) -> Result<(), EngineError>;
    fn begin(&mut self) -> Result<Box<dyn LiveStream>, EngineError>;
}

/// One open stream.
pub(crate) trait LiveStream: Send {
    /// Feeds samples; the stream's token rows when they changed.
    fn feed(&mut self, samples: &[f32]) -> Result<Option<Vec<Token>>, EngineError>;
    /// Ends the input; every token row of the stream.
    fn finish(self: Box<Self>) -> Result<Vec<Token>, EngineError>;
}

impl Streams for EngineStreams {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.engine.prepare(self.live)
    }

    fn begin(&mut self) -> Result<Box<dyn LiveStream>, EngineError> {
        Ok(Box::new(self.engine.begin(self.live, &self.terms)?))
    }
}

impl LiveStream for EngineStream {
    fn feed(&mut self, samples: &[f32]) -> Result<Option<Vec<Token>>, EngineError> {
        EngineStream::feed(self, samples)
    }

    fn finish(self: Box<Self>) -> Result<Vec<Token>, EngineError> {
        EngineStream::finish(*self)
    }
}

/// A meeting's live model streaming at 560 ms (by default Parakeet Unified
/// for English, Nemotron 3.5 for Danish, [`crate::LiveModel`]) as a
/// [`SpeechRecognizer`]. Made for each meeting by
/// [`crate::SpeechEngine::recognizer`]; the model it uses stays loaded on
/// the engine thread between meetings that use it.
///
/// Both models decode with greedy RNN-T and carry the decoder's state from
/// chunk to chunk, so what follows holds for either: emitted text never
/// changes, and token times are the encoder frames that emitted them.
pub struct LiveRecognizer {
    /// Declared before `streams`, so an open stream is dropped before the
    /// engine handle, whose drop waits for the engine thread.
    window: Option<Window>,
    /// Danish: where utterances end, and the thread that hears them again.
    /// `None` for English, and after `flush`.
    refining: Option<(Utterances, Refiner)>,
    /// The stretches refined so far, in order; the live model's words in
    /// them are not sent.
    refined: Vec<(StreamTime, StreamTime)>,
    streams: Box<dyn Streams>,
    windows: Windows,
    segmenter: PauseSegmenter,
    /// Where speech starts and stops, for placing words.
    runs: SpeechRuns,
    /// Where the last word of the windows before this one ends.
    spoken_until: Option<StreamTime>,
    /// Samples pushed to the segmenter, modulo its frame, so windows are cut
    /// on its frame boundaries.
    frame_fill: usize,
    /// Where the next packet should start; a packet elsewhere means audio
    /// was missed.
    expected: Option<StreamTime>,
    /// The partial last sent; empty when none is shown.
    partial: Vec<Word>,
    /// Audio buffered while idle (no open stream) so speech onset is preserved.
    preroll: Vec<f32>,
    preroll_origin: Option<StreamTime>,
    /// The meeting's terms, spelled in every event's words. A term said as
    /// two words that land in two events stays two words here; the final
    /// pass, which spells the whole meeting at once, joins them.
    terms: Terms,
}

/// The audio since the last cut and its open stream.
struct Window {
    /// The stream time of the window's first sample.
    origin: StreamTime,
    stream: Box<dyn LiveStream>,
    samples: usize,
    /// Samples buffered until [`FEED_BATCH_SAMPLES`] accumulate (flushed on
    /// `close_window`).
    pending: Vec<f32>,
    /// How many of the stream's words were sent as final.
    settled: usize,
    /// The words sent as final, spelled.
    sent: Vec<Word>,
}

impl LiveRecognizer {
    /// A recognizer of `streams`, refining its words with `hearing` when
    /// there is one.
    pub(crate) fn new(
        streams: Box<dyn Streams>,
        windows: Windows,
        terms: Terms,
        hearing: Option<Box<dyn Hearing>>,
    ) -> Self {
        let refining = hearing.and_then(|hearing| match Refiner::spawn(hearing) {
            Ok(refiner) => Some((Utterances::default(), refiner)),
            Err(error) => {
                eprintln!("attune-asr: {error}; the live words stay unrefined");
                None
            }
        });
        LiveRecognizer {
            streams,
            windows,
            window: None,
            refining,
            refined: Vec::new(),
            segmenter: PauseSegmenter::default(),
            runs: SpeechRuns::default(),
            spoken_until: None,
            frame_fill: 0,
            expected: None,
            partial: Vec::new(),
            preroll: Vec::new(),
            preroll_origin: None,
            terms,
        }
    }

    /// Buffers idle audio up to [`PREROLL_SAMPLES`] without opening a stream.
    fn push_preroll(&mut self, samples: &[f32], at: StreamTime) {
        if self.preroll.is_empty() {
            self.preroll_origin = Some(at);
        }
        self.preroll.extend_from_slice(samples);
        if self.preroll.len() > PREROLL_SAMPLES {
            let drop = self.preroll.len() - PREROLL_SAMPLES;
            self.preroll.drain(..drop);
            self.preroll_origin = self
                .preroll_origin
                .map(|origin| origin.after_samples(drop, SAMPLE_RATE));
        }
    }

    fn clear_preroll(&mut self) {
        self.preroll.clear();
        self.preroll_origin = None;
    }

    /// Feeds `samples`, which start at `at`, to the open window, opening one
    /// first if none is.
    fn stream(
        &mut self,
        samples: &[f32],
        at: StreamTime,
        events: &mut Vec<SpeechEvent>,
    ) -> Result<(), EngineError> {
        let window = match &mut self.window {
            Some(window) => window,
            None => self.window.insert(Window {
                origin: at,
                stream: self.streams.begin()?,
                samples: 0,
                pending: Vec::with_capacity(FEED_BATCH_SAMPLES),
                settled: 0,
                sent: Vec::new(),
            }),
        };
        window.samples += samples.len();
        window.pending.extend_from_slice(samples);
        if window.pending.len() < FEED_BATCH_SAMPLES {
            return Ok(());
        }
        let batch = std::mem::replace(&mut window.pending, Vec::with_capacity(FEED_BATCH_SAMPLES));
        if let Some(tokens) = window.stream.feed(&batch)? {
            let found = place(words(&tokens, window.origin), &self.runs, self.spoken_until);
            // Every word followed by another is final; the last may grow.
            let settled = found.len().saturating_sub(1).max(window.settled);
            if settled > window.settled {
                let words = self.terms.spell(found[window.settled..settled].to_vec());
                window.sent.extend(words.iter().cloned());
                let words = unrefined(&self.refined, words);
                if !words.is_empty() {
                    events.push(SpeechEvent::Final(words));
                }
                window.settled = settled;
            }
            let partial = unrefined(
                &self.refined,
                self.terms
                    .spell(found.get(settled..).unwrap_or_default().to_vec()),
            );
            if partial != self.partial {
                events.push(SpeechEvent::Partial(partial.clone()));
                self.partial = partial;
            }
        }
        Ok(())
    }

    /// Finalizes the open window: its remaining words become final and the
    /// partial is cleared.
    fn close_window(&mut self, events: &mut Vec<SpeechEvent>) -> Result<(), EngineError> {
        self.clear_preroll();
        let Some(mut window) = self.window.take() else {
            return Ok(());
        };
        if !window.pending.is_empty() {
            window.stream.feed(&window.pending)?;
        }
        let tokens = window.stream.finish()?;
        let found = place(words(&tokens, window.origin), &self.runs, self.spoken_until);
        if let Some(last) = found.last() {
            self.spoken_until = Some(last.end);
            // Later words start after this one; earlier speech can't hold them.
            self.runs.forget_before(last.end - REACH);
        }
        // Spelled whole, and rescored by the stream's finalize: the sent
        // words go again when either changed them.
        let all = self.terms.spell(found);
        let kept = all.len() >= window.sent.len()
            && all.iter().zip(&window.sent).all(|(a, b)| a.text == b.text);
        let rest = if kept {
            &all[window.sent.len()..]
        } else {
            &all[..]
        };
        let rest = unrefined(&self.refined, rest.to_vec());
        if !rest.is_empty() {
            events.push(SpeechEvent::Final(rest));
        }
        if !self.partial.is_empty() {
            self.partial.clear();
            events.push(SpeechEvent::Partial(Vec::new()));
        }
        Ok(())
    }

    /// Sends what refinement heard, and keeps where, so the live model's
    /// words there are not sent again.
    fn send_refined(&mut self, refined: Vec<Refined>, events: &mut Vec<SpeechEvent>) {
        for Refined { from, to, words } in refined {
            self.refined.push((from, to));
            events.push(SpeechEvent::Replace { from, to, words });
        }
    }
}

/// `words` less those whose middle lies in a `refined` stretch.
fn unrefined(refined: &[(StreamTime, StreamTime)], mut words: Vec<Word>) -> Vec<Word> {
    words.retain(|word| {
        let middle = word.start + word.end.since(word.start) / 2;
        // Stretches follow each other, so the last that starts before the
        // middle is the one that reaches furthest.
        let before = refined.partition_point(|&(from, _)| from <= middle);
        !before
            .checked_sub(1)
            .is_some_and(|index| middle < refined[index].1)
    });
    words
}

impl SpeechRecognizer for LiveRecognizer {
    fn prepare(&mut self) -> Result<(), EngineError> {
        self.streams.prepare()
    }

    fn feed(&mut self, packet: &AudioPacket) -> Result<Vec<SpeechEvent>, EngineError> {
        if packet.sample_rate != SAMPLE_RATE {
            return Err(EngineError(format!(
                "the speech recognizer takes 16 kHz audio; this packet is {} Hz",
                packet.sample_rate
            )));
        }
        let mut events = Vec::new();
        // Audio was missed (a full queue): the window's audio would run on
        // across the hole and misplace every later word, so it ends here.
        if self.expected.is_some_and(|expected| {
            packet.start.as_micros().abs_diff(expected.as_micros()) > SAMPLE_MICROS
        }) {
            self.close_window(&mut events)?;
            if let Some((utterances, refiner)) = &mut self.refining
                && let Some(utterance) = utterances.finish()
            {
                refiner.refine(utterance);
            }
        }
        self.expected = Some(packet.end());
        let mut rest: &[f32] = &packet.samples;
        let mut at = packet.start;
        while !rest.is_empty() {
            let (piece, tail) = rest.split_at(rest.len().min(FRAME_SAMPLES - self.frame_fill));
            self.runs.push(piece, at);
            if self.window.is_some() {
                self.stream(piece, at, &mut events)?;
            } else if is_silent(piece) {
                self.push_preroll(piece, at);
            } else {
                let mut buffered = std::mem::take(&mut self.preroll);
                let origin = self.preroll_origin.take().unwrap_or(at);
                buffered.extend_from_slice(piece);
                self.stream(&buffered, origin, &mut events)?;
            }
            if let Some((utterances, refiner)) = &mut self.refining
                && let Some(utterance) = utterances.push(piece, at)
            {
                refiner.refine(utterance);
            }
            self.frame_fill = (self.frame_fill + piece.len()) % FRAME_SAMPLES;
            let paused = self.segmenter.push(piece).is_some();
            let length = self.window.as_ref().map_or(0, |window| window.samples);
            let full = length >= Windows::samples(self.windows.longest);
            if (paused && length >= Windows::samples(self.windows.shortest)) || full {
                self.close_window(&mut events)?;
            }
            at = at.after_samples(piece.len(), SAMPLE_RATE);
            rest = tail;
        }
        if let Some((_, refiner)) = &self.refining {
            let refined = refiner.refined();
            self.send_refined(refined, &mut events);
        }
        Ok(events)
    }

    /// Also ends refinement: the utterance being heard and the last are
    /// refined when Whisper hears them within [`crate::refine::STOP_WAIT`]
    /// (about a second each on a GPU of its own), and the rest keep their
    /// draft for the final pass to replace.
    fn flush(&mut self) -> Result<Vec<SpeechEvent>, EngineError> {
        let mut events = Vec::new();
        self.close_window(&mut events)?;
        if let Some((mut utterances, refiner)) = self.refining.take() {
            let refined = refiner.finish(utterances.finish());
            self.send_refined(refined, &mut events);
        }
        Ok(events)
    }
}

/// Places `words` where they were spoken, by `runs`. A word starts where
/// the run of speech it is in began, when that run began after the word
/// before (`previous_end` for the first); right after the word before, when
/// the speech went on from it into this one. It ends where its run of speech
/// stops, unless the next word starts first. Neither moves more than
/// [`REACH`], and a time in a quiet stretch stays. So the gap between two
/// words is the pause in the audio, which is what the ledger splits turns
/// by. No word ends after the next one starts: the model's token times can
/// overlap (" We" ending at 56.54 s, " decided" starting at 56.46 s), and a
/// final replaces every earlier word it overlaps, so the ledger would drop
/// the first.
fn place(
    mut words: Vec<Word>,
    runs: &SpeechRuns,
    mut previous_end: Option<StreamTime>,
) -> Vec<Word> {
    for index in 0..words.len() {
        let next_start = words.get(index + 1).map(|next| next.start);
        let word = &mut words[index];
        let earliest = (word.start - REACH).max(previous_end.unwrap_or(StreamTime::ZERO));
        if let Some(run) = runs.before(word.start) {
            let start = if previous_end.is_none_or(|end| run.start > end) {
                // The speech began after the word before: here.
                Some(run.start.max(earliest))
            } else if SpeechRuns::lasts_until(run, word.start) {
                // The speech went on from the word before into this one.
                Some(earliest)
            } else {
                None
            };
            if let Some(start) = start {
                word.start = word.start.min(start);
            }
        }
        if let Some(run) = runs.before(word.end)
            && SpeechRuns::lasts_until(run, word.end)
        {
            word.end = word.end.max(run.end.min(word.end + REACH));
        }
        if let Some(next) = next_start {
            word.end = word.end.min(next);
        }
        word.end = word.end.max(word.start);
        previous_end = Some(word.end);
    }
    words
}

/// One sample at 16 kHz, in microseconds: the tolerance for a packet's start.
const SAMPLE_MICROS: u64 = 1_000_000 / SAMPLE_RATE as u64;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segmenter::tests::utterance;
    use attune_core::engine::AudioKind;
    use std::sync::{Arc, Mutex};
    use transcribe_cpp::CancelToken;

    /// A stream that spells one more token each time `every` more samples
    /// arrive, from a script, and records the windows it was opened for.
    struct Fake {
        script: Vec<Token>,
        every: usize,
        log: Arc<Mutex<Vec<usize>>>,
        fail_prepare: bool,
    }

    struct FakeStream {
        script: Vec<Token>,
        every: usize,
        fed: usize,
        shown: usize,
        log: Arc<Mutex<Vec<usize>>>,
    }

    impl Streams for Fake {
        fn prepare(&mut self) -> Result<(), EngineError> {
            if self.fail_prepare {
                return Err(EngineError("no model".into()));
            }
            Ok(())
        }

        fn begin(&mut self) -> Result<Box<dyn LiveStream>, EngineError> {
            self.log.lock().unwrap().push(0);
            Ok(Box::new(FakeStream {
                script: self.script.clone(),
                every: self.every,
                fed: 0,
                shown: 0,
                log: self.log.clone(),
            }))
        }
    }

    impl LiveStream for FakeStream {
        fn feed(&mut self, samples: &[f32]) -> Result<Option<Vec<Token>>, EngineError> {
            self.fed += samples.len();
            *self.log.lock().unwrap().last_mut().unwrap() = self.fed;
            let show = (self.fed / self.every).min(self.script.len());
            if show == self.shown {
                return Ok(None);
            }
            self.shown = show;
            Ok(Some(self.script[..show].to_vec()))
        }

        fn finish(self: Box<Self>) -> Result<Vec<Token>, EngineError> {
            Ok(self.script[..self.shown.max(1).min(self.script.len())].to_vec())
        }
    }

    fn token(text: &str, t0: i64) -> Token {
        Token {
            text: text.into(),
            t0,
            t1: t0 + 80,
            p: 1.0,
        }
    }

    fn recognizer(script: Vec<Token>, every: usize) -> (LiveRecognizer, Arc<Mutex<Vec<usize>>>) {
        spelling(script, every, Terms::default())
    }

    fn spelling(
        script: Vec<Token>,
        every: usize,
        terms: Terms,
    ) -> (LiveRecognizer, Arc<Mutex<Vec<usize>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            script,
            every,
            log: log.clone(),
            fail_prepare: false,
        };
        (
            LiveRecognizer::new(Box::new(fake), Windows::AT_PAUSES, terms, None),
            log,
        )
    }

    /// Feeds `audio` in 10 ms packets from `start`, as capture delivers it.
    fn feed(recognizer: &mut LiveRecognizer, audio: &[f32], start: StreamTime) -> Vec<SpeechEvent> {
        let mut events = Vec::new();
        let mut at = start;
        for chunk in audio.chunks(160) {
            let packet = AudioPacket {
                kind: AudioKind::Microphone,
                start: at,
                sample_rate: SAMPLE_RATE,
                samples: Arc::from(chunk),
            };
            at = packet.end();
            events.extend(recognizer.feed(&packet).unwrap());
        }
        events
    }

    fn texts(words: &[Word]) -> Vec<&str> {
        words.iter().map(|w| w.text.as_str()).collect()
    }

    fn describe(events: &[SpeechEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                SpeechEvent::Partial(words) => format!("partial {}", texts(words).join(" ")),
                SpeechEvent::Final(words) => format!("final {}", texts(words).join(" ")),
                SpeechEvent::Replace { words, .. } => {
                    format!("replace {}", texts(words).join(" "))
                }
            })
            .collect()
    }

    #[test]
    fn recognizer_sends_followed_words_as_final_and_the_last_as_partial() {
        let script = vec![
            token(" Ask", 100),
            token(" not", 300),
            token(" wh", 500),
            token("at", 580),
        ];
        // One token per 100 ms of audio, in a window with no pause.
        let (mut recognizer, _) = recognizer(script, 1_600);
        let events = feed(&mut recognizer, &vec![0.1; 1_600 * 5], StreamTime::ZERO);
        assert_eq!(
            describe(&events),
            [
                "partial Ask",
                "final Ask",
                "partial not",
                "final not",
                "partial wh",
                "partial what",
            ]
        );
        let flushed = recognizer.flush().unwrap();
        assert_eq!(describe(&flushed), ["final what", "partial "]);
    }

    #[test]
    fn recognizer_spells_the_meetings_terms_in_its_words() {
        let script = vec![
            token(" We", 100),
            token(" use", 300),
            token(" type", 500),
            token(" safe", 700),
            token(" and", 900),
            token(" ledger", 1_100),
            token("line", 1_180),
        ];
        let terms = Terms::new(["TypeSafe", "Ledgerline"]);
        let (mut recognizer, _) = spelling(script, 1_600, terms);
        let mut events = feed(&mut recognizer, &vec![0.1; 1_600 * 9], StreamTime::ZERO);
        events.extend(recognizer.flush().unwrap());
        let finals: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                SpeechEvent::Final(words) => Some(texts(words)),
                SpeechEvent::Partial(_) | SpeechEvent::Replace { .. } => None,
            })
            .flatten()
            .collect();
        // "type" was final before "safe" arrived, so the two go apart at
        // first; the window's end sends its words again, spelled whole, over
        // the same time. A term said as one word is spelled at once.
        assert_eq!(
            finals,
            [
                "We",
                "use",
                "type",
                "safe",
                "and", //
                "We",
                "use",
                "TypeSafe",
                "and",
                "Ledgerline"
            ]
        );
        let mut ledger = attune_core::ledger::TranscriptLedger::new();
        for event in events {
            ledger.apply(&attune_core::engine::EngineEvent::Speech(event));
        }
        let shown: Vec<String> = ledger.turns().iter().map(|t| t.final_text()).collect();
        assert_eq!(shown.join(" "), "We use TypeSafe and Ledgerline");
    }

    #[test]
    fn recognizer_places_each_window_from_its_first_sample_after_a_pause() {
        // Speech, a pause that ends the first window, then more speech.
        let audio = utterance(&[(4_000, 1_000), (2_000, 0)], -70.0);
        let script = vec![token(" One", 200), token(" two", 400)];
        let (mut recognizer, windows) = recognizer(script, 16_000);
        let start = StreamTime::from_millis(30_000);
        let events = feed(&mut recognizer, &audio, start);
        let events: Vec<SpeechEvent> = events
            .into_iter()
            .chain(recognizer.flush().unwrap())
            .collect();
        let finals: Vec<&Word> = events
            .iter()
            .filter_map(|event| match event {
                SpeechEvent::Final(words) => Some(words.iter()),
                SpeechEvent::Partial(_) | SpeechEvent::Replace { .. } => None,
            })
            .flatten()
            .collect();
        // The pause is found when 600 ms of it have passed: at 4.6 s, on the
        // segmenter's 20 ms frames.
        let windows = windows.lock().unwrap().clone();
        assert_eq!(windows, [4_600 * 16, 2_400 * 16]);
        let starts: Vec<u64> = finals.iter().map(|w| w.start.as_micros() / 1_000).collect();
        // Each window's words on the stream clock from its first sample.
        // "two" moves back to where the speech it is in starts (30.3 s: the
        // first burst, before any quiet, sets the noise floor); the second
        // window's "One" lies in the pause and keeps its time.
        assert_eq!(
            starts,
            [30_200, 30_300, 30_000 + 4_600 + 200, 30_000 + 4_600 + 400]
        );
    }

    #[test]
    fn recognizer_places_words_where_their_speech_starts_and_stops() {
        // Room noise, then speech with a 300 ms pause and a 900 ms pause:
        // speech at 0.3-1.1 s, 1.4-2.0 s and 2.9-3.5 s.
        let audio = utterance(&[(0, 300), (800, 300), (600, 900), (600, 500)], -70.0);
        // The model's tokens come late and last one 80 ms frame, as
        // Parakeet's do: each run's first word 500 ms after its speech.
        let script = vec![
            token(" Alpha", 800),
            token(" bravo", 1_000),
            token(" charlie", 1_900),
            token(" delta", 3_400),
        ];
        let (mut recognizer, windows) = recognizer(script, 8_000);
        let mut events = feed(&mut recognizer, &audio, StreamTime::ZERO);
        events.extend(recognizer.flush().unwrap());
        assert_eq!(windows.lock().unwrap().len(), 1, "one window, no cut");
        let mut ledger = attune_core::ledger::TranscriptLedger::new();
        for event in events {
            ledger.apply(&attune_core::engine::EngineEvent::Speech(event));
        }
        // No speaker engine here: decide every word's speaker, as Stop does,
        // so the words leave the turn that waits for one.
        ledger.finalize_drafts();
        // The ledger splits turns at pauses over 0.6 s: only at the 900 ms
        // one. Each turn starts where its speech does.
        let turns: Vec<(String, u64)> = ledger
            .turns()
            .iter()
            .map(|turn| {
                (
                    turn.final_text(),
                    turn.words[0].word.start.as_micros() / 1_000,
                )
            })
            .collect();
        assert_eq!(
            turns,
            [
                ("Alpha bravo charlie".to_string(), 300),
                ("delta".to_string(), 2_900)
            ]
        );
        let spans: Vec<(u64, u64)> = ledger
            .turns()
            .iter()
            .flat_map(|turn| &turn.words)
            .map(|w| {
                (
                    w.word.start.as_micros() / 1_000,
                    w.word.end.as_micros() / 1_000,
                )
            })
            .collect();
        assert_eq!(
            spans,
            [(300, 1_000), (1_000, 1_100), (1_400, 2_000), (2_900, 3_500)],
            "words cover their speech, end to end, and the pauses stay"
        );
    }

    #[test]
    fn recognizer_ends_a_window_where_audio_was_missed() {
        let script = vec![token(" Hello", 0)];
        let (mut recognizer, windows) = recognizer(script, 800);
        let first = feed(&mut recognizer, &vec![0.1; 1_600], StreamTime::ZERO);
        assert_eq!(describe(&first), ["partial Hello"]);
        // The next packet starts 500 ms after the last one ended.
        let second = feed(
            &mut recognizer,
            &vec![0.1; 1_600],
            StreamTime::from_millis(600),
        );
        assert_eq!(
            describe(&second),
            ["final Hello", "partial ", "partial Hello"],
            "the first window ends before the gap; the second starts after it"
        );
        let Some(SpeechEvent::Partial(words)) = second.last() else {
            panic!("{second:?}");
        };
        assert_eq!(words[0].start, StreamTime::from_millis(600));
        assert_eq!(windows.lock().unwrap().len(), 2);
    }

    #[test]
    fn recognizer_ends_a_window_at_25_seconds_of_unbroken_speech() {
        let (mut recognizer, windows) = recognizer(vec![token(" la", 0)], 1_000_000);
        // Loud noise for 30 s: no pause to cut at.
        let mut seed = 1;
        let audio = crate::segmenter::tests::noise(30_000, -20.0, &mut seed);
        feed(&mut recognizer, &audio, StreamTime::ZERO);
        assert_eq!(windows.lock().unwrap().clone(), [25 * 16_000, 5 * 16_000]);
    }

    #[test]
    fn recognizer_with_long_windows_streams_through_pauses_until_a_minute() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            script: vec![token(" hej", 0)],
            every: 1_000_000,
            log: log.clone(),
            fail_prepare: false,
        };
        let mut recognizer =
            LiveRecognizer::new(Box::new(fake), Windows::LONG, Terms::default(), None);
        // Sentences of 4 s with 1 s pauses for 70 s: a pause every 5 s.
        let audio = utterance(&[(4_000, 1_000); 14], -70.0);
        feed(&mut recognizer, &audio, StreamTime::ZERO);
        recognizer.flush().unwrap();
        // One stream through the pauses; the first pause after 60 s, which
        // the segmenter finds 600 ms into it (at 64.6 s), ends it.
        assert_eq!(log.lock().unwrap().clone(), [64_600 * 16, 5_400 * 16]);
    }

    #[test]
    fn recognizer_with_long_windows_ends_one_at_two_minutes_without_a_pause() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            script: vec![token(" hej", 0)],
            every: 1_000_000,
            log: log.clone(),
            fail_prepare: false,
        };
        let mut recognizer =
            LiveRecognizer::new(Box::new(fake), Windows::LONG, Terms::default(), None);
        let mut seed = 2;
        let audio = crate::segmenter::tests::noise(130_000, -20.0, &mut seed);
        feed(&mut recognizer, &audio, StreamTime::ZERO);
        assert_eq!(log.lock().unwrap().clone(), [120 * 16_000, 10 * 16_000]);
    }

    /// Hears each utterance as the next of `said` (words from the
    /// utterance's start, in ms), and tells `heard` how long each was.
    struct Hears {
        said: Vec<Vec<(&'static str, u64, u64)>>,
        heard: std::sync::mpsc::Sender<usize>,
    }

    impl Hearing for Hears {
        fn prepare(&mut self) {}

        fn hear(&mut self, samples: &[f32], _: &CancelToken) -> Result<Vec<Word>, EngineError> {
            let said = if self.said.is_empty() {
                Vec::new()
            } else {
                self.said.remove(0)
            };
            self.heard.send(samples.len()).unwrap();
            let ms = StreamTime::from_millis;
            Ok(said
                .into_iter()
                .map(|(text, start, end)| Word::new(text, ms(start), ms(end)))
                .collect())
        }
    }

    #[test]
    fn recognizer_replaces_each_finished_utterance_with_what_refinement_heard() {
        // 300 ms of room, "Hej med dig." until 1.3 s, 2 s of quiet, "Ja."
        // from 3.3 to 4.3 s, and 500 ms of quiet.
        let audio = utterance(&[(0, 300), (1_000, 2_000), (1_000, 500)], -70.0);
        // The live model's draft, a token each 1.2 s of audio: "mæd" turns
        // final only at 3.6 s, after the first utterance has been refined.
        let script = vec![token(" Hej", 400), token(" mæd", 900), token(" ja", 3_500)];
        let (heard, lengths) = std::sync::mpsc::channel();
        let hears = Hears {
            said: vec![
                vec![
                    ("Hej", 300, 600),
                    ("med", 600, 1_000),
                    ("dig.", 1_000, 1_300),
                ],
                // From the second utterance's start, 2.85 s.
                vec![("Ja.", 450, 1_450)],
            ],
            heard,
        };
        let fake = Fake {
            script,
            every: 19_200,
            log: Arc::default(),
            fail_prepare: false,
        };
        let mut recognizer = LiveRecognizer::new(
            Box::new(fake),
            Windows::LONG,
            Terms::default(),
            Some(Box::new(hears)),
        );
        let split = 3_000 * 16;
        let mut events = feed(&mut recognizer, &audio[..split], StreamTime::ZERO);
        // The first utterance ended 1.66 s into the quiet (2.96 s), from
        // the start of the audio (the room before it is its pre-roll).
        assert_eq!(lengths.recv().unwrap(), 2_960 * 16);
        // Its words are on their way back; give them a moment, so they
        // arrive before the draft's "mæd" turns final.
        std::thread::sleep(Duration::from_millis(50));
        events.extend(feed(
            &mut recognizer,
            &audio[split..],
            StreamTime::from_millis(3_000),
        ));
        events.extend(recognizer.flush().unwrap());
        // The second: from 450 ms before its speech to the end of the audio,
        // which flush finishes and waits for.
        assert_eq!(lengths.try_recv().unwrap(), (4_800 - 2_850) * 16);

        let replaced: Vec<(u64, u64)> = events
            .iter()
            .filter_map(|event| match event {
                SpeechEvent::Replace { from, to, .. } => {
                    Some((from.as_micros() / 1_000, to.as_micros() / 1_000))
                }
                _ => None,
            })
            .collect();
        assert_eq!(replaced, [(0, 2_960), (2_850, 4_800)]);
        let first = events
            .iter()
            .position(|event| matches!(event, SpeechEvent::Replace { .. }))
            .unwrap();
        assert!(
            !describe(&events[first..]).iter().any(|e| e.contains("mæd")),
            "the draft is not sent again once refined: {:?}",
            describe(&events)
        );
        let mut ledger = attune_core::ledger::TranscriptLedger::new();
        for event in events {
            ledger.apply(&attune_core::engine::EngineEvent::Speech(event));
        }
        ledger.finalize_drafts();
        let turns: Vec<(String, u64)> = ledger
            .turns()
            .iter()
            .map(|turn| {
                (
                    turn.final_text(),
                    turn.words[0].word.start.as_micros() / 1_000,
                )
            })
            .collect();
        assert_eq!(
            turns,
            [
                ("Hej med dig.".to_string(), 300),
                ("Ja.".to_string(), 3_300)
            ],
            "refinement's words, at their times"
        );
    }

    /// Hears each utterance `slowness` times slower than real time, in
    /// 10 ms steps, giving up between two once cancelled, as Whisper gives up
    /// between decode steps. Counts the runs begun, and says whether one is
    /// under way.
    struct Slow {
        slowness: usize,
        began: Arc<Mutex<usize>>,
        busy: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Hearing for Slow {
        fn prepare(&mut self) {}

        fn hear(&mut self, samples: &[f32], stop: &CancelToken) -> Result<Vec<Word>, EngineError> {
            use std::sync::atomic::Ordering;
            self.busy.store(true, Ordering::SeqCst);
            *self.began.lock().unwrap() += 1;
            for _ in 0..samples.len() * self.slowness / 160 {
                if stop.is_cancelled() {
                    self.busy.store(false, Ordering::SeqCst);
                    return Err(EngineError("aborted".into()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            self.busy.store(false, Ordering::SeqCst);
            let ms = StreamTime::from_millis;
            Ok(vec![Word::new("refined", ms(450), ms(1_450))])
        }
    }

    #[test]
    fn recognizer_stops_within_the_bound_when_refinement_is_far_behind() {
        use std::sync::atomic::Ordering;
        // 1.4 s of room, then 40 sentences of 1 s with 2 s of quiet: each
        // one window of the live model and one utterance; the last is cut
        // by Stop.
        let count = 40;
        let mut audio = utterance(&[(0, 1_400)], -70.0);
        for number in 0..count {
            let mut sentence = utterance(&[(1_000, 2_000)], -70.0);
            if number + 1 == count {
                sentence.truncate(16_000 * 3 / 2);
            }
            audio.extend(sentence);
        }
        // The draft: one word in each window's sentence.
        let fake = Fake {
            script: vec![token(" hej", 1_900)],
            every: 1_000,
            log: Arc::default(),
            fail_prepare: false,
        };
        let began = Arc::new(Mutex::new(0));
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let slow = Slow {
            slowness: 4,
            began: began.clone(),
            busy: busy.clone(),
        };
        let mut recognizer = LiveRecognizer::new(
            Box::new(fake),
            Windows::AT_PAUSES,
            Terms::default(),
            Some(Box::new(slow)),
        );
        // Fed faster than real time: refinement, 4 times slower than real
        // time, is still on the first utterance at Stop, with 39 to come.
        let mut events = feed(&mut recognizer, &audio, StreamTime::ZERO);

        let clock = attune_core::clock::system();
        let stopping = clock.now();
        events.extend(recognizer.flush().unwrap());
        let stopped = clock.now().duration_since(stopping);
        assert!(
            stopped < crate::refine::STOP_WAIT + Duration::from_secs(1),
            "Stop took {stopped:?}"
        );
        assert!(
            !busy.load(Ordering::SeqCst),
            "Whisper is free once Stop returns"
        );
        assert_eq!(*began.lock().unwrap(), 1, "only the first was heard");

        // Nothing was refined, and every sentence keeps its draft word.
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SpeechEvent::Replace { .. }))
        );
        let mut ledger = attune_core::ledger::TranscriptLedger::new();
        for event in events {
            ledger.apply(&attune_core::engine::EngineEvent::Speech(event));
        }
        ledger.finalize_drafts();
        let seconds: Vec<u64> = ledger
            .turns()
            .iter()
            .flat_map(|turn| &turn.words)
            .map(|word| word.word.start.as_micros() / 1_000_000)
            .collect();
        let sentences: Vec<u64> = (0..count as u64).map(|n| 1 + 3 * n).collect();
        assert_eq!(seconds, sentences, "a word in each sentence");
    }

    #[test]
    fn recognizer_refuses_audio_that_is_not_16_khz() {
        let (mut recognizer, _) = recognizer(Vec::new(), 1);
        let packet = AudioPacket {
            kind: AudioKind::System,
            start: StreamTime::ZERO,
            sample_rate: 48_000,
            samples: Arc::from(vec![0.0; 480]),
        };
        let error = recognizer.feed(&packet).unwrap_err();
        assert!(error.0.contains("16 kHz"), "{error}");
    }

    #[test]
    fn recognizer_reports_a_prepare_failure() {
        let mut recognizer = LiveRecognizer::new(
            Box::new(Fake {
                script: Vec::new(),
                every: 1,
                log: Arc::default(),
                fail_prepare: true,
            }),
            Windows::AT_PAUSES,
            Terms::default(),
            None,
        );
        assert_eq!(recognizer.prepare(), Err(EngineError("no model".into())));
    }

    #[test]
    fn recognizer_flush_without_audio_sends_nothing() {
        let (mut recognizer, windows) = recognizer(vec![token(" x", 0)], 1);
        assert_eq!(recognizer.flush().unwrap(), []);
        assert!(windows.lock().unwrap().is_empty());
    }

    #[test]
    fn recognizer_skips_opening_a_stream_on_silence_and_keeps_preroll() {
        let (mut recognizer, windows) = recognizer(vec![token(" Hello", 100)], 1_600);
        // Five seconds of digital silence opens no stream at all.
        let events = feed(
            &mut recognizer,
            &vec![0.0; SAMPLE_RATE as usize * 5],
            StreamTime::ZERO,
        );
        assert!(events.is_empty());
        assert!(
            windows.lock().unwrap().is_empty(),
            "silence must not open a live speech stream"
        );
        // Once speech arrives, the stream opens with the 320 ms pre-roll plus
        // the speech audio.
        let speech_start = StreamTime::from_millis(5_000);
        feed(&mut recognizer, &vec![0.2; 1_600], speech_start);
        recognizer.flush().unwrap();
        let sizes = windows.lock().unwrap().clone();
        assert_eq!(sizes.len(), 1);
        assert_eq!(sizes[0], PREROLL_SAMPLES + 1_600);
    }
}
