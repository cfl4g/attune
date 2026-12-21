//! A saved meeting: its title and when it was, its voices on the speaker
//! beam with their talk, and its transcript as a lazy list; Copy and Export
//! (text or Markdown, the CLI's formats; the outcomes as CSV; the
//! recording, [`super::audio`]).
//!
//! The transcript reads without fillers and repeated words
//! ([`attune_core::cleanup`]); the header's overflow menu turns the raw
//! words back on.
//!
//! Each voice's beam card opens a menu that renames it, resets its name, or
//! merges it into another voice. The library thread saves the edit and
//! publishes the meeting again; the page shows what it published. Only an
//! Attune meeting whose final pass has run takes edits: a Swift
//! meeting is read only, and a live transcript is still to be replaced.
//!
//! The header, its actions and the dismissible notice follow Hex's meeting
//! detail (`detail`, `copy_action` and `overflow` in
//! `src/rune_ui/meetings.rs`, and `dismissible_error_panel` in
//! `src/rune_ui/lists.rs`, anomalyco/hex@e8cbeb9).
//!
//! Opening a meeting reads nothing from disk: the library already holds it
//! as read, and the list builds only the rows near the viewport.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use attune_core::export::{self, Format};
use attune_core::library::{LibrarySnapshot, OpenMeeting};
use attune_core::meeting::{Origin, SavedMeeting, Status};
use attune_core::outcomes::{Progress, SummaryFormat};
use attune_core::transcript::{MeetingId, PassageId, SpeakerId};
use rune::{
    El, FileDialogOptions, GrowthSpec, ScrollPos, ScrollSpec, Spring, Tx, col, el, icon, memo, row,
    text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Menu as KitMenu, MenuItem,
    Placement,
};
use rune_theme_opencode::icons;

use super::beam::{self, Beam};
use super::transcript::{ScrollAt, cleaned, correction_el, passage_el, row_key_of};
use super::{Menu, MenuMotion, Page, Ui, dates, details, keys, panel, topics};
use crate::style::{Paint, Pressable, metrics, motion};

/// A row's height before it is measured, as the live list's.
const ESTIMATED_ROW_H: f32 = 44.0;

/// The page's state while it shows meeting `id`.
pub struct MeetingPage {
    pub id: MeetingId,
    /// The meeting as the library last published it; `None` once it has
    /// left the library (deleted from disk).
    open: Option<OpenMeeting>,
    /// Its voices, in the order they first speak.
    voices: Vec<SpeakerId>,
    /// Their share of the talk, and each one's minutes.
    beam: Beam,
    talk: Vec<(SpeakerId, String)>,
    /// What Send to Reminders last did on this page.
    pub(super) sending: Option<super::outcomes::Sending>,
    copied: bool,
    pub(super) copied_outcomes: bool,
    pub(super) copied_summary: bool,
    /// What the notice says when the library could not save the last edit
    /// sent: of the speakers, an outcome, a note or its title.
    pub(super) edit_title: &'static str,
    /// Why the last edit or export did not happen: a title and its detail.
    pub(super) notice: Option<(String, String)>,
    /// The library's last failed edit this page has seen, so an older one
    /// never shows.
    seen_edit: u64,
    /// The passage to bring into view at the next poll, and to mark.
    reveal: Option<PassageId>,
    marked: Option<PassageId>,
    scroll: Rc<Cell<ScrollAt>>,
    /// The passage whose words are in a field, being corrected.
    pub(super) correcting: Option<super::correct::Correcting>,
    /// The last correction or summary edit sent from this page, which ⌘Z
    /// undoes.
    pub(super) undo: Option<Undo>,
    /// What the Summary tab shows: the summary, or its earlier versions.
    pub(super) summary_view: super::outcomes::SummaryView,
    /// The summary section whose words are in a field.
    pub(super) summary_editing: Option<super::outcomes::SummaryEditing>,
    /// The format selected on an unsummarized or failed meeting before
    /// pressing Generate summary or Try again.
    pub(super) pending_format: Option<SummaryFormat>,
}

/// An edit sent from a meeting's page, which ⌘Z undoes.
pub(super) enum Undo {
    Correction(attune_core::correction::TranscriptEdit),
    /// The summary version this hand edit made: undone, the version before
    /// it is made current again.
    Summary(usize),
}

impl MeetingPage {
    pub(super) fn new(id: MeetingId, catalog: &LibrarySnapshot, at: Option<PassageId>) -> Self {
        let mut page = MeetingPage {
            id,
            open: None,
            voices: Vec::new(),
            beam: Beam::default(),
            talk: Vec::new(),
            sending: None,
            copied: false,
            copied_outcomes: false,
            copied_summary: false,
            edit_title: "Speakers not changed",
            notice: None,
            seen_edit: catalog.failed_edit.as_ref().map_or(0, |f| f.edit),
            reveal: at,
            marked: at,
            scroll: Rc::default(),
            correcting: None,
            undo: None,
            summary_view: Default::default(),
            summary_editing: None,
            pending_format: None,
        };
        page.reload(catalog);
        page
    }

    /// Takes the meeting from the library's latest publication, and the
    /// failure of an edit of it that is news.
    pub(super) fn reload(&mut self, catalog: &LibrarySnapshot) {
        let open = catalog.open(self.id);
        let same = match (&self.open, &open) {
            (Some(old), Some(new)) => old.same(new),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.voices = open.as_ref().map_or_else(Vec::new, |o| voices(&o.meeting));
            let passages = open.as_ref().map_or(&[][..], |o| &o.passages[..]);
            self.beam.show(passages, None);
            self.talk = self.beam.minutes(passages);
            self.open = open;
            self.copied = false;
            self.copied_outcomes = false;
            self.copied_summary = false;
        }
        if let Some(failed) = &catalog.failed_edit
            && failed.edit > self.seen_edit
        {
            self.seen_edit = failed.edit;
            if failed.meeting == Some(self.id) {
                self.notice = Some((self.edit_title.into(), failed.reason.clone()));
            }
        }
    }

    /// The passage a search opened at, the first time it is asked: the
    /// window brings it into view.
    pub(super) fn take_reveal(&mut self) -> Option<PassageId> {
        self.reveal.take()
    }

    /// The meeting as the library read it, unless it has left the library.
    pub(super) fn open(&self) -> Option<&OpenMeeting> {
        self.open.as_ref()
    }

    /// The meeting, unless it has left the library.
    pub fn saved(&self) -> Option<&SavedMeeting> {
        self.open.as_ref().map(|o| o.meeting.as_ref())
    }

    /// Its voices' names, in the order they first speak.
    pub fn voice_names(&self) -> Vec<String> {
        self.saved().map_or_else(Vec::new, |meeting| {
            self.voices
                .iter()
                .map(|&voice| meeting.speaker_name(Some(voice)))
                .collect()
        })
    }

    /// Its voices, in the order they first speak.
    pub(super) fn voices(&self) -> &[SpeakerId] {
        &self.voices
    }

    /// The passage a search opened at.
    pub fn marked(&self) -> Option<PassageId> {
        self.marked
    }

    /// What the notice says, if one shows.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|(_, detail)| detail.as_str())
    }

    pub fn scroll_at(&self) -> ScrollAt {
        self.scroll.get()
    }

    /// How many rows its transcript has.
    pub fn passages(&self) -> usize {
        self.open.as_ref().map_or(0, |o| o.passages.len())
    }

    /// Whether its voices can be renamed and merged: an Attune meeting
    /// whose final pass has run (`MeetingStore::edit_speakers`).
    fn editable(&self) -> bool {
        self.saved().is_some_and(|meeting| {
            meeting.origin == Origin::Attune
                && matches!(meeting.status, Status::Final | Status::Failed(_))
        })
    }
}

/// Every voice that speaks, in the order it first does.
fn voices(meeting: &SavedMeeting) -> Vec<SpeakerId> {
    let mut voices = Vec::new();
    for turn in &meeting.turns {
        if let Some(voice) = turn.speaker
            && !voices.contains(&voice)
        {
            voices.push(voice);
        }
    }
    voices
}

impl Ui {
    pub(super) fn page_mut(&mut self) -> Option<&mut MeetingPage> {
        self.meeting
            .as_mut()
            .filter(|page| matches!(self.page, Page::Meeting(id) if id == page.id))
    }

    fn copy_transcript(&mut self, tx: &mut Tx) {
        let Some(page) = self.page_mut() else {
            return;
        };
        if let Some(open) = &page.open {
            tx.copy(export::export(&open.meeting, Format::Text));
            page.copied = true;
        }
    }

    /// What an export of `meeting` is called: its title and its day,
    /// `Planning 2026-11-02.md`.
    pub(super) fn file_name(&self, meeting: &SavedMeeting, extension: &str) -> String {
        let (year, month, day, ..) = self.calendar.local(meeting.created_at).civil();
        format!(
            "{} {year:04}-{month:02}-{day:02}.{extension}",
            meeting.display_title().replace(['/', ':'], "-")
        )
    }

    /// Asks where to save the transcript as `format`, then saves it there.
    fn export(&mut self, tx: &mut Tx, format: Format) {
        self.menu = None;
        let Some(meeting) = self
            .meeting()
            .and_then(|page| page.open.as_ref())
            .map(|open| open.meeting.clone())
        else {
            return;
        };
        let (kind, extension) = match format {
            Format::Text => ("Plain text", "txt"),
            Format::Markdown => ("Markdown", "md"),
            Format::Json => ("JSON", "json"),
        };
        let options = FileDialogOptions {
            title: "Export transcript".into(),
            file_name: Some(self.file_name(&meeting, extension)),
            ..FileDialogOptions::default()
        }
        .filter(kind, &[extension]);
        tx.save_file(options, move |ui: &mut Ui, answer, _| {
            let failed = match answer {
                Ok(Some(path)) => std::fs::write(&path, export::export(&meeting, format))
                    .err()
                    .map(|error| format!("{}: {error}", path.display())),
                Ok(None) => None,
                Err(error) => Some(error.to_string()),
            };
            if let (Some(reason), Some(page)) = (failed, ui.page_mut()) {
                page.notice = Some(("Transcript not exported".into(), reason));
            }
        });
    }
}

pub(super) fn page(ui: &Ui, p: Paint, layer: &mut Vec<El>) -> El {
    let Some(page) = ui.meeting() else {
        return el();
    };
    let Some(open) = &page.open else {
        return gone(p);
    };
    let meeting = &open.meeting;
    let mut content = col()
        .key("meeting")
        .w_full()
        .h_full()
        .child(header(ui, page, meeting, p, layer))
        .child(voices_row(ui, page, meeting, p, layer));
    if let Some((title, detail)) = &page.notice {
        content = content.child(notice(p, title, detail));
    }
    let mut middle = row()
        .key("meeting-middle")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(if open.passages.is_empty() {
            no_words(p, &meeting.status, ui.finishing(meeting.id))
        } else {
            transcript(ui, page)
        });
    middle = middle.child(el().w(p.hair).h_full().fill(p.k.c.border_weak));
    middle = if ui.side_panel {
        // In from the strip's edge, the page reflowing beside it.
        middle.child(
            panel::side_panel(ui, p, layer)
                .transition(p.panel_transition(ui.side_panel_w - metrics::STRIP_W)),
        )
    } else {
        middle.child(panel::strip(ui, p))
    };
    content = content
        .child(el().h(p.hair).w_full().fill(p.k.c.border_weak))
        .child(middle);
    if let Some(timeline) = ui
        .shows_timeline
        .then(|| ui.shown_topics())
        .flatten()
        .and_then(|s| topics::timeline(ui, &s, p))
    {
        content = content
            .child(el().h(p.hair).w_full().fill(p.k.c.border_weak))
            .child(timeline);
    }
    content
}

/// A meeting with no words yet: an imported recording before its final
/// pass (with how far it has come, `finishing`, once under way), or one
/// whose final pass found none or failed.
fn no_words(p: Paint, status: &Status, finishing: Option<Option<u8>>) -> El {
    let (title, detail) = match status {
        Status::Live | Status::Interrupted | Status::Recording => {
            (transcribing(finishing.flatten()), String::new())
        }
        Status::Failed(reason) => ("The final pass failed".into(), reason.clone()),
        Status::Final => (
            "No words".into(),
            "Nothing was said that could be transcribed.".to_string(),
        ),
    };
    col()
        .key(keys::EMPTY)
        .grow(1.0)
        .h_full()
        .center()
        .gap(6.0)
        .px(metrics::GUTTER)
        .child(
            text(title)
                .key("empty-title")
                .font(p.k.ty.body_medium)
                .color(p.text()),
        )
        .children((!detail.is_empty()).then(|| {
            text(detail)
                .key("empty-detail")
                .font(p.k.ty.ui)
                .color(p.muted())
                .wrap()
        }))
}

/// The meeting left the library while it was open.
fn gone(p: Paint) -> El {
    col()
        .key(keys::EMPTY)
        .w_full()
        .h_full()
        .center()
        .gap(6.0)
        .child(
            text("This meeting is no longer in the library")
                .key("empty-title")
                .font(p.k.ty.body_medium)
                .color(p.text()),
        )
        .child(
            text("Its folder was moved or deleted.")
                .key("empty-detail")
                .font(p.k.ty.ui)
                .color(p.muted()),
        )
}

/// The title over when it was, then Copy and Export (Hex's
/// `card_header`).
fn header(
    ui: &Ui,
    page: &MeetingPage,
    meeting: &SavedMeeting,
    p: Paint,
    layer: &mut Vec<El>,
) -> El {
    let copy = IconButton::new(if page.copied {
        &icons::CHECK_SMALL
    } else {
        &icons::OUTLINE_COPY
    })
    .variant(IconButtonVariant::Ghost)
    .control_size(ControlSize::Small)
    .label(if page.copied {
        "Copied"
    } else {
        "Copy transcript"
    })
    .on_press_tx(|ui: &mut Ui, tx: &mut Tx| ui.copy_transcript(tx))
    .build(p.k)
    .pressable()
    .key(keys::COPY);
    let outcomes_written = matches!(meeting.progress, Some(Progress::Written(_)));
    let id = meeting.id;
    let audio = ui.audio_unavailable(id);
    let mut export_audio = MenuItem::new("Export Audio…")
        .disabled(audio.is_some())
        .on_select_tx(move |ui: &mut Ui, tx: &mut Tx| ui.export_audio(id, tx));
    if let Some(reason) = audio {
        // The item takes no tooltip of its own: one stretched over its
        // content says why it is greyed out.
        export_audio = export_audio.lead(
            el().key("export-audio-why")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .help(reason),
        );
    }
    let export = KitMenu::new(keys::EXPORT)
        .gutter(4.0)
        .min_width(200.0)
        .open(ui.menu == Some(Menu::Export))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .item(
            MenuItem::new("Export as text…")
                .on_select_tx(|ui: &mut Ui, tx: &mut Tx| ui.export(tx, Format::Text)),
        )
        .item(
            MenuItem::new("Export as Markdown…")
                .on_select_tx(|ui: &mut Ui, tx: &mut Tx| ui.export(tx, Format::Markdown)),
        )
        .item(
            MenuItem::new("Export outcomes as CSV…")
                .disabled(!outcomes_written)
                .on_select_tx(|ui: &mut Ui, tx: &mut Tx| ui.export_outcomes_csv(tx)),
        )
        .separator()
        .item(export_audio)
        .trigger(
            IconButton::new(&icons::DOWNLOAD)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Export")
                .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::Export))
                .build(p.k)
                .pressable()
                .key("export-button"),
        )
        .build_moving(Placement::BottomEnd, p, layer);
    // Hex's `overflow`: what changes how the meeting reads.
    let more = KitMenu::new(keys::MORE)
        .gutter(4.0)
        .min_width(220.0)
        .open(ui.menu == Some(Menu::More))
        .on_close(|ui: &mut Ui| ui.menu = None);
    let more = view_items(more, ui)
        .trigger(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("More")
                .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::More))
                .build(p.k)
                .pressable()
                .key("more-button"),
        )
        .build_moving(Placement::BottomEnd, p, layer);
    row()
        .key("meeting-header")
        .w_full()
        .px(metrics::GUTTER)
        .pt(14.0)
        .gap(4.0)
        .items_start()
        .child(
            col()
                .key("identity")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(meeting.display_title().to_string())
                        .key(keys::MEETING_TITLE)
                        .role("heading")
                        .level(1)
                        .font(p.k.ty.body_medium)
                        .color(p.strong())
                        .truncate(),
                )
                .child(about(ui, meeting, p)),
        )
        .child(project(ui, meeting, p, layer))
        .child(details::trigger(
            ui,
            p,
            layer,
            Placement::BottomEnd,
            meeting.origin != Origin::Attune,
            if meeting.origin != Origin::Attune {
                "Read only"
            } else {
                "Meeting details"
            },
            Ui::open_saved_details,
        ))
        .child(copy)
        .child(export)
        .child(more)
}

/// The project the meeting is filed in: a menu that files an Attune
/// meeting in another or none, or a
/// Swift meeting's project, read only.
fn project(ui: &Ui, meeting: &SavedMeeting, p: Paint, layer: &mut Vec<El>) -> El {
    let projects = &ui.catalog.projects;
    let current = meeting
        .project
        .and_then(|id| projects.iter().find(|p| p.id == id));
    let title = current.map_or_else(|| "No project".to_string(), |p| p.name.clone());
    let c = &p.k.c;
    if meeting.origin == Origin::Swift {
        return row()
            .key(keys::MEETING_PROJECT)
            .label(format!("Project: {title}"))
            .gap(6.0)
            .h(28.0)
            .px(6.0)
            .center_y()
            .child(icon(&icons::FOLDER, 14.0).color(c.icon_muted).a11y_hidden())
            .child(
                text(title)
                    .font(p.k.ty.small)
                    .color(p.muted())
                    .a11y_hidden(),
            );
    }
    let mut menu = KitMenu::new(keys::MEETING_PROJECT)
        .gutter(4.0)
        .min_width(220.0)
        .open(ui.menu == Some(Menu::FileIn))
        .on_close(|ui: &mut Ui| ui.menu = None)
        .group_label("Project")
        .item(
            MenuItem::new("None")
                .checked(current.is_none())
                .on_select(|ui: &mut Ui| ui.file_meeting(None)),
        );
    if !projects.is_empty() {
        menu = menu.separator();
    }
    for project in projects.iter() {
        let id = project.id;
        menu = menu.item(
            MenuItem::new(project.name.clone())
                .checked(Some(id) == meeting.project)
                .on_select(move |ui: &mut Ui| ui.file_meeting(Some(id))),
        );
    }
    let label = title.clone();
    menu.trigger(
        Button::new(title)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .icon(&icons::FOLDER)
            .help(format!("Filed in: {label}. Move it to another project"))
            .on_press(|ui: &mut Ui| ui.toggle_menu(Menu::FileIn))
            .build(p.k)
            .pressable()
            .key("meeting-project-button"),
    )
    .build_moving(Placement::BottomEnd, p, layer)
}

/// "Transcribing", with the share done once the final pass says
/// ("Transcribing · 42%").
fn transcribing(share: Option<u8>) -> String {
    share.map_or_else(
        || "Transcribing".into(),
        |percent| format!("Transcribing · {percent}%"),
    )
}

/// When it was, how long, and which transcript this is, or how far its
/// final pass has come while it runs.
fn about(ui: &Ui, meeting: &SavedMeeting, p: Paint) -> El {
    let status = match ui.finishing(meeting.id) {
        Some(share) => transcribing(share),
        None => capitalized(meeting.status.label()),
    };
    let mut parts = vec![
        dates::long_date(ui.calendar.local(meeting.created_at)),
        dates::length(meeting.duration()),
        status,
    ];
    if meeting.origin == Origin::Swift {
        parts.push("From the Swift Attune, read only".into());
    }
    let meta = text(parts.join(" · "))
        .key(keys::MEETING_META)
        .font(p.k.ty.small)
        .color(p.muted())
        .truncate();
    match ui.finishing(meeting.id) {
        Some(share) => row()
            .gap(10.0)
            .center_y()
            .min_w(0.0)
            .child(meta.shrink())
            .child(final_pass_bar(share, p)),
        None => {
            let writing_label = synthesis_writing_label(meeting);
            match writing_label {
                Some(label) => row()
                    .gap(10.0)
                    .center_y()
                    .min_w(0.0)
                    .child(meta.shrink())
                    .child(
                        row()
                            .key("synthesis-spinner")
                            .gap(5.0)
                            .center_y()
                            .child(
                                rune_kit::Spinner::new()
                                    .size(13.0)
                                    .color(p.muted())
                                    .build(p.k),
                            )
                            .child(text(label).font(p.k.ty.small).color(p.muted())),
                    ),
                None => meta,
            }
        }
    }
}

/// Non-`None` while post-meeting synthesis is actively writing the outcomes
/// and/or summary for `meeting`.
fn synthesis_writing_label(meeting: &SavedMeeting) -> Option<String> {
    if !matches!(meeting.status, Status::Final | Status::Failed(_)) {
        return None;
    }
    match &meeting.progress {
        Some(Progress::Pending) => Some("Writing summary & outcomes…".into()),
        Some(Progress::Writing { parts_read, parts }) => {
            Some(format!("Writing summary ({parts_read}/{parts})…"))
        }
        Some(Progress::Written(written)) => {
            let asked = &meeting.brief.summary_format;
            let current = meeting
                .summary()
                .map(|s| s.format.clone())
                .unwrap_or_default();
            (*asked != current && written.summary_failed.is_none())
                .then(|| format!("Writing summary as {}…", asked.name()))
        }
        None | Some(Progress::Failed { .. }) => None,
    }
}

/// How far the final pass has come, as a bar beside its "Transcribing ·
/// 42%": empty until it knows its share, then filling to each new share on
/// a short spring, so it moves smoothly between the pass's updates. Under
/// Reduce Motion it lands at once.
fn final_pass_bar(share: Option<u8>, p: Paint) -> El {
    let done = f32::from(share.unwrap_or(0)) / 100.0;
    rune_kit::Progress::new(Some(done))
        .build(p.k)
        .key(keys::FINAL_PASS_BAR)
        .w(120.0)
        .shrink()
        .motion(if p.reduced {
            Spring::NONE
        } else {
            motion::PROGRESS
        })
}

fn capitalized(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The speaker beam: a card per voice with its share and minutes of the
/// talk, each opening its menu; the one being renamed is its name field
/// instead. A Swift meeting's voices are shown, never changed.
fn voices_row(
    ui: &Ui,
    page: &MeetingPage,
    meeting: &SavedMeeting,
    p: Paint,
    layer: &mut Vec<El>,
) -> El {
    let about = |voice: SpeakerId| {
        let talk = page
            .talk
            .iter()
            .find(|(v, _)| *v == voice)
            .map(|(_, t)| t.clone());
        (
            meeting.speaker_name(Some(voice)),
            talk,
            meeting.speaker_name_confidence.get(&voice).copied(),
        )
    };
    let name = |voice: SpeakerId| meeting.speaker_name(Some(voice));
    let named = |voice: SpeakerId| meeting.speaker_names.contains_key(&voice);
    let voices = beam::Voices {
        voices: &page.voices,
        name: &name,
        named: &named,
        locked: (!page.editable()).then_some("Once the final transcript is ready"),
    };
    let expanded = ui.saved_beam_expanded;
    let toggle = {
        let (icon_ref, tip) = if expanded {
            (&rune_kit::glyphs::CHEVRON_UP, "Compact speaker strip")
        } else {
            (
                &rune_kit::glyphs::CHEVRON_DOWN,
                "Expanded speaker dashboard",
            )
        };
        IconButton::new(icon_ref)
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label(tip)
            .on_press(|ui: &mut Ui| ui.toggle_saved_beam_layout())
            .build(p.k)
            .help(tip)
            .pressable()
            .key(keys::BEAM_LAYOUT_TOGGLE)
    };
    if expanded {
        let open_questions = match ui.menu {
            Some(Menu::Questions(v)) => Some(v),
            _ => None,
        };
        let saved_info = page
            .open()
            .map(|open| beam::collect_saved_speaker_info(meeting, &open.passages))
            .unwrap_or_default();
        return page.beam.view_expanded(
            p,
            |voice| {
                (
                    meeting.speaker_name(Some(voice)),
                    meeting.speaker_name_confidence.get(&voice).copied(),
                    saved_info.get(&voice).cloned().unwrap_or_default(),
                )
            },
            |voice, card, layer| {
                if meeting.origin == Origin::Swift {
                    card
                } else if ui.renaming == Some((ui.page, voice)) {
                    beam::rename_field(ui, p)
                } else {
                    beam::voice_menu(ui, &voices, voice, card, p, layer)
                }
            },
            None,
            ui.folding,
            Some(toggle),
            None,
            open_questions,
            layer,
        );
    }
    let compact = page.beam.view_with(
        p,
        about,
        |voice, card| {
            if meeting.origin == Origin::Swift {
                card
            } else if ui.renaming == Some((ui.page, voice)) {
                beam::rename_field(ui, p)
            } else {
                beam::voice_menu(ui, &voices, voice, card, p, layer)
            }
        },
        None,
        ui.folding,
        true,
    );
    row()
        .w_full()
        .items_start()
        .child(el().grow(1.0).min_w(0.0).child(compact))
        .child(el().pt(9.0).pr(10.0).child(toggle))
}

/// Why an edit or export did not happen, until dismissed (Hex's
/// `dismissible_error_panel`).
fn notice(p: Paint, title: &str, detail: &str) -> El {
    let d = &p.k.c.danger;
    row()
        .key(keys::NOTICE)
        .mx(metrics::GUTTER)
        .mb(12.0)
        .pl(12.0)
        .pr(6.0)
        .py(6.0)
        .gap(8.0)
        .radius(p.k.radius.md)
        .fill(d.bg)
        .border(0.5, d.border)
        .child(
            col()
                .key("message")
                .grow(1.0)
                .shrink()
                .py(4.0)
                .gap(2.0)
                .child(
                    text(title.to_string())
                        .key("notice-title")
                        .font(p.k.ty.ui_medium)
                        .color(d.fg),
                )
                .child(
                    text(detail.to_string())
                        .key("notice-detail")
                        .font(p.k.ty.small)
                        .color(p.muted())
                        .wrap(),
                ),
        )
        .child(
            IconButton::new(&icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .label("Dismiss")
                .on_press(|ui: &mut Ui| {
                    if let Some(page) = ui.page_mut() {
                        page.notice = None;
                    }
                })
                .build(p.k)
                .pressable()
                .key("notice-dismiss"),
        )
}

fn transcript(ui: &Ui, page: &MeetingPage) -> El {
    let rows = col()
        .key("meeting-passages")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(page.passages(), ESTIMATED_ROW_H, row_key, passage_row)
        // Where the reader is moves the timeline's line, not the view.
        .on_visible_rows(|ui: &mut Ui, rows: std::ops::Range<usize>| {
            let focus = if rows.start == 0 {
                0
            } else {
                rows.start + rows.len() / 2
            };
            ui.read_from(focus);
            false
        })
        // Rows change only when the library publishes, a search marks one
        // or one is being corrected.
        .virtual_rows_version((
            ui.catalog.revision,
            page.id,
            page.marked,
            ui.raw_words,
            page.correcting.as_ref().map(|c| c.passage),
        ));
    let at = page.scroll.clone();
    col()
        .key(keys::MEETING_TRANSCRIPT)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(move |pos: ScrollPos| {
            at.set(ScrollAt {
                offset: pos.offset[1],
                max: pos.max[1],
                viewport: pos.viewport[1],
            });
        })
        .pt(6.0)
        .child(rows)
}

/// How transcripts read, in the saved meeting's overflow menu and the live
/// page's: both choices hold for every meeting and are remembered.
pub(super) fn view_items(menu: KitMenu, ui: &Ui) -> KitMenu {
    let mut menu = menu
        .item(
            MenuItem::new("Hide fillers and repeats")
                .checked(!ui.raw_words)
                .description("Uh, um, and words said twice")
                .on_select(|ui: &mut Ui| ui.toggle_fillers()),
        )
        .item(
            MenuItem::new("Show topic timeline")
                .checked(ui.shows_timeline)
                .description("Topics under the transcript")
                .on_select(|ui: &mut Ui| ui.toggle_timeline()),
        );
    let languages = ui.transcribe_again_languages();
    let map_again = ui.offers_map_again();
    if !languages.is_empty() || map_again {
        menu = menu.separator();
    }
    for language in languages {
        menu = menu.item(
            MenuItem::new(format!("Transcribe Again in {}…", language.name()))
                .on_select(move |ui: &mut Ui| ui.ask_transcribe_again(language)),
        );
    }
    if map_again {
        menu = menu.item(
            MenuItem::new("Map Again…")
                .disabled(ui.mapping_busy())
                .on_select(|ui: &mut Ui| ui.ask_map_again()),
        );
    }
    menu
}

fn open_passages(ui: &Ui) -> Option<&OpenMeeting> {
    ui.meeting().and_then(|page| page.open.as_ref())
}

fn row_key(ui: &Ui, index: usize) -> Cow<'_, str> {
    open_passages(ui).map_or(Cow::Borrowed(""), |open| {
        row_key_of(open.passages[index].id).into()
    })
}

fn passage_row(ui: &Ui, index: usize) -> El {
    let (Some(open), Some(page)) = (open_passages(ui), ui.meeting()) else {
        return el();
    };
    let passage = &open.passages[index];
    let speaker = open.meeting.speaker_name(passage.speaker);
    let marked = page.marked == Some(passage.id);
    let flash = ui.flash_on(keys::MEETING_TRANSCRIPT, passage.id);
    let raised = attune_core::alerts::under(&open.meeting.alerts, &open.passages, index);
    let raw = ui.raw_words;
    let p = ui.paint();
    let id = passage.id;
    if ui.correcting() == Some(id) {
        return correction_el(passage, &speaker, &ui.passage_text, p);
    }
    // Memoised on what the row shows; a saved row's ID can match a live
    // row's, so its memo has its own name.
    memo(
        format!("saved-{id}"),
        (passage, &speaker, marked, flash, &raised, raw, p.reduced),
        || {
            let row = if raw {
                passage_el(passage, &speaker, marked, flash, &raised, p)
            } else {
                passage_el(&cleaned(passage), &speaker, marked, flash, &raised, p)
            };
            row.on_double_press(move |ui: &mut Ui| ui.start_correction(id))
                .on_secondary_press(move |ui: &mut Ui, press, tx| ui.passage_menu(id, press, tx))
        },
    )
}
