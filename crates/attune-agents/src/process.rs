//! OS-level child process supervision so `llama-server` cannot outlive Attune
//! even after a crash or force quit (`SIGKILL` / `TerminateProcess`):
//!
//! - **Linux**: `prctl(PR_SET_PDEATHSIG, SIGKILL)` in `CommandExt::pre_exec`,
//!   invoked from the long-lived `attune-model-server` thread (because Linux
//!   delivers `PDEATHSIG` when the spawning *thread* exits, not only on process
//!   exit), plus verified orphan cleanup at next start as a fallback.
//! - **Windows**: a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so
//!   Windows terminates the child immediately when the parent exits or is
//!   terminated.
//! - **macOS** (which has no `PR_SET_PDEATHSIG`): an advisory exclusive lock
//!   (`llama-server.lock`, released by the kernel on any exit including
//!   `SIGKILL`) paired with a run record (`llama-server.pid.json`) holding the
//!   child's PID, kernel start timestamp, canonical executable path, port and
//!   model path. On next launch, if the lock is acquired, a previous child is
//!   killed only when *every* identity check matches (orphaned, same UID, exact
//!   kernel start timestamp, exact executable path, exact `--port` and
//!   `--model` arguments). A user's own `llama-server`, a second live Attune,
//!   or a reused PID is never touched.

#![allow(
    unsafe_code,
    reason = "OS process lifecycle and orphan-verification syscalls; every unsafe block has a SAFETY comment"
)]

use std::fmt;
use std::io;
use std::path::Path;
use std::process::Child;
#[cfg(target_os = "linux")]
use std::process::Command;

/// Why OS-level orphan protection could not be set up. Starting `llama-server`
/// continues anyway and writes this message as one line in `llama-server.log`.
#[derive(Debug)]
pub(crate) struct ProtectionError {
    pub(crate) step: &'static str,
    pub(crate) error: io::Error,
}

impl fmt::Display for ProtectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[Attune] orphan protection failed at {}: {}",
            self.step, self.error
        )
    }
}

#[cfg(unix)]
use std::fs::{self, File, OpenOptions, TryLockError};
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use serde_json::{Value, json};

/// Configures `command` so the OS terminates the child if its parent dies.
///
/// On Linux this installs `PR_SET_PDEATHSIG = SIGKILL` in `pre_exec` and checks
/// `getppid()` immediately afterwards to close the fork-to-`prctl` race.
/// Callers on Linux MUST run `spawn()` on a thread that lives as long as the
/// child (such as `attune-model-server`), never on a short-lived worker thread.
#[cfg(target_os = "linux")]
pub(crate) fn configure_parent_death(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    let parent_pid = std::process::id() as libc::pid_t;
    // SAFETY: `pre_exec` runs in the forked child before `exec`. Only
    // async-signal-safe syscalls (`prctl`, `getppid`, `_exit`) are called.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent_pid {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

/// Keeps a child assigned to a Windows Job Object configured with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
#[cfg(windows)]
pub(crate) struct ChildJob {
    handle: std::ptr::NonNull<std::ffi::c_void>,
}

#[cfg(windows)]
// SAFETY: A Windows job object handle is process-wide and may be closed from
// any thread.
unsafe impl Send for ChildJob {}

#[cfg(windows)]
// SAFETY: `ChildJob` exposes no interior mutation; only `Drop` closes it.
unsafe impl Sync for ChildJob {}

#[cfg(windows)]
impl ChildJob {
    pub(crate) fn attach(child: &Child) -> Result<ChildJob, ProtectionError> {
        win32::assign_kill_on_close(child).map(|handle| ChildJob { handle })
    }
}

#[cfg(windows)]
impl Drop for ChildJob {
    fn drop(&mut self) {
        // SAFETY: `handle` is an owned Win32 job handle created by
        // `CreateJobObjectW` and closed exactly once here.
        unsafe {
            win32::CloseHandle(self.handle.as_ptr());
        }
    }
}

#[cfg(windows)]
#[allow(
    dead_code,
    reason = "Win32 ABI struct layout for SetInformationJobObject"
)]
mod win32 {
    use std::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::{self, NonNull};

    use super::ProtectionError;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        pub(super) fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub(super) fn assign_kill_on_close(child: &Child) -> Result<NonNull<c_void>, ProtectionError> {
        // SAFETY: Passing null security attributes and null name creates an
        // anonymous job object owned by this process.
        let job = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
        let job = NonNull::new(job).ok_or_else(|| ProtectionError {
            step: "create Windows job object",
            error: io::Error::last_os_error(),
        })?;

        // SAFETY: `JobObjectExtendedLimitInformation` is a C POD struct whose
        // zeroed representation is valid with only `limit_flags` populated.
        let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `job` is a valid job handle and `info` matches
        // `JobObjectExtendedLimitInformation` with its exact byte length.
        let configured = unsafe {
            SetInformationJobObject(
                job.as_ptr(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&raw const info).cast::<c_void>(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if configured == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: `job` is owned and not yet returned.
            unsafe { CloseHandle(job.as_ptr()) };
            return Err(ProtectionError {
                step: "configure Windows job object",
                error,
            });
        }

        // SAFETY: `job` is a valid job handle and `child.as_raw_handle()` is a
        // live process handle owned by `child`.
        let assigned = unsafe { AssignProcessToJobObject(job.as_ptr(), child.as_raw_handle()) };
        if assigned == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: `job` is owned and assignment failed.
            unsafe { CloseHandle(job.as_ptr()) };
            return Err(ProtectionError {
                step: "assign child to Windows job object",
                error,
            });
        }

        Ok(job)
    }
}

/// Exclusive advisory lock for one `ModelServer` log location on Unix.
///
/// While held, no other process can reap this owner's child. When a process
/// dies (including via `SIGKILL`), the kernel releases the lock so the next
/// owner can verify and reap any orphaned child recorded in `record_path`.
#[cfg(unix)]
pub(crate) struct OwnerLock {
    _lock_file: File,
    record_path: PathBuf,
}

#[cfg(not(unix))]
pub(crate) struct OwnerLock;

/// Removes the child's run record when dropped (after the child has been killed
/// and reaped).
#[cfg(unix)]
pub(crate) struct RunRecordGuard {
    path: PathBuf,
}

#[cfg(not(unix))]
pub(crate) struct RunRecordGuard;

#[cfg(unix)]
impl Drop for RunRecordGuard {
    fn drop(&mut self) {
        fs::remove_file(&self.path).ok();
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct RunRecord {
    pid: u32,
    parent_pid: u32,
    executable: String,
    port: u16,
    model: String,
    start_sec: u64,
    start_usec: u64,
}

#[cfg(unix)]
impl RunRecord {
    fn to_json(&self) -> Value {
        json!({
            "version": 1,
            "pid": self.pid,
            "parent_pid": self.parent_pid,
            "executable": self.executable,
            "port": self.port,
            "model": self.model,
            "start_sec": self.start_sec,
            "start_usec": self.start_usec,
        })
    }

    fn from_json(bytes: &[u8]) -> Option<RunRecord> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        if value["version"].as_u64() != Some(1) {
            return None;
        }
        Some(RunRecord {
            pid: u32::try_from(value["pid"].as_u64()?).ok()?,
            parent_pid: u32::try_from(value["parent_pid"].as_u64()?).ok()?,
            executable: value["executable"].as_str()?.to_owned(),
            port: u16::try_from(value["port"].as_u64()?).ok()?,
            model: value["model"].as_str()?.to_owned(),
            start_sec: value["start_sec"].as_u64()?,
            start_usec: value["start_usec"].as_u64()?,
        })
    }
}

#[cfg(unix)]
fn lock_and_record_paths(log_path: &Path) -> (PathBuf, PathBuf) {
    (
        log_path.with_extension("lock"),
        log_path.with_extension("pid.json"),
    )
}

#[cfg(unix)]
impl OwnerLock {
    /// Acquires the exclusive lock beside `log_path` and reaps any verified
    /// orphaned child left behind by a crashed previous owner.
    ///
    /// When `create_dir` is `false`, returns `Ok(None)` without touching the
    /// filesystem if `log_path`'s parent directory does not yet exist.
    pub(crate) fn acquire_and_reap(
        log_path: &Path,
        create_dir: bool,
    ) -> Result<Option<OwnerLock>, ProtectionError> {
        let Some(parent) = log_path.parent() else {
            return Err(ProtectionError {
                step: "resolve owner lock directory",
                error: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "log path has no parent directory",
                ),
            });
        };
        if !parent.is_dir() {
            if !create_dir {
                return Ok(None);
            }
            fs::create_dir_all(parent).map_err(|error| ProtectionError {
                step: "create owner lock directory",
                error,
            })?;
        }
        let (lock_path, record_path) = lock_and_record_paths(log_path);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| ProtectionError {
                step: "open owner lock",
                error,
            })?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(ProtectionError {
                    step: "lock owner lock",
                    error: io::Error::from(io::ErrorKind::WouldBlock),
                });
            }
            Err(TryLockError::Error(error)) => {
                return Err(ProtectionError {
                    step: "lock owner lock",
                    error,
                });
            }
        }
        reap_verified_orphan(&record_path);
        Ok(Some(OwnerLock {
            _lock_file: file,
            record_path,
        }))
    }

    /// Writes the newly spawned child's verified identity record beside the
    /// lock file. Dropping the returned guard removes the record.
    pub(crate) fn record_child(
        &self,
        child: &Child,
        executable: &Path,
        port: u16,
        model: &Path,
    ) -> Result<RunRecordGuard, ProtectionError> {
        let pid = child.id();
        let (start_sec, start_usec) = process_start_time(pid).ok_or_else(|| {
            let error = io::Error::last_os_error();
            let error = if error.raw_os_error() == Some(0) {
                io::Error::other("could not read process start time")
            } else {
                error
            };
            ProtectionError {
                step: "read child start time",
                error,
            }
        })?;
        let canonical_exe = process_executable_path(pid)
            .or_else(|| fs::canonicalize(executable).ok())
            .unwrap_or_else(|| executable.to_path_buf());
        let record = RunRecord {
            pid,
            parent_pid: std::process::id(),
            executable: canonical_exe.to_string_lossy().into_owned(),
            port,
            model: model.to_string_lossy().into_owned(),
            start_sec,
            start_usec,
        };
        let bytes = serde_json::to_vec(&record.to_json()).map_err(|error| ProtectionError {
            step: "serialize run record",
            error: io::Error::other(error),
        })?;
        let tmp = self.record_path.with_extension("tmp");
        fs::write(&tmp, bytes).map_err(|error| ProtectionError {
            step: "write run record",
            error,
        })?;
        if let Err(error) = fs::rename(&tmp, &self.record_path) {
            fs::remove_file(&tmp).ok();
            return Err(ProtectionError {
                step: "rename run record",
                error,
            });
        }
        Ok(RunRecordGuard {
            path: self.record_path.clone(),
        })
    }
}

#[cfg(not(unix))]
impl OwnerLock {
    pub(crate) fn acquire_and_reap(
        _log_path: &Path,
        _create_dir: bool,
    ) -> Result<Option<OwnerLock>, ProtectionError> {
        Ok(None)
    }

    pub(crate) fn record_child(
        &self,
        _child: &Child,
        _executable: &Path,
        _port: u16,
        _model: &Path,
    ) -> Result<RunRecordGuard, ProtectionError> {
        Ok(RunRecordGuard)
    }
}

#[cfg(unix)]
fn reap_verified_orphan(record_path: &Path) {
    let Ok(bytes) = fs::read(record_path) else {
        return;
    };
    if let Some(record) = RunRecord::from_json(&bytes)
        && is_verified_orphan(&record)
    {
        kill_and_wait_gone(record.pid);
    }
    fs::remove_file(record_path).ok();
}

#[cfg(unix)]
fn kill_and_wait_gone(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pid <= 1 {
        return;
    }
    // SAFETY: `pid > 1` has passed every ownership and identity check in
    // `is_verified_orphan`.
    if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
        return;
    }
    // Wait up to 500 ms (25 × 20 ms) for the kernel to tear the process down
    // so its port and GPU memory are free before a new server starts.
    for _ in 0..25 {
        // SAFETY: signal 0 only checks whether `pid` still exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn args_have_flag_value(args: &[String], flag: &str, expected: &str) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == flag && pair[1] == expected)
}

#[cfg(target_os = "macos")]
fn process_bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut info: libc::proc_bsdinfo =
        // SAFETY: `proc_bsdinfo` is a C POD struct filled entirely by `proc_pidinfo`.
        unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` points to `size` writable bytes matching `PROC_PIDTBSDINFO`.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast::<libc::c_void>(),
            size,
        )
    };
    (written == size).then_some(info)
}

#[cfg(target_os = "macos")]
fn process_start_time(pid: u32) -> Option<(u64, u64)> {
    let info = process_bsd_info(pid)?;
    Some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(target_os = "macos")]
fn process_executable_path(pid: u32) -> Option<PathBuf> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut buf = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for `buf.len()` bytes; `proc_pidpath` writes a
    // NUL-terminated path and returns its length (or <= 0 on error).
    let len = unsafe {
        libc::proc_pidpath(
            pid,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf.len() as u32,
        )
    };
    if len <= 0 {
        return None;
    }
    let len = usize::try_from(len).ok()?.min(buf.len());
    let path = String::from_utf8_lossy(&buf[..len]).into_owned();
    let path = PathBuf::from(path);
    Some(fs::canonicalize(&path).unwrap_or(path))
}

#[cfg(target_os = "macos")]
fn process_args(pid: u32) -> Option<Vec<String>> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: Querying buffer size for `KERN_PROCARGS2` with a null output pointer.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || size < 4
    {
        return None;
    }
    let mut buf = vec![0_u8; size.saturating_add(4096)];
    let mut len = buf.len();
    // SAFETY: `buf` has `len` writable bytes; `sysctl` writes at most `len` bytes
    // and updates `len` to the actual byte count.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || len < 4
    {
        return None;
    }
    buf.truncate(len);
    parse_macos_procargs2(&buf)
}

/// Parses macOS `KERN_PROCARGS2` buffer layout:
/// `[argc: i32][exec_path\0][\0 padding][argv[0]\0]...[argv[argc-1]\0][env...]`.
#[cfg(any(target_os = "macos", test))]
fn parse_macos_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    if buf.len() < 4 {
        return None;
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc <= 0 {
        return None;
    }
    let argc = usize::try_from(argc).ok()?;
    let mut pos = 4;
    // Skip `exec_path`.
    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    // Skip NUL padding between `exec_path` and `argv[0]`.
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        if pos >= buf.len() {
            return None;
        }
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        args.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
        if pos < buf.len() {
            pos += 1; // skip trailing NUL
        }
    }
    Some(args)
}

#[cfg(target_os = "macos")]
fn is_verified_orphan(record: &RunRecord) -> bool {
    if record.pid <= 1 || record.pid == std::process::id() {
        return false;
    }
    let Some(info) = process_bsd_info(record.pid) else {
        return false;
    };
    // On macOS, an orphaned process is always reparented to PID 1 (`launchd`).
    if info.pbi_ppid != 1 {
        return false;
    }
    // SAFETY: `geteuid` has no preconditions and never fails.
    let euid = unsafe { libc::geteuid() };
    if info.pbi_uid != euid {
        return false;
    }
    if (info.pbi_start_tvsec, info.pbi_start_tvusec) != (record.start_sec, record.start_usec) {
        return false;
    }
    let Some(exe) = process_executable_path(record.pid) else {
        return false;
    };
    let recorded_exe = Path::new(&record.executable);
    let expected_exe =
        fs::canonicalize(recorded_exe).unwrap_or_else(|_| recorded_exe.to_path_buf());
    if exe != expected_exe {
        return false;
    }
    let Some(args) = process_args(record.pid) else {
        return false;
    };
    args_have_flag_value(&args, "--port", &record.port.to_string())
        && args_have_flag_value(&args, "--model", &record.model)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_stat(stat: &str) -> Option<(u32, u64)> {
    // Field 2 (`comm`) is enclosed in parens and may contain spaces or `)`.
    let after_comm = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // After `comm`: index 0 = state (field 3), 1 = ppid (field 4), ..., 19 = starttime (field 22).
    let ppid: u32 = fields.get(1)?.parse().ok()?;
    let starttime: u64 = fields.get(19)?.parse().ok()?;
    Some((ppid, starttime))
}

#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<(u64, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, starttime) = parse_linux_stat(&stat)?;
    Some((starttime, 0))
}

#[cfg(target_os = "linux")]
fn process_euid(pid: u32) -> Option<libc::uid_t> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            // `Uid: real effective saved fs`
            let effective = rest.split_whitespace().nth(1)?;
            return effective.parse().ok();
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn process_executable_path(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "linux")]
fn process_args(pid: u32) -> Option<Vec<String>> {
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(
        cmdline
            .split(|&b| b == 0)
            .filter(|slice| !slice.is_empty())
            .map(|slice| String::from_utf8_lossy(slice).into_owned())
            .collect(),
    )
}

#[cfg(target_os = "linux")]
fn is_verified_orphan(record: &RunRecord) -> bool {
    if record.pid <= 1 || record.pid == std::process::id() {
        return false;
    }
    let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", record.pid)) else {
        return false;
    };
    let Some((ppid, starttime)) = parse_linux_stat(&stat) else {
        return false;
    };
    // Reparented away from the dead parent (PID 1 or a user subreaper).
    if ppid == record.parent_pid {
        return false;
    }
    if (starttime, 0) != (record.start_sec, record.start_usec) {
        return false;
    }
    // SAFETY: `geteuid` has no preconditions and never fails.
    let euid = unsafe { libc::geteuid() };
    if process_euid(record.pid) != Some(euid) {
        return false;
    }
    let Some(exe) = process_executable_path(record.pid) else {
        return false;
    };
    let recorded_exe = Path::new(&record.executable);
    let expected_exe =
        fs::canonicalize(recorded_exe).unwrap_or_else(|_| recorded_exe.to_path_buf());
    if exe != expected_exe {
        return false;
    }
    let Some(args) = process_args(record.pid) else {
        return false;
    };
    args_have_flag_value(&args, "--port", &record.port.to_string())
        && args_have_flag_value(&args, "--model", &record.model)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn process_start_time(_pid: u32) -> Option<(u64, u64)> {
    None
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn process_executable_path(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn is_verified_orphan(_record: &RunRecord) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_procargs2_layout() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&5_i32.to_ne_bytes());
        buf.extend_from_slice(b"/path/to/llama-server\0\0\0");
        buf.extend_from_slice(b"/path/to/llama-server\0--port\x0061234\0--model\0/tmp/m.gguf\0");
        buf.extend_from_slice(b"ENV=1\0");

        let args = parse_macos_procargs2(&buf).unwrap();
        assert_eq!(
            args,
            vec![
                "/path/to/llama-server",
                "--port",
                "61234",
                "--model",
                "/tmp/m.gguf",
            ]
        );
        #[cfg(unix)]
        {
            assert!(args_have_flag_value(&args, "--port", "61234"));
            assert!(args_have_flag_value(&args, "--model", "/tmp/m.gguf"));
            assert!(!args_have_flag_value(&args, "--port", "9999"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_record_round_trips_json() {
        let record = RunRecord {
            pid: 4242,
            parent_pid: 1001,
            executable: "/usr/local/bin/llama-server".into(),
            port: 55123,
            model: "/models/model.gguf".into(),
            start_sec: 1_767_360_000,
            start_usec: 123_456,
        };
        let bytes = serde_json::to_vec(&record.to_json()).unwrap();
        assert_eq!(RunRecord::from_json(&bytes), Some(record));
    }

    #[test]
    fn parses_linux_proc_stat_with_parens_in_comm() {
        // Fields: pid (comm) state ppid pgrp session tty_nr tpgid flags minflt
        // cminflt majflt cmajflt utime stime cutime cstime priority nice
        // num_threads itrealvalue starttime
        let line = "4242 (llama (server)) S 1 4242 4242 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 4 0 9876543 1024 0";
        assert_eq!(parse_linux_stat(line), Some((1, 9_876_543)));
    }

    /// RAII cleanup for the orphan-verification test: keeps a FIFO's write end
    /// open so `/bin/sh -c 'read _'` blocks inside the shell builtin (zero
    /// grandchildren, never `exec`-optimized by bash 5+), and kills any
    /// remaining test PIDs plus removes the temp folder even on panic.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    struct TestHarness {
        root: PathBuf,
        fifo: PathBuf,
        _fifo_keepalive: File,
        pids: Vec<u32>,
        children: Vec<Child>,
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    impl TestHarness {
        fn new(name: &str) -> TestHarness {
            let root =
                std::env::temp_dir().join(format!("attune-agents-{name}-{}", std::process::id()));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let fifo = root.join("hold.fifo");
            let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: `fifo_c` is a valid NUL-terminated path string.
            assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
            // Open O_RDWR so this fd keeps both ends open without blocking and
            // readers wait until killed or the harness drops.
            let keepalive = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .unwrap();
            TestHarness {
                root,
                fifo,
                _fifo_keepalive: keepalive,
                pids: Vec::new(),
                children: Vec::new(),
            }
        }

        fn spawn_orphaned_sh(&mut self, port: u16, model: &str) -> u32 {
            use std::process::{Command, Stdio};
            let output = Command::new("/bin/sh")
                .args([
                    "-c",
                    "/bin/sh -c 'read _' sh --port \"$1\" --model \"$2\" <\"$3\" >/dev/null 2>&1 & printf '%s %s\n' \"$$\" \"$!\"",
                    "spawner",
                    &port.to_string(),
                    model,
                    &self.fifo.to_string_lossy(),
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success(), "spawner failed");
            let text = String::from_utf8_lossy(&output.stdout);
            let mut parts = text.split_whitespace();
            let spawner_pid: u32 = parts.next().unwrap().parse().unwrap();
            let pid: u32 = parts.next().unwrap().parse().unwrap();
            self.pids.push(pid);
            // Wait briefly for the spawner to exit (reparenting) and for the
            // backgrounded `/bin/sh` to finish `exec` so its final argv is visible.
            let port_str = port.to_string();
            for _ in 0..50 {
                if is_reparented(pid, spawner_pid) && has_execed_args(pid, &port_str, model) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            pid
        }

        fn spawn_live_sh(&mut self, port: u16, model: &str) -> u32 {
            use std::process::{Command, Stdio};
            let stdin = File::open(&self.fifo).unwrap();
            let child = Command::new("/bin/sh")
                .args([
                    "-c",
                    "read _",
                    "sh",
                    "--port",
                    &port.to_string(),
                    "--model",
                    model,
                ])
                .stdin(Stdio::from(stdin))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            self.children.push(child);
            pid
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    impl Drop for TestHarness {
        fn drop(&mut self) {
            for child in &mut self.children {
                child.kill().ok();
                child.wait().ok();
            }
            for &pid in &self.pids {
                kill_and_wait_gone(pid);
            }
            fs::remove_dir_all(&self.root).ok();
        }
    }

    #[cfg(target_os = "macos")]
    fn is_reparented(pid: u32, _spawner_pid: u32) -> bool {
        process_bsd_info(pid).is_some_and(|info| info.pbi_ppid == 1)
    }

    #[cfg(target_os = "linux")]
    fn is_reparented(pid: u32, spawner_pid: u32) -> bool {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        parse_linux_stat(&stat).is_some_and(|(ppid, _)| ppid != spawner_pid)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn has_execed_args(pid: u32, port: &str, model: &str) -> bool {
        process_args(pid).is_some_and(|args| {
            args_have_flag_value(&args, "--port", port)
                && args_have_flag_value(&args, "--model", model)
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn pid_alive(pid: u32) -> bool {
        // SAFETY: signal 0 only probes whether `pid` exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn write_record(log_path: &Path, record: &RunRecord) {
        let (_, record_path) = lock_and_record_paths(log_path);
        fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        fs::write(&record_path, serde_json::to_vec(&record.to_json()).unwrap()).unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn reaps_verified_orphan_and_refuses_mismatched_or_live_processes() {
        let mut harness = TestHarness::new("orphan-verify");
        let log_path = harness.root.join("llama-server.log");

        // 1. Verified orphan: killed when next owner acquires the lock.
        let orphan_pid = harness.spawn_orphaned_sh(61_401, "/tmp/attune-orphan-model.gguf");
        let (start_sec, start_usec) = process_start_time(orphan_pid).unwrap();
        let sh_exe = process_executable_path(orphan_pid)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let valid_record = RunRecord {
            pid: orphan_pid,
            parent_pid: 999_999,
            executable: sh_exe.clone(),
            port: 61_401,
            model: "/tmp/attune-orphan-model.gguf".into(),
            start_sec,
            start_usec,
        };
        write_record(&log_path, &valid_record);
        let lock = OwnerLock::acquire_and_reap(&log_path, true)
            .unwrap()
            .unwrap();
        assert!(!pid_alive(orphan_pid), "verified orphan should be killed");
        drop(lock);

        // 2. Safety checks on a second orphan: wrong start time, wrong port,
        //    wrong model, and held lock MUST all leave the process alive.
        let survivor_pid = harness.spawn_orphaned_sh(61_402, "/tmp/attune-other-model.gguf");
        let (s_sec, s_usec) = process_start_time(survivor_pid).unwrap();
        let base = RunRecord {
            pid: survivor_pid,
            parent_pid: 999_999,
            executable: sh_exe.clone(),
            port: 61_402,
            model: "/tmp/attune-other-model.gguf".into(),
            start_sec: s_sec,
            start_usec: s_usec,
        };

        // 2a. Wrong start timestamp (PID reuse simulation).
        let mut wrong_start = RunRecord {
            start_sec: s_sec.wrapping_add(1),
            ..RunRecord {
                executable: base.executable.clone(),
                model: base.model.clone(),
                ..base
            }
        };
        write_record(&log_path, &wrong_start);
        drop(
            OwnerLock::acquire_and_reap(&log_path, true)
                .unwrap()
                .unwrap(),
        );
        assert!(pid_alive(survivor_pid), "wrong start time must not kill");

        // 2b. Wrong port (user's own llama-server on another port).
        wrong_start.start_sec = s_sec;
        wrong_start.port = 61_999;
        write_record(&log_path, &wrong_start);
        drop(
            OwnerLock::acquire_and_reap(&log_path, true)
                .unwrap()
                .unwrap(),
        );
        assert!(pid_alive(survivor_pid), "wrong port must not kill");

        // 2c. Wrong model path.
        wrong_start.port = 61_402;
        wrong_start.model = "/tmp/different-model.gguf".into();
        write_record(&log_path, &wrong_start);
        drop(
            OwnerLock::acquire_and_reap(&log_path, true)
                .unwrap()
                .unwrap(),
        );
        assert!(pid_alive(survivor_pid), "wrong model must not kill");

        // 2d. Held lock (second live Attune): must not acquire or kill.
        let held = OwnerLock::acquire_and_reap(&log_path, true)
            .unwrap()
            .unwrap();
        write_record(&log_path, &base);
        assert!(
            OwnerLock::acquire_and_reap(&log_path, true).is_err(),
            "second owner must not acquire a held lock"
        );
        assert!(
            pid_alive(survivor_pid),
            "held lock must protect the process"
        );
        drop(held);

        // 3. Non-orphan (live parent = this test process): must not kill.
        let live_pid = harness.spawn_live_sh(61_403, "/tmp/live-model.gguf");
        let (c_sec, c_usec) = process_start_time(live_pid).unwrap();
        write_record(
            &log_path,
            &RunRecord {
                pid: live_pid,
                parent_pid: std::process::id(),
                executable: sh_exe,
                port: 61_403,
                model: "/tmp/live-model.gguf".into(),
                start_sec: c_sec,
                start_usec: c_usec,
            },
        );
        drop(
            OwnerLock::acquire_and_reap(&log_path, true)
                .unwrap()
                .unwrap(),
        );
        assert!(
            matches!(harness.children[0].try_wait(), Ok(None)),
            "non-orphan with live parent must not be killed"
        );
    }
}
