//! One Attune at a time: two would share capture, and later the meetings
//! folder. It takes an advisory lock on a file, as Hex does
//! (`src/desktop/instance.rs`, anomalyco/hex@e8cbeb9); the kernel releases it
//! when the process exits or crashes, so a crash never leaves a stale lock.
//! The file stays; only the lock matters.
//!
//! `shell::claim_single_instance` picks the directory (`shell::support_dir`:
//! the app's Application Support folder on macOS, or `Attune` in the data
//! directory on Linux) and brings the running copy forward on macOS when the
//! lock is taken.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// Held for the life of the process. Dropping it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Why the lock was not taken.
#[derive(Debug)]
pub enum LockError {
    /// Another process holds it: another copy is running.
    Held,
    /// The lock file could not be made or opened.
    Io(io::Error),
}

/// Takes the lock on `dir/app.lock`, creating the directory if needed.
pub fn acquire(dir: &Path) -> Result<InstanceLock, LockError> {
    fs::create_dir_all(dir).map_err(LockError::Io)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("app.lock"))
        .map_err(LockError::Io)?;
    match file.try_lock() {
        Ok(()) => Ok(InstanceLock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(LockError::Held),
        Err(TryLockError::Error(error)) => Err(LockError::Io(error)),
    }
}
