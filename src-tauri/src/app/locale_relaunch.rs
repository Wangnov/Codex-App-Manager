//! Bind locale recovery to the managed installation and, for a relaunch, the new app.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::codex_theme::THEME_CDP_PORT;
use crate::errors::AppError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocaleOwner {
    pub(crate) root: PathBuf,
    pub(crate) pid: u32,
    pub(crate) started: u64,
}

impl LocaleOwner {
    pub(crate) async fn still_listening(&self) -> bool {
        let app = LocaleRelaunch::Existing {
            root: self.root.clone(),
        };
        matches!(app.verified_owner().await, Ok(Some(current)) if &current == self)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) enum LocaleRelaunch {
    #[default]
    NotRequested,
    PortBusy,
    Existing {
        root: PathBuf,
    },
    Started {
        root: PathBuf,
        since: u64,
    },
}

impl LocaleRelaunch {
    /// Only the managed Codex can be expected to release its port on quit.
    pub(crate) async fn ensure_restartable(root: &Path) -> Result<(), AppError> {
        if Self::prepare(root) == Self::PortBusy {
            let running = Self::Existing {
                root: root.to_owned(),
            };
            running.verified_owner().await?.ok_or_else(|| {
                AppError::Engine("中文补译端口已被占用，未关闭 Codex。请稍后重试。".into())
            })?;
        }
        Ok(())
    }

    pub(crate) fn prepare(root: &Path) -> Self {
        Self::check_port(root, THEME_CDP_PORT)
    }

    fn check_port(root: &Path, port: u16) -> Self {
        if std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_err() {
            return Self::PortBusy;
        }
        Self::Started {
            root: root.to_owned(),
            since: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }

    pub(crate) fn port(&self) -> Option<u16> {
        matches!(self, Self::Started { .. }).then_some(THEME_CDP_PORT)
    }

    pub(crate) async fn verified_owner(&self) -> Result<Option<LocaleOwner>, AppError> {
        let (root, since) = match self {
            Self::Existing { root } => (root.clone(), None),
            Self::Started { root, since } => (root.clone(), Some(*since)),
            _ => {
                return Err(AppError::Engine(
                    "中文补译端口已被占用，请关闭其他 Codex 实例后重新应用汉化".into(),
                ))
            }
        };
        tauri::async_runtime::spawn_blocking(move || {
            use sysinfo::{Pid, ProcessesToUpdate, System};
            let Some(owner) = listener_pid(THEME_CDP_PORT) else {
                return Ok(None);
            };
            let pid = Pid::from_u32(owner);
            let mut system = System::new();
            system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
            let Some(process) = system.process(pid) else {
                return Ok(None);
            };
            let Some(exe) = process.exe() else {
                return Ok(None);
            };
            if !is_entry(&root, exe) || since.is_some_and(|time| process.start_time() < time) {
                return Err(AppError::Engine(
                    "补译端口不属于当前 Codex，请重新应用汉化".into(),
                ));
            }
            Ok(Some(LocaleOwner {
                root,
                pid: owner,
                started: process.start_time(),
            }))
        })
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    }
}

#[cfg(windows)]
fn is_entry(root: &Path, exe: &Path) -> bool {
    [
        "Codex.exe",
        "ChatGPT.exe",
        "app/Codex.exe",
        "app/ChatGPT.exe",
    ]
    .iter()
    .any(|name| codex_win_engine::same_windows_path(exe, &root.join(name)))
}

#[cfg(target_os = "macos")]
fn is_entry(root: &Path, exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let Ok(bundle) = root.join("Contents/MacOS").canonicalize() else {
        return false;
    };
    dir.canonicalize().is_ok_and(|dir| dir == bundle)
}

#[cfg(windows)]
fn listener_pid(port: u16) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    let exe = PathBuf::from(std::env::var_os("SystemRoot")?).join("System32/netstat.exe");
    let output = std::process::Command::new(exe)
        .args(["-ano", "-p", "tcp"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .ok()?;
    let endpoint = format!("127.0.0.1:{port}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|row| {
            // Match the listener's empty peer, not an established connection or a localized state label.
            let mut fields = row.split_whitespace();
            if fields.next()? != "TCP"
                || fields.next()? != endpoint
                || fields.next()? != "0.0.0.0:0"
            {
                return None;
            }
            fields.next_back()?.parse().ok()
        })
}

#[cfg(target_os = "macos")]
fn listener_pid(port: u16) -> Option<u32> {
    let output = std::process::Command::new("/usr/sbin/lsof")
        .args([
            "-nP",
            "-t",
            "-a",
            &format!("-iTCP@127.0.0.1:{port}"),
            "-sTCP:LISTEN",
        ])
        .output()
        .ok()?;
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn listener_pid(_: u16) -> Option<u32> {
    None
}
#[cfg(not(any(windows, target_os = "macos")))]
fn is_entry(_: &Path, _: &Path) -> bool {
    false
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn rejects_busy_port_and_checks_the_actual_local_listener() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(
            LocaleRelaunch::check_port(Path::new("Codex"), port),
            LocaleRelaunch::PortBusy
        );
        assert_eq!(listener_pid(port), Some(std::process::id()));
        assert_eq!(LocaleRelaunch::PortBusy.port(), None);
    }

    #[cfg(windows)]
    #[test]
    fn rejects_other_installs_and_the_bundled_cli() {
        let root = Path::new(r"C:\Packages\Codex");
        assert!(is_entry(root, &root.join("app/Codex.exe")));
        assert!(!is_entry(root, &root.join("app/resources/codex.exe")));
        assert!(!is_entry(
            root,
            Path::new(r"C:\Packages\Codex2\app\Codex.exe")
        ));
    }
}
