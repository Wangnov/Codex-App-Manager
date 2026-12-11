//! Codex localization, process lifecycle, and recovery of legacy native appearance transactions.

#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use codex_theme_engine::daemon::{run_daemon, DaemonStatus, Directive, LocaleDirective};
use codex_theme_engine::locale::{
    build_zh_cn_payload, validate_runtime_report, LocaleRuntimeReport,
    CURRENT_LOCALE_REPORT_EXPRESSION,
};
use codex_theme_engine::native::{NativeSettingsSnapshot, NativeThemePaths};
use codex_theme_engine::native_hot;
use codex_theme_engine::transaction::{self, BeginInput, NativeTransaction, Phase};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex};

use crate::app::paths;
use crate::app::settings_store::AppSettings;
use crate::errors::AppError;

/// Fixed loopback CDP port. Deliberately not scanned-for (yet): the port only
/// exists while a themed Codex runs, and a collision surfaces as an explicit
/// error rather than a silent bind elsewhere the daemon wouldn't find.
pub const THEME_CDP_PORT: u16 = 9345;

/// Wait after Codex's PIDs disappear before touching config.toml — Codex
/// persists its in-memory config on exit *after* the process count reaches
/// zero (measured in the studio; writing earlier gets clobbered).
const CONFIG_SETTLE: Duration = Duration::from_secs(2);
#[cfg(any(target_os = "macos", target_os = "windows"))]
const QUIT_TIMEOUT_SECS: u64 = 30;
const CDP_WAIT: Duration = Duration::from_secs(45);

/// New native mutations are refused while an unresolved transaction's
/// evidence exists (SPEC §9: after recovery_required, no new transactions).
fn ensure_no_pending_tx() -> Result<(), AppError> {
    let root = tx_root()?;
    match transaction::pending_transaction(&root) {
        Ok(None) => Ok(()),
        Ok(Some(pending)) => Err(AppError::Engine(format!(
            "存在未完结的原生主题事务（txId={}，phase={:?}）——重启 Manager 可触发自动恢复，或手动检查 {}",
            pending.journal.tx_id,
            pending.journal.phase,
            pending.dir.display()
        ))),
        Err(error) => Err(AppError::Engine(error.to_string())),
    }
}

/// Best-effort preimage rollback for a transaction whose write may have
/// landed. Terminal outcome is journaled either way: `rolled_back` on
/// success, `recovery_required` (evidence kept) when the rollback itself
/// cannot be trusted.
fn rollback_tx_to_preimage(mut tx: NativeTransaction, paths: &NativeThemePaths, cause: &str) {
    let _ = tx.note_error(cause);
    let _ = tx.set_phase(Phase::RollingBack);
    let preimage = match tx.preimage_text() {
        Ok(text) => text,
        Err(error) => {
            let _ = tx.recovery_required(&format!("{cause}; 读取 preimage 失败: {error}"));
            return;
        }
    };
    if codex_theme_engine::native::sha256_hex(preimage.as_bytes()) != tx.preimage_sha256() {
        let _ = tx.recovery_required(&format!("{cause}; preimage 校验失败"));
        return;
    }
    match codex_theme_engine::native::write_config_atomic(paths, &preimage) {
        Ok(()) => {
            if let Err(error) = tx.rolled_back() {
                log::warn!("回滚成功但事务清理失败: {error}");
            }
        }
        Err(error) => {
            let _ = tx.recovery_required(&format!("{cause}; 回滚写入失败: {error}"));
        }
    }
}

/// Write a hot-path settings snapshot into config.toml under a transaction.
/// Caller contract: Codex is not running.
fn write_snapshot_with_tx(
    snapshot: &NativeSettingsSnapshot,
    operation: &str,
) -> Result<(), AppError> {
    let paths = native_paths()?;
    let root = tx_root()?;
    let mut tx = NativeTransaction::begin(BeginInput {
        root: &root,
        config: &paths.config,
        operation,
        theme_id: None,
        was_codex_running: false,
        previous_active_theme: None,
    })
    .map_err(|e| AppError::Engine(e.to_string()))?;
    let outcome = (|| -> Result<(), AppError> {
        let current = std::fs::read_to_string(&paths.config)
            .map_err(|e| AppError::Internal(format!("读取 config.toml 失败: {e}")))?;
        let planned = codex_theme_engine::native::plan_native_config(
            &current,
            &codex_theme_engine::native::snapshot_plan(snapshot),
        )
        .map_err(|e| AppError::Engine(e.to_string()))?;
        tx.stage(&planned)
            .map_err(|e| AppError::Engine(e.to_string()))?;
        codex_theme_engine::native::write_config_atomic(&paths, &planned)
            .map_err(|e| AppError::Engine(e.to_string()))?;
        let on_disk = std::fs::read_to_string(&paths.config)
            .map_err(|e| AppError::Internal(format!("回读 config.toml 失败: {e}")))?;
        codex_theme_engine::native::verify_commit(&current, &planned, &on_disk)
            .map_err(|e| AppError::Engine(e.to_string()))?;
        tx.set_phase(Phase::ConfigCommitted)
            .map_err(|e| AppError::Engine(e.to_string()))?;
        Ok(())
    })();
    match outcome {
        Ok(()) => tx.commit().map_err(|e| AppError::Engine(e.to_string())),
        Err(error) => {
            rollback_tx_to_preimage(tx, &paths, &error.to_string());
            Err(error)
        }
    }
}

/// Startup recovery (SPEC §10): resolve any crashed native transaction by the
/// default decision table, then reconcile a leftover try-on stash — a crash
/// mid-try-on leaves Codex's persisted config themed while nothing was kept.
pub fn recover_native_theme_on_startup() {
    let (Ok(root), Ok(paths)) = (tx_root(), native_paths()) else {
        return;
    };
    match transaction::recover_pending(&root, &paths.config) {
        Ok(Some(action)) => log::warn!("native theme transaction recovery: {action:?}"),
        Ok(None) => {}
        Err(error) => log::warn!("native theme transaction recovery failed: {error}"),
    }
    if let Some(stash) = read_stash() {
        let settings = AppSettings::load();
        if settings.codex_theme.is_none() && !codex_running() {
            match write_snapshot_with_tx(&stash.settings, "snapshot_restore") {
                Ok(()) => {
                    remove_stash();
                    log::info!("restored pre-try-on native settings from stash");
                }
                Err(error) => log::warn!("try-on stash restore failed: {error}"),
            }
        }
    }
}

pub struct ThemeService {
    inner: Mutex<ServiceInner>,
    initial_directive: Directive,
}

impl Default for ThemeService {
    fn default() -> Self {
        Self::new(false)
    }
}

#[derive(Default)]
struct ServiceInner {
    directive_tx: Option<watch::Sender<Directive>>,
    status_rx: Option<watch::Receiver<DaemonStatus>>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LocaleMode {
    OfficialCatalog,
    CompatibilityRuntime,
    SystemDefault,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexLocaleApplyResult {
    pub mode: LocaleMode,
    pub locale: Option<String>,
    pub translated_nodes: usize,
    pub catalog_entries: usize,
}

fn theme_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

/// Best-effort installed-version hint for native settings discovery. The
/// renderer adapters still validate their target module and fall back to the
/// other supported train, because an update can replace the installed app
/// between detection and launch.
#[cfg(target_os = "windows")]
fn codex_version_hint() -> Option<String> {
    installed_windows_codex()
        .ok()
        .map(|installed| installed.version)
}

#[cfg(target_os = "macos")]
fn codex_version_hint() -> Option<String> {
    crate::app::mac_update::detect_managed_installed().map(|installed| installed.short_version)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn codex_version_hint() -> Option<String> {
    None
}

fn native_paths() -> Result<NativeThemePaths, AppError> {
    let config = paths::codex_home_dir()
        .ok_or_else(|| AppError::Internal("无法定位 ~/.codex".to_string()))?
        .join("config.toml");
    let backup = paths::data_dir()
        .ok_or_else(|| AppError::Internal("无法定位数据目录".to_string()))?
        .join("codex-theme-native-backup.json");
    Ok(NativeThemePaths { config, backup })
}

pub(crate) mod legacy_appearance;

/// Transaction evidence root for the stopped-Codex file path (journal +
/// preimage per mutation; see engine `transaction`).
fn tx_root() -> Result<PathBuf, AppError> {
    Ok(paths::data_dir()
        .ok_or_else(|| AppError::Internal("无法定位数据目录".to_string()))?
        .join("codex-theme-native-tx"))
}

// ── try-on stash ────────────────────────────────────────────────────────────
// The official hot import persists immediately through Codex's own store, so
// a try-on must first capture the user's live appearance settings; cancelling
// hot-imports them back. Created once per try-on session (switching skins
// keeps the ORIGINAL), consumed by 保留 (keep) or cancel.

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TryOnStash {
    saved_at: String,
    /// The most recently tried-on theme (informational).
    theme_id: String,
    settings: NativeSettingsSnapshot,
}

fn stash_path() -> Result<PathBuf, AppError> {
    Ok(paths::data_dir()
        .ok_or_else(|| AppError::Internal("无法定位数据目录".to_string()))?
        .join("codex-theme-tryon-stash.json"))
}

fn read_stash() -> Option<TryOnStash> {
    let path = stash_path().ok()?;
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn remove_stash() {
    if let Ok(path) = stash_path() {
        let _ = std::fs::remove_file(path);
    }
}

impl ThemeService {
    pub fn new(locale_compatibility: bool) -> Self {
        Self {
            inner: Mutex::new(ServiceInner::default()),
            initial_directive: Directive {
                theme_dir: None,
                locale: locale_compatibility.then_some(LocaleDirective::ZhCn),
            },
        }
    }

    /// Ensure the reconciliation daemon is running and return its directive
    /// handle. One daemon per manager process, lazily started.
    async fn directive_handle(&self) -> watch::Sender<Directive> {
        let mut inner = self.inner.lock().await;
        if let Some(tx) = &inner.directive_tx {
            if !tx.is_closed() {
                return tx.clone();
            }
        }
        let (directive_tx, directive_rx) = watch::channel(self.initial_directive.clone());
        let (status_tx, status_rx) = watch::channel(DaemonStatus::default());
        tauri::async_runtime::spawn(run_daemon(THEME_CDP_PORT, directive_rx, status_tx));
        inner.directive_tx = Some(directive_tx.clone());
        inner.status_rx = Some(status_rx);
        directive_tx
    }

    async fn set_locale_directive(&self, locale: Option<LocaleDirective>) -> Result<(), AppError> {
        let handle = self.directive_handle().await;
        handle.send_modify(move |current| current.locale = locale);
        if handle.is_closed() {
            Err(AppError::Internal("语言守护未运行".to_string()))
        } else {
            Ok(())
        }
    }

    async fn start_persisted_locale_daemon(&self, enabled: bool) -> Result<bool, AppError> {
        if !enabled {
            return Ok(false);
        }
        self.set_locale_directive(Some(LocaleDirective::ZhCn))
            .await?;
        Ok(true)
    }

    async fn run_with_locale_fallback<T>(
        &self,
        operation: impl std::future::Future<Output = Result<T, AppError>>,
    ) -> Result<T, AppError> {
        self.set_locale_directive(Some(LocaleDirective::ZhCn))
            .await?;
        let result = operation.await;
        if result.is_err() {
            let _ = self.set_locale_directive(None).await;
        }
        result
    }

    async fn restart_debuggable(&self, settings: &AppSettings) -> Result<(), AppError> {
        if !theme_supported() {
            return Err(AppError::UnsupportedPlatform);
        }
        // The native layer is synced only after the debug port is up, so
        // nothing here races Codex's settings persistence on exit.
        let disable_self_updates = settings.disable_codex_self_updates;
        let locale = settings.codex_locale.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<(), AppError> {
            let installed = installed_codex_path()?;
            quit_codex(&installed)?;
            launch_codex_with_cdp(
                &installed,
                THEME_CDP_PORT,
                disable_self_updates,
                locale.as_deref(),
            )
        })
        .await
        .map_err(|e| AppError::Internal(format!("主题应用任务失败: {e}")))??;

        let deadline = tokio::time::Instant::now() + CDP_WAIT;
        while !codex_theme_engine::cdp::cdp_http_ready(THEME_CDP_PORT).await {
            if tokio::time::Instant::now() >= deadline {
                return Err(AppError::Engine("Codex 已启动但调试端口未就绪".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    /// Restart Codex with loopback-only CDP, persist its official renderer
    /// locale setting, then prove the requested catalog actually loaded.
    pub async fn apply_locale_with_restart(
        &self,
        settings: &AppSettings,
    ) -> Result<CodexLocaleApplyResult, AppError> {
        if !theme_supported() {
            return Err(AppError::UnsupportedPlatform);
        }
        ensure_no_pending_tx()?;
        let plan = native_hot::codex_locale_plan(settings.codex_locale.as_deref(), None)
        .map_err(|e| AppError::Engine(e.to_string()))?;
        let mut launch_settings = settings.clone();
        launch_settings.codex_locale = plan.chromium_locale.clone();

        // A previous fallback directive must not race the official catalog
        // probe in the newly started renderer.
        self.set_locale_directive(None).await?;

        self.restart_debuggable(&launch_settings).await?;

        let mut targets =
            codex_theme_engine::cdp::connect_codex_targets(THEME_CDP_PORT, Duration::from_secs(8))
                .await
                .map_err(|e| AppError::Engine(e.to_string()))?;
        let session = targets.remove(0).session;
        for extra in targets {
            extra.session.close();
        }
        let version_hint = codex_version_hint();
        let outcome = async {
            native_hot::write_verified_value(
                &session,
                "localeOverride",
                plan.setting_value,
                version_hint.as_deref(),
            )
            .await
            .map_err(|e| AppError::Engine(e.to_string()))?;
            if !plan.requires_catalog {
                return Ok(CodexLocaleApplyResult {
                    mode: LocaleMode::SystemDefault,
                    locale: None,
                    translated_nodes: 0,
                    catalog_entries: 0,
                });
            }

            match native_hot::wait_for_locale_catalog(&session, "zh-CN", Duration::from_secs(4))
                .await
            {
                Ok(()) => {
                    return Ok(CodexLocaleApplyResult {
                        mode: LocaleMode::OfficialCatalog,
                        locale: Some("zh-CN".to_string()),
                        translated_nodes: 0,
                        catalog_entries: 0,
                    });
                }
                Err(error)
                    if error
                        .to_string()
                        .contains("codex-locale-catalog-not-loaded") => {}
                Err(error) => return Err(AppError::Engine(error.to_string())),
            }

            let payload = build_zh_cn_payload().map_err(|e| AppError::Engine(e.to_string()))?;
            self.run_with_locale_fallback(async {
                session.evaluate(&payload.payload).await.map_err(|e| {
                    AppError::Engine(format!("codex-locale-runtime-install-failed: {e}"))
                })?;

                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                loop {
                    let runtime_error =
                        match session.evaluate(CURRENT_LOCALE_REPORT_EXPRESSION).await {
                            Ok(value) => {
                                match serde_json::from_value::<LocaleRuntimeReport>(value) {
                                    Ok(report) => match validate_runtime_report(&payload, &report) {
                                        Ok(()) => {
                                            break Ok(CodexLocaleApplyResult {
                                                mode: LocaleMode::CompatibilityRuntime,
                                                locale: Some("zh-CN".to_string()),
                                                translated_nodes: report.translated_nodes,
                                                catalog_entries: report.catalog_entries,
                                            });
                                        }
                                        Err(error) => error.to_string(),
                                    },
                                    Err(error) => format!(
                                        "codex-locale-runtime-install-failed: invalid runtime report: {error}"
                                    ),
                                }
                            }
                            Err(error) => {
                                format!("codex-locale-runtime-install-failed: {error}")
                            }
                        };
                    if tokio::time::Instant::now() >= deadline {
                        break Err(AppError::Engine(runtime_error));
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            })
            .await
        }
        .await;
        session.close();
        outcome
    }

}

#[cfg(target_os = "macos")]
pub(crate) fn installed_codex_path() -> Result<PathBuf, AppError> {
    crate::app::mac_update::detect_managed_installed()
        .map(|installed| PathBuf::from(installed.path))
        .ok_or_else(|| AppError::Engine("没有可用的 Codex 安装".to_string()))
}

#[cfg(target_os = "macos")]
fn codex_running() -> bool {
    installed_codex_path()
        .and_then(|path| codex_running_at_checked(&path))
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn codex_running_at_checked(installed: &std::path::Path) -> Result<bool, AppError> {
    Ok(codex_mac_engine::swap::codex_running_at(installed))
}

#[cfg(target_os = "macos")]
fn quit_codex(installed: &std::path::Path) -> Result<(), AppError> {
    codex_mac_engine::swap::quit_codex_at(installed, QUIT_TIMEOUT_SECS)
        .map_err(|e| AppError::Engine(format!("退出 Codex 失败: {e}")))
}

/// `open -n -a <bundle> --args --remote-debugging-…`: `-n` is required for
/// argument delivery (without a new instance, `open` merely activates the
/// running app and drops the args) — callers must have quiesced Codex first.
#[cfg(target_os = "macos")]
fn launch_codex_with_cdp(
    installed: &std::path::Path,
    port: u16,
    disable_self_updates: bool,
    locale: Option<&str>,
) -> Result<(), AppError> {
    if disable_self_updates {
        crate::app::codex_self_update::sync_setting(true)?;
    }
    log::info!(
        "launching Codex with CDP port={port} path={}",
        installed.display()
    );
    let mut settings = AppSettings::load();
    settings.codex_locale = locale.map(str::to_owned);
    settings.disable_codex_self_updates = disable_self_updates;
    crate::app::mac_update::launch_codex_at(
        installed,
        &settings,
        &[
            "--remote-debugging-address=127.0.0.1",
            &format!("--remote-debugging-port={port}"),
        ],
    )
    .map_err(|e| AppError::Engine(format!("以调试模式打开 Codex 失败: {e}")))
}

#[cfg(target_os = "macos")]
fn launch_codex_plain() -> Result<(), AppError> {
    crate::app::mac_update::launch_codex()
}

#[cfg(target_os = "windows")]
fn windows_domain_settings() -> crate::domain::settings::AppSettings {
    let saved = AppSettings::load();
    let mut settings = crate::domain::settings::AppSettings::new(String::new(), saved.install_root);
    settings.disable_codex_self_updates = saved.disable_codex_self_updates;
    settings.locale = saved.codex_locale.clone();
    settings.codex_launch_arguments = saved.codex_launch_arguments;
    settings.codex_launch_environment = saved.codex_launch_environment;
    settings
}

#[cfg(target_os = "windows")]
fn installed_windows_codex() -> Result<codex_win_engine::InstalledWindowsCodex, AppError> {
    crate::app::win_update::win_install_status(&windows_domain_settings())
        .installed
        .ok_or_else(|| AppError::Engine("没有可用的 Codex 安装".to_string()))
}

#[cfg(target_os = "windows")]
pub(crate) fn installed_codex_path() -> Result<PathBuf, AppError> {
    installed_windows_codex().map(|installed| PathBuf::from(installed.path))
}

#[cfg(target_os = "windows")]
fn codex_running() -> bool {
    installed_codex_path()
        .and_then(|path| codex_running_at_checked(&path))
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn codex_running_at_checked(installed: &std::path::Path) -> Result<bool, AppError> {
    codex_win_engine::codex_running_for_root(installed)
        .map_err(|error| AppError::Engine(error.to_string()))
}

#[cfg(target_os = "windows")]
fn quit_codex(installed: &std::path::Path) -> Result<(), AppError> {
    codex_win_engine::close_codex_gracefully_for_root(QUIT_TIMEOUT_SECS, installed)
        .map_err(|e| AppError::Engine(format!("退出 Codex 失败: {e}")))
}

#[cfg(target_os = "windows")]
fn launch_codex_with_cdp(
    installed: &std::path::Path,
    port: u16,
    disable_self_updates: bool,
    locale: Option<&str>,
) -> Result<(), AppError> {
    if disable_self_updates {
        crate::app::codex_self_update::sync_setting(true)?;
    }
    let detected = installed_windows_codex()?;
    if !codex_win_engine::same_windows_path(Path::new(&detected.path), installed) {
        return Err(AppError::Engine(format!(
            "Codex 安装位置在重启前发生变化：{} -> {}",
            installed.display(),
            detected.path
        )));
    }
    log::info!(
        "launching Windows Codex with CDP port={port} path={}",
        installed.display()
    );
    let mut settings = windows_domain_settings();
    settings.locale = locale.map(str::to_owned);
    settings.disable_codex_self_updates = disable_self_updates;
    crate::app::win_update::launch_installed_codex(
        &detected,
        &settings,
        Some(port),
    )
    .map_err(|e| AppError::Engine(format!("以调试模式打开 Codex 失败: {e}")))?;
    if settings.has_codex_launch_options() {
        if let Err(error) = crate::app::win_update::sync_launch_shortcut(&settings) {
            log::warn!("Themed Codex launched but shortcut refresh failed: {error}");
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn launch_codex_plain() -> Result<(), AppError> {
    crate::app::win_update::launch_codex(&windows_domain_settings())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn installed_codex_path() -> Result<PathBuf, AppError> {
    Err(AppError::UnsupportedPlatform)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn codex_running() -> bool {
    false
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn codex_running_at_checked(_installed: &std::path::Path) -> Result<bool, AppError> {
    Err(AppError::UnsupportedPlatform)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn quit_codex(_installed: &std::path::Path) -> Result<(), AppError> {
    Err(AppError::UnsupportedPlatform)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn launch_codex_with_cdp(
    _installed: &std::path::Path,
    _port: u16,
    _disable_self_updates: bool,
    _locale: Option<&str>,
) -> Result<(), AppError> {
    Err(AppError::UnsupportedPlatform)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn launch_codex_plain() -> Result<(), AppError> {
    Err(AppError::UnsupportedPlatform)
}

/// Stop Codex before replacing configuration it persists again on exit.
pub fn stop_for_external_config_write() -> Result<bool, AppError> {
    let installed = installed_codex_path()?;
    stop_detected_codex(&installed, codex_running_at_checked, quit_codex, || {
        std::thread::sleep(CONFIG_SETTLE)
    })
}

pub fn restart_codex_plain() -> Result<(), AppError> {
    let installed = installed_codex_path()?;
    stop_detected_codex(&installed, codex_running_at_checked, quit_codex, || {
        std::thread::sleep(CONFIG_SETTLE)
    })?;
    launch_codex_plain()
}

fn stop_detected_codex<Detect, Quit, Settle>(
    installed: &std::path::Path,
    detect: Detect,
    quit: Quit,
    settle: Settle,
) -> Result<bool, AppError>
where
    Detect: FnOnce(&std::path::Path) -> Result<bool, AppError>,
    Quit: FnOnce(&std::path::Path) -> Result<(), AppError>,
    Settle: FnOnce(),
{
    let was_running = detect(installed)?;
    if was_running {
        quit(installed)?;
        settle();
    }
    Ok(was_running)
}

#[cfg(test)]
mod external_config_write_tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn process_detection_errors_abort_before_quitting_codex() {
        let quit_called = AtomicBool::new(false);

        let result = stop_detected_codex(
            Path::new("Codex"),
            |_| Err(AppError::Internal("process detection failed".into())),
            |_| {
                quit_called.store(true, Ordering::SeqCst);
                Ok(())
            },
            || {},
        );

        assert!(result.is_err());
        assert!(!quit_called.load(Ordering::SeqCst));
    }
}

pub async fn launch_with_locale(
    service: &ThemeService,
    settings: &AppSettings,
) -> Result<bool, AppError> {
    if !theme_supported() {
        return Ok(false);
    }
    if service
        .start_persisted_locale_daemon(settings.codex_locale_compatibility)
        .await?
    {
        service.restart_debuggable(settings).await?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod locale_fallback_directive_tests {
    use super::*;

    #[tokio::test]
    async fn persisted_compatibility_starts_locale_daemon() {
        let service = ThemeService::new(true);
        assert!(service.start_persisted_locale_daemon(true).await.unwrap());
        let handle = service.directive_handle().await;

        assert_eq!(handle.borrow().locale, Some(LocaleDirective::ZhCn));
        assert!(handle.borrow().theme_dir.is_none());
        service.set_locale_directive(None).await.unwrap();
        assert!(handle.borrow().locale.is_none());
        assert!(handle.borrow().theme_dir.is_none());
        assert!(!handle.is_closed());
    }

    #[tokio::test]
    async fn failed_locale_fallback_clears_daemon_directive() {
        let service = ThemeService::default();
        let result = service
            .run_with_locale_fallback(async {
                Err::<(), AppError>(AppError::Engine("fallback verification failed".to_string()))
            })
            .await;

        assert!(result.is_err());
        let handle = service.directive_handle().await;
        assert_eq!(handle.borrow().locale, None);
    }
}
