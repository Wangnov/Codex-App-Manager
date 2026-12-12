use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

use codex_win_engine::InstalledWindowsCodex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;

use crate::app::atomic_file;
use crate::app::config_health::{ConfigHealth, ConfigStatus, StoreLoadHealth};
use crate::app::diagnostics::Diagnostics;
use crate::app::disk::available_space;
use crate::app::install_tx::SelfUpdatePolicyTransition;
use crate::app::logging::redact_url;
use crate::app::mac_update::{
    cancel_macos_download, detect_existing_install_at_path as detect_macos_install_at_path,
    discard_macos_download, install_macos_historical_release,
    install_macos_with_network_and_phase_for_target, mac_adopt_path as adopt_macos_path,
    pause_macos_download, perform_macos_update_with_network_and_phase,
    plan_macos_update_with_network, resolve_macos_local_package, retry_macos_ancillary,
    stage_macos_update_with_network, uninstall_macos, AbortGuard as MacAbortGuard,
    HistoricalMacEvidence, HistoricalMacExpectation, InstalledCodex, MacInstallStatus,
    MacPerformReport, MacStageReport, MacUninstallReport, MacUpdateReport, PerformExpectation,
};
use crate::app::network;
use crate::app::op_phase::{OperationPhase, QuitPolicy};
use crate::app::operation_outcome::{AncillaryRetryReport, AncillaryRetryRequest};
use crate::app::oplock::{
    HistoricalResumeContext, HistoricalResumeExpectation, HistoricalResumeSelection,
    OperationCompletion, OperationError, OperationGuard, OperationKind, OperationManager,
    OperationProgress, OperationResumeContext, OperationResumeExpectation, OperationResumeKind,
    OperationSnapshot, OperationToken,
};
use crate::app::orange_api::{OrangeError, OrangeProxy};
use crate::app::orange_session::{OrangeKeyList, OrangeSessionView};
use crate::app::paths;
use crate::app::provenance::ProvenanceStore;
use crate::app::release_install::{
    fetch_catalog, local_package_from_resolved, resolve_confirmed_macos_local_asset,
    resolve_release_asset, verify_release_checksum, HistoricalReleaseCatalog, LocalReleasePackage,
    ReleaseArchitecture, ReleasePlatform, ResolvedReleaseAsset,
};
use crate::app::settings_store::AppSettings as PersistedAppSettings;
use crate::app::settings_store::{ProxyMode, UpdateSource};
use crate::app::url_guard::validate_custom_source;
use crate::app::win_update::{
    auto_stage_windows_update_with_install_mode_and_network, cancel_windows_download,
    detect_existing_windows_install_at_path as detect_windows_install_at_path,
    discard_windows_download, install_windows_historical_release, pause_windows_download,
    perform_windows_update_with_install_mode_network_and_phase,
    plan_windows_update_with_install_mode_and_network, resolve_windows_local_package,
    retry_windows_ancillary, stage_windows_update_with_install_mode_and_network,
    uninstall_windows_codex, win_adopt as adopt_windows_install,
    win_adopt_path as adopt_windows_path, win_install_status,
    DownloadProgress as WinDownloadProgress, HistoricalWinExpectation, OperationEvidence,
    WinAbortGuard, WinAutoStageReport, WinInstallStatus, WinPerformExpectation, WinPerformReport,
    WinStageReport, WinUninstallReport, WinUpdateReport,
};
use crate::domain::settings::AppSettings as DomainAppSettings;
use crate::domain::target::{Architecture, OperatingSystem, Target};
use crate::errors::{classify, AppError, CommandError, ErrorKind};
use crate::state::ManagerState;

static PROVIDER_COMMAND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static TRAECODE_COMMAND_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ALIGNMENT_COMMAND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static ALIGNMENT_RESTART_PERMIT: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

fn normalize_windows_source_base(raw: &str) -> Option<String> {
    let mut base = raw.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return None;
    }
    for suffix in [
        "/latest/manifest",
        "/latest/checksums",
        "/latest/win-unpacked",
        "/latest/win-arm64",
        "/latest/win-x64",
        "/latest/win",
        "/latest",
    ] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            base = stripped.trim_end_matches('/').to_string();
            break;
        }
    }
    (!base.is_empty()).then_some(base)
}

fn windows_endpoints_for_settings(
    state: &ManagerState,
) -> Result<crate::domain::manifest::MirrorEndpoints, AppError> {
    let mut saved = PersistedAppSettings::load();
    normalize_settings_for_target(&mut saved, &state.target);
    match saved.source {
        UpdateSource::Custom => {
            let base = if saved.custom_url.trim().is_empty() {
                state.settings.mirror_base_url.clone()
            } else {
                let normalized = validate_custom_source(&saved.custom_url).map_err(|e| {
                    let host = redact_url(&saved.custom_url);
                    log::warn!("url_guard rejected custom Windows source reason={e} host={host}");
                    AppError::Engine(e.to_string())
                })?;
                normalize_windows_source_base(&normalized)
                    .unwrap_or_else(|| state.settings.mirror_base_url.clone())
            };
            Ok(crate::domain::manifest::MirrorEndpoints::from_base_url(&base))
        }
        UpdateSource::Official => Err(AppError::Engine(
            "Windows official update source is not available yet; choose mirror, auto, or a custom source that serves latest/manifest, latest/checksums, and latest/win.".to_string(),
        )),
        // Windows currently depends on the mirror-style manifest/checksum/MSIX
        // endpoints. `auto` therefore resolves to the known-good mirror until an
        // official source exposes the same contract.
        UpdateSource::Auto | UpdateSource::Mirror => Ok(state.endpoints.clone()),
    }
}

fn normalize_settings_for_target(
    settings: &mut PersistedAppSettings,
    target: &crate::domain::target::Target,
) {
    if matches!(target.os, OperatingSystem::Windows) && settings.source == UpdateSource::Official {
        settings.source = UpdateSource::Auto;
    }
}

fn windows_install_mode_for_settings() -> String {
    let saved = PersistedAppSettings::load();
    if saved.windows_install_mode == "portable" {
        "portable".to_string()
    } else {
        "msix".to_string()
    }
}

fn orange_proxy_for_settings() -> Result<OrangeProxy, CommandError> {
    let saved = PersistedAppSettings::load();
    match saved.proxy_mode {
        ProxyMode::System => Ok(OrangeProxy::System),
        ProxyMode::Direct => Ok(OrangeProxy::Direct),
        ProxyMode::Custom => network::validated_custom_proxy(
            &saved.custom_proxy_url,
            crate::app::brand::SERVICE_NAME,
        )
        .map(OrangeProxy::Custom)
        .map_err(Into::into),
    }
}

fn orange_command_error(error: OrangeError) -> CommandError {
    CommandError {
        code: error.code().to_string(),
        message: error.to_string(),
        retry_after_unix: None,
    }
}

fn provider_command_error(error: crate::app::codex_provider::ProviderWriteError) -> CommandError {
    CommandError {
        code: error.code().to_string(),
        message: error.to_string(),
        retry_after_unix: None,
    }
}

fn opencodex_command_error(error: crate::app::opencodex::OpenCodexError) -> CommandError {
    CommandError {
        code: error.code().to_string(),
        message: error.to_string(),
        retry_after_unix: None,
    }
}

fn codex_model_config_command_error(
    error: crate::app::codex_model_config::CodexModelConfigError,
) -> CommandError {
    provider_command_error(error.into())
}

fn traecode_command_error(error: crate::app::traecode_cdp::TraeCodeError) -> CommandError {
    CommandError {
        code: error.code().to_string(),
        message: error.to_string(),
        retry_after_unix: None,
    }
}

fn alignment_command_error(
    error: crate::app::conversation_alignment::AlignmentError,
) -> CommandError {
    CommandError {
        code: error.code().to_string(),
        message: error.to_string(),
        retry_after_unix: None,
    }
}

fn elevation_command_error(error: crate::app::alignment_elevation::ElevationError) -> CommandError {
    CommandError {
        code: error.code().to_string(),
        message: error.to_string(),
        retry_after_unix: None,
    }
}

// Reserved for failures after Codex started with the requested Chromium locale.
fn codex_locale_command_error(error: AppError) -> CommandError {
    let message = error.to_string();
    let code = if message.contains("codex-locale-rollback-failed") {
        "codex_locale_rollback_failed"
    } else if message.contains("setting-verification-failed") {
        "codex_locale_setting_verification_failed"
    } else if message.contains("codex-locale-zero-translated-ui") {
        "codex_locale_zero_translated_ui"
    } else if message.contains("codex-locale-runtime-install-failed") {
        "codex_locale_runtime_install_failed"
    } else if message.contains("no verified Codex renderer") {
        "codex_locale_cdp_unavailable"
    } else {
        "codex_locale_apply_failed"
    };
    CommandError {
        code: code.to_string(),
        message,
        retry_after_unix: None,
    }
}

fn set_alignment_restart_permit(allowed: bool) {
    *ALIGNMENT_RESTART_PERMIT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = allowed;
}

fn alignment_restart_permitted() -> bool {
    *ALIGNMENT_RESTART_PERMIT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn alignment_paths() -> Result<crate::app::conversation_alignment::AlignmentPaths, CommandError> {
    paths::codex_home_dir()
        .map(crate::app::conversation_alignment::AlignmentPaths::from_codex_home)
        .ok_or(crate::app::conversation_alignment::AlignmentError::CodexHomeUnavailable)
        .map_err(alignment_command_error)
}

fn stop_alignment_desktop() -> Result<bool, crate::app::conversation_alignment::AlignmentError> {
    crate::app::codex_theme::stop_for_external_config_write()
        .map_err(|_| crate::app::conversation_alignment::AlignmentError::Mutation)
}

fn system_alignment_process_gate() -> crate::app::conversation_alignment::SystemAlignmentProcessGate
{
    crate::app::conversation_alignment::SystemAlignmentProcessGate::new(
        crate::app::codex_theme::installed_codex_path().ok(),
        stop_alignment_desktop,
    )
}

fn mac_network_config_for_settings() -> Result<codex_mac_engine::NetworkConfig, AppError> {
    network::mac_network_config(&PersistedAppSettings::load())
}

fn win_network_config_for_settings() -> Result<codex_win_engine::NetworkConfig, AppError> {
    network::win_network_config(&PersistedAppSettings::load())
}

enum HistoricalReleaseNetwork {
    Mac(codex_mac_engine::NetworkConfig),
    Windows(codex_win_engine::NetworkConfig),
}

impl HistoricalReleaseNetwork {
    fn fetch_text(&self, url: &str) -> Result<String, AppError> {
        match self {
            Self::Mac(network) => codex_mac_engine::sys::fetch_text_with_network(url, network)
                .map_err(|e| AppError::Engine(e.to_string())),
            Self::Windows(network) => codex_win_engine::fetch_text_with_network(url, network)
                .map_err(|e| AppError::Engine(e.to_string())),
        }
    }
}

fn historical_release_platform(state: &ManagerState) -> Result<ReleasePlatform, AppError> {
    match state.target.os {
        OperatingSystem::Macos => Ok(ReleasePlatform::Macos),
        OperatingSystem::Windows => Ok(ReleasePlatform::Windows),
        _ => Err(AppError::UnsupportedPlatform),
    }
}

fn historical_release_network(
    platform: ReleasePlatform,
) -> Result<HistoricalReleaseNetwork, AppError> {
    match platform {
        ReleasePlatform::Macos => Ok(HistoricalReleaseNetwork::Mac(
            mac_network_config_for_settings()?,
        )),
        ReleasePlatform::Windows => Ok(HistoricalReleaseNetwork::Windows(
            win_network_config_for_settings()?,
        )),
    }
}

fn parse_release_architecture(raw: &str) -> Result<ReleaseArchitecture, AppError> {
    ReleaseArchitecture::from_runtime(raw).ok_or_else(|| {
        AppError::Internal(format!("不支持的安装包架构：{raw}（仅支持 arm64 / x64）"))
    })
}

/// Reject a package architecture the current machine cannot execute. ARM64
/// hosts may intentionally install an x64 build through the platform's
/// compatibility layer, but an x64 host can never execute an ARM64 binary.
/// This is enforced in the command layer so a forged renderer cannot bypass
/// the picker UI and leave a signed-but-unlaunchable installation behind.
fn validate_historical_architecture(
    target: &Target,
    selected: ReleaseArchitecture,
) -> Result<(), AppError> {
    let x64_compatible = match (&target.os, target.arch, selected) {
        (OperatingSystem::Macos, Architecture::Arm64, ReleaseArchitecture::X64) => {
            crate::domain::target::macos_x64_compatibility_available()
        }
        (OperatingSystem::Windows, Architecture::Arm64, ReleaseArchitecture::X64) => {
            crate::domain::target::windows_x64_compatibility_available()
        }
        _ => true,
    };
    validate_historical_architecture_with_compatibility(target, selected, x64_compatible)
}

fn validate_historical_architecture_with_compatibility(
    target: &Target,
    selected: ReleaseArchitecture,
    x64_compatible: bool,
) -> Result<(), AppError> {
    let supported = match (target.arch, selected) {
        (Architecture::X64, ReleaseArchitecture::X64) => true,
        (Architecture::Arm64, ReleaseArchitecture::Arm64) => true,
        (Architecture::Arm64, ReleaseArchitecture::X64) => x64_compatible,
        _ => false,
    };
    if supported {
        Ok(())
    } else if matches!(
        (target.os.clone(), target.arch, selected),
        (
            OperatingSystem::Macos,
            Architecture::Arm64,
            ReleaseArchitecture::X64
        )
    ) {
        Err(AppError::Engine(
            "当前 Apple Silicon 设备未安装或无法使用 Rosetta 2，拒绝替换为无法运行的 x64 Codex；请改选 arm64，或先安装 Rosetta 2"
                .to_string(),
        ))
    } else if matches!(
        (target.os.clone(), target.arch, selected),
        (
            OperatingSystem::Windows,
            Architecture::Arm64,
            ReleaseArchitecture::X64
        )
    ) {
        Err(AppError::Engine(
            "当前 Windows ARM64 设备不支持 x64 仿真，拒绝替换为无法运行的 x64 Codex；请改选 arm64，或升级到支持 x64 仿真的 Windows 版本"
                .to_string(),
        ))
    } else {
        Err(AppError::Engine(format!(
            "安装包架构 {} 无法在当前设备架构 {:?} 上运行",
            selected.as_str(),
            target.arch
        )))
    }
}

fn historical_package_start_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let downloads = PathBuf::from(home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Apply the explicit choice from the historical-install confirmation before
/// the native installer can launch the selected Codex build. Mirrors the
/// Settings command's ordering: platform state first, then durable settings.
fn persist_historical_self_update_policy(disabled: bool) -> Result<(), AppError> {
    crate::app::codex_self_update::sync_and_persist_setting(disabled)
}

/// Undo a historical-install policy change after the install itself fails. The
/// platform sync is unconditional: the forward sync may have changed the current
/// process or user environment before a later platform/save step returned an
/// error while the settings file still contains the old value.
fn restore_historical_self_update_policy(previous: bool) -> Result<(), AppError> {
    crate::app::codex_self_update::sync_and_persist_setting(previous)
}

fn rollback_historical_policy_after_failure(previous: bool, primary: AppError) -> AppError {
    match restore_historical_self_update_policy(previous) {
        Ok(()) => primary,
        Err(rollback) => AppError::Internal(format!(
            "{primary}；同时恢复安装前的 Codex 自更新策略失败：{rollback}"
        )),
    }
}

/// A stale expectation proves that the retained resume context can no longer be
/// authorized. Clear it in the backend as well as the renderer so a reload
/// cannot resurrect an unrecoverable pause forever.
fn invalidate_retained_pause_if_stale(operations: &OperationManager, error: &AppError) {
    if matches!(error, AppError::StaleExpectation(_)) {
        operations.clear_paused_snapshot();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum HistoricalPolicyInstallState {
    PreCommit = 0,
    Mutated = 1,
    RolledBack = 2,
    OutcomeUnknown = 3,
}

impl HistoricalPolicyInstallState {
    fn load(state: &AtomicU8) -> Self {
        match state.load(Ordering::SeqCst) {
            1 => Self::Mutated,
            2 => Self::RolledBack,
            3 => Self::OutcomeUnknown,
            _ => Self::PreCommit,
        }
    }

    fn store(self, state: &AtomicU8) {
        state.store(self as u8, Ordering::SeqCst);
    }

    fn policy_may_be_restored(self) -> bool {
        matches!(self, Self::PreCommit | Self::RolledBack)
    }
}

fn record_macos_policy_install_state(state: &AtomicU8, evidence: HistoricalMacEvidence) {
    match evidence {
        HistoricalMacEvidence::MutationStarted => {
            HistoricalPolicyInstallState::Mutated.store(state)
        }
        // macOS atomic-swap rollback is the only platform mutation in this path,
        // so its explicit recovery evidence makes restoring the old policy safe.
        HistoricalMacEvidence::MutationRolledBack => {
            HistoricalPolicyInstallState::RolledBack.store(state)
        }
    }
}

fn record_windows_policy_install_state(state: &AtomicU8, evidence: OperationEvidence) {
    let current = HistoricalPolicyInstallState::load(state);
    let next = match evidence {
        OperationEvidence::OutcomeAmbiguous => HistoricalPolicyInstallState::OutcomeUnknown,
        // Add-AppxPackage may already be outcome-unknown before a later portable
        // fallback starts. Portable evidence cannot erase that system ambiguity.
        OperationEvidence::MutationStarted
            if current != HistoricalPolicyInstallState::OutcomeUnknown =>
        {
            HistoricalPolicyInstallState::Mutated
        }
        OperationEvidence::MutationRolledBack
            if current == HistoricalPolicyInstallState::Mutated =>
        {
            HistoricalPolicyInstallState::RolledBack
        }
        _ => current,
    };
    next.store(state);
}

fn historical_resume_context(
    resolved: &ResolvedReleaseAsset,
    local_path: Option<&Path>,
    block_updates: bool,
    expectation: HistoricalResumeExpectation,
    install_root: Option<&str>,
) -> HistoricalResumeContext {
    HistoricalResumeContext {
        selection: HistoricalResumeSelection {
            release_tag: resolved.release_tag.clone(),
            version: resolved.version.clone(),
            asset_name: resolved.name.clone(),
            architecture: resolved.architecture,
            format: resolved.format,
            package_version: resolved.package_version.clone(),
            local_path: local_path.map(|path| path.to_string_lossy().into_owned()),
            local_file_name: local_path.and_then(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_string)
            }),
        },
        block_updates,
        expectation,
        install_root: install_root.map(str::to_string),
    }
}

// Manager self-update commands are intentionally absent from local branded builds.

fn windows_domain_settings_for_persisted(state: &ManagerState) -> DomainAppSettings {
    windows_launch_settings(&PersistedAppSettings::load(), state.settings.clone())
}

pub(crate) fn windows_launch_settings(
    saved: &PersistedAppSettings,
    mut settings: DomainAppSettings,
) -> DomainAppSettings {
    settings.install_root = saved.install_root.clone();
    settings.disable_codex_self_updates = saved.disable_codex_self_updates;
    settings.locale = saved.codex_locale.clone();
    settings.locale_compatibility = saved.codex_locale_compatibility;
    settings.codex_launch_arguments = saved.codex_launch_arguments.clone();
    settings.codex_launch_environment = saved.codex_launch_environment.clone();
    settings
}

fn dialog_start_dir(path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_dir() {
        return path;
    }
    path.parent()
        .filter(|parent| parent.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(PersistedAppSettings::load().install_root))
}

fn mac_existing_install_start_dir() -> PathBuf {
    let system = PathBuf::from("/Applications");
    if system.is_dir() {
        return system;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let user_apps = PathBuf::from(home).join("Applications");
        if user_apps.is_dir() {
            return user_apps;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

const MIN_PORTABLE_FREE_SPACE_BYTES: u64 = 1_073_741_824;
const INSTALL_LOCATION_PROBE_PREFIX: &str = ".codex-manager-install-test-";

fn begin_guard(state: &ManagerState, kind: OperationKind) -> Result<OperationGuard, CommandError> {
    state
        .operations
        .begin(kind)
        .map_err(|err| {
            log::warn!(
                "failed to acquire operation guard kind={} error={err}",
                kind.as_str()
            );
            AppError::from(err)
        })
        .map_err(Into::into)
}

struct DetachedGuard {
    completion_tracking: bool,
    operations: OperationManager,
    succeeded: bool,
    token: Option<OperationToken>,
}

impl DetachedGuard {
    fn validate_tracked(state: &ManagerState, token: OperationToken) -> Result<Self, CommandError> {
        Self::validate_inner(state, token, true)
    }

    fn validate_inner(
        state: &ManagerState,
        token: OperationToken,
        completion_tracking: bool,
    ) -> Result<Self, CommandError> {
        let operations = state.operations.clone();
        operations
            .validate(&token)
            .map_err(destructive_token_error)?;
        Ok(Self {
            completion_tracking,
            operations,
            succeeded: false,
            token: Some(token),
        })
    }

    fn validate_with_phase(
        state: &ManagerState,
        token: OperationToken,
        phase: OperationPhase,
    ) -> Result<Self, CommandError> {
        let operations = state.operations.clone();
        operations
            .validate_with_phase(&token, phase)
            .map_err(destructive_token_error)?;
        Ok(Self {
            completion_tracking: false,
            operations,
            succeeded: false,
            token: Some(token),
        })
    }

    fn mark_succeeded(&mut self) {
        self.succeeded = true;
    }

    fn set_phase(&self, phase: OperationPhase) {
        if let Some(token) = self.token.as_ref() {
            let _ = self.operations.set_phase(token, phase);
        }
    }

    fn token_clone(&self) -> Option<OperationToken> {
        self.token.clone()
    }

    fn operations(&self) -> OperationManager {
        self.operations.clone()
    }

    fn confirm_pause_if_cancelled(&self, error: &AppError) {
        if classify(&error.to_string()) != ErrorKind::Cancelled {
            return;
        }
        if let Some(token) = self.token.as_ref() {
            if let Err(confirm_error) = self.operations.confirm_pause(token) {
                log::error!("failed to confirm terminal paused download: {confirm_error}");
            }
        }
    }

    fn mark_outcome_ambiguous_if_noninterruptible(&self) {
        if !self.operations.phase().is_point_of_no_return() {
            return;
        }
        if let Some(token) = self.token.as_ref() {
            if let Err(error) = self.operations.mark_outcome_ambiguous(token) {
                log::error!("failed to mark terminal operation outcome ambiguous: {error}");
            }
        }
    }
}

/// Progress payload emitted on the download event bus. Includes the operation
/// id so a reloaded frontend can reject late events from a previous op.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadProgressEvent {
    downloaded: u64,
    total: u64,
    source: String,
    operation_id: String,
}

fn emit_op_download_progress(
    app: &AppHandle,
    operations: &OperationManager,
    token: &OperationToken,
    channel: &str,
    downloaded: u64,
    total: u64,
    source: String,
) {
    let progress = OperationProgress {
        downloaded,
        total,
        source: source.clone(),
    };
    let _ = operations.set_progress(token, progress);
    // Bytes in flight ⇒ downloading phase (unless already past it).
    if total > 0 && downloaded < total {
        let _ = operations.set_phase(token, OperationPhase::Downloading);
    }
    let _ = app.emit(
        channel,
        DownloadProgressEvent {
            downloaded,
            total,
            source,
            operation_id: token.0.clone(),
        },
    );
}

impl Drop for DetachedGuard {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            if self.completion_tracking {
                if let Err(error) = self.operations.record_completion(&token, self.succeeded) {
                    log::error!("failed to record terminal operation outcome: {error}");
                }
            }
            let _ = self.operations.end(token);
        }
    }
}

fn destructive_token_error(err: OperationError) -> CommandError {
    match err {
        OperationError::InvalidToken => {
            log::warn!("destructive token validation failed");
            AppError::StaleExpectation("操作令牌无效或已过期，请重新检查后再确认".to_string())
                .into()
        }
        other => {
            log::warn!("destructive token rejected error={other}");
            AppError::from(other).into()
        }
    }
}

fn refresh_config_health(state: &ManagerState) -> ConfigHealth {
    let (_, settings_health) = PersistedAppSettings::load_with_health();
    let (_, provenance_health) = ProvenanceStore::load_with_health();
    let health =
        ConfigHealth::from_parts(settings_health, provenance_health).with_live_backup_flags();
    let mut slot = state
        .config_health
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    *slot = health.clone();
    health
}

fn config_path(which: &str) -> Result<PathBuf, AppError> {
    match which {
        "settings" => paths::settings_path()
            .ok_or_else(|| AppError::Internal("无法定位 settings.json 数据目录".to_string())),
        "provenance" => paths::provenance_path()
            .ok_or_else(|| AppError::Internal("无法定位 provenance.json 数据目录".to_string())),
        _ => Err(AppError::Internal(
            "配置类型必须是 settings 或 provenance".to_string(),
        )),
    }
}

fn auto_stage_busy_report(enabled: bool, allow_metered: bool) -> WinAutoStageReport {
    WinAutoStageReport {
        enabled,
        allow_metered,
        attempted: false,
        skipped: true,
        reason: "operation-busy".to_string(),
        stage: None,
        capabilities: None,
        notes: vec![
            "Automatic Windows pre-download was skipped because another operation is running."
                .to_string(),
        ],
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn path_is_equal_or_child(path: &Path, root: &Path) -> bool {
    let path = path_key(path);
    let root = path_key(root);
    path == root || path.starts_with(&format!("{root}\\"))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontendErrorPayload {
    kind: String,
    message: String,
    stack: Option<String>,
    component_stack: Option<String>,
}

#[cfg(windows)]
fn protected_windows_roots() -> Vec<PathBuf> {
    [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
        "SystemRoot",
        "WINDIR",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .filter(|value| !value.is_empty())
    .map(PathBuf::from)
    .collect()
}

#[cfg(not(windows))]
fn protected_windows_roots() -> Vec<PathBuf> {
    Vec::new()
}

fn is_filesystem_root(path: &Path) -> bool {
    path.parent().is_none() || (path.has_root() && path.components().count() <= 2)
}

fn is_protected_install_root(path: &Path) -> bool {
    is_filesystem_root(path)
        || protected_windows_roots()
            .iter()
            .any(|root| path_is_equal_or_child(path, root))
}

fn is_existing_codex_portable_root(path: &Path) -> bool {
    // Identity-gated (entry exe + AppxManifest Identity == OpenAI.Codex): a
    // directory that merely contains a ChatGPT.exe (e.g. an unpacked ChatGPT
    // Classic) must not be treated as a replaceable Codex install.
    codex_win_engine::detect_portable_install(path).is_some()
}

fn directory_is_empty(path: &Path) -> Result<bool, AppError> {
    let mut entries = std::fs::read_dir(path)
        .map_err(|e| AppError::Internal(format!("读取安装位置失败: {e}")))?;
    Ok(entries.next().is_none())
}

/// Probe the operation the portable installer ultimately needs: create a
/// non-empty child directory and atomically rename it beside the install root.
/// A plain file write inside an existing install only proves file creation; it
/// does not prove the parent grants directory replacement/delete-child rights.
fn probe_install_parent_replace(path: &Path) -> Result<PathBuf, AppError> {
    let requested_parent = path.parent().unwrap_or(path);
    let probe_dir = nearest_existing_dir(requested_parent);
    let probe_id = uuid::Uuid::new_v4();
    let source = probe_dir.join(format!("{INSTALL_LOCATION_PROBE_PREFIX}{probe_id}-source"));
    let destination = probe_dir.join(format!(
        "{INSTALL_LOCATION_PROBE_PREFIX}{probe_id}-destination"
    ));

    let probe_result = (|| -> std::io::Result<()> {
        std::fs::create_dir(&source)?;
        std::fs::write(source.join("probe"), b"ok")?;
        codex_win_engine::rename_directory_with_retry(
            "probe install parent directory rename",
            &source,
            &destination,
        )?;
        Ok(())
    })();

    // Validation must remain side-effect free. Clean both names because the
    // probe can fail before or after the rename boundary.
    let source_cleanup = if source.exists() {
        codex_win_engine::remove_directory_all_with_retry(
            "clean install parent source probe",
            &source,
        )
    } else {
        Ok(())
    };
    let destination_cleanup = if destination.exists() {
        codex_win_engine::remove_directory_all_with_retry(
            "clean install parent destination probe",
            &destination,
        )
    } else {
        Ok(())
    };

    let cleanup_result = source_cleanup.and(destination_cleanup);
    match (probe_result, cleanup_result) {
        (Ok(()), Ok(())) => {}
        (Err(probe_err), Ok(())) => {
            return Err(AppError::Internal(format!(
                "安装位置父目录不可写或不支持目录替换: {probe_err}"
            )));
        }
        (Ok(()), Err(cleanup_err)) => {
            return Err(AppError::Internal(format!(
                "安装位置探测目录清理失败: {cleanup_err}"
            )));
        }
        (Err(probe_err), Err(cleanup_err)) => {
            return Err(AppError::Internal(format!(
                "安装位置父目录不可写或不支持目录替换: {probe_err}; 探测目录清理也失败: {cleanup_err}"
            )));
        }
    }
    Ok(probe_dir)
}

fn validate_install_root_path(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Internal("安装位置不能为空".to_string()));
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(AppError::Internal("安装位置必须是绝对路径".to_string()));
    }
    if path.exists() && !path.is_dir() {
        return Err(AppError::Internal("安装位置必须是文件夹".to_string()));
    }
    if is_protected_install_root(&path) {
        return Err(AppError::Internal(
            "安装位置不能放在系统目录、管理员目录或磁盘根目录".to_string(),
        ));
    }
    if path.exists() && !directory_is_empty(&path)? && !is_existing_codex_portable_root(&path) {
        return Err(AppError::Internal(
            "安装位置必须是空文件夹，或已有的 Codex 免安装版目录".to_string(),
        ));
    }
    // Probe parent-level directory creation and rename WITHOUT creating the
    // requested target itself. This mirrors the install swap and also gives us
    // the same-volume ancestor for the free-space check.
    let probe_dir = probe_install_parent_replace(&path)?;
    if let Some(free) = available_space(&probe_dir)? {
        if free < MIN_PORTABLE_FREE_SPACE_BYTES {
            return Err(AppError::Internal(
                "安装位置所在磁盘剩余空间不足".to_string(),
            ));
        }
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Nearest existing directory at or above `path`. Lets us probe writability and
/// free space for a not-yet-created install root without creating it.
fn nearest_existing_dir(path: &Path) -> PathBuf {
    let mut cur = path;
    loop {
        if cur.is_dir() {
            return cur.to_path_buf();
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => return cur.to_path_buf(),
        }
    }
}

fn install_root_from_picked_dir(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Internal("安装位置不能为空".to_string()));
    }
    let selected = PathBuf::from(trimmed);
    if !selected.is_absolute() {
        return Err(AppError::Internal("安装位置必须是绝对路径".to_string()));
    }
    if selected.exists() && !selected.is_dir() {
        return Err(AppError::Internal("安装位置必须是文件夹".to_string()));
    }
    if is_filesystem_root(&selected) || is_protected_install_root(&selected) {
        return validate_install_root_path(trimmed);
    }
    if selected.exists()
        && selected.is_dir()
        && !directory_is_empty(&selected)?
        && !is_existing_codex_portable_root(&selected)
    {
        return validate_install_root_path(&selected.join("Codex").to_string_lossy());
    }
    validate_install_root_path(trimmed)
}

/// Read-only historical package catalog. Only assets with a GitHub SHA-256
/// digest and a pinned, expected repository URL are returned to the frontend.
#[tauri::command]
pub async fn historical_release_catalog(
    state: State<'_, ManagerState>,
    architecture: String,
) -> Result<HistoricalReleaseCatalog, CommandError> {
    let architecture = parse_release_architecture(&architecture)?;
    validate_historical_architecture(&state.target, architecture)?;
    let platform = historical_release_platform(&state)?;
    let network = historical_release_network(platform)?;
    tauri::async_runtime::spawn_blocking(move || {
        fetch_catalog(platform, architecture, &|url| network.fetch_text(url))
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// Pick a local DMG/ZIP/MSIX and verify it entirely through the native platform
/// trust chain. This path intentionally performs no GitHub or Sparkle request.
#[tauri::command]
pub async fn historical_pick_local_package(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
    architecture: String,
) -> Result<Option<LocalReleasePackage>, CommandError> {
    let architecture = parse_release_architecture(&architecture)?;
    validate_historical_architecture(&state.target, architecture)?;
    let platform = historical_release_platform(&state)?;
    let start_dir = historical_package_start_dir();
    tauri::async_runtime::spawn_blocking(
        move || -> Result<Option<LocalReleasePackage>, AppError> {
            let builder = app
                .dialog()
                .file()
                .set_title("选择从 GitHub Release 下载的 Codex 安装包")
                .set_directory(start_dir);
            let selected = match platform {
                ReleasePlatform::Macos => builder.add_filter("Codex DMG / ZIP", &["dmg", "zip"]),
                ReleasePlatform::Windows => builder.add_filter("Codex MSIX", &["msix"]),
            }
            .blocking_pick_file()
            .and_then(|path| path.into_path().ok());
            let Some(path) = selected else {
                return Ok(None);
            };
            let resolved = match platform {
                ReleasePlatform::Macos => resolve_macos_local_package(&path, architecture),
                ReleasePlatform::Windows => resolve_windows_local_package(&path, architecture),
            }?;
            Ok(Some(local_package_from_resolved(&path, &resolved)))
        },
    )
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// macOS-only: detect the installed Codex build, read the Sparkle appcast, and
/// return an update plan (delta vs full). Read-only — performs no install.
#[tauri::command]
pub async fn mac_plan_update(
    simulated_build: Option<u64>,
) -> Result<MacUpdateReport, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    // Off the main thread: the appcast fetch (plus the auto-source official
    // probe) is network IO — running it inline froze the webview, so the
    // re-check spinner never animated ("卡一下没动画").
    let network = mac_network_config_for_settings()?;
    tauri::async_runtime::spawn_blocking(move || {
        plan_macos_update_with_network(simulated_build, &network)
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// macOS-only: plan + download + size/EdDSA verify into staging. Non-destructive
/// (no apply/swap). Runs the blocking download off the main thread.
#[tauri::command]
pub async fn mac_stage_update(
    state: State<'_, ManagerState>,
    simulated_build: Option<u64>,
) -> Result<MacStageReport, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::Update)?;
    let network = mac_network_config_for_settings()?;
    tauri::async_runtime::spawn_blocking(move || {
        stage_macos_update_with_network(simulated_build, &network)
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// Locate the vendored Sparkle `BinaryDelta` tool, if present: an explicit
/// `CODEX_BINARY_DELTA` override first (testing / a system Sparkle), then the app
/// bundle's resources. Returns `None` when it isn't found — a *full*-package
/// update doesn't need it, so resolution is best-effort and only the delta path
/// errors on a genuine miss.
fn resolve_binary_delta(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("CODEX_BINARY_DELTA") {
        let pb = std::path::PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    for rel in ["resources/BinaryDelta", "BinaryDelta"] {
        if let Ok(res) = app
            .path()
            .resolve(rel, tauri::path::BaseDirectory::Resource)
        {
            if res.exists() {
                return Some(res);
            }
        }
    }
    None
}

/// macOS-only **destructive** update: download+verify → reconstruct → codesign
/// gate → graceful quit → atomic same-volume swap → health-check → relaunch (or
/// rollback). Requires an explicit `confirm: true` from a UI second confirmation;
/// runs the blocking work off the main thread.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacPerformResumeExpectation {
    from_build: u64,
    to_build: u64,
    path: String,
    from_version: String,
    to_version: String,
}

#[tauri::command]
pub async fn mac_perform_update(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
    confirm: bool,
    token: OperationToken,
    expected: MacPerformResumeExpectation,
) -> Result<MacPerformReport, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    if !confirm {
        return Err(
            AppError::Internal("拒绝执行：破坏性更新必须带显式 confirm".to_string()).into(),
        );
    }
    let mut op = DetachedGuard::validate_tracked(&state, token)?;
    op.set_phase(OperationPhase::Preparing);
    // Best-effort: a full-package update needs no delta tool, so don't reject the
    // whole operation when it's absent — only the delta branch requires it.
    let binary_delta = resolve_binary_delta(&app);
    // The user confirmed a specific target; the backend re-verifies reality still
    // matches before the destructive swap (guards a TOCTOU vs appcast refresh /
    // Codex self-update between confirm and execute).
    let engine_expected = PerformExpectation {
        from_build: expected.from_build,
        to_build: expected.to_build,
        install_path: expected.path.clone(),
    };
    if let Some(token) = op.token_clone() {
        state
            .operations
            .set_resume_context(
                &token,
                OperationResumeContext {
                    kind: OperationResumeKind::Perform,
                    install_root: None,
                    expectation: OperationResumeExpectation::Macos {
                        current_build: Some(expected.from_build),
                        target_build: expected.to_build,
                        install_path: Some(expected.path),
                        current_version: Some(expected.from_version),
                        target_version: expected.to_version,
                    },
                },
            )
            .map_err(AppError::from)?;
    }
    let progress_app = app.clone();
    let network = mac_network_config_for_settings()?;
    let ops = op.operations();
    let phase_token = op.token_clone();
    let progress_token = phase_token.clone();
    let progress_ops = ops.clone();
    let result = match tauri::async_runtime::spawn_blocking(move || {
        let report = move |p: crate::app::mac_update::DownloadProgress| {
            if let Some(token) = progress_token.as_ref() {
                emit_op_download_progress(
                    &progress_app,
                    &progress_ops,
                    token,
                    "mac://download-progress",
                    p.downloaded,
                    p.total,
                    p.source,
                );
            } else {
                let _ = progress_app.emit("mac://download-progress", p);
            }
        };
        let phase_hook = |phase: OperationPhase| {
            if let Some(token) = phase_token.as_ref() {
                let _ = ops.set_phase(token, phase);
            }
        };
        perform_macos_update_with_network_and_phase(
            binary_delta,
            engine_expected,
            &report,
            &network,
            Some(&phase_hook),
        )
    })
    .await
    {
        Ok(result) => result,
        Err(error) => Err(AppError::Internal(format!("join: {error}"))),
    };
    match result {
        Ok(mut report) => {
            if let Some(warning) = locale_recovery_warning(&state, &report.locale_relaunched).await {
                report.warning = Some(match report.warning {
                    Some(existing) => format!("{existing}\n{warning}"),
                    None => warning,
                });
            }
            op.mark_succeeded();
            Ok(report)
        }
        Err(error) => {
            op.confirm_pause_if_cancelled(&error);
            op.mark_outcome_ambiguous_if_noninterruptible();
            invalidate_retained_pause_if_stale(&state.operations, &error);
            Err(error.into())
        }
    }
}

/// macOS-only: classify the installed Codex (managed / external / none).
#[tauri::command]
pub fn mac_status(state: State<'_, ManagerState>) -> Result<MacInstallStatus, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Macos) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    Ok(crate::app::mac_update::mac_install_status())
}

/// macOS-only: adopt the detected external install (after explicit user consent).
#[tauri::command]
pub fn mac_adopt(state: State<'_, ManagerState>) -> Result<MacInstallStatus, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Macos) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::Adopt)?;
    crate::app::mac_update::mac_adopt().map_err(Into::into)
}

/// macOS-only: let the user pick an existing Codex install and validate it.
/// The bundle may be named Codex.app or (post-rebrand) ChatGPT.app — validation
/// is by CFBundleIdentifier, so ChatGPT Classic is rejected with a clear error.
#[tauri::command]
pub async fn mac_pick_existing_install(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
) -> Result<Option<InstalledCodex>, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Macos) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let start_dir = mac_existing_install_start_dir();
    let selected = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择 Codex 应用（Codex.app 或 ChatGPT.app）")
            .set_directory(start_dir)
            .blocking_pick_file()
            .map(|path| {
                path.into_path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| AppError::Internal(format!("读取选择的应用失败: {e}")))
            })
            .transpose()
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))??;
    selected
        .as_deref()
        .map(|path| detect_macos_install_at_path(Path::new(path)))
        .transpose()
        .map_err(Into::into)
}

/// macOS-only: adopt the user-selected Codex.app path.
#[tauri::command]
pub fn mac_adopt_path(
    state: State<'_, ManagerState>,
    path: String,
) -> Result<MacInstallStatus, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Macos) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::Adopt)?;
    adopt_macos_path(Path::new(&path)).map_err(Into::into)
}

/// The Windows shortcut may have no visible manager window. Surface a locale
/// warning natively and keep the original successful launch result.
fn show_locale_warning(app: &AppHandle, message: String) {
    log::warn!("Codex localization: {message}");
    app.dialog()
        .message(message)
        .title(crate::app::brand::PRODUCT_NAME)
        .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
        .show(|_| {});
}

fn locale_open_handled(
    outcome: crate::app::codex_theme::LocaleOpen,
    warn: impl FnOnce(String),
) -> bool {
    use crate::app::codex_theme::LocaleOpen;
    let (handled, warning) = match outcome {
        LocaleOpen::Activate { warning } => (false, warning),
        LocaleOpen::Launched { warning } => (true, warning),
    };
    if let Some(message) = warning {
        warn(message);
    }
    handled
}

/// macOS-only: open the installed Codex.app (explicit 〔打开 Codex〕 action).
/// A persisted compatibility locale starts its runtime when the updater is idle.
#[tauri::command]
pub async fn mac_launch_codex(
    app: AppHandle,
    state: State<'_, ManagerState>,
) -> Result<(), CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let settings = PersistedAppSettings::load();
    if settings.has_codex_customization() && state.operations.snapshot().is_none() {
        let localized =
            crate::app::codex_theme::open_with_locale(&state.codex_theme, &settings)
                .await?;
        if locale_open_handled(localized, |message| show_locale_warning(&app, message)) {
            return Ok(());
        }
    }
    tauri::async_runtime::spawn_blocking(crate::app::mac_update::launch_codex)
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))?
        .map_err(Into::into)
}

/// macOS-only: fresh-install the latest Codex (full package) into /Applications.
/// Runs the blocking download/verify/install off the main thread.
#[tauri::command]
pub async fn mac_install(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
    expected_target_build: u64,
    expected_target_version: String,
) -> Result<MacInstallStatus, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let op = begin_guard(&state, OperationKind::Install)?;
    let token = op.token().clone();
    let ops = state.operations.clone();
    let _ = ops.set_phase(&token, OperationPhase::Preparing);
    ops.set_resume_context(
        &token,
        OperationResumeContext {
            kind: OperationResumeKind::Install,
            install_root: None,
            expectation: OperationResumeExpectation::Macos {
                current_build: None,
                target_build: expected_target_build,
                install_path: None,
                current_version: None,
                target_version: expected_target_version,
            },
        },
    )
    .map_err(AppError::from)?;
    let network = match mac_network_config_for_settings() {
        Ok(network) => network,
        Err(error) => {
            if let Err(record_error) = ops.record_completion(&token, false) {
                log::error!("failed to record terminal macOS install outcome: {record_error}");
            }
            return Err(error.into());
        }
    };
    let progress_token = token.clone();
    let progress_ops = ops.clone();
    let phase_token = token.clone();
    let phase_ops = ops.clone();
    let result = match tauri::async_runtime::spawn_blocking(move || {
        let report = move |p: crate::app::mac_update::DownloadProgress| {
            emit_op_download_progress(
                &app,
                &progress_ops,
                &progress_token,
                "mac://download-progress",
                p.downloaded,
                p.total,
                p.source,
            );
        };
        let phase_hook = |phase: OperationPhase| {
            let _ = phase_ops.set_phase(&phase_token, phase);
        };
        install_macos_with_network_and_phase_for_target(
            &report,
            &network,
            Some(&phase_hook),
            Some(expected_target_build),
        )
    })
    .await
    {
        Ok(result) => result,
        Err(error) => Err(AppError::Internal(format!("join: {error}"))),
    };
    match result {
        Ok(status) => {
            if let Err(error) = ops.record_completion(&token, true) {
                log::error!("failed to record terminal macOS install outcome: {error}");
            }
            Ok(status)
        }
        Err(error) => {
            if classify(&error.to_string()) == ErrorKind::Cancelled {
                if let Err(confirm_error) = ops.confirm_pause(&token) {
                    log::error!("failed to confirm terminal paused download: {confirm_error}");
                }
            }
            if ops.phase().is_point_of_no_return() {
                if let Err(mark_error) = ops.mark_outcome_ambiguous(&token) {
                    log::error!(
                        "failed to mark terminal macOS install outcome ambiguous: {mark_error}"
                    );
                }
            }
            if let Err(record_error) = ops.record_completion(&token, false) {
                log::error!("failed to record terminal macOS install outcome: {record_error}");
            }
            invalidate_retained_pause_if_stale(&ops, &error);
            Err(error.into())
        }
    }
}

/// macOS-only historical/offline install. The selected tag/asset is rebound to
/// a fresh GitHub API response, GitHub digest must agree with SHA256SUMS when
/// that older release publishes one, and the existing atomic replacement +
/// rollback model handles both upgrade/downgrade.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn mac_install_historical_release(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
    confirm: bool,
    token: OperationToken,
    release_tag: String,
    asset_name: String,
    local_path: Option<String>,
    architecture: String,
    block_updates: bool,
    expected_current_path: Option<String>,
    expected_current_build: Option<u64>,
) -> Result<MacInstallStatus, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    if !confirm {
        return Err(
            AppError::Internal("拒绝执行：历史版本安装必须带显式 confirm".to_string()).into(),
        );
    }
    if expected_current_path.is_some() != expected_current_build.is_some() {
        return Err(AppError::StaleExpectation(
            "当前 macOS 安装快照不完整，请重新检查后再确认".to_string(),
        )
        .into());
    }
    let architecture = parse_release_architecture(&architecture)?;
    validate_historical_architecture(&state.target, architecture)?;
    let mut op = DetachedGuard::validate_tracked(&state, token)?;
    op.set_phase(OperationPhase::Preparing);
    // Own the preparing-phase cancel latch before any GitHub/tag/checksum or
    // local-package resolution can fail. The installer creates a nested guard;
    // reference counting keeps that inner return from clearing this command's
    // cancellation, and this outer scope always resets it on every early exit.
    let _abort_scope = MacAbortGuard::new();
    let local_path = local_path.map(PathBuf::from);
    let network = if local_path.is_some() {
        codex_mac_engine::NetworkConfig::system()
    } else {
        mac_network_config_for_settings()?
    };
    let progress_app = app.clone();
    let ops = op.operations();
    let phase_token = op.token_clone();
    let progress_token = phase_token.clone();
    let progress_ops = ops.clone();
    let expected = HistoricalMacExpectation {
        current_path: expected_current_path,
        current_build: expected_current_build,
    };
    let previous_block_updates = PersistedAppSettings::load().disable_codex_self_updates;
    let policy_transition =
        (previous_block_updates != block_updates).then_some(SelfUpdatePolicyTransition {
            previous_disabled: previous_block_updates,
            requested_disabled: block_updates,
        });
    let policy_attempted = Arc::new(AtomicBool::new(false));
    let policy_attempted_worker = Arc::clone(&policy_attempted);
    let policy_attempted_rollback = Arc::clone(&policy_attempted);
    let policy_restored_after_rollback = Arc::new(AtomicBool::new(false));
    let policy_restored_worker = Arc::clone(&policy_restored_after_rollback);
    let policy_install_state =
        Arc::new(AtomicU8::new(HistoricalPolicyInstallState::PreCommit as u8));
    let policy_install_state_worker = Arc::clone(&policy_install_state);
    let report = tauri::async_runtime::spawn_blocking(move || {
        let fetch = |url: &str| {
            codex_mac_engine::sys::fetch_text_with_network(url, &network)
                .map_err(|e| AppError::Engine(e.to_string()))
        };
        let resolved = if let Some(path) = local_path.as_ref() {
            resolve_confirmed_macos_local_asset(path, &release_tag, &asset_name, architecture)?
        } else {
            let resolved = resolve_release_asset(
                &release_tag,
                &asset_name,
                ReleasePlatform::Macos,
                architecture,
                &fetch,
            )?;
            verify_release_checksum(&resolved, &fetch)?;
            resolved
        };
        if let Some(token) = phase_token.as_ref() {
            ops.set_historical_context(
                token,
                historical_resume_context(
                    &resolved,
                    local_path.as_deref(),
                    block_updates,
                    HistoricalResumeExpectation::Macos {
                        current_path: expected.current_path.clone(),
                        current_build: expected.current_build,
                    },
                    None,
                ),
            )
            .map_err(AppError::from)?;
        }
        let progress = move |p: crate::app::mac_update::DownloadProgress| {
            if let Some(token) = progress_token.as_ref() {
                emit_op_download_progress(
                    &progress_app,
                    &progress_ops,
                    token,
                    "mac://download-progress",
                    p.downloaded,
                    p.total,
                    p.source,
                );
            }
        };
        let phase_hook = |phase: OperationPhase| {
            if let Some(token) = phase_token.as_ref() {
                let _ = ops.set_phase(token, phase);
            }
        };
        let evidence_hook = |evidence: HistoricalMacEvidence| {
            record_macos_policy_install_state(&policy_install_state_worker, evidence);
            if let Some(token) = phase_token.as_ref() {
                let result = match evidence {
                    HistoricalMacEvidence::MutationStarted => ops.mark_mutation_started(token),
                    HistoricalMacEvidence::MutationRolledBack => {
                        ops.mark_mutation_rolled_back(token)
                    }
                };
                if let Err(error) = result {
                    log::error!("failed to record macOS historical install evidence: {error}");
                }
            }
        };
        let before_commit = || {
            policy_attempted_worker.store(true, Ordering::SeqCst);
            persist_historical_self_update_policy(block_updates)
        };
        let after_rollback = || {
            if previous_block_updates != block_updates
                && policy_attempted_rollback.load(Ordering::SeqCst)
            {
                restore_historical_self_update_policy(previous_block_updates)?;
            }
            policy_restored_worker.store(true, Ordering::SeqCst);
            Ok(())
        };
        install_macos_historical_release(
            resolved,
            local_path,
            expected,
            &progress,
            &network,
            Some(&phase_hook),
            policy_transition,
            Some(&before_commit),
            Some(&evidence_hook),
            Some(&after_rollback),
        )
    })
    .await;
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            // A worker panic can happen after the platform mutation crossed its
            // commit boundary but before the evidence callback ran. Treat that
            // as outcome-unknown and keep the policy aligned with the requested
            // release instead of guessing that the old app survived.
            HistoricalPolicyInstallState::OutcomeUnknown.store(&policy_install_state);
            Err(AppError::Internal(format!("join: {error}")))
        }
    };
    let mut report = match report {
        Ok(report) => report,
        Err(error) => {
            op.confirm_pause_if_cancelled(&error);
            invalidate_retained_pause_if_stale(&state.operations, &error);
            let error = if previous_block_updates != block_updates
                && policy_attempted.load(Ordering::SeqCst)
                && !policy_restored_after_rollback.load(Ordering::SeqCst)
                && HistoricalPolicyInstallState::load(&policy_install_state)
                    .policy_may_be_restored()
            {
                rollback_historical_policy_after_failure(previous_block_updates, error)
            } else {
                error
            };
            return Err(error.into());
        }
    };
    if let Some(warning) = locale_recovery_warning(&state, &report.locale_relaunched).await {
        if let Some(outcome) = report.outcome.as_mut() {
            outcome.push_warning(warning);
        }
    }
    op.mark_succeeded();
    Ok(report)
}

/// macOS-only: request pausing an active package download.
/// Partial bytes are left in place for the next resume-capable run.
#[tauri::command]
pub fn mac_pause_download(
    state: State<'_, ManagerState>,
    operation_id: String,
) -> Result<bool, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    Ok(state
        .operations
        .request_pause(&OperationToken(operation_id), pause_macos_download))
}

/// macOS-only: request cancellation of an active package download.
/// Partial bytes are discarded.
#[tauri::command]
pub fn mac_cancel_download(
    state: State<'_, ManagerState>,
    operation_id: String,
) -> Result<bool, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    Ok(state
        .operations
        .request_cancellation(&OperationToken(operation_id), cancel_macos_download))
}

/// macOS-only: discard a PAUSED download. After a pause the curl process is gone
/// but its `.part` is still cached for resume; this drops it when the user
/// cancels from the paused state instead of resuming.
#[tauri::command]
pub fn mac_discard_download(state: State<'_, ManagerState>) -> Result<(), CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    discard_macos_download()?;
    state.operations.clear_paused_snapshot();
    Ok(())
}

/// Windows-only: detect installed Codex, read mirror manifest/checksums, probe
/// sideload capabilities, and return the preferred update path. Read-only.
#[tauri::command]
pub async fn win_plan_update(
    state: State<'_, ManagerState>,
) -> Result<WinUpdateReport, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let endpoints = windows_endpoints_for_settings(&state)?;
    let settings = windows_domain_settings_for_persisted(&state);
    let install_mode = windows_install_mode_for_settings();
    let network = win_network_config_for_settings()?;
    tauri::async_runtime::spawn_blocking(move || {
        plan_windows_update_with_install_mode_and_network(
            &endpoints,
            &settings,
            &install_mode,
            &network,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// Windows-only: plan + download + size/SHA256/AuthentiCode/AppxManifest gates
/// into staging. Non-destructive (no install yet).
#[tauri::command]
pub async fn win_stage_update(
    state: State<'_, ManagerState>,
) -> Result<WinStageReport, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::Update)?;
    let endpoints = windows_endpoints_for_settings(&state)?;
    let settings = windows_domain_settings_for_persisted(&state);
    let install_mode = windows_install_mode_for_settings();
    let network = win_network_config_for_settings()?;
    tauri::async_runtime::spawn_blocking(move || {
        stage_windows_update_with_install_mode_and_network(
            &endpoints,
            &settings,
            &install_mode,
            &|_| {},
            &network,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// Read persisted app settings (update source + general).
#[tauri::command]
pub fn get_settings(state: State<'_, ManagerState>) -> Result<PersistedAppSettings, CommandError> {
    let mut settings = PersistedAppSettings::load();
    normalize_settings_for_target(&mut settings, &state.target);
    Ok(settings)
}

fn settings_or_strict_error(
    settings: PersistedAppSettings,
    health: StoreLoadHealth,
) -> Result<PersistedAppSettings, AppError> {
    // `detail` also carries forward-schema warnings. In that case fields which
    // controlled automatic networking may have defaulted during downgrade, so
    // a syntactically readable file is still not authoritative.
    if health.status != ConfigStatus::Ok
        || health.detail.is_some()
        || health.unknown_source.is_some()
    {
        return Err(AppError::Internal(format!(
            "无法可靠读取管理器设置：{}",
            health.detail.as_deref().unwrap_or("设置存储状态异常")
        )));
    }
    Ok(settings)
}

fn load_settings_strict() -> Result<PersistedAppSettings, AppError> {
    let (settings, health) = PersistedAppSettings::load_with_health();
    settings_or_strict_error(settings, health)
}

/// Unlike `get_settings`, refuse recovered/default values when the on-disk
/// preference is uncertain.
#[tauri::command]
pub fn get_settings_strict(
    state: State<'_, ManagerState>,
) -> Result<PersistedAppSettings, CommandError> {
    let mut settings = load_settings_strict()?;
    normalize_settings_for_target(&mut settings, &state.target);
    Ok(settings)
}

#[tauri::command]
pub async fn check_codex_launch_proxy(
    url: String,
) -> Result<network::CodexLaunchProxyCheck, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    tauri::async_runtime::spawn_blocking(move || network::check_codex_launch_proxy(&url))
        .await
        .map_err(|error| AppError::Internal(error.to_string()).into())
}

/// Persist app settings. `signed_only` is forced on regardless of input.
#[tauri::command]
pub async fn set_settings(
    app: tauri::AppHandle,
    settings: PersistedAppSettings,
) -> Result<PersistedAppSettings, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        save_settings(&app.state::<ManagerState>(), settings)
    })
    .await
    .map_err(|error| AppError::Internal(error.to_string()))?
}

// A hidden view may save a snapshot from before the last language change.
// Only the verified language command owns the locale and its supplement flag.
fn preserve_verified_locale(next: &mut PersistedAppSettings, previous: &PersistedAppSettings) {
    next.codex_locale.clone_from(&previous.codex_locale);
    next.codex_locale_compatibility = previous.codex_locale_compatibility;
}

fn save_settings(
    state: &ManagerState,
    settings: PersistedAppSettings,
) -> Result<PersistedAppSettings, CommandError> {
    let mut s = settings;
    s.normalize();
    normalize_settings_for_target(&mut s, &state.target);
    // After normalize(), empty custom source/proxy is coerced away. Any remaining
    // Custom mode must carry a non-empty, validated URL so disk matches runtime.
    if s.source == UpdateSource::Custom {
        s.custom_url = validate_custom_source(&s.custom_url).map_err(|e| {
            let host = redact_url(&s.custom_url);
            log::warn!("url_guard rejected custom source reason={e} host={host}");
            AppError::Engine(e.to_string())
        })?;
    }
    if s.proxy_mode == ProxyMode::Custom {
        s.custom_proxy_url = network::validated_custom_proxy(&s.custom_proxy_url, "settings")?;
    }
    codex_win_engine::sys::validate_launch_arguments(&s.codex_launch_arguments)
        .map_err(|error| AppError::Engine(error.to_string()))?;
    let launch_environment =
        codex_win_engine::sys::parse_launch_environment(&s.codex_launch_environment)
            .map_err(|error| AppError::Engine(error.to_string()))?;
    let _op = begin_guard(state, OperationKind::SetInstallRoot)?;
    let previous = PersistedAppSettings::load();
    preserve_verified_locale(&mut s, &previous);
    let environment_changed = previous.codex_launch_environment != s.codex_launch_environment;
    if environment_changed && matches!(state.target.os, OperatingSystem::Macos) {
        crate::app::mac_update::validate_mac_launch_environment(
            &launch_environment,
            &previous.codex_launch_environment,
        )?;
    }
    let windows = matches!(state.target.os, OperatingSystem::Windows);
    let arguments_changed = windows && previous.codex_launch_arguments != s.codex_launch_arguments;
    let sync_shortcut = || {
        let mut launch_settings = state.settings.clone();
        launch_settings.install_root = s.install_root.clone();
        crate::app::win_update::sync_launch_shortcut(&launch_settings)
    };
    if arguments_changed && !environment_changed {
        sync_shortcut()?;
    }
    if previous.disable_codex_self_updates != s.disable_codex_self_updates {
        crate::app::codex_self_update::sync_setting(s.disable_codex_self_updates)?;
    }
    s.save()?;
    if windows && environment_changed {
        // Home launches read the saved setting even if Windows locks the shortcut.
        if let Err(error) = sync_shortcut() {
            log::warn!("saved Codex launch environment but shortcut refresh failed: {error}");
        }
    }
    refresh_config_health(state);
    log::info!(
        "saved settings source={} windows_install_mode={} proxy_mode={} disable_codex_self_updates={}",
        s.source.as_str(),
        s.windows_install_mode,
        s.proxy_mode.as_str(),
        s.disable_codex_self_updates
    );
    Ok(s)
}

#[tauri::command]
pub async fn list_image_prompts(
    keyword: String,
    category: String,
    page: u32,
    page_size: u32,
) -> Result<crate::app::image_studio::PromptPage, CommandError> {
    let client = crate::app::image_studio::ImageStudio::new(orange_proxy_for_settings()?)
        .map_err(orange_command_error)?;
    client
        .prompts(&keyword, &category, page, page_size)
        .await
        .map_err(orange_command_error)
}

#[tauri::command]
pub async fn load_image_prompt_cover(url: String) -> Result<String, CommandError> {
    let client = crate::app::image_studio::ImageStudio::new(orange_proxy_for_settings()?)
        .map_err(orange_command_error)?;
    client.cover(&url).await.map_err(orange_command_error)
}

#[tauri::command]
pub async fn image_studio_keys(
    state: State<'_, ManagerState>,
) -> Result<OrangeKeyList, CommandError> {
    state
        .orange
        .session_view(orange_proxy_for_settings()?)
        .await
        .map_err(orange_command_error)?;
    state.orange.image_keys().await.map_err(orange_command_error)
}

#[tauri::command]
pub async fn tomato_image_models(
    state: State<'_, ManagerState>,
    key_id: u64,
) -> Result<Vec<String>, CommandError> {
    let key = state
        .orange
        .image_key(key_id)
        .await
        .map_err(orange_command_error)?;
    let client = crate::app::image_studio::ImageStudio::new(orange_proxy_for_settings()?)
        .map_err(orange_command_error)?;
    client.models(&key).await.map_err(orange_command_error)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn generate_tomato_image(
    state: State<'_, ManagerState>,
    key_id: u64,
    prompt: String,
    model: String,
    size: String,
    quality: String,
    reference_image: Option<String>,
    reference_images: Option<Vec<String>>,
) -> Result<crate::app::image_studio::GeneratedImage, CommandError> {
    let references = crate::app::image_studio::request_references(reference_image, reference_images)
        .map_err(orange_command_error)?;
    let key = state
        .orange
        .image_key(key_id)
        .await
        .map_err(orange_command_error)?;
    let client = crate::app::image_studio::ImageStudio::new(orange_proxy_for_settings()?)
        .map_err(orange_command_error)?;
    client
        .generate(
            &key,
            &prompt,
            &model,
            &size,
            &quality,
            &references,
        )
        .await
        .map_err(orange_command_error)
}

#[tauri::command]
pub async fn submission_ai_route(
    state: State<'_, ManagerState>,
    create_key: bool,
    group_id: Option<u64>,
) -> Result<crate::app::orange_session::submission_ai::Route, CommandError> {
    use crate::app::orange_session::submission_ai::api_error;
    state
        .orange
        .session_view(orange_proxy_for_settings()?)
        .await
        .map_err(api_error)?;
    state.orange.submission_route(create_key, group_id).await
}

#[tauri::command]
pub async fn submission_ai_generate(
    state: State<'_, ManagerState>,
    key_id: u64,
    model: String,
    task: crate::app::orange_session::submission_ai::Task,
    source: crate::app::orange_session::submission_ai::Source,
) -> Result<crate::app::orange_session::submission_ai::Suggestion, CommandError> {
    state
        .orange
        .submission_generate(key_id, model, task, source)
        .await
}

#[tauri::command]
pub async fn submission_platform_editors(
    state: State<'_, ManagerState>,
) -> Result<Vec<crate::app::orange_api::DirectoryEditor>, CommandError> {
    state.orange.session_view(orange_proxy_for_settings()?).await.map_err(orange_command_error)?;
    state.orange.submission_editors().await.map_err(orange_command_error)
}

async fn current_submission_directory(state:&ManagerState)->Result<(String,Vec<crate::app::orange_api::DirectoryEditor>),CommandError>{
    state.orange.session_view(orange_proxy_for_settings()?).await.map_err(orange_command_error)?;
    state.orange.scoped_directory().await.map_err(orange_command_error)
}
fn directory_command_error(message:String)->CommandError {
    CommandError {code:"submission_directory_changed".into(),message,retry_after_unix:None}
}

#[tauri::command]
pub async fn submission_directory_preview(state:State<'_,ManagerState>)->Result<crate::app::submission_store::directory::Preview,CommandError> {
    let (scope,items)=current_submission_directory(&state).await?;
    crate::app::submission_store::directory::preview(scope,items).await.map_err(directory_command_error)
}
#[tauri::command]
pub async fn submission_directory_apply(state:State<'_,ManagerState>,token:String,source_ids:Vec<i64>)->Result<crate::app::submission_store::directory::Confirmation,CommandError>{
    let (scope,items)=current_submission_directory(&state).await?;
    crate::app::submission_store::directory::apply(scope,items,token,source_ids).await.map_err(directory_command_error)
}

#[tauri::command]
pub async fn api_config_session(
    state: State<'_, ManagerState>,
) -> Result<OrangeSessionView, CommandError> {
    state
        .orange
        .session_view(orange_proxy_for_settings()?)
        .await
        .map_err(orange_command_error)
}

#[tauri::command]
pub async fn api_config_login(
    state: State<'_, ManagerState>,
    email: String,
    password: String,
    remember: bool,
) -> Result<OrangeSessionView, CommandError> {
    state
        .orange
        .login(
            orange_proxy_for_settings()?,
            email.trim().to_string(),
            password,
            remember,
        )
        .await
        .map_err(orange_command_error)
}

#[tauri::command]
pub async fn api_config_keys(
    state: State<'_, ManagerState>,
) -> Result<OrangeKeyList, CommandError> {
    let local_key = crate::app::codex_provider::read_local_api_key();
    state
        .orange
        .refresh_keys(local_key.as_deref())
        .await
        .map_err(orange_command_error)
}

#[tauri::command]
pub async fn api_config_models(
    state: State<'_, ManagerState>,
    key_id: u64,
) -> Result<Vec<String>, CommandError> {
    let models = state
        .orange
        .models_for_key(key_id)
        .await
        .map_err(orange_command_error)?;
    Ok(crate::app::codex_model_config::codex_models(&models))
}

#[tauri::command]
pub async fn api_config_traecode_models(
    state: State<'_, ManagerState>,
    key_id: u64,
) -> Result<Vec<String>, CommandError> {
    state
        .orange
        .models_for_key(key_id)
        .await
        .map_err(orange_command_error)
}

#[tauri::command]
pub async fn api_config_import_codex(
    state: State<'_, ManagerState>,
    key_id: u64,
    models: Vec<String>,
    default_model: String,
) -> Result<crate::app::codex_provider::ProviderWriteReport, CommandError> {
    let selected = crate::app::codex_model_config::normalize_model_selection(&models)
        .map_err(codex_model_config_command_error)?;
    crate::app::codex_model_config::ensure_codex_models(&selected)
        .map_err(codex_model_config_command_error)?;
    let default_model = default_model.trim().to_owned();
    crate::app::codex_model_config::validate_codex_default(&selected, &default_model)
        .map_err(codex_model_config_command_error)?;
    let api_key = state
        .orange
        .full_key(key_id)
        .await
        .map_err(orange_command_error)?;
    let current = state
        .orange
        .models_for_key(key_id)
        .await
        .map_err(orange_command_error)?;
    crate::app::codex_model_config::ensure_models_are_current(&selected, &current)
        .map_err(codex_model_config_command_error)?;
    let _operation = begin_guard(&state, OperationKind::ProviderWrite)?;
    let report = tauri::async_runtime::spawn_blocking(move || {
        let _guard = PROVIDER_COMMAND_LOCK.try_lock().map_err(|_| CommandError {
            code: "provider_busy".into(),
            message: "another Codex provider write is already running".into(),
            retry_after_unix: None,
        })?;
        let permit =
            crate::app::codex_provider::begin_provider_write().map_err(provider_command_error)?;
        let was_running = crate::app::codex_theme::stop_for_external_config_write()
            .map_err(CommandError::from)?;
        crate::app::codex_provider::write_model_provider_files_with_base_url(
            permit,
            &api_key,
            &selected,
            &default_model,
            was_running,
            &format!(
                "{}/v1",
                crate::app::orange_api::ORANGE_BASE_URL.trim_end_matches('/')
            ),
        )
        .map_err(provider_command_error)
    })
    .await
    .map_err(|error| AppError::Internal(format!("Codex model import task failed: {error}")))??;

    if report.outcome == crate::app::codex_provider::ProviderWriteOutcome::Committed {
        state.orange.mark_enabled(key_id).await;
    }
    Ok(report)
}

#[tauri::command]
pub async fn api_config_inspect_local(
    state: State<'_, ManagerState>,
    key_id: u64,
    destination: crate::app::config_inspection::InspectionDestination,
) -> Result<crate::app::config_inspection::InspectionReport, CommandError> {
    use crate::app::config_inspection::InspectionDestination;
    let key = state.orange.full_key(key_id).await.map_err(orange_command_error)?;
    tauri::async_runtime::spawn_blocking(move || match destination {
        InspectionDestination::Codex => {
            let _guard = PROVIDER_COMMAND_LOCK.try_lock().map_err(|_| CommandError {
                code: "provider_busy".into(), message: "provider configuration is being updated".into(), retry_after_unix: None,
            })?;
            let home = crate::app::paths::codex_home_dir().ok_or_else(||
                provider_command_error(crate::app::codex_provider::ProviderWriteError::PathUnavailable))?;
            let report = crate::app::codex_inspection::inspect_at(&home, &key);
            #[cfg(windows)]
            let report = {
                let mut report = report;
                crate::app::config_inspection::locker::identify(&mut report);
                report
            };
            Ok(report)
        }
        InspectionDestination::Traecode => {
            if !cfg!(target_os = "windows") {
                return Err(traecode_command_error(crate::app::traecode_cdp::TraeCodeError::UnsupportedPlatform));
            }
            let _guard = TRAECODE_COMMAND_LOCK.try_lock().map_err(|_|
                traecode_command_error(crate::app::traecode_cdp::TraeCodeError::Busy))?;
            Ok(crate::app::trae_inspection::inspect(&key))
        }
    }).await.map_err(|_| AppError::Internal("Configuration inspection failed".into()))?
}

#[tauri::command]
pub async fn api_config_probe_traecode(
) -> Result<crate::app::traecode_cdp::TraeCodeProbe, CommandError> {
    crate::app::traecode_cdp::probe_traecode()
        .await
        .map_err(traecode_command_error)
}

#[tauri::command]
pub async fn api_config_import_traecode(
    state: State<'_, ManagerState>,
    key_id: u64,
    models: Vec<String>,
    restart_if_needed: bool,
) -> Result<crate::app::traecode_import::TraeCodeImportReport, CommandError> {
    let selected = crate::app::codex_model_config::normalize_model_selection(&models)
        .map_err(codex_model_config_command_error)?;
    let current = state
        .orange
        .models_for_key(key_id)
        .await
        .map_err(orange_command_error)?;
    crate::app::codex_model_config::ensure_models_are_current(&selected, &current)
        .map_err(codex_model_config_command_error)?;
    let api_key = state
        .orange
        .full_key(key_id)
        .await
        .map_err(orange_command_error)?;

    let _guard = TRAECODE_COMMAND_LOCK
        .try_lock()
        .map_err(|_| traecode_command_error(crate::app::traecode_cdp::TraeCodeError::Busy))?;
    let endpoint = crate::app::traecode_cdp::ensure_traecode_cdp(restart_if_needed)
        .await
        .map_err(traecode_command_error)?;
    let restarted = endpoint.restarted;
    let cdp = crate::app::traecode_cdp::CdpTransport::connect(&endpoint)
        .await
        .map_err(traecode_command_error)?;
    let transport = crate::app::traecode_import::TraeCodeCdpModelTransport::new(
        cdp,
        api_key.clone(),
        crate::app::traecode_import::traecode_base_url(crate::app::brand::SERVICE_BASE_URL),
    );
    let report = crate::app::traecode_import::import_traecode_models(
        &transport,
        crate::app::traecode_import::TraeCodeImportRequest {
            models: selected,
            restarted,
        },
    )
    .await
    .map_err(traecode_command_error)?;
    if crate::app::trae_inspection::record_import(&api_key, &report).is_err() {
        log::warn!("Could not save the TraeCode import receipt");
    }
    Ok(report)
}

#[tauri::command]
pub async fn api_config_logout(
    state: State<'_, ManagerState>,
) -> Result<OrangeSessionView, CommandError> {
    let _ = state.opencodex.stop().await;
    state.orange.logout().await.map_err(orange_command_error)
}

#[tauri::command]
pub async fn api_config_stop_opencodex(
    state: State<'_, ManagerState>,
) -> Result<crate::app::opencodex::OpenCodexStatus, CommandError> {
    state
        .opencodex
        .stop()
        .await
        .map_err(opencodex_command_error)
}

#[tauri::command]
pub async fn api_config_import_ccs(
    state: State<'_, ManagerState>,
    key_id: u64,
) -> Result<(), CommandError> {
    let api_key = state
        .orange
        .full_key(key_id)
        .await
        .map_err(orange_command_error)?;
    let provider_name = state.orange.provider_name().await;
    tauri::async_runtime::spawn_blocking(move || {
        crate::app::codex_provider::import_into_ccswitch(&provider_name, &api_key)
            .map_err(provider_command_error)
    })
    .await
    .map_err(|error| AppError::Internal(format!("CC Switch task failed: {error}")))?
}

#[tauri::command]
pub async fn api_config_write_local(
    state: State<'_, ManagerState>,
    key_id: u64,
) -> Result<crate::app::codex_provider::ProviderWriteReport, CommandError> {
    let available = state
        .orange
        .models_for_key(key_id)
        .await
        .map_err(orange_command_error)?;
    let (models, _) = crate::app::codex_model_config::all_models_with_default(&available)
        .map_err(codex_model_config_command_error)?;
    let api_key = state
        .orange
        .full_key(key_id)
        .await
        .map_err(orange_command_error)?;
    let _operation = begin_guard(&state, OperationKind::ProviderWrite)?;
    let report = tauri::async_runtime::spawn_blocking(move || {
        let _guard = PROVIDER_COMMAND_LOCK.try_lock().map_err(|_| CommandError {
            code: "provider_busy".into(),
            message: "another Codex provider write is already running".into(),
            retry_after_unix: None,
        })?;
        let permit =
            crate::app::codex_provider::begin_provider_write().map_err(provider_command_error)?;
        let was_running = crate::app::codex_theme::stop_for_external_config_write()
            .map_err(CommandError::from)?;
        crate::app::codex_provider::write_available_provider_files(
            permit,
            &api_key,
            &models,
            was_running,
        )
        .map_err(provider_command_error)
    })
    .await
    .map_err(|error| AppError::Internal(format!("Codex provider task failed: {error}")))??;

    if report.outcome == crate::app::codex_provider::ProviderWriteOutcome::Committed {
        state.orange.mark_enabled(key_id).await;
    }
    Ok(report)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiConfigRestartPlan {
    Localized,
    Plain,
}

fn api_config_restart_plan(has_locale_override: bool, operation_active: bool) -> ApiConfigRestartPlan {
    if has_locale_override && !operation_active {
        ApiConfigRestartPlan::Localized
    } else {
        ApiConfigRestartPlan::Plain
    }
}

#[tauri::command]
pub async fn api_config_restart_codex(state: State<'_, ManagerState>) -> Result<(), CommandError> {
    let settings = PersistedAppSettings::load();
    if api_config_restart_plan(
        settings.has_codex_customization(),
        state.operations.snapshot().is_some(),
    ) == ApiConfigRestartPlan::Localized
    {
        let localized =
            crate::app::codex_theme::launch_with_locale(&state.codex_theme, &settings)
                .await?;
        if localized {
            return Ok(());
        }
    }
    tauri::async_runtime::spawn_blocking(crate::app::codex_theme::restart_codex_plain)
        .await
        .map_err(|error| AppError::Internal(format!("Codex restart task failed: {error}")))?
        .map_err(Into::into)
}

#[tauri::command]
pub async fn toolbox_alignment_scan(
) -> Result<crate::app::conversation_alignment::AlignmentScan, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths = alignment_paths()?;
        let process = system_alignment_process_gate();
        let process_state =
            crate::app::conversation_alignment::ProcessGate::process_state(&process)
                .map_err(alignment_command_error)?;
        crate::app::conversation_alignment::scan_alignment_at(&paths, process_state)
            .map_err(alignment_command_error)
    })
    .await
    .map_err(|error| AppError::Internal(format!("alignment scan task failed: {error}")))?
}

#[tauri::command]
pub async fn toolbox_alignment_execute(
    app: AppHandle,
    state: State<'_, ManagerState>,
    scan_token: String,
) -> Result<crate::app::conversation_alignment::AlignmentReport, CommandError> {
    let _operation = begin_guard(&state, OperationKind::ConversationAlignment)?;
    set_alignment_restart_permit(false);
    let mut report = tauri::async_runtime::spawn_blocking({
        let scan_token = scan_token.clone();
        move || {
            let _command = ALIGNMENT_COMMAND_LOCK
                .try_lock()
                .map_err(|_| CommandError {
                    code: "alignment_busy".to_string(),
                    message: "another conversation alignment operation is already running"
                        .to_string(),
                    retry_after_unix: None,
                })?;
            let _provider_command = PROVIDER_COMMAND_LOCK.try_lock().map_err(|_| CommandError {
                code: "provider_busy".to_string(),
                message: "another Codex provider write is already running".to_string(),
                retry_after_unix: None,
            })?;
            let _provider_permit = crate::app::codex_provider::begin_provider_write()
                .map_err(provider_command_error)?;
            let paths = alignment_paths()?;
            let process = system_alignment_process_gate();
            crate::app::conversation_alignment::execute_alignment_at(&paths, &scan_token, &process)
                .map_err(alignment_command_error)
        }
    })
    .await
    .map_err(|error| AppError::Internal(format!("alignment execute task failed: {error}")))??;
    use crate::app::alignment_command_policy::{alignment_continuation, AlignmentContinuation};
    let continuation = alignment_continuation(&report);
    if cfg!(target_os = "windows")
        && matches!(
            continuation,
            AlignmentContinuation::ElevateAlign | AlignmentContinuation::ElevateRestoreThenAlign
        )
    {
        let operation = match continuation {
            AlignmentContinuation::ElevateAlign => {
                crate::app::alignment_elevation::ElevationOperation::Align
            }
            AlignmentContinuation::ElevateRestoreThenAlign => {
                crate::app::alignment_elevation::ElevationOperation::RestoreThenAlign
            }
            AlignmentContinuation::ReturnReport | AlignmentContinuation::StopRecoveryRequired => {
                unreachable!()
            }
        };
        let recovery_id = if continuation == AlignmentContinuation::ElevateRestoreThenAlign {
            report.recovery_id.clone()
        } else {
            None
        };
        let _ = app.emit(
            "toolbox://alignment-elevation",
            serde_json::json!({
                "scanToken": scan_token.clone(),
                "operation": match operation {
                    crate::app::alignment_elevation::ElevationOperation::Align => "align",
                    crate::app::alignment_elevation::ElevationOperation::RestoreThenAlign => "restore_then_align",
                }
            }),
        );
        report = tauri::async_runtime::spawn_blocking(move || {
            let paths = alignment_paths()?;
            let launch = crate::app::alignment_elevation::prepare_elevation_request(
                &paths.codex_home,
                operation,
                recovery_id,
                &scan_token,
            )
            .map_err(elevation_command_error)?;
            crate::app::alignment_elevation::launch_elevated_helper(&launch)
                .map_err(elevation_command_error)
        })
        .await
        .map_err(|error| {
            AppError::Internal(format!("alignment elevation task failed: {error}"))
        })??;
    }
    set_alignment_restart_permit(
        report.restart_allowed
            && report.outcome
                != crate::app::conversation_alignment::AlignmentOutcome::RecoveryRequired,
    );
    Ok(report)
}

#[tauri::command]
pub async fn toolbox_alignment_restore(
    state: State<'_, ManagerState>,
    recovery_id: String,
) -> Result<crate::app::conversation_alignment::AlignmentReport, CommandError> {
    let _operation = begin_guard(&state, OperationKind::ConversationAlignment)?;
    set_alignment_restart_permit(false);
    let report = tauri::async_runtime::spawn_blocking(move || {
        let _command = ALIGNMENT_COMMAND_LOCK
            .try_lock()
            .map_err(|_| CommandError {
                code: "alignment_busy".to_string(),
                message: "another conversation alignment operation is already running".to_string(),
                retry_after_unix: None,
            })?;
        let _provider_command = PROVIDER_COMMAND_LOCK.try_lock().map_err(|_| CommandError {
            code: "provider_busy".to_string(),
            message: "another Codex provider write is already running".to_string(),
            retry_after_unix: None,
        })?;
        let _provider_permit =
            crate::app::codex_provider::begin_provider_write().map_err(provider_command_error)?;
        let paths = alignment_paths()?;
        let process = system_alignment_process_gate();
        crate::app::conversation_alignment::restore_alignment_with_process_at(
            &paths,
            &recovery_id,
            &process,
        )
        .map_err(alignment_command_error)
    })
    .await
    .map_err(|error| AppError::Internal(format!("alignment restore task failed: {error}")))??;
    set_alignment_restart_permit(
        report.restart_allowed
            && report.outcome
                != crate::app::conversation_alignment::AlignmentOutcome::RecoveryRequired,
    );
    Ok(report)
}

#[tauri::command]
pub async fn toolbox_alignment_open_backup(recovery_id: String) -> Result<(), CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths = alignment_paths()?;
        let backup =
            crate::app::conversation_alignment::recovery_directory_at(&paths, &recovery_id)
                .map_err(alignment_command_error)?;
        open_dir_platform(&backup).map_err(|error| {
            AppError::Internal(format!("open alignment backup directory failed: {error}")).into()
        })
    })
    .await
    .map_err(|error| AppError::Internal(format!("open alignment backup task failed: {error}")))?
}

#[tauri::command]
pub async fn toolbox_alignment_restart(state: State<'_, ManagerState>) -> Result<(), CommandError> {
    if !alignment_restart_permitted() {
        return Err(CommandError {
            code: "alignment_restart_not_allowed".to_string(),
            message: "Codex restart is not allowed for the current alignment result".to_string(),
            retry_after_unix: None,
        });
    }
    let settings = PersistedAppSettings::load();
    let restart_plan = api_config_restart_plan(
        settings.has_codex_customization(),
        state.operations.snapshot().is_some(),
    );
    let _operation = begin_guard(&state, OperationKind::ConversationAlignment)?;
    if restart_plan == ApiConfigRestartPlan::Localized {
        let localized =
            crate::app::codex_theme::launch_with_locale(&state.codex_theme, &settings)
                .await?;
        if localized {
            set_alignment_restart_permit(false);
            return Ok(());
        }
    }
    tauri::async_runtime::spawn_blocking(crate::app::codex_theme::restart_codex_plain)
        .await
        .map_err(|error| AppError::Internal(format!("Codex restart task failed: {error}")))?
        .map_err(CommandError::from)?;
    set_alignment_restart_permit(false);
    Ok(())
}

#[tauri::command]
pub async fn toolbox_force_restart_codex(
    state: State<'_, ManagerState>,
    confirmed: bool,
) -> Result<(), CommandError> {
    use crate::app::alignment_command_policy::{restart_command_policy, RestartCommandPolicy};

    let operation_active = state.operations.snapshot().is_some();
    match restart_command_policy(operation_active, confirmed) {
        RestartCommandPolicy::RejectConfirmation => {
            return Err(CommandError {
                code: "alignment_restart_confirmation_required".to_string(),
                message: "Codex force restart requires explicit confirmation".to_string(),
                retry_after_unix: None,
            });
        }
        RestartCommandPolicy::Busy => {
            return Err(CommandError {
                code: "alignment_busy".to_string(),
                message: "another protected operation is already running".to_string(),
                retry_after_unix: None,
            });
        }
        RestartCommandPolicy::ConfirmedManual => {}
    }

    let _operation = begin_guard(&state, OperationKind::ConversationAlignment)?;
    let settings = load_settings_strict()?;
    let restart_plan =
        api_config_restart_plan(settings.has_codex_customization(), operation_active);
    if restart_plan == ApiConfigRestartPlan::Localized {
        let localized =
            crate::app::codex_theme::launch_with_locale(&state.codex_theme, &settings)
                .await?;
        if localized {
            return Ok(());
        }
    }
    tauri::async_runtime::spawn_blocking(crate::app::codex_theme::restart_codex_plain)
        .await
        .map_err(|error| AppError::Internal(format!("Codex force restart task failed: {error}")))?
        .map_err(CommandError::from)
}

#[tauri::command]
pub async fn toolbox_apply_codex_locale(
    state: State<'_, ManagerState>,
    confirmed: bool,
    locale: String,
) -> Result<crate::app::codex_theme::CodexLocaleApplyResult, CommandError> {
    use crate::app::alignment_command_policy::{restart_command_policy, RestartCommandPolicy};

    let operation_active = state.operations.snapshot().is_some();
    match restart_command_policy(operation_active, confirmed) {
        RestartCommandPolicy::RejectConfirmation => {
            return Err(CommandError {
                code: "alignment_restart_confirmation_required".to_string(),
                message: "Codex locale apply requires explicit confirmation".to_string(),
                retry_after_unix: None,
            });
        }
        RestartCommandPolicy::Busy => {
            return Err(CommandError {
                code: "alignment_busy".to_string(),
                message: "another protected operation is already running".to_string(),
                retry_after_unix: None,
            });
        }
        RestartCommandPolicy::ConfirmedManual => {}
    }

    let _operation = begin_guard(&state, OperationKind::ConversationAlignment)?;
    // Stage the choice in memory: cancellation, a busy port or failed
    // verification must not replace the last working language preference.
    let mut requested = load_settings_strict()?;
    let was_supplemented = requested.codex_locale_compatibility
        && requested.codex_locale.as_deref() == Some("zh-CN");
    requested.codex_locale = match locale.as_str() {
        "system" => None,
        "zh-CN" => Some(locale),
        _ => return Err(AppError::Engine("不支持此 Codex 语言".into()).into()),
    };
    let (launch, plan) = state.codex_theme.restart_for_locale(&requested).await?;
    state
        .codex_theme
        .apply_locale(launch, plan, was_supplemented, |result| {
            // Never replace unrelated preferences with recovery defaults if
            // the store became unreadable during the restart.
            let mut settings = load_settings_strict()?;
            settings.codex_locale = result.locale.clone();
            settings.codex_locale_compatibility = persist_compatibility_for_locale_mode(&result.mode);
            settings.save()
        })
        .await
        .map_err(codex_locale_command_error)
}

fn persist_compatibility_for_locale_mode(
    mode: &crate::app::codex_theme::LocaleMode,
) -> bool {
    matches!(
        mode,
        crate::app::codex_theme::LocaleMode::CompatibilityRuntime
            | crate::app::codex_theme::LocaleMode::OfficialSupplemented
    )
}

#[tauri::command]
pub fn get_config_health(state: State<'_, ManagerState>) -> ConfigHealth {
    // Always re-read from disk so the UI sees post-restore/reset truth, not a
    // stale snapshot taken at process start.
    refresh_config_health(&state)
}

#[tauri::command]
pub fn restore_config_backup(
    state: State<'_, ManagerState>,
    which: String,
) -> Result<ConfigHealth, CommandError> {
    let _op = begin_guard(&state, OperationKind::SetInstallRoot)?;
    let path = config_path(which.as_str())?;
    let backup = atomic_file::backup_path(&path);
    if !backup.exists() {
        return Err(AppError::Internal(format!("找不到 {which} 的 .bak 备份")).into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(format!("create data dir: {e}")))?;
    }
    let current_tmp = path.with_extension(format!("restore-current-{}", std::process::id()));
    if path.exists() {
        std::fs::rename(&path, &current_tmp)
            .map_err(|e| AppError::Internal(format!("move current config aside: {e}")))?;
    }
    if let Err(err) = std::fs::rename(&backup, &path) {
        if current_tmp.exists() {
            let _ = std::fs::rename(&current_tmp, &path);
        }
        return Err(AppError::Internal(format!("restore config backup: {err}")).into());
    }
    if current_tmp.exists() {
        let _ = std::fs::remove_file(current_tmp);
    }
    log::info!("restored config backup which={which}");
    // Re-read + re-verify; never claim success without a fresh health probe.
    let health = refresh_config_health(&state);
    let status = match which.as_str() {
        "settings" => health.settings_status.as_str(),
        "provenance" => health.provenance_status.as_str(),
        _ => "ok",
    };
    if status == "corrupt" {
        return Err(
            AppError::Internal(format!("已从 .bak 还原 {which}，但重新读取仍判定为损坏")).into(),
        );
    }
    Ok(health)
}

#[tauri::command]
pub fn reset_config(
    state: State<'_, ManagerState>,
    which: String,
) -> Result<ConfigHealth, CommandError> {
    let _op = begin_guard(&state, OperationKind::SetInstallRoot)?;
    match which.as_str() {
        "settings" => {
            let mut settings = PersistedAppSettings::default();
            normalize_settings_for_target(&mut settings, &state.target);
            crate::app::codex_self_update::sync_setting(settings.disable_codex_self_updates)?;
            settings.save()?;
        }
        "provenance" => {
            ProvenanceStore::default().save()?;
        }
        _ => {
            return Err(
                AppError::Internal("配置类型必须是 settings 或 provenance".to_string()).into(),
            )
        }
    }
    log::info!("reset config which={which}");
    let health = refresh_config_health(&state);
    let status = match which.as_str() {
        "settings" => health.settings_status.as_str(),
        "provenance" => health.provenance_status.as_str(),
        _ => "ok",
    };
    if status == "corrupt" {
        return Err(AppError::Internal(format!("已重置 {which}，但重新读取仍判定为损坏")).into());
    }
    Ok(health)
}

/// Retry only failed ancillary steps after a partial install/uninstall.
/// Never re-runs full install or uninstall of the app itself.
///
/// `purge_user_data` is destructive (deletes `~/.codex`): it requires the same
/// explicit confirm + armed uninstall token as a full uninstall, so it cannot
/// be one-clicked from a recovery CTA.
#[tauri::command]
pub fn retry_ancillary(
    state: State<'_, ManagerState>,
    request: AncillaryRetryRequest,
    confirm: Option<bool>,
    token: Option<OperationToken>,
) -> Result<AncillaryRetryReport, CommandError> {
    let actions = &request.actions;
    let path = request.path.as_deref();
    let purge = request.purge_user_data
        && actions
            .iter()
            .any(|a| a == crate::app::operation_outcome::recovery::PURGE_USER_DATA);
    // Hold either a scoped adopt lock or a validated destructive uninstall token
    // for the duration of the retry. Drop ends the token/lock (fields unread on purpose).
    #[allow(dead_code)]
    enum RetryGuard {
        Scoped(OperationGuard),
        Detached(DetachedGuard),
    }
    let _guard: RetryGuard = if purge {
        if confirm != Some(true) {
            return Err(
                AppError::Internal("清除用户数据需要二次确认（confirm=true）".to_string()).into(),
            );
        }
        let token = token.ok_or_else(|| {
            AppError::Internal(
                "清除用户数据需要破坏性令牌（先 arm_destructive uninstall）".to_string(),
            )
        })?;
        let guard = DetachedGuard::validate_with_phase(&state, token, OperationPhase::Committing)?;
        RetryGuard::Detached(guard)
    } else {
        RetryGuard::Scoped(begin_guard(&state, OperationKind::Adopt)?)
    };
    match state.target.os {
        OperatingSystem::Macos => retry_macos_ancillary(actions, path, purge).map_err(Into::into),
        OperatingSystem::Windows => {
            let settings = windows_domain_settings_for_persisted(&state);
            retry_windows_ancillary(&settings, actions, path, purge).map_err(Into::into)
        }
        _ => Err(AppError::UnsupportedPlatform.into()),
    }
}

#[tauri::command]
pub fn begin_operation(
    state: State<'_, ManagerState>,
    kind: OperationKind,
) -> Result<OperationToken, CommandError> {
    state
        .operations
        .begin_detached(kind)
        .map_err(|err| {
            log::warn!(
                "begin_operation rejected kind={} error={err}",
                kind.as_str()
            );
            AppError::from(err)
        })
        .map_err(Into::into)
}

#[tauri::command]
pub fn arm_destructive(
    state: State<'_, ManagerState>,
    kind: OperationKind,
) -> Result<OperationToken, CommandError> {
    if !matches!(kind, OperationKind::Update | OperationKind::Uninstall) {
        return Err(
            AppError::Internal("仅 update/uninstall 操作可使用破坏性令牌".to_string()).into(),
        );
    }
    state
        .operations
        .begin_detached(kind)
        .map_err(|err| {
            log::warn!(
                "arm_destructive rejected kind={} error={err}",
                kind.as_str()
            );
            AppError::from(err)
        })
        .map_err(Into::into)
}

#[tauri::command]
pub fn end_operation(
    state: State<'_, ManagerState>,
    token: OperationToken,
) -> Result<(), CommandError> {
    state
        .operations
        .end(token)
        .map_err(AppError::from)
        .map_err(Into::into)
}

/// Current same-process operation lease, if any. Used by the frontend on mount
/// to reattach progress/phase UI after a renderer reload without re-arming work.
#[tauri::command]
pub fn get_operation_snapshot(
    state: State<'_, ManagerState>,
) -> Result<Option<OperationSnapshot>, CommandError> {
    Ok(state.operations.snapshot())
}

/// Last transfer that reached a confirmed paused terminal state. The active
/// lease may already be gone by the time a replacement renderer polls.
#[tauri::command]
pub fn get_paused_operation_snapshot(
    state: State<'_, ManagerState>,
) -> Result<Option<OperationSnapshot>, CommandError> {
    Ok(state.operations.paused_snapshot())
}

/// Token-keyed terminal evidence for a renderer that lost the original invoke
/// promise. `failed-before-commit` and `rolled-back` prove that retrying a fresh
/// install is safe; unresolved committing/finishing failures remain outcome-unknown.
#[tauri::command]
pub fn get_operation_completion(
    state: State<'_, ManagerState>,
    token: OperationToken,
) -> Result<Option<OperationCompletion>, CommandError> {
    Ok(state.operations.completion(&token))
}

/// The user confirmed quitting from the close dialog — flag it and exit so the
/// CloseRequested / ExitRequested guards stop intercepting and let it go.
/// Still refuses when the backend is in a non-interruptible install phase.
#[tauri::command]
pub fn confirm_quit(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
) -> Result<(), CommandError> {
    let confirm_close = crate::app::settings_store::AppSettings::load().confirm_close;
    // Decide and arm exit under the SAME operation mutex used by phase changes.
    // If the worker already reached commit this returns Block. Otherwise both app
    // abort latches and force_quit are set before it can cross that boundary, so
    // the final pre-commit checkpoint observes the cancellation.
    let policy = state.operations.prepare_quit(confirm_close, true, || {
        let _ = cancel_macos_download();
        let _ = cancel_windows_download();
        state
            .force_quit
            .store(true, std::sync::atomic::Ordering::SeqCst);
    });
    if let QuitPolicy::Block {
        phase,
        reason_code,
        reason,
        kind,
    } = &policy
    {
        log::warn!(
            "confirm_quit blocked phase={} reason_code={reason_code} kind={:?} reason={reason}",
            phase.as_str(),
            kind
        );
        crate::dispatch_shell_event(
            &app,
            crate::app::shell::ShellEvent::QuitBlocked(policy.clone()),
        );
        return Err(AppError::Busy(reason.clone()).into());
    }
    crate::exit_after_confirm(&app);
    Ok(())
}

/// Windows-only: return the current user's default portable install root.
#[tauri::command]
pub fn win_default_install_root(state: State<'_, ManagerState>) -> Result<String, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    Ok(PersistedAppSettings::default().install_root)
}

/// Windows-only: open a system folder picker for the portable install root.
#[tauri::command]
pub async fn win_pick_install_dir(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
) -> Result<Option<String>, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let start_dir = dialog_start_dir(&PersistedAppSettings::load().install_root);
    let selected = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择 Codex 安装位置")
            .set_directory(start_dir)
            .blocking_pick_folder()
            .map(|path| {
                path.into_path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| AppError::Internal(format!("读取选择的文件夹失败: {e}")))
            })
            .transpose()
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))??;
    match selected {
        Some(path) => tauri::async_runtime::spawn_blocking(move || {
            install_root_from_picked_dir(&path).map(Some)
        })
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))?
        .map_err(Into::into),
        None => Ok(None),
    }
}

/// Windows-only: let the user pick an existing portable/self-extracted Codex directory.
#[tauri::command]
pub async fn win_pick_existing_install(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
) -> Result<Option<InstalledWindowsCodex>, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let start_dir = dialog_start_dir(&PersistedAppSettings::load().install_root);
    let selected = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择已安装的 Codex 位置")
            .set_directory(start_dir)
            .blocking_pick_folder()
            .map(|path| {
                path.into_path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| AppError::Internal(format!("读取选择的文件夹失败: {e}")))
            })
            .transpose()
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))??;
    selected
        .as_deref()
        .map(|path| detect_windows_install_at_path(Path::new(path)))
        .transpose()
        .map_err(Into::into)
}

/// Windows-only: adopt the user-selected Codex directory.
#[tauri::command]
pub fn win_adopt_path(
    state: State<'_, ManagerState>,
    path: String,
) -> Result<WinInstallStatus, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::Adopt)?;
    let settings = windows_domain_settings_for_persisted(&state);
    adopt_windows_path(&settings, Path::new(&path)).map_err(Into::into)
}

/// Windows-only: persist a validated portable install root.
#[tauri::command]
pub async fn win_set_install_root(
    state: State<'_, ManagerState>,
    path: String,
) -> Result<PersistedAppSettings, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::SetInstallRoot)?;
    let install_root =
        tauri::async_runtime::spawn_blocking(move || validate_install_root_path(&path))
            .await
            .map_err(|e| AppError::Internal(format!("join: {e}")))??;
    let mut settings = PersistedAppSettings::load();
    settings.install_root = install_root;
    settings.normalize();
    settings.save()?;
    let path = &settings.install_root;
    log::info!("set Windows install root path={path}");
    Ok(settings)
}

/// Windows-only: reset the remembered portable install root to the per-user default.
#[tauri::command]
pub async fn win_reset_install_root(
    state: State<'_, ManagerState>,
) -> Result<PersistedAppSettings, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::SetInstallRoot)?;
    let default_install_root = PersistedAppSettings::default().install_root;
    let install_root = tauri::async_runtime::spawn_blocking(move || {
        validate_install_root_path(&default_install_root)
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))??;
    let mut settings = PersistedAppSettings::load();
    settings.install_root = install_root;
    settings.normalize();
    settings.save()?;
    let path = &settings.install_root;
    log::info!("reset Windows install root path={path}");
    Ok(settings)
}

/// macOS-only **destructive**: uninstall Codex. Requires explicit `confirm`.
/// `keep_codex_home` defaults true at the UI — `~/.codex` survives unless the
/// user opts out. Runs the blocking work off the main thread.
#[tauri::command]
pub async fn mac_uninstall(
    state: State<'_, ManagerState>,
    confirm: bool,
    token: OperationToken,
    keep_codex_home: bool,
) -> Result<MacUninstallReport, CommandError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::UnsupportedPlatform.into());
    }
    if !confirm {
        return Err(AppError::Internal("拒绝执行：卸载必须带显式 confirm".to_string()).into());
    }
    let _op = DetachedGuard::validate_with_phase(&state, token, OperationPhase::Committing)?;
    // Uninstall has no resumable cancellation protocol. Treat the whole worker
    // as point-of-no-return so every native/window quit path blocks until the
    // removal and ancillary bookkeeping have settled.
    tauri::async_runtime::spawn_blocking(move || uninstall_macos(keep_codex_home))
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))?
        .map_err(Into::into)
}

/// Windows-only: background pre-download guard. It stages only when the user
/// enabled auto download and the current network passes the metered policy.
#[tauri::command]
pub async fn win_auto_stage_update(
    state: State<'_, ManagerState>,
    enabled: bool,
    allow_metered: bool,
) -> Result<WinAutoStageReport, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = if enabled {
        match state.operations.begin(OperationKind::Update) {
            Ok(guard) => Some(guard),
            Err(OperationError::BusySameProcess(_) | OperationError::BusyOtherProcess) => {
                return Ok(auto_stage_busy_report(enabled, allow_metered));
            }
            Err(err) => return Err(AppError::from(err).into()),
        }
    } else {
        None
    };
    let endpoints = windows_endpoints_for_settings(&state)?;
    let settings = windows_domain_settings_for_persisted(&state);
    let install_mode = windows_install_mode_for_settings();
    let network = win_network_config_for_settings()?;
    tauri::async_runtime::spawn_blocking(move || {
        auto_stage_windows_update_with_install_mode_and_network(
            &endpoints,
            &settings,
            enabled,
            allow_metered,
            &install_mode,
            &network,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

/// Windows-only: request pausing an active background/manual download.
/// Partial bytes are left in place for the next resume-capable staging run.
#[tauri::command]
pub fn win_pause_download(
    state: State<'_, ManagerState>,
    operation_id: String,
) -> Result<bool, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    Ok(state
        .operations
        .request_pause(&OperationToken(operation_id), pause_windows_download))
}

/// Windows-only: request cancellation of an active background/manual download.
/// Partial bytes are discarded.
#[tauri::command]
pub fn win_cancel_download(
    state: State<'_, ManagerState>,
    operation_id: String,
) -> Result<bool, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    Ok(state
        .operations
        .request_cancellation(&OperationToken(operation_id), cancel_windows_download))
}

/// Windows-only: discard a PAUSED download. Drops the cached `.part` left for
/// resume when the user cancels from the paused state instead of resuming.
#[tauri::command]
pub fn win_discard_download(state: State<'_, ManagerState>) -> Result<(), CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    discard_windows_download()?;
    state.operations.clear_paused_snapshot();
    Ok(())
}

/// Whether "launch at login" is currently enabled (off by default).
#[tauri::command]
pub fn get_autostart(app: tauri::AppHandle) -> Result<bool, CommandError> {
    app.autolaunch()
        .is_enabled()
        .map_err(|e| AppError::Internal(format!("autostart: {e}")).into())
}

/// Enable/disable launch at login. The user opts in explicitly from Settings.
#[tauri::command]
pub fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<(), CommandError> {
    let mgr = app.autolaunch();
    let result = if enabled { mgr.enable() } else { mgr.disable() };
    result.map_err(|e| AppError::Internal(format!("autostart: {e}")).into())
}

/// Open an external http(s) URL in the user's default browser. Restricted to
/// http(s) so it can't be coerced into launching arbitrary local handlers.
#[tauri::command]
pub fn open_url(url: String) -> Result<(), CommandError> {
    validate_external_http_url(&url)?;
    let host = redact_url(&url);
    log::info!("open external URL host={host}");
    open_external_url(&url).map_err(|e| AppError::Internal(format!("打开链接失败: {e}")).into())
}

#[tauri::command]
pub fn get_diagnostics(app: tauri::AppHandle, state: State<'_, ManagerState>) -> Diagnostics {
    log::info!("collecting diagnostics");
    crate::app::diagnostics::collect_diagnostics(&app, &state)
}

#[tauri::command]
pub async fn write_clipboard_text(app: tauri::AppHandle, text: String) -> Result<(), CommandError> {
    tauri::async_runtime::spawn_blocking(move || crate::app::clipboard::write_text(&app, &text))
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .map_err(|error| AppError::Internal(format!("复制到剪贴板失败: {error}")).into())
}

/// Lightweight native host architecture for package selection. Unlike full
/// diagnostics this performs no install, PowerShell, config, or log probes.
#[tauri::command]
pub fn get_host_architecture(state: State<'_, ManagerState>) -> String {
    state.target.arch.as_str().to_string()
}

#[tauri::command]
pub fn open_logs_dir(app: tauri::AppHandle) -> Result<(), CommandError> {
    let dir = crate::app::logging::logs_dir(&app)
        .ok_or_else(|| AppError::Internal("无法定位日志目录".to_string()))?;
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.display();
    log::info!("open logs dir path={path}");
    open_dir_platform(&dir).map_err(|e| AppError::Internal(format!("打开日志目录失败: {e}")).into())
}

#[cfg(target_os = "macos")]
fn open_dir_platform(dir: &Path) -> Result<(), String> {
    std::process::Command::new("/usr/bin/open")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "windows")]
fn open_dir_platform(dir: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation: Vec<u16> = OsStr::new("open").encode_wide().chain([0]).collect();
    let target: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        Err(format!("ShellExecuteW failed with code {result}"))
    } else {
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn open_dir_platform(dir: &Path) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_codex_home() -> Result<(), CommandError> {
    let dir = paths::codex_home_dir()
        .ok_or_else(|| AppError::Internal("无法定位 Codex 数据目录".to_string()))?;
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.display();
    log::info!("open Codex home path={path}");
    open_dir_platform(&dir)
        .map_err(|e| AppError::Internal(format!("打开 Codex 数据目录失败: {e}")).into())
}

#[tauri::command]
pub fn log_frontend_error(payload: FrontendErrorPayload) {
    let kind = single_line(&payload.kind);
    let message = single_line(&payload.message);
    let stack = payload
        .stack
        .as_deref()
        .map(single_line)
        .unwrap_or_else(|| "none".to_string());
    let component_stack = payload
        .component_stack
        .as_deref()
        .map(single_line)
        .unwrap_or_else(|| "none".to_string());
    log::error!(
        "frontend error kind={kind} message={message} stack={stack} component_stack={component_stack}"
    );
}

fn single_line(value: &str) -> String {
    value.replace('\r', "\\r").replace('\n', "\\n")
}

fn validate_external_http_url(url: &str) -> Result<(), AppError> {
    if url
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
    {
        return Err(AppError::Internal("链接包含非法字符".to_string()));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(AppError::Internal("仅支持 http(s) 链接".to_string()));
    };
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) {
        return Err(AppError::Internal("仅支持 http(s) 链接".to_string()));
    }
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('.');
    if host.is_empty() || host.contains('@') {
        return Err(AppError::Internal("链接缺少有效主机名".to_string()));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_external_url(url: &str) -> Result<(), String> {
    std::process::Command::new("/usr/bin/open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "windows")]
fn open_external_url(url: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation: Vec<u16> = OsStr::new("open").encode_wide().chain([0]).collect();
    let target: Vec<u16> = OsStr::new(url).encode_wide().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        Err(format!("ShellExecuteW failed with code {result}"))
    } else {
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn open_external_url(url: &str) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod open_url_tests {
    use super::validate_external_http_url;

    #[test]
    fn accepts_http_urls_with_query_delimiters() {
        assert!(validate_external_http_url("https://example.com/a?x=1&y=2").is_ok());
    }

    #[test]
    fn rejects_non_http_and_shell_sensitive_url_shapes() {
        for url in [
            "file:///C:/Windows/notepad.exe",
            "https://example.com/a b",
            "https://example.com\\evil",
            "https://user@example.com/",
            "https://",
        ] {
            assert!(
                validate_external_http_url(url).is_err(),
                "{url} should be rejected"
            );
        }
    }
}

/// Windows-only: classify the installed Codex (managed / external / none).
///
/// Async + `spawn_blocking` so AppX / PowerShell status probes cannot freeze the
/// WebView when enterprise policy or a hung AppX service stalls detection.
#[tauri::command]
pub async fn win_status(state: State<'_, ManagerState>) -> Result<WinInstallStatus, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let settings = windows_domain_settings_for_persisted(&state);
    tauri::async_runtime::spawn_blocking(move || win_install_status(&settings))
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))
        .map_err(Into::into)
}

/// Windows-only: adopt the detected external install (after explicit consent).
///
/// Async + `spawn_blocking` so filesystem / provenance work stays off the UI thread.
#[tauri::command]
pub async fn win_adopt(state: State<'_, ManagerState>) -> Result<WinInstallStatus, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    let _op = begin_guard(&state, OperationKind::Adopt)?;
    let settings = windows_domain_settings_for_persisted(&state);
    tauri::async_runtime::spawn_blocking(move || adopt_windows_install(&settings))
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))?
        .map_err(Into::into)
}

/// Windows-only: open the installed Codex. A persisted theme uses the same
/// debuggable launch + injection path as macOS before falling back to a plain
/// launch when no theme is selected (or another operation owns the app).
///
/// Async + `spawn_blocking` so PowerShell AUMID activation (or portable spawn)
/// cannot freeze the WebView while the OS is cold-starting Codex. Errors still
/// surface to the UI after the blocking work finishes.
#[tauri::command]
pub async fn win_launch_codex(
    app: AppHandle,
    state: State<'_, ManagerState>,
) -> Result<(), CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    launch_windows_from_settings(&app, &state, state.operations.snapshot().is_none()).await
}

fn prepare_windows_locale_open(
    mut settings: DomainAppSettings,
    gui_running: Result<bool, AppError>,
    ensure_fresh: impl FnOnce(&DomainAppSettings) -> Result<(), AppError>,
) -> Result<DomainAppSettings, AppError> {
    // An existing desktop cannot inherit a new environment. Only omit it from
    // the activation request; cold launches still use the persisted settings.
    if gui_running? {
        settings.codex_launch_environment.clear();
    } else {
        ensure_fresh(&settings)?;
    }
    Ok(settings)
}

pub(crate) async fn launch_windows_from_settings(
    app: &AppHandle,
    state: &ManagerState,
    allow_customization: bool,
) -> Result<(), CommandError> {
    let persisted = PersistedAppSettings::load();
    let mut settings = windows_launch_settings(&persisted, state.settings.clone());
    let customized = allow_customization && persisted.has_codex_customization();
    if !settings.codex_launch_environment.trim().is_empty() && customized {
        settings = tauri::async_runtime::spawn_blocking(move || {
            let root = crate::app::codex_theme::installed_codex_path()?;
            let gui_running = codex_win_engine::sys::codex_gui_running_for_root(&root)
                .map_err(|error| AppError::Engine(error.to_string()));
            prepare_windows_locale_open(
                settings,
                gui_running,
                crate::app::win_update::ensure_fresh_codex_launch,
            )
        })
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))??;
    }
    if customized {
        let localized =
            crate::app::codex_theme::open_with_locale(&state.codex_theme, &persisted)
                .await?;
        if locale_open_handled(localized, |message| show_locale_warning(app, message)) {
            return Ok(());
        }
    }
    tauri::async_runtime::spawn_blocking(move || crate::app::win_update::launch_codex(&settings))
        .await
        .map_err(|e| AppError::Internal(format!("join: {e}")))?
        .map_err(Into::into)
}

/// Windows-only: guarded execution. Requires explicit confirmation, stages and
/// verifies the MSIX first, then attempts Add-AppxPackage without elevation or
/// policy changes. Reports portable fallback need transparently.
#[tauri::command]
pub async fn win_perform_update(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
    confirm: bool,
    token: OperationToken,
    install_root: Option<String>,
    expected: WinPerformExpectation,
    resume_kind: OperationResumeKind,
) -> Result<WinPerformReport, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    if !confirm {
        return Err(
            AppError::Internal("拒绝执行：Windows 更新必须带显式 confirm".to_string()).into(),
        );
    }
    let mut op = DetachedGuard::validate_tracked(&state, token)?;
    op.set_phase(OperationPhase::Preparing);
    let endpoints = windows_endpoints_for_settings(&state)?;
    let mut settings = windows_domain_settings_for_persisted(&state);
    // Validate (but don't yet persist) an explicitly chosen install root: it
    // only becomes the remembered default after the install actually succeeds,
    // so a failed or cancelled attempt never changes the user's saved location.
    let pending_install_root = match install_root {
        Some(raw) => {
            let validated =
                tauri::async_runtime::spawn_blocking(move || validate_install_root_path(&raw))
                    .await
                    .map_err(|e| AppError::Internal(format!("join: {e}")))??;
            settings.install_root = validated.clone();
            Some(validated)
        }
        None => None,
    };
    if let Some(token) = op.token_clone() {
        state
            .operations
            .set_resume_context(
                &token,
                OperationResumeContext {
                    kind: resume_kind,
                    install_root: pending_install_root.clone(),
                    expectation: OperationResumeExpectation::Windows {
                        current_version: expected.current_version.clone(),
                        target_version: expected.latest_version.clone(),
                        package_moniker: expected.package_moniker.clone(),
                        route: expected.route.clone(),
                    },
                },
            )
            .map_err(AppError::from)?;
    }
    let install_mode = windows_install_mode_for_settings();
    let network = win_network_config_for_settings()?;
    let progress_app = app.clone();
    let ops = op.operations();
    let phase_token = op.token_clone();
    let progress_token = phase_token.clone();
    let progress_ops = ops.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        let report = move |p: WinDownloadProgress| {
            if let Some(token) = progress_token.as_ref() {
                emit_op_download_progress(
                    &progress_app,
                    &progress_ops,
                    token,
                    "win://download-progress",
                    p.downloaded,
                    p.total,
                    p.source,
                );
            } else {
                let _ = progress_app.emit("win://download-progress", p);
            }
        };
        let phase_hook = |phase: OperationPhase| {
            if let Some(token) = phase_token.as_ref() {
                let _ = ops.set_phase(token, phase);
            }
        };
        let evidence_hook = |evidence: OperationEvidence| {
            if let Some(token) = phase_token.as_ref() {
                let result = match evidence {
                    OperationEvidence::MutationStarted => ops.mark_mutation_started(token),
                    OperationEvidence::MutationRolledBack => ops.mark_mutation_rolled_back(token),
                    OperationEvidence::OutcomeAmbiguous => ops.mark_outcome_ambiguous(token),
                };
                if let Err(error) = result {
                    log::error!("failed to record Windows operation evidence: {error}");
                }
            }
        };
        crate::app::install_tx::recover_pending_transactions(None);
        perform_windows_update_with_install_mode_network_and_phase(
            &endpoints,
            &settings,
            confirm,
            &install_mode,
            Some(expected),
            &report,
            &network,
            Some(&phase_hook),
            Some(&evidence_hook),
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?;
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            op.confirm_pause_if_cancelled(&error);
            invalidate_retained_pause_if_stale(&state.operations, &error);
            return Err(error.into());
        }
    };
    let report = resume_windows_locale(&state, report).await;
    if let Some(root) = pending_install_root {
        if report.success {
            let mut saved = PersistedAppSettings::load();
            saved.install_root = root;
            saved.normalize();
            saved.save()?;
        }
    }
    if report.success {
        // The staged MSIX was consumed by the install — drop the cache. A failed
        // or cancelled perform leaves it so the next run (or a resume) reuses the
        // partial/full artifact instead of re-downloading. `stage`/`auto_stage`
        // never clear it: they're pre-downloads whose whole point is to be reused.
        // Best-effort: the stale sweep reclaims a leftover, so a cleanup failure
        // must not turn a successful install into an error.
        let _ = crate::app::staging::clear_download_cache();
    }
    op.mark_succeeded();
    Ok(report)
}

async fn locale_recovery_warning(
    state: &ManagerState,
    launch: &crate::app::codex_theme::LocaleRelaunch,
) -> Option<String> {
    if matches!(launch, crate::app::codex_theme::LocaleRelaunch::NotRequested)
        || !PersistedAppSettings::load().has_codex_customization()
    {
        return None;
    }
    state.codex_theme.verify_localized_launch(launch, std::time::Duration::from_secs(15)).await.err()
        .map(|error| format!("Codex 已重新打开，但未能恢复中文补译：{error}"))
}

async fn resume_windows_locale(state: &ManagerState, mut report: WinPerformReport) -> WinPerformReport {
    if let Some(warning) = locale_recovery_warning(state, &report.locale_relaunched).await {
        report.locale_warning = Some(warning.clone());
        report.outcome.push_warning(warning.clone());
        report.notes.push(warning);
    }
    report
}

/// Windows-only historical/offline MSIX install. Reuses the verified normal
/// perform tail, whose Add-AppxPackage path explicitly opts into
/// ForceUpdateFromAnyVersion for real downgrade support.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn win_install_historical_release(
    app: tauri::AppHandle,
    state: State<'_, ManagerState>,
    confirm: bool,
    token: OperationToken,
    release_tag: String,
    asset_name: String,
    local_path: Option<String>,
    architecture: String,
    block_updates: bool,
    install_root: Option<String>,
    expected: HistoricalWinExpectation,
) -> Result<WinPerformReport, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    if !confirm {
        return Err(AppError::Internal(
            "拒绝执行：Windows 历史版本安装必须带显式 confirm".to_string(),
        )
        .into());
    }
    let architecture = parse_release_architecture(&architecture)?;
    validate_historical_architecture(&state.target, architecture)?;
    let mut op = DetachedGuard::validate_tracked(&state, token)?;
    op.set_phase(OperationPhase::Preparing);
    // Cover Release resolution as well as the installer itself so an error
    // before the inner WinAbortGuard is created cannot leak a cancel latch into
    // the next operation.
    let _abort_scope = WinAbortGuard::new();
    let mut settings = windows_domain_settings_for_persisted(&state);
    // Match the normal fresh-install flow: validate the one-shot destination
    // before use, but remember it only after the historical install succeeds.
    let pending_install_root = match install_root {
        Some(raw) => {
            let validated =
                tauri::async_runtime::spawn_blocking(move || validate_install_root_path(&raw))
                    .await
                    .map_err(|e| AppError::Internal(format!("join: {e}")))??;
            settings.install_root = validated.clone();
            Some(validated)
        }
        None => None,
    };
    let resume_install_root = pending_install_root.clone();
    let install_mode = windows_install_mode_for_settings();
    let local_path = local_path.map(PathBuf::from);
    let was_local = local_path.is_some();
    let network = if was_local {
        codex_win_engine::NetworkConfig::system()
    } else {
        win_network_config_for_settings()?
    };
    let progress_app = app.clone();
    let ops = op.operations();
    let phase_token = op.token_clone();
    let progress_token = phase_token.clone();
    let progress_ops = ops.clone();
    let previous_block_updates = PersistedAppSettings::load().disable_codex_self_updates;
    let policy_transition =
        (previous_block_updates != block_updates).then_some(SelfUpdatePolicyTransition {
            previous_disabled: previous_block_updates,
            requested_disabled: block_updates,
        });
    let policy_attempted = Arc::new(AtomicBool::new(false));
    let policy_attempted_worker = Arc::clone(&policy_attempted);
    let policy_install_state =
        Arc::new(AtomicU8::new(HistoricalPolicyInstallState::PreCommit as u8));
    let policy_install_state_worker = Arc::clone(&policy_install_state);
    let report = tauri::async_runtime::spawn_blocking(move || {
        let fetch = |url: &str| {
            codex_win_engine::fetch_text_with_network(url, &network)
                .map_err(|e| AppError::Engine(e.to_string()))
        };
        let resolved = if let Some(path) = local_path.as_ref() {
            let resolved = resolve_windows_local_package(path, architecture)?;
            if resolved.release_tag != release_tag || resolved.name != asset_name {
                return Err(AppError::StaleExpectation(
                    "本地 MSIX 在确认后发生变化，请重新选择并确认".to_string(),
                ));
            }
            resolved
        } else {
            let resolved = resolve_release_asset(
                &release_tag,
                &asset_name,
                ReleasePlatform::Windows,
                architecture,
                &fetch,
            )?;
            verify_release_checksum(&resolved, &fetch)?;
            resolved
        };
        if let Some(token) = phase_token.as_ref() {
            ops.set_historical_context(
                token,
                historical_resume_context(
                    &resolved,
                    local_path.as_deref(),
                    block_updates,
                    HistoricalResumeExpectation::Windows {
                        current_path: expected.current_path.clone(),
                        current_version: expected.current_version.clone(),
                        current_source: expected.current_source.clone(),
                    },
                    resume_install_root.as_deref(),
                ),
            )
            .map_err(AppError::from)?;
        }
        let progress = move |p: WinDownloadProgress| {
            if let Some(token) = progress_token.as_ref() {
                emit_op_download_progress(
                    &progress_app,
                    &progress_ops,
                    token,
                    "win://download-progress",
                    p.downloaded,
                    p.total,
                    p.source,
                );
            }
        };
        let phase_hook = |phase: OperationPhase| {
            if let Some(token) = phase_token.as_ref() {
                let _ = ops.set_phase(token, phase);
            }
        };
        let evidence_hook = |evidence: OperationEvidence| {
            record_windows_policy_install_state(&policy_install_state_worker, evidence);
            if let Some(token) = phase_token.as_ref() {
                let result = match evidence {
                    OperationEvidence::MutationStarted => ops.mark_mutation_started(token),
                    OperationEvidence::MutationRolledBack => ops.mark_mutation_rolled_back(token),
                    OperationEvidence::OutcomeAmbiguous => ops.mark_outcome_ambiguous(token),
                };
                if let Err(error) = result {
                    log::error!("failed to record Windows historical install evidence: {error}");
                }
            }
        };
        let before_commit = || {
            policy_attempted_worker.store(true, Ordering::SeqCst);
            persist_historical_self_update_policy(block_updates)
        };
        crate::app::install_tx::recover_pending_transactions(None);
        install_windows_historical_release(
            resolved,
            local_path,
            &settings,
            &install_mode,
            expected,
            &progress,
            &network,
            Some(&phase_hook),
            Some(&evidence_hook),
            policy_transition,
            Some(&before_commit),
        )
    })
    .await;
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            // Add-AppxPackage and the portable swap are both external mutation
            // boundaries. A panicked worker cannot prove that neither landed.
            HistoricalPolicyInstallState::OutcomeUnknown.store(&policy_install_state);
            Err(AppError::Internal(format!("join: {error}")))
        }
    };
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            op.confirm_pause_if_cancelled(&error);
            invalidate_retained_pause_if_stale(&state.operations, &error);
            let error = if previous_block_updates != block_updates
                && policy_attempted.load(Ordering::SeqCst)
                && HistoricalPolicyInstallState::load(&policy_install_state)
                    .policy_may_be_restored()
            {
                rollback_historical_policy_after_failure(previous_block_updates, error)
            } else {
                error
            };
            return Err(error.into());
        }
    };
    let report = resume_windows_locale(&state, report).await;
    if let Some(root) = pending_install_root {
        if report.success && report.portable.is_some() {
            let mut saved = PersistedAppSettings::load();
            saved.install_root = root;
            saved.normalize();
            saved.save()?;
        }
    }
    if report.success && !was_local {
        let _ = crate::app::staging::clear_download_cache();
    }
    op.mark_succeeded();
    Ok(report)
}

/// Windows-only: guarded uninstall. Only removes installs recorded as managed
/// by this app. User data is preserved unless `purge_user_data` is true.
#[tauri::command]
pub async fn win_uninstall(
    state: State<'_, ManagerState>,
    confirm: bool,
    token: OperationToken,
    purge_user_data: bool,
) -> Result<WinUninstallReport, CommandError> {
    if !matches!(state.target.os, OperatingSystem::Windows) {
        return Err(AppError::UnsupportedPlatform.into());
    }
    if !confirm {
        return Err(
            AppError::Internal("拒绝执行：Windows 卸载必须带显式 confirm".to_string()).into(),
        );
    }
    let _op = DetachedGuard::validate_with_phase(&state, token, OperationPhase::Committing)?;
    // Remove-AppxPackage / portable tree removal must not be killed mid-call.
    let settings = windows_domain_settings_for_persisted(&state);
    tauri::async_runtime::spawn_blocking(move || {
        uninstall_windows_codex(&settings, confirm, purge_user_data)
    })
    .await
    .map_err(|e| AppError::Internal(format!("join: {e}")))?
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::ApiConfigRestartPlan;
    use super::{
        api_config_restart_plan, install_root_from_picked_dir, invalidate_retained_pause_if_stale,
        normalize_windows_source_base, persist_compatibility_for_locale_mode,
        record_macos_policy_install_state, record_windows_policy_install_state,
        settings_or_strict_error, validate_historical_architecture_with_compatibility,
        validate_install_root_path, HistoricalPolicyInstallState, INSTALL_LOCATION_PROBE_PREFIX,
    };
    use crate::app::codex_theme::LocaleMode;
    use crate::app::config_health::StoreLoadHealth;
    use crate::app::mac_update::HistoricalMacEvidence;
    use crate::app::network;
    use crate::app::op_phase::OperationPhase;
    use crate::app::oplock::{OperationKind, OperationManager};
    use crate::app::release_install::ReleaseArchitecture;
    use crate::app::win_update::OperationEvidence;
    use crate::domain::target::{Architecture, OperatingSystem, Target};
    use crate::errors::AppError;
    use std::fs;
    use std::sync::atomic::AtomicU8;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("{name}-{}", std::process::id()))
    }

    #[test]
    fn localized_windows_activation_only_omits_environment_for_an_existing_desktop() {
        let mut settings = super::DomainAppSettings::new(String::new(), String::new());
        settings.codex_launch_environment = "EXAMPLE=1".into();
        settings.locale = Some("zh-CN".into());
        settings.locale_compatibility = true;
        let warm = super::prepare_windows_locale_open(settings.clone(), Ok(true), |_| {
            panic!("an existing desktop must bypass fresh-launch checks")
        })
        .unwrap();
        assert!(warm.codex_launch_environment.is_empty());
        assert_eq!(warm.locale, settings.locale);

        let cold = super::prepare_windows_locale_open(settings.clone(), Ok(false), |input| {
            assert_eq!(input.codex_launch_environment, "EXAMPLE=1");
            Ok(())
        })
        .unwrap();
        assert_eq!(cold.codex_launch_environment, "EXAMPLE=1");
        assert!(super::prepare_windows_locale_open(settings.clone(), Ok(false), |_| {
            Err(AppError::Engine("session busy".into()))
        })
        .is_err());
        assert!(super::prepare_windows_locale_open(
            settings,
            Err(AppError::Engine("process probe failed".into())),
            |_| panic!("an unknown session is not a verified cold launch"),
        )
        .is_err());
    }

    #[test]
    fn failed_restoration_takes_priority_over_the_original_setting_error() {
        let error = crate::errors::AppError::Engine(
            "codex-locale-rollback-failed: setting-verification-failed".into(),
        );
        assert_eq!(super::codex_locale_command_error(error).code, "codex_locale_rollback_failed");
    }

    #[test]
    fn locale_warning_is_reported_without_requesting_a_second_launch() {
        use crate::app::codex_theme::LocaleOpen;

        let mut reported = None;
        let outcome = LocaleOpen::Launched {
            warning: Some("中文补译未恢复".into()),
        };
        assert!(super::locale_open_handled(outcome, |msg| reported = Some(msg)));
        assert_eq!(reported.as_deref(), Some("中文补译未恢复"));

        let unexpected = |_| panic!("unexpected warning");
        assert!(super::locale_open_handled(
            LocaleOpen::Launched { warning: None },
            unexpected
        ));
        assert!(!super::locale_open_handled(LocaleOpen::Activate { warning: None }, unexpected));
        let existing = LocaleOpen::Activate { warning: Some("未连接".into()) };
        assert!(!super::locale_open_handled(existing, |msg| reported = Some(msg)));
        assert_eq!(reported.as_deref(), Some("未连接"));
    }

    #[test]
    fn normalizes_windows_source_base_urls() {
        assert_eq!(
            normalize_windows_source_base("https://example.test/latest/manifest").as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            normalize_windows_source_base("https://example.test/latest/win/").as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            normalize_windows_source_base("https://example.test/latest/win-arm64").as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            normalize_windows_source_base("https://example.test/latest/win-x64").as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            normalize_windows_source_base("https://example.test/custom").as_deref(),
            Some("https://example.test/custom")
        );
        assert!(normalize_windows_source_base("   ").is_none());
    }

    #[test]
    fn historical_architecture_rejects_unrunnable_host_combinations() {
        let target = |os, arch| Target {
            os,
            arch,
            label: "test".to_string(),
        };
        assert!(validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Macos, Architecture::X64),
            ReleaseArchitecture::X64,
            false,
        )
        .is_ok());
        assert!(validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Macos, Architecture::X64),
            ReleaseArchitecture::Arm64,
            true,
        )
        .is_err());
        assert!(validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Macos, Architecture::Arm64),
            ReleaseArchitecture::Arm64,
            false,
        )
        .is_ok());
        assert!(validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Macos, Architecture::Arm64),
            ReleaseArchitecture::X64,
            true,
        )
        .is_ok());
        let missing_rosetta = validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Macos, Architecture::Arm64),
            ReleaseArchitecture::X64,
            false,
        )
        .unwrap_err();
        assert!(missing_rosetta.to_string().contains("Rosetta 2"));
        assert!(validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Windows, Architecture::Arm64),
            ReleaseArchitecture::X64,
            true,
        )
        .is_ok());
        let missing_windows_emulation = validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Windows, Architecture::Arm64),
            ReleaseArchitecture::X64,
            false,
        )
        .unwrap_err();
        assert!(missing_windows_emulation
            .to_string()
            .contains("不支持 x64 仿真"));
        assert!(validate_historical_architecture_with_compatibility(
            &target(OperatingSystem::Macos, Architecture::Unknown),
            ReleaseArchitecture::X64,
            true,
        )
        .is_err());
    }

    #[test]
    fn macos_policy_is_restorable_only_before_mutation_or_after_rollback() {
        let state = AtomicU8::new(HistoricalPolicyInstallState::PreCommit as u8);
        assert!(HistoricalPolicyInstallState::load(&state).policy_may_be_restored());

        record_macos_policy_install_state(&state, HistoricalMacEvidence::MutationStarted);
        assert_eq!(
            HistoricalPolicyInstallState::load(&state),
            HistoricalPolicyInstallState::Mutated
        );
        assert!(!HistoricalPolicyInstallState::load(&state).policy_may_be_restored());

        record_macos_policy_install_state(&state, HistoricalMacEvidence::MutationRolledBack);
        assert_eq!(
            HistoricalPolicyInstallState::load(&state),
            HistoricalPolicyInstallState::RolledBack
        );
        assert!(HistoricalPolicyInstallState::load(&state).policy_may_be_restored());
    }

    #[test]
    fn windows_policy_keeps_add_appx_ambiguity_sticky_across_fallback() {
        let state = AtomicU8::new(HistoricalPolicyInstallState::PreCommit as u8);
        record_windows_policy_install_state(&state, OperationEvidence::OutcomeAmbiguous);
        record_windows_policy_install_state(&state, OperationEvidence::MutationStarted);
        record_windows_policy_install_state(&state, OperationEvidence::MutationRolledBack);
        assert_eq!(
            HistoricalPolicyInstallState::load(&state),
            HistoricalPolicyInstallState::OutcomeUnknown
        );
        assert!(!HistoricalPolicyInstallState::load(&state).policy_may_be_restored());
    }

    #[test]
    fn windows_policy_is_restorable_after_a_confirmed_portable_rollback() {
        let state = AtomicU8::new(HistoricalPolicyInstallState::PreCommit as u8);
        record_windows_policy_install_state(&state, OperationEvidence::MutationStarted);
        record_windows_policy_install_state(&state, OperationEvidence::MutationRolledBack);
        assert_eq!(
            HistoricalPolicyInstallState::load(&state),
            HistoricalPolicyInstallState::RolledBack
        );
        assert!(HistoricalPolicyInstallState::load(&state).policy_may_be_restored());
    }

    #[test]
    fn stale_resume_invalidates_the_retained_backend_pause() {
        let path = temp_path("cam-stale-historical-pause.lock");
        let _ = fs::remove_file(&path);
        let manager = OperationManager::new(path.clone());

        let paused = manager.begin_detached(OperationKind::Install).unwrap();
        manager.validate(&paused).unwrap();
        manager
            .set_phase(&paused, OperationPhase::Downloading)
            .unwrap();
        manager.set_paused(&paused, true).unwrap();
        manager.record_completion(&paused, false).unwrap();
        manager.end(paused).unwrap();
        assert!(manager.paused_snapshot().is_some());

        // Ordinary transient failures keep the resumable bytes/context.
        invalidate_retained_pause_if_stale(
            &manager,
            &AppError::Engine("network unavailable".to_string()),
        );
        assert!(manager.paused_snapshot().is_some());

        // A new resume can fail before emitting progress. Clearing while that
        // lease is active must survive its failed completion and lease release.
        let resume = manager.begin_detached(OperationKind::Install).unwrap();
        manager.validate(&resume).unwrap();
        invalidate_retained_pause_if_stale(
            &manager,
            &AppError::StaleExpectation("install changed".to_string()),
        );
        manager.record_completion(&resume, false).unwrap();
        manager.end(resume).unwrap();
        assert!(manager.paused_snapshot().is_none());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn settings_custom_proxy_requires_a_url() {
        let err = network::validated_custom_proxy("  ", "settings").unwrap_err();
        assert!(err.to_string().contains("代理不能为空"));
        assert_eq!(
            network::validated_custom_proxy("socks5h://127.0.0.1:1080", "settings").unwrap(),
            "socks5h://127.0.0.1:1080"
        );
    }

    #[test]
    fn api_config_restart_uses_locale_compatibility_only_when_idle() {
        assert_eq!(
            api_config_restart_plan(true, false),
            ApiConfigRestartPlan::Localized
        );
        assert_eq!(
            api_config_restart_plan(false, false),
            ApiConfigRestartPlan::Plain
        );
        assert_eq!(
            api_config_restart_plan(true, true),
            ApiConfigRestartPlan::Plain
        );
    }

    #[test]
    fn only_locale_compatibility_customizes_launch_even_with_a_legacy_skin() {
        for (theme, compatibility, expected) in [
            (true, false, false),
            (false, true, true),
            (true, true, true),
            (false, false, false),
        ] {
            let settings = super::PersistedAppSettings {
                codex_theme: theme.then(|| "test-theme".into()),
                codex_locale_compatibility: compatibility,
                ..Default::default()
            };
            assert_eq!(settings.has_codex_customization(), expected);
        }
    }

    #[test]
    fn unrelated_settings_saves_respect_the_last_verified_locale() {
        let saved = super::PersistedAppSettings {
            codex_locale: Some("zh-CN".into()),
            codex_locale_compatibility: true,
            ..Default::default()
        };
        // Home was mounted with the system language before the user enabled Chinese.
        let mut cached = super::PersistedAppSettings {
            windows_install_mode: "portable".into(),
            ..Default::default()
        };
        super::preserve_verified_locale(&mut cached, &saved);
        assert_eq!(cached.windows_install_mode, "portable");
        assert_eq!(cached.codex_locale.as_deref(), Some("zh-CN"));
        assert!(cached.codex_locale_compatibility);

        // A stale Chinese snapshot cannot undo a return to the system language.
        super::preserve_verified_locale(&mut cached, &Default::default());
        assert_eq!(cached.codex_locale, None);
        assert!(!cached.codex_locale_compatibility);
    }

    #[test]
    fn ordinary_saves_cannot_enable_the_supplement_for_a_legacy_locale() {
        let legacy = super::PersistedAppSettings {
            codex_locale: Some("zh-CN".into()),
            ..Default::default()
        };
        let mut cached = super::PersistedAppSettings {
            codex_locale_compatibility: true,
            ..legacy.clone()
        };
        super::preserve_verified_locale(&mut cached, &legacy);
        assert_eq!(cached.codex_locale.as_deref(), Some("zh-CN"));
        assert!(!cached.codex_locale_compatibility);
    }

    #[test]
    fn only_verified_compatibility_mode_remains_persisted() {
        assert!(persist_compatibility_for_locale_mode(&LocaleMode::CompatibilityRuntime));
        assert!(persist_compatibility_for_locale_mode(&LocaleMode::OfficialSupplemented));
        assert!(!persist_compatibility_for_locale_mode(&LocaleMode::SystemDefault));
    }

    #[test]
    fn automatic_manager_check_rejects_uncertain_settings() {
        let settings = crate::app::settings_store::AppSettings::default();
        assert!(settings_or_strict_error(settings.clone(), StoreLoadHealth::ok()).is_ok());
        assert!(settings_or_strict_error(
            settings.clone(),
            StoreLoadHealth::corrupt("settings.json unavailable".to_string())
        )
        .is_err());

        let mut newer_schema = StoreLoadHealth::ok();
        newer_schema.detail = Some("settings schema is newer than supported".to_string());
        assert!(settings_or_strict_error(settings.clone(), newer_schema).is_err());

        let mut unknown_source = StoreLoadHealth::ok();
        unknown_source.unknown_source = Some("future-source".to_string());
        assert!(settings_or_strict_error(settings, unknown_source).is_err());
    }

    #[test]
    fn rejects_non_empty_non_codex_install_root() {
        let root = temp_path("codex-manager-non-empty-root");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("notes.txt"), b"not codex").unwrap();

        let err = validate_install_root_path(&root.to_string_lossy()).unwrap_err();
        assert!(err
            .to_string()
            .contains("安装位置必须是空文件夹，或已有的 Codex 免安装版目录"));

        let _ = fs::remove_dir_all(root);
    }

    fn write_portable_manifest(root: &std::path::Path, identity_name: &str) {
        fs::write(
            root.join("AppxManifest.xml"),
            format!(
                r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="{identity_name}" Publisher="CN=OpenAI OpCo, LLC" Version="26.707.3748.0" ProcessorArchitecture="x64" />
</Package>"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn accepts_existing_codex_portable_install_root() {
        let root = temp_path("codex-manager-existing-portable-root");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("Codex.exe"), b"codex").unwrap();
        write_portable_manifest(&root, "OpenAI.Codex");

        let validated = validate_install_root_path(&root.to_string_lossy()).unwrap();
        assert_eq!(validated, root.to_string_lossy());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_portable_root_with_foreign_identity() {
        // An unpacked non-Codex payload (e.g. ChatGPT Classic) also carries a
        // root-level ChatGPT.exe + AppxManifest.xml. Its identity fails the
        // gate, so the non-empty directory must NOT be treated as replaceable.
        let root = temp_path("codex-manager-foreign-portable-root");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("ChatGPT.exe"), b"classic").unwrap();
        write_portable_manifest(&root, "OpenAI.ChatGPT");

        let err = validate_install_root_path(&root.to_string_lossy()).unwrap_err();
        assert!(err
            .to_string()
            .contains("安装位置必须是空文件夹，或已有的 Codex 免安装版目录"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn picked_non_empty_folder_installs_into_codex_child() {
        let parent = temp_path("codex-manager-picked-parent");
        let _ = fs::remove_dir_all(&parent);
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("existing.txt"), b"user file").unwrap();

        let validated = install_root_from_picked_dir(&parent.to_string_lossy()).unwrap();
        assert_eq!(validated, parent.join("Codex").to_string_lossy());
        // Validation maps to the Codex child but must not create it — the
        // directory only appears at install time.
        assert!(!parent.join("Codex").exists());

        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn validation_does_not_create_the_target_directory() {
        let root = temp_path("codex-manager-validate-no-create").join("Codex");
        let _ = fs::remove_dir_all(root.parent().unwrap());

        let validated = validate_install_root_path(&root.to_string_lossy()).unwrap();
        assert_eq!(validated, root.to_string_lossy());
        // Validating a fresh location must leave the filesystem untouched.
        assert!(
            !root.exists(),
            "validation must not create the install root"
        );

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn validation_removes_parent_replace_probe() {
        let parent = temp_path("codex-manager-validate-probe-cleanup");
        let root = parent.join("Codex");
        let _ = fs::remove_dir_all(&parent);
        fs::create_dir_all(&parent).unwrap();

        validate_install_root_path(&root.to_string_lossy()).unwrap();

        assert!(!fs::read_dir(&parent).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(INSTALL_LOCATION_PROBE_PREFIX)
        }));
        assert!(!root.exists());

        let _ = fs::remove_dir_all(parent);
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_protected_install_root() {
        let Some(program_files) = std::env::var_os("ProgramFiles") else {
            return;
        };
        let root = std::path::PathBuf::from(program_files).join("Codex");

        let err = validate_install_root_path(&root.to_string_lossy()).unwrap_err();
        assert!(err
            .to_string()
            .contains("安装位置不能放在系统目录、管理员目录或磁盘根目录"));
    }

    #[test]
    fn save_settings_unconditionally_validates_launch_environment() {
        for os in [OperatingSystem::Windows, OperatingSystem::Macos] {
            let mut state = super::ManagerState::new();
            state.target.os = os;
            state.operations = OperationManager::new(temp_path("codex-save-settings-env.lock"));

            let oversized = format!(
                "HTTP_PROXY={}",
                "a".repeat(codex_win_engine::sys::MAX_LAUNCH_ENVIRONMENT_BYTES)
            );
            for invalid in [
                "PATH=C:\\evil",
                "node_options=--require=evil.js",
                "ELECTRON_RUN_AS_NODE=1",
                "ELECTRON_NO_ASAR=1",
                "NODE_TLS_REJECT_UNAUTHORIZED=0",
                "__COMPAT_LAYER=RunAsInvoker",
                "HTTP_PROXY=http://127.0.0.1:7890\nhttp_proxy=http://127.0.0.1:7891",
                "HTTP_PROXY=",
                " HTTP_PROXY=http://127.0.0.1:7890",
                oversized.as_str(),
            ] {
                let settings = super::PersistedAppSettings {
                    codex_launch_environment: invalid.to_string(),
                    ..super::PersistedAppSettings::default()
                };
                let err = super::save_settings(&state, settings).unwrap_err();
                assert!(
                    err.message.contains("Codex 启动环境变量"),
                    "{invalid:?} -> {:?}",
                    err
                );
                assert!(!err.message.contains("evil.js"));
            }
        }
    }
}
