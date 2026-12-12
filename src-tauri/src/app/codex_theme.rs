//! Codex localization, process lifecycle, and recovery of legacy native appearance transactions.

#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use codex_theme_engine::cdp::{connect_codex_targets, CdpSession};
use codex_theme_engine::daemon::{run_daemon_guarded, DaemonStatus, Directive, LocaleDirective};
use codex_theme_engine::locale::{
    build_zh_cn_payload, validate_runtime_installation, validate_runtime_report, LocalePayload,
    LocaleRuntimeReport, CURRENT_LOCALE_REPORT_EXPRESSION,
};
use codex_theme_engine::native::{NativeSettingsSnapshot, NativeThemePaths};
use codex_theme_engine::native_hot;
use codex_theme_engine::transaction::{self, BeginInput, NativeTransaction, Phase};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex};

use crate::app::locale_relaunch::LocaleOwner;
pub(crate) use crate::app::locale_relaunch::LocaleRelaunch;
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

#[derive(Default)]
pub struct ThemeService {
    inner: Mutex<Option<ServiceInner>>,
}

struct ServiceInner {
    owner: LocaleOwner,
    directive_tx: watch::Sender<Directive>,
    status_rx: watch::Receiver<DaemonStatus>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LocaleMode {
    OfficialSupplemented,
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

fn verified_chinese_result(
    payload: &LocalePayload,
    report: LocaleRuntimeReport,
    official_loaded: bool,
) -> Result<CodexLocaleApplyResult, String> {
    // A fully translated page can have no visible English until a menu opens.
    let mode = if official_loaded {
        validate_runtime_installation(payload, &report).map_err(|e| e.to_string())?;
        LocaleMode::OfficialSupplemented
    } else {
        validate_runtime_report(payload, &report).map_err(|e| e.to_string())?;
        LocaleMode::CompatibilityRuntime
    };
    Ok(CodexLocaleApplyResult {
        mode,
        locale: Some("zh-CN".to_string()),
        translated_nodes: report.translated_nodes,
        catalog_entries: report.catalog_entries,
    })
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
    /// An existing renderer socket cannot switch processes. Recheck ownership
    /// on each new socket, including a new window or a reconnect after an exit.
    async fn watch_locale(&self, owner: &LocaleOwner) -> watch::Receiver<DaemonStatus> {
        let mut inner = self.inner.lock().await;
        if let Some(current) = inner.as_ref() {
            if current.owner == *owner && !current.directive_tx.is_closed() {
                return current.status_rx.clone();
            }
        }
        let (directive_tx, directive_rx) = watch::channel(Directive {
            theme_dir: None,
            locale: Some(LocaleDirective::ZhCn),
        });
        let (status_tx, status_rx) = watch::channel(DaemonStatus::default());
        let bound = owner.clone();
        tauri::async_runtime::spawn(run_daemon_guarded(
            THEME_CDP_PORT,
            directive_rx,
            status_tx,
            move || {
                let bound = bound.clone();
                async move { bound.still_listening().await }
            },
        ));
        *inner = Some(ServiceInner {
            owner: owner.clone(),
            directive_tx,
            status_rx: status_rx.clone(),
        });
        status_rx
    }

    async fn stop_watching(&self, owner: &LocaleOwner) {
        let mut inner = self.inner.lock().await;
        if inner
            .as_ref()
            .is_some_and(|current| current.owner == *owner)
        {
            inner.take();
        }
    }

    // A plain launch or a different installation on this port must still
    // activate normally. Only reconnect a watcher to a verified Codex.
    async fn resume_existing_locale(
        &self,
        owner: Result<Option<LocaleOwner>, AppError>,
        timeout: Duration,
    ) -> LocaleOpen {
        match owner {
            Ok(Some(owner)) => {
                let deadline = tokio::time::Instant::now() + timeout;
                match self.verify_supplement(&owner, deadline).await {
                    Ok(()) => return LocaleOpen::Activate { warning: None },
                    Err(error) => log::warn!("Could not verify the existing Codex window: {error}"),
                }
            }
            Ok(None) => {}
            Err(error) => log::warn!("Skipping Codex locale reconnection: {error}"),
        }
        LocaleOpen::Activate {
            warning: Some("未能确认当前 Codex 窗口的中文补译已生效。请保存工作后，在工具箱中重启 Codex 并重新应用汉化。".into()),
        }
    }

    async fn wait_for_owner<F>(
        deadline: tokio::time::Instant,
        mut probe: impl FnMut() -> F,
    ) -> Result<LocaleOwner, AppError>
    where
        F: std::future::Future<Output = Result<Option<LocaleOwner>, AppError>>,
    {
        tokio::time::timeout_at(deadline, async {
            loop {
                if let Some(owner) = probe().await? {
                    return Ok(owner);
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        })
        .await
        .map_err(|_| AppError::Engine("等待新 Codex 窗口连接超时".into()))?
    }

    /// A previous window's last status is not evidence for the new process.
    pub(crate) async fn verify_localized_launch(
        &self,
        launch: &LocaleRelaunch,
        timeout: Duration,
    ) -> Result<(), AppError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let owner = Self::wait_for_owner(deadline, || launch.verified_owner()).await?;
        self.verify_supplement(&owner, deadline).await
    }

    async fn verify_supplement(
        &self,
        owner: &LocaleOwner,
        deadline: tokio::time::Instant,
    ) -> Result<(), AppError> {
        let status = self.watch_locale(owner).await;
        let expected = build_zh_cn_payload()
            .map_err(|e| AppError::Engine(e.to_string()))?
            .stamp;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        Self::wait_for_locale_recovery(status, &expected, remaining).await?;
        if !matches!(
            tokio::time::timeout_at(deadline, owner.still_listening()).await,
            Ok(true)
        ) {
            self.stop_watching(owner).await;
            return Err(AppError::Engine(
                "验证期间 Codex 已重新启动，请重新应用汉化".into(),
            ));
        }
        Ok(())
    }

    async fn wait_for_locale_recovery(
        mut status: watch::Receiver<DaemonStatus>,
        expected: &str,
        timeout: Duration,
    ) -> Result<(), AppError> {
        status.borrow_and_update();
        tokio::time::timeout(timeout, async {
            while status.changed().await.is_ok() {
                let current = status.borrow_and_update();
                if current.locale_stamp.as_deref() == Some(expected)
                    && current.verified_locale_targets > 0
                {
                    return Ok(());
                }
            }
            Err(AppError::Internal("中文补译服务已停止".into()))
        })
        .await
        .map_err(|_| AppError::Engine("等待 Codex 界面验证补译超时".into()))?
    }

    async fn commit_locale(
        &self,
        owner: &LocaleOwner,
        result: CodexLocaleApplyResult,
        current: serde_json::Value,
        persist: impl FnOnce(&CodexLocaleApplyResult) -> Result<(), AppError>,
    ) -> Result<CodexLocaleApplyResult, AppError> {
        if current != serde_json::json!(result.locale) {
            return Err(AppError::Engine(
                "setting-verification-failed: 验证期间 Codex 界面语言已更改".into(),
            ));
        }
        persist(&result)?;
        // Only start translating other windows after committing this selection.
        if result.locale.is_some() {
            self.watch_locale(owner).await;
        }
        Ok(result)
    }

    async fn recover_watcher(
        &self,
        owner: &LocaleOwner,
        was_supplemented: bool,
        restored: Option<&serde_json::Value>,
    ) {
        // A missing snapshot means the renderer failed before any write.
        if was_supplemented && restored.is_none_or(|value| value == "zh-CN") {
            self.watch_locale(owner).await;
        }
    }

    async fn restart_debuggable(&self, settings: &AppSettings) -> Result<LocaleRelaunch, AppError> {
        if !theme_supported() {
            return Err(AppError::UnsupportedPlatform);
        }
        // The native layer is synced only after the debug port is up, so
        // nothing here races Codex's settings persistence on exit.
        let disable_self_updates = settings.disable_codex_self_updates;
        let locale = settings.codex_locale.clone();
        let installed = tauri::async_runtime::spawn_blocking(installed_codex_path)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))??;
        LocaleRelaunch::ensure_restartable(&installed).await?;
        let launch =
            tauri::async_runtime::spawn_blocking(move || -> Result<LocaleRelaunch, AppError> {
                quit_codex(&installed)?;
                let plan = LocaleRelaunch::prepare(&installed);
                let Some(port) = plan.port() else {
                    // A different process can acquire the port during shutdown.
                    launch_codex_plain()?;
                    return Err(AppError::Engine(
                        "端口被占用，已正常打开 Codex，未应用中文补译".into(),
                    ));
                };
                launch_codex_with_cdp(&installed, port, disable_self_updates, locale.as_deref())?;
                Ok(plan)
            })
            .await
            .map_err(|e| AppError::Internal(format!("主题应用任务失败: {e}")))??;

        self.inner.lock().await.take();
        Ok(launch)
    }

    // Chromium's menu language is fixed at launch. Failures from here on
    // may need a user-confirmed restart with the last saved launch options.
    async fn wait_for_restarted_owner(launch: LocaleRelaunch) -> Result<LocaleOwner, AppError> {
        let deadline = tokio::time::Instant::now() + CDP_WAIT;
        Self::wait_for_owner(deadline, || async {
            if !codex_theme_engine::cdp::cdp_http_ready(THEME_CDP_PORT).await {
                return Ok(None);
            }
            launch.verified_owner().await
        })
        .await
    }

    /// Preflight and restart before changing the last verified locale state.
    pub(crate) async fn restart_for_locale(
        &self,
        settings: &AppSettings,
    ) -> Result<(LocaleRelaunch, native_hot::CodexLocalePlan), AppError> {
        if !theme_supported() {
            return Err(AppError::UnsupportedPlatform);
        }
        ensure_no_pending_tx()?;
        let plan = native_hot::codex_locale_plan(settings.codex_locale.as_deref(), None)
            .map_err(|e| AppError::Engine(e.to_string()))?;
        let mut launch_settings = settings.clone();
        launch_settings.codex_locale = plan.chromium_locale.clone();

        let launch = self.restart_debuggable(&launch_settings).await?;
        Ok((launch, plan))
    }

    async fn rollback_locale(
        owner: &LocaleOwner,
        session: &CdpSession,
        previous: serde_json::Value,
        plan: &native_hot::CodexLocalePlan,
        version: Option<&str>,
    ) -> Result<serde_json::Value, AppError> {
        let restore = async |candidate: &CdpSession| {
            if plan.requires_catalog && candidate.target.id == session.target.id {
                // A broken observer must not block rollback of the persistent setting.
                match candidate.evaluate(codex_theme_engine::locale::REMOVE_LOCALE_EXPRESSION).await {
                    Ok(serde_json::Value::Bool(true)) => {}
                    Ok(_) => log::warn!("Codex locale observer was not removed"),
                    Err(error) => log::warn!("Codex locale observer cleanup failed: {error}"),
                }
            }
            native_hot::restore_locale_override(
                candidate, previous.clone(), &plan.setting_value, version,
            ).await
        };
        if !session.closed() {
            if let Ok(value) = restore(session).await {
                return Ok(value);
            }
        }
        // A window can close mid-apply while another renderer in the same
        // process still has access to the shared language setting.
        let targets = connect_codex_targets(THEME_CDP_PORT, Duration::from_secs(4))
            .await
            .map_err(|e| AppError::Engine(e.to_string()))?;
        let mut restored = Err(AppError::Engine("原 Codex 进程已退出".into()));
        for target in targets {
            if restored.is_err() && owner.still_listening().await {
                restored = restore(&target.session).await.map_err(|e| AppError::Engine(e.to_string()));
            }
            target.session.close();
        }
        restored
    }

    /// Persist the official setting and verify the selected renderer.
    pub(crate) async fn apply_locale(
        &self,
        launch: LocaleRelaunch,
        plan: native_hot::CodexLocalePlan,
        was_supplemented: bool,
        persist: impl FnOnce(&CodexLocaleApplyResult) -> Result<(), AppError>,
    ) -> Result<CodexLocaleApplyResult, AppError> {
        let owner = Self::wait_for_restarted_owner(launch).await?;
        let mut targets = match connect_codex_targets(
            THEME_CDP_PORT, Duration::from_secs(8),
        ).await {
            Ok(targets) => targets,
            Err(error) => {
                if owner.still_listening().await {
                    self.recover_watcher(&owner, was_supplemented, None).await;
                }
                return Err(AppError::Engine(error.to_string()));
            }
        };
        let session = targets.remove(0).session;
        for extra in targets {
            extra.session.close();
        }
        let version_hint = codex_version_hint();
        let mut previous = None;
        let stage = async {
            if !owner.still_listening().await {
                return Err(AppError::Engine("Codex 已重新启动，请重新应用汉化".into()));
            }
            previous = Some(
                native_hot::read_locale_override(&session, version_hint.as_deref())
                    .await
                    .map_err(|e| AppError::Engine(e.to_string()))?,
            );
            native_hot::write_verified_value(
                &session,
                "localeOverride",
                plan.setting_value.clone(),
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

            let mut official_loaded = match native_hot::wait_for_locale_catalog(&session, "zh-CN", Duration::from_secs(4))
                .await
            {
                Ok(()) => true,
                Err(error)
                    if error
                        .to_string()
                        .contains("codex-locale-catalog-not-loaded") => false,
                Err(error) => return Err(AppError::Engine(error.to_string())),
            };

            let payload = build_zh_cn_payload().map_err(|e| AppError::Engine(e.to_string()))?;
            {
                session.evaluate(&payload.payload).await.map_err(|e| {
                    AppError::Engine(format!("codex-locale-runtime-install-failed: {e}"))
                })?;

                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                loop {
                    let runtime_error =
                        match session.evaluate(CURRENT_LOCALE_REPORT_EXPRESSION).await {
                            Ok(value) => {
                                match serde_json::from_value::<LocaleRuntimeReport>(value) {
                                    Ok(report) => {
                                        // The catalog can finish loading while the observer is
                                        // waiting for visible controls on an already Chinese page.
                                        if !official_loaded && report.translated_nodes == 0 {
                                            official_loaded = native_hot::wait_for_locale_catalog(
                                                &session, "zh-CN", Duration::ZERO,
                                            ).await.is_ok();
                                        }
                                        match verified_chinese_result(&payload, report, official_loaded) {
                                            Ok(result) => break Ok(result),
                                            Err(error) => error,
                                        }
                                    }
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
            }
        };
        let outcome = async {
            let result = stage.await?;
            if !owner.still_listening().await {
                return Err(AppError::Engine("Codex 已重新启动，请重新应用汉化".into()));
            }
            // A loaded catalog survives a later change in Codex's own picker.
            let current = native_hot::read_locale_override(&session, version_hint.as_deref())
                .await
                .map_err(|e| AppError::Engine(e.to_string()))?;
            self.commit_locale(&owner, result, current, persist).await
        }
        .await;
        if let Err(cause) = &outcome {
            if owner.still_listening().await {
                let restored = if let Some(previous) = previous {
                    match Self::rollback_locale(
                        &owner, &session, previous, &plan, version_hint.as_deref(),
                    ).await {
                        Ok(value) => Some(value),
                        Err(error) => {
                            session.close();
                            return Err(AppError::Engine(format!(
                                "codex-locale-rollback-failed: 恢复原始语言失败: {error}；{cause}"
                            )));
                        }
                    }
                } else {
                    None
                };
                self.recover_watcher(&owner, was_supplemented, restored.as_ref()).await;
            } else if previous.is_some() {
                session.close();
                return Err(AppError::Engine(format!(
                    "codex-locale-rollback-failed: 原 Codex 进程已断开，无法确认语言已恢复；{cause}"
                )));
            }
        }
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
    crate::app::win_update::launch_installed_codex(&detected, &settings, Some(port))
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

#[derive(Debug, PartialEq, Eq)]
pub enum LocaleOpen {
    Activate { warning: Option<String> },
    Launched { warning: Option<String> },
}

fn localized_open_result(recovery: Result<(), AppError>) -> LocaleOpen {
    LocaleOpen::Launched {
        warning: recovery.err().map(|error| {
            log::warn!("Codex launched but localization could not be verified: {error}");
            "Codex 已启动，但未能确认中文补译生效。请在工具箱中重新应用汉化。".to_owned()
        }),
    }
}

/// Normal Open actions never terminate an existing session. The OS can
/// reactivate a running GUI without opening a second instance.
pub async fn open_with_locale(
    service: &ThemeService,
    settings: &AppSettings,
) -> Result<LocaleOpen, AppError> {
    if !theme_supported() || !settings.codex_locale_compatibility {
        return Ok(LocaleOpen::Activate { warning: None });
    }
    let settings = settings.clone();
    let launch = tauri::async_runtime::spawn_blocking(move || {
        let installed = installed_codex_path()?;
        #[cfg(windows)]
        let running = codex_win_engine::sys::codex_gui_running_for_root(&installed)
            .map_err(|error| AppError::Engine(error.to_string()));
        #[cfg(not(windows))]
        let running = codex_running_at_checked(&installed);
        launch_if_idle(
            &installed,
            running,
            || LocaleRelaunch::prepare(&installed),
            |port| match port {
                Some(port) => launch_codex_with_cdp(
                    &installed,
                    port,
                    settings.disable_codex_self_updates,
                    settings.codex_locale.as_deref(),
                ),
                None => launch_codex_plain(),
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("打开 Codex 失败: {e}")))??;
    if launch == LocaleRelaunch::PortBusy {
        return Ok(LocaleOpen::Launched {
            warning: Some("Codex 已正常启动。中文补译端口被占用，本次未启用补译。".into()),
        });
    }
    if matches!(launch, LocaleRelaunch::Existing { .. }) {
        // A manager restart loses the watcher, not the active Codex session.
        return Ok(service
            .resume_existing_locale(launch.verified_owner().await, Duration::from_secs(4))
            .await);
    }
    let recovery = service
        .verify_localized_launch(&launch, Duration::from_secs(15))
        .await;
    Ok(localized_open_result(recovery))
}

fn launch_if_idle(
    installed: &std::path::Path,
    running: Result<bool, AppError>,
    prepare: impl FnOnce() -> LocaleRelaunch,
    launch: impl FnOnce(Option<u16>) -> Result<(), AppError>,
) -> Result<LocaleRelaunch, AppError> {
    if running? {
        return Ok(LocaleRelaunch::Existing {
            root: installed.to_owned(),
        });
    }
    let plan = prepare();
    launch(plan.port())?;
    Ok(plan)
}

pub async fn launch_with_locale(
    service: &ThemeService,
    settings: &AppSettings,
) -> Result<bool, AppError> {
    if !theme_supported() {
        return Ok(false);
    }
    if settings.codex_locale_compatibility {
        let launch = service.restart_debuggable(settings).await?;
        let owner = ThemeService::wait_for_restarted_owner(launch).await?;
        service.watch_locale(&owner).await;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod locale_fallback_directive_tests {
    use super::*;

    fn test_owner() -> LocaleOwner {
        LocaleOwner {
            root: "Codex".into(),
            pid: 123,
            started: 456,
        }
    }

    #[test]
    fn localization_timeout_does_not_turn_a_successful_open_into_a_failed_launch() {
        let timeout = Err(AppError::Engine("timeout".into()));
        assert!(matches!(
            localized_open_result(timeout),
            LocaleOpen::Launched { warning: Some(_) }
        ));
        assert_eq!(
            localized_open_result(Ok(())),
            LocaleOpen::Launched { warning: None }
        );
    }

    #[test]
    fn ordinary_open_only_launches_a_new_renderer_when_idle() {
        let skip = || panic!("must not check the port during activation");
        let unexpected = |_| panic!("must not launch a second or unverified instance");
        let root = std::path::Path::new("Codex");
        let active = launch_if_idle(root, Ok(true), skip, unexpected).unwrap();
        assert_eq!(active, LocaleRelaunch::Existing { root: root.into() });
        assert_eq!(active.port(), None);
        assert!(launch_if_idle(
            root,
            Err(AppError::Internal("detection".into())),
            skip,
            unexpected
        )
        .is_err());
        let mut launched = Vec::new();
        let fallback = launch_if_idle(
            root,
            Ok(false),
            || LocaleRelaunch::PortBusy,
            |port| {
                launched.push(port);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(fallback, LocaleRelaunch::PortBusy);
        assert_eq!(launched, [None]);
        let fresh = LocaleRelaunch::Started {
            root: "Codex".into(),
            since: 1,
        };
        let result = launch_if_idle(
            root,
            Ok(false),
            || fresh.clone(),
            |port| {
                launched.push(port);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(result, fresh);
        assert_eq!(launched, [None, Some(THEME_CDP_PORT)]);
    }

    #[tokio::test]
    async fn retry_missing_listener_but_never_accept_a_different_owner() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut probes = [Ok(None), Ok(Some(test_owner()))].into_iter();
        let owner = ThemeService::wait_for_owner(deadline, || {
            std::future::ready(probes.next().unwrap())
        }).await.unwrap();
        assert_eq!(owner, test_owner());
        let mut probes = [Err(AppError::Engine("other app".into())), Ok(Some(test_owner()))].into_iter();
        let result = ThemeService::wait_for_owner(deadline, || {
            std::future::ready(probes.next().unwrap())
        }).await;
        assert!(matches!(result, Err(AppError::Engine(message)) if message == "other app"));
        assert_eq!(probes.len(), 1);
    }

    #[tokio::test]
    async fn manager_restart_only_resumes_a_verified_existing_session() {
        let service = ThemeService::default();
        assert!(matches!(service.resume_existing_locale(Ok(None), Duration::ZERO).await,
            LocaleOpen::Activate { warning: Some(_) }));
        assert!(service.inner.lock().await.is_none());
        assert!(matches!(service
            .resume_existing_locale(Err(AppError::Engine("another app".into())), Duration::ZERO)
            .await, LocaleOpen::Activate { warning: Some(_) }));
        assert!(service.inner.lock().await.is_none());
        // A verified listener alone cannot prove its renderer loaded the supplement.
        assert!(matches!(service.resume_existing_locale(Ok(Some(test_owner())), Duration::ZERO).await,
            LocaleOpen::Activate { warning: Some(_) }));
        let inner = service.inner.lock().await;
        let watcher = &inner.as_ref().expect("reconnected watcher").directive_tx;
        assert!(!watcher.is_closed());
        assert_eq!(watcher.borrow().locale, Some(LocaleDirective::ZhCn));
    }

    #[tokio::test]
    async fn recovery_needs_a_fresh_verified_renderer_with_the_current_catalog() {
        let verified = DaemonStatus {
            locale_stamp: Some("new".into()),
            verified_locale_targets: 1,
            ..Default::default()
        };
        let (tx, rx) = watch::channel(verified.clone());
        let wait = ThemeService::wait_for_locale_recovery(rx.clone(), "new", Duration::ZERO);
        assert!(wait.await.unwrap_err().to_string().contains("超时"));
        for (stamp, count, expected) in [("old", 1, false), ("new", 0, false), ("new", 1, true)] {
            let (sender, receiver) = watch::channel(DaemonStatus::default());
            let wait =
                ThemeService::wait_for_locale_recovery(receiver, "new", Duration::from_secs(1));
            let publish = async move {
                tokio::task::yield_now().await;
                sender
                    .send(DaemonStatus {
                        locale_stamp: Some(stamp.into()),
                        verified_locale_targets: count,
                        ..Default::default()
                    })
                    .unwrap();
            };
            let (result, _) = tokio::join!(wait, publish);
            assert_eq!(result.is_ok(), expected);
        }
        drop(tx);
    }

    #[test]
    fn official_chinese_allows_an_idle_but_verified_supplement() {
        let payload = build_zh_cn_payload().unwrap();
        let mut report = LocaleRuntimeReport {
            version: 1,
            stamp: payload.stamp.clone(),
            observer_active: true,
            translated_nodes: 0,
            catalog_entries: payload.catalog_entries,
        };
        let result = verified_chinese_result(&payload, report.clone(), true).unwrap();
        assert_eq!(result.mode, LocaleMode::OfficialSupplemented);
        assert_eq!(result.translated_nodes, 0);
        assert!(verified_chinese_result(&payload, report.clone(), false).is_err());
        report.translated_nodes = 2;
        let fallback = verified_chinese_result(&payload, report.clone(), false).unwrap();
        assert_eq!(fallback.mode, LocaleMode::CompatibilityRuntime);
        report.observer_active = false;
        assert!(verified_chinese_result(&payload, report, true).is_err());
    }

    #[tokio::test]
    async fn replacing_a_process_rebinds_the_watcher_and_ignores_stale_failures() {
        let service = ThemeService::default();
        let first = test_owner();
        let next = LocaleOwner {
            started: first.started + 1,
            ..first.clone()
        };
        let old = service.watch_locale(&first).await;
        assert!(old.same_channel(&service.watch_locale(&first).await));
        let replacement = service.watch_locale(&next).await;
        assert!(!old.same_channel(&replacement));
        service.stop_watching(&first).await;
        assert!(replacement.same_channel(&service.watch_locale(&next).await));
        service.stop_watching(&next).await;
        assert!(service.inner.lock().await.is_none());
    }

    #[tokio::test]
    async fn a_failed_apply_never_starts_translation_in_other_windows() {
        let service = ThemeService::default();
        let result = || CodexLocaleApplyResult {
            mode: LocaleMode::OfficialSupplemented,
            locale: Some("zh-CN".into()),
            translated_nodes: 1,
            catalog_entries: 593,
        };
        let owner = test_owner();
        for current in [serde_json::Value::Null, serde_json::json!("fr-FR")] {
            let error = service
                .commit_locale(&owner, result(), current, |_| panic!("stale override"))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("setting-verification-failed"));
        }
        let error = service
            .commit_locale(&owner, result(), serde_json::json!("zh-CN"), |_| {
                Err(AppError::Internal("save failed".into()))
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("save failed"));
        assert!(service.inner.lock().await.is_none());
    }

    #[tokio::test]
    async fn failed_switch_recovers_only_a_previously_verified_chinese_watcher() {
        let service = ThemeService::default();
        let owner = test_owner();
        let chinese = serde_json::json!("zh-CN");
        service.recover_watcher(&owner, false, Some(&chinese)).await;
        service
            .recover_watcher(&owner, true, Some(&serde_json::json!("en-US")))
            .await;
        assert!(service.inner.lock().await.is_none());
        service.recover_watcher(&owner, true, Some(&chinese)).await;
        assert_eq!(service.inner.lock().await.as_ref().unwrap().owner, owner);
        service.stop_watching(&owner).await;
        service.recover_watcher(&owner, true, None).await;
        assert_eq!(service.inner.lock().await.as_ref().unwrap().owner, owner);
    }
}
