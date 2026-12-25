//! Standalone entry for the Skydive shipped in a portable Codex installation.
//! No package registration, taskbar alias, account data or synthesized settings.
use std::path::{Path, PathBuf};

mod package;
pub use package::{ButtonFiles, ButtonVerification};

#[cfg(any(windows, test))]
pub mod controls;
#[cfg(windows)]
mod environment;
#[cfg(any(windows, test))]
mod initialize;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod user_paths;

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("Portable Skydive or the bundled CLI is missing or unsafe")]
    Payload,
    #[error("Run Manager without administrator privileges")]
    Elevated,
    #[error("Skydive is already running in this session")]
    Running,
    #[error("The bundled executables must both carry valid OpenAI signatures")]
    Signature,
    #[error("Could not prepare or restore the user environment for {0}")]
    Environment(&'static str),
    #[error("Skydive started, but restoring the Windows user environment requires attention")]
    PendingCleanup,
    #[error("Bundled Codex app-server initialization failed: {0}")]
    Initialize(&'static str),
    #[error("Skydive launch failed: {0}")]
    Start(String),
}

struct Payload {
    cli: PathBuf,
    skydive: PathBuf,
}

fn plain(path: &Path, directory: bool) -> bool {
    path.symlink_metadata().is_ok_and(|m| {
        !crate::portable::is_symlink_or_reparse_point(&m)
            && if directory { m.is_dir() } else { m.is_file() }
    })
}

fn local_root(root: &Path) -> bool {
    #[cfg(windows)]
    if !launch::local(root) {
        return false;
    }
    root.is_absolute() && plain(root, true)
}

fn helper_dir(app: &Path) -> Option<PathBuf> {
    let resources = app.join("resources");
    let helper = resources.join("skydive");
    (plain(app, true) && plain(&resources, true) && plain(&helper, true)).then_some(helper)
}

// Follow the same nested / legacy layout as the installed desktop entry. Do
// not look for a CLI on PATH, fall back to a second install or follow links.
fn payload(root: &Path) -> Option<Payload> {
    if !local_root(root) {
        return None;
    }
    let entry = crate::installed_app_exe(root)?;
    let app = entry.parent()?;
    let skydive = helper_dir(app)?.join("Skydive.exe");
    if !plain(&entry, false) {
        return None;
    }
    // Fall back only if the primary CLI is absent, never if it is a link.
    let [primary, legacy] = crate::portable_command::bundled_cli_candidates(app);
    let cli = match primary.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !plain(legacy.parent()?, true) {
                return None;
            }
            legacy
        }
        _ => primary,
    };
    let files = Payload { cli, skydive };
    (plain(&files.cli, false) && plain(&files.skydive, false)).then_some(files)
}

/// A cheap inventory check. Launch resolves the paths again and verifies trust.
pub fn available(root: &Path) -> bool {
    payload(root).is_some()
}

#[cfg(windows)]
pub fn unsupported_location(root: &Path) -> bool {
    launch::location_supported(root) == Some(false)
}

/// A UIAccess process may deny an image-path query. Ask Restart Manager
/// whether one of those specific PIDs is using this installation. A transient
/// file lock (e.g. an antivirus scan after exit) is not a running Skydive.
#[cfg(windows)]
pub(crate) fn executable_in_use(root: &Path, pids: &[u32]) -> Result<bool, crate::EngineError> {
    use crate::{portable_shortcut::wide, EngineError};
    use windows_sys::Win32::{
        Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
        System::RestartManager::{
            RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
            RM_PROCESS_INFO,
        },
    };

    if pids.is_empty() || !local_root(root) {
        return Ok(false);
    }
    // Repairs can start with a missing desktop entry or CLI.
    let paths: Vec<_> = crate::windows_process::APP_LAYOUTS
        .into_iter()
        .filter_map(|layout| {
            // Check each VFS ancestor too. Do not register a file through
            // a junction pointing outside the managed installation.
            let mut app = root.to_owned();
            for part in layout.split('\\').filter(|part| !part.is_empty()) {
                app.push(part);
                if !plain(&app, true) {
                    return None;
                }
            }
            helper_dir(&app)
        })
        .map(|dir| dir.join("Skydive.exe"))
        .filter(|path| plain(path, false))
        .map(|path| wide(&path))
        .collect();
    if paths.is_empty() {
        return Ok(false);
    }

    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: only created after RmStartSession succeeds.
            unsafe { RmEndSession(self.0) };
        }
    }
    let check = |rc: u32| {
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(EngineError::Install(format!(
                "Check Skydive file users: Windows error {rc}"
            )))
        }
    };
    let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
    let mut handle = 0;
    // SAFETY: the output handle and session key have the required sizes.
    check(unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) })?;
    let session = Session(handle);
    let names: Vec<_> = paths.iter().map(|path| path.as_ptr()).collect();
    // SAFETY: paths owns the NUL-terminated filenames through registration.
    // No shutdown, restart, or process manipulation is requested.
    check(unsafe {
        RmRegisterResources(
            session.0,
            names.len() as u32,
            names.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    })?;
    let mut apps = vec![RM_PROCESS_INFO::default(); 4];
    let mut needed = 0;
    let mut reasons = 0;
    for attempt in 0..3 {
        let mut count = apps.len() as u32;
        // SAFETY: count is the allocated number of writable process records.
        let rc = unsafe {
            RmGetList(
                session.0,
                &mut needed,
                &mut count,
                apps.as_mut_ptr(),
                &mut reasons,
            )
        };
        if rc == ERROR_MORE_DATA && attempt < 2 {
            apps.resize(needed as usize, RM_PROCESS_INFO::default());
            continue;
        }
        check(rc)?;
        return Ok(apps[..count as usize]
            .iter()
            .any(|app| pids.contains(&app.Process.dwProcessId)));
    }
    unreachable!()
}

#[cfg(windows)]
pub use environment::{recover, recovery_pending};
#[cfg(windows)]
pub use launch::start;

/// Only network settings may be forwarded to the worker and warmup child.
/// Keep proxy credentials out of the registry, journal, arguments and logs.
#[cfg(any(windows, test))]
fn network_environment(
    input: &str,
) -> Result<std::collections::BTreeMap<String, String>, LaunchError> {
    let mut vars = crate::sys::parse_launch_environment(input)
        .map_err(|_| LaunchError::Environment("launch settings"))?;
    vars.retain(|key, _| {
        matches!(
            key.to_ascii_uppercase().as_str(),
            "HTTPS_PROXY"
                | "HTTP_PROXY"
                | "ALL_PROXY"
                | "NO_PROXY"
                | "CODEX_CA_CERTIFICATE"
                | "NODE_EXTRA_CA_CERTS"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
                | "CURL_CA_BUNDLE"
                | "REQUESTS_CA_BUNDLE"
        )
    });
    Ok(vars)
}

#[cfg(not(windows))]
pub fn start(
    _root: &Path,
    _default_home: Option<PathBuf>,
    _launch_environment: &str,
    _before_open: impl FnOnce() -> bool,
) -> Result<(), LaunchError> {
    Err(LaunchError::Start("Requires Windows".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn forwards_only_valid_network_settings_without_logging_values() {
        let vars = network_environment(
            "https_proxy=http://127.0.0.1:1234\nSSL_CERT_FILE=ca.pem\nAPP_SETTING=value",
        )
        .unwrap();
        assert_eq!(vars.len(), 2);
        assert_eq!(vars["https_proxy"], "http://127.0.0.1:1234");
        assert_eq!(vars["SSL_CERT_FILE"], "ca.pem");
        let err = network_environment("CODEX_CLI_PATH=sentinel").unwrap_err();
        assert!(!err.to_string().contains("sentinel"));
    }

    #[test]
    fn both_helpers_must_belong_to_the_actual_desktop_layout() {
        let root = std::env::temp_dir().join(format!("portable skydive {}", uuid::Uuid::new_v4()));
        for app in [&root, &root.join("app")] {
            let res = app.join("resources");
            fs::create_dir_all(res.join("skydive")).unwrap();
            fs::write(app.join("ChatGPT.exe"), []).unwrap();
            fs::write(res.join("skydive/Skydive.exe"), []).unwrap();
            assert!(!available(&root));
            fs::create_dir_all(res.join("bin")).unwrap();
            fs::write(res.join("bin/codex.exe"), []).unwrap();
            assert_eq!(payload(&root).unwrap().cli, res.join("bin/codex.exe"));
            #[cfg(unix)]
            {
                fs::rename(res.join("bin"), res.join("elsewhere")).unwrap();
                std::os::unix::fs::symlink(res.join("elsewhere"), res.join("bin")).unwrap();
                assert!(!available(&root));
                fs::remove_file(res.join("bin")).unwrap();
                fs::rename(res.join("elsewhere"), res.join("bin")).unwrap();
                std::os::unix::fs::symlink(res.join("bin/codex.exe"), res.join("codex.exe"))
                    .unwrap();
                assert!(!available(&root));
                fs::remove_file(res.join("codex.exe")).unwrap();
            }
            fs::write(res.join("codex.exe"), []).unwrap();
            let files = payload(&root).unwrap();
            assert_eq!(files.cli, res.join("codex.exe"));
            assert_eq!(files.skydive, res.join("skydive/Skydive.exe"));
            fs::remove_file(&files.skydive).unwrap();
            assert!(!available(&root));
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&files.cli, &files.skydive).unwrap();
                assert!(!available(&root));
                fs::remove_file(&files.skydive).unwrap();
            }
            fs::write(&files.skydive, []).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }
}
