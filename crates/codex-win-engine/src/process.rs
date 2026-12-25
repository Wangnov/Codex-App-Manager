//! Child-process helpers for the Windows engine.
//!
//! Every external probe (PowerShell, curl, portable launch checks) goes through
//! a shared deadline + optional stall timeout + cleanup path so hung AppX /
//! enterprise-policy machines cannot freeze the manager indefinitely.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Default wall-clock budget for a short PowerShell / curl-text probe.
///
/// Only real production callers are Windows-only PowerShell/AppX probes, but
/// this crate's own cross-platform test suite (`RunLimits::probe`) also
/// exercises the shared `run_capturing` runner with it, so it must stay
/// available under `cfg(test)` on every platform, not just `cfg(windows)`.
#[cfg(any(windows, test))]
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(45);
/// Longer budget for Add-AppxPackage / Remove-AppxPackage. Windows-only: every
/// caller lives behind `cfg(windows)` PowerShell/AppX code paths.
#[cfg(windows)]
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Upper bound for the one-shot UAC recovery used only when Windows Update owns
/// an active deployment of the exact package we already downloaded locally.
/// Windows-only: every caller lives behind `cfg(windows)` AppX recovery code.
#[cfg(windows)]
pub const APPX_RECOVERY_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Default no-progress budget for streaming package downloads.
pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Absolute upper bound for a package download (2 hours). Stall timeout is the
/// primary hang defense; this only stops an endlessly crawling transfer.
pub const DEFAULT_DOWNLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// Minimum survival window after spawning a portable binary for "launchable".
pub const PORTABLE_LIVENESS_WINDOW: Duration = Duration::from_secs(3);
/// Maximum time to wait for a regular portable launch to open its main window.
pub const PORTABLE_STARTUP_WINDOW_SECS: u64 = 120;
pub const PORTABLE_STARTUP_WINDOW: Duration = Duration::from_secs(PORTABLE_STARTUP_WINDOW_SECS);
/// The first launch of a freshly extracted build can take several minutes on
/// slower systems. Keep the same window and crash checks during this longer
/// post-install budget so a slow cold start does not undo a valid install.
pub const PORTABLE_INSTALL_STARTUP_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Continuous survival required after MSIX shell activation — aligned with the
/// portable liveness window so both routes reject the same class of crash-loops.
/// MSIX shell activation only runs on Windows, but a cross-platform test
/// (`msix_liveness_window_matches_portable`) pins this invariant on every
/// platform, so it must also stay available under `cfg(test)`.
#[cfg(any(windows, test))]
pub const MSIX_LIVENESS_WINDOW_SECS: u64 = PORTABLE_LIVENESS_WINDOW.as_secs();
/// Outer budget to wait for a cold-started MSIX process to *appear* after
/// `Start-Process shell:AppsFolder\…`. Cold machines / AppX service warm-up can
/// take well over 10s; too short a window causes false portable fallbacks.
#[cfg(any(windows, test))]
pub const MSIX_ACTIVATION_WINDOW_SECS: u64 = 30;

/// Poll interval while waiting on a child.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy)]
pub struct RunLimits {
    /// Hard wall-clock deadline from spawn.
    pub total: Duration,
    /// Optional: kill when a progress signal has not advanced for this long.
    pub stall: Option<Duration>,
}

impl RunLimits {
    pub fn total(total: Duration) -> Self {
        Self { total, stall: None }
    }

    pub fn with_stall(total: Duration, stall: Duration) -> Self {
        Self {
            total,
            stall: Some(stall),
        }
    }

    #[cfg(any(windows, test))]
    pub fn probe() -> Self {
        Self::total(DEFAULT_PROBE_TIMEOUT)
    }

    #[cfg(windows)]
    pub fn install() -> Self {
        Self::total(INSTALL_TIMEOUT)
    }

    #[cfg(windows)]
    pub fn appx_recovery() -> Self {
        Self::total(APPX_RECOVERY_TIMEOUT)
    }

    pub fn download() -> Self {
        Self::with_stall(DEFAULT_DOWNLOAD_TOTAL_TIMEOUT, DEFAULT_STALL_TIMEOUT)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutKind {
    Total,
    Stall,
}

#[derive(Debug)]
pub enum RunError {
    Spawn(String),
    Timeout {
        kind: TimeoutKind,
        /// Best-effort stderr collected before kill (often empty).
        #[allow(dead_code)]
        partial_stderr: String,
    },
    Cancelled,
    OutputTooLarge {
        stream: &'static str,
        limit: usize,
    },
    Wait(String),
}

impl RunError {
    #[allow(dead_code)] // used by unit tests and available to callers
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout { .. })
    }

    #[allow(dead_code)] // used by unit tests and available to callers
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    pub fn message(&self) -> String {
        match self {
            Self::Spawn(msg) => format!("spawn failed: {msg}"),
            Self::Timeout { kind, .. } => match kind {
                TimeoutKind::Total => "process exceeded total deadline".to_string(),
                TimeoutKind::Stall => "process made no progress within stall timeout".to_string(),
            },
            Self::Cancelled => "process cancelled".to_string(),
            Self::OutputTooLarge { stream, limit } => {
                format!("process {stream} exceeded capture limit of {limit} bytes")
            }
            Self::Wait(msg) => format!("wait failed: {msg}"),
        }
    }
}

pub(crate) fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let mut command = Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        Command::new(program)
    }
}

pub(crate) fn curl_exe() -> PathBuf {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .map(|root| root.join("System32").join("curl.exe"))
        .filter(|path| path.exists())
        .unwrap_or_else(|| PathBuf::from("curl"))
}

/// Terminate a child and, on Windows, its process tree (PowerShell nests work).
pub(crate) fn terminate_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let pid = child.id();
        use std::os::windows::process::CommandExt;
        // Best-effort: kill may race with natural exit. `/T` covers grandchildren
        // that PowerShell or curl may have spawned under the same tree.
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn cancelled(flag: Option<&AtomicBool>) -> bool {
    flag.map(|f| f.load(Ordering::SeqCst)).unwrap_or(false)
}

/// Run `command` to completion with a total deadline (and optional cancel flag).
/// Captures stdout/stderr. Does not interpret exit codes — callers do.
pub fn run_capturing(
    command: Command,
    limits: RunLimits,
    cancel: Option<&AtomicBool>,
) -> Result<Output, RunError> {
    capture(command, limits, cancel, None, None)
}

/// Like [`run_capturing`], but tracks a progress signal for stall detection.
/// `progress` is polled each loop; `on_progress` is notified when the value grows.
pub fn run_with_progress(
    command: Command,
    limits: RunLimits,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn() -> u64,
    on_progress: &dyn Fn(u64),
) -> Result<Output, RunError> {
    capture(command, limits, cancel, Some(progress), Some(on_progress))
}

// Poll both pipes without blocking, including after the direct child exits:
// descendants may still hold a write handle. Do not spawn blocking reader
// threads that outlive a timeout/cancellation or join them beyond the deadline.
#[cfg(windows)]
pub(crate) trait CapturePipe: Read + std::os::windows::io::AsRawHandle {}
#[cfg(windows)]
impl<T: Read + std::os::windows::io::AsRawHandle> CapturePipe for T {}
#[cfg(unix)]
pub(crate) trait CapturePipe: Read + std::os::fd::AsRawFd {}
#[cfg(unix)]
impl<T: Read + std::os::fd::AsRawFd> CapturePipe for T {}

pub(crate) fn prepare_pipe(pipe: &impl CapturePipe) -> io::Result<()> {
    #[cfg(unix)]
    {
        let fd = pipe.as_raw_fd();
        // The read descriptor belongs exclusively to this capture operation.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(windows)]
    let _ = pipe; // PeekNamedPipe makes each subsequent read nonblocking.
    Ok(())
}

pub(crate) fn read_available(pipe: &mut impl CapturePipe, buffer: &mut [u8]) -> io::Result<usize> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::ERROR_BROKEN_PIPE, System::Pipes::PeekNamedPipe};
        let mut available = 0;
        // The pipe handle remains owned by the caller; this does not consume bytes.
        let ok = unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                Ok(0)
            } else {
                Err(error)
            };
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let count = buffer.len().min(available as usize);
        pipe.read(&mut buffer[..count])
    }
    #[cfg(unix)]
    pipe.read(buffer)
}

fn drain_pipe(
    pipe: &mut impl CapturePipe,
    bytes: &mut Vec<u8>,
    closed: &mut bool,
    stream: &'static str,
    limit: usize,
) -> Result<(), RunError> {
    if *closed {
        return Ok(());
    }
    let mut buffer = [0; 16 * 1024];
    // Fairness: even an endless stdout writer cannot starve stderr or cancel.
    for _ in 0..16 {
        match read_available(pipe, &mut buffer) {
            Ok(0) => {
                *closed = true;
                break;
            }
            Ok(count) => {
                if bytes.len().saturating_add(count) > limit {
                    return Err(RunError::OutputTooLarge { stream, limit });
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(RunError::Wait(format!("read {stream}: {error}"))),
        }
    }
    Ok(())
}

fn capture(
    mut command: Command,
    limits: RunLimits,
    cancel: Option<&AtomicBool>,
    progress: Option<&dyn Fn() -> u64>,
    on_progress: Option<&dyn Fn(u64)>,
) -> Result<Output, RunError> {
    let started = Instant::now();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| RunError::Spawn(e.to_string()))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let (mut out_closed, mut err_closed) = (false, false);
    let result = (|| {
        prepare_pipe(&stdout)
            .and_then(|()| prepare_pipe(&stderr))
            .map_err(|e| RunError::Wait(e.to_string()))?;
        let mut last_progress = progress.map(|p| p()).unwrap_or(0);
        let mut last_progress_at = Instant::now();
        if let (Some(p), Some(cb)) = (progress, on_progress) {
            cb(p());
        }

        loop {
            if cancelled(cancel) {
                return Err(RunError::Cancelled);
            }

            let previous_bytes = out.len() + err.len();
            drain_pipe(
                &mut stdout,
                &mut out,
                &mut out_closed,
                "stdout",
                crate::limits::MAX_TEXT_BYTES as usize,
            )?;
            drain_pipe(
                &mut stderr,
                &mut err,
                &mut err_closed,
                "stderr",
                1024 * 1024,
            )?;

            match child.try_wait() {
                Ok(Some(status)) if out_closed && err_closed => return Ok(status),
                Ok(_) => {
                    if started.elapsed() >= limits.total {
                        return Err(RunError::Timeout {
                            kind: TimeoutKind::Total,
                            partial_stderr: String::from_utf8_lossy(&err).into_owned(),
                        });
                    }
                    if let Some(p) = progress {
                        let current = p();
                        if current > last_progress {
                            last_progress = current;
                            last_progress_at = Instant::now();
                            if let Some(cb) = on_progress {
                                cb(current);
                            }
                        } else if let Some(stall) = limits.stall {
                            if last_progress_at.elapsed() >= stall {
                                return Err(RunError::Timeout {
                                    kind: TimeoutKind::Stall,
                                    partial_stderr: String::from_utf8_lossy(&err).into_owned(),
                                });
                            }
                        }
                    }
                    if out.len() + err.len() == previous_bytes {
                        thread::sleep(POLL_INTERVAL);
                    }
                }
                Err(err) => {
                    return Err(RunError::Wait(err.to_string()));
                }
            }
        }
    })();
    match result {
        Ok(status) => Ok(Output {
            status,
            stdout: out,
            stderr: err,
        }),
        Err(error) => {
            // Avoid acting on a recycled PID after a child has already exited.
            if !matches!(child.try_wait(), Ok(Some(_))) {
                terminate_tree(&mut child);
            }
            Err(error)
        }
    }
}

/// Outcome of a liveness probe on a freshly spawned process.
#[derive(Debug)]
pub enum LivenessResult {
    /// Initial spawned process stayed running through the survival window.
    /// Caller owns the child handle (keep it for relaunch, or drop/kill when
    /// only verifying).
    Survived { child: Child },
    /// Initial spawned process exited with code 0 after handing off to an
    /// in-root replacement GUI process tree whose main window opened and
    /// settled cleanly.
    SurvivedReplacement,
    /// Exited before the window elapsed without a surviving replacement.
    ExitedEarly { code: Option<i32> },
}

const REPLACEMENT_HANDOFF_GRACE: Duration = Duration::from_millis(500);
const MAX_REPLACEMENT_GAPS: u32 = 3;

/// Spawn `command` and require it to stay alive for `window`.
///
/// Used by portable post-install health checks: spawn success alone does not
/// mean the binary is launchable — an immediate crash must fail the install.
#[cfg(test)]
pub fn spawn_and_require_liveness(
    command: Command,
    window: Duration,
) -> Result<LivenessResult, RunError> {
    spawn_and_check_startup(command, window, PORTABLE_STARTUP_WINDOW, false)
}

fn startup_timeout_message(startup_window: Duration) -> String {
    format!(
        "Codex did not open its main window within {} seconds",
        startup_window.as_secs()
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn spawn_and_check_startup(
    command: Command,
    liveness_window: Duration,
    startup_window: Duration,
    require_window: bool,
) -> Result<LivenessResult, RunError> {
    spawn_and_check_startup_for_root(
        command,
        None,
        liveness_window,
        startup_window,
        require_window,
    )
}

type RootWindowProbe<'a> =
    &'a mut dyn FnMut() -> Result<(bool, crate::startup_window::StartupWindow), String>;
type RootCleanup<'a> = &'a mut dyn FnMut();

pub(crate) fn spawn_and_check_startup_for_root(
    command: Command,
    root: Option<&std::path::Path>,
    liveness_window: Duration,
    startup_window: Duration,
    require_window: bool,
) -> Result<LivenessResult, RunError> {
    spawn_and_observe_startup_for_root(
        command,
        root,
        liveness_window,
        startup_window,
        require_window,
        |_| {},
    )
}

/// Notify the owner of the initial child before the normal health checks
/// settle. A replacement process must never inherit this association.
pub(crate) fn spawn_and_observe_startup_for_root(
    command: Command,
    root: Option<&std::path::Path>,
    liveness_window: Duration,
    startup_window: Duration,
    require_window: bool,
    spawned: impl FnOnce(&Child),
) -> Result<LivenessResult, RunError> {
    let mut root_probe;
    let mut root_cleanup;
    let (inspect_root, cleanup_root): (Option<RootWindowProbe<'_>>, Option<RootCleanup<'_>>) =
        if let Some(root_path) = root {
            root_probe = move || {
                crate::windows_process::gui_startup_window_for_root(root_path)
                    .map_err(|err| err.to_string())
            };
            root_cleanup = move || {
                let _ = crate::windows_process::close_startup_gui_for_root(root_path);
            };
            (Some(&mut root_probe), Some(&mut root_cleanup))
        } else {
            (None, None)
        };
    let child = spawn_quiet(command)?;
    spawned(&child);
    check_startup_with_root(
        child,
        liveness_window,
        startup_window,
        require_window,
        crate::startup_window::inspect,
        inspect_root,
        cleanup_root,
    )
}

#[cfg(test)]
fn spawn_and_check_startup_with(
    command: Command,
    liveness_window: Duration,
    startup_window: Duration,
    require_window: bool,
    inspect: impl FnMut(u32) -> crate::startup_window::StartupWindow,
) -> Result<LivenessResult, RunError> {
    spawn_and_check_startup_with_root(
        command,
        liveness_window,
        startup_window,
        require_window,
        inspect,
        None,
        None,
    )
}

fn spawn_quiet(mut command: Command) -> Result<Child, RunError> {
    // A chatty broken payload cannot fill pipes or pollute test output.
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| RunError::Spawn(e.to_string()))
}

#[cfg(test)]
fn spawn_and_check_startup_with_root(
    command: Command,
    liveness_window: Duration,
    startup_window: Duration,
    require_window: bool,
    inspect: impl FnMut(u32) -> crate::startup_window::StartupWindow,
    inspect_root: Option<RootWindowProbe<'_>>,
    cleanup_root: Option<RootCleanup<'_>>,
) -> Result<LivenessResult, RunError> {
    check_startup_with_root(
        spawn_quiet(command)?,
        liveness_window,
        startup_window,
        require_window,
        inspect,
        inspect_root,
        cleanup_root,
    )
}

fn check_startup_with_root(
    mut child: Child,
    liveness_window: Duration,
    startup_window: Duration,
    require_window: bool,
    mut inspect: impl FnMut(u32) -> crate::startup_window::StartupWindow,
    mut inspect_root: Option<RootWindowProbe<'_>>,
    mut cleanup_root: Option<RootCleanup<'_>>,
) -> Result<LivenessResult, RunError> {
    let started = Instant::now();
    let deadline = started + liveness_window;
    let startup_deadline = started + startup_window;
    let mut progress = crate::startup_window::StartupProgress::default();
    let mut exited_code: Option<Option<i32>> = None;
    let mut saw_replacement = false;
    let mut saw_replacement_window = false;
    let mut missing_since: Option<Instant> = None;
    let mut replacement_gaps = 0u32;

    loop {
        if exited_code.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code();
                    // Only a clean exit=0 can be a legitimate Electron self-relaunch
                    // handoff; crashes or unscoped callers fail fast immediately.
                    if code != Some(0) || inspect_root.is_none() {
                        return Ok(LivenessResult::ExitedEarly { code });
                    }
                    exited_code = Some(code);
                }
                Ok(None) => {}
                Err(err) => {
                    terminate_tree(&mut child);
                    if let Some(clean) = cleanup_root.as_deref_mut() {
                        clean();
                    }
                    return Err(RunError::Wait(err.to_string()));
                }
            }
        }

        if let Some(code) = exited_code {
            let root_probe = inspect_root
                .as_deref_mut()
                .expect("exited_code only set when inspect_root is Some");
            let (gui_running, root_state) = match root_probe() {
                Ok(state) => state,
                Err(probe_err) => {
                    if let Some(clean) = cleanup_root.as_deref_mut() {
                        clean();
                    }
                    return Err(RunError::Wait(probe_err));
                }
            };
            let ready = match progress.observe(started.elapsed(), &root_state, liveness_window) {
                Ok(ready) => ready,
                Err(failure) => {
                    if let Some(clean) = cleanup_root.as_deref_mut() {
                        clean();
                    }
                    return Err(RunError::Wait(failure));
                }
            };
            if gui_running {
                if !saw_replacement {
                    saw_replacement = true;
                    log::info!(
                        "initial portable Codex process exited with code 0 while in-root replacement GUI process is active; continuing startup check"
                    );
                }
                saw_replacement_window |= root_state.ready;
                missing_since = None;
                // Once the initial child exited 0, require a real visible main
                // window to settle even when `require_window` was false so a
                // lingering headless helper can never pass as a healthy GUI.
                if ready {
                    return Ok(LivenessResult::SurvivedReplacement);
                }
                if Instant::now() >= startup_deadline {
                    if let Some(clean) = cleanup_root.as_deref_mut() {
                        clean();
                    }
                    return Err(RunError::Wait(startup_timeout_message(startup_window)));
                }
            } else {
                progress = crate::startup_window::StartupProgress::default();
                let since = *missing_since.get_or_insert_with(|| {
                    replacement_gaps += 1;
                    Instant::now()
                });
                if replacement_gaps > MAX_REPLACEMENT_GAPS
                    || since.elapsed() >= REPLACEMENT_HANDOFF_GRACE
                    || Instant::now() >= startup_deadline
                {
                    if saw_replacement_window {
                        if let Some(clean) = cleanup_root.as_deref_mut() {
                            clean();
                        }
                        return Err(RunError::Wait(
                            "Codex closed its main window and exited during startup".to_string(),
                        ));
                    }
                    return Ok(LivenessResult::ExitedEarly { code });
                }
            }
            thread::sleep(POLL_INTERVAL);
            continue;
        }

        let mut state = inspect(child.id());
        if let Some(root_probe) = inspect_root.as_deref_mut() {
            if let Ok((_, root_state)) = root_probe() {
                state.ready |= root_state.ready;
                if state.failure.is_none() {
                    state.failure = root_state.failure;
                }
            }
        }
        let ready = match progress.observe(started.elapsed(), &state, liveness_window) {
            Ok(ready) => ready,
            Err(failure) => {
                terminate_tree(&mut child);
                if let Some(clean) = cleanup_root.as_deref_mut() {
                    clean();
                }
                return Err(RunError::Wait(failure));
            }
        };
        if (require_window && ready) || (!require_window && Instant::now() >= deadline) {
            return Ok(LivenessResult::Survived { child });
        }
        if require_window && Instant::now() >= startup_deadline {
            terminate_tree(&mut child);
            if let Some(clean) = cleanup_root.as_deref_mut() {
                clean();
            }
            return Err(RunError::Wait(startup_timeout_message(startup_window)));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output_fixture(mode: &str) -> Command {
        let mut command = hidden_command(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "process::tests::capture_output_fixture",
            "--ignored",
            "--nocapture",
        ]);
        command.env("CODEX_CAPTURE_FIXTURE", mode);
        command
    }

    #[test]
    #[ignore = "subprocess fixture, invoked by capture tests"]
    #[allow(clippy::zombie_processes)] // Fixture deliberately exits before its short-lived child.
    fn capture_output_fixture() {
        use std::io::Write;
        match std::env::var("CODEX_CAPTURE_FIXTURE").unwrap().as_str() {
            "large" => {
                // The test harness can write the fixture name to stdout too.
                std::io::stdout()
                    .write_all(&vec![b'X'; 5 * 1024 * 1024])
                    .unwrap();
                std::io::stderr()
                    .write_all(&vec![b'y'; 512 * 1024])
                    .unwrap();
                std::process::exit(7);
            }
            "overflow" => std::io::stdout()
                .write_all(&vec![b'x'; 9 * 1024 * 1024])
                .unwrap(),
            "hang" => {
                std::io::stderr()
                    .write_all(b"diagnostic before timeout\n")
                    .unwrap();
                std::thread::sleep(Duration::from_secs(60));
            }
            "inherit" => {
                output_fixture("hold-pipes").spawn().unwrap();
            }
            "hold-pipes" => std::thread::sleep(Duration::from_secs(2)),
            _ => panic!("unknown fixture"),
        }
        std::process::exit(0);
    }

    #[test]
    fn captures_large_stdout_and_stderr_without_blocking_for_both_runners() {
        for progress in [false, true] {
            let command = output_fixture("large");
            let limits = RunLimits::total(Duration::from_secs(15));
            let output = if progress {
                run_with_progress(command, limits, None, &|| 0, &|_| {})
            } else {
                run_capturing(command, limits, None)
            }
            .unwrap();
            assert_eq!(output.status.code(), Some(7));
            assert_eq!(
                output.stdout.iter().filter(|&&b| b == b'X').count(),
                5 * 1024 * 1024
            );
            assert_eq!(output.stderr, vec![b'y'; 512 * 1024]);
        }
    }

    #[test]
    fn rejects_output_over_limit_instead_of_returning_truncated_data() {
        let error =
            run_capturing(output_fixture("overflow"), RunLimits::probe(), None).unwrap_err();
        assert!(matches!(
            error,
            RunError::OutputTooLarge {
                stream: "stdout",
                ..
            }
        ));
    }

    #[test]
    fn timeout_keeps_stderr_and_does_not_wait_for_inherited_pipes() {
        let error = run_capturing(
            output_fixture("hang"),
            RunLimits::total(Duration::from_secs(1)),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(error, RunError::Timeout { partial_stderr, .. } if partial_stderr.contains("diagnostic before timeout"))
        );
        let started = Instant::now();
        let error = run_capturing(
            output_fixture("inherit"),
            RunLimits::total(Duration::from_millis(600)),
            None,
        )
        .unwrap_err();
        assert!(error.is_timeout());
        assert!(started.elapsed() < Duration::from_millis(1800));
    }
    use std::sync::Arc;

    fn sleep_command(secs: u64) -> Command {
        #[cfg(windows)]
        {
            let mut cmd = hidden_command("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Start-Sleep -Seconds {secs}"),
            ]);
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sleep");
            cmd.arg(secs.to_string());
            cmd
        }
    }

    fn immediate_exit_command(code: i32) -> Command {
        #[cfg(windows)]
        {
            let mut cmd = hidden_command("cmd.exe");
            cmd.args(["/C", &format!("exit {code}")]);
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &format!("exit {code}")]);
            cmd
        }
    }

    fn slow_echo_command(delay_secs: u64, message: &str) -> Command {
        #[cfg(windows)]
        {
            let mut cmd = hidden_command("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Start-Sleep -Seconds {delay_secs}; Write-Output '{message}'"),
            ]);
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                &format!("sleep {delay_secs}; printf '%s' '{message}'"),
            ]);
            cmd
        }
    }

    #[test]
    fn total_timeout_kills_hung_child() {
        let err = run_capturing(
            sleep_command(60),
            RunLimits::total(Duration::from_millis(400)),
            None,
        )
        .expect_err("hung child must time out");
        match err {
            RunError::Timeout {
                kind: TimeoutKind::Total,
                ..
            } => {}
            other => panic!("expected total timeout, got {other:?}"),
        }
    }

    #[test]
    fn slow_child_within_deadline_succeeds() {
        let output = run_capturing(
            slow_echo_command(1, "alive"),
            RunLimits::total(Duration::from_secs(15)),
            None,
        )
        .expect("slow child within deadline");
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("alive"), "stdout={stdout}");
    }

    #[test]
    fn stall_timeout_when_progress_frozen() {
        let err = run_with_progress(
            sleep_command(60),
            RunLimits::with_stall(Duration::from_secs(30), Duration::from_millis(300)),
            None,
            &|| 0u64,
            &|_| {},
        )
        .expect_err("frozen progress must stall-timeout");
        match err {
            RunError::Timeout {
                kind: TimeoutKind::Stall,
                ..
            } => {}
            other => panic!("expected stall timeout, got {other:?}"),
        }
    }

    #[test]
    fn progress_growth_resets_stall_clock() {
        // A short sleep finishes well under total; monotonically growing progress
        // keeps the stall clock from firing.
        let counter = std::sync::atomic::AtomicU64::new(0);
        let output = run_with_progress(
            sleep_command(1),
            RunLimits::with_stall(Duration::from_secs(15), Duration::from_millis(400)),
            None,
            &|| counter.fetch_add(1, Ordering::SeqCst),
            &|_| {},
        )
        .expect("progressing child should finish");
        assert!(output.status.success());
    }

    #[test]
    fn cancellation_kills_child() {
        let flag = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&flag);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::SeqCst);
        });
        let err = run_capturing(
            sleep_command(60),
            RunLimits::total(Duration::from_secs(30)),
            Some(&flag),
        )
        .expect_err("cancel must abort child");
        assert!(err.is_cancelled(), "got {err:?}");
        assert!(!err.is_timeout());
        handle.join().unwrap();
    }

    #[test]
    fn timeout_error_reports_kind_helpers() {
        let err = run_capturing(
            sleep_command(60),
            RunLimits::total(Duration::from_millis(200)),
            None,
        )
        .expect_err("must timeout");
        assert!(err.is_timeout());
        assert!(!err.is_cancelled());
        assert!(err.message().contains("deadline"));
    }

    #[test]
    fn immediate_exit_liveness_detected() {
        let result = spawn_and_require_liveness(immediate_exit_command(7), Duration::from_secs(2))
            .expect("spawn");
        match result {
            LivenessResult::ExitedEarly { code } => {
                assert_eq!(code, Some(7));
            }
            LivenessResult::Survived { mut child } => {
                let _ = child.kill();
                panic!("immediate-exit binary must not be reported as survived");
            }
            LivenessResult::SurvivedReplacement => {
                panic!("immediate-exit binary must not be reported as survived replacement");
            }
        }
    }

    #[test]
    fn surviving_child_reported_alive() {
        let result = spawn_and_require_liveness(sleep_command(30), Duration::from_millis(400))
            .expect("spawn");
        match result {
            LivenessResult::Survived { mut child } => {
                terminate_tree(&mut child);
            }
            LivenessResult::SurvivedReplacement => {
                panic!("sleep should survive on initial child without replacement");
            }
            LivenessResult::ExitedEarly { code } => {
                panic!("sleep should still be running, exit={code:?}");
            }
        }
    }

    #[test]
    fn portable_startup_window_budget_is_two_minutes() {
        assert_eq!(PORTABLE_STARTUP_WINDOW_SECS, 120);
        assert_eq!(PORTABLE_STARTUP_WINDOW, Duration::from_secs(120));
        assert_eq!(MSIX_ACTIVATION_WINDOW_SECS, 30);
        assert_eq!(
            startup_timeout_message(PORTABLE_STARTUP_WINDOW),
            "Codex did not open its main window within 120 seconds"
        );
    }

    #[test]
    fn post_install_startup_budget_is_bounded_and_reported() {
        assert_eq!(PORTABLE_INSTALL_STARTUP_WINDOW, Duration::from_secs(900));
        assert_eq!(
            startup_timeout_message(PORTABLE_INSTALL_STARTUP_WINDOW),
            "Codex did not open its main window within 900 seconds"
        );
    }

    #[test]
    fn immediate_exit_fails_fast_even_with_post_install_startup_window() {
        let started = Instant::now();
        let result = spawn_and_check_startup_with(
            immediate_exit_command(7),
            PORTABLE_LIVENESS_WINDOW,
            PORTABLE_INSTALL_STARTUP_WINDOW,
            true,
            |_| crate::startup_window::StartupWindow {
                ready: false,
                failure: None,
            },
        )
        .expect("spawn");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "early exit should not wait for startup window"
        );
        match result {
            LivenessResult::ExitedEarly { code } => assert_eq!(code, Some(7)),
            LivenessResult::Survived { mut child } => {
                terminate_tree(&mut child);
                panic!("immediate-exit binary must not be reported as survived");
            }
            LivenessResult::SurvivedReplacement => {
                panic!("immediate-exit binary must not be reported as replacement survived");
            }
        }
    }

    #[test]
    fn startup_window_timeout_formats_configured_seconds() {
        let err = spawn_and_check_startup_with(
            sleep_command(30),
            Duration::from_millis(100),
            Duration::from_secs(1),
            true,
            |_| crate::startup_window::StartupWindow {
                ready: false,
                failure: None,
            },
        )
        .expect_err("sleeping child with no main window must time out");
        assert_eq!(
            err.message(),
            "wait failed: Codex did not open its main window within 1 seconds"
        );
    }

    #[test]
    fn slow_window_appearance_still_requires_full_liveness_settling() {
        let mut polls = 0u32;
        let started = Instant::now();
        let result = spawn_and_check_startup_with(
            sleep_command(30),
            Duration::from_millis(250),
            Duration::from_secs(5),
            true,
            |_| {
                polls += 1;
                crate::startup_window::StartupWindow {
                    ready: polls >= 3,
                    failure: None,
                }
            },
        )
        .expect("window appearing before startup deadline should survive");
        match result {
            LivenessResult::Survived { mut child } => {
                terminate_tree(&mut child);
                assert!(
                    started.elapsed() >= Duration::from_millis(250),
                    "must settle for full liveness window after ready"
                );
            }
            LivenessResult::SurvivedReplacement => {
                panic!("direct sleeping child should survive as child, not replacement");
            }
            LivenessResult::ExitedEarly { code } => {
                panic!("sleep should still be running, exit={code:?}");
            }
        }
    }

    #[test]
    fn exit_zero_follows_in_root_replacement_until_window_settles() {
        let mut root_polls = 0u32;
        let mut cleaned = false;
        let started = Instant::now();
        let mut probe = || {
            root_polls += 1;
            Ok((
                true,
                crate::startup_window::StartupWindow {
                    ready: root_polls >= 2,
                    failure: None,
                },
            ))
        };
        let mut clean = || cleaned = true;
        let result = spawn_and_check_startup_with_root(
            immediate_exit_command(0),
            Duration::from_millis(200),
            Duration::from_secs(5),
            true,
            |_| crate::startup_window::StartupWindow::default(),
            Some(&mut probe),
            Some(&mut clean),
        )
        .expect("in-root replacement process opening a ready window must survive");
        assert!(matches!(result, LivenessResult::SurvivedReplacement));
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert!(
            !cleaned,
            "healthy replacement must not trigger failure cleanup"
        );
    }

    #[test]
    fn exit_zero_without_replacement_fails_fast_after_handoff_grace() {
        let started = Instant::now();
        let mut probe = || Ok((false, crate::startup_window::StartupWindow::default()));
        let result = spawn_and_check_startup_with_root(
            immediate_exit_command(0),
            PORTABLE_LIVENESS_WINDOW,
            PORTABLE_STARTUP_WINDOW,
            true,
            |_| crate::startup_window::StartupWindow::default(),
            Some(&mut probe),
            None,
        )
        .expect("spawn");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "exit=0 without replacement must fail fast after short handoff grace"
        );
        assert!(matches!(
            result,
            LivenessResult::ExitedEarly { code: Some(0) }
        ));
    }

    #[test]
    fn exit_zero_replacement_startup_dialog_cleans_up_root_and_errors() {
        let mut cleaned = false;
        let mut probe = || {
            Ok((
                true,
                crate::startup_window::StartupWindow {
                    ready: false,
                    failure: Some("ChatGPT failed to start".into()),
                },
            ))
        };
        let mut clean = || cleaned = true;
        let err = spawn_and_check_startup_with_root(
            immediate_exit_command(0),
            Duration::from_millis(200),
            Duration::from_secs(5),
            true,
            |_| crate::startup_window::StartupWindow::default(),
            Some(&mut probe),
            Some(&mut clean),
        )
        .expect_err("replacement startup dialog must fail");
        assert!(
            cleaned,
            "replacement error dialog must clean up root processes"
        );
        assert!(err
            .message()
            .contains("Codex startup dialog: ChatGPT failed to start"));
    }

    #[test]
    fn exit_zero_replacement_requires_real_window_even_when_require_window_is_false() {
        let mut cleaned = false;
        let mut probe = || Ok((true, crate::startup_window::StartupWindow::default()));
        let mut clean = || cleaned = true;
        let err = spawn_and_check_startup_with_root(
            immediate_exit_command(0),
            Duration::from_millis(100),
            Duration::from_millis(400),
            false,
            |_| crate::startup_window::StartupWindow::default(),
            Some(&mut probe),
            Some(&mut clean),
        )
        .expect_err("headless replacement without window must time out");
        assert!(cleaned);
        assert!(err.message().contains("did not open its main window"));
    }

    #[test]
    fn nonzero_exit_never_waits_for_replacement() {
        let started = Instant::now();
        let mut probe = || {
            Ok((
                true,
                crate::startup_window::StartupWindow {
                    ready: true,
                    failure: None,
                },
            ))
        };
        let result = spawn_and_check_startup_with_root(
            immediate_exit_command(5),
            Duration::from_secs(2),
            Duration::from_secs(5),
            true,
            |_| crate::startup_window::StartupWindow::default(),
            Some(&mut probe),
            None,
        )
        .expect("spawn");
        assert!(matches!(
            result,
            LivenessResult::ExitedEarly { code: Some(5) }
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "non-zero crash exit must fail fast without waiting for replacement"
        );
    }

    #[test]
    fn replacement_crash_after_showing_window_errors_instead_of_exited_early_zero() {
        let mut polls = 0u32;
        let mut cleaned = false;
        let mut probe = || {
            polls += 1;
            if polls <= 2 {
                Ok((
                    true,
                    crate::startup_window::StartupWindow {
                        ready: true,
                        failure: None,
                    },
                ))
            } else {
                Ok((false, crate::startup_window::StartupWindow::default()))
            }
        };
        let mut clean = || cleaned = true;
        let err = spawn_and_check_startup_with_root(
            immediate_exit_command(0),
            Duration::from_secs(2),
            Duration::from_secs(5),
            true,
            |_| crate::startup_window::StartupWindow::default(),
            Some(&mut probe),
            Some(&mut clean),
        )
        .expect_err("replacement closing its window before settling must report startup error");
        assert!(cleaned);
        assert!(err
            .message()
            .contains("closed its main window and exited during startup"));
    }
}
