//! Warm up only the local CLI. Never send a model request or log server output.
use std::{
    io::{self, Write},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::LaunchError::{self, Initialize};
use crate::process::{prepare_pipe, read_available};

const INITIALIZE: &[u8] = concat!(
    r#"{"method":"initialize","id":1,"params":{"clientInfo":{"name":"codex_app_manager","title":"Codex App Manager","version":"1.0"},"capabilities":{}}}"#,
    "\n"
).as_bytes();
const INITIALIZED: &[u8] = b"{\"method\":\"initialized\"}\n";

fn handshake(
    child: &mut Child,
    timeout: Duration,
    active: &dyn Fn() -> bool,
) -> Result<(), LaunchError> {
    let mut input = child.stdin.take().ok_or(Initialize("missing stdin"))?;
    let mut output = child.stdout.take().ok_or(Initialize("missing stdout"))?;
    prepare_pipe(&output).map_err(|_| Initialize("stdout unavailable"))?;
    input
        .write_all(INITIALIZE)
        .map_err(|_| Initialize("request failed"))?;
    let started = Instant::now();
    let mut line = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut ready = false;
    loop {
        if !active() {
            return Err(Initialize("cancelled"));
        }
        if started.elapsed() >= timeout {
            return Err(Initialize("timeout"));
        }
        let n = match read_available(&mut output, &mut buffer) {
            Ok(0) => return Err(Initialize("early EOF")),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if child
                    .try_wait()
                    .map_err(|_| Initialize("wait failed"))?
                    .is_some()
                {
                    return Err(Initialize("early exit"));
                }
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(_) => return Err(Initialize("read failed")),
        };
        for &byte in &buffer[..n] {
            if byte != b'\n' {
                if line.len() >= 1024 * 1024 {
                    return Err(Initialize("oversized response"));
                }
                line.push(byte);
                continue;
            }
            let message: serde_json::Value =
                serde_json::from_slice(&line).map_err(|_| Initialize("invalid response"))?;
            line.clear();
            if message["id"] == 1 && message.get("method").is_none() {
                if !message["result"].is_object() || message.get("error").is_some() {
                    return Err(Initialize("request rejected"));
                }
                ready = true;
                break;
            }
        }
        if ready {
            break;
        }
    }
    input
        .write_all(INITIALIZED)
        .map_err(|_| Initialize("notification failed"))?;
    drop(input);
    let closing = Instant::now();
    loop {
        if !active() {
            return Err(Initialize("cancelled"));
        }
        match child.try_wait().map_err(|_| Initialize("wait failed"))? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => return Err(Initialize("unsuccessful exit")),
            None if closing.elapsed() >= Duration::from_secs(30) => {
                return Err(Initialize("shutdown timeout"))
            }
            None => {
                // Consume any final notifications so a full pipe cannot stall exit.
                let _ = read_available(&mut output, &mut buffer);
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// Only a disposable stdio probe belongs to this job. The standalone
/// Skydive process and its own CLI must survive a normal Manager exit.
#[cfg(windows)]
fn bind_probe(child: &Child) -> Result<std::os::windows::io::OwnedHandle, LaunchError> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    // SAFETY: a private, unnamed job with a non-inheritable handle.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(Initialize("create probe job"));
    }
    // SAFETY: the successful call returned a new handle that we own.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: both handles remain owned through the call, and the buffer
    // type and size match JobObjectExtendedLimitInformation.
    let bound = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) != 0
            && AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0
    };
    if !bound {
        return Err(Initialize("assign probe job"));
    }
    Ok(job)
}

// Stable std::process::Child doesn't expose the primary thread handle.
// Look up only our own new child, still suspended with its one initial thread.
#[cfg(windows)]
fn start_probe(child: &Child) -> Result<(), LaunchError> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            Threading::{
                GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
                THREAD_SUSPEND_RESUME,
            },
        },
    };
    // SAFETY: all successful handles are owned locally. The child handle
    // pins its PID and the thread owner is checked on the opened handle.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(Initialize("probe snapshot"));
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == child.id() {
                let raw = OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
                    0,
                    entry.th32ThreadID,
                );
                if raw.is_null() {
                    break;
                }
                let thread = OwnedHandle::from_raw_handle(raw);
                if GetProcessIdOfThread(thread.as_raw_handle()) == child.id()
                    && ResumeThread(thread.as_raw_handle()) == 1
                {
                    return Ok(());
                }
                break;
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
    }
    Err(Initialize("start probe"))
}

#[cfg(windows)]
fn spawn_probe(
    command: &mut Command,
) -> Result<(Child, std::os::windows::io::OwnedHandle), LaunchError> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

    // No CLI code runs until the job also covers any future descendants.
    let mut child = command
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .spawn()
        .map_err(|_| Initialize("spawn failed"))?;
    let job = bind_probe(&child)
        .and_then(|job| {
            start_probe(&child)?;
            Ok(job)
        })
        .inspect_err(|_| super::launch::stop_worker(&mut child))?;
    Ok((child, job))
}

pub(super) fn once(
    command: &mut Command,
    timeout: Duration,
    active: &dyn Fn() -> bool,
) -> Result<(), LaunchError> {
    if !active() {
        return Err(Initialize("cancelled"));
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(not(windows))]
    let mut child = command.spawn().map_err(|_| Initialize("spawn failed"))?;
    #[cfg(windows)]
    let (mut child, job) = spawn_probe(command)?;
    let result = handshake(&mut child, timeout, active);
    // Close the private job first, including any descendants left behind by
    // a failed handshake. Never synchronously wait for taskkill or pending I/O.
    #[cfg(windows)]
    {
        drop(job);
        if result.is_err() {
            super::launch::stop_worker(&mut child);
        }
    }
    #[cfg(not(windows))]
    if result.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
        crate::process::terminate_tree(&mut child);
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn run(script: &str, timeout: Duration) -> Result<(), LaunchError> {
        once(
            Command::new("/bin/sh").args(["-c", script]),
            timeout,
            &|| true,
        )
    }

    #[test]
    fn waits_for_matching_response_then_notifies_and_closes_stdin() {
        run(
            r#"
            read -r first
            case "$first" in *'"method":"initialize"'*'"id":1'*) ;; *) exit 1;; esac
            echo '{"method":"notice","params":{"id":1,"result":{}}}'
            echo '{"id":2,"error":{}}'
            printf '{"id":'
            echo ' 1, "result": {"userAgent":"test"}}'
            read -r second
            [ "$second" = '{"method":"initialized"}' ] || exit 2
            if read -r extra; then exit 3; fi
            exit 0
        "#,
            Duration::from_secs(5),
        )
        .unwrap();
    }

    #[test]
    fn rejects_errors_truncation_and_unrelated_responses_without_logging_contents() {
        for message in [
            r#"{"id":1,"error":{"message":"sentinel"}}"#,
            r#"{"id":3,"result":{"text":"sentinel"}}"#,
            r#"{"id":1,"method":"sentinel","result":{}}"#,
            r#"{"id":1,"result":null}"#,
            r#"{"id":1,"result":"sentinel""#,
        ] {
            let script = format!("read -r first; echo '{message}'");
            let err = run(&script, Duration::from_secs(3)).unwrap_err();
            assert!(!err.to_string().contains("sentinel"));
        }
    }

    #[test]
    fn host_exit_cancels_a_stalled_probe_without_waiting_for_its_timeout() {
        let start = Instant::now();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "read -r first; exec sleep 30"]);
        let err = once(&mut cmd, Duration::from_secs(240), &|| {
            start.elapsed() < Duration::from_millis(160)
        })
        .unwrap_err();
        assert!(matches!(err, Initialize("cancelled")));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_hung_server_times_out_and_is_reaped() {
        let start = Instant::now();
        let err = run("read -r first; exec sleep 30", Duration::from_millis(150)).unwrap_err();
        assert!(matches!(err, Initialize("timeout")));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[cfg(all(test, windows))]
#[test]
fn skydive_probe_timeout_returns_without_waiting_for_the_server() {
    // Re-entering libtest prints its banner to stdout. On a fast machine
    // that triggers "invalid response" before the handshake can time out.
    let mut child = crate::process::hidden_command(crate::authenticode::powershell_exe());
    child.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Start-Sleep -Seconds 90",
    ]);
    let start = Instant::now();
    let err = once(&mut child, Duration::from_millis(150), &|| true).unwrap_err();
    assert!(matches!(err, Initialize("timeout")), "{err:?}");
    assert!(start.elapsed() < Duration::from_secs(30));
}

#[cfg(all(test, windows))]
#[test]
fn skydive_probe_job_contains_the_first_descendant() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::{
            JobObjects::IsProcessInJob,
            Threading::{
                OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE,
            },
        },
    };

    const HELPER: &str = "CAM_TEST_CHILD_OF_PROBE";
    const PID_FILE: &str = "CAM_TEST_PROBE_LEAF_FILE";
    const TEST: &str = "skydive::initialize::skydive_probe_job_contains_the_first_descendant";
    let mut command = crate::process::hidden_command(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match std::env::var(HELPER).as_deref() {
        Ok("parent") => {
            let _ = command.env(HELPER, "leaf").status();
            return;
        }
        Ok("leaf") => {
            let file = std::env::var_os(PID_FILE).unwrap();
            std::fs::write(file, std::process::id().to_le_bytes()).unwrap();
            thread::sleep(Duration::from_secs(90));
            return;
        }
        _ => {}
    }

    // A console host can also join the job. Verify the actual descendant,
    // since an exact active process count cannot identify the process.
    let file = std::env::temp_dir().join(format!("probe-leaf-{}", uuid::Uuid::new_v4()));
    let (mut child, job) = spawn_probe(command.env(HELPER, "parent").env(PID_FILE, &file)).unwrap();
    let started = Instant::now();
    let leaf_id = loop {
        if let Ok(bytes) = std::fs::read(&file) {
            if let Ok(pid) = bytes.try_into() {
                break u32::from_le_bytes(pid);
            }
        }
        assert!(child.try_wait().unwrap().is_none());
        assert!(started.elapsed() < Duration::from_secs(45));
        thread::sleep(Duration::from_millis(50));
    };
    std::fs::remove_file(file).unwrap();
    // SAFETY: the opened handle grants only query and wait access. Hold it
    // through teardown to confirm the very same descendant has exited.
    let leaf = unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            leaf_id,
        );
        assert!(!handle.is_null());
        OwnedHandle::from_raw_handle(handle)
    };
    let mut belongs = 0;
    // SAFETY: both handles are live and the BOOL output is writable.
    let ok = unsafe { IsProcessInJob(leaf.as_raw_handle(), job.as_raw_handle(), &mut belongs) };
    assert_ne!(ok, 0);
    assert_ne!(belongs, 0);
    drop(job);
    for handle in [child.as_raw_handle(), leaf.as_raw_handle()] {
        // SAFETY: the process handles remain owned by child and leaf.
        assert_eq!(
            unsafe { WaitForSingleObject(handle, 10_000) },
            WAIT_OBJECT_0
        );
    }
    child.wait().unwrap();
}
