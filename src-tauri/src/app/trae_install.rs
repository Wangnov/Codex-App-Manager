use crate::errors::CommandError;

fn error(code: &str, message: &str) -> CommandError {
    CommandError {
        code: code.into(),
        message: message.into(),
        retry_after_unix: None,
    }
}

#[tauri::command]
pub async fn trae_cn_installed() -> Result<bool, CommandError> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(windows::installation_status)
            .await
            .map_err(|_| {
                error(
                    "trae_install_failed",
                    "Could not check TRAE CN installation",
                )
            })?
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

#[tauri::command]
pub async fn install_trae_cn(
    state: tauri::State<'_, crate::state::ManagerState>,
) -> Result<&'static str, CommandError> {
    #[cfg(windows)]
    {
        let operations = state.operations.clone();
        let guard = reserve_install(&operations, &state.force_quit)?;
        tauri::async_runtime::spawn_blocking(move || {
            let result = windows::install(|| {
                // Once WinGet starts, a failure cannot prove the installation was untouched.
                let _ = operations.mark_outcome_ambiguous(guard.token());
            });
            let _ = operations.record_completion(guard.token(), result.is_ok());
            result
        })
        .await
        .map_err(|_| error("trae_install_failed", "Could not run the TRAE CN installer"))?
    }
    #[cfg(not(windows))]
    {
        let _ = state;
        Err(error(
            "unsupported_platform",
            "TRAE CN installation requires Windows",
        ))
    }
}

#[cfg(windows)]
pub(super) use windows::registered_install_exists;

#[cfg(windows)]
fn reserve_install(
    operations: &crate::app::oplock::OperationManager,
    force_quit: &std::sync::atomic::AtomicBool,
) -> Result<crate::app::oplock::OperationGuard, CommandError> {
    use crate::app::{
        op_phase::OperationPhase,
        oplock::{OperationError, OperationKind},
    };

    let guard = operations
        .begin(OperationKind::TraeInstall)
        .map_err(|err| {
            let code = match err {
                OperationError::BusySameProcess(_) | OperationError::BusyOtherProcess => {
                    "trae_install_busy"
                }
                _ => "trae_install_failed",
            };
            error(code, &err.to_string())
        })?;
    operations
        .set_phase(guard.token(), OperationPhase::Committing)
        .map_err(|err| error("trae_install_failed", &err.to_string()))?;
    // A close may have been approved before the lease became noninterruptible.
    if force_quit.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(error("trae_install_busy", "Manager is closing"));
    }
    Ok(guard)
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::windows::{
        ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt,
    };
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use windows_sys::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    use windows_sys::Win32::Storage::Packaging::Appx::{
        GetPackagePathByFullName, GetPackagesByPackageFamily,
    };
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, CREATE_NO_WINDOW};
    use winreg::{enums::*, RegKey};

    use super::{error, CommandError};

    const INSTALL_WAIT_MS: u32 = 15 * 60 * 1000;

    // Stable user and system installer IDs from TRAE CN's shipped product.json.
    const PRODUCT_CODES: [&str; 4] = [
        "{98EB0EF0-1DE3-4838-B14A-3B0DC4570E8B}_is1",
        "{92AE1446-D032-406C-8D96-A37CE5787D27}_is1",
        "{EABD5E0B-EB38-41CC-8BD5-D986072E3464}_is1",
        "{7D504A3A-C889-46A3-852A-0E26981D3DDF}_is1",
    ];
    const INSTALL_ARGS: &[&str] = &[
        "install",
        "--id",
        "ByteDance.Trae.CN",
        "--exact",
        "--source",
        "winget",
        "--scope",
        "user",
        "--silent",
        "--no-upgrade",
        "--disable-interactivity",
        "--accept-package-agreements",
        "--accept-source-agreements",
    ];

    pub(in crate::app) fn registered_install_exists() -> bool {
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let Ok(uninstall) = RegKey::predef(hive).open_subkey_with_flags(
                    r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
                    KEY_READ | view,
                ) else {
                    continue;
                };
                for code in PRODUCT_CODES {
                    let location: Option<OsString> = uninstall
                        .open_subkey(code)
                        .ok()
                        .and_then(|product| product.get_value("InstallLocation").ok());
                    if location
                        .map(PathBuf::from)
                        .is_some_and(|dir| dir.is_absolute() && dir.join("Trae CN.exe").is_file())
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn winget_path() -> Option<PathBuf> {
        let family: Vec<_> = "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\0"
            .encode_utf16()
            .collect();
        let mut count = 0;
        let mut size = 0;
        // Windows returns pointers into our UTF-16 buffer. Keep both buffers
        // alive while resolving the registered Microsoft package's install path.
        unsafe {
            if GetPackagesByPackageFamily(
                family.as_ptr(),
                &mut count,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
            ) != ERROR_INSUFFICIENT_BUFFER
            {
                return None;
            }
            let mut names = vec![std::ptr::null_mut(); count as usize];
            let mut buffer = vec![0u16; size as usize];
            if GetPackagesByPackageFamily(
                family.as_ptr(),
                &mut count,
                names.as_mut_ptr(),
                &mut size,
                buffer.as_mut_ptr(),
            ) != ERROR_SUCCESS
            {
                return None;
            }
            for full_name in names.into_iter().take(count as usize) {
                let mut length = 0;
                if GetPackagePathByFullName(full_name, &mut length, std::ptr::null_mut())
                    != ERROR_INSUFFICIENT_BUFFER
                    || length == 0
                {
                    continue;
                }
                let mut path = vec![0u16; length as usize];
                if GetPackagePathByFullName(full_name, &mut length, path.as_mut_ptr())
                    == ERROR_SUCCESS
                {
                    let root = PathBuf::from(OsString::from_wide(&path[..length as usize - 1]));
                    let executable = root.join("winget.exe");
                    if root.is_absolute() && executable.is_file() {
                        return Some(executable);
                    }
                }
            }
        }
        None
    }

    // The empty file is WinGet's noninteractive standard input. Its inherited
    // Windows handle excludes other writers even after the manager exits.
    fn lock_path() -> Result<PathBuf, CommandError> {
        crate::app::paths::cache_dir()
            .map(|dir| dir.join("trae-cn-install.lock"))
            .ok_or_else(|| error("trae_install_failed", "Cannot locate local user storage"))
    }

    fn lock_error(err: io::Error) -> CommandError {
        if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
            error("trae_install_timeout", "WinGet is still installing TRAE")
        } else {
            error(
                "trae_install_failed",
                "Cannot check the local TRAE install lock",
            )
        }
    }

    fn ensure_install_inactive(path: &Path) -> Result<(), CommandError> {
        let probe = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path);
        // A shared writer can block the first probe while allowing the second.
        // WinGet's inherited handle blocks both as long as the installer runs.
        let probe = match probe {
            Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                OpenOptions::new()
                    .write(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .open(path)
            }
            other => other,
        };
        match probe {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(lock_error(err)),
        }
    }

    fn installer_input(path: &Path) -> Result<File, CommandError> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ);
        match options.open(path) {
            Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                // A concurrent status probe can briefly deny write access.
                std::thread::sleep(std::time::Duration::from_millis(25));
                options.open(path).map_err(|retry| {
                    if retry.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
                        ensure_install_inactive(path).err().unwrap_or_else(|| {
                            error("trae_install_busy", "Local installation state is in use")
                        })
                    } else {
                        lock_error(retry)
                    }
                })
            }
            result => result.map_err(lock_error),
        }
    }

    pub(super) fn installation_status() -> Result<bool, CommandError> {
        ensure_install_inactive(&lock_path()?)?;
        Ok(registered_install_exists())
    }

    pub(super) fn install(on_started: impl FnOnce()) -> Result<&'static str, CommandError> {
        let path = lock_path()?;
        if let Err(err) = ensure_install_inactive(&path) {
            if err.code == "trae_install_timeout" {
                on_started();
            }
            return Err(err);
        }
        if registered_install_exists() {
            return Ok("alreadyInstalled");
        }
        let winget = winget_path().ok_or_else(|| {
            error(
                "trae_winget_missing",
                "Install Microsoft App Installer to use WinGet",
            )
        })?;
        fs::create_dir_all(path.parent().expect("lock path has a filename")).map_err(|_| {
            error(
                "trae_install_failed",
                "Cannot create local TRAE install storage",
            )
        })?;
        let input = installer_input(&path)?;
        let mut child = Command::new(winget)
            .args(INSTALL_ARGS)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(input)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| error("trae_install_failed", "Could not launch WinGet"))?;
        on_started();
        let status = wait_for_installer(&mut child, INSTALL_WAIT_MS)?;
        let already_present = matches!(
            status.code().map(|code| code as u32),
            Some(0x8A150061 | 0x8A15002B)
        );
        if (status.success() || already_present) && registered_install_exists() {
            return Ok(if already_present {
                "alreadyInstalled"
            } else {
                "installed"
            });
        }
        Err(error(
            "trae_install_failed",
            &format!(
                "TRAE CN installation was not verified (WinGet exit {:?})",
                status.code()
            ),
        ))
    }

    fn wait_for_installer(child: &mut Child, timeout_ms: u32) -> Result<ExitStatus, CommandError> {
        // Waiting on the owned process handle never terminates WinGet or its installer.
        let signaled = unsafe { WaitForSingleObject(child.as_raw_handle(), timeout_ms) };
        if signaled == WAIT_OBJECT_0 {
            if let Ok(Some(status)) = child.try_wait() {
                return Ok(status);
            }
        }
        Err(error(
            "trae_install_timeout",
            "WinGet may still be installing TRAE in the background",
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn install_blocks_quit_and_releases_the_lease_on_close_or_completion() {
            use crate::app::{
                op_phase::QuitPolicy, oplock::OperationManager, trae_install::reserve_install,
            };
            use std::sync::atomic::AtomicBool;

            let dir = tempfile::tempdir().unwrap();
            let operations = OperationManager::new(dir.path().join("operation.lock"));
            assert!(reserve_install(&operations, &AtomicBool::new(true)).is_err());
            assert_eq!(operations.quit_policy(false, false), QuitPolicy::Allow);
            let guard = reserve_install(&operations, &AtomicBool::new(false)).unwrap();
            assert_eq!(operations.snapshot().unwrap().kind.as_str(), "trae-install");
            assert!(matches!(
                operations.quit_policy(false, false),
                QuitPolicy::Block { .. }
            ));
            assert!(
                matches!(reserve_install(&operations, &AtomicBool::new(false)), Err(e) if e.code == "trae_install_busy")
            );
            drop(guard);
            assert_eq!(operations.quit_policy(false, false), QuitPolicy::Allow);
        }

        #[test]
        fn timed_out_child_retains_only_its_user_lock_until_exit() {
            use std::io::Write;
            let first_user = tempfile::tempdir().unwrap();
            let second_user = tempfile::tempdir().unwrap();
            let lock = first_user.path().join("trae-cn-install.lock");
            let other = second_user.path().join("trae-cn-install.lock");
            ensure_install_inactive(&lock).unwrap();
            File::create(&lock).unwrap();
            {
                let _shared_writer = OpenOptions::new()
                    .write(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .open(&lock)
                    .unwrap();
                ensure_install_inactive(&lock).unwrap();
            }
            {
                let _read_only = OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(&lock)
                    .unwrap();
                ensure_install_inactive(&lock).unwrap();
                assert_eq!(
                    installer_input(&lock).unwrap_err().code,
                    "trae_install_busy"
                );
            }
            let _shared_reader = File::open(&lock).unwrap();
            ensure_install_inactive(&lock).unwrap();
            // The child inherits the lock on stdout so stdin remains a control pipe.
            let mut child = Command::new(std::env::var_os("ComSpec").unwrap())
                .args(["/d", "/c", "set /p release="])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::piped())
                .stdout(installer_input(&lock).unwrap())
                .spawn()
                .unwrap();
            assert_eq!(
                wait_for_installer(&mut child, 0).unwrap_err().code,
                "trae_install_timeout"
            );
            assert_eq!(
                ensure_install_inactive(&lock).unwrap_err().code,
                "trae_install_timeout"
            );
            assert_eq!(
                installer_input(&lock).unwrap_err().code,
                "trae_install_timeout"
            );
            let _independent_user = installer_input(&other).unwrap();
            File::open(&lock).unwrap();
            writeln!(child.stdin.take().unwrap(), "done").unwrap();
            assert!(wait_for_installer(&mut child, 10_000).unwrap().success());
            ensure_install_inactive(&lock).unwrap();
            installer_input(&lock).unwrap();
        }

        #[test]
        fn install_targets_the_stable_cn_user_package_without_upgrading_existing_installs() {
            assert!(INSTALL_ARGS
                .windows(2)
                .any(|pair| pair == ["--id", "ByteDance.Trae.CN"]));
            assert!(INSTALL_ARGS
                .windows(2)
                .any(|pair| pair == ["--source", "winget"]));
            assert!(INSTALL_ARGS.contains(&"--exact"));
            assert!(INSTALL_ARGS.contains(&"--no-upgrade"));
        }
    }
}
