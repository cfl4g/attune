//! Which engine plays each role: the one place that decides it. The engine
//! factory reads it at Record (`crate::engines`), the meeting's package
//! keeps what it decided, which the final pass runs
//! (`attune_core::store::MeetingEngines`), the downloads fetch what it
//! needs (`crate::models`), and Settings shows and changes it
//! (`crate::settings_window`). So the three never disagree.
//!
//! Six roles: for each language, the live speech model and the one that
//! makes the final transcript; and the speaker model live and after the
//! meeting. Each is **Automatic** unless the person picked a model: the
//! models ADR 0005 and ADR 0006 chose, which the project measures and
//! stands behind. Only models that can play the role are offered
//! ([`SpeechModel::runs_live`], [`SpeechModel::runs_final`],
//! [`Checkpoint::runs_live_here`]).
//!
//! A pick takes effect once its files are on disk: choosing a model that is
//! not downloaded fetches it through the app's pinned download, and the
//! choice changes only when the download completes, so a failed or
//! cancelled one leaves the earlier choice in force ([`EngineChoices`]).
//! The engine factory reads the choices as a meeting starts, so a change
//! applies from the next meeting, never the one being recorded.
//!
//! A name in `settings.json` this build does not have, or that cannot play
//! its role here, falls back to Automatic with a note Settings shows.

use std::sync::{Arc, Mutex, MutexGuard};

use attune_asr::catalog::{self, Artifact};
use attune_asr::{LiveModel, SpeechModel};
use attune_core::language::Language;
use attune_core::store::MeetingEngines;
use attune_diar::Checkpoint;

use crate::models::{Downloads, Fetching};
use crate::settings::Settings;

/// Live, or the final transcript (for speakers, after the meeting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    Live,
    Final,
}

/// A role an engine plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Speech(Language, Pass),
    Speakers(Pass),
}

impl Role {
    /// Every role, in the order Settings shows them.
    pub const ALL: [Role; 6] = [
        Role::Speech(Language::English, Pass::Live),
        Role::Speech(Language::English, Pass::Final),
        Role::Speech(Language::Danish, Pass::Live),
        Role::Speech(Language::Danish, Pass::Final),
        Role::Speakers(Pass::Live),
        Role::Speakers(Pass::Final),
    ];

    /// What the role is called beside its choice.
    pub fn title(self) -> &'static str {
        match self {
            Role::Speech(_, Pass::Live) | Role::Speakers(Pass::Live) => "Live",
            Role::Speech(_, Pass::Final) => "Final transcript",
            Role::Speakers(Pass::Final) => "After the meeting",
        }
    }

    /// What it is called on its own row in Settings: "English live",
    /// "Danish final", "Speakers after".
    pub fn named_title(self) -> String {
        match self {
            Role::Speech(language, Pass::Live) => format!("{} live", language.name()),
            Role::Speech(language, Pass::Final) => format!("{} final", language.name()),
            Role::Speakers(Pass::Live) => "Speakers live".into(),
            Role::Speakers(Pass::Final) => "Speakers after".into(),
        }
    }

    /// What it is called in a note: "English live".
    pub fn named(self) -> String {
        match self {
            Role::Speech(language, Pass::Live) => format!("{} live", language.name()),
            Role::Speech(language, Pass::Final) => {
                format!("{}'s final transcript", language.name())
            }
            Role::Speakers(Pass::Live) => "speakers live".into(),
            Role::Speakers(Pass::Final) => "speakers after the meeting".into(),
        }
    }

    /// The engine the project stands behind for it.
    pub fn automatic(self) -> Engine {
        match self {
            Role::Speech(language, Pass::Live) => {
                Engine::Speech(SpeechModel::automatic_live(language))
            }
            Role::Speech(language, Pass::Final) => {
                Engine::Speech(SpeechModel::automatic_final(language))
            }
            Role::Speakers(_) => Engine::Speakers(Checkpoint::automatic()),
        }
    }

    /// Every engine that plays this role in principle, in the order
    /// Settings lists them; [`Role::refuses`] says which cannot here.
    pub fn engines(self) -> Vec<Engine> {
        match self {
            Role::Speech(language, pass) => SpeechModel::ALL
                .into_iter()
                .filter(|model| match pass {
                    Pass::Live => model.runs_live(language),
                    Pass::Final => model.runs_final(language),
                })
                .map(Engine::Speech)
                .collect(),
            Role::Speakers(_) => Checkpoint::CHOICES
                .into_iter()
                .map(Engine::Speakers)
                .collect(),
        }
    }

    /// Why `engine` cannot play this role on this computer, in a few
    /// words; `None` when it can.
    pub fn refuses(self, engine: Engine) -> Option<&'static str> {
        if !self.engines().contains(&engine) {
            return Some("cannot do this");
        }
        match (self, engine) {
            (Role::Speakers(Pass::Live), Engine::Speakers(checkpoint))
                if !checkpoint.runs_live_here() =>
            {
                Some("needs a GPU to keep up live")
            }
            _ => None,
        }
    }

    /// The files `engine` needs in this role, in the order it needs them.
    pub fn files(self, engine: Engine) -> Vec<Artifact> {
        match (self, engine) {
            (Role::Speech(language, Pass::Live), Engine::Speech(model)) => {
                model.live_files(language)
            }
            (Role::Speech(_, Pass::Final), Engine::Speech(model)) => model.final_files(),
            (Role::Speakers(_), Engine::Speakers(checkpoint)) => vec![checkpoint.artifact()],
            _ => Vec::new(),
        }
    }

    fn names(self, settings: &Settings) -> Option<&str> {
        let names = match self {
            Role::Speech(language, _) => settings.speech_engines.get(language.code())?,
            Role::Speakers(_) => &settings.speaker_engines,
        };
        match self {
            Role::Speech(_, Pass::Live) | Role::Speakers(Pass::Live) => names.live.as_deref(),
            Role::Speech(_, Pass::Final) | Role::Speakers(Pass::Final) => {
                names.final_pass.as_deref()
            }
        }
    }

    fn names_mut(self, settings: &mut Settings) -> &mut Option<String> {
        let names = match self {
            Role::Speech(language, _) => settings
                .speech_engines
                .entry(language.code().to_string())
                .or_default(),
            Role::Speakers(_) => &mut settings.speaker_engines,
        };
        match self {
            Role::Speech(_, Pass::Live) | Role::Speakers(Pass::Live) => &mut names.live,
            Role::Speech(_, Pass::Final) | Role::Speakers(Pass::Final) => &mut names.final_pass,
        }
    }
}

/// A speech or speaker model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Speech(SpeechModel),
    Speakers(Checkpoint),
}

impl Engine {
    /// The name `settings.json` and a package keep.
    pub fn id(self) -> &'static str {
        match self {
            Engine::Speech(model) => model.id(),
            Engine::Speakers(checkpoint) => checkpoint.id(),
        }
    }

    /// The name the window shows.
    pub fn name(self) -> &'static str {
        match self {
            Engine::Speech(model) => model.name(),
            Engine::Speakers(checkpoint) => checkpoint.name(),
        }
    }

    /// The engine called `id` in `role`'s kind (speech or speakers).
    fn named(role: Role, id: &str) -> Option<Engine> {
        match role {
            Role::Speech(..) => SpeechModel::named(id).map(Engine::Speech),
            Role::Speakers(_) => Checkpoint::named(id).map(Engine::Speakers),
        }
    }
}

/// The display name of the engine a package names, for a saved meeting's
/// details: the model's name, or the name as kept when this build does not
/// know it.
pub fn display_name(id: &str) -> &str {
    SpeechModel::named(id)
        .map(SpeechModel::name)
        .or_else(|| Checkpoint::named(id).map(Checkpoint::name))
        .unwrap_or(id)
}

/// A name `settings.json` gave a role that cannot be used here: Automatic
/// stands in, and Settings says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fallback {
    pub role: Role,
    pub name: String,
}

impl Fallback {
    /// What Settings says.
    pub fn note(&self) -> String {
        format!(
            "“{}” is not available for {} in this version of Attune, so Automatic is used.",
            self.name,
            self.role.named()
        )
    }
}

/// The person's picks: an engine for some roles, Automatic for the rest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    picked: Vec<(Role, Engine)>,
}

impl Choices {
    /// The picks `settings` keeps, each checked: a name this build does
    /// not have, or whose model cannot play its role here, is left out and
    /// listed, so Automatic stands in for it.
    pub fn read(settings: &Settings) -> (Choices, Vec<Fallback>) {
        let mut choices = Choices::default();
        let mut fallbacks = Vec::new();
        for role in Role::ALL {
            let Some(name) = role.names(settings) else {
                continue;
            };
            match Engine::named(role, name).filter(|engine| role.refuses(*engine).is_none()) {
                Some(engine) => choices.picked.push((role, engine)),
                None => fallbacks.push(Fallback {
                    role,
                    name: name.to_string(),
                }),
            }
        }
        (choices, fallbacks)
    }

    /// The engine the person picked for `role`; `None` is Automatic.
    pub fn picked(&self, role: Role) -> Option<Engine> {
        self.picked
            .iter()
            .find(|(r, _)| *r == role)
            .map(|(_, engine)| *engine)
    }

    /// The engine `role` runs: the pick, else Automatic.
    pub fn engine(&self, role: Role) -> Engine {
        self.picked(role).unwrap_or_else(|| role.automatic())
    }

    /// The choices with `role` set to `engine` (`None`: Automatic).
    pub fn with(&self, role: Role, engine: Option<Engine>) -> Choices {
        let mut picked: Vec<(Role, Engine)> = self
            .picked
            .iter()
            .copied()
            .filter(|(r, _)| *r != role)
            .collect();
        if let Some(engine) = engine {
            picked.push((role, engine));
        }
        Choices { picked }
    }

    fn speech(&self, language: Language, pass: Pass) -> SpeechModel {
        match self.engine(Role::Speech(language, pass)) {
            Engine::Speech(model) => model,
            Engine::Speakers(_) => match pass {
                Pass::Live => SpeechModel::automatic_live(language),
                Pass::Final => SpeechModel::automatic_final(language),
            },
        }
    }

    /// The speaker model `pass` runs.
    pub fn speakers(&self, pass: Pass) -> Checkpoint {
        match self.engine(Role::Speakers(pass)) {
            Engine::Speakers(checkpoint) => checkpoint,
            Engine::Speech(_) => Checkpoint::automatic(),
        }
    }

    /// The live speech model a meeting in `language` streams with.
    pub fn live_model(&self, language: Language) -> LiveModel {
        LiveModel::of(self.speech(language, Pass::Live), language)
            .unwrap_or_else(|| LiveModel::for_language(language))
    }

    /// What a new meeting in `language` is made with, as its package keeps
    /// it: no speakers after the meeting on a `call`, which keeps its live
    /// speakers.
    pub fn for_meeting(&self, language: Language, call: bool) -> MeetingEngines {
        let speaker = |pass| Some(self.speakers(pass).id().to_string());
        MeetingEngines {
            live_speech: Some(self.speech(language, Pass::Live).id().to_string()),
            final_speech: Some(self.speech(language, Pass::Final).id().to_string()),
            live_speakers: speaker(Pass::Live),
            final_speakers: if call { None } else { speaker(Pass::Final) },
        }
    }

    /// What an imported recording in `language` is finished with: no live
    /// engines.
    pub fn for_import(&self, language: Language) -> MeetingEngines {
        MeetingEngines {
            live_speech: None,
            live_speakers: None,
            ..self.for_meeting(language, false)
        }
    }

    /// Every file a meeting in `language` needs, in the order it needs
    /// them: the live speech model, the live speaker model, then the final
    /// pass's. Each file once.
    pub fn files(&self, language: Language) -> Vec<Artifact> {
        let roles = [
            Role::Speech(language, Pass::Live),
            Role::Speakers(Pass::Live),
            Role::Speech(language, Pass::Final),
            Role::Speakers(Pass::Final),
        ];
        let mut files: Vec<Artifact> = Vec::new();
        for role in roles {
            for file in role.files(self.engine(role)) {
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
        files
    }

    /// Every file some language's meetings need.
    pub fn used_files(&self) -> Vec<Artifact> {
        let mut files: Vec<Artifact> = Vec::new();
        for language in Language::ALL {
            for file in self.files(language) {
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
        files
    }

    /// Writes the picks into `settings`; Automatic leaves no name.
    fn write(&self, settings: &mut Settings) {
        for role in Role::ALL {
            *role.names_mut(settings) = self.picked(role).map(|engine| engine.id().to_string());
        }
        settings.speech_engines.retain(|_, names| !names.is_empty());
    }
}

/// Every speech and speaker model file this build knows, in the order
/// Settings lists them.
pub fn known_files() -> Vec<Artifact> {
    let mut files: Vec<Artifact> = SpeechModel::ALL.iter().map(|m| m.artifact()).collect();
    files.push(catalog::SILERO_VAD);
    files.extend(Checkpoint::CHOICES.iter().map(|c| c.artifact()));
    files.push(attune_agents::BuiltInModel::Gemma4_26B.weights());
    files.push(attune_agents::BuiltInModel::Gemma4_26B.draft());
    files
}

/// A pick waiting for its download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub role: Role,
    /// `None`: Automatic.
    pub engine: Option<Engine>,
    pub files: Vec<Artifact>,
}

/// A pick whose download failed: the earlier choice stayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub role: Role,
    pub engine: Engine,
    pub reason: String,
}

/// The person's choices, shared by Settings, the engine factory, the
/// importer and the downloads. Clones share them.
#[derive(Clone)]
pub struct EngineChoices(Arc<Shared>);

/// Saves a change to the settings: `Settings::update` on the app's file.
type Save = dyn Fn(&dyn Fn(&mut Settings)) + Send + Sync;

struct Shared {
    state: Mutex<State>,
    save: Option<Box<Save>>,
    listeners: Mutex<Vec<Box<dyn Fn() + Send>>>,
}

#[derive(Default)]
struct State {
    choices: Choices,
    fallbacks: Vec<Fallback>,
    pending: Option<Pending>,
    failed: Option<Failed>,
}

impl Default for EngineChoices {
    /// Automatic everywhere, saved nowhere: the probes' and tests'.
    fn default() -> Self {
        EngineChoices::new(Choices::default(), Vec::new())
    }
}

impl EngineChoices {
    pub fn new(choices: Choices, fallbacks: Vec<Fallback>) -> Self {
        EngineChoices(Arc::new(Shared {
            state: Mutex::new(State {
                choices,
                fallbacks,
                ..State::default()
            }),
            save: None,
            listeners: Mutex::new(Vec::new()),
        }))
    }

    /// The choices `settings` keeps, with notes for those that fell back.
    pub fn read(settings: &Settings) -> Self {
        let (choices, fallbacks) = Choices::read(settings);
        EngineChoices::new(choices, fallbacks)
    }

    /// Saves each committed choice by changing the settings through
    /// `update` (`Settings::update` on the app's file).
    pub fn saving(self, update: impl Fn(&dyn Fn(&mut Settings)) + Send + Sync + 'static) -> Self {
        let state = std::mem::take(&mut *self.lock());
        EngineChoices(Arc::new(Shared {
            state: Mutex::new(state),
            save: Some(Box::new(update)),
            listeners: Mutex::new(Vec::new()),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The choices in force.
    pub fn get(&self) -> Choices {
        self.lock().choices.clone()
    }

    /// Names from `settings.json` that fell back to Automatic.
    pub fn fallbacks(&self) -> Vec<Fallback> {
        self.lock().fallbacks.clone()
    }

    /// The pick waiting for its download, if any.
    pub fn pending(&self) -> Option<Pending> {
        self.lock().pending.clone()
    }

    /// The last pick whose download failed, if the person has not chosen
    /// since.
    pub fn failed(&self) -> Option<Failed> {
        self.lock().failed.clone()
    }

    /// Calls `listener` whenever the choices, a pending pick or a failure
    /// change.
    pub fn subscribe(&self, listener: impl Fn() + Send + 'static) {
        self.0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(listener));
    }

    fn changed(&self) {
        for listener in self
            .0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            listener();
        }
    }

    /// The person picks `engine` for `role` (`None`: Automatic). When its
    /// files are on disk (or there is nowhere to download them) it takes
    /// effect at once; otherwise they download through `downloads` and it
    /// takes effect when they are in ([`settle`](Self::settle)). A pick
    /// waiting already is replaced. An engine that cannot play the role
    /// here is refused.
    pub fn choose(&self, role: Role, engine: Option<Engine>, downloads: Option<&Downloads>) {
        let resolved = engine.unwrap_or_else(|| role.automatic());
        if role.refuses(resolved).is_some() {
            return;
        }
        let files = role.files(resolved);
        let missing = downloads.is_some_and(|d| d.fetching(&files).is_some());
        let replaced = {
            let mut state = self.lock();
            state.failed = None;
            let replaced = state.pending.take();
            if missing {
                state.pending = Some(Pending {
                    role,
                    engine,
                    files: files.clone(),
                });
            }
            replaced
        };
        // Outside the lock: the downloads call back into `settle`.
        if let (Some(downloads), Some(replaced)) = (downloads, replaced) {
            self.stop_fetching(&replaced, downloads);
        }
        match downloads {
            Some(downloads) if missing => downloads.fetch(&files),
            _ => self.commit(role, engine),
        }
        self.changed();
    }

    /// Stops the pick waiting for its download: the earlier choice stays,
    /// and what was fetched stays on disk for a later download to resume.
    pub fn cancel(&self, downloads: &Downloads) {
        let Some(pending) = self.lock().pending.take() else {
            return;
        };
        self.stop_fetching(&pending, downloads);
        self.changed();
    }

    /// Stops the downloads `pending` asked for. A file the meeting
    /// language also needs is wanted again when the language changes or a
    /// meeting starts (`Downloads::want`).
    fn stop_fetching(&self, pending: &Pending, downloads: &Downloads) {
        downloads.cancel(&pending.files);
    }

    /// Looks again at a pick waiting for its download: once its files are
    /// in it takes effect; once its download failed it is dropped, the
    /// earlier choice stays, and Settings says why. The downloads call it
    /// as they progress.
    pub fn settle(&self, downloads: &Downloads) {
        let Some(pending) = self.pending() else {
            return;
        };
        match downloads.fetching(&pending.files) {
            None => {
                {
                    let mut state = self.lock();
                    if state.pending.as_ref() != Some(&pending) {
                        return;
                    }
                    state.pending = None;
                }
                self.commit(pending.role, pending.engine);
                self.changed();
            }
            Some(Fetching {
                failure: Some(reason),
                ..
            }) => {
                {
                    let mut state = self.lock();
                    if state.pending.as_ref() != Some(&pending) {
                        return;
                    }
                    state.pending = None;
                    state.failed = Some(Failed {
                        role: pending.role,
                        engine: pending.engine.unwrap_or_else(|| pending.role.automatic()),
                        reason,
                    });
                }
                // Cancel any remaining files of the failed choice without
                // disturbing unrelated queued models.
                self.stop_fetching(&pending, downloads);
                self.changed();
            }
            Some(_) => {}
        }
    }

    fn commit(&self, role: Role, engine: Option<Engine>) {
        let choices = {
            let mut state = self.lock();
            state.choices = state.choices.with(role, engine);
            state.fallbacks.retain(|fallback| fallback.role != role);
            state.choices.clone()
        };
        if let Some(save) = &self.0.save {
            save(&|settings: &mut Settings| choices.write(settings));
        }
    }

    /// Model files on disk that no role uses with the choices in force,
    /// none waits for, and none downloads: what Remove offers.
    pub fn unused(&self, downloads: &Downloads) -> Vec<Artifact> {
        let (used, pending) = {
            let state = self.lock();
            (state.choices.used_files(), state.pending.clone())
        };
        known_files()
            .into_iter()
            .filter(|file| !used.contains(file))
            .filter(|file| pending.as_ref().is_none_or(|p| !p.files.contains(file)))
            .filter(|file| downloads.fetching(&[*file]).is_none())
            .collect()
    }

    /// The view Settings draws, from the downloads' progress.
    pub fn view(&self, downloads: &Downloads) -> EnginesView {
        let unused = self.unused(downloads);
        let state = self.lock();
        EnginesView::of(
            &state.choices,
            &state.fallbacks,
            state.pending.as_ref(),
            state.failed.as_ref(),
            &|files| downloads.fetching(files),
            unused,
        )
    }
}

/// What Settings shows of one choice in a role's menu.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionView {
    /// `None`: Automatic.
    pub engine: Option<Engine>,
    /// "Automatic · Parakeet v3", or the model's name.
    pub label: String,
    /// What it costs and can do: "740 MB · Downloaded · English and
    /// Danish · No GPU needed".
    pub facts: String,
    /// Bytes still to download before it can run; `None` when on disk.
    pub to_download: Option<u64>,
    /// Why it cannot be chosen here.
    pub refused: Option<&'static str>,
    pub selected: bool,
}

/// A pick downloading or waiting in the queue.
#[derive(Clone, Debug, PartialEq)]
pub struct Downloading {
    pub name: &'static str,
    /// 0 to 1.
    pub fraction: f32,
    /// The model ahead in the queue when this pick is waiting.
    pub waiting_for: Option<&'static str>,
}

/// What Settings shows of one role.
#[derive(Clone, Debug, PartialEq)]
pub struct RoleView {
    pub role: Role,
    /// The choice in force, and its menu (one entry when there is no other
    /// choice: no menu then).
    pub current: OptionView,
    pub options: Vec<OptionView>,
    /// A name from `settings.json` that fell back to Automatic.
    pub fallback: Option<String>,
    pub downloading: Option<Downloading>,
    /// Why the last pick's download failed; the earlier choice stayed.
    pub failed: Option<String>,
}

/// What Settings shows of the section.
#[derive(Clone, Debug, PartialEq)]
pub struct EnginesView {
    pub roles: Vec<RoleView>,
    /// Model files no role uses, which Remove frees.
    pub unused: Vec<Artifact>,
}

impl EnginesView {
    /// The section for `choices`, with each model's files as `fetching`
    /// finds them (`None`: all on disk).
    pub fn of(
        choices: &Choices,
        fallbacks: &[Fallback],
        pending: Option<&Pending>,
        failed: Option<&Failed>,
        fetching: &dyn Fn(&[Artifact]) -> Option<Fetching>,
        unused: Vec<Artifact>,
    ) -> EnginesView {
        let roles = Role::ALL
            .into_iter()
            .map(|role| {
                let picked = choices.picked(role);
                let option = |engine: Option<Engine>| {
                    let resolved = engine.unwrap_or_else(|| role.automatic());
                    let on_disk = fetching(&role.files(resolved));
                    OptionView {
                        engine,
                        label: match engine {
                            None => format!("Automatic · {}", resolved.name()),
                            Some(engine) => engine.name().to_string(),
                        },
                        facts: facts(role, resolved, on_disk.as_ref()),
                        to_download: on_disk.map(|f| f.total - f.have),
                        refused: role.refuses(resolved),
                        selected: engine == picked,
                    }
                };
                let mut options = vec![option(None)];
                // With one engine for the role, Automatic is all there is.
                if role.engines().len() > 1 {
                    options.extend(role.engines().into_iter().map(|e| option(Some(e))));
                }
                let downloading = pending.filter(|p| p.role == role).map(|p| {
                    let engine = p.engine.unwrap_or_else(|| role.automatic());
                    let state = fetching(&p.files);
                    Downloading {
                        name: engine.name(),
                        fraction: state.as_ref().map_or(1.0, Fetching::fraction),
                        waiting_for: state.as_ref().and_then(Fetching::queued_behind),
                    }
                });
                RoleView {
                    role,
                    current: option(picked),
                    options,
                    fallback: fallbacks
                        .iter()
                        .find(|f| f.role == role)
                        .map(Fallback::note),
                    downloading,
                    failed: failed.filter(|f| f.role == role).map(|f| {
                        format!(
                            "{} did not download: {}. The earlier choice stays.",
                            f.engine.name(),
                            f.reason
                        )
                    }),
                }
            })
            .collect();
        EnginesView { roles, unused }
    }
}

/// `bytes` as the window says a size: "731 MB", "1.6 GB".
pub fn size(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1e6;
    if megabytes >= 1000.0 {
        format!("{:.1} GB", megabytes / 1000.0)
    } else if megabytes >= 10.0 {
        format!("{megabytes:.0} MB")
    } else {
        format!("{megabytes:.1} MB")
    }
}

/// What `engine` costs and can do in `role`, in plain words: its download
/// size, whether it is on disk, its languages or how many voices it tells
/// apart, and whether it needs a GPU.
fn facts(role: Role, engine: Engine, fetching: Option<&Fetching>) -> String {
    let files = role.files(engine);
    let total: u64 = files.iter().map(|f| f.bytes).sum();
    let disk = match fetching {
        None => "Downloaded".to_string(),
        Some(fetching) => format!("{} to download", size(fetching.total - fetching.have)),
    };
    let can = match engine {
        Engine::Speech(model) => {
            let languages: Vec<&str> = Language::ALL
                .into_iter()
                .filter(|l| model.knows(*l))
                .map(Language::name)
                .collect();
            match languages.as_slice() {
                [one] => format!("{one} only"),
                many => many.join(" and "),
            }
        }
        Engine::Speakers(checkpoint) => format!("Up to {} voices", checkpoint.voices()),
    };
    let gpu = match (role, engine) {
        (Role::Speakers(Pass::Live), Engine::Speakers(c)) if c.needs_gpu_live() => "Needs a GPU",
        _ => "No GPU needed",
    };
    let mut parts = vec![size(total), disk, can, gpu.to_string()];
    if let (Role::Speech(Language::Danish, Pass::Live), Engine::Speech(_)) = (role, engine) {
        parts.push("Whisper corrects it as you speak".into());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::EngineNames;

    fn on_disk(_: &[Artifact]) -> Option<Fetching> {
        None
    }

    #[test]
    fn automatic_is_what_adr_0005_and_0006_chose() {
        let choices = Choices::default();
        let english = choices.for_meeting(Language::English, false);
        assert_eq!(english.live_speech.as_deref(), Some("parakeet-unified-en"));
        assert_eq!(english.final_speech.as_deref(), Some("parakeet-v3"));
        let danish = choices.for_meeting(Language::Danish, false);
        assert_eq!(danish.live_speech.as_deref(), Some("nemotron-3.5"));
        assert_eq!(
            danish.final_speech.as_deref(),
            Some("whisper-large-v3-turbo")
        );
        let speakers = if cfg!(target_os = "macos") {
            "nemotron"
        } else {
            "sortformer"
        };
        assert_eq!(english.live_speakers.as_deref(), Some(speakers));
        assert_eq!(english.final_speakers.as_deref(), Some(speakers));
    }

    #[test]
    fn a_meeting_records_no_speaker_engine_it_does_not_run() {
        let choices = Choices::default();
        let call = choices.for_meeting(Language::English, true);
        assert!(call.live_speakers.is_some());
        assert_eq!(call.final_speakers, None, "a call keeps its live speakers");
        let import = choices.for_import(Language::Danish);
        assert_eq!((import.live_speech, import.live_speakers), (None, None));
        assert_eq!(
            import.final_speech.as_deref(),
            Some("whisper-large-v3-turbo")
        );
    }

    #[test]
    fn settings_names_are_read_and_an_unknown_one_falls_back_to_automatic_with_a_note() {
        let mut settings = Settings::default();
        settings.speech_engines.insert(
            "en".into(),
            EngineNames {
                live: Some("nemotron-3.5".into()),
                final_pass: Some("whisper-danish-finetune".into()),
            },
        );
        // A model that cannot stream is no live choice.
        settings.speech_engines.insert(
            "da".into(),
            EngineNames {
                live: Some("whisper-large-v3-turbo".into()),
                final_pass: Some("parakeet-v3".into()),
            },
        );
        settings.speaker_engines.final_pass = Some("sortformer".into());
        let (choices, fallbacks) = Choices::read(&settings);
        assert_eq!(
            choices.picked(Role::Speech(Language::English, Pass::Live)),
            Some(Engine::Speech(SpeechModel::Nemotron))
        );
        assert_eq!(
            choices.picked(Role::Speech(Language::Danish, Pass::Final)),
            Some(Engine::Speech(SpeechModel::ParakeetV3))
        );
        assert_eq!(choices.speakers(Pass::Final).id(), "sortformer");
        assert_eq!(
            choices.picked(Role::Speech(Language::English, Pass::Final)),
            None
        );
        assert_eq!(
            choices.engine(Role::Speech(Language::English, Pass::Final)),
            Engine::Speech(SpeechModel::ParakeetV3),
            "Automatic stands in"
        );
        assert_eq!(
            fallbacks,
            [
                Fallback {
                    role: Role::Speech(Language::English, Pass::Final),
                    name: "whisper-danish-finetune".into()
                },
                Fallback {
                    role: Role::Speech(Language::Danish, Pass::Live),
                    name: "whisper-large-v3-turbo".into()
                },
            ]
        );
        assert_eq!(
            fallbacks[0].note(),
            "“whisper-danish-finetune” is not available for English's final transcript in this \
             version of Attune, so Automatic is used."
        );
        let view = EnginesView::of(&choices, &fallbacks, None, None, &on_disk, Vec::new());
        assert_eq!(
            view.roles[1].fallback.as_deref(),
            Some(fallbacks[0].note().as_str())
        );
        assert_eq!(view.roles[1].current.label, "Automatic · Parakeet v3");
    }

    #[test]
    fn the_picks_write_back_as_names_and_automatic_writes_none() {
        let choices = Choices::default()
            .with(
                Role::Speech(Language::English, Pass::Final),
                Some(Engine::Speech(SpeechModel::Whisper)),
            )
            .with(
                Role::Speakers(Pass::Live),
                Some(Engine::Speakers(Checkpoint::FourVoices(
                    attune_diar::Latency::Auto,
                ))),
            );
        let mut settings = Settings::default();
        choices.write(&mut settings);
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            json["speech_engines"],
            serde_json::json!({"en": {"final": "whisper-large-v3-turbo"}})
        );
        assert_eq!(
            json["speaker_engines"],
            serde_json::json!({"live": "sortformer"})
        );
        assert_eq!(Choices::read(&settings), (choices.clone(), Vec::new()));
        // Back to Automatic: no names left.
        let automatic = choices
            .with(Role::Speech(Language::English, Pass::Final), None)
            .with(Role::Speakers(Pass::Live), None);
        automatic.write(&mut settings);
        let json = serde_json::to_value(&settings).unwrap();
        assert!(json.get("speech_engines").is_none(), "{json}");
        assert!(json.get("speaker_engines").is_none(), "{json}");
    }

    #[test]
    fn a_meeting_needs_the_files_of_the_engines_it_will_run_live_first() {
        let names = |files: Vec<Artifact>| files.iter().map(|f| f.name).collect::<Vec<_>>();
        let speaker = Checkpoint::automatic().artifact().name;
        assert_eq!(
            names(Choices::default().files(Language::English)),
            ["Parakeet Unified English", speaker, "Parakeet v3"]
        );
        assert_eq!(
            names(Choices::default().files(Language::Danish)),
            [
                "Nemotron 3.5",
                "Whisper large-v3 turbo",
                "Silero VAD",
                speaker
            ]
        );
        let whisper = Choices::default().with(
            Role::Speech(Language::English, Pass::Final),
            Some(Engine::Speech(SpeechModel::Whisper)),
        );
        assert_eq!(
            names(whisper.files(Language::English)),
            [
                "Parakeet Unified English",
                speaker,
                "Whisper large-v3 turbo",
                "Silero VAD"
            ]
        );
    }

    #[test]
    fn danish_live_has_one_choice_and_shows_no_menu() {
        let view = EnginesView::of(&Choices::default(), &[], None, None, &on_disk, Vec::new());
        let danish_live = &view.roles[2];
        assert_eq!(danish_live.role, Role::Speech(Language::Danish, Pass::Live));
        assert_eq!(danish_live.options.len(), 1);
        assert_eq!(danish_live.current.label, "Automatic · Nemotron 3.5");
        let english_live = &view.roles[0];
        let labels: Vec<&str> = english_live
            .options
            .iter()
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(
            labels,
            [
                "Automatic · Parakeet Unified English",
                "Parakeet Unified English",
                "Nemotron 3.5"
            ]
        );
    }

    #[test]
    fn each_choice_says_its_size_whether_it_is_on_disk_what_it_knows_and_its_gpu() {
        let missing_whisper = |files: &[Artifact]| -> Option<Fetching> {
            files.contains(&catalog::WHISPER_TURBO).then(|| Fetching {
                have: 0,
                total: files.iter().map(|f| f.bytes).sum(),
                status: crate::models::DownloadStatus::Idle,
                failure: None,
            })
        };
        let view = EnginesView::of(
            &Choices::default(),
            &[],
            None,
            None,
            &missing_whisper,
            Vec::new(),
        );
        let english_final = &view.roles[1].options;
        assert_eq!(
            english_final[1].facts,
            "740 MB · Downloaded · English and Danish · No GPU needed"
        );
        assert_eq!(
            english_final[2].facts,
            "888 MB · 888 MB to download · English and Danish · No GPU needed"
        );
        assert_eq!(
            view.roles[0].options[1].facts,
            "731 MB · Downloaded · English only · No GPU needed"
        );
        let speakers_live = &view.roles[4].options;
        assert_eq!(
            speakers_live[1].facts,
            "199 MB · Downloaded · Up to 8 voices · Needs a GPU"
        );
        assert_eq!(
            speakers_live[2].facts,
            "139 MB · Downloaded · Up to 4 voices · No GPU needed"
        );
        assert_eq!(
            view.roles[5].options[1].facts, "199 MB · Downloaded · Up to 8 voices · No GPU needed",
            "after the meeting the CPU keeps up"
        );
    }

    #[test]
    fn a_speaker_model_that_needs_a_gpu_is_refused_live_only_where_there_is_none() {
        let refused = Role::Speakers(Pass::Live).refuses(Engine::Speakers(Checkpoint::Nemotron));
        assert_eq!(refused.is_some(), !cfg!(target_os = "macos"));
        assert_eq!(
            Role::Speakers(Pass::Final).refuses(Engine::Speakers(Checkpoint::Nemotron)),
            None
        );
    }
}
