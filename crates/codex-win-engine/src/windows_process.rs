//! Native Windows process discovery and shutdown for Codex installs.
//!
//! The pre-replacement close gate must not add a PowerShell dependency: policy
//! can block a later PowerShell launch even after an artifact was staged and
//! verified. Keep the close path in process and pin every target to its
//! executable path. Every process loaded from the managed install root is a
//! target, regardless of filename, while a separate ChatGPT product remains
//! out of scope because its executable lives outside that root.

use std::path::Path;

use crate::EngineError;

/// Compare spellings without attempting to access a potentially remote path.
/// Use normalized_windows_path for resolved local directory identities.
pub fn normalize_windows_path_text(value: &str) -> String {
    let mut normalized = value.replace('/', "\\").to_lowercase();
    if let Some(rest) = normalized.strip_prefix(r"\\?\unc\") {
        normalized = format!(r"\\{rest}");
    } else if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        normalized = rest.to_string();
    }
    normalized.trim_end_matches('\\').to_string()
}

fn resolve_windows_path(path: &Path) -> std::path::PathBuf {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return resolved;
    }
    let mut tail = Vec::new();
    let mut cursor = path.to_path_buf();
    while let Some(name) = cursor.file_name() {
        tail.push(name.to_os_string());
        if !cursor.pop() {
            break;
        }
        if let Ok(resolved) = std::fs::canonicalize(&cursor) {
            let mut out = resolved;
            for component in tail.into_iter().rev() {
                out.push(component);
            }
            return out;
        }
    }
    path.to_path_buf()
}

/// Identity key for comparing recorded Windows paths, not a path to open.
pub fn normalized_windows_path(path: &Path) -> String {
    let resolved = resolve_windows_path(path);
    normalize_windows_path_text(&resolved.to_string_lossy())
}

/// Compare Windows paths after resolving what can be resolved, removing the
/// extended-path prefix, normalizing separators and folding case.
pub fn same_windows_path(left: &Path, right: &Path) -> bool {
    let left = normalized_windows_path(left);
    let right = normalized_windows_path(right);
    !left.is_empty() && left == right
}

#[cfg(any(windows, test))]
fn path_is_within_root(candidate: &Path, root: &Path) -> bool {
    let candidate = normalized_windows_path(candidate);
    let root = normalized_windows_path(root);
    if candidate.is_empty() || root.is_empty() {
        return false;
    }
    candidate == root
        || candidate
            .strip_prefix(&root)
            .is_some_and(|suffix| suffix.starts_with('\\'))
}

#[cfg(any(windows, test))]
fn matches_desktop_entry(image_path: &Path, root: &Path, entry: Option<&Path>) -> bool {
    // A manifest can expose a service or an auxiliary app separately. These
    // are never the desktop, even when declared as the first application.
    let auxiliary = |path: &Path| {
        path.file_name().is_some_and(|name| {
            name.eq_ignore_ascii_case("codex-windows-sandbox-service.exe")
                || name.eq_ignore_ascii_case("Skydive.exe")
        })
    };
    if auxiliary(image_path) {
        return false;
    }
    match entry.filter(|declared| !auxiliary(declared)) {
        Some(declared) => same_windows_path(image_path, declared),
        None => is_app_entry_within_root(image_path, root),
    }
}

#[cfg(any(windows, test))]
fn is_app_entry_within_root(image_path: &Path, root: &Path) -> bool {
    matches_layout_entry(image_path, root, &[r"\chatgpt.exe", r"\codex.exe"])
}

#[cfg(any(windows, test))]
fn is_skydive_entry(image_path: &Path, root: &Path) -> bool {
    image_path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Skydive.exe"))
        && matches_layout_entry(image_path, root, &[r"\resources\skydive\skydive.exe"])
}

#[cfg(any(windows, test))]
pub(crate) const APP_LAYOUTS: [&str; 4] = [
    "",
    r"\app",
    r"\VFS\ProgramFilesX64\Codex",
    r"\VFS\ProgramFilesArm64\Codex",
];

#[cfg(any(windows, test))]
fn matches_layout_entry(image_path: &Path, root: &Path, entries: &[&str]) -> bool {
    let candidate = normalized_windows_path(image_path);
    let root = normalized_windows_path(root);
    if root.is_empty() {
        return false;
    }
    let Some(relative) = candidate.strip_prefix(&root) else {
        return false;
    };
    entries.iter().any(|entry| {
        relative.strip_suffix(entry).is_some_and(|dir| {
            APP_LAYOUTS.iter().any(|layout| dir.eq_ignore_ascii_case(layout))
        })
    })
}

/// A process can outlive its parent. A newer process with the same PID
/// is not evidence that a CLI belongs to the desktop being restarted.
#[cfg(any(windows, test))]
fn desktop_descendants(
    roots: impl Iterator<Item = u32>,
    parents: &[(u32, u32)],
    created: impl Fn(u32) -> Option<u64>,
) -> std::collections::HashSet<u32> {
    let mut desktop: std::collections::HashSet<_> = roots.collect();
    let mut times = std::collections::HashMap::new();
    let mut started = |pid| *times.entry(pid).or_insert_with(|| created(pid));
    loop {
        let n = desktop.len();
        for &(pid, parent) in parents {
            if !desktop.contains(&pid)
                && desktop.contains(&parent)
                && matches!((started(parent), started(pid)), (Some(p), Some(c)) if p <= c)
            {
                desktop.insert(pid);
            }
        }
        if n == desktop.len() {
            return desktop;
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
        WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };

    use super::{matches_desktop_entry, path_is_within_root, EngineError};

    const PROCESS_SYNCHRONIZE: u32 = 0x0010_0000;
    const FORCE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
    const POLL_INTERVAL: Duration = Duration::from_millis(250);
    const MAX_PROCESS_PATH_UTF16: usize = 32_768;

    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn new(handle: HANDLE) -> Option<Self> {
            (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
        }

        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: `OwnedHandle` is only constructed from a successful Win32
            // handle-returning call and owns that handle exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    struct TargetProcess {
        pid: u32,
        is_skydive: bool,
        handle: OwnedHandle,
        can_terminate: bool,
        is_gui_app: bool,
        is_app_entry: bool,
    }

    impl TargetProcess {
        fn is_running(&self) -> bool {
            // SAFETY: the process handle remains owned for the lifetime of self.
            match unsafe { WaitForSingleObject(self.handle.raw(), 0) } {
                WAIT_OBJECT_0 => false,
                WAIT_TIMEOUT => true,
                WAIT_FAILED => {
                    log::warn!("wait for managed install process failed pid={}", self.pid);
                    true
                }
                status => {
                    log::warn!(
                        "wait for managed install process returned unexpected status pid={} status={status}",
                        self.pid
                    );
                    true
                }
            }
        }
    }

    fn last_error(context: &str) -> EngineError {
        EngineError::Install(format!("{context}: {}", std::io::Error::last_os_error()))
    }

    fn open_process_under_root(
        pid: u32,
        root: &Path,
        desktop: Option<&Path>,
        for_shutdown: bool,
    ) -> std::io::Result<Option<TargetProcess>> {
        let query_access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        // Query every snapshot entry without requesting termination rights on
        // unrelated system processes. Escalate access only after the image path
        // has matched the managed root.
        // Access-denied and already-exited processes are routine while walking
        // the system-wide snapshot, so an unavailable query handle is skipped.
        let query_handle = OwnedHandle::new(unsafe { OpenProcess(query_access, 0, pid) })
            .ok_or_else(std::io::Error::last_os_error)?;

        let mut buffer = vec![0u16; MAX_PROCESS_PATH_UTF16];
        let mut length = buffer.len() as u32;
        // SAFETY: buffer is writable for `length` UTF-16 units and the process
        // handle has PROCESS_QUERY_LIMITED_INFORMATION access.
        if unsafe {
            QueryFullProcessImageNameW(query_handle.raw(), 0, buffer.as_mut_ptr(), &mut length)
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let image_path = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
        if !path_is_within_root(&image_path, root) {
            return Ok(None);
        }

        if for_shutdown {
            log::info!(
                "managed install process discovered pid={pid} image={}",
                image_path.display()
            );
        }

        let full_access = query_access | PROCESS_TERMINATE;
        // SAFETY: access flags and PID come from the process snapshot. If
        // policy denies termination, keep the query/synchronize handle so a
        // graceful close can still succeed.
        let terminate_handle = if for_shutdown {
            OwnedHandle::new(unsafe { OpenProcess(full_access, 0, pid) })
        } else {
            None
        };
        let can_terminate = terminate_handle.is_some();
        let handle = terminate_handle.unwrap_or(query_handle);

        let is_app_entry = matches_desktop_entry(&image_path, root, desktop);
        let is_gui_app = is_app_entry
            || image_path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                name.eq_ignore_ascii_case("Codex.exe") || name.eq_ignore_ascii_case("ChatGPT.exe")
            });

        let is_skydive = super::is_skydive_entry(&image_path, root);
        Ok(Some(TargetProcess {
            pid,
            is_skydive,
            handle,
            can_terminate,
            is_gui_app,
            is_app_entry,
        }))
    }

    fn target_processes_under_root(
        root: &Path,
        for_shutdown: bool,
    ) -> Result<Vec<TargetProcess>, EngineError> {
        collect_processes(root, for_shutdown, |_, _, _| {})
    }

    fn collect_processes(
        root: &Path,
        for_shutdown: bool,
        mut record_parent: impl FnMut(u32, u32, bool),
    ) -> Result<Vec<TargetProcess>, EngineError> {
        // SAFETY: TH32CS_SNAPPROCESS ignores the process-id argument.
        let snapshot = OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
            .ok_or_else(|| last_error("create process snapshot"))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        // SAFETY: `entry` has the documented size and remains writable.
        if unsafe { Process32FirstW(snapshot.raw(), &mut entry) } == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(Vec::new());
            }
            return Err(EngineError::Install(format!(
                "read first process snapshot entry: {err}"
            )));
        }

        let mut targets = Vec::new();
        let manager_pid = std::process::id();
        // Resolve the manifest once per snapshot, including renamed payloads.
        let desktop = crate::installed_app_exe(root);
        loop {
            // The Manager itself can be installed under a user-selected tree;
            // never include the process performing the replacement.
            if entry.th32ProcessID != manager_pid {
                let pid = entry.th32ProcessID;
                let target = open_process_under_root(pid, root, desktop.as_deref(), for_shutdown);
                // UIAccess may deny the image query. A matching snapshot name
                // is a reason to spare ambiguous helpers, never to terminate.
                let skydive = match &target {
                    Ok(process) => process.as_ref().is_some_and(|p| p.is_skydive),
                    Err(_) => {
                        let name = entry
                            .szExeFile
                            .split(|c| *c == 0)
                            .next()
                            .unwrap_or_default();
                        String::from_utf16_lossy(name).eq_ignore_ascii_case("Skydive.exe")
                    }
                };
                record_parent(pid, entry.th32ParentProcessID, skydive);
                if let Ok(Some(process)) = target {
                    targets.push(process);
                }
            }

            // SAFETY: same valid snapshot and entry buffer as Process32FirstW.
            if unsafe { Process32NextW(snapshot.raw(), &mut entry) } == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    break;
                }
                return Err(EngineError::Install(format!(
                    "read next process snapshot entry: {err}"
                )));
            }
        }
        Ok(targets)
    }

    pub(crate) fn codex_processes_running_for_root(root: &Path) -> Result<bool, EngineError> {
        Ok(target_processes_under_root(root, false)?
            .iter()
            .any(TargetProcess::is_running))
    }

    fn process_created(pid: u32) -> Option<u64> {
        // SAFETY: query-only access to the snapshot PID. Target handles
        // remain pinned while we walk through any intermediate processes.
        let handle =
            OwnedHandle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
        let mut times = [FILETIME::default(); 4];
        // SAFETY: all four out parameters are distinct, valid FILETIMEs.
        let ok = unsafe {
            GetProcessTimes(
                handle.raw(),
                &mut times[0],
                &mut times[1],
                &mut times[2],
                &mut times[3],
            )
        };
        (ok != 0)
            .then(|| (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
    }

    // A standalone Skydive owns its own app-server. Keep its entire branch
    // out of desktop activation, window checks and theme restarts. Replacing
    // or removing the installation still uses the full, unfiltered snapshot.
    fn desktop_processes_under_root(
        root: &Path,
        for_shutdown: bool,
    ) -> Result<Vec<TargetProcess>, EngineError> {
        let mut parents = Vec::new();
        let mut has_skydive = false;
        let mut targets = collect_processes(root, for_shutdown, |pid, parent, skydive| {
            if skydive {
                has_skydive = true;
            } else {
                parents.push((pid, parent));
            }
        })?;
        if has_skydive {
            // A short-lived shell can exit before the snapshot. Only close
            // helpers with a proven desktop ancestor while Skydive is open.
            let desktop = super::desktop_descendants(
                targets.iter().filter(|p| p.is_app_entry).map(|p| p.pid),
                &parents,
                process_created,
            );
            targets.retain(|p| desktop.contains(&p.pid));
        }
        Ok(targets)
    }

    pub(crate) fn codex_session_running_for_root(root: &Path) -> Result<bool, EngineError> {
        // Includes ChatGPT.exe and codex.exe (app-server). The package's
        // background sandbox service can remain running with Codex closed.
        Ok(desktop_processes_under_root(root, false)?
            .iter()
            .any(|process| process.is_gui_app && process.is_running()))
    }

    pub(crate) fn codex_gui_running_for_root(root: &Path) -> Result<bool, EngineError> {
        // A CLI or background service alone should never trigger a GUI relaunch.
        Ok(desktop_processes_under_root(root, false)?
            .iter()
            .any(|process| process.is_app_entry && process.is_running()))
    }

    /// Hold image-verified process handles while inspecting their windows. This
    /// also follows Electron replacement processes without accepting another
    /// installed Codex (or an unrelated ChatGPT) elsewhere on disk.
    pub(crate) fn startup_window_for_root(
        root: &Path,
    ) -> Result<(bool, crate::startup_window::StartupWindow), EngineError> {
        let targets = desktop_processes_under_root(root, false)?;
        let pids: Vec<u32> = targets
            .iter()
            .filter(|p| p.is_running())
            .map(|p| p.pid)
            .collect();
        Ok((!pids.is_empty(), crate::startup_window::inspect_pids(&pids)))
    }

    /// Like [`startup_window_for_root`], but the boolean reports specifically
    /// whether a GUI entry process (`ChatGPT.exe` / `Codex.exe` at root or
    /// `app/`, excluding `resources\codex.exe` CLI) is alive under `root`,
    /// while still inspecting windows across the desktop session so
    /// helper-owned error dialogs are never missed.
    pub(crate) fn gui_startup_window_for_root(
        root: &Path,
    ) -> Result<(bool, crate::startup_window::StartupWindow), EngineError> {
        let targets = desktop_processes_under_root(root, false)?;
        let mut gui_running = false;
        let mut pids = Vec::with_capacity(targets.len());
        for process in &targets {
            if process.is_running() {
                gui_running |= process.is_app_entry;
                pids.push(process.pid);
            }
        }
        Ok((gui_running, crate::startup_window::inspect_pids(&pids)))
    }

    unsafe extern "system" fn post_close_to_pid(hwnd: HWND, target_pid: LPARAM) -> i32 {
        let mut window_pid = 0u32;
        // SAFETY: EnumWindows supplied a live top-level HWND; `window_pid` is a
        // valid out pointer for the duration of the call.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut window_pid);
        }
        if window_pid == target_pid as u32 {
            // Best-effort graceful close. A process without a responsive window
            // is handled by the bounded force-close phase below.
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        1
    }

    fn request_graceful_close(targets: &[TargetProcess]) {
        for target in targets.iter().filter(|target| target.is_running()) {
            // SAFETY: callback is valid for the synchronous enumeration call and
            // the PID fits losslessly in LPARAM on supported Windows targets.
            unsafe {
                EnumWindows(Some(post_close_to_pid), target.pid as LPARAM);
            }
        }
    }

    fn wait_until_exited(targets: &[TargetProcess], timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if targets.iter().all(|target| !target.is_running()) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    pub(crate) fn close_codex_processes_for_root(
        timeout_secs: u64,
        root: &Path,
    ) -> Result<(), EngineError> {
        close_install_tree(timeout_secs, root, None)
    }

    pub(crate) fn close_install_tree(
        timeout_secs: u64,
        root: &Path,
        probe_deadline: Option<Instant>,
    ) -> Result<(), EngineError> {
        let mut unverified = Vec::new();
        let targets = collect_processes(root, true, |pid, _, skydive| {
            if skydive {
                unverified.push(pid);
            }
        })?;
        // Known targets have pinned process handles. Only an inaccessible
        // image needs a separate file-user check.
        unverified.retain(|pid| !targets.iter().any(|target| target.pid == *pid));
        close_verified_tree(root, &targets, &unverified, timeout_secs, probe_deadline)
    }

    fn close_verified_tree(
        root: &Path,
        targets: &[TargetProcess],
        unverified: &[u32],
        timeout_secs: u64,
        probe_deadline: Option<Instant>,
    ) -> Result<(), EngineError> {
        // Do not interrupt an active task by killing its accessible CLI if
        // an inaccessible Skydive would block the replacement anyway.
        if targets.iter().any(|p| p.is_skydive && !p.can_terminate && p.is_running())
            || crate::skydive::executable_in_use(root, unverified)?
        {
            return Err(EngineError::Install(
                "Skydive is still using this installation. Quit Skydive and retry.".into(),
            ));
        }
        close_targets(targets, timeout_secs, probe_deadline)
    }

    pub(crate) fn close_desktop_for_root(
        timeout_secs: u64,
        root: &Path,
    ) -> Result<(), EngineError> {
        let targets = desktop_processes_under_root(root, true)?;
        close_targets(&targets, timeout_secs, None)
    }

    /// A successful install probe closes the GUI it opened, as the former
    /// PowerShell probe did. Packaged background services are not GUI startup
    /// processes and must not turn a healthy installation into a false failure.
    pub(crate) fn close_startup_gui_for_root(root: &Path) -> Result<(), EngineError> {
        for _ in 0..3 {
            let targets: Vec<_> = desktop_processes_under_root(root, true)?
                .into_iter()
                .filter(|p| p.is_gui_app && p.is_running())
                .collect();
            if targets.is_empty() {
                return Ok(());
            }
            close_targets(&targets, 2, None)?;
        }
        if desktop_processes_under_root(root, false)?
            .iter()
            .any(|p| p.is_gui_app && p.is_running())
        {
            return Err(EngineError::Install(
                "package GUI kept restarting during startup cleanup".into(),
            ));
        }
        Ok(())
    }

    fn close_targets(
        targets: &[TargetProcess],
        timeout_secs: u64,
        probe_deadline: Option<Instant>,
    ) -> Result<(), EngineError> {
        if targets.is_empty() {
            return Ok(());
        }

        request_graceful_close(targets);
        if wait_until_exited(targets, Duration::from_secs(timeout_secs)) {
            return Ok(());
        }

        let force_ids: Vec<u32> = targets
            .iter()
            .filter(|target| target.is_running())
            .map(|target| target.pid)
            .collect();
        let mut terminating = Vec::new();
        for target in targets.iter().filter(|target| target.is_running()) {
            if !target.can_terminate {
                log::warn!(
                    "managed install process cannot be force-closed without PROCESS_TERMINATE access pid={}",
                    target.pid
                );
                continue;
            }
            // SAFETY: handle was opened with PROCESS_TERMINATE and is still owned.
            if unsafe { TerminateProcess(target.handle.raw(), 1) } == 0 {
                log::warn!(
                    "force-close managed install process failed pid={} error={}",
                    target.pid,
                    std::io::Error::last_os_error()
                );
            } else {
                terminating.push(target.pid);
            }
        }

        // TerminateProcess returns before pending I/O is cancelled. In a cold
        // post-install probe that can take minutes on emulated Windows. Wait
        // on the same handles without closing other processes or retrying a
        // termination against a recycled PID. Keep ordinary shutdown short.
        let drained = wait_until_exited(targets, FORCE_CLOSE_TIMEOUT)
            || probe_deadline.is_some_and(|deadline| {
                targets.iter().all(|target| !target.is_running() || terminating.contains(&target.pid))
                    && wait_until_exited(targets, deadline.saturating_duration_since(Instant::now()))
            });
        if drained {
            log::warn!(
                "managed install processes required native force-close pids={:?}",
                force_ids
            );
            return Ok(());
        }

        let remaining: Vec<u32> = targets
            .iter()
            .filter(|target| target.is_running())
            .map(|target| target.pid)
            .collect();
        Err(EngineError::Install(format!(
            "managed install process is still running after native close request (pids={remaining:?}); no files were replaced"
        )))
    }

    #[cfg(test)]
    mod windows_tests {
        use std::process::Command;

        use super::*;

        const HELPER_ENV: &str = "CODEX_APP_MANAGER_PROCESS_HELPER";

        #[test]
        fn skydive_session_survives_desktop_restart_but_releases_installation() {
            let filter = "windows_process::imp::windows_tests::skydive_session_survives_desktop_restart_but_releases_installation";
            let exe = std::env::current_exe().unwrap();
            if std::env::var_os(HELPER_ENV).is_some() {
                if exe.file_name().unwrap().eq_ignore_ascii_case("Skydive.exe") {
                    let resources = exe.parent().unwrap().parent().unwrap();
                    let status = Command::new("cmd.exe")
                        .current_dir(resources)
                        .args(["/d", "/c", "start", "/b", r".\codex.exe", "--exact", filter])
                        .status()
                        .unwrap();
                    assert!(status.success());
                    std::fs::write(resources.join("shell-exited"), []).unwrap();
                }
                thread::sleep(Duration::from_secs(90));
                return;
            }
            for layout in ["app", "VFS/ProgramFilesX64/Codex", "VFS/ProgramFilesArm64/Codex"] {
                check_session_layout(&exe, filter, layout);
            }
        }

        fn check_session_layout(exe: &Path, filter: &str, layout: &str) {
            let root = std::env::temp_dir().join(format!("codex-session-{}", uuid::Uuid::new_v4()));
            let res = root.join(layout).join("resources");
            let helper = res.join("skydive/Skydive.exe");
            std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
            std::fs::copy(exe, &helper).unwrap();
            std::fs::copy(exe, res.join("codex.exe")).unwrap();
            let mut task = Command::new(helper)
                .args(["--exact", filter])
                .env(HELPER_ENV, "1")
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(45);
            while !res.join("shell-exited").exists()
                || target_processes_under_root(&root, false).unwrap().len() < 2
            {
                if Instant::now() >= deadline {
                    let _ = close_codex_processes_for_root(0, &root);
                    panic!("Skydive fixture did not start its CLI");
                }
                thread::sleep(Duration::from_millis(100));
            }
            let session = codex_session_running_for_root(&root);
            let gui = codex_gui_running_for_root(&root);
            let restart = close_desktop_for_root(0, &root);
            let cleanup = close_startup_gui_for_root(&root);
            let pid = task.id();
            let mut accessible = target_processes_under_root(&root, true).unwrap();
            accessible.retain(|p| p.pid != pid);
            let blocked = close_verified_tree(&root, &accessible, &[pid], 0, None);
            let before_replace = target_processes_under_root(&root, false).unwrap().len();
            let in_use = crate::skydive::executable_in_use(&root, &[pid]);
            let unrelated = crate::skydive::executable_in_use(&root, &[std::process::id()]);
            if layout == "app" {
                close_codex_processes_for_root(0, &root).unwrap();
            } else {
                close_install_tree(0, &root, Some(Instant::now() + Duration::from_secs(30))).unwrap();
            }
            task.wait().unwrap();
            assert!(blocked.is_err());
            assert!(in_use.unwrap());
            assert!(!unrelated.unwrap());
            assert!(!crate::skydive::executable_in_use(&root, &[pid]).unwrap());
            assert!(!codex_processes_running_for_root(&root).unwrap());
            let _ = std::fs::remove_dir_all(root);
            assert!(!session.unwrap() && !gui.unwrap());
            restart.unwrap();
            cleanup.unwrap();
            assert_eq!(before_replace, 2);
        }

        #[test]
        fn closes_unlisted_helper_process_without_powershell() {
            if std::env::var_os(HELPER_ENV).is_some() {
                thread::sleep(Duration::from_secs(30));
                return;
            }

            let root = std::env::temp_dir().join(format!(
                "codex-native-close-test-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            // The scanner must not depend on the two known entrypoint names:
            // Chromium/Electron helpers can hold payload files open too.
            let helper = root.join("Codex.Helper.exe");
            std::fs::copy(std::env::current_exe().unwrap(), &helper).unwrap();
            let mut child = Command::new(&helper)
                .args([
                    "--exact",
                    "windows_process::imp::windows_tests::closes_unlisted_helper_process_without_powershell",
                    "--nocapture",
                ])
                .env(HELPER_ENV, "1")
                .spawn()
                .unwrap();

            let discover_deadline = Instant::now() + Duration::from_secs(10);
            while target_processes_under_root(&root, false)
                .unwrap()
                .is_empty()
            {
                if Instant::now() >= discover_deadline {
                    let _ = child.kill();
                    panic!("helper process was not discovered under its install root");
                }
                thread::sleep(Duration::from_millis(50));
            }
            assert!(codex_processes_running_for_root(&root).unwrap());

            let result = close_codex_processes_for_root(0, &root);
            if result.is_err() {
                let _ = child.kill();
            }
            result.unwrap();
            assert!(child.wait().unwrap().code().is_some());
            assert!(!codex_processes_running_for_root(&root).unwrap());
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    close_codex_processes_for_root, close_desktop_for_root, close_install_tree,
    close_startup_gui_for_root, codex_gui_running_for_root, codex_processes_running_for_root,
    codex_session_running_for_root, gui_startup_window_for_root, startup_window_for_root,
};

#[cfg(not(windows))]
pub(crate) fn close_codex_processes_for_root(
    _timeout_secs: u64,
    _root: &Path,
) -> Result<(), EngineError> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn close_startup_gui_for_root(_root: &Path) -> Result<(), EngineError> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn codex_processes_running_for_root(_root: &Path) -> Result<bool, EngineError> {
    Ok(false)
}

#[cfg(not(windows))]
pub(crate) fn codex_session_running_for_root(_root: &Path) -> Result<bool, EngineError> {
    Ok(false)
}

#[cfg(not(windows))]
pub(crate) fn codex_gui_running_for_root(_root: &Path) -> Result<bool, EngineError> {
    Ok(false)
}

#[cfg(not(windows))]
pub(crate) fn gui_startup_window_for_root(
    _root: &Path,
) -> Result<(bool, crate::startup_window::StartupWindow), EngineError> {
    Ok((false, crate::startup_window::StartupWindow::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_windows_paths_case_insensitively_and_on_component_boundaries() {
        let root = Path::new(r"C:\Users\Alice\Apps\Codex");
        assert!(path_is_within_root(
            Path::new(r"c:/users/ALICE/apps/codex/ChatGPT.exe"),
            root
        ));
        assert!(path_is_within_root(root, root));
        assert!(!path_is_within_root(
            Path::new(r"C:\Users\Alice\Apps\Codex-old\ChatGPT.exe"),
            root
        ));
    }

    #[test]
    fn normalizes_extended_drive_and_unc_prefixes() {
        assert_eq!(
            normalize_windows_path_text(r"\\?\C:\Users\Alice\Codex\"),
            r"c:\users\alice\codex"
        );
        assert_eq!(
            normalize_windows_path_text(r"\\?\UNC\server\share\Codex\"),
            r"\\server\share\codex"
        );
    }

    #[test]
    fn same_path_ignores_case_separators_and_extended_prefix() {
        assert!(same_windows_path(
            Path::new(r"\\?\C:\Users\Alice\Codex\"),
            Path::new(r"c:/users/alice/codex")
        ));
        assert!(!same_windows_path(
            Path::new(r"C:\Users\Alice\Codex"),
            Path::new(r"C:\Users\Alice\Other")
        ));
    }

    #[test]
    fn same_path_resolves_missing_leaf_via_existing_canonical_ancestor() {
        let root = std::env::temp_dir().join(format!("codex-same-path-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let canonical = std::fs::canonicalize(&root).unwrap();
        assert!(same_windows_path(
            &root.join("missing/ChatGPT.exe"),
            &canonical.join("missing/ChatGPT.exe"),
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skydive_cli_is_not_a_child_of_a_reused_shell_pid() {
        let tree = desktop_descendants(
            std::iter::once(10),
            &[(30, 20), (20, 10), (40, 20), (50, 10)],
            |pid| match pid {
                10 => Some(100),
                20 => Some(200),
                30 => Some(150),
                40 => Some(250),
                _ => None,
            },
        );
        assert_eq!(tree, std::collections::HashSet::from([10, 20, 40]));
    }

    #[test]
    fn distinguishes_app_entry_declared_in_manifest_from_cli_and_launcher_alias() {
        let root = std::env::temp_dir().join(format!("codex-entry-{}", uuid::Uuid::new_v4()));
        let app = root.join("app");
        std::fs::create_dir_all(app.join("resources")).unwrap();
        let desktop = app.join("Renamed.exe");
        let alias = root.join("Codex.exe");
        let cli = app.join("resources/codex.exe");
        for file in [&desktop, &alias, &cli] {
            std::fs::write(file, b"entry").unwrap();
        }
        std::fs::write(
            root.join("AppxManifest.xml"),
            br#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Applications><Application Id="App" Executable="app\Renamed.exe" /></Applications>
</Package>"#,
        )
        .unwrap();
        let entry = crate::installed_app_exe(&root).unwrap();
        assert!(matches_desktop_entry(&desktop, &root, Some(&entry)));
        assert!(!matches_desktop_entry(&alias, &root, Some(&entry)));
        assert!(!matches_desktop_entry(&cli, &root, Some(&entry)));
        for helper in ["codex-windows-sandbox-service.exe", "Skydive.exe"] {
            let exe = root.join(helper);
            assert!(!matches_desktop_entry(&exe, &root, Some(&exe)));
            assert!(matches_desktop_entry(
                &app.join("ChatGPT.exe"),
                &root,
                Some(&exe)
            ));
            assert!(!matches_desktop_entry(&cli, &root, Some(&exe)));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skydive_follows_the_supported_desktop_layouts() {
        let root = Path::new("managed");
        for prefix in [
            "",
            "app",
            "VFS/ProgramFilesX64/Codex",
            "VFS/ProgramFilesArm64/Codex",
        ] {
            let helper = root.join(prefix).join("resources/skydive/Skydive.exe");
            assert!(is_skydive_entry(&helper, root));
            assert!(!is_app_entry_within_root(&helper, root));
        }
        assert!(!is_skydive_entry(
            &root.join("other/resources/skydive/Skydive.exe"),
            root
        ));
    }

    #[test]
    fn distinguishes_app_entry_from_bundled_resources_cli_and_services() {
        let root = Path::new(r"C:\Users\Alice\AppData\Local\Programs\Codex");
        assert!(is_app_entry_within_root(
            Path::new(r"C:\Users\Alice\AppData\Local\Programs\Codex\app\ChatGPT.exe"),
            root
        ));
        assert!(is_app_entry_within_root(
            Path::new(r"c:/users/alice/appdata/local/programs/codex/ChatGPT.exe"),
            root
        ));
        assert!(is_app_entry_within_root(
            Path::new(r"C:\Users\Alice\AppData\Local\Programs\Codex\app\Codex.exe"),
            root
        ));
        for arch in ["ProgramFilesX64", "ProgramFilesArm64"] {
            let app = root.join("VFS").join(arch).join("Codex");
            assert!(is_app_entry_within_root(&app.join("Codex.exe"), root));
            assert!(is_app_entry_within_root(&app.join("ChatGPT.exe"), root));
            assert!(!is_app_entry_within_root(
                &app.join("resources/codex.exe"),
                root
            ));
        }
        assert!(!is_app_entry_within_root(
            &root.join("app/resources/skydive/Skydive.exe"),
            root
        ));
        assert!(!is_app_entry_within_root(
            Path::new(r"C:\Users\Alice\AppData\Local\Programs\Codex\app\resources\codex.exe"),
            root
        ));
        assert!(!is_app_entry_within_root(
            Path::new(
                r"C:\Users\Alice\AppData\Local\Programs\Codex\app\resources\codex-windows-sandbox-service.exe"
            ),
            root
        ));
    }
}
