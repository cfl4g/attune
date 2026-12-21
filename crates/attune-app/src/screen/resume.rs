//! Continue's sheet and Transcribe Again.
//!
//! Continue asks first how the meeting records on: its language (the
//! meeting's own to begin with), the source and the Live Map (the next
//! meeting's to begin with), then Continue records with
//! them. They are the next meeting's choices from then on, as if chosen on
//! the new-meeting card. A language other than the meeting's becomes the
//! meeting's: its live words go on in it, and Stop's final pass transcribes
//! the whole recording in it (`Command::Continue`); the sheet says so. A
//! source other than the first recording's fits the new tracks to the
//! recording's channels (`Capture::continue_recording`), and the new part
//! numbers its voices after the saved ones. A meeting the person corrected
//! keeps the corrections through that final pass in its own language; in
//! another, the sheet says they are replaced (`MeetingDocument::set_language`).
//!
//! Transcribe Again, from a saved meeting's More menu, runs its final pass
//! again over the whole recording in another language, with that
//! language's final speech model (`Finisher::transcribe_again`), after a
//! question that says what is written again, and that the person's
//! corrections to the transcript are replaced when it has any; the
//! outcomes and summary are then written again from the new transcript,
//! keeping the outcomes the person added or changed
//! (`Synthesis::write_again`).

use attune_audio::SystemAudio;
use attune_core::finish::{Again, Finisher};
use attune_core::language::Language;
use attune_core::session::Command;
use attune_core::transcript::MeetingId;
use rune::{El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, SegmentedControl, Switch};
use rune_theme_opencode::icons;

use super::{MeetingPage, Ui, keys};
use crate::engine_choice::EngineChoices;
use crate::style::{Paint, Pressable};

/// How a saved meeting records on, as Continue's sheet has it.
pub(super) struct Sheet {
    meeting: MeetingId,
    title: String,
    /// The meeting's own language.
    own: Language,
    language: Language,
    /// `None` where only the microphone can record.
    source: Option<SystemAudio>,
    live_map: bool,
    /// The person corrected its transcript.
    corrected: bool,
}

/// What Transcribe Again needs: the final pass, and the choices that name
/// a language's final speech model.
pub(super) struct Retranscribe {
    finisher: Finisher,
    choices: EngineChoices,
}

impl Ui {
    /// Lets a saved meeting be transcribed again in another language
    /// through `finisher`, with the final speech model `choices` name for
    /// it.
    pub fn with_transcribe_again(mut self, finisher: Finisher, choices: EngineChoices) -> Self {
        self.retranscribe = Some(Retranscribe { finisher, choices });
        self
    }

    /// Continue: the sheet for the saved meeting on screen, when it can be
    /// continued.
    pub fn ask_continue(&mut self) {
        let Some(Ok(id)) = self.continuable() else {
            return;
        };
        let Some(open) = self.meeting().and_then(MeetingPage::open) else {
            return;
        };
        let (title, own, corrected) = (
            open.meeting.display_title().to_string(),
            open.meeting.language,
            !open.meeting.corrections.is_empty(),
        );
        let plan = self.next_plan();
        self.menu = None;
        self.continue_sheet = Some(Sheet {
            meeting: id,
            title,
            own,
            language: own,
            source: self.capture(),
            live_map: plan.live_map,
            corrected,
        });
    }

    /// Chooses `language` on Continue's sheet: for tests and scenes.
    pub fn choose_continue_language(&mut self, language: Language) {
        if let Some(sheet) = &mut self.continue_sheet {
            sheet.language = language;
        }
    }

    fn close_continue(&mut self) {
        self.continue_sheet = None;
    }

    /// Continue on the sheet: its choices become the next meeting's, then
    /// the meeting records on.
    pub fn confirm_continue(&mut self) {
        let Some(sheet) = self.continue_sheet.take() else {
            return;
        };
        // A stopped session can't answer; the meeting then can't continue.
        if let Some(session) = &self.session {
            session.send(Command::SetLanguage(sheet.language)).ok();
        }
        if let Some(source) = sheet.source {
            self.choose_capture(source);
        }
        self.set_live_map(sheet.live_map);
        // The meeting on screen may have changed under the sheet.
        if self.continuable() == Some(Ok(sheet.meeting)) {
            self.continue_meeting();
        }
    }

    /// Transcribe Again in `language`: the question first, for the saved
    /// meeting on screen.
    pub fn ask_transcribe_again(&mut self, language: Language) {
        self.menu = None;
        let Some(open) = self.meeting().and_then(MeetingPage::open) else {
            return;
        };
        self.again_question = Some((open.meeting.id, language));
    }

    fn close_transcribe_again(&mut self) {
        self.again_question = None;
    }

    /// Transcribe Again, answered: the final pass runs again in the new
    /// language, then the outcomes and summary are written again.
    pub fn confirm_transcribe_again(&mut self) {
        let Some((id, language)) = self.again_question.take() else {
            return;
        };
        let Some(retranscribe) = &self.retranscribe else {
            return;
        };
        let engines = retranscribe.choices.get().for_meeting(language, false);
        let synthesis = self.intelligence.synthesis.clone();
        retranscribe.finisher.transcribe_again(
            id,
            Again {
                language,
                final_speech: engines.final_speech,
            },
            move |outcome| match outcome {
                Ok(_) => {
                    if let Some(synthesis) = synthesis {
                        synthesis.write_again(id);
                    }
                }
                Err(reason) => {
                    eprintln!("attune-app: the meeting was not transcribed again: {reason}");
                }
            },
        );
    }

    /// The languages the saved meeting on screen can be transcribed again
    /// in: those other than its own, for a meeting of this app's that is
    /// not being recorded, where there is a final pass.
    pub(super) fn transcribe_again_languages(&self) -> Vec<Language> {
        use attune_core::meeting::{Origin, Status};
        if self.retranscribe.is_none() {
            return Vec::new();
        }
        let Some(open) = self.meeting().and_then(MeetingPage::open) else {
            return Vec::new();
        };
        let meeting = &open.meeting;
        let recording = matches!(meeting.status, Status::Recording)
            || (self.snapshot.phase.is_active() && self.snapshot.meeting == Some(meeting.id));
        if meeting.origin != Origin::Attune || recording {
            return Vec::new();
        }
        Language::ALL
            .into_iter()
            .filter(|language| *language != meeting.language)
            .collect()
    }
}

/// Continue's sheet and Transcribe Again's question, when one is open.
pub(super) fn dialogs(ui: &Ui, p: Paint, layer: &mut Vec<El>) {
    if let Some(sheet) = &ui.continue_sheet {
        continue_sheet(sheet, p, layer);
    }
    if let Some((id, language)) = ui.again_question {
        let corrected = ui
            .meeting()
            .and_then(MeetingPage::saved)
            .is_some_and(|m| m.id == id && !m.corrections.is_empty());
        again_question(language, corrected, p, layer);
    }
}

/// A label on the left and its control after it.
fn field(p: Paint, title: &str, control: El) -> El {
    row()
        .w_full()
        .gap(12.0)
        .min_h(30.0)
        .center_y()
        .child(
            text(title.to_string())
                .w(120.0)
                .font(p.k.ty.small_medium)
                .color(p.muted()),
        )
        .child(row().grow(1.0).min_w(0.0).center_y().child(control))
}

fn continue_sheet(sheet: &Sheet, p: Paint, layer: &mut Vec<El>) {
    let codes: Vec<String> = Language::ALL
        .iter()
        .map(|l| l.code().to_uppercase())
        .collect();
    let selected = Language::ALL.iter().position(|l| *l == sheet.language);
    let mut body = col().w_full().px(16.0).gap(8.0).child(field(
        p,
        "Language",
        SegmentedControl::new(&codes, selected)
            .label("Language")
            .fit()
            .on_pick(|ui: &mut Ui, index, _| {
                if let (Some(sheet), Some(language)) =
                    (&mut ui.continue_sheet, Language::ALL.get(index))
                {
                    sheet.language = *language;
                }
            })
            .build(p.k)
            .key(keys::CONTINUE_LANGUAGE),
    ));
    if let Some(source) = sheet.source {
        body = body.child(
            col()
                .w_full()
                .gap(6.0)
                .child(field(
                    p,
                    "Source",
                    super::setup::source_control(source, p, |ui: &mut Ui, choice| {
                        if let Some(sheet) = &mut ui.continue_sheet {
                            sheet.source = Some(choice);
                        }
                    })
                    .key(keys::CONTINUE_SOURCE),
                ))
                .child(super::setup::source_description(source, p)),
        );
    }
    body = body.child(field(
        p,
        "Live Map",
        row().grow(1.0).child(el().grow(1.0)).child(
            Switch::new(sheet.live_map)
                .label("Live Map")
                .hide_label()
                .control_size(ControlSize::Small)
                .on_toggle(|ui: &mut Ui| {
                    if let Some(sheet) = &mut ui.continue_sheet {
                        sheet.live_map = !sheet.live_map;
                    }
                })
                .build(p.k)
                .key(keys::CONTINUE_LIVE_MAP),
        ),
    ));
    if sheet.language != sheet.own {
        body = body.child(
            row()
                .key(keys::CONTINUE_RELANGUAGE)
                .w_full()
                .mt(4.0)
                .padding(10.0)
                .gap(8.0)
                .center_y()
                .radius(p.k.radius.md)
                .fill(p.k.c.layer_02)
                .child(
                    rune::icon(&icons::RESET, 14.0)
                        .color(p.text())
                        .a11y_hidden(),
                )
                .child(
                    text(if sheet.corrected {
                        format!(
                            "The whole meeting is transcribed again in {} when you stop, \
                             replacing your corrections to the transcript.",
                            sheet.language.name()
                        )
                    } else {
                        format!(
                            "The whole meeting is transcribed again in {} when you stop.",
                            sheet.language.name()
                        )
                    })
                    .font(p.k.ty.small)
                    .color(p.strong())
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
                )
                .transition(p.arrive_transition()),
        );
    }
    let red = p.recording();
    let footer = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.close_continue())
                .build(p.k)
                .pressable()
                .key(keys::CONTINUE_CANCEL),
        )
        .child(
            Button::new("Continue")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .label_with(move |font, ink| {
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(el().size(8.0, 8.0).radius(4.0).fill(red))
                        .child(text("Continue").font(font).color(ink))
                })
                .help("Record more of this meeting")
                .on_press(|ui: &mut Ui| ui.confirm_continue())
                .build(p.k)
                .pressable()
                .key(keys::CONTINUE_CONFIRM),
        );
    Dialog::new(
        keys::CONTINUE_SHEET,
        format!("Continue \u{201c}{}\u{201d}", sheet.title),
    )
    .open(true)
    .fit()
    .width(530.0)
    .on_close(|ui: &mut Ui| ui.close_continue())
    .child(body)
    .child(footer)
    .build(p.k, layer);
}

fn again_question(language: Language, corrected: bool, p: Paint, layer: &mut Vec<El>) {
    let detail = if corrected {
        "Your corrections to the transcript are replaced. Its outcomes and summary are written \
         again. Outcomes you added or changed stay."
    } else {
        "Its outcomes and summary are written again. Outcomes you added or changed stay."
    };
    let footer = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.close_transcribe_again())
                .build(p.k)
                .pressable()
                .key(keys::AGAIN_CANCEL),
        )
        .child(
            Button::new("Transcribe Again")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut Ui| ui.confirm_transcribe_again())
                .build(p.k)
                .pressable()
                .key(keys::AGAIN_CONFIRM),
        );
    Dialog::new(
        keys::AGAIN_DIALOG,
        format!("Transcribe again in {}?", language.name()),
    )
    .open(true)
    .fit()
    .width(420.0)
    .on_close(|ui: &mut Ui| ui.close_transcribe_again())
    // In the body, not the kit's description, which does not wrap.
    .child(
        text(detail)
            .key("transcribe-again-detail")
            .font(p.k.ty.ui)
            .color(p.muted())
            .wrap()
            .px(16.0),
    )
    .child(footer)
    .build(p.k, layer);
}
