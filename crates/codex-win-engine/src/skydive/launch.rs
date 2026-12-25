use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf, Prefix},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use windows::{
    core::PCWSTR,
    Win32::{
        Storage::FileSystem::{
            GetDriveTypeW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
        UI::Shell::IsUserAnAdmin,
    },
};

use super::{
    environment::{self, ShellEnvironment},
    initialize, payload,
    user_paths::SESSION_VARS,
    LaunchError,
};
use crate::{
    authenticode::{powershell_exe, SIGNATURE_TIMEOUT},
    portable_shortcut::wide,
    process::{hidden_command, read_available, PORTABLE_LIVENESS_WINDOW},
};

pub(super) fn local(path: &Path) -> bool {
    location_supported(path) == Some(true)
}

// A transient probe failure must block launch but must not tell the user
// to move a valid installation or discard its only repair source.
pub(super) fn location_supported(path: &Path) -> Option<bool> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Some(false);
    };
    if !matches!(prefix.kind(), Prefix::Disk(_)) || parts.next() != Some(Component::RootDir) {
        return Some(false);
    }
    let text = path.to_str()?;
    if text[2..].contains(':') {
        return Some(false);
    }
    let drive = wide(Path::new(&text[..3]));
    // SAFETY: a NUL-terminated drive root. Allow removable, fixed and RAM drives.
    match unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) } {
        2 | 3 | 6 => {}
        0 | 1 => return None,
        _ => return Some(false),
    }
    // A drive letter alone cannot tell whether a parent junction redirects
    // to a share. Inspect each existing component before descending into it.
    let mut current = Path::new(&text[..3]).to_owned();
    for component in parts {
        let Component::Normal(name) = component else {
            return Some(false);
        };
        if name.to_string_lossy().ends_with(['.', ' ']) {
            return Some(false);
        }
        current.push(name);
        match current.symlink_metadata() {
            Ok(meta) if crate::portable::is_symlink_or_reparse_point(&meta) => return Some(false),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(true)
}

pub(super) fn lock_binary(path: &Path) -> Result<File, LaunchError> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .and_then(|file| {
            let meta = file.metadata()?;
            if !meta.is_file() || crate::portable::is_symlink_or_reparse_point(&meta) {
                return Err(io::Error::other("Unexpected executable"));
            }
            Ok(file)
        })
        .map_err(|_| LaunchError::Payload)
}

// Hold each directory without delete sharing through activation. In particular,
// a parent cannot be swapped for a junction during a long signature check or
// CLI startup. Only create missing profile directories after verification.
pub(super) fn hold_directories(path: &Path, create: bool) -> io::Result<Vec<File>> {
    if !local(path) {
        return Err(io::Error::other("Expected a local directory"));
    }
    let mut held = Vec::new();
    for dir in path
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip(1)
    {
        let open = || {
            OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES.0 | FILE_LIST_DIRECTORY.0)
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(dir)
        };
        let file = match open() {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => match fs::create_dir(dir) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => open()?,
            },
            result => result?,
        };
        let meta = file.metadata()?;
        if !meta.is_dir() || crate::portable::is_symlink_or_reparse_point(&meta) {
            return Err(io::Error::other("Unexpected directory"));
        }
        held.push(file);
    }
    Ok(held)
}

// Verify in the same short-lived worker that calls Start-Process. The caller
// can enforce an actual deadline on Shell activation, even if a Shell handler
// never returns. Paths are environment data, never part of the program.
const SHELL: &str = r#"
$ErrorActionPreference = 'Stop'
$exe = $env:MANAGER_SKYDIVE
function Test-Running {
    $sid = (Get-Process -Id $PID).SessionId
    foreach ($candidate in @(Get-Process -Name Skydive -ErrorAction SilentlyContinue)) {
        if ($candidate.SessionId -ne $sid) { continue }
        $image = $candidate.Path
        # UIAccess may hide the path from an ordinary user. Otherwise only
        # treat this executable or another Codex bundle as an existing session.
        if (!$image -or $image -eq $exe -or $image -like '*\resources\skydive\Skydive.exe') { return $true }
    }
    return $false
}
if (Test-Running) { Write-Output 'busy'; exit 1 }
Import-Module "$env:WINDIR\System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1"
foreach ($path in @($env:MANAGER_SKYDIVE, $env:CODEX_CLI_PATH)) {
    $sig = Get-AuthenticodeSignature -LiteralPath $path
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike 'CN="OpenAI OpCo, LLC", O="OpenAI OpCo, LLC", *') {
        Write-Output 'signature'
        exit 1
    }
}
$windowMs = [int]$env:MANAGER_WINDOW_MS
$env:MANAGER_SKYDIVE = $null
$env:MANAGER_WINDOW_MS = $null
Write-Output 'verified'
if (($input | Select-Object -First 1) -cne 'open') { exit 1 }
if (Test-Running) { Write-Output 'busy'; exit 1 }
$app = Start-Process -FilePath $exe -ArgumentList '--standalone' -WorkingDirectory (Split-Path -LiteralPath $exe) -Verb Open -PassThru
Write-Output ([string]$app.Id)
Start-Sleep -Milliseconds $windowMs
if ($app.HasExited) { exit 1 }
Write-Output 'started'
"#;

fn reply(child: &mut Child, timeout: Duration) -> Option<String> {
    reply_while(child, timeout, &|| true)
}

fn reply_while(child: &mut Child, timeout: Duration, active: &dyn Fn() -> bool) -> Option<String> {
    let started = Instant::now();
    let mut line = Vec::new();
    let mut byte = [0u8];
    while started.elapsed() < timeout && line.len() < 32 && active() {
        match read_available(child.stdout.as_mut()?, &mut byte) {
            Ok(1) if byte[0] == b'\n' => return String::from_utf8(line).ok(),
            Ok(1) if byte[0] != b'\r' => line.push(byte[0]),
            Ok(1) => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // A worker can write its last reply just before exiting.
                // Read to EOF or the deadline even after process termination.
                thread::sleep(Duration::from_millis(25));
            }
            _ => return None,
        }
    }
    None
}

fn prepare_command(exe: &Path, cli: &Path, home: &Path) -> Command {
    let mut cmd = hidden_command(exe);
    cmd.env("CODEX_HOME", home).env("CODEX_CLI_PATH", cli);
    for name in SESSION_VARS {
        cmd.env_remove(name);
    }
    cmd
}

pub(super) fn stop_worker(worker: &mut Child) {
    // Do not block environment restoration on pending subprocess I/O.
    // Windows owns the process after the last Child handle is dropped.
    if matches!(worker.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Err(error) = worker.kill() {
        log::warn!("Could not stop the Skydive worker: {error}");
        return;
    }
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until && matches!(worker.try_wait(), Ok(None)) {
        thread::sleep(Duration::from_millis(25));
    }
}

fn launch(
    shell: &mut Child,
    cli: &Path,
    home: &Path,
    network: &BTreeMap<String, String>,
    active: &dyn Fn() -> bool,
    before_open: impl FnOnce() -> bool,
) -> Result<(), LaunchError> {
    match reply_while(shell, SIGNATURE_TIMEOUT, active).as_deref() {
        Some("verified") => (),
        Some("busy") => return Err(LaunchError::Running),
        Some("signature") => return Err(LaunchError::Signature),
        _ => {
            return Err(LaunchError::Start(
                "PowerShell worker failed or timed out".into(),
            ))
        }
    }
    environment::validate(home, cli)?;
    let _profile =
        hold_directories(home, true).map_err(|_| LaunchError::Environment("CODEX_HOME"))?;
    let mut cmd = prepare_command(cli, cli, home);
    cmd.envs(network)
        .current_dir(home)
        .args(["app-server", "--listen", "stdio://"]);
    // The first cold launch can take longer than Skydive's own deadline.
    for n in 1..=2 {
        if !local(home) {
            return Err(LaunchError::Environment("CODEX_HOME"));
        }
        initialize::once(&mut cmd, Duration::from_secs(240), active)?;
        log::info!("Portable Skydive app-server initialized pass={n}");
    }
    if !before_open() {
        return Err(LaunchError::Start("Manager is exiting".into()));
    }

    // Some Windows UIAccess launches rebuild the user environment instead
    // of inheriting it. Publish the same paths only for Start-Process.
    let mut env = ShellEnvironment::prepare(home, cli)?;
    let message = shell
        .stdin
        .take()
        .and_then(|mut input| input.write_all(b"open\r\n").ok())
        .and_then(|()| reply(shell, Duration::from_secs(45)));
    if message.is_none() {
        // A timed-out worker must not initiate a late launch while we are
        // removing the paths or notifying Explorer.
        stop_worker(shell);
    }
    // Once the worker has a PID, restoration cannot undo the launch. Always
    // read its liveness result, even if a registry transaction conflicted.
    let cleanup = env.restore();
    let activation = confirm_activation(shell, message);
    if let Err(error) = cleanup {
        log::warn!("Retrying Skydive cleanup: {error}");
        if let Err(error) = env.restore() {
            log::warn!("Skydive cleanup deferred: {error}");
            return Err(if activation.is_ok() {
                LaunchError::PendingCleanup
            } else {
                LaunchError::Environment("restoring temporary user paths")
            });
        }
    }
    activation
}

fn confirm_activation(shell: &mut Child, message: Option<String>) -> Result<(), LaunchError> {
    let failed = || LaunchError::Start("Shell activation failed or timed out".into());
    let message = message.ok_or_else(failed)?;
    if message == "busy" {
        return Err(LaunchError::Running);
    }
    let pid = message.parse::<u32>().map_err(|_| failed())?;
    if pid == 0
        || reply(shell, PORTABLE_LIVENESS_WINDOW + Duration::from_secs(15)).as_deref()
            != Some("started")
    {
        return Err(LaunchError::Start("Skydive stopped during startup".into()));
    }
    log::info!("Portable Skydive started pid={pid}");
    Ok(())
}

pub fn start(
    root: &Path,
    default_home: Option<PathBuf>,
    launch_environment: &str,
    before_open: impl FnOnce() -> bool,
) -> Result<(), LaunchError> {
    start_checked(
        root,
        default_home,
        launch_environment,
        &|| true,
        before_open,
        |_| true,
    )
}

/// Interrupt only the disposable signature worker and CLI probes. Once
/// the shell has permission to start Skydive, always restore the environment.
pub(super) fn start_checked(
    root: &Path,
    default_home: Option<PathBuf>,
    launch_environment: &str,
    active: &dyn Fn() -> bool,
    before_open: impl FnOnce() -> bool,
    matches_build: impl FnOnce(&Path) -> bool,
) -> Result<(), LaunchError> {
    // SAFETY: checks the current token only. Never use the runas verb.
    if unsafe { IsUserAnAdmin() }.as_bool() {
        return Err(LaunchError::Elevated);
    }
    // A sign-in after an interrupted launch can leave an inherited temporary
    // CODEX_HOME. Resolve the user's actual preference only after recovery.
    environment::recover()?;
    let network = super::network_environment(launch_environment)?;
    let configured = std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or(default_home);
    let home = configured
        .as_deref()
        .ok_or(LaunchError::Environment("CODEX_HOME"))?;
    if !local(home) {
        return Err(LaunchError::Environment("CODEX_HOME"));
    }
    let files = payload(root).ok_or(LaunchError::Payload)?;
    environment::validate(home, &files.cli)?;
    let hold_parent = |exe: &Path| {
        hold_directories(exe.parent().ok_or(LaunchError::Payload)?, false)
            .map_err(|_| LaunchError::Payload)
    };
    let _cli_dirs = hold_parent(&files.cli)?;
    let _helper_dirs = hold_parent(&files.skydive)?;
    let _cli = lock_binary(&files.cli)?;
    let _helper = lock_binary(&files.skydive)?;
    if !matches_build(&files.skydive) {
        return Err(LaunchError::Payload);
    }
    let mut shell = prepare_command(&powershell_exe(), &files.cli, home)
        .envs(&network)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "Text",
            "-OutputFormat",
            "Text",
            "-EncodedCommand",
            &crate::sys::encode_powershell_command(SHELL),
        ])
        .env("MANAGER_SKYDIVE", &files.skydive)
        .env(
            "MANAGER_WINDOW_MS",
            PORTABLE_LIVENESS_WINDOW.as_millis().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| LaunchError::Start("PowerShell unavailable".into()))?;
    let result = launch(&mut shell, &files.cli, home, &network, active, before_open);
    stop_worker(&mut shell);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_local_absolute_paths_without_streams() {
        assert!(local(Path::new(r"C:\Portable App\测试")));
        assert_eq!(
            location_supported(Path::new(r"\\server\share")),
            Some(false)
        );
        for path in [
            r"Codex",
            r"C:Codex",
            r"\\server\share",
            r"C:\apps\..\other",
            r"C:\app:ADS",
            r"C:\apps\.. \other",
        ] {
            assert!(!local(Path::new(path)));
        }
    }

    #[test]
    fn shell_worker_waits_for_a_permit_and_has_a_deadline() {
        let script = r#"$ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'
$ErrorActionPreference = 'Stop'
$sid = (Get-Process -Id $PID).SessionId
if ($null -eq $sid) { exit 1 }
Write-Output 'verified'
if (($input | Select-Object -First 1) -ceq 'open') { Write-Output 'ok' }"#;
        let mut child = hidden_command(powershell_exe())
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-InputFormat",
                "Text",
                "-OutputFormat",
                "Text",
                "-EncodedCommand",
                &crate::sys::encode_powershell_command(script),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let verified = reply(&mut child, Duration::from_secs(120));
        let early = reply(&mut child, Duration::from_millis(100));
        let sent = child.stdin.take().unwrap().write_all(b"open\r\n");
        let result = reply(&mut child, Duration::from_secs(30));
        stop_worker(&mut child);
        assert_eq!(verified.as_deref(), Some("verified"));
        assert!(early.is_none());
        sent.unwrap();
        assert_eq!(result.as_deref(), Some("ok"));
    }

    #[test]
    fn keeps_profile_directories_in_place_through_cli_initialization() {
        let root = std::env::temp_dir().join(format!("skydive-profile-{}", uuid::Uuid::new_v4()));
        let home = root.join("profile");
        assert!(hold_directories(&home, false).is_err());
        let held = hold_directories(&home, true).unwrap();
        let target = root.join("replacement");
        assert!(fs::rename(&home, &target).is_err());
        drop(held);
        fs::rename(&home, &target).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_a_junction_above_the_install_or_home() {
        let root = std::env::temp_dir().join(format!("skydive-{}", uuid::Uuid::new_v4()));
        let real = root.join("real");
        let via = root.join("junction");
        fs::create_dir_all(&real).unwrap();
        let status = hidden_command(std::env::var_os("ComSpec").unwrap())
            .current_dir(&root)
            .args(["/d", "/c", "mklink", "/J", "junction", "real"])
            .status()
            .unwrap();
        assert!(status.success());
        let valid = local(&real.join("home"));
        let linked = local(&via.join("home"));
        assert_eq!(location_supported(&via.join("home")), Some(false));
        assert!(hold_directories(&via.join("home"), true).is_err());
        assert!(!real.join("home").exists());
        fs::remove_dir(&via).unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert!(valid && !linked);
    }
}
