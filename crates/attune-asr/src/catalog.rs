//! The models Attune downloads (speech, and the speaker models), pinned by
//! revision, size and SHA-256, their download into the app's support
//! directory on first use, and their removal.
//!
//! Copied from Hex: the pins from `src/transcription/artifacts.rs`, the
//! verification receipt and download lock from `src/transcription/models.rs`,
//! and the resumable ranged download from `src/net/download.rs`
//! (anomalyco/hex@e8cbeb9); the cancel flag a download checks between
//! reads and the removal that refuses while a download holds the folder
//! (`download_artifact` and `remove_installed_at`, anomalyco/hex@e117dbe0).
//! Hex also finds the computer's proxy settings (`src/net/proxy`); Attune
//! does not yet.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use attune_core::engine::EngineError;

/// One model file on Hugging Face, pinned to a revision and checksum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub name: &'static str,
    pub repository: &'static str,
    pub revision: &'static str,
    pub filename: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

impl Artifact {
    /// The Hugging Face repository / model card URL for this artifact.
    pub fn huggingface_url(&self) -> String {
        format!("https://huggingface.co/{}", self.repository)
    }
}

/// Parakeet Unified English 0.6B, Q8_0: the live model. The pin Hex ships
/// (`PARAKEET_UNIFIED_ENGLISH_ARTIFACT`). The current `main` revision of the
/// same repository is a different, smaller file that this transcribe.cpp
/// revision cannot load.
pub const PARAKEET_UNIFIED_EN: Artifact = Artifact {
    name: "Parakeet Unified English",
    repository: "handy-computer/parakeet-unified-en-0.6b-gguf",
    revision: "7e948f21b7bdbac698d3318db9d350f1096f3b6c",
    filename: "parakeet-unified-en-0.6b-Q8_0.gguf",
    bytes: 731_357_568,
    sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
};

/// Parakeet TDT 0.6B v3, Q8_0: the offline final pass. Hex's pin
/// (`PARAKEET_V3_ARTIFACT`).
pub const PARAKEET_V3: Artifact = Artifact {
    name: "Parakeet v3",
    repository: "handy-computer/parakeet-tdt-0.6b-v3-gguf",
    revision: "85ac09ea12fc4b1112fa76810059364bc6adc9de",
    filename: "parakeet-tdt-0.6b-v3-Q8_0.gguf",
    bytes: 739_508_576,
    sha256: "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7",
};

/// NVIDIA's Nemotron 3.5 ASR Streaming 0.6B, Q8_0: the live Danish model,
/// cache-aware streaming with a language prompt. The pin Hex ships
/// (`NEMOTRON_3_5_ASR_ARTIFACT`, OpenMDW-1.1, handy-computer's file, which
/// carries the licence and notice beside it).
pub const NEMOTRON_3_5: Artifact = Artifact {
    name: "Nemotron 3.5",
    repository: "handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf",
    revision: "53ce288f69326b415aeef030cfcb02a08a8096dd",
    filename: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
    bytes: 751_094_240,
    sha256: "b94545b313b3223fda7b2857a52681da813935c2127643d1e9ff0c23d988089c",
};

/// OpenAI's Whisper large-v3 turbo, Q8_0: Danish's final pass. The pin Hex
/// ships (`WHISPER_ARTIFACT`, MIT, handy-computer's file). A Danish
/// fine-tune makes fewer errors; ADR 0005 says why this is the default and
/// how to bring the fine-tune back.
pub const WHISPER_TURBO: Artifact = Artifact {
    name: "Whisper large-v3 turbo",
    repository: "handy-computer/whisper-large-v3-turbo-gguf",
    revision: "d222c9f621c1128299248f2ded4d8a1820519780",
    filename: "whisper-large-v3-turbo-Q8_0.gguf",
    bytes: 886_381_824,
    sha256: "d5e65f2b0828802ae2c231673d31982cebe3a778c95d9494a9f3efee6bd17448",
};

/// Silero VAD v6.2: finds the speech in a Danish meeting's recording, so the
/// final pass cuts it at pauses. Hex's pin (`SPEECH_DETECTOR_ARTIFACT`).
pub const SILERO_VAD: Artifact = Artifact {
    name: "Silero VAD",
    repository: "handy-computer/silero-vad-v6.2-gguf",
    revision: "a9b2d61c20ae4ddf3644edb34969e8185a485448",
    filename: "silero-vad-v6.2-F32.gguf",
    bytes: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

/// Streaming Sortformer 4-speaker v2.1, Q8_0: the speaker model on Linux and
/// Windows (`attune_diar::Sortformer` with `Checkpoint::FourVoices`), as the
/// speaker bake-off measured it.
/// NVIDIA Open Model License. Of the F32, F16 and Q8_0 files transcribe.cpp
/// ships, Q8_0 is the smallest and the one the bake-off measured.
pub const SORTFORMER_4SPK: Artifact = Artifact {
    name: "Sortformer speaker model",
    repository: "handy-computer/diar_streaming_sortformer_4spk-v2.1-gguf",
    revision: "60ebab3ef7cae9869be0abcde13360347e96ba03",
    filename: "diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf",
    bytes: 139_310_336,
    sha256: "a5dacdc650790266c7a362e54e6bf51952015487edaa606c4e11632bc32442a9",
};

/// Nemotron 3 Diarization (Streaming Sortformer v3, eight voices), F16: the
/// speaker model on a Mac (`attune_diar::Sortformer` with
/// `Checkpoint::Nemotron`). NVIDIA's weights, OpenMDW-1.1; the file is
/// Glimpse's conversion for transcribe.cpp (the port Attune's transcribe.cpp
/// patch carries), and its repository carries the licence beside it. F16,
/// not the Q8_0 beside it: on a real four-person meeting (AMI ES2004a,
/// distant microphone) F16 put 95.4 % of the speech under the right person,
/// as the full-precision reference does (95.4 %), and Q8_0 76.2 % (ADR 0006).
pub const NEMOTRON_DIAR: Artifact = Artifact {
    name: "Nemotron speaker model",
    repository: "Glimpse-Dictation/Nemotron-3-Diarization-gguf",
    revision: "273ebb0e65377f74576768257cd11f00c248c39d",
    filename: "nemotron-3-diarization-F16.gguf",
    bytes: 198_808_256,
    sha256: "5513da21cc39fc3ab5a36bd945324aeb013369b63172849b4ef174686e15f27c",
};

impl Artifact {
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repository, self.revision, self.filename
        )
    }
}

/// Where models live: `ATTUNE_MODELS_DIR` when set (`Config::models_dir`),
/// else `Attune/Models` in the platform's data directory
/// (`~/Library/Application Support/Attune/Models` on macOS).
pub fn models_dir(configured: Option<&Path>) -> Result<PathBuf, EngineError> {
    match configured {
        Some(directory) => Ok(directory.to_path_buf()),
        None => dirs::data_dir()
            .map(|data| data.join("Attune").join("Models"))
            .ok_or_else(|| EngineError("this system has no data directory for models".into())),
    }
}

/// The verified model in `directory`, if it is there. Checks the receipt
/// written after the last full verification, so it costs a `stat`, not a
/// 700 MB hash.
pub fn installed(artifact: &Artifact, directory: &Path) -> Option<PathBuf> {
    let path = directory.join(artifact.filename);
    receipt_matches(&path, artifact).then_some(path)
}

/// The model in `directory`, downloading and verifying it first if needed.
/// A download resumes where an earlier one stopped. Concurrent callers (two
/// processes) wait for each other on a lock file.
pub fn ensure(artifact: &Artifact, directory: &Path) -> Result<PathBuf, EngineError> {
    ensure_reporting(artifact, directory, &AtomicBool::new(false), &mut |_| {})
}

/// [`ensure`], telling `progress` how many of the model's bytes are on disk
/// as its download grows, as Hex's `download_with_progress`
/// (`src/transcription/models.rs`, anomalyco/hex@e8cbeb9), and stopping
/// with [`CANCELLED`] once `canceled` is set, between two reads. A
/// cancelled download keeps what it fetched, so the next one resumes, as
/// Hex keeps it for retry.
pub fn ensure_reporting(
    artifact: &Artifact,
    directory: &Path,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, EngineError> {
    ensure_from(artifact, directory, &artifact.url(), canceled, progress)
}

/// Why a download that [`ensure_reporting`] was told to cancel stopped.
pub const CANCELLED: &str = "the download was cancelled";

/// Removes `artifact` from `directory`: the model, its receipt and any
/// partial download, as Hex's `remove_installed_at`. Returns the bytes
/// freed. Refused, removing nothing, while a download holds the folder's
/// lock. A model that is not there frees nothing.
pub fn remove(artifact: &Artifact, directory: &Path) -> Result<u64, EngineError> {
    let fail = |error: &dyn std::fmt::Display| {
        EngineError(format!("could not remove {}: {error}", artifact.name))
    };
    if !directory.is_dir() {
        return Ok(0);
    }
    let lock = File::create(directory.join(".download.lock")).map_err(|e| fail(&e))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err(fail(&"a model is downloading; try again when it finishes"));
        }
        Err(fs::TryLockError::Error(error)) => return Err(fail(&error)),
    }
    let path = directory.join(artifact.filename);
    let mut freed = 0;
    for file in [
        receipt_path(&path),
        directory.join(format!("{}.partial", artifact.filename)),
        path.clone(),
    ] {
        let length = fs::metadata(&file).map_or(0, |m| m.len());
        match fs::remove_file(&file) {
            Ok(()) => freed += length,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(fail(&error)),
        }
    }
    Ok(freed)
}

pub(crate) fn ensure_from(
    artifact: &Artifact,
    directory: &Path,
    url: &str,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, EngineError> {
    ensure_from_with_piece(artifact, directory, url, PIECE, canceled, progress)
}

fn ensure_from_with_piece(
    artifact: &Artifact,
    directory: &Path,
    url: &str,
    piece_size: u64,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, EngineError> {
    let fail = |what: &str, error: &dyn std::fmt::Display| {
        EngineError(format!("{} {what}: {error}", artifact.name))
    };
    // An installed model never waits for another model's download to
    // release the folder's lock: the receipt is written last, after the file
    // is whole and in place.
    if let Some(installed) = installed(artifact, directory) {
        return Ok(installed);
    }
    if canceled.load(Ordering::Acquire) {
        return Err(EngineError(CANCELLED.into()));
    }
    fs::create_dir_all(directory).map_err(|e| fail("could not make its folder", &e))?;
    let lock = File::create(directory.join(".download.lock"))
        .map_err(|e| fail("could not lock its folder", &e))?;
    lock.lock()
        .map_err(|e| fail("could not lock its folder", &e))?;
    let destination = directory.join(artifact.filename);
    if receipt_matches(&destination, artifact) {
        return Ok(destination);
    }
    if destination.exists() {
        match verify(&destination, artifact) {
            Ok(()) => {
                write_receipt(&destination, artifact)?;
                return Ok(destination);
            }
            // Replaced below, after its replacement verifies.
            Err(_invalid) => {}
        }
    }
    let partial = directory.join(format!("{}.partial", artifact.filename));
    if fs::metadata(&partial).is_ok_and(|m| m.len() > artifact.bytes) {
        fs::remove_file(&partial).map_err(|e| fail("could not restart its download", &e))?;
    }
    download_pieces(
        url,
        &partial,
        artifact.bytes,
        piece_size,
        canceled,
        progress,
    )?;
    if let Err(error) = verify(&partial, artifact) {
        // A bad file never resumes: the next attempt starts over.
        fs::remove_file(&partial).ok();
        return Err(error);
    }
    fs::rename(&partial, &destination).map_err(|e| fail("could not be moved into place", &e))?;
    write_receipt(&destination, artifact)?;
    Ok(destination)
}

fn verify(path: &Path, artifact: &Artifact) -> Result<(), EngineError> {
    let length = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if length != artifact.bytes {
        return Err(EngineError(format!(
            "{} is {length} bytes, expected {}",
            artifact.name, artifact.bytes
        )));
    }
    let digest =
        sha256(path).map_err(|e| EngineError(format!("could not read {}: {e}", artifact.name)))?;
    if digest != artifact.sha256 {
        return Err(EngineError(format!(
            "{} failed its checksum: SHA-256 {digest}, expected {}",
            artifact.name, artifact.sha256
        )));
    }
    Ok(())
}

fn sha256(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// What a full verification found, kept beside the model so the next start
/// trusts an unchanged file without hashing it again (Hex's
/// `VerificationReceipt`).
#[derive(Serialize, Deserialize)]
struct Receipt {
    bytes: u64,
    sha256: String,
    modified_ns: u64,
}

fn receipt_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".verified.json");
    PathBuf::from(name)
}

fn modified_ns(path: &Path) -> Option<u64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    u64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()
}

fn receipt_matches(path: &Path, artifact: &Artifact) -> bool {
    let Ok(length) = fs::metadata(path).map(|m| m.len()) else {
        return false;
    };
    let Some(receipt) = fs::read(receipt_path(path))
        .ok()
        .and_then(|data| serde_json::from_slice::<Receipt>(&data).ok())
    else {
        return false;
    };
    length == artifact.bytes
        && receipt.bytes == artifact.bytes
        && receipt.sha256 == artifact.sha256
        && modified_ns(path) == Some(receipt.modified_ns)
}

fn write_receipt(path: &Path, artifact: &Artifact) -> Result<(), EngineError> {
    let fail = |error: &dyn std::fmt::Display| {
        EngineError(format!(
            "could not record {} as verified: {error}",
            artifact.name
        ))
    };
    let receipt = Receipt {
        bytes: artifact.bytes,
        sha256: artifact.sha256.into(),
        modified_ns: modified_ns(path).ok_or_else(|| fail(&"no modification time"))?,
    };
    let json = serde_json::to_vec(&receipt).map_err(|e| fail(&e))?;
    let temporary = receipt_path(path).with_extension("tmp");
    fs::write(&temporary, json).map_err(|e| fail(&e))?;
    fs::rename(&temporary, receipt_path(path)).map_err(|e| fail(&e))
}

/// Bytes asked for per ranged request, so pieces run in parallel and a
/// pause or retry resumes without re-downloading large chunks.
const PIECE: u64 = 8 << 20;
/// Range requests kept in flight at once against the shared connection pool.
const PARALLEL_PIECES: usize = 4;
/// Per-read inactivity timeout: a stalled socket fails within 60 s, while a
/// slow but live link continues indefinitely instead of hitting a fixed
/// per-piece wall-clock cap.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);

fn build_agent(url: &str) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        // An HTTPS download never follows a redirect to plain HTTP.
        .https_only(url.starts_with("https://"))
        .max_redirects(10)
        .max_idle_connections_per_host(PARALLEL_PIECES)
        .user_agent(concat!("attune/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(READ_TIMEOUT))
        .build()
        .into()
}

fn download_error(url: &str, error: &dyn std::fmt::Display) -> EngineError {
    let host = url.split('/').nth(2).unwrap_or("the server");
    EngineError(format!(
        "could not download a speech model from {host}: {error}"
    ))
}

fn sleep_unless_stopped(duration: Duration, canceled: &AtomicBool, stop: Option<&AtomicBool>) {
    let slice = Duration::from_millis(50);
    let mut elapsed = Duration::ZERO;
    while elapsed < duration {
        if canceled.load(Ordering::Acquire) || stop.is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return;
        }
        let step = slice.min(duration - elapsed);
        thread::sleep(step);
        elapsed += step;
    }
}

/// Fetches `url` into `partial`, appending to what it already holds, until
/// it is `size` bytes long. One HTTP agent pools keep-alive connections
/// across up to [`PARALLEL_PIECES`] concurrent ranges while keeping
/// `partial` a contiguous prefix on disk for safe resume.
fn download_pieces(
    url: &str,
    partial: &Path,
    size: u64,
    piece_size: u64,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), EngineError> {
    if canceled.load(Ordering::Acquire) {
        return Err(EngineError(CANCELLED.into()));
    }
    let have = fs::metadata(partial).map_or(0, |m| m.len());
    progress(have);
    if have >= size {
        return Ok(());
    }
    let agent = build_agent(url);
    let piece_size = piece_size.max(1);
    if size - have <= piece_size {
        return download_sequential(&agent, url, partial, size, piece_size, canceled, progress);
    }
    match download_parallel(
        &agent, url, partial, have, size, piece_size, canceled, progress,
    )? {
        ParallelOutcome::Done => Ok(()),
        ParallelOutcome::FallbackWholeFile => {
            download_sequential(&agent, url, partial, size, size, canceled, progress)
        }
    }
}

/// Fetches remaining pieces one at a time directly into `partial`, reusing
/// `agent`. Used for single-piece files and as fallback when a server does
/// not honor `Range` requests.
fn download_sequential(
    agent: &ureq::Agent,
    url: &str,
    partial: &Path,
    size: u64,
    piece_size: u64,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), EngineError> {
    // Hugging Face redirects every request to a signed CDN URL; later pieces
    // go there directly, and back through the original when it expires.
    let mut location = url.to_owned();
    let mut failures = 0;
    loop {
        if canceled.load(Ordering::Acquire) {
            return Err(EngineError(CANCELLED.into()));
        }
        let have = fs::metadata(partial).map_or(0, |m| m.len());
        progress(have);
        if have >= size {
            return Ok(());
        }
        match stream_piece(
            agent, &location, partial, have, size, piece_size, canceled, progress,
        ) {
            Ok(final_url) => {
                location = final_url;
                failures = 0;
            }
            Err(error) if canceled.load(Ordering::Acquire) => return Err(error),
            Err(error) => {
                failures += 1;
                if failures >= ATTEMPTS {
                    return Err(error);
                }
                location = url.to_owned();
                sleep_unless_stopped(RETRY_DELAY, canceled, None);
            }
        }
    }
}

/// Streams the next piece directly into `partial`; returns the final URL.
#[allow(clippy::too_many_arguments)]
fn stream_piece(
    agent: &ureq::Agent,
    url: &str,
    partial: &Path,
    have: u64,
    size: u64,
    piece_size: u64,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<String, EngineError> {
    let end = size.min(have.saturating_add(piece_size)) - 1;
    let mut response = agent
        .get(url)
        .header("Range", format!("bytes={have}-{end}"))
        .call()
        .map_err(|e| download_error(url, &e))?;
    let final_url = ureq::ResponseExt::get_uri(&response).to_string();
    let start_over = response.status().as_u16() == 200;
    let mut file = match response.status().as_u16() {
        206 => {
            if content_range_start(&response) != Some(have) {
                return Err(download_error(
                    url,
                    &"the server sent a different part of the file",
                ));
            }
            OpenOptions::new().append(true).create(true).open(partial)
        }
        // No ranges: the whole file, from the start.
        200 => OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .open(partial),
        status => return Err(download_error(url, &format!("HTTP {status}"))),
    }
    .map_err(|e| download_error(url, &e))?;
    let mut body = response.body_mut().as_reader();
    let mut buffer = vec![0_u8; 1 << 16];
    // A whole file starts over at zero; a range continues from `have`.
    let mut written = if start_over { 0 } else { have };
    loop {
        if canceled.load(Ordering::Acquire) {
            file.flush().ok();
            return Err(EngineError(CANCELLED.into()));
        }
        let read = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(download_error(url, &error)),
        };
        if written.saturating_add(read as u64) > size {
            drop(file);
            fs::remove_file(partial).ok();
            return Err(download_error(
                url,
                &format!("download exceeded {size} bytes"),
            ));
        }
        file.write_all(&buffer[..read])
            .map_err(|e| download_error(url, &e))?;
        written += read as u64;
        progress(written);
    }
    file.flush().map_err(|e| download_error(url, &e))?;
    Ok(final_url)
}

fn content_range_start(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response
        .headers()
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes "))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, _)| start.parse::<u64>().ok())
}

enum ParallelOutcome {
    Done,
    FallbackWholeFile,
}

struct Schedule {
    next_offset: u64,
    committed: u64,
    stop: bool,
}

enum WorkerMsg {
    Progress { start: u64, bytes: u64 },
    Piece { start: u64, data: Vec<u8> },
    NoRanges,
    Failed(EngineError),
}

enum PieceResult {
    Data(Vec<u8>),
    NoRanges,
    Stopped,
}

/// Fetches remaining ranges with up to [`PARALLEL_PIECES`] workers sharing
/// `agent`'s connection pool, committing completed ranges in order into
/// `partial` so `partial` is always a valid contiguous prefix on disk.
#[allow(clippy::too_many_arguments)]
fn download_parallel(
    agent: &ureq::Agent,
    url: &str,
    partial: &Path,
    have: u64,
    size: u64,
    piece_size: u64,
    canceled: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<ParallelOutcome, EngineError> {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(partial)
        .map_err(|e| download_error(url, &e))?;
    let pieces = (size - have).div_ceil(piece_size);
    let workers = PARALLEL_PIECES.min(pieces as usize).max(1);
    let window = (PARALLEL_PIECES as u64).saturating_mul(piece_size);

    let schedule = Mutex::new(Schedule {
        next_offset: have,
        committed: have,
        stop: false,
    });
    let window_ready = Condvar::new();
    let location = Mutex::new(url.to_owned());
    let stop_flag = AtomicBool::new(false);

    let mut committed = have;
    let mut ready: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut in_flight: BTreeMap<u64, u64> = BTreeMap::new();
    let mut reported = have;
    let mut first_error: Option<EngineError> = None;
    let mut no_ranges = false;

    let (tx, rx) = mpsc::channel::<WorkerMsg>();

    thread::scope(|scope| {
        for _ in 0..workers {
            let worker_tx = tx.clone();
            let worker_agent = agent.clone();
            let schedule = &schedule;
            let window_ready = &window_ready;
            let location = &location;
            let stop_flag = &stop_flag;
            scope.spawn(move || {
                loop {
                    let range = {
                        let mut guard = schedule.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if guard.stop
                                || stop_flag.load(Ordering::Acquire)
                                || canceled.load(Ordering::Acquire)
                            {
                                break None;
                            }
                            if guard.next_offset >= size {
                                break None;
                            }
                            if guard.next_offset < guard.committed.saturating_add(window) {
                                let start = guard.next_offset;
                                let end = size.min(start.saturating_add(piece_size)) - 1;
                                guard.next_offset = end + 1;
                                break Some((start, end));
                            }
                            let (next_guard, _) = window_ready
                                .wait_timeout(guard, Duration::from_millis(50))
                                .unwrap_or_else(|e| e.into_inner());
                            guard = next_guard;
                        }
                    };
                    let Some((start, end)) = range else {
                        break;
                    };
                    match fetch_piece_with_retries(
                        &worker_agent,
                        url,
                        location,
                        start,
                        end,
                        canceled,
                        stop_flag,
                        &worker_tx,
                    ) {
                        Ok(PieceResult::Data(data)) => {
                            if worker_tx.send(WorkerMsg::Piece { start, data }).is_err() {
                                break;
                            }
                        }
                        Ok(PieceResult::NoRanges) => {
                            stop_flag.store(true, Ordering::Release);
                            worker_tx.send(WorkerMsg::NoRanges).ok();
                            break;
                        }
                        Ok(PieceResult::Stopped) => {
                            stop_flag.store(true, Ordering::Release);
                            window_ready.notify_all();
                            break;
                        }
                        Err(error) => {
                            stop_flag.store(true, Ordering::Release);
                            worker_tx.send(WorkerMsg::Failed(error)).ok();
                            break;
                        }
                    }
                }
            });
        }
        drop(tx);

        let halt = || {
            stop_flag.store(true, Ordering::Release);
            schedule.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
            window_ready.notify_all();
        };

        for msg in rx {
            match msg {
                WorkerMsg::Progress { start, bytes } => {
                    if start >= committed && !ready.contains_key(&start) {
                        in_flight.insert(start, bytes);
                        let buffered: u64 = ready.values().map(|v| v.len() as u64).sum();
                        let active: u64 = in_flight.values().sum();
                        let total = committed
                            .saturating_add(buffered)
                            .saturating_add(active)
                            .min(size);
                        if total > reported {
                            reported = total;
                            progress(total);
                        }
                    }
                }
                WorkerMsg::Piece { start, data } => {
                    in_flight.remove(&start);
                    if start >= committed {
                        ready.insert(start, data);
                    }
                    while let Some(chunk) = ready.remove(&committed) {
                        if let Err(error) = file.write_all(&chunk) {
                            if first_error.is_none() {
                                first_error = Some(download_error(url, &error));
                            }
                            halt();
                            break;
                        }
                        committed += chunk.len() as u64;
                    }
                    {
                        let mut guard = schedule.lock().unwrap_or_else(|e| e.into_inner());
                        guard.committed = committed;
                    }
                    window_ready.notify_all();
                    let buffered: u64 = ready.values().map(|v| v.len() as u64).sum();
                    let active: u64 = in_flight.values().sum();
                    let total = committed
                        .saturating_add(buffered)
                        .saturating_add(active)
                        .min(size);
                    if total > reported {
                        reported = total;
                        progress(total);
                    }
                }
                WorkerMsg::NoRanges => {
                    no_ranges = true;
                    halt();
                }
                WorkerMsg::Failed(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    halt();
                }
            }
        }
    });

    file.flush().map_err(|e| download_error(url, &e))?;
    if canceled.load(Ordering::Acquire) {
        return Err(EngineError(CANCELLED.into()));
    }
    if no_ranges {
        return Ok(ParallelOutcome::FallbackWholeFile);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    if committed < size {
        return Err(download_error(
            url,
            &format!("ended early at {committed} of {size} bytes"),
        ));
    }
    Ok(ParallelOutcome::Done)
}

#[allow(clippy::too_many_arguments)]
fn fetch_piece_with_retries(
    agent: &ureq::Agent,
    origin_url: &str,
    location: &Mutex<String>,
    start: u64,
    end: u64,
    canceled: &AtomicBool,
    stop: &AtomicBool,
    tx: &mpsc::Sender<WorkerMsg>,
) -> Result<PieceResult, EngineError> {
    let expected = usize::try_from(end - start + 1).map_err(|e| download_error(origin_url, &e))?;
    let mut failures = 0;
    loop {
        if canceled.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
            return Ok(PieceResult::Stopped);
        }
        let current_url = location.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let attempt = fetch_piece_once(
            agent,
            &current_url,
            start,
            end,
            expected,
            canceled,
            stop,
            tx,
        );
        match attempt {
            Ok((PieceResult::Data(data), Some(final_url))) => {
                *location.lock().unwrap_or_else(|e| e.into_inner()) = final_url;
                return Ok(PieceResult::Data(data));
            }
            Ok((other, _)) => return Ok(other),
            Err(_) if canceled.load(Ordering::Acquire) || stop.load(Ordering::Acquire) => {
                return Ok(PieceResult::Stopped);
            }
            Err(error) => {
                failures += 1;
                if failures >= ATTEMPTS {
                    return Err(error);
                }
                *location.lock().unwrap_or_else(|e| e.into_inner()) = origin_url.to_owned();
                tx.send(WorkerMsg::Progress { start, bytes: 0 }).ok();
                sleep_unless_stopped(RETRY_DELAY, canceled, Some(stop));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_piece_once(
    agent: &ureq::Agent,
    url: &str,
    start: u64,
    end: u64,
    expected: usize,
    canceled: &AtomicBool,
    stop: &AtomicBool,
    tx: &mpsc::Sender<WorkerMsg>,
) -> Result<(PieceResult, Option<String>), EngineError> {
    let mut response = agent
        .get(url)
        .header("Range", format!("bytes={start}-{end}"))
        .call()
        .map_err(|e| download_error(url, &e))?;
    let final_url = ureq::ResponseExt::get_uri(&response).to_string();
    match response.status().as_u16() {
        200 => return Ok((PieceResult::NoRanges, None)),
        206 => {
            if content_range_start(&response) != Some(start) {
                return Err(download_error(
                    url,
                    &"the server sent a different part of the file",
                ));
            }
        }
        status => return Err(download_error(url, &format!("HTTP {status}"))),
    }
    let mut body = response.body_mut().as_reader();
    let mut data = Vec::with_capacity(expected);
    let mut buffer = [0_u8; 1 << 16];
    loop {
        if canceled.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
            return Ok((PieceResult::Stopped, None));
        }
        let read = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(download_error(url, &error)),
        };
        if data.len().saturating_add(read) > expected {
            return Err(download_error(
                url,
                &format!("range response exceeded {expected} bytes"),
            ));
        }
        data.extend_from_slice(&buffer[..read]);
        tx.send(WorkerMsg::Progress {
            start,
            bytes: data.len() as u64,
        })
        .ok();
    }
    if data.len() != expected {
        return Err(download_error(
            url,
            &format!("short range: got {} bytes, expected {expected}", data.len()),
        ));
    }
    Ok((PieceResult::Data(data), Some(final_url)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// "hello", pinned as an artifact (sha256 of "hello").
    const HELLO: Artifact = Artifact {
        name: "Test model",
        repository: "test/test",
        revision: "fixture",
        filename: "hello.gguf",
        bytes: 5,
        sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
    };

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("attune-asr-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A loopback HTTP server that answers ranged GETs from `body` and
    /// counts the requests it served.
    fn serve(body: &'static [u8]) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.gguf", listener.local_addr().unwrap());
        let served = Arc::new(AtomicUsize::new(0));
        let count = served.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut range = None;
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        let (start, end) = value.split_once('-').unwrap();
                        range = Some((
                            start.parse::<usize>().unwrap(),
                            end.parse::<usize>().unwrap(),
                        ));
                    }
                }
                let (start, end) = range.unwrap_or((0, body.len() - 1));
                let end = end.min(body.len() - 1);
                let part = &body[start..=end];
                write!(
                    stream,
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len(),
                    part.len()
                )
                .unwrap();
                stream.write_all(part).unwrap();
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        (url, served)
    }

    #[test]
    fn ensure_downloads_verifies_and_then_trusts_its_receipt() {
        let dir = temp_dir("download");
        let (url, served) = serve(b"hello");
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"hello");
        assert_eq!(installed(&HELLO, &dir), Some(path.clone()));
        let requests = served.load(Ordering::SeqCst);
        assert_eq!(requests, 1);

        // A second call finds the receipt and asks the server nothing.
        assert_eq!(
            ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap(),
            path
        );
        assert_eq!(served.load(Ordering::SeqCst), requests);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ensure_resumes_a_partial_download_from_where_it_stopped() {
        let dir = temp_dir("resume");
        fs::write(dir.join("hello.gguf.partial"), b"hel").unwrap();
        // The server holds only what the resumed range asks for to be right:
        // a request from byte 0 would write "xxxlo".
        let (url, _) = serve(b"xxxlo");
        // Progress counts the bytes on disk: the three kept, then the rest.
        let mut heard = Vec::new();
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |bytes| {
            heard.push(bytes)
        })
        .unwrap();
        assert_eq!(fs::read(path).unwrap(), b"hello");
        assert_eq!(heard.first(), Some(&3));
        assert_eq!(heard.last(), Some(&5));
        assert!(heard.is_sorted(), "{heard:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_installed_model_does_not_wait_for_another_download() {
        let dir = temp_dir("busy");
        let (url, _) = serve(b"hello");
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap();
        // Another download holds the folder's lock.
        let lock = File::create(dir.join(".download.lock")).unwrap();
        lock.lock().unwrap();
        let (done, found) = std::sync::mpsc::channel();
        let (asking, folder) = (url.clone(), dir.clone());
        thread::spawn(move || {
            done.send(
                ensure_from(
                    &HELLO,
                    &folder,
                    &asking,
                    &AtomicBool::new(false),
                    &mut |_| {},
                )
                .unwrap(),
            )
            .ok();
        });
        assert_eq!(found.recv_timeout(Duration::from_secs(5)), Ok(path));
        drop(lock);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ensure_rejects_a_file_that_fails_its_checksum_and_keeps_nothing() {
        let dir = temp_dir("checksum");
        let (url, _) = serve(b"jello");
        let error =
            ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert!(error.0.contains("failed its checksum"), "{error}");
        assert_eq!(installed(&HELLO, &dir), None);
        assert!(!dir.join("hello.gguf").exists());
        assert!(!dir.join("hello.gguf.partial").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn installed_refuses_a_file_changed_after_its_receipt() {
        let dir = temp_dir("changed");
        let (url, _) = serve(b"hello");
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap();
        thread::sleep(Duration::from_millis(20));
        fs::write(&path, b"jello").unwrap();
        assert_eq!(installed(&HELLO, &dir), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cancelled_download_stops_keeps_its_bytes_and_the_next_one_resumes() {
        let dir = temp_dir("cancel");
        let (url, served) = serve(b"hello");
        let canceled = AtomicBool::new(false);
        // Cancelled once the first bytes are on disk.
        let error = ensure_from(&HELLO, &dir, &url, &canceled, &mut |have| {
            if have > 0 {
                canceled.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
        assert_eq!(error.0, CANCELLED);
        assert_eq!(installed(&HELLO, &dir), None);
        assert!(dir.join("hello.gguf.partial").exists(), "kept for the next");
        let requests = served.load(Ordering::SeqCst);

        // The next download finds the bytes and asks for nothing more.
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"hello");
        assert_eq!(served.load(Ordering::SeqCst), requests);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_deletes_the_model_its_receipt_and_its_partial_and_says_what_it_freed() {
        let dir = temp_dir("remove");
        let (url, _) = serve(b"hello");
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap();
        fs::write(dir.join("hello.gguf.partial"), b"he").unwrap();
        let receipt = fs::metadata(receipt_path(&path)).unwrap().len();

        assert_eq!(remove(&HELLO, &dir).unwrap(), 5 + 2 + receipt);
        assert_eq!(installed(&HELLO, &dir), None);
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("hello"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(remove(&HELLO, &dir).unwrap(), 0, "nothing left to free");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_waits_for_no_download_it_refuses_while_one_holds_the_folder() {
        let dir = temp_dir("remove-busy");
        let (url, _) = serve(b"hello");
        let path = ensure_from(&HELLO, &dir, &url, &AtomicBool::new(false), &mut |_| {}).unwrap();
        let lock = File::create(dir.join(".download.lock")).unwrap();
        lock.lock().unwrap();
        let error = remove(&HELLO, &dir).unwrap_err();
        assert!(error.0.contains("downloading"), "{error}");
        assert!(path.exists(), "nothing removed");
        drop(lock);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn models_dir_prefers_the_configured_folder() {
        let configured = Path::new("/tmp/attune-models");
        assert_eq!(models_dir(Some(configured)).unwrap(), configured);
        assert!(models_dir(None).unwrap().ends_with("Attune/Models"));
    }

    struct ParallelStats {
        connections: AtomicUsize,
        requests: AtomicUsize,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        ranges: Mutex<Vec<(usize, usize)>>,
    }

    /// A multi-threaded HTTP/1.1 keep-alive loopback server for parallel range
    /// tests: tracks TCP connection reuse, peak concurrency, and requested
    /// byte ranges.
    fn serve_parallel(
        body: Arc<Vec<u8>>,
        delay: Duration,
        support_ranges: bool,
    ) -> (String, Arc<ParallelStats>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.gguf", listener.local_addr().unwrap());
        let stats = Arc::new(ParallelStats {
            connections: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            ranges: Mutex::new(Vec::new()),
        });
        let server_stats = stats.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    break;
                };
                server_stats.connections.fetch_add(1, Ordering::SeqCst);
                let body = body.clone();
                let stats = server_stats.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    loop {
                        let mut request_line = String::new();
                        match reader.read_line(&mut request_line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let mut range = None;
                        let mut close = false;
                        loop {
                            let mut line = String::new();
                            match reader.read_line(&mut line) {
                                Ok(0) | Err(_) => return,
                                Ok(_) => {}
                            }
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                break;
                            }
                            let lower = trimmed.to_ascii_lowercase();
                            if let Some(value) = lower.strip_prefix("range: bytes=")
                                && let Some((start, end)) = value.split_once('-')
                            {
                                range = Some((
                                    start.parse::<usize>().unwrap(),
                                    end.parse::<usize>().unwrap(),
                                ));
                            }
                            if lower == "connection: close" {
                                close = true;
                            }
                        }
                        let active = stats.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        stats.max_in_flight.fetch_max(active, Ordering::SeqCst);
                        if !delay.is_zero() {
                            thread::sleep(delay);
                        }
                        let write_res = if support_ranges {
                            let (start, end) = range.unwrap_or((0, body.len() - 1));
                            let end = end.min(body.len() - 1);
                            stats.ranges.lock().unwrap().push((start, end));
                            let part = &body[start..=end];
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                body.len(),
                                part.len()
                            );
                            stream
                                .write_all(header.as_bytes())
                                .and_then(|()| stream.write_all(part))
                        } else {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                                body.len()
                            );
                            stream
                                .write_all(header.as_bytes())
                                .and_then(|()| stream.write_all(&body))
                        };
                        stats.in_flight.fetch_sub(1, Ordering::SeqCst);
                        stats.requests.fetch_add(1, Ordering::SeqCst);
                        if write_res.is_err() || close {
                            break;
                        }
                    }
                });
            }
        });
        (url, stats)
    }

    fn synthetic_payload(len: usize) -> Vec<u8> {
        // Non-repeating deterministic pattern so out-of-order assembly errors
        // cannot cancel out.
        let mut out = Vec::with_capacity(len);
        let mut state: u32 = 0x1234_5678;
        for _ in 0..len {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            out.push((state >> 24) as u8);
        }
        out
    }

    fn sha256_hex(data: &[u8]) -> &'static str {
        let mut digest = Sha256::new();
        digest.update(data);
        let hex: String = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Box::leak(hex.into_boxed_str())
    }

    #[test]
    fn parallel_ranged_download_reuses_connections_and_assembles_verified_file() {
        let dir = temp_dir("parallel-full");
        let payload = Arc::new(synthetic_payload(200 * 1024));
        let artifact = Artifact {
            name: "Parallel test model",
            repository: "test/test",
            revision: "fixture",
            filename: "parallel.gguf",
            bytes: payload.len() as u64,
            sha256: sha256_hex(&payload),
        };
        let (url, stats) = serve_parallel(payload.clone(), Duration::from_millis(15), true);
        let mut heard = Vec::new();
        let path = ensure_from_with_piece(
            &artifact,
            &dir,
            &url,
            16 * 1024,
            &AtomicBool::new(false),
            &mut |bytes| heard.push(bytes),
        )
        .unwrap();

        assert_eq!(fs::read(&path).unwrap(), *payload);
        assert_eq!(installed(&artifact, &dir), Some(path));
        assert!(
            heard.is_sorted(),
            "progress must not go backwards: {heard:?}"
        );
        assert_eq!(heard.last(), Some(&(payload.len() as u64)));

        let requests = stats.requests.load(Ordering::SeqCst);
        let connections = stats.connections.load(Ordering::SeqCst);
        let max_in_flight = stats.max_in_flight.load(Ordering::SeqCst);
        assert_eq!(requests, 13, "200 KiB in 16 KiB pieces = 13 requests");
        assert!(
            (2..=PARALLEL_PIECES).contains(&max_in_flight),
            "expected parallel execution (2..={PARALLEL_PIECES}), got {max_in_flight}"
        );
        assert!(
            connections <= PARALLEL_PIECES && connections < requests,
            "expected pooled connection reuse: {connections} connections for {requests} requests"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parallel_ranged_download_resumes_from_partial_and_assembles_verified_file() {
        let dir = temp_dir("parallel-resume");
        let payload = synthetic_payload(200 * 1024);
        let prefix_len = 37_000usize;
        let artifact = Artifact {
            name: "Parallel resume model",
            repository: "test/test",
            revision: "fixture",
            filename: "parallel-resume.gguf",
            bytes: payload.len() as u64,
            sha256: sha256_hex(&payload),
        };
        fs::write(
            dir.join("parallel-resume.gguf.partial"),
            &payload[..prefix_len],
        )
        .unwrap();
        // Poison the prefix on the server so re-downloading from 0 fails checksum.
        let mut server_body = payload.clone();
        for byte in &mut server_body[..prefix_len] {
            *byte ^= 0xFF;
        }
        let (url, stats) = serve_parallel(Arc::new(server_body), Duration::from_millis(10), true);
        let mut heard = Vec::new();
        let path = ensure_from_with_piece(
            &artifact,
            &dir,
            &url,
            16 * 1024,
            &AtomicBool::new(false),
            &mut |bytes| heard.push(bytes),
        )
        .unwrap();

        assert_eq!(fs::read(&path).unwrap(), payload);
        assert_eq!(installed(&artifact, &dir), Some(path));
        assert_eq!(heard.first(), Some(&(prefix_len as u64)));
        assert_eq!(heard.last(), Some(&(payload.len() as u64)));
        assert!(heard.is_sorted(), "{heard:?}");

        let ranges = stats.ranges.lock().unwrap();
        assert!(!ranges.is_empty());
        assert!(
            ranges.iter().all(|(start, _)| *start >= prefix_len),
            "must only fetch bytes after partial prefix {prefix_len}: {ranges:?}"
        );
        assert!(
            stats.max_in_flight.load(Ordering::SeqCst) >= 2,
            "resumed tail should still download in parallel"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parallel_download_falls_back_when_server_ignores_ranges() {
        let dir = temp_dir("parallel-fallback");
        let payload = Arc::new(synthetic_payload(64 * 1024));
        let artifact = Artifact {
            name: "Fallback test model",
            repository: "test/test",
            revision: "fixture",
            filename: "fallback.gguf",
            bytes: payload.len() as u64,
            sha256: sha256_hex(&payload),
        };
        let (url, _stats) = serve_parallel(payload.clone(), Duration::ZERO, false);
        let path = ensure_from_with_piece(
            &artifact,
            &dir,
            &url,
            16 * 1024,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), *payload);
        assert_eq!(installed(&artifact, &dir), Some(path));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn oversized_200_and_206_abort_before_exceeding_limits() {
        use std::io::Write;
        use std::net::TcpListener;

        // 1. Oversized 200 sequential download must abort and remove partial.
        let dir = temp_dir("oversized-200");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sent_bytes = 256 * 1024usize;
        let server = std::thread::spawn(move || {
            for _ in 0..ATTEMPTS {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req = [0u8; 2048];
                let _n = stream.read(&mut req).unwrap_or(0);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {sent_bytes}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes()).ok();
                let chunk = vec![b'A'; 8192];
                for _ in 0..(sent_bytes / 8192) {
                    if stream.write_all(&chunk).is_err() {
                        break;
                    }
                }
            }
        });
        let artifact = Artifact {
            name: "tiny",
            repository: "test/test",
            revision: "fixture",
            filename: "tiny.gguf",
            bytes: 5,
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        };
        let url = format!("http://{addr}/tiny.gguf");
        let mut max_reported = 0u64;
        let err = ensure_from_with_piece(
            &artifact,
            &dir,
            &url,
            16 * 1024,
            &AtomicBool::new(false),
            &mut |d| max_reported = max_reported.max(d),
        )
        .unwrap_err();
        server.join().ok();
        assert!(err.0.contains("exceeded 5 bytes"), "{err}");
        assert!(max_reported <= 5);
        assert!(!dir.join("tiny.gguf.partial").exists());
        fs::remove_dir_all(&dir).unwrap();

        // 2. Oversized 206 parallel piece must abort before buffering past expected.
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2 = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener2.accept() {
                let mut req = [0u8; 2048];
                let _n = stream.read(&mut req).unwrap_or(0);
                let hdr = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-16383/32768\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                stream.write_all(hdr.as_bytes()).ok();
                let chunk = vec![b'B'; 8192];
                for _ in 0..32 {
                    if stream
                        .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                        .is_err()
                        || stream.write_all(&chunk).is_err()
                        || stream.write_all(b"\r\n").is_err()
                    {
                        break;
                    }
                }
                stream.write_all(b"0\r\n\r\n").ok();
            }
        });
        let url2 = format!("http://{addr2}/big.gguf");
        let agent = build_agent(&url2);
        let (tx, _rx) = mpsc::channel();
        let err2 = fetch_piece_once(
            &agent,
            &url2,
            0,
            16383,
            32768,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            &tx,
        )
        .err()
        .expect("oversized 206 must fail");
        server2.join().ok();
        assert!(err2.0.contains("exceeded 32768 bytes"), "{err2}");
    }
}
