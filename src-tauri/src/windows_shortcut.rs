//! Start-menu launches with renderer customization run in the persistent manager
//! so the same locale service continues localizing newly opened Codex windows.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Manager;

use crate::app::{oplock, paths, settings_store};
use crate::errors::AppError;

const CUSTOMIZED_LAUNCH: &str = "--launch-customized-codex";
static BACKGROUND_START: AtomicBool = AtomicBool::new(false);
static STARTUP_READY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

pub(super) fn finish_startup(app: &tauri::AppHandle) {
    STARTUP_READY.add_permits(1);
    dispatch_if_requested(app, std::env::args_os());
}

pub(super) fn request_manager_window() {
    BACKGROUND_START.store(false, Ordering::Release);
}

pub(super) fn defer_initial_reveal(reason: &str) -> bool {
    if matches!(reason, "frontend-ready" | "webview-safety-gate") {
        return BACKGROUND_START.load(Ordering::Acquire);
    }
    request_manager_window();
    false
}

fn show_launch_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
    let text: Vec<u16> = format!("Codex 启动失败：{message}")
        .encode_utf16()
        .chain([0])
        .collect();
    let caption: Vec<u16> = crate::app::brand::PRODUCT_NAME
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_ICONERROR,
        );
    }
}

pub(super) fn handle_cli() -> bool {
    match std::env::args_os().nth(1).as_deref() {
        Some(arg) if arg == CUSTOMIZED_LAUNCH => {
            BACKGROUND_START.store(true, Ordering::Release);
            false
        }
        Some(arg) if arg == "--launch-codex" => {
            if let Err(error) = launch_or_forward() {
                show_launch_error(&error.to_string());
            }
            true
        }
        _ => false,
    }
}

fn launch_or_forward() -> Result<(), AppError> {
    let root =
        paths::data_dir().ok_or_else(|| AppError::Internal("无法定位管理器数据目录".into()))?;
    let operations = oplock::OperationManager::new(root.join("operation.lock"));
    let guard = operations.begin(oplock::OperationKind::Adopt)?;
    let saved = settings_store::AppSettings::load();
    if saved.has_codex_customization() {
        // The single-instance plugin forwards argv but not environment. Carry the
        // initiating profile so an isolated manager can never launch another profile.
        let home = paths::codex_home_dir()
            .ok_or_else(|| AppError::Internal("无法定位 Codex 配置目录".into()))?;
        let exe = std::env::current_exe().map_err(|e| AppError::Internal(e.to_string()))?;
        drop(guard);
        std::process::Command::new(exe)
            .arg(CUSTOMIZED_LAUNCH)
            .arg(root)
            .arg(home)
            .spawn()
            .map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok(());
    }
    let settings = crate::commands::windows_launch_settings(
        &saved,
        crate::domain::settings::AppSettings::new(String::new(), String::new()),
    );
    crate::app::win_update::launch_codex(&settings)
}

fn matches_profile(requested: Option<&Path>, current: Option<&Path>) -> bool {
    requested
        .zip(current)
        .is_some_and(|(a, b)| codex_win_engine::same_windows_path(a, b))
}

pub(super) fn dispatch_if_requested(
    app: &tauri::AppHandle,
    argv: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> bool {
    let mut args = argv.into_iter().skip(1);
    if !args
        .next()
        .is_some_and(|arg| arg.as_ref() == CUSTOMIZED_LAUNCH)
    {
        return false;
    }
    let root = args.next().map(|value| PathBuf::from(value.as_ref()));
    let home = args.next().map(|value| PathBuf::from(value.as_ref()));
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = async {
            if !matches_profile(root.as_deref(), paths::data_dir().as_deref())
                || !matches_profile(home.as_deref(), paths::codex_home_dir().as_deref())
            {
                return Err("当前运行的管理器使用其他配置目录，请先退出该实例后重试".to_owned());
            }
            // A second instance can activate the manager before its recovery worker
            // finishes restoring a theme transaction or staged installation.
            drop(
                STARTUP_READY
                    .acquire()
                    .await
                    .expect("startup semaphore is never closed"),
            );
            let state = app.state::<crate::state::ManagerState>();
            let _guard = state
                .operations
                .begin(oplock::OperationKind::Adopt)
                .map_err(|e| e.to_string())?;
            crate::commands::launch_windows_from_settings(&app, &state, true)
                .await
                .map_err(|e| e.message)
        }
        .await;
        if let Err(message) = result {
            log::warn!("Codex shortcut launch failed: {message}");
            tauri::async_runtime::spawn_blocking(move || show_launch_error(&message));
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_shortcuts_require_the_same_profile() {
        let prod = Some(Path::new(r"C:\Users\tester\.codex"));
        let isolated = Some(Path::new(r"C:\isolated\codex"));
        assert!(matches_profile(prod, prod));
        assert!(!matches_profile(prod, isolated));
        assert!(!matches_profile(None, None));
    }
}
