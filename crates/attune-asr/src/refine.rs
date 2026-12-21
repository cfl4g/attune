//! Live refinement, Danish only: each finished utterance is heard again by
//! the final pass's Whisper, and its words replace Nemotron's live draft.
//! It is
//! always on for Danish and never for English, whose live words are already
//! the final pass's quality (ADR 0005).
//!
//! The recognizer finds where an utterance ends
//! ([`crate::segmenter::Utterances`]) and hands it to a [`Refiner`], whose
//! thread runs a [`FinalPass`] over it: Silero finds the speech, Whisper
//! decodes it with `da` and aligned word times. Its words come back to the
//! recognizer, which sends them as a `SpeechEvent::Replace` over the
//! utterance's time, so the ledger keeps the turns and their speakers. The
//! live draft never waits for it. The final pass's models come from the
//! cache every final pass shares, so the refinement and the finisher hold
//! one Whisper between them. A missing Whisper (still downloading) leaves
//! the draft as it is.
//!
//! Refinement never holds up the meeting or its Stop. When Whisper is
//! slower than speech (a GPU shared with other work), at most
//! [`WAITING`] utterances wait while one is heard, and a new one skips
//! the oldest, so what is refined is what was just said. At Stop the
//! utterances still waiting are skipped too, and the refiner hears only the
//! one it is on and the last, for at most [`STOP_WAIT`] once Whisper is
//! loaded; then that run is cancelled, so the final pass has Whisper to
//! itself at once. Unrefined stretches keep their draft, which the final
//! pass replaces.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use attune_core::engine::EngineError;
use attune_core::language::Language;
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::Word;
use transcribe_cpp::CancelToken;

use crate::segmenter::Utterance;
use crate::{FinalPass, SpeechModel};

/// What hears an utterance again: Whisper, or a fake in tests.
pub(crate) trait Hearing: Send {
    /// Loads the model, so the first utterance does not wait for it.
    fn prepare(&mut self);
    /// Every word in `samples` (16 kHz), from time zero. Ends early, with
    /// an error, once `stop` is cancelled.
    fn hear(&mut self, samples: &[f32], stop: &CancelToken) -> Result<Vec<Word>, EngineError>;
}

/// How a meeting in `language` refines its live words: Danish meetings
/// with the final pass's Whisper from `models_dir` (never downloading it
/// mid-meeting) and the meeting's terms; English meetings not at all.
pub(crate) fn hearing(
    language: Language,
    models_dir: PathBuf,
    terms: Terms,
) -> Option<Box<dyn Hearing>> {
    match language {
        Language::Danish => Some(Box::new(Whisper {
            pass: FinalPass::new(models_dir, false),
            terms,
        })),
        Language::English => None,
    }
}

struct Whisper {
    pass: FinalPass,
    terms: Terms,
}

impl Hearing for Whisper {
    fn prepare(&mut self) {
        // Not downloaded yet: each utterance tries again.
        self.pass.load(SpeechModel::Whisper).ok();
    }

    fn hear(&mut self, samples: &[f32], stop: &CancelToken) -> Result<Vec<Word>, EngineError> {
        self.pass.transcribe_samples_until(
            samples,
            Language::Danish,
            SpeechModel::Whisper,
            &self.terms,
            stop,
        )
    }
}

/// How many utterances wait while one is heard; a new one beyond them skips
/// the oldest. Whisper's cost is mostly per utterance (every utterance, up
/// to 12 s, is one window), so a count bounds how long the newest waits:
/// at most three runs. Two is enough never to skip when Whisper keeps up:
/// on the Alvenir test meeting (`docs/danish.md`) refined words came out at
/// most 3.27 s after the cut, and utterances end at least 1.9 s apart
/// (250 ms of speech and 1.65 s of quiet), so no more than two end during
/// one run.
pub(crate) const WAITING: usize = 2;

/// How long Stop waits for the utterances it still hears: the one being
/// heard and the last. Two runs take about 1.6 s when Whisper keeps up
/// (0.82 s at the 90th percentile on the Alvenir test meeting); a GPU too
/// busy for that would make Stop wait on work the final pass redoes.
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(3);

/// An utterance heard again: its words replace the live ones from `from`
/// until `to`.
#[derive(Debug, PartialEq)]
pub(crate) struct Refined {
    pub from: StreamTime,
    pub to: StreamTime,
    pub words: Vec<Word>,
}

/// The utterances waiting to be heard, oldest first, and whether more may
/// come.
struct Queue {
    waiting: VecDeque<Utterance>,
    open: bool,
    /// Whether a skipped utterance has been reported.
    reported: bool,
}

/// The queue the recognizer fills and the refiner thread empties.
struct Inbox {
    queue: Mutex<Queue>,
    arrived: Condvar,
}

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The oldest waiting utterance; `None` once the queue is closed and
    /// empty.
    fn next(&self) -> Option<Utterance> {
        let mut queue = self.lock();
        loop {
            if let Some(utterance) = queue.waiting.pop_front() {
                return Some(utterance);
            }
            if !queue.open {
                return None;
            }
            queue = self.arrived.wait(queue).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The `attune-refine` thread: utterances in, in order; their words out, in
/// the same order, less those skipped.
pub(crate) struct Refiner {
    inbox: Arc<Inbox>,
    /// Cancels the run under way.
    stop: CancelToken,
    results: Receiver<Refined>,
    /// Disconnects when the model is loaded (or the thread has ended).
    prepared: Receiver<()>,
    /// Disconnects when the thread has ended.
    ended: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Refiner {
    pub(crate) fn spawn(mut hearing: Box<dyn Hearing>) -> Result<Refiner, EngineError> {
        let inbox = Arc::new(Inbox {
            queue: Mutex::new(Queue {
                waiting: VecDeque::new(),
                open: true,
                reported: false,
            }),
            arrived: Condvar::new(),
        });
        let stop = CancelToken::new();
        let (done, results) = mpsc::channel();
        let (preparing, prepared) = mpsc::channel::<()>();
        let (ending, ended) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("attune-refine".into())
            .spawn({
                let inbox = inbox.clone();
                let stop = stop.clone();
                move || {
                    let _ending = ending;
                    hearing.prepare();
                    drop(preparing);
                    let mut reported = false;
                    while let Some(utterance) = inbox.next() {
                        let heard = hearing.hear(&utterance.samples, &stop);
                        // Cancelled at Stop: what it heard is not the
                        // utterance's words.
                        if stop.is_cancelled() {
                            return;
                        }
                        let words = match heard {
                            Ok(words) => words,
                            Err(error) => {
                                if !reported {
                                    eprintln!("attune-asr: live words stay unrefined: {error}");
                                    reported = true;
                                }
                                continue;
                            }
                        };
                        // Nothing heard (no speech, or Whisper gave
                        // nothing): the draft stays.
                        if words.is_empty() {
                            continue;
                        }
                        let from = utterance.start;
                        let at = |time: StreamTime| from + time.since(StreamTime::ZERO);
                        let words = words
                            .into_iter()
                            .map(|word| Word {
                                start: at(word.start),
                                end: at(word.end),
                                ..word
                            })
                            .collect();
                        let refined = Refined {
                            from,
                            to: utterance.end(),
                            words,
                        };
                        if done.send(refined).is_err() {
                            return;
                        }
                    }
                }
            })
            .map_err(|e| EngineError(format!("could not start live refinement: {e}")))?;
        Ok(Refiner {
            inbox,
            stop,
            results,
            prepared,
            ended,
            thread: Some(thread),
        })
    }

    /// Queues `utterance` to be heard again, skipping the oldest waiting
    /// when more than [`WAITING`] would wait.
    pub(crate) fn refine(&self, utterance: Utterance) {
        let mut queue = self.inbox.lock();
        queue.waiting.push_back(utterance);
        let excess = queue.waiting.len().saturating_sub(WAITING);
        if excess > 0 {
            queue.waiting.drain(..excess);
            if !queue.reported {
                queue.reported = true;
                eprintln!(
                    "attune-asr: live refinement is slower than speech; it skips older utterances"
                );
            }
        }
        drop(queue);
        self.inbox.arrived.notify_one();
    }

    /// The utterances heard again since the last call.
    pub(crate) fn refined(&self) -> Vec<Refined> {
        self.results.try_iter().collect()
    }

    /// Ends refinement at Stop: skips the utterances waiting, hears the one
    /// under way and `last`, and returns what it heard. Waits for Whisper to
    /// load, if it still is: a load cannot be cancelled, and the final pass
    /// would wait for the same file (the models' cache loads each once).
    /// Then waits at most [`STOP_WAIT`], cancels the run under way and waits
    /// only for it to give up (one decode step).
    pub(crate) fn finish(mut self, last: Option<Utterance>) -> Vec<Refined> {
        {
            let mut queue = self.inbox.lock();
            queue.waiting.clear();
            queue.waiting.extend(last);
            queue.open = false;
        }
        self.inbox.arrived.notify_one();
        // Returns once loaded: the sender is dropped, never used.
        self.prepared.recv().ok();
        if let Err(RecvTimeoutError::Timeout) = self.ended.recv_timeout(STOP_WAIT) {
            self.stop.cancel();
        }
        self.join();
        self.results.try_iter().collect()
    }

    fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            // A panicked refinement has nothing to return.
            drop(thread.join());
        }
    }
}

impl Drop for Refiner {
    /// Without [`finish`](Refiner::finish) (an engine error ended the
    /// meeting): stops at once.
    fn drop(&mut self) {
        self.inbox.lock().open = false;
        self.inbox.arrived.notify_one();
        self.stop.cancel();
        self.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Sender;

    /// Says which utterance it begins (its first sample, a number), then
    /// hears it only once released, or gives up once cancelled; it hears
    /// one word.
    struct Gated {
        began: Sender<f32>,
        release: Receiver<()>,
    }

    impl Hearing for Gated {
        fn prepare(&mut self) {}

        fn hear(&mut self, samples: &[f32], stop: &CancelToken) -> Result<Vec<Word>, EngineError> {
            self.began.send(samples[0]).unwrap();
            while self
                .release
                .recv_timeout(Duration::from_millis(10))
                .is_err()
            {
                if stop.is_cancelled() {
                    return Err(EngineError("aborted".into()));
                }
            }
            let ms = StreamTime::from_millis;
            Ok(vec![Word::new("ord", ms(0), ms(500))])
        }
    }

    /// Takes `loading` to load, then hears one word at once.
    struct Loading {
        loading: Duration,
    }

    impl Hearing for Loading {
        fn prepare(&mut self) {
            std::thread::sleep(self.loading);
        }

        fn hear(&mut self, _: &[f32], _: &CancelToken) -> Result<Vec<Word>, EngineError> {
            let ms = StreamTime::from_millis;
            Ok(vec![Word::new("ord", ms(0), ms(500))])
        }
    }

    #[test]
    fn refiner_stopped_while_whisper_loads_still_hears_the_last_utterance() {
        // A load longer than Stop's wait: it cannot be cancelled, and the
        // final pass would wait for the same file.
        let refiner = Refiner::spawn(Box::new(Loading {
            loading: STOP_WAIT + Duration::from_millis(500),
        }))
        .unwrap();
        let refined: Vec<u64> = refiner
            .finish(Some(utterance(7)))
            .iter()
            .map(|refined| refined.from.as_micros() / 1_000_000)
            .collect();
        assert_eq!(refined, [7]);
    }

    /// Utterance `number`: a second of audio from `number` seconds.
    fn utterance(number: u64) -> Utterance {
        Utterance {
            start: StreamTime::from_millis(number * 1_000),
            samples: vec![number as f32; 16_000],
        }
    }

    #[test]
    fn refiner_falling_behind_refines_the_newest_and_skips_the_oldest() {
        let (began, beginnings) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let refiner = Refiner::spawn(Box::new(Gated {
            began,
            release: released,
        }))
        .unwrap();
        refiner.refine(utterance(0));
        assert_eq!(beginnings.recv().unwrap(), 0.0);
        // Five more end while the first is heard.
        for number in 1..=5 {
            refiner.refine(utterance(number));
        }
        let mut heard = vec![0.0];
        for _ in 0..WAITING {
            release.send(()).unwrap();
            heard.push(beginnings.recv().unwrap());
        }
        release.send(()).unwrap();
        assert_eq!(heard, [0.0, 4.0, 5.0], "the two newest after the first");
        let refined: Vec<u64> = refiner
            .finish(None)
            .iter()
            .map(|refined| refined.from.as_micros() / 1_000_000)
            .collect();
        assert_eq!(refined, [0, 4, 5]);
    }
}
