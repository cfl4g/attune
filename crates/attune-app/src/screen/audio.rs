//! Export Audio…: a saved meeting's recording as one file to listen to
//! elsewhere ([`attune_core::audio_export`]), from the header's Export menu
//! or the meeting's row in the sidebar.
//!
//! The save panel names the file by the meeting's title and date, `.m4a`
//! (AAC through the system's encoder); naming it `.wav` exports 16-bit WAV.
//! The export runs on its own thread, `attune-audio-export`, so a two-hour
//! meeting never holds up the window; the status bar shows how far it has
//! come with Cancel, then that it was exported or why not, until
//! dismissed. One export at a time. Cancel, or quitting, leaves no file.
//!
//! Export Audio… is greyed out, with the reason as its tooltip in the
//! Export menu, while the meeting records or is continued, while its final
//! transcript is still being made, for a meeting without a recording, and
//! while another export runs. The package is only read.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;

use attune_core::audio_export::{self, AudioExportError, AudioFormat};
use attune_core::transcript::MeetingId;
use rune::{El, FileDialogOptions, Tx, Waker, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Progress};
use rune_theme_opencode::icons;

use super::project::InUse;
use super::{Ui, keys};
use crate::style::{Paint, Pressable};

/// Why Export Audio… is greyed out.
const RECORDING: &str = "It is recording. Export its audio once it stops.";
const FINISHING: &str =
    "Its final transcript is still being made. Export its audio once it is done.";
const NO_RECORDING: &str = "It has no recording.";
const BUSY: &str = "Another recording is being exported.";

/// An export under way, or how the last one ended.
pub(super) struct AudioExport {
    /// The file it writes.
    file: PathBuf,
    /// The share done, as `f32` bits, which the thread sets.
    share: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), AudioExportError>>>,
    /// What the status bar shows.
    shown: Shown,
}

/// What the status bar shows of an export.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    /// The share done, 0 to 1.
    Working(f32),
    Exported,
    Failed(String),
}

impl Drop for AudioExport {
    /// Quitting stops an export under way, which removes what it wrote.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

impl Ui {
    /// Why Export Audio… is greyed out for meeting `id`, or `None` when it
    /// can run.
    pub(super) fn audio_unavailable(&self, id: MeetingId) -> Option<&'static str> {
        if let Some(in_use) = self.in_use(id) {
            return Some(match in_use {
                InUse::Recording => RECORDING,
                InUse::Finishing => FINISHING,
            });
        }
        let recorded = self
            .catalog
            .open(id)
            .is_some_and(|open| open.meeting.recording.is_some());
        if !recorded {
            return Some(NO_RECORDING);
        }
        if matches!(
            self.audio_export.as_ref().map(|e| &e.shown),
            Some(Shown::Working(_))
        ) {
            return Some(BUSY);
        }
        None
    }

    /// Export Audio…: asks where to save meeting `id`'s recording, then
    /// exports it there.
    pub(super) fn export_audio(&mut self, id: MeetingId, tx: &mut Tx) {
        self.menu = None;
        if self.audio_unavailable(id).is_some() {
            return;
        }
        let Some(open) = self.catalog.open(id) else {
            return;
        };
        let Some(recording) = open.meeting.recording.clone() else {
            return;
        };
        let mut options = FileDialogOptions {
            title: "Export audio".into(),
            file_name: Some(self.file_name(&open.meeting, AudioFormat::M4a.extension())),
            ..FileDialogOptions::default()
        };
        for format in AudioFormat::ALL {
            options = options.filter(format.kind(), &[format.extension()]);
        }
        tx.save_file(options, move |ui: &mut Ui, answer, _| match answer {
            Ok(Some(file)) => ui.start_audio_export(recording, file),
            Ok(None) => {}
            Err(error) => ui.audio_export = Some(AudioExport::failed(error.to_string())),
        });
    }

    /// Wakes the window as an export moves on.
    pub(super) fn wake_audio_export_with(&mut self, waker: Waker) {
        self.audio_waker = Some(waker);
    }

    /// Exports `recording` to `file` on the `attune-audio-export` thread.
    fn start_audio_export(&mut self, recording: PathBuf, file: PathBuf) {
        let share = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let wake = self.audio_waker.clone();
        let thread = {
            let (share, cancel, to) = (share.clone(), cancel.clone(), file.clone());
            std::thread::Builder::new()
                .name("attune-audio-export".into())
                .spawn(move || {
                    let mut percent = 0;
                    let result = audio_export::export_audio(&recording, &to, &cancel, &mut |s| {
                        share.store(s.to_bits(), Ordering::Relaxed);
                        // The window is woken once per percent, not per second
                        // of audio.
                        let now = (s * 100.0) as u32;
                        if now != percent {
                            percent = now;
                            if let Some(wake) = &wake {
                                wake();
                            }
                        }
                    });
                    if let Some(wake) = &wake {
                        wake();
                    }
                    result
                })
        };
        self.audio_export = Some(match thread {
            Ok(thread) => AudioExport {
                file,
                share,
                cancel,
                thread: Some(thread),
                shown: Shown::Working(0.0),
            },
            Err(error) => AudioExport::failed(error.to_string()),
        });
    }

    /// Cancel: the thread stops and removes what it wrote; the status bar
    /// shows nothing once it has.
    fn cancel_audio_export(&mut self) {
        if let Some(export) = &self.audio_export {
            export.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn dismiss_audio_export(&mut self) {
        if !matches!(
            self.audio_export.as_ref().map(|e| &e.shown),
            Some(Shown::Working(_))
        ) {
            self.audio_export = None;
        }
    }

    /// Takes the export's progress, and its end. True when what the status
    /// bar shows changed.
    pub(super) fn refresh_audio_export(&mut self) -> bool {
        let Some(export) = &mut self.audio_export else {
            return false;
        };
        let before = export.shown.clone();
        if export.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            let ended = export.thread.take().map(JoinHandle::join);
            export.shown = match ended {
                Some(Ok(Ok(()))) => Shown::Exported,
                Some(Ok(Err(AudioExportError::Cancelled))) => {
                    self.audio_export = None;
                    return true;
                }
                Some(Ok(Err(AudioExportError::Failed(reason)))) => Shown::Failed(reason),
                Some(Err(_)) | None => Shown::Failed("the export stopped unexpectedly".into()),
            };
        } else if export.thread.is_some() {
            export.shown = Shown::Working(f32::from_bits(export.share.load(Ordering::Relaxed)));
        }
        export.shown != before
    }

    /// What the status bar shows of the export, and the file it writes.
    pub fn audio_export_shown(&self) -> Option<(&Shown, &std::path::Path)> {
        self.audio_export
            .as_ref()
            .map(|e| (&e.shown, e.file.as_path()))
    }
}

impl Ui {
    /// The status bar showing an export to `file` as `shown`, with no
    /// thread behind it: for scenes.
    pub(crate) fn show_audio_export(&mut self, file: PathBuf, shown: Shown) {
        self.audio_export = Some(AudioExport {
            file,
            share: Arc::default(),
            cancel: Arc::default(),
            thread: None,
            shown,
        });
    }
}

impl AudioExport {
    /// An export that never started, and why.
    fn failed(reason: String) -> Self {
        AudioExport {
            file: PathBuf::new(),
            share: Arc::default(),
            cancel: Arc::default(),
            thread: None,
            shown: Shown::Failed(reason),
        }
    }
}

/// The status bar's part: how far the export has come with Cancel, or how
/// it ended with a button that dismisses it.
pub(super) fn status(ui: &Ui, p: Paint) -> Option<El> {
    let export = ui.audio_export.as_ref()?;
    let name = export
        .file
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut part = row()
        .key(keys::AUDIO_EXPORT)
        .gap(8.0)
        .center_y()
        .min_w(0.0)
        .shrink();
    let state = |words: String| {
        text(words)
            .key(keys::AUDIO_EXPORT_STATE)
            .font(p.tabular(p.k.ty.small))
            .color(p.muted())
            .truncate()
            .shrink()
    };
    match &export.shown {
        Shown::Working(share) => {
            let percent = (share.clamp(0.0, 1.0) * 100.0).floor();
            part = part
                .child(state(format!("Exporting audio · {percent:.0}%")))
                .child(
                    el().w(72.0)
                        .child(Progress::new(Some(*share)).build(p.k).w_full())
                        .key(keys::AUDIO_EXPORT_PROGRESS),
                )
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(|ui: &mut Ui| ui.cancel_audio_export())
                        .build(p.k)
                        .pressable()
                        .key(keys::AUDIO_EXPORT_CANCEL),
                );
        }
        Shown::Exported => part = part.child(state(format!("Audio exported · {name}"))),
        Shown::Failed(reason) => part = part.child(state(format!("Audio not exported · {reason}"))),
    }
    if !matches!(export.shown, Shown::Working(_)) {
        part = part.child(
            IconButton::new(&icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .label("Dismiss")
                .on_press(|ui: &mut Ui| ui.dismiss_audio_export())
                .build(p.k)
                .pressable()
                .key(keys::AUDIO_EXPORT_DISMISS),
        );
    }
    Some(part)
}
