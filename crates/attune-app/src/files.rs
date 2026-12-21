//! Import Recordings…'s Open panel, which picks several files at once.
//! Rune's dialog
//! (`Tx::open_file`) picks one: its `FileDialogKind` has no multiple
//! choice. So this asks rfd, which Rune's native dialogs wrap, for
//! `pick_files`, on its own thread, answering on a channel and waking the
//! window, after Hex's `src/desktop/file_dialog.rs` (anomalyco/hex@b886e252),
//! which does the same for one file. On macOS rfd shows the panel as a
//! sheet over the main window, so the window keeps drawing.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};

use rune::Waker;

/// An open panel's answer, polled from the window.
pub struct Pending(Receiver<Vec<PathBuf>>);

impl Pending {
    /// `None` while the panel is open; the files chosen once it closed,
    /// none when the person cancelled (or the panel never opened).
    pub fn poll(&self) -> Option<Vec<PathBuf>> {
        match self.0.try_recv() {
            Ok(files) => Some(files),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Vec::new()),
        }
    }
}

/// The panel's one answer. Dropped unanswered (a panel that never opened,
/// a thread that panicked) it answers "nothing chosen", so the window never
/// waits on a panel that is gone.
struct Reply {
    sender: SyncSender<Vec<PathBuf>>,
    wake: Waker,
    answered: bool,
}

impl Reply {
    fn send(mut self, files: Vec<PathBuf>) {
        self.answer(files);
    }

    fn answer(&mut self, files: Vec<PathBuf>) {
        if std::mem::replace(&mut self.answered, true) {
            return;
        }
        // The window may have gone; then nobody needs the answer.
        self.sender.try_send(files).ok();
        (self.wake)();
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.answer(Vec::new());
    }
}

/// Opens the panel for several files with `extensions`, titled `title`,
/// without waiting for it; `wake` runs once it answers.
pub fn open_files(title: &str, filter: &str, extensions: &[&str], wake: Waker) -> Pending {
    let (sender, receiver) = sync_channel(1);
    let reply = Reply {
        sender,
        wake,
        answered: false,
    };
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .add_filter(filter, extensions);
    // A failed spawn drops the reply, which answers "nothing chosen".
    std::thread::Builder::new()
        .name("attune-file-dialog".into())
        .spawn(move || {
            let files = pollster::block_on(dialog.pick_files()).unwrap_or_default();
            reply.send(files.iter().map(|file| file.path().to_path_buf()).collect());
        })
        .ok();
    Pending(receiver)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn reply() -> (Reply, Pending, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        let (sender, receiver) = sync_channel(1);
        let reply = Reply {
            sender,
            wake: Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
            answered: false,
        };
        (reply, Pending(receiver), wakes)
    }

    #[test]
    fn the_chosen_files_arrive_once_and_wake_the_window() {
        let (reply, pending, wakes) = reply();
        assert_eq!(pending.poll(), None);
        let files = vec![
            PathBuf::from("/fixture/a.m4a"),
            PathBuf::from("/fixture/b.wav"),
        ];
        reply.send(files.clone());
        assert_eq!(pending.poll(), Some(files));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_panel_that_never_answers_reads_as_cancelled() {
        let (reply, pending, wakes) = reply();
        drop(reply);
        assert_eq!(pending.poll(), Some(Vec::new()));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }
}
