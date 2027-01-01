//! Import Recordings… and Load Transcript… under the new-meeting card, by
//! scripted input and scripted file dialogs, against real threads: the
//! importer, the library and the final pass, with a fake transcriber in
//! place of Parakeet; and the synthetic recordings decoded and through the
//! real Parakeet v3, when it is installed (skipped otherwise, unless
//! `ATTUNE_REQUIRE_MODEL` is set, as the speech model's tests). The files
//! are made here or are the synthetic fixtures.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_app::import::Importer;
use attune_app::offscreen;
use attune_app::scenes;
use attune_app::screen::{Page, SIZE, Ui, keys};
use attune_asr::catalog;
use attune_core::clock;
use attune_core::config::{self, Config, REQUIRE_MODEL};
use attune_core::date::Timestamp;
use attune_core::engine::EngineError;
use attune_core::finish::{FinalPass, FinalTranscriber, Finisher};
use attune_core::language::Language;
use attune_core::library::{Library, Roots};
use attune_core::session::SessionSnapshot;
use attune_core::store::{MeetingStore, Stage};
use attune_core::terms::Terms;
use attune_core::time::StreamTime;
use attune_core::transcript::{MeetingId, Word};
use common::{FRAME, click, settle, text_of, texts, with_poll};
use rune::{FileDialogKind, Runtime};

/// Stands in for Parakeet v3: says it is halfway, holds each run until the
/// test lets it go, then hears the same three words in any recording.
struct HeldFinalPass {
    go: Arc<Mutex<Receiver<()>>>,
}

impl FinalTranscriber for HeldFinalPass {
    fn transcribe(
        &mut self,
        _audio: &Path,
        _language: Language,
        _engine: Option<&str>,
        _terms: &Terms,
        proceed: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Word>, EngineError> {
        if !proceed(0.5) {
            return Err(EngineError("stopped".into()));
        }
        let go = self.go.lock().unwrap().recv();
        if go.is_err() || !proceed(1.0) {
            return Err(EngineError("stopped".into()));
        }
        let at = StreamTime::from_millis;
        Ok(vec![
            Word::new("Good", at(100), at(400)),
            Word::new("morning", at(400), at(800)),
            Word::new("everyone.", at(800), at(1_300)),
        ])
    }
}

/// The window with an importer, the library and a final pass on an empty
/// meetings folder.
struct App {
    rt: Runtime<Ui>,
    store: MeetingStore,
    importer: Importer,
    finisher: Finisher,
    /// Lets the final pass's next run go.
    go: Sender<()>,
    dir: tempfile::TempDir,
}

impl Drop for App {
    fn drop(&mut self) {
        self.importer.stop();
        self.finisher.stop();
    }
}

fn app() -> App {
    app_after(|_| {})
}

/// The same, with `before` run on the meetings folder before the threads
/// start.
fn app_after(before: impl FnOnce(&Path)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let meetings = dir.path().join("Meetings");
    fs::create_dir_all(&meetings).unwrap();
    before(&meetings);
    let store = MeetingStore::new(&meetings);
    let (go, held) = mpsc::channel();
    let pass = FinalPass {
        words: Box::new(HeldFinalPass {
            go: Arc::new(Mutex::new(held)),
        }),
        speakers: None,
    };
    let finisher = Finisher::spawn(store.clone(), pass, clock::system()).unwrap();
    let library = Library::spawn(
        Roots {
            meetings: meetings.clone(),
            swift: None,
        },
        Duration::from_secs(3_600),
        clock::system(),
    )
    .unwrap();
    let refresh = library.clone();
    finisher.on_saved(move |_| refresh.refresh());
    let importer = Importer::spawn(
        store.clone(),
        Some(finisher.clone()),
        Some(library.clone()),
        clock::system(),
    )
    .unwrap();
    let ui = Ui::showing(SessionSnapshot::default())
        .with_calendar(scenes::calendar())
        .with_library(library)
        .with_importer(importer.clone())
        .with_finisher(&finisher);
    // Tall enough for the whole new-meeting card and the links under it,
    // which the person scrolls to in a shorter window.
    let mut rt = with_poll(offscreen::runtime(ui, (SIZE.0, SIZE.1 + 200.0)));
    until(&mut rt, "the library's first scan", |rt| {
        rt.state.catalog.loaded
    });
    App {
        rt,
        store,
        importer,
        finisher,
        go,
        dir,
    }
}

/// Runs frames until `done`, as the threads work alongside.
fn until(rt: &mut Runtime<Ui>, what: &str, done: impl Fn(&Runtime<Ui>) -> bool) {
    for _ in 0..5_000 {
        if done(rt) {
            settle(rt);
            return;
        }
        rt.frame(FRAME);
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("waited for {what}");
}

/// Answers the Open dialog a press asked for with `path`, after checking
/// that it offers files with `extension`.
fn answer(rt: &mut Runtime<Ui>, extension: &str, path: &Path) {
    let (kind, options) = rt.file_dialog().expect("an Open dialog");
    assert_eq!(kind, FileDialogKind::Open);
    assert!(
        options
            .filters
            .iter()
            .any(|(_, extensions)| extensions.iter().any(|e| e == extension)),
        "{:?}",
        options.filters
    );
    rt.resolve_file_dialog(Some(path.to_path_buf())).unwrap();
    settle(rt);
}

/// The meeting on screen, once the window opened one.
fn opened(rt: &Runtime<Ui>) -> Option<MeetingId> {
    match rt.state.page {
        Page::Meeting(id) => Some(id),
        Page::Live | Page::Search | Page::Actions => None,
    }
}

/// A 16 kHz WAV of `seconds` at a steady level whose RIFF INFO says when it
/// was recorded (`ICRD`), as recorders write it.
fn recording(path: &Path, recorded: &str, seconds: f64) {
    recording_at(path, recorded, seconds, 4_000);
}

/// The same, at `level` (16-bit).
fn recording_at(path: &Path, recorded: &str, seconds: f64, level: i16) {
    let mut value = recorded.as_bytes().to_vec();
    value.push(0);
    if value.len() % 2 == 1 {
        value.push(0);
    }
    let mut info = b"INFOICRD".to_vec();
    info.extend_from_slice(&(value.len() as u32).to_le_bytes());
    info.extend_from_slice(&value);
    let frames = (16_000.0 * seconds) as usize;
    let samples: Vec<u8> = std::iter::repeat_n(level, frames)
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut body = b"WAVEfmt ".to_vec();
    body.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel, 16 kHz, 32,000 bytes a second, 2-byte frames, 16 bits.
    for (value, width) in [(1u32, 2), (1, 2), (16_000, 4), (32_000, 4), (2, 2), (16, 2)] {
        body.extend_from_slice(&value.to_le_bytes()[..width]);
    }
    body.extend_from_slice(b"LIST");
    body.extend_from_slice(&(info.len() as u32).to_le_bytes());
    body.extend_from_slice(&info);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    body.extend_from_slice(&samples);
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    fs::write(path, file).unwrap();
}

fn transcript_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../attune-core/tests/fixtures/import")
        .join(name)
}

#[test]
fn import_recordings_joins_them_in_recording_order_and_the_final_pass_transcribes_them() {
    let mut app = app();
    let later = app.dir.path().join("Standup later.wav");
    let earlier = app.dir.path().join("Standup earlier.wav");
    recording(&later, "2026-11-03T10:00:00Z", 0.5);
    recording(&earlier, "2026-11-03T09:00:00Z", 1.0);

    // Chosen one at a time, the later first: the list orders them.
    click(&mut app.rt, keys::IMPORT_RECORDINGS);
    answer(&mut app.rt, "m4a", &later);
    click(&mut app.rt, keys::IMPORT_ADD);
    answer(&mut app.rt, "mov", &earlier);
    assert!(
        app.rt.find(keys::IMPORT_RECORDINGS).is_none(),
        "the list in its place"
    );
    assert_eq!(
        text_of(&app.rt, "import-heading").as_deref(),
        Some("2 recordings to join, in this order")
    );
    assert_eq!(
        [0, 1].map(|i| text_of(&app.rt, &format!("import-name-{i}")).unwrap()),
        ["Standup earlier.wav", "Standup later.wav"]
    );
    assert_eq!(
        text_of(&app.rt, "import-when-0").as_deref(),
        Some("Tuesday 3 November 2026, 09:00")
    );

    click(&mut app.rt, keys::IMPORT_START);
    until(&mut app.rt, "the imported meeting to open", |rt| {
        opened(rt).is_some()
    });
    // During its final pass: no words yet, and how far it has come, there
    // and in the header.
    until(&mut app.rt, "the final pass's share", |rt| {
        text_of(rt, "empty-title").as_deref() == Some("Transcribing · 50%")
    });
    let meta = text_of(&app.rt, keys::MEETING_META).unwrap();
    assert!(meta.ends_with(" · Transcribing · 50%"), "{meta}");
    let id = opened(&app.rt).unwrap();
    let document = app.store.read(id).unwrap().unwrap();
    // Named after the first recording, dated by it.
    assert_eq!(document.title, "Standup earlier");
    assert_eq!(
        document.created_at,
        Timestamp::parse("2026-11-03T09:00:00Z").unwrap()
    );
    // One recording: the earlier second, then the later half second.
    let audio = hound::WavReader::open(app.store.audio_path(id)).unwrap();
    assert_eq!((audio.spec().sample_rate, audio.len()), (16_000, 24_000));
    // Nothing of the decode left beside the packages.
    let left: Vec<_> = fs::read_dir(app.store.root())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with('.'))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    app.go.send(()).unwrap();
    until(&mut app.rt, "the final transcript", |rt| {
        texts(rt)
            .iter()
            .any(|t| t.contains("Good morning everyone."))
    });
    assert_eq!(app.store.read(id).unwrap().unwrap().stage, Stage::Final);
    // Finished: the header says which transcript it is again.
    let meta = text_of(&app.rt, keys::MEETING_META).unwrap();
    assert!(meta.ends_with(" · Final transcript"), "{meta}");
}

fn names(rt: &Runtime<Ui>) -> Vec<String> {
    (0..rt.state.chosen_recordings().len())
        .map(|i| text_of(rt, &format!("import-name-{i}")).unwrap())
        .collect()
}

#[test]
fn chosen_recordings_move_up_and_down_and_are_removed_and_the_order_is_the_import() {
    let mut app = app();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|n| app.dir.path().join(format!("{n}.wav")));
    // Each at its own level, to tell them apart once joined.
    recording_at(&a, "2026-11-03T09:00:00Z", 0.25, 1_000);
    recording_at(&b, "2026-11-03T09:10:00Z", 0.5, 2_000);
    recording_at(&c, "2026-11-03T09:20:00Z", 1.0, 3_000);
    recording_at(&d, "2026-11-03T09:05:00Z", 2.0, 4_000);
    // Several at once, as the panel answers: listed in recording order.
    let several = [c.clone(), a.clone(), b.clone()];
    app.rt.update(|ui, _| ui.add_recordings(&several));
    settle(&mut app.rt);
    assert_eq!(names(&app.rt), ["a.wav", "b.wav", "c.wav"]);
    // The first can't go up, nor the last down.
    click(&mut app.rt, "import-up-0");
    click(&mut app.rt, "import-down-2");
    assert_eq!(names(&app.rt), ["a.wav", "b.wav", "c.wav"]);

    // c up to first, then a down past b: the person's order.
    click(&mut app.rt, "import-up-2");
    click(&mut app.rt, "import-up-1");
    click(&mut app.rt, "import-down-1");
    assert_eq!(names(&app.rt), ["c.wav", "b.wav", "a.wav"]);
    // Removed; and one added after goes last, though recorded earlier.
    click(&mut app.rt, "import-remove-1");
    assert_eq!(names(&app.rt), ["c.wav", "a.wav"]);
    click(&mut app.rt, keys::IMPORT_ADD);
    answer(&mut app.rt, "wav", &d);
    assert_eq!(names(&app.rt), ["c.wav", "a.wav", "d.wav"]);

    click(&mut app.rt, keys::IMPORT_START);
    until(&mut app.rt, "the imported meeting to open", |rt| {
        opened(rt).is_some()
    });
    let id = opened(&app.rt).unwrap();
    // Joined in that order: c's second, a's quarter, d's two seconds;
    // dated and named by the first, as it was joined.
    let samples: Vec<i32> = hound::WavReader::open(app.store.audio_path(id))
        .unwrap()
        .samples::<f32>()
        .map(|s| (s.unwrap() * 32_768.0).round() as i32)
        .collect();
    let mut runs: Vec<(i32, usize)> = Vec::new();
    for sample in samples {
        match runs.last_mut() {
            Some((level, count)) if *level == sample => *count += 1,
            _ => runs.push((sample, 1)),
        }
    }
    assert_eq!(runs, [(3_000, 16_000), (1_000, 4_000), (4_000, 32_000)]);
    let document = app.store.read(id).unwrap().unwrap();
    assert_eq!(document.title, "c");
    assert_eq!(
        document.created_at,
        Timestamp::parse("2026-11-03T09:20:00Z").unwrap()
    );
    app.go.send(()).unwrap();
}

#[test]
fn removing_every_chosen_recording_brings_back_the_links() {
    let mut app = app();
    let a = app.dir.path().join("a.wav");
    recording(&a, "2026-11-03T09:00:00Z", 0.25);
    click(&mut app.rt, keys::IMPORT_RECORDINGS);
    answer(&mut app.rt, "wav", &a);
    click(&mut app.rt, "import-remove-0");
    assert!(app.rt.state.chosen_recordings().is_empty());
    assert!(app.rt.find(keys::IMPORT_RECORDINGS).is_some());
}

#[test]
fn load_transcript_makes_a_final_meeting_with_the_cards_setup_and_opens_it() {
    let mut app = app();
    app.rt.state.type_title("Morning sync");
    settle(&mut app.rt);

    click(&mut app.rt, keys::LOAD_TRANSCRIPT);
    answer(&mut app.rt, "md", &transcript_fixture("standup.md"));
    until(&mut app.rt, "the loaded meeting to open", |rt| {
        opened(rt).is_some()
    });
    let id = opened(&app.rt).unwrap();
    assert_eq!(
        text_of(&app.rt, keys::MEETING_TITLE).as_deref(),
        Some("Morning sync")
    );
    let shown = texts(&app.rt);
    for said in [
        "Good morning. The release build is green again.",
        "I will send the docs tonight.",
    ] {
        assert!(shown.iter().any(|t| t == said), "{said} not in {shown:?}");
    }
    assert_eq!(app.store.read(id).unwrap().unwrap().stage, Stage::Final);
    // The meeting took the title, as a recorded one does.
    assert_eq!(app.rt.state.next_plan().title, "");
}

#[test]
fn a_file_that_cannot_be_imported_says_why_and_leaves_nothing() {
    let mut app = app_after(|meetings| {
        // A decode a crash cut short: removed when the importer starts.
        fs::write(meetings.join(".import-crashed.wav"), b"RIFF").unwrap();
    });
    let notes = app.dir.path().join("notes.md");
    fs::write(&notes, "# Notes\n\nNothing said.\n").unwrap();
    click(&mut app.rt, keys::LOAD_TRANSCRIPT);
    answer(&mut app.rt, "json", &notes);
    until(&mut app.rt, "the failure", |rt| {
        rt.state.import_failure().is_some()
    });
    assert_eq!(
        text_of(&app.rt, "import-failure-detail").as_deref(),
        Some("no transcript passages were found in notes.md")
    );
    click(&mut app.rt, "import-dismiss");
    assert!(app.rt.find(keys::IMPORT_FAILURE).is_none());

    let broken = app.dir.path().join("broken.m4a");
    fs::write(&broken, "not audio").unwrap();
    click(&mut app.rt, keys::IMPORT_RECORDINGS);
    answer(&mut app.rt, "m4a", &broken);
    click(&mut app.rt, keys::IMPORT_START);
    until(&mut app.rt, "the failure", |rt| {
        rt.state.import_failure().is_some()
    });
    let reason = text_of(&app.rt, "import-failure-detail").unwrap();
    assert!(
        reason.starts_with("could not read broken.m4a: "),
        "{reason}"
    );
    assert_eq!(app.rt.state.page, Page::Live);
    let left: Vec<_> = fs::read_dir(app.store.root())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// What the audio fixtures say (macOS `say`: Samantha, then Daniel).
const SPOKEN: [&str; 2] = [
    "This is the first recording of the meeting.",
    "And this is the second part, recorded later.",
];

fn normalized(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

#[test]
fn imported_recordings_come_out_of_the_real_final_pass_as_they_were_said() {
    let config = Config::from_env();
    let directory = catalog::models_dir(config.models_dir.as_deref()).unwrap();
    let required = config::flag(REQUIRE_MODEL);
    if !required && catalog::installed(&catalog::PARAKEET_V3, &directory).is_none() {
        eprintln!(
            "skipped: {} is not in {}; set {REQUIRE_MODEL}=1 to download it",
            catalog::PARAKEET_V3.name,
            directory.display()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let joined = dir.path().join("joined.wav");
    let audio = Path::new(env!("CARGO_MANIFEST_DIR")).join("../attune-audio/tests/fixtures");
    let first = attune_audio::import::decode(
        &[audio.join("first.m4a")],
        &dir.path().join("first.wav"),
        &mut |_| {},
        &|| false,
    )
    .unwrap();
    attune_audio::import::decode(
        &[audio.join("first.m4a"), audio.join("second.mov")],
        &joined,
        &mut |_| {},
        &|| false,
    )
    .unwrap();

    let mut pass = attune_asr::FinalPass::new(directory, required);
    let words = pass
        .transcribe(
            &joined,
            Language::English,
            None,
            &Terms::default(),
            &mut |_| true,
        )
        .unwrap();
    let heard: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(
        normalized(&heard.join(" ")),
        normalized(&SPOKEN.join(" ")),
        "{heard:?}"
    );
    // The second recording's words come after the first recording ends,
    // give or take v3's timings, which lead the audio by up to 0.4 s
    // (`attune-asr/tests/model.rs`).
    let second = words.iter().position(|w| w.text == "And").unwrap();
    let lead = Duration::from_millis(500);
    assert!(words[second].start + lead >= first, "{:?}", words[second]);
    assert!(words[second - 1].end <= first, "{:?}", words[second - 1]);
}
