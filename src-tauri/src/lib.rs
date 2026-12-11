pub mod adapters;
pub mod app;
pub mod commands;
pub mod domain;
pub mod errors;

mod state;
#[cfg(target_os = "windows")]
mod windows_shortcut;

#[cfg(test)]
#[path = "../../crates/test-support/zip.rs"]
mod zip_test;

use std::sync::atomic::Ordering;

use tauri::webview::PageLoadEvent;
use tauri::{Emitter, Manager, RunEvent, UserAttentionType, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::app::op_phase::QuitPolicy;
use crate::app::shell::{
    FrontendFailureResult, FrontendReadyResult, FrontendToken, NativeLocale, ShellDispatch,
    ShellEvent, PRODUCT_NAME,
};

const FRONTEND_READY_GLOBAL: &str = "__CAM_FRONTEND_READY__";
const FRONTEND_READY_EVENT: &str = "cam:frontend-readiness";

/// The "ask before closing" setting, read fresh from disk so a toggle in
/// Settings takes effect immediately (no restart).
fn confirm_close_enabled() -> bool {
    crate::app::settings_store::AppSettings::load().confirm_close
}

/// Unified quit/close policy: phase-aware + confirm_close setting.
///
/// When `confirmed` is true, the operation manager linearizes cancellation and
/// force-exit preparation with the active phase before allowing the process to
/// terminate. This is shared by the renderer and native-fallback confirmation
/// paths so neither can race a worker entering `Committing`.
fn prepare_quit_policy_for(app: &tauri::AppHandle, confirmed: bool) -> QuitPolicy {
    let state = app.state::<state::ManagerState>();
    let force = state.force_quit.load(Ordering::SeqCst);
    if force {
        return QuitPolicy::Allow;
    }
    state
        .operations
        .prepare_quit(confirm_close_enabled(), confirmed, || {
            // Arm both platform latches while the operation phase mutex is still
            // held. Only the active platform has work; the other store is harmless.
            let _ = crate::app::mac_update::cancel_macos_download();
            let _ = crate::app::win_update::cancel_windows_download();
            state.force_quit.store(true, Ordering::SeqCst);
        })
}

fn quit_policy_for(app: &tauri::AppHandle) -> QuitPolicy {
    prepare_quit_policy_for(app, false)
}

fn confirmed_quit_policy_for(app: &tauri::AppHandle) -> QuitPolicy {
    prepare_quit_policy_for(app, true)
}

fn minimize_to_tray_enabled() -> bool {
    crate::app::settings_store::AppSettings::load().minimize_to_tray
}

fn hide_main_window(app: &tauri::AppHandle, reason: &str) {
    let Some(window) = app.get_webview_window("main") else {
        log::error!("main window hide failed reason={reason} error=window-missing");
        return;
    };
    if let Err(error) = window.hide() {
        log::warn!("main window hide failed reason={reason} error={error}");
    } else {
        log::info!("main window hidden reason={reason}");
    }
}

/// Apply a quit policy decision for window/menu/exit paths.
/// Returns `true` when the caller should proceed to exit.
fn apply_quit_policy(app: &tauri::AppHandle, policy: &QuitPolicy) -> bool {
    match policy {
        QuitPolicy::Allow => true,
        QuitPolicy::Confirm => {
            dispatch_shell_event(app, ShellEvent::ConfirmQuit);
            false
        }
        QuitPolicy::Block {
            phase,
            reason_code,
            reason,
            kind,
        } => {
            log::warn!(
                "quit blocked phase={} reason_code={reason_code} kind={:?} reason={reason}",
                phase.as_str(),
                kind
            );
            dispatch_shell_event(app, ShellEvent::QuitBlocked(policy.clone()));
            false
        }
    }
}

fn request_main_window_attention(app: &tauri::AppHandle, reason: &str) {
    let Some(window) = app.get_webview_window("main") else {
        log::error!("main window unavailable reason={reason}");
        return;
    };
    match window.request_user_attention(Some(UserAttentionType::Informational)) {
        Ok(()) => log::info!("main window requested user attention reason={reason}"),
        Err(error) => {
            log::warn!("main window request-attention failed reason={reason} error={error}")
        }
    }
}

fn restore_main_window(app: &tauri::AppHandle, reason: &str) {
    #[cfg(target_os = "windows")]
    if windows_shortcut::defer_initial_reveal(reason) {
        return;
    }
    #[cfg(target_os = "windows")]
    if !app
        .state::<state::ManagerState>()
        .webview_safe_to_show
        .load(Ordering::SeqCst)
    {
        log::info!("main window restore deferred reason={reason} WebView2 safety gate incomplete");
        return;
    }

    let Some(window) = app.get_webview_window("main") else {
        log::error!("main window restore failed reason={reason} error=window-missing");
        return;
    };

    let mut failed = false;
    for (step, result) in [
        ("unminimize", window.unminimize()),
        ("show", window.show()),
        ("focus", window.set_focus()),
    ] {
        if let Err(error) = result {
            failed = true;
            log::warn!("main window restore step failed reason={reason} step={step} error={error}");
        }
    }

    let focused = match window.is_focused() {
        Ok(focused) => focused,
        Err(error) => {
            failed = true;
            log::warn!("main window focus probe failed reason={reason} error={error}");
            false
        }
    };
    let degraded = failed || !focused;
    if degraded {
        request_main_window_attention(app, reason);
    }
    log::info!("main window restored reason={reason} focused={focused} degraded={degraded}");
}

fn emit_shell_event(app: &tauri::AppHandle, event: &ShellEvent) {
    let result = match event {
        ShellEvent::ConfirmQuit => app.emit("app://confirm-quit", ()),
        ShellEvent::QuitBlocked(policy) => app.emit("app://quit-blocked", policy),
    };
    match result {
        Ok(()) => log::info!("shell event emitted kind={}", event.kind()),
        Err(error) => {
            log::warn!(
                "shell event emit failed kind={} error={error}",
                event.kind()
            );
            request_main_window_attention(app, "shell-event-emit-failed");
        }
    }
}

pub(crate) fn exit_after_confirm(app: &tauri::AppHandle) {
    let _ = codex_mac_engine::cancel_active_download();
    let _ = codex_win_engine::cancel_active_download();
    app.state::<state::ManagerState>()
        .force_quit
        .store(true, Ordering::SeqCst);
    app.exit(0);
}

fn native_confirm_allows_exit(policy: &QuitPolicy) -> bool {
    !matches!(policy, QuitPolicy::Block { .. })
}

fn finish_native_shell_dialog(app: tauri::AppHandle) {
    let next = app
        .state::<state::ManagerState>()
        .frontend
        .native_dialog_finished();
    if let Some(event) = next {
        show_native_shell_event(app, event);
    }
}

fn show_native_shell_event(app: tauri::AppHandle, event: ShellEvent) {
    let kind = event.kind();
    log::warn!("shell event using native fallback kind={kind}");
    restore_main_window(&app, "native-shell-fallback");

    match event {
        ShellEvent::ConfirmQuit => {
            let mut dialog = app
                .dialog()
                .message(format!(
                    "The interface is not responding. Quit {PRODUCT_NAME} safely?\n\n\
                     界面没有响应。是否安全退出 {PRODUCT_NAME}？"
                ))
                .title(PRODUCT_NAME)
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Quit / 退出".to_string(),
                    "Keep Open / 保持打开".to_string(),
                ));
            if let Some(window) = app.get_webview_window("main") {
                dialog = dialog.parent(&window);
            }
            dialog.show(move |confirmed| {
                if confirmed {
                    let policy = confirmed_quit_policy_for(&app);
                    if !native_confirm_allows_exit(&policy) {
                        log::warn!("native quit confirmation recheck blocked policy={policy:?}");
                        dispatch_shell_event(&app, ShellEvent::QuitBlocked(policy));
                    } else {
                        log::info!("native quit confirmation accepted");
                        exit_after_confirm(&app);
                        return;
                    }
                } else {
                    log::info!("native quit confirmation cancelled");
                }
                finish_native_shell_dialog(app);
            });
        }
        ShellEvent::QuitBlocked(policy) => {
            let reason = match &policy {
                QuitPolicy::Block { reason, .. } => reason.as_str(),
                _ => "A protected operation is still active.",
            };
            let mut dialog = app
                .dialog()
                .message(format!(
                    "{PRODUCT_NAME} must stay open until the protected step finishes.\n\
                     {reason}\n\n受保护步骤完成前，{PRODUCT_NAME} 必须保持打开。"
                ))
                .title(PRODUCT_NAME)
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCustom("OK / 知道了".to_string()));
            if let Some(window) = app.get_webview_window("main") {
                dialog = dialog.parent(&window);
            }
            dialog.show(move |_| finish_native_shell_dialog(app));
        }
    }
}

pub(crate) fn dispatch_shell_event(app: &tauri::AppHandle, event: ShellEvent) {
    let kind = event.kind();
    match app.state::<state::ManagerState>().frontend.route(event) {
        ShellDispatch::Emit(event) => emit_shell_event(app, &event),
        ShellDispatch::Native(event) => show_native_shell_event(app.clone(), event),
        ShellDispatch::Queued { pending } => {
            log::info!("shell event queued kind={kind} pending={pending} frontend_ready=false");
            request_main_window_attention(app, "shell-event-queued");
        }
    }
}

/// The bundled custom-protocol scheme differs by platform. Windows uses the
/// HTTP(S) compatibility origin selected by `useHttpsScheme`; desktop WebKit
/// uses the `tauri:` origin. Keep this decision next to the navigation gate so
/// a future config change cannot silently widen the allowlist.
fn bundled_app_scheme(use_https_scheme: bool) -> &'static str {
    #[cfg(target_os = "windows")]
    {
        if use_https_scheme {
            "https"
        } else {
            "http"
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = use_https_scheme;
        "tauri"
    }
}

/// Only the exact bundled app origin may replace the top-level document.
/// External links already go through the validated `open_url` command and
/// system shell.
fn is_allowed_app_navigation(url: &url::Url, allow_dev_server: bool, bundled_scheme: &str) -> bool {
    let expected_host = if bundled_scheme == "tauri" {
        "localhost"
    } else {
        "tauri.localhost"
    };
    let expected_port = match bundled_scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    let bundled_origin = url.scheme() == bundled_scheme
        && url.host_str() == Some(expected_host)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == expected_port;
    if bundled_origin {
        return true;
    }

    allow_dev_server
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1") | Some("localhost"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(1420)
}

#[cfg(any(target_os = "windows", test))]
fn browser_accelerators_enabled(is_dev: bool) -> bool {
    is_dev
}

fn initial_main_window_visibility(
    configured_visible: bool,
    is_windows: bool,
    is_dev: bool,
) -> bool {
    configured_visible && (!is_windows || is_dev)
}

#[cfg(target_os = "windows")]
fn show_windows_startup_error(detail: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    let title: Vec<u16> = format!("{PRODUCT_NAME} startup error\0")
        .encode_utf16()
        .collect();
    let body: Vec<u16> = format!(
        "The secure Windows interface could not be initialized. The app will close.\n\n{detail}\0"
    )
    .encode_utf16()
    .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(target_os = "windows")]
fn abort_for_unsafe_windows_webview(app: &tauri::AppHandle, detail: &str) {
    log::error!("WebView2 release safety gate failed: {detail}");
    let state = app.state::<state::ManagerState>();
    state.webview_gate_failed.store(true, Ordering::SeqCst);
    show_windows_startup_error(detail);
    state.force_quit.store(true, Ordering::SeqCst);
    app.exit(1);
}

/// WebView2 handles browser accelerators before DOM `keydown`, so renderer
/// `preventDefault()` cannot stop Ctrl+P, Ctrl+R or F5. Disable that native
/// layer in release while retaining Tauri's built-in shortcuts for `tauri dev`.
#[cfg(target_os = "windows")]
fn configure_windows_browser_accelerators(
    app: &tauri::App,
    window: &tauri::WebviewWindow<tauri::Wry>,
    enabled: bool,
) -> tauri::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3;
    use windows_core::Interface;

    if enabled {
        return Ok(());
    }

    let label = window.label().to_string();
    let callback_label = label.clone();
    let app_handle = app.handle().clone();
    let callback_result = window.with_webview(move |platform_webview| {
        let result = unsafe {
            (|| -> windows_core::Result<()> {
                let webview = platform_webview.controller().CoreWebView2()?;
                let settings = webview.Settings()?;
                let settings3 = settings.cast::<ICoreWebView2Settings3>()?;
                settings3.SetAreBrowserAcceleratorKeysEnabled(false)
            })()
        };
        match result {
            Ok(()) => {
                let frontend_presentable = {
                    let state = app_handle.state::<state::ManagerState>();
                    state.webview_safe_to_show.store(true, Ordering::SeqCst);
                    state.frontend.can_present_window()
                };
                if frontend_presentable {
                    restore_main_window(&app_handle, "webview-safety-gate");
                    log::info!(
                        "disabled native WebView2 browser accelerators and opened window={callback_label}"
                    );
                } else {
                    log::info!(
                        "disabled native WebView2 browser accelerators window={callback_label}; waiting for frontend readiness"
                    );
                }
            }
            Err(error) => abort_for_unsafe_windows_webview(
                &app_handle,
                &format!(
                    "failed to disable browser accelerators window={callback_label}: {error}"
                ),
            ),
        }
    });
    if let Err(error) = callback_result {
        let detail = format!("failed to schedule WebView2 safety gate window={label}: {error}");
        log::error!("{detail}");
        show_windows_startup_error(&detail);
        return Err(error);
    }
    Ok(())
}

/// Build the configured main window ourselves so the native webview receives
/// navigation and new-window handlers before its first document is loaded.
fn build_main_window(app: &tauri::App) -> tauri::Result<()> {
    let mut config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .ok_or_else(|| {
            tauri::Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing main window config",
            ))
        })?
        .clone();

    config.visible =
        initial_main_window_visibility(config.visible, cfg!(target_os = "windows"), cfg!(dev));

    let bundled_scheme = bundled_app_scheme(config.use_https_scheme);
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)?
        .on_navigation(move |url| {
            // `cfg(dev)` is emitted by Tauri itself and remains true for the
            // supported `tauri dev --release` mode. `debug_assertions` does not.
            let allowed = is_allowed_app_navigation(url, cfg!(dev), bundled_scheme);
            if !allowed {
                log::warn!(
                    "blocked top-level webview navigation scheme={} host={}",
                    url.scheme(),
                    url.host_str().unwrap_or("<none>")
                );
            }
            allowed
        })
        .on_new_window(|url, _features| {
            log::warn!(
                "blocked webview new-window request scheme={} host={}",
                url.scheme(),
                url.host_str().unwrap_or("<none>")
            );
            tauri::webview::NewWindowResponse::Deny
        })
        .build()?;
    #[cfg(target_os = "windows")]
    configure_windows_browser_accelerators(app, &window, browser_accelerators_enabled(cfg!(dev)))?;
    crate::app::window_mode::apply_window_mode(
        app.handle(),
        crate::app::window_mode::INITIAL_WINDOW_MODE,
        None,
        None,
    )
    .map_err(|error| {
        tauri::Error::Io(std::io::Error::other(format!(
            "failed to establish initial window mode: {error}"
        )))
    })?;
    #[cfg(not(target_os = "windows"))]
    let _ = window;
    Ok(())
}

/// macOS routes Cmd+Q through the app-menu Quit item, which terminates *below*
/// the RunEvent loop (so ExitRequested can't hold it). Replace the default menu
/// with one whose Quit item is ours — its activation lands in `on_menu_event`
/// where we can confirm first. The Edit submenu is preserved so the standard
/// copy/paste/select-all shortcuts keep working in text fields.
#[cfg(target_os = "macos")]
fn install_macos_menu(app: &tauri::AppHandle, locale: NativeLocale) -> tauri::Result<()> {
    use tauri::menu::{AboutMetadata, MenuBuilder, MenuItemBuilder, SubmenuBuilder};

    let copy = locale.menu();
    let about = copy.about_product();
    let hide = copy.hide_product();
    let quit_label = copy.quit_product();
    let metadata = AboutMetadata {
        name: Some(PRODUCT_NAME.to_string()),
        version: Some(app.package_info().version.to_string()),
        short_version: Some(app.package_info().version.to_string()),
        copyright: app.config().bundle.copyright.clone(),
        ..AboutMetadata::default()
    };
    let quit = MenuItemBuilder::with_id("cam-quit", &quit_label)
        .accelerator("Cmd+Q")
        .build(app)?;
    let minimize = MenuItemBuilder::with_id("cam-minimize", copy.minimize)
        .accelerator("Cmd+M")
        .build(app)?;
    let close = MenuItemBuilder::with_id("cam-close", copy.close_window)
        .accelerator("Cmd+W")
        .build(app)?;
    let app_menu = SubmenuBuilder::new(app, PRODUCT_NAME)
        .about_with_text(&about, Some(metadata))
        .separator()
        .services_with_text(copy.services)
        .separator()
        .hide_with_text(&hide)
        .hide_others_with_text(copy.hide_others)
        .show_all_with_text(copy.show_all)
        .separator()
        .item(&quit)
        .build()?;
    let edit_menu = SubmenuBuilder::new(app, copy.edit)
        .undo_with_text(copy.undo)
        .redo_with_text(copy.redo)
        .separator()
        .cut_with_text(copy.cut)
        .copy_with_text(copy.copy)
        .paste_with_text(copy.paste)
        .select_all_with_text(copy.select_all)
        .build()?;
    let window_menu = SubmenuBuilder::new(app, copy.window)
        .items(&[&minimize, &close])
        .build()?;
    let menu = MenuBuilder::new(app)
        .items(&[&app_menu, &edit_menu, &window_menu])
        .build()?;
    app.set_menu(menu)?;
    log::info!(
        "native menu installed lang={} product={} about_version={}",
        locale.code(),
        PRODUCT_NAME,
        app.package_info().version
    );
    Ok(())
}

/// Create the resident tray entry used when closing the main window is
/// configured to minimize it. The icon remains available when the setting is
/// disabled so users can still restore the window or explicitly quit.
fn install_tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let copy = NativeLocale::En.menu();
    let show = MenuItem::with_id(app, "cam-tray-show", copy.tray_show_product(), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "cam-tray-quit", copy.tray_quit_product(), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    let icon = app.default_window_icon().cloned().ok_or_else(|| {
        tauri::Error::InvalidIcon(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "default application icon is unavailable",
        ))
    })?;

    TrayIconBuilder::with_id("cam-tray")
        .icon(icon)
        .tooltip(PRODUCT_NAME)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().0.as_str() {
            "cam-tray-show" => restore_main_window(app, "tray-menu-show"),
            "cam-tray-quit" => {
                restore_main_window(app, "tray-menu-quit");
                let policy = quit_policy_for(app);
                if apply_quit_policy(app, &policy) {
                    app.exit(0);
                }
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                restore_main_window(tray.app_handle(), "tray-click");
            }
        })
        .build(app)?;
    Ok(())
}

fn update_tray_menu(app: &tauri::AppHandle, locale: NativeLocale) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};

    let Some(tray) = app.tray_by_id("cam-tray") else {
        log::warn!("tray menu update skipped: tray icon cam-tray is unavailable");
        return Ok(());
    };
    let copy = locale.menu();
    let show = MenuItem::with_id(app, "cam-tray-show", copy.tray_show_product(), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "cam-tray-quit", copy.tray_quit_product(), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    tray.set_menu(Some(menu))
}

/// The frontend calls this only after both quit listeners are registered.
/// The first handshake reveals the initially hidden window and drains any
/// close/quit decisions queued during WebView startup. Later calls only update
/// the native menu when the user changes the application language.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PackagedAlignmentSmokeContext {
    run_id: String,
    alignment: bool,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PackagedAlignmentSmokeResult {
    schema_version: u8,
    run_id: String,
    status: String,
    message: Option<String>,
}

fn packaged_alignment_smoke_context(
    run_id: Option<String>,
    codex_home: Option<std::path::PathBuf>,
) -> Option<PackagedAlignmentSmokeContext> {
    codex_home?;
    Some(PackagedAlignmentSmokeContext {
        run_id: run_id?,
        alignment: true,
    })
}

fn packaged_alignment_smoke_result_document(
    run_id: &str,
    status: &str,
    message: Option<String>,
) -> Result<Vec<u8>, String> {
    if !matches!(status, "passed" | "failed") {
        return Err("invalid packaged alignment smoke status".to_string());
    }
    let message = message.map(|value| value.chars().take(1024).collect());
    serde_json::to_vec(&PackagedAlignmentSmokeResult {
        schema_version: 1,
        run_id: run_id.to_string(),
        status: status.to_string(),
        message,
    })
    .map_err(|_| "failed to serialize packaged alignment smoke result".to_string())
}

#[tauri::command]
fn record_packaged_alignment_smoke_result(
    run_id: String,
    status: String,
    message: Option<String>,
) -> Result<(), String> {
    let path = crate::app::paths::packaged_smoke_result_path(&run_id)
        .ok_or_else(|| "packaged alignment smoke environment is not valid".to_string())?;
    let document = packaged_alignment_smoke_result_document(&run_id, &status, message)?;
    crate::app::atomic_file::write_atomic(&path, &document)
        .map_err(|_| "failed to persist packaged alignment smoke result".to_string())
}

#[tauri::command]
fn frontend_ready(
    app: tauri::AppHandle,
    state: tauri::State<'_, state::ManagerState>,
    lang: String,
    generation: u64,
    token: String,
) -> Result<Option<PackagedAlignmentSmokeContext>, String> {
    let ready = match state.frontend.mark_ready(generation, &token) {
        FrontendReadyResult::Accepted(ready) => ready,
        FrontendReadyResult::Stale { current_generation } => {
            log::warn!(
                "stale frontend ready rejected lang={} generation={generation} current_generation={current_generation}",
                NativeLocale::from_tag(&lang).code()
            );
            return Err("stale frontend readiness token".to_string());
        }
    };
    let locale = NativeLocale::from_tag(&lang);
    if let Err(error) = update_tray_menu(&app, locale) {
        log::warn!(
            "tray menu update failed lang={} error={error}",
            locale.code()
        );
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = install_macos_menu(&app, locale) {
        log::warn!(
            "native menu update failed lang={} error={error}",
            locale.code()
        );
    }

    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window.set_title(PRODUCT_NAME) {
            log::warn!("main window title update failed error={error}");
        }
    } else {
        log::error!("frontend ready but main window is unavailable");
    }

    log::info!(
        "frontend ready lang={} generation={} first_ready={} degraded={} activation_pending={} pending_events={}",
        locale.code(),
        ready.generation,
        ready.first_ready,
        ready.degraded,
        ready.activation_pending,
        ready.pending.len()
    );
    if ready.first_ready {
        let reason = if ready.activation_pending {
            "frontend-ready-single-instance"
        } else {
            "frontend-ready"
        };
        restore_main_window(&app, reason);
    }
    for event in ready.pending {
        emit_shell_event(&app, &event);
    }
    Ok(packaged_alignment_smoke_context(
        crate::app::paths::packaged_smoke_run_id(),
        crate::app::paths::codex_home_dir(),
    ))
}

/// The dependency-light root crash surface calls this as soon as it replaces
/// the normal React tree. The document token keeps a delayed report from an old
/// renderer from forcing a newly loaded interface into native fallback mode.
#[tauri::command]
fn frontend_failed(
    app: tauri::AppHandle,
    state: tauri::State<'_, state::ManagerState>,
    generation: u64,
    token: String,
) -> Result<(), String> {
    let degraded = match state.frontend.mark_failed(generation, &token) {
        FrontendFailureResult::Accepted(degraded) => degraded,
        FrontendFailureResult::Stale { current_generation } => {
            log::warn!(
                "stale frontend failure rejected generation={generation} current_generation={current_generation}"
            );
            return Err("stale frontend failure token".to_string());
        }
    };
    log::error!(
        "frontend root failed; native shell fallback enabled generation={generation} activation_pending={} native_event_pending={}",
        degraded.activation_pending,
        degraded.next_native_event.is_some()
    );
    restore_main_window(&app, "frontend-root-failed");
    if degraded.activation_pending {
        restore_main_window(&app, "frontend-root-failed-single-instance");
    }
    if let Some(event) = degraded.next_native_event {
        show_native_shell_event(app, event);
    }
    Ok(())
}

fn frontend_token_script(readiness: &FrontendToken) -> String {
    let encoded = serde_json::to_string(&serde_json::json!({
        "generation": readiness.generation,
        "token": readiness.token,
    }))
    .expect("frontend readiness is JSON serializable");
    format!(
        "(() => {{ const readiness = Object.freeze({encoded}); \
         Object.defineProperty(window, '{FRONTEND_READY_GLOBAL}', \
         {{ value: readiness, configurable: true }}); \
         window.dispatchEvent(new CustomEvent('{FRONTEND_READY_EVENT}', \
         {{ detail: readiness }})); }})();"
    )
}

fn schedule_frontend_ready_fallback(app: tauri::AppHandle, generation: u64) {
    tauri::async_runtime::spawn_blocking(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let Some(degraded) = app
            .state::<state::ManagerState>()
            .frontend
            .mark_degraded(generation)
        else {
            return;
        };
        log::error!(
            "frontend readiness timed out after 10s; entering native degraded mode generation={} activation_pending={} native_event_pending={}",
            generation,
            degraded.activation_pending,
            degraded.next_native_event.is_some()
        );
        restore_main_window(&app, "frontend-ready-timeout");
        if degraded.activation_pending {
            restore_main_window(&app, "frontend-ready-timeout-single-instance");
        }
        if let Some(event) = degraded.next_native_event {
            show_native_shell_event(app, event);
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if let Some(exit_code) = app::alignment_elevation::run_helper_from_args(std::env::args_os()) {
        std::process::exit(exit_code);
    }
    #[cfg(target_os = "windows")]
    if windows_shortcut::handle_cli() {
        return;
    }
    run_tauri_app();
}

fn run_tauri_app() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            #[cfg(target_os = "windows")]
            if windows_shortcut::dispatch_if_requested(app, args.iter().map(std::ffi::OsStr::new)) {
                return;
            }
            log::info!(
                "single-instance activation requested args_count={} cwd_present={}",
                args.len(),
                !cwd.is_empty()
            );
            #[cfg(target_os = "windows")]
            windows_shortcut::request_manager_window();
            let frontend_ready = app
                .state::<state::ManagerState>()
                .frontend
                .request_activation();
            #[cfg(target_os = "windows")]
            if !app
                .state::<state::ManagerState>()
                .webview_safe_to_show
                .load(Ordering::SeqCst)
            {
                log::info!(
                    "single-instance activation queued WebView2 safety gate incomplete"
                );
                request_main_window_attention(app, "single-instance-webview-gated");
                return;
            }
            if frontend_ready {
                restore_main_window(app, "single-instance");
            } else {
                log::info!("single-instance activation queued frontend_ready=false");
                request_main_window_attention(app, "single-instance-queued");
            }
        }))
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        // Launch-at-login support. Off by default — the user opts in from
        // Settings; we only register the plugin so the toggle can flip it.
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .manage(state::ManagerState::new())
        .manage(app::image_reference::PendingDrop::default())
        .invoke_handler(|invoke| {
            // Desktop commands are available only to the local main window.
            if invoke.message.webview().label() != "main" {
                invoke.resolver.reject("Desktop commands require the main window");
                return true;
            }
            let dispatch: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
            frontend_ready,
            frontend_failed,
            record_packaged_alignment_smoke_result,
            commands::mac_plan_update,
            commands::mac_stage_update,
            commands::mac_perform_update,
            commands::mac_status,
            commands::mac_adopt,
            commands::mac_pick_existing_install,
            commands::mac_adopt_path,
            commands::mac_install,
            commands::historical_release_catalog,
            commands::historical_pick_local_package,
            commands::mac_install_historical_release,
            commands::mac_pause_download,
            commands::mac_cancel_download,
            commands::mac_discard_download,
            commands::mac_launch_codex,
            commands::mac_uninstall,
            commands::get_settings,
            commands::get_settings_strict,
            commands::set_settings,
            commands::api_config_session,
            commands::list_image_prompts,
            commands::load_image_prompt_cover,
            commands::image_studio_keys,
            commands::tomato_image_models,
            commands::generate_tomato_image,
            app::studio_image_save::save_studio_image,
            app::trae_install::desktop_product_installed,
            app::trae_install::install_desktop_product,
            app::trae_install::trae_cn_installed,
            app::trae_install::install_trae_cn,
            app::image_reference::read_dropped_image,
            app::image_reference::read_dropped_images,
            commands::api_config_login,
            commands::api_config_keys,
            commands::api_config_models,
            commands::api_config_traecode_models,
            commands::api_config_import_codex,
            commands::api_config_probe_traecode,
            commands::api_config_inspect_local,
            commands::api_config_import_traecode,
            commands::api_config_logout,
            commands::api_config_stop_opencodex,
            commands::api_config_import_ccs,
            commands::api_config_write_local,
            commands::api_config_restart_codex,
            commands::toolbox_alignment_scan,
            commands::toolbox_alignment_execute,
            commands::toolbox_alignment_restore,
            commands::toolbox_alignment_open_backup,
            commands::toolbox_alignment_restart,
            commands::toolbox_force_restart_codex,
            commands::toolbox_apply_codex_locale,
            commands::check_codex_launch_proxy,
            commands::get_config_health,
            commands::restore_config_backup,
            commands::reset_config,
            commands::retry_ancillary,
            commands::begin_operation,
            commands::arm_destructive,
            commands::end_operation,
            commands::get_operation_snapshot,
            commands::get_paused_operation_snapshot,
            commands::get_operation_completion,
            commands::confirm_quit,
            commands::win_default_install_root,
            commands::win_pick_install_dir,
            commands::win_set_install_root,
            commands::win_reset_install_root,
            commands::get_autostart,
            commands::set_autostart,
            app::codex_theme::legacy_appearance::legacy_appearance_preview,
            commands::set_window_mode,
            commands::open_url,
            commands::submission_platform_editors,
            app::submission_store::submission_workspace,
            app::submission_store::submission_save_draft,
            app::submission_store::submission_delete_draft,
            app::submission_store::submission_save_editor,
            app::submission_store::submission_delete_editor,
            app::submission_store::submission_import_editors,
            app::submission_store::submission_follow_up,
            app::submission_store::submission_retry_draft,
            app::submission_store::submission_retry_batch_draft,
            app::submission_store::submission_batch_snapshot,
            app::submission_store::submission_batch_progress,
            app::submission_mail::submission_mailbox_get,
            app::submission_mail::submission_mailbox_save,
            app::submission_mail::submission_mailbox_test,
            app::submission_mail::submission_mailbox_send_self_test,
            app::submission_mail::submission_mailbox_clear,
            app::submission_mail::submission_send,
            app::submission_mail::submission_active_batch,
            app::submission_mail::submission_batch_cancel,
            app::submission_mail::submission_batch_pause,
            app::submission_mail::submission_batch_resume,
            commands::win_plan_update,
            commands::win_stage_update,
            commands::win_auto_stage_update,
            commands::win_pause_download,
            commands::win_cancel_download,
            commands::win_discard_download,
            commands::win_status,
            commands::win_adopt,
            commands::win_pick_existing_install,
            commands::win_adopt_path,
            commands::win_launch_codex,
            commands::win_perform_update,
            commands::win_install_historical_release,
            commands::win_uninstall,
            commands::get_diagnostics,
            commands::write_clipboard_text,
            commands::get_host_architecture,
            commands::open_logs_dir,
            commands::open_codex_home,
            commands::log_frontend_error,
            ];
            dispatch(invoke)
        })
        .setup(|app| {
            crate::app::logging::install(app.handle())?;
            install_tray(app)?;
            build_main_window(app)?;
            #[cfg(target_os = "macos")]
            install_macos_menu(app.handle(), NativeLocale::En)?;
            log::info!(
                "{} v{} starting (os={}, arch={})",
                PRODUCT_NAME,
                app.package_info().version,
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            if let Some(run_id) = crate::app::paths::packaged_smoke_run_id() {
                log::info!("packaged smoke run id={run_id} data_dir_isolated=true");
            }
            if let Some(logs_dir) = crate::app::logging::logs_dir(app.handle()) {
                tauri::async_runtime::spawn_blocking(move || {
                    crate::app::logging::prune_old_logs(
                        &logs_dir,
                        crate::app::logging::KEEP_LOG_FILES,
                    );
                });
            }
            let operations = app.state::<state::ManagerState>().operations.clone();
            #[cfg(target_os = "windows")]
            let recovery_app = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                #[cfg(target_os = "windows")]
                loop {
                    match recovery_app
                        .state::<state::ManagerState>()
                        .webview_startup_gate()
                    {
                        state::WebviewStartupGate::Proceed => break,
                        state::WebviewStartupGate::Abort => {
                            log::warn!(
                                "startup recovery skipped after WebView2 safety gate failure"
                            );
                            return;
                        }
                        state::WebviewStartupGate::Wait => {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                    }
                }
                // Crash-safe install recovery MUST run before ordinary staging
                // cleanup so recovery materials (backup / staged new) are not
                // deleted out from under an incomplete swap.
                // Native theme transactions recover on the same schedule —
                // a crash mid config.toml mutation (or an unkept try-on left
                // hot-imported) must resolve before theme ops reopen.
                crate::app::codex_theme::recover_native_theme_on_startup();
                let recovery =
                    crate::app::install_tx::recover_pending_transactions(Some(&operations));
                if recovery.failed > 0 || recovery.kept_manual > 0 {
                    log::warn!(
                        "install transaction recovery finished scanned={} continued={} rolled_back={} completed={} cleared={} kept_manual={} failed={}",
                        recovery.scanned,
                        recovery.continued,
                        recovery.rolled_back,
                        recovery.completed,
                        recovery.cleared,
                        recovery.kept_manual,
                        recovery.failed
                    );
                }
                let summary = crate::app::staging::cleanup_stale_staging(&operations);
                if summary.failed > 0 {
                    log::warn!(
                        "staging cleanup completed with failures scanned={} removed={} failed={}",
                        summary.scanned,
                        summary.removed,
                        summary.failed
                    );
                }
                #[cfg(target_os = "windows")]
                windows_shortcut::finish_startup(&recovery_app);
            });
            let health = app
                .state::<state::ManagerState>()
                .config_health
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            if !health.is_ok() {
                log::warn!(
                    "config health not ok: settings={} provenance={} unknown_source={:?} detail={:?}",
                    health.settings_status,
                    health.provenance_status,
                    health.unknown_source,
                    health.detail
                );
                let _ = app.emit("app://config-health", health);
            }
            Ok(())
        })
        .on_page_load(|webview, payload| {
            if webview.label() != "main" {
                return;
            }
            let app = webview.app_handle();
            match payload.event() {
                PageLoadEvent::Started => {
                    let load = app
                        .state::<state::ManagerState>()
                        .frontend
                        .mark_loading();
                    log::info!("frontend page loading generation={}", load.generation);
                    schedule_frontend_ready_fallback(app.clone(), load.generation);
                }
                PageLoadEvent::Finished => {
                    let token = app
                        .state::<state::ManagerState>()
                        .frontend
                        .current_token();
                    let Some(token) = token else {
                        log::error!("frontend page finished without a readiness token");
                        return;
                    };
                    match webview.eval(frontend_token_script(&token)) {
                        Ok(()) => log::info!(
                            "frontend readiness token injected generation={}",
                            token.generation
                        ),
                        Err(error) => log::error!(
                            "frontend readiness token injection failed generation={} error={error}",
                            token.generation
                        ),
                    }
                }
            }
        })
        // Our custom macOS Quit item lands here (Cmd+Q). Same phase-aware policy
        // as window close / ExitRequested.
        .on_menu_event(|app, event| {
            match event.id().0.as_str() {
                "cam-quit" => {
                    log::info!("menu quit requested id=cam-quit");
                    // App-menu Quit can be invoked after the window was hidden
                    // to the tray. Restore it before dispatching confirmation
                    // or blocked-quit events so the frontend can show them.
                    restore_main_window(app, "menu-quit");
                    let policy = quit_policy_for(app);
                    if apply_quit_policy(app, &policy) {
                        app.exit(0);
                    }
                }
                "cam-minimize" => {
                    log::info!("menu minimize requested id=cam-minimize");
                    if let Some(window) = app.get_webview_window("main") {
                        if let Err(error) = window.minimize() {
                            log::warn!("menu minimize failed error={error}");
                            request_main_window_attention(app, "menu-minimize-failed");
                        }
                    } else {
                        log::error!("menu minimize failed error=window-missing");
                    }
                }
                "cam-close" => {
                    log::info!("menu close requested id=cam-close");
                    if let Some(window) = app.get_webview_window("main") {
                        if let Err(error) = window.close() {
                            log::warn!("menu close failed error={error}");
                            request_main_window_attention(app, "menu-close-failed");
                        }
                    } else {
                        log::error!("menu close failed error=window-missing");
                    }
                }
                _ => {}
            }
        })
        // The window has no system chrome, so every window-close path — the
        // in-app ✕, Alt+F4, and the macOS window close — arrives here. When
        // minimize_to_tray is enabled, the close request hides the window and
        // keeps the process available through the tray. Otherwise the
        // phase-aware quit policy and confirm_close setting apply.
        .on_webview_event(|webview, event| {
            if let tauri::WebviewEvent::DragDrop(drop) = event {
                app::image_reference::register(webview.app_handle(), webview.label(), drop);
            }
        })
        .on_window_event(|window, event| {
            // Main-window lifecycle actions apply only to the main window.
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::DragDrop(drop) = event {
                app::image_reference::register(window.app_handle(), window.label(), drop);
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                log::info!("window close requested label={}", window.label());
                if minimize_to_tray_enabled() {
                    hide_main_window(app, "window-close-to-tray");
                    api.prevent_close();
                    return;
                }
                let policy = quit_policy_for(app);
                if apply_quit_policy(app, &policy) {
                    app.exit(0);
                } else {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| panic!("failed to build {PRODUCT_NAME}: {error}"))
        // Cmd+Q (and any other app-level quit) lands as ExitRequested rather than
        // a window CloseRequested — gate it with the same phase-aware policy.
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if matches!(&event, RunEvent::Reopen { .. }) {
                restore_main_window(app, "application-reopen");
            }
            if let RunEvent::ExitRequested { api, .. } = event {
                log::info!("application exit requested");
                let policy = quit_policy_for(app);
                if !matches!(&policy, QuitPolicy::Allow) {
                    restore_main_window(app, "application-quit-confirmation");
                }
                if !apply_quit_policy(app, &policy) {
                    api.prevent_exit();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{
        browser_accelerators_enabled, frontend_token_script, initial_main_window_visibility,
        is_allowed_app_navigation, native_confirm_allows_exit, packaged_alignment_smoke_context,
        packaged_alignment_smoke_result_document, FRONTEND_READY_EVENT, FRONTEND_READY_GLOBAL,
    };
    use crate::app::op_phase::{OperationPhase, QuitPolicy};
    use crate::app::shell::FrontendToken;

    #[test]
    fn readiness_token_script_uses_json_encoding_and_a_document_event() {
        let script = frontend_token_script(&FrontendToken {
            generation: 7,
            token: "token-'\\-value".to_string(),
        });
        assert!(script.contains(FRONTEND_READY_GLOBAL));
        assert!(script.contains(FRONTEND_READY_EVENT));
        assert!(script.contains(r#""generation":7"#));
        assert!(script.contains(r#"token-'\\-value"#));
        assert!(script.contains("configurable: true"));
        assert!(script.contains("Object.freeze"));
    }

    #[test]
    fn packaged_alignment_smoke_requires_both_validated_markers() {
        let context = packaged_alignment_smoke_context(
            Some("smoke-run".to_string()),
            Some(std::path::PathBuf::from("isolated-codex-home")),
        )
        .unwrap();
        assert_eq!(context.run_id, "smoke-run");
        assert!(context.alignment);
        assert!(packaged_alignment_smoke_context(None, Some("isolated".into())).is_none());
        assert!(packaged_alignment_smoke_context(Some("smoke-run".into()), None).is_none());
    }

    #[test]
    fn packaged_alignment_smoke_result_document_accepts_only_terminal_states() {
        let passed = packaged_alignment_smoke_result_document("smoke-run", "passed", None).unwrap();
        let passed: serde_json::Value = serde_json::from_slice(&passed).unwrap();
        assert_eq!(passed["schemaVersion"], 1);
        assert_eq!(passed["runId"], "smoke-run");
        assert_eq!(passed["status"], "passed");
        assert!(passed["message"].is_null());

        let failed = packaged_alignment_smoke_result_document(
            "smoke-run",
            "failed",
            Some("restore verification failed".into()),
        )
        .unwrap();
        let failed: serde_json::Value = serde_json::from_slice(&failed).unwrap();
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["message"], "restore verification failed");

        assert!(packaged_alignment_smoke_result_document("smoke-run", "pending", None).is_err());
    }

    #[test]
    fn native_confirmation_never_exits_a_protected_phase() {
        assert!(native_confirm_allows_exit(&QuitPolicy::Allow));
        assert!(native_confirm_allows_exit(&QuitPolicy::Confirm));
        assert!(!native_confirm_allows_exit(&QuitPolicy::Block {
            phase: OperationPhase::Committing,
            reason_code: "committing".to_string(),
            reason: "protected".to_string(),
            kind: Some("update".to_string()),
        }));
    }

    #[test]
    fn native_browser_accelerators_are_release_only_disabled() {
        assert!(!browser_accelerators_enabled(false));
        assert!(browser_accelerators_enabled(true));
    }

    #[test]
    fn windows_release_window_stays_hidden_until_the_native_gate_succeeds() {
        assert!(!initial_main_window_visibility(true, true, false));
        assert!(initial_main_window_visibility(true, true, true));
        assert!(initial_main_window_visibility(true, false, false));
        assert!(!initial_main_window_visibility(false, true, true));
    }

    #[test]
    fn navigation_policy_allows_only_the_selected_bundled_origin_in_release() {
        for allowed in ["tauri://localhost/", "tauri://localhost/assets/app.js"] {
            let url = url::Url::parse(allowed).unwrap();
            assert!(is_allowed_app_navigation(&url, false, "tauri"), "{allowed}");
        }

        for blocked in [
            "http://tauri.localhost/",
            "https://tauri.localhost/",
            "tauri://localhost:1420/",
            "tauri://user@localhost/",
            "https://github.com/Wangnov/Codex-App-Manager",
            "javascript:alert(1)",
            "data:text/html,boom",
            "file:///tmp/unsafe.html",
            "http://127.0.0.1:1420/",
        ] {
            let url = url::Url::parse(blocked).unwrap();
            assert!(
                !is_allowed_app_navigation(&url, false, "tauri"),
                "{blocked}"
            );
        }
    }

    #[test]
    fn navigation_policy_honors_the_configured_windows_scheme_and_port() {
        let http = url::Url::parse("http://tauri.localhost/assets/app.js").unwrap();
        let https = url::Url::parse("https://tauri.localhost/assets/app.js").unwrap();
        let alternate_port = url::Url::parse("http://tauri.localhost:1420/").unwrap();

        assert!(is_allowed_app_navigation(&http, false, "http"));
        assert!(!is_allowed_app_navigation(&https, false, "http"));
        assert!(!is_allowed_app_navigation(&alternate_port, false, "http"));
        assert!(is_allowed_app_navigation(&https, false, "https"));
        assert!(!is_allowed_app_navigation(&http, false, "https"));
    }

    #[test]
    fn navigation_policy_limits_development_to_the_configured_loopback_port() {
        assert!(is_allowed_app_navigation(
            &url::Url::parse("http://127.0.0.1:1420/").unwrap(),
            true,
            "tauri"
        ));
        assert!(is_allowed_app_navigation(
            &url::Url::parse("http://localhost:1420/src/main.tsx").unwrap(),
            true,
            "tauri"
        ));
        assert!(!is_allowed_app_navigation(
            &url::Url::parse("http://127.0.0.1:3000/").unwrap(),
            true,
            "tauri"
        ));
        assert!(!is_allowed_app_navigation(
            &url::Url::parse("https://example.com:1420/").unwrap(),
            true,
            "tauri"
        ));
    }
}
