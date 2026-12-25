//! The GUI and --launch-codex use the same headless Manager child. The parent
//! owns the launch lock through the startup acknowledgement. Each subsequent
//! Skydive launch takes its own lock and re-checks the saved installation.
use std::{
    io::{self, BufRead, Read, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    thread,
};

use codex_win_engine::{
    skydive::controls::{Activation, Session},
    InstalledWindowsCodex, LaunchOptions,
};

use super::{
    oplock::{OperationError, OperationKind, OperationManager},
    paths, settings_store, win_update,
};
use crate::{domain::settings::AppSettings, errors::AppError};

pub(crate) const MODE: &str = "--portable-skydive-controls";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Expectation {
    path: String,
    version: String,
    theme_port: Option<u16>,
}

fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("Skydive: {error}"))
}

pub(super) fn launch(app: &InstalledWindowsCodex, theme_port: Option<u16>) -> Result<(), AppError> {
    let mut helper = Command::new(std::env::current_exe().map_err(internal)?)
        .arg(MODE)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(internal)?;
    let expected = Expectation {
        path: app.path.clone(),
        version: app.version.clone(),
        theme_port,
    };
    let mut input = helper
        .stdin
        .take()
        .ok_or_else(|| internal("missing request pipe"))?;
    let mut request = serde_json::to_vec(&expected).map_err(internal)?;
    request.push(b'\n');
    if request.len() > 4096 {
        return Err(internal("launch request too large"));
    }
    input.write_all(&request).map_err(internal)?;
    let line = Session::wait_for_startup(&mut helper).map_err(internal)?;
    drop(input);
    match serde_json::from_slice::<Result<(), String>>(&line) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(AppError::Engine(reason)),
        Err(_) => Err(internal("launcher exited without acknowledging startup")),
    }
}

fn settings(expected: &Expectation) -> Result<AppSettings, AppError> {
    let saved = settings_store::AppSettings::load();
    if !saved.portable_skydive_controls
        || !paths::uses_production_data_dir()
        // Trying on a theme precedes saving it. Only the theme service's
        // fixed port is valid, even for that first preview.
        || expected.theme_port.is_some_and(|port| port != super::codex_theme::THEME_CDP_PORT)
    {
        return Err(AppError::UnsupportedPlatform);
    }
    let mut settings = AppSettings::new(String::new(), String::new());
    saved.apply_launch_preferences(&mut settings);
    Ok(settings)
}

fn begin() -> Result<(Activation, Expectation), AppError> {
    if !Session::launched_by_manager() {
        return Err(AppError::UnsupportedPlatform);
    }
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(4096)
        .read_until(b'\n', &mut request)
        .map_err(internal)?;
    if !request.ends_with(b"\n") {
        return Err(internal("incomplete launch request"));
    }
    let expected: Expectation = serde_json::from_slice(&request).map_err(internal)?;
    let settings = settings(&expected)?;
    let installation = win_update::win_install_status(&settings);
    win_update::skydive_root(&installation, &expected.path, &expected.version)?;
    let app = installation
        .installed
        .ok_or(AppError::UnsupportedPlatform)?;
    let options = LaunchOptions {
        disable_codex_self_updates: settings.disable_codex_self_updates,
        remote_debugging_port: expected.theme_port,
        additional_arguments: &settings.codex_launch_arguments,
        additional_environment: &settings.codex_launch_environment,
    };
    Session::launch(&app, options)
        .map(|activation| (activation, expected))
        .map_err(|error| AppError::Engine(error.to_string()))
}

fn open(expected: &Expectation, before_open: &dyn Fn() -> bool) -> Result<(), AppError> {
    let dir = paths::data_dir().ok_or(AppError::UnsupportedPlatform)?;
    let operations = OperationManager::new(dir.join("operation.lock"));
    // A click queued during startup may beat the parent releasing the
    // launch lock after our acknowledgement. Never bypass that lock.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let _guard = loop {
        match operations.begin(OperationKind::LaunchSkydive) {
            Err(OperationError::BusyOtherProcess)
                if std::time::Instant::now() < deadline && before_open() =>
            {
                thread::sleep(std::time::Duration::from_millis(100));
            }
            result => break result?,
        }
    };
    let settings = settings(expected)?;
    let root = win_update::skydive_root(
        &win_update::win_install_status(&settings),
        &expected.path,
        &expected.version,
    )?;
    use codex_win_engine::skydive::{self, LaunchError};
    let result = skydive::controls::start(
        &root,
        paths::codex_home_dir(),
        &settings.codex_launch_environment,
        before_open,
    );
    // A failed activation can leave the same journal as a successful one.
    // Recover under the operation lock, retaining the actual launch result.
    if result.is_err()
        && (skydive::recover().is_err() || !matches!(skydive::recovery_pending(), Ok(false)))
    {
        thread::spawn(|| {
            warning("Skydive 的临时环境变量可能尚未清理。请重新打开 Codex App Manager 重试清理。")
        });
    }
    match result {
        Err(LaunchError::PendingCleanup) => Ok(()),
        other => other.map_err(Into::into),
    }
}

fn warning(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "Codex App Manager\0".encode_utf16().collect();
    // SAFETY: both nul-terminated buffers live through this synchronous call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_ICONWARNING,
        )
    };
}

pub(crate) fn serve() {
    let result = begin();
    let status = result.as_ref().map(|_| ()).map_err(|e| e.to_string());
    {
        let mut reply = io::stdout().lock();
        if serde_json::to_writer(&mut reply, &status).is_err()
            || reply.write_all(b"\n").is_err()
            || reply.flush().is_err()
        {
            return;
        }
    }
    match result {
        Ok((Activation::Connected(session), expected)) => {
            session.run(|check| open(&expected, check).is_ok());
        }
        Ok((Activation::Unavailable, _)) => {
            // The helper is a separate executable. A forgotten modal must
            // not keep it running and block a later Manager update.
            let (done, closed) = std::sync::mpsc::channel();
            thread::spawn(move || {
                warning("Codex 已打开，但原图标连接失败。请从 Manager 首页打开 Skydive。");
                let _ = done.send(());
            });
            let _ = closed.recv_timeout(std::time::Duration::from_secs(15));
        }
        Ok((Activation::Existing, _)) | Err(_) => {}
    }
}
