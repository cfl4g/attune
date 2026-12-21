//! The floating call-detection banner: appears unobtrusively when you join a
//! call in another app while Attune is idle, offering to start recording in
//! Call mode without stealing focus.
//!
//! Uses a non-activating panel (`MacWindowOptions::nonactivating_panel`),
//! placed at the top-right under the menu bar, the same way [`crate::mini`]
//! and Hex's floating panels open.

use std::sync::Arc;

use attune_audio::SystemAudio;
use attune_core::language::Language;
use attune_core::publish::Publisher;
use attune_core::session::{Command, SessionHandle};
use rune::{AppSpec, Cx, El, Tx, Waker, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, SegmentedControl,
};
use rune_theme_opencode::icons as kit_icons;

use crate::call_watch::{DetectedCall, OfferSnapshot};
use crate::capture::CaptureChoice;
use crate::icons;
use crate::style::{Paint, Pressable};

/// The banner's fixed size.
pub const SIZE: (f32, f32) = (320.0, 94.0);

/// Rounded corners of the borderless floating banner.
pub const RADIUS: f32 = 12.0;

/// Keys tests address.
pub mod keys {
    pub const PROMPT: &str = "call-prompt";
    pub const TITLE: &str = "call-prompt-title";
    pub const LANGUAGE: &str = "call-prompt-language";
    pub const RECORD: &str = "call-prompt-record";
    pub const NOT_NOW: &str = "call-prompt-not-now";
    pub const DISMISS: &str = "call-prompt-dismiss";
}

/// The call prompt's state.
pub struct CallPromptUi {
    offer: Option<DetectedCall>,
    offers: Option<Publisher<OfferSnapshot>>,
    seen: u64,
    language: Language,
    session_seen: u64,
    session: Option<SessionHandle>,
    capture: Option<CaptureChoice>,
    dismiss: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl CallPromptUi {
    /// A live prompt wired to the watcher's publisher, the session and the
    /// capture choice.
    pub fn new(
        offers: Publisher<OfferSnapshot>,
        session: SessionHandle,
        capture: CaptureChoice,
        dismiss: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let snap = offers.latest();
        let session_snap = session.publisher().latest();
        CallPromptUi {
            offer: snap.offer.clone(),
            offers: Some(offers),
            seen: snap.revision,
            language: session_snap.language,
            session_seen: session_snap.revision,
            session: Some(session),
            capture: Some(capture),
            dismiss: Some(Arc::new(dismiss)),
        }
    }

    /// A static prompt showing `offer`: for scenes and goldens.
    pub fn showing(offer: DetectedCall) -> Self {
        CallPromptUi {
            offer: Some(offer),
            offers: None,
            seen: 0,
            language: Language::English,
            session_seen: 0,
            session: None,
            capture: None,
            dismiss: None,
        }
    }

    /// Selects the language for the recording and updates the session.
    pub fn set_language(&mut self, language: Language) {
        self.language = language;
        if let Some(session) = &self.session {
            session.send(Command::SetLanguage(language)).ok();
        }
    }

    /// Record: switches capture to Call mode, dismisses the offer, and starts
    /// recording.
    pub fn record(&mut self) {
        if let Some(capture) = &self.capture {
            capture.set(SystemAudio::AllApps);
        }
        self.offer = None;
        if let Some(dismiss) = &self.dismiss {
            dismiss();
        }
        if let Some(session) = &self.session {
            session.send(Command::Start).ok();
        }
    }

    /// Not now / close: dismisses the offer for this call without recording.
    pub fn dismiss(&mut self) {
        self.offer = None;
        if let Some(dismiss) = &self.dismiss {
            dismiss();
        }
    }
}

/// The window's spec.
pub fn spec() -> AppSpec<CallPromptUi> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some(SIZE),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new(
            "Attune call detected",
            SIZE,
            || {
                CallPromptUi::showing(DetectedCall {
                    app: "us.zoom.xos",
                    name: "Zoom".into(),
                })
            },
            view,
        )
    }
}

/// Hidden until a call is detected, borderless with rounded corners, floating
/// non-activating panel on every Space (macOS).
pub fn window_options() -> rune::ConfiguredWindowOptions {
    rune::WindowOptions {
        visible: false,
        resizable: false,
        borderless: true,
        transparent: true,
        min_size: Some(SIZE),
        ..rune::WindowOptions::default()
    }
    .macos(
        rune::MacWindowOptions::default()
            .nonactivating_panel(true)
            .corner_radius(RADIUS),
    )
}

pub fn setup(ui: &mut CallPromptUi, waker: Waker) {
    if let Some(offers) = &ui.offers {
        let waker = waker.clone();
        offers.subscribe(move || waker());
    }
    if let Some(session) = &ui.session {
        session.publisher().subscribe(move || waker());
    }
}

pub fn poll(ui: &mut CallPromptUi, _clock: f64, _tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(offers) = &ui.offers {
        let snap = offers.latest();
        if snap.revision != ui.seen {
            ui.seen = snap.revision;
            ui.offer = snap.offer.clone();
            changed = true;
        }
    }
    if let Some(session) = &ui.session {
        let snap = session.publisher().latest();
        if snap.revision != ui.session_seen {
            ui.session_seen = snap.revision;
            if ui.language != snap.language {
                ui.language = snap.language;
                changed = true;
            }
        }
    }
    changed
}

pub fn view(ui: &CallPromptUi, cx: &mut Cx<CallPromptUi>) -> El {
    let p = Paint::new(cx.system_dark(), cx.env().scale, cx.is_reduced_motion());
    let title = match &ui.offer {
        Some(call) => format!("{} call detected", call.name),
        None => "Call detected".into(),
    };
    let red = p.recording();
    let header = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(icon(&icons::MIC, 15.0).color(p.muted()).a11y_hidden())
        .child(
            text(title)
                .key(keys::TITLE)
                .role("heading")
                .level(1)
                .font(p.k.ty.ui_medium)
                .color(p.strong())
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            IconButton::new(&kit_icons::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Dismiss")
                .help("Dismiss for this call")
                .on_press(|ui: &mut CallPromptUi| ui.dismiss())
                .build(p.k)
                .pressable()
                .key(keys::DISMISS),
        );
    let codes: Vec<String> = Language::ALL
        .iter()
        .map(|l| l.code().to_uppercase())
        .collect();
    let selected = Language::ALL.iter().position(|l| *l == ui.language);
    let language = SegmentedControl::new(&codes, selected)
        .label("Language")
        .fit()
        .on_pick(|ui: &mut CallPromptUi, index, _| {
            if let Some(&choice) = Language::ALL.get(index) {
                ui.set_language(choice);
            }
        })
        .build(p.k)
        .key(keys::LANGUAGE);
    let actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(language)
        .child(el().grow(1.0))
        .child(
            Button::new("Not now")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|ui: &mut CallPromptUi| ui.dismiss())
                .build(p.k)
                .pressable()
                .key(keys::NOT_NOW),
        )
        .child(
            Button::new("Record")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .label_with(move |font, ink| {
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(el().size(8.0, 8.0).radius(4.0).fill(red))
                        .child(text("Record").font(font).color(ink))
                })
                .on_press(|ui: &mut CallPromptUi| ui.record())
                .build(p.k)
                .pressable()
                .key(keys::RECORD),
        );
    let card = col()
        .key(keys::PROMPT)
        .w_full()
        .h_full()
        .px(14.0)
        .py(12.0)
        .gap(12.0)
        .radius(RADIUS)
        .fill(p.k.c.bg_base)
        .border(p.hair, p.k.c.border_weak)
        .child(header)
        .child(actions)
        .window_drag();
    rune_kit::root(card, Vec::new())
}
