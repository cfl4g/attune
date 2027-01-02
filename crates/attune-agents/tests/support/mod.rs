//! What the runtime tests share: a folder per test, scripted "models" for the
//! fake llama-server (`fake_llama_server.rs`), and what the fake recorded.

#![allow(dead_code, reason = "each test file uses part of it")]

use std::collections::HashMap;
use std::fs;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use attune_agents::{ModelError, ModelFiles, ModelStore, ServedModel, ServerSettings};
use attune_core::clock::{Clock, SystemClock};
use serde_json::Value;

pub const FAKE_SERVER: &str = env!("CARGO_BIN_EXE_fake-llama-server");

/// A test's own folder, with the scripts it gave each model.
pub struct Fixture {
    pub dir: PathBuf,
    pub store: Arc<FakeStore>,
}

impl Fixture {
    pub fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("attune-agents-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(FakeStore {
            dir: dir.clone(),
            downloadable: Mutex::new(HashMap::new()),
            downloads: AtomicUsize::new(0),
        });
        Fixture { dir, store }
    }

    /// Installs `model` as a script the fake follows.
    pub fn script(&self, model: impl Into<ServedModel>, script: Value) -> &Fixture {
        self.store.install(model.into(), &script);
        self
    }

    /// Makes `model` available only after a download.
    pub fn downloadable(&self, model: impl Into<ServedModel>, script: Value) -> &Fixture {
        self.store
            .downloadable
            .lock()
            .unwrap()
            .insert(model.into(), script);
        self
    }

    /// Settings that start the fake, with the app's timeouts unless a test
    /// changes them.
    pub fn settings(&self) -> ServerSettings {
        let mut settings = ServerSettings::new(
            PathBuf::from(FAKE_SERVER),
            Arc::clone(&self.store) as Arc<dyn ModelStore>,
            self.dir.join("logs").join("llama-server.log"),
        );
        settings.start_timeout = Duration::from_secs(10);
        settings
    }

    fn recorded(&self, model: ServedModel, what: &str) -> Vec<String> {
        fs::read_to_string(self.dir.join(format!("{}.json.{what}", model.id())))
            .map(|text| text.lines().map(String::from).collect())
            .unwrap_or_default()
    }

    /// The JSON body of each request the fake got for `model`, in order.
    pub fn requests(&self, model: impl Into<ServedModel>) -> Vec<Value> {
        self.recorded(model.into(), "requests")
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The command line of each start of the fake for `model`.
    pub fn starts(&self, model: impl Into<ServedModel>) -> Vec<String> {
        self.recorded(model.into(), "starts")
    }

    /// The loopback port passed on the command line of each start of the fake.
    pub fn start_ports(&self, model: impl Into<ServedModel>) -> Vec<u16> {
        self.starts(model)
            .into_iter()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                while let Some(word) = words.next() {
                    if word == "--port" {
                        return words.next()?.parse().ok();
                    }
                }
                None
            })
            .collect()
    }

    /// `done n` or `disconnected n` for each reply the fake finished.
    pub fn events(&self, model: impl Into<ServedModel>) -> Vec<String> {
        self.recorded(model.into(), "events")
    }

    /// Waits up to `within` for `condition`, checking every 20 ms.
    pub fn eventually(&self, within: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let clock = SystemClock;
        let until = clock.now() + within;
        while clock.now() < until {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        condition()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).ok();
    }
}

/// Scripts in place of downloaded models. Counts downloads, so a test can
/// show a request never downloads.
pub struct FakeStore {
    dir: PathBuf,
    downloadable: Mutex<HashMap<ServedModel, Value>>,
    pub downloads: AtomicUsize,
}

impl FakeStore {
    fn files(&self, model: ServedModel) -> ModelFiles {
        ModelFiles {
            weights: self.dir.join(format!("{}.json", model.id())),
            draft: matches!(model, ServedModel::Chat(_))
                .then(|| self.dir.join(format!("{}.draft", model.id()))),
        }
    }

    fn install(&self, model: ServedModel, script: &Value) {
        let files = self.files(model);
        fs::write(&files.weights, script.to_string()).unwrap();
        if let Some(draft) = &files.draft {
            fs::write(draft, "draft head").unwrap();
        }
    }
}

impl ModelStore for FakeStore {
    fn installed(&self, model: ServedModel) -> Option<ModelFiles> {
        let files = self.files(model);
        files.weights.exists().then_some(files)
    }

    fn download(&self, model: ServedModel) -> Result<ModelFiles, ModelError> {
        if let Some(files) = self.installed(model) {
            return Ok(files);
        }
        self.downloads.fetch_add(1, Ordering::SeqCst);
        let script = self
            .downloadable
            .lock()
            .unwrap()
            .remove(&model)
            .ok_or_else(|| ModelError::Download("nothing to download".into()))?;
        self.install(model, &script);
        Ok(self.files(model))
    }
}

/// Whether anything accepts connections on `port` on loopback.
pub fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok()
}

/// Checks `requests`, one JSON line each, against `tests/golden/{name}`;
/// with `ATTUNE_UPDATE_GOLDENS` set, writes them there instead.
pub fn golden_requests(requests: &[Value], name: &str) {
    let actual: String = requests
        .iter()
        .map(|request| format!("{request}\n"))
        .collect();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if attune_core::config::flag(attune_core::config::UPDATE_GOLDENS) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap();
    assert!(
        actual == expected,
        "the requests differ from {}",
        path.display()
    );
}
