//! Import Recordings… and Load Transcript…, under the new-meeting card.
//! The card's title, language, type, agenda,
//! terms, project and switches go with each import, as they go with
//! Record, and the title and agenda empty once it starts.
//!
//! - **Import Recordings…** picks audio or video files, several at once in
//!   the app on macOS (`crate::files`; Rune's Open dialog, which headless
//!   runs and scripts answer, picks one at a time): the chosen recordings
//!   list under the card in the order they were recorded, which is the
//!   order they are joined, each with arrows that move it and a button that
//!   removes it, with Add Another…, Cancel and
//!   Import. Once one is moved by hand, recordings added after it go last.
//! - **Load Transcript…** loads a Markdown or JSON transcript at once.
//!
//! The `attune-import` thread ([`crate::import`]) does the work; this
//! shows how far it got and why one failed, and opens the meeting an
//! import made once the library lists it, as a meeting opens after Stop.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use attune_audio::import::{self as audio, Recording};
use attune_core::import::{Setup, TRANSCRIPT_EXTENSIONS};
use attune_core::transcript::MeetingId;
use rune::{El, FileDialogOptions, Tx, Waker, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Progress, glyphs,
};
use rune_theme_opencode::icons;

use super::{Ui, dates, keys};
use crate::import::{ImportSnapshot, Importer, Request, What};
use crate::style::{Paint, Pressable};

/// The imports as the window shows them.
#[derive(Default)]
pub(super) struct Imports {
    importer: Option<Importer>,
    /// The recordings chosen so far, in the order they are joined: the
    /// order they were recorded, until the person moves one.
    pub(super) chosen: Vec<Recording>,
    /// The person moved a recording: the order is theirs, and recordings
    /// added after go last.
    arranged: bool,
    /// Choose several files at once with the system's Open panel: the app
    /// on macOS. Otherwise Rune's Open dialog picks one file at a time.
    open_panel: bool,
    /// What wakes the window when the panel answers, from `setup`.
    panel: Option<Waker>,
    /// The panel while it is open.
    #[cfg(target_os = "macos")]
    choosing: Option<crate::files::Pending>,
    /// The importer's latest publication.
    shown: Arc<ImportSnapshot>,
    /// The meeting the last import made, opened once the library lists it.
    opening: Option<MeetingId>,
    /// Why the last import failed, until dismissed.
    failure: Option<String>,
    /// What shows under the card changed: brought into view at the next
    /// poll, since the card can fill the window.
    reveal: bool,
}

impl Imports {
    pub(super) fn publisher(&self) -> Option<&attune_core::publish::Publisher<ImportSnapshot>> {
        self.importer.as_ref().map(Importer::publisher)
    }
}

impl Ui {
    /// Imports recordings and transcripts with `importer`.
    pub fn with_importer(mut self, importer: Importer) -> Self {
        self.imports.shown = importer.publisher().latest();
        self.imports.importer = Some(importer);
        self
    }

    /// The recordings chosen to import, in the order they are joined.
    pub fn chosen_recordings(&self) -> &[Recording] {
        &self.imports.chosen
    }

    /// Why the last import failed, if it did and is not dismissed.
    pub fn import_failure(&self) -> Option<&str> {
        self.imports.failure.as_deref()
    }

    /// Import Recordings… picks several files at once with the system's
    /// Open panel (macOS), not Rune's dialog.
    pub fn with_open_panel(mut self) -> Self {
        self.imports.open_panel = true;
        self
    }

    /// `setup`: the panel wakes the window with `waker` when it answers.
    pub(super) fn wake_imports_with(&mut self, waker: Waker) {
        if self.imports.open_panel {
            self.imports.panel = Some(waker);
        }
    }

    /// Adds the recordings at `paths` to those to import, in recording
    /// order (after the others, in recording order among themselves, once
    /// the person has moved one); one already chosen is not added twice.
    pub fn add_recordings(&mut self, paths: &[PathBuf]) {
        let calendar = self.calendar.clone();
        let imports = &mut self.imports;
        let mut added: Vec<Recording> = Vec::new();
        for path in paths {
            if !imports.chosen.iter().chain(&added).any(|r| r.path == *path) {
                added.push(Recording::read(path, &|at| calendar.utc_offset(at)));
            }
        }
        if added.is_empty() {
            return;
        }
        imports.failure = None;
        if imports.arranged {
            imports.chosen.extend(audio::in_recording_order(added));
        } else {
            imports.chosen.extend(added);
            imports.chosen = audio::in_recording_order(std::mem::take(&mut imports.chosen));
        }
        imports.reveal = true;
    }

    /// Moves the chosen recording at `index` one place earlier, or later.
    pub fn move_recording(&mut self, index: usize, later: bool) {
        let chosen = &mut self.imports.chosen;
        let other = if later {
            index + 1
        } else {
            index.wrapping_sub(1)
        };
        if index < chosen.len() && other < chosen.len() {
            chosen.swap(index, other);
            self.imports.arranged = true;
        }
    }

    /// Takes the chosen recording at `index` out of the import.
    pub fn remove_recording(&mut self, index: usize) {
        if index < self.imports.chosen.len() {
            self.imports.chosen.remove(index);
        }
        if self.imports.chosen.is_empty() {
            self.imports.arranged = false;
        }
    }

    /// Shows `recordings` as chosen, in the order given: for scenes.
    pub(crate) fn show_chosen(&mut self, recordings: Vec<Recording>) {
        self.imports.chosen = recordings;
        self.imports.reveal = true;
    }

    /// Shows `snapshot` as the importer's: for scenes.
    pub(crate) fn show_imports(&mut self, snapshot: ImportSnapshot) {
        self.imports.shown = Arc::new(snapshot);
        self.imports.reveal = true;
    }

    fn show_import_failure(&mut self, reason: String) {
        self.imports.failure = Some(reason);
        self.imports.reveal = true;
    }

    fn cancel_recordings(&mut self) {
        self.imports.chosen.clear();
        self.imports.arranged = false;
    }

    /// Import: the chosen recordings become one meeting.
    pub fn import_recordings(&mut self) {
        let recordings = std::mem::take(&mut self.imports.chosen);
        self.imports.arranged = false;
        let Some(first) = recordings.first() else {
            return;
        };
        let made = first.made.map(|made| made.at);
        let files = recordings.into_iter().map(|r| r.path).collect();
        self.import(What::Recordings { files, made });
    }

    /// Load Transcript…'s answer: the transcript at `path` becomes a
    /// meeting.
    pub fn load_transcript(&mut self, path: &Path) {
        self.import(What::Transcript(path.to_path_buf()));
    }

    /// Hands `what` to the importer with the card's setup, and empties the
    /// title and agenda for the next meeting, as Record does.
    fn import(&mut self, what: What) {
        self.imports.failure = None;
        let Some(importer) = self.imports.importer.clone() else {
            self.imports.failure =
                Some("Meetings are not being saved, so nothing can be imported.".into());
            self.imports.reveal = true;
            return;
        };
        self.push_setup_now();
        let plan = self.next_plan();
        let request = Request {
            what,
            setup: Setup {
                title: self.next_title(),
                location: self.next_location(),
                context: self.next_context(),
                language: self.snapshot.language,
                terms: self.next_terms(),
                project: plan.project,
                // The importer names the final pass's engines.
                engines: None,
            },
            brief: self.next_setup().brief(true),
        };
        importer.import(request);
        self.take_title_and_agenda();
    }

    /// Takes the importer's latest publication, and opens the meeting an
    /// import made once the library lists it. True when the view must run
    /// again.
    pub(super) fn refresh_imports(&mut self) -> bool {
        let mut changed = false;
        #[cfg(target_os = "macos")]
        if let Some(files) = self.imports.choosing.as_ref().and_then(|p| p.poll()) {
            self.imports.choosing = None;
            self.add_recordings(&files);
            changed = true;
        }
        if let Some(importer) = &self.imports.importer {
            let latest = importer.publisher().latest();
            if latest.revision != self.imports.shown.revision {
                if latest.finished != self.imports.shown.finished {
                    match &latest.last {
                        Some(Ok(id)) => self.imports.opening = Some(*id),
                        Some(Err(reason)) => {
                            self.imports.failure = Some(reason.clone());
                            self.imports.reveal = true;
                        }
                        None => {}
                    }
                }
                self.imports.reveal |=
                    latest.working.is_some() && self.imports.shown.working.is_none();
                self.imports.shown = latest;
                changed = true;
            }
        }
        if let Some(id) = self.imports.opening
            && self.catalog.meeting(id).is_some()
        {
            self.imports.opening = None;
            // Only over the card it was started from: elsewhere it waits in
            // Recents.
            if self.page == super::Page::Live && self.shows_setup() {
                self.open_meeting(id, None);
                changed = true;
            }
        }
        changed
    }

    /// Brings what shows under the card into view, when it changed.
    pub(super) fn reveal_imports(&mut self, tx: &mut Tx) {
        if std::mem::take(&mut self.imports.reveal) && self.shows_setup() {
            tx.scroll_center_in_instant(keys::EMPTY, keys::IMPORTS);
        }
    }
}

/// Import Recordings… and Add Another…: the system's panel for several
/// files where there is one, else Rune's Open dialog for one.
fn choose_recordings(ui: &mut Ui, tx: &mut Tx) {
    #[cfg(target_os = "macos")]
    if let Some(wake) = ui.imports.panel.clone() {
        if ui.imports.choosing.is_none() {
            ui.imports.choosing = Some(crate::files::open_files(
                "Import Recordings",
                "Audio and video",
                &audio::EXTENSIONS,
                wake,
            ));
        }
        return;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = &ui.imports.panel;
    let options = FileDialogOptions {
        title: "Import Recordings".into(),
        ..Default::default()
    }
    .filter("Audio and video", &audio::EXTENSIONS);
    tx.open_file(options, |ui: &mut Ui, answer, _| match answer {
        Ok(Some(path)) => ui.add_recordings(&[path]),
        Ok(None) => {}
        Err(error) => ui.show_import_failure(error.to_string()),
    });
}

fn choose_transcript(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Load Transcript".into(),
        ..Default::default()
    }
    .filter("Transcript", &TRANSCRIPT_EXTENSIONS);
    tx.open_file(options, |ui: &mut Ui, answer, _| match answer {
        Ok(Some(path)) => ui.load_transcript(&path),
        Ok(None) => {}
        Err(error) => ui.show_import_failure(error.to_string()),
    });
}

/// Under the card: the chosen recordings, then the import under way and
/// why the last one failed.
pub(super) fn view(ui: &Ui, p: Paint) -> El {
    let imports = &ui.imports;
    let mut view = col().key(keys::IMPORTS).w_full().gap(10.0);
    if !imports.chosen.is_empty() {
        view = view.child(chosen(ui, p));
    }
    if let Some((what, share)) = &imports.shown.working {
        view = view.child(working(p, what, *share));
    }
    if let Some(reason) = &imports.failure {
        view = view.child(failure(p, reason));
    }
    view
}

fn link(p: Paint, title: &str, key: &str, help: &str, press: fn(&mut Ui, &mut Tx)) -> El {
    Button::new(title.to_string())
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(help)
        .on_press_tx(press)
        .build(p.k)
        .pressable()
        .key(key)
}

/// Import Recordings… and Load Transcript…, under Record on the card.
pub(super) fn links(p: Paint) -> El {
    row()
        .w_full()
        .gap(8.0)
        .center()
        .child(link(
            p,
            "Import Recordings…",
            keys::IMPORT_RECORDINGS,
            "Make a meeting from audio or video recorded elsewhere",
            choose_recordings,
        ))
        .child(link(
            p,
            "Load Transcript…",
            keys::LOAD_TRANSCRIPT,
            "Make a meeting from a Markdown or JSON transcript",
            |_, tx| choose_transcript(tx),
        ))
}

/// The recordings chosen: each with
/// when it was recorded, in the order they are joined, with arrows that
/// move it and a button that removes it.
fn chosen(ui: &Ui, p: Paint) -> El {
    let count = ui.imports.chosen.len();
    let mut list = p
        .card_depth(
            col()
                .key(keys::IMPORT_LIST)
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .radius(p.k.radius.lg)
                .fill(p.card_fill())
                .border(p.hair, p.k.c.border_weak),
        )
        .child(
            text(match count {
                1 => "1 recording to import".to_string(),
                n => format!("{n} recordings to join, in this order"),
            })
            .key("import-heading")
            .font(p.k.ty.ui_medium)
            .color(p.strong()),
        );
    for (index, recording) in ui.imports.chosen.iter().enumerate() {
        let when = recording.made.map_or_else(
            || "Time unknown".to_string(),
            |made| dates::long_date(ui.calendar.local(made.at)),
        );
        list = list.child(
            row()
                .key(format!("import-row-{index}"))
                .w_full()
                .gap(12.0)
                .min_h(24.0)
                .center_y()
                .child(
                    text(recording.name())
                        .key(format!("import-name-{index}"))
                        .font(p.k.ty.ui)
                        .color(p.text())
                        .truncate()
                        .shrink(),
                )
                .child(el().grow(1.0))
                .child(
                    text(when)
                        .key(format!("import-when-{index}"))
                        .font(p.k.ty.small)
                        .color(p.muted()),
                )
                .child(row_controls(p, index, count, &recording.name())),
        );
    }
    list.child(
        row()
            .w_full()
            .gap(8.0)
            .mt(4.0)
            .center_y()
            .child(
                Button::new("Add Another…")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press_tx(choose_recordings)
                    .build(p.k)
                    .pressable()
                    .key(keys::IMPORT_ADD),
            )
            .child(el().grow(1.0))
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(|ui: &mut Ui| ui.cancel_recordings())
                    .build(p.k)
                    .pressable()
                    .key(keys::IMPORT_CANCEL),
            )
            .child(
                Button::new("Import")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .help("Make one meeting of these recordings")
                    .on_press(|ui: &mut Ui| ui.import_recordings())
                    .build(p.k)
                    .pressable()
                    .key(keys::IMPORT_START),
            ),
    )
}

/// Move earlier, move later and remove, for the recording at `index` of
/// `count` (the first can't move up, the last down).
fn row_controls(p: Paint, index: usize, count: usize, name: &str) -> El {
    row()
        .gap(2.0)
        .center_y()
        .child(
            IconButton::new(&glyphs::CHEVRON_UP)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label(format!("Move {name} up"))
                .disabled(index == 0)
                .on_press(move |ui: &mut Ui| ui.move_recording(index, false))
                .build(p.k)
                .pressable()
                .key(format!("import-up-{index}")),
        )
        .child(
            IconButton::new(&glyphs::CHEVRON_DOWN)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label(format!("Move {name} down"))
                .disabled(index + 1 == count)
                .on_press(move |ui: &mut Ui| ui.move_recording(index, true))
                .build(p.k)
                .pressable()
                .key(format!("import-down-{index}")),
        )
        .child(
            IconButton::new(&icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label(format!("Remove {name}"))
                .on_press(move |ui: &mut Ui| ui.remove_recording(index))
                .build(p.k)
                .pressable()
                .key(format!("import-remove-{index}")),
        )
}

/// The import under way: what it is, and how far when known.
fn working(p: Paint, what: &str, share: Option<u8>) -> El {
    let status = match share {
        Some(percent) => format!("{what}: {percent}%"),
        None => format!("{what}…"),
    };
    row()
        .key(keys::IMPORT_PROGRESS)
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            text(status)
                .key("import-status")
                .font(p.k.ty.small)
                .color(p.muted())
                .truncate()
                .shrink(),
        )
        .child(el().grow(1.0))
        .child(
            Progress::new(share.map(|percent| f32::from(percent) / 100.0))
                .build(p.k)
                .w(160.0),
        )
}

fn failure(p: Paint, reason: &str) -> El {
    let d = &p.k.c.danger;
    row()
        .key(keys::IMPORT_FAILURE)
        .w_full()
        .pl(12.0)
        .pr(6.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(p.k.radius.md)
        .fill(d.bg)
        .border(0.5, d.border)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .py(4.0)
                .gap(2.0)
                .child(
                    text("Nothing was imported")
                        .font(p.k.ty.ui_medium)
                        .color(d.fg),
                )
                .child(
                    text(reason.to_string())
                        .key("import-failure-detail")
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .wrap(),
                ),
        )
        .child(
            IconButton::new(&icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .label("Dismiss")
                .on_press(|ui: &mut Ui| ui.imports.failure = None)
                .build(p.k)
                .pressable()
                .key("import-dismiss"),
        )
}
