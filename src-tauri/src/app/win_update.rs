//! Windows update planning + staging service.
//!
//! Mirrors the macOS command shape while keeping the Windows-specific logic in
//! `codex-win-engine`:
//!   - `plan_windows_update`  — read-only capability + manifest/checksum plan.
//!   - `stage_windows_update` — download MSIX + SHA256 + Authenticode + identity
//!     verification into staging. Non-destructive; it does not install yet.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use codex_win_engine::skydive::{ButtonFiles, ButtonVerification};
use codex_win_engine::{
    cancel_active_download, canonical_codex_package_moniker,
    close_codex_gracefully_for_root, detect_installed_codex,
    detect_portable_install, download_to_with_progress_bounded_with_network,
    fetch_text_with_network, find_msix_sha256, install_msix_sideload_with_observer,
    limits::MAX_PACKAGE_BYTES, parse_manifest, pause_active_download, plan_update,
    precheck_msix_dependencies, probe_capabilities, purge_codex_user_data,
    read_codex_app_version_from_msix, read_msix_identity, remove_msix_package, sha256_file,
    uninstall_portable, validate_codex_identity, verify_openai_authenticode, version_key,
    AuthenticodeReport, CapabilityState, EngineError, InstalledWindowsCodex, MsixHealthReport,
    MsixIdentity, MsixRemoveReport, MsixSideloadReport, NetworkConfig, PortableBoundary,
    PortableInstallReport, PortableUninstallReport, WinCapabilityReport, WinInstallRoute,
    WindowsRelease, WindowsUpdatePlan,
};

use crate::app::install_tx::{ActiveInstallTx, InstallTxKind, SelfUpdatePolicyTransition};
use crate::app::msix_policy_tx::ActiveMsixPolicyTransition;
use crate::app::op_phase::OperationPhase;
use crate::app::operation_outcome::{
    recovery, AncillaryRetryReport, OperationOutcome, StepOutcome,
};
use crate::app::provenance::ProvenanceStore;
use crate::app::release_install::{
    resolved_local_asset, verify_file_digest, ReleaseArchitecture, ReleasePackageFormat,
    ResolvedReleaseAsset,
};
use crate::app::staging;
use crate::domain::manifest::MirrorEndpoints;
use crate::domain::settings::AppSettings;
use crate::errors::AppError;

/// Optional hook for the command layer to publish operation phases (quit policy).
pub type PhaseHook<'a> = dyn Fn(OperationPhase) + Send + Sync + 'a;

/// Completion evidence is intentionally separate from `OperationPhase`.
/// `Committing` blocks app exit before the first rename/platform call, while
/// these events describe whether a rejected command can still prove that the
/// installed app was left unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationEvidence {
    MutationStarted,
    MutationRolledBack,
    OutcomeAmbiguous,
    MsixAdminDenied,
}

pub type EvidenceHook<'a> = dyn Fn(OperationEvidence) + Send + Sync + 'a;
pub type BeforeWinCommitHook<'a> = dyn Fn() -> Result<(), AppError> + Send + Sync + 'a;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WinUpdateReport {
    pub manifest_url: String,
    pub checksums_url: String,
    pub package_url: String,
    pub release: WindowsRelease,
    pub installed: Option<InstalledWindowsCodex>,
    pub capabilities: WinCapabilityReport,
    pub plan: WindowsUpdatePlan,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WinStageReport {
    pub up_to_date: bool,
    pub route: String,
    pub latest_version: String,
    pub package_moniker: String,
    pub download_size: u64,
    pub staged_path: Option<String>,
    #[serde(skip)]
    local_package: bool,
    pub sha256: String,
    pub hash_verified: bool,
    pub authenticode: Option<AuthenticodeReport>,
    pub identity: Option<MsixIdentity>,
    pub identity_verified: bool,
    pub install_ready: bool,
    pub portable_fallback_ready: bool,
    #[serde(skip)]
    intent: InstallIntent,
    #[serde(skip)]
    skydive_files: ButtonVerification,
    pub notes: Vec<String>,
}

/// Only a fresh MSIX install may automatically fall back to portable.
/// Existing installs can change format only through the version picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallIntent {
    Portable,
    PreferMsix,
    KeepMsix,
    SwitchToMsix,
    SwitchToPortable,
}

impl InstallIntent {
    fn ordinary(source: Option<&str>, preference: &str) -> Self {
        match source {
            Some("msix") => Self::KeepMsix,
            Some("portable") => Self::Portable,
            _ if preference == "portable" => Self::Portable,
            _ => Self::PreferMsix,
        }
    }

    fn historical(expected: &HistoricalWinExpectation) -> Self {
        match (
            expected.current_source.as_deref(),
            expected.target_mode.as_str(),
        ) {
            (Some("portable"), "msix") => Self::SwitchToMsix,
            (Some("msix"), "portable") => Self::SwitchToPortable,
            (source, target) => Self::ordinary(source, target),
        }
    }

    fn matches_source(self, source: Option<&str>) -> bool {
        match source {
            Some("msix") => matches!(self, Self::KeepMsix | Self::SwitchToPortable),
            Some("portable") => matches!(self, Self::Portable | Self::SwitchToMsix),
            None => matches!(self, Self::Portable | Self::PreferMsix),
            Some(_) => false,
        }
    }

    fn route(self, recommended: WinInstallRoute) -> WinInstallRoute {
        match self {
            Self::KeepMsix | Self::SwitchToMsix => WinInstallRoute::MsixSideload,
            Self::Portable | Self::SwitchToPortable => WinInstallRoute::PortableFallback,
            Self::PreferMsix => recommended,
        }
    }

    fn check_capabilities(self, capabilities: &WinCapabilityReport) -> Result<(), AppError> {
        if capabilities.recommendation == codex_win_engine::SideloadRecommendation::PortableFallback
        {
            self.require_fallback_consent(format!(
                "MSIX deployment unavailable. {}",
                capabilities.notes.join(" ")
            ))?;
        }
        Ok(())
    }

    fn require_fallback_consent(self, detail: String) -> Result<(), AppError> {
        match self {
            Self::SwitchToMsix => Err(AppError::MsixSwitchFailed(detail)),
            Self::KeepMsix => Err(AppError::MsixUpdateFailed(detail)),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WinAutoStageReport {
    pub enabled: bool,
    pub allow_metered: bool,
    pub attempted: bool,
    pub skipped: bool,
    /// "disabled" | "up-to-date" | "metered-network" | "metered-unknown" | "staged"
    pub reason: String,
    pub stage: Option<WinStageReport>,
    pub capabilities: Option<WinCapabilityReport>,
    pub notes: Vec<String>,
}

// A UI correlation value, never a source of trust. It identifies the
// expected four hashes even if both local writes failed for a repack.
fn skydive_receipt_id(files: &ButtonFiles) -> Option<String> {
    use sha2::{Digest, Sha256};
    Some(
        Sha256::digest(serde_json::to_vec(files).ok()?)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkydiveRepair {
    Retry,
    Reselect,
    CopyLocal,
    MoveInstall,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WinPerformReport {
    pub success: bool,
    pub action: WinPerformAction,
    pub message: String,
    pub stage: WinStageReport,
    pub sideload: Option<MsixSideloadReport>,
    pub portable: Option<PortableInstallReport>,
    pub msix_health: Option<MsixHealthReport>,
    pub installed: Option<InstalledWindowsCodex>,
    pub fallback_available: bool,
    pub fallback_attempted: bool,
    pub relaunch_failed: bool,
    pub skydive_repair: Option<SkydiveRepair>,
    pub skydive_expected_receipt_id: Option<String>,
    pub notes: Vec<String>,
    /// Structured primary/ancillary result (provenance save, residual cleanup).
    #[serde(default)]
    pub outcome: OperationOutcome,
}

impl WinPerformReport {
    pub(crate) fn can_clear_download_cache(&self) -> bool {
        self.success
            && !self.stage.up_to_date
            && !self.outcome.provenance.is_failed()
            && matches!(self.skydive_repair, None | Some(SkydiveRepair::MoveInstall))
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WinPerformAction {
    None,
    MsixSideload,
    PortableFallback,
    PortableFallbackAfterMsixFailure,
    PortableFallbackAfterMsixUnhealthy,
    PortableFallbackMissingFramework,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WinPerformExpectation {
    pub current_path: Option<String>,
    pub current_source: Option<String>,
    pub current_version: Option<String>,
    pub latest_version: String,
    pub package_moniker: String,
    pub route: String,
}

impl WinPerformAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::MsixSideload => "msix-sideload",
            Self::PortableFallback => "portable-fallback",
            Self::PortableFallbackAfterMsixFailure => "portable-fallback-after-msix-failure",
            Self::PortableFallbackAfterMsixUnhealthy => "portable-fallback-after-msix-unhealthy",
            Self::PortableFallbackMissingFramework => "portable-fallback-missing-framework",
        }
    }
}

impl std::fmt::Display for WinPerformAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WinUninstallReport {
    pub success: bool,
    pub action: String,
    pub message: String,
    pub installed_before: Option<InstalledWindowsCodex>,
    pub msix: Option<MsixRemoveReport>,
    pub portable: Option<PortableUninstallReport>,
    pub purged_user_data: bool,
    pub notes: Vec<String>,
    /// Structured primary/ancillary result for partial-success recovery.
    #[serde(default)]
    pub outcome: OperationOutcome,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WinInstallStatus {
    /// Both bundled helpers are present in the managed portable install.
    pub portable_skydive: bool,
    pub skydive_receipt_id: Option<String>,
    /// Only populated after confirming both the recorded portable application
    /// and the MSIX registration are absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_recovery_path: Option<String>,
    /// Checked when the user explicitly adopts a portable directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msix_registered: Option<bool>,
    pub installed: Option<InstalledWindowsCodex>,
    /// "managed" | "external" | "none"
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
    /// Host the bytes are coming from, e.g. `codexapp.agentsmirror.com`.
    pub source: String,
}

fn engine_err(err: impl ToString) -> AppError {
    AppError::Engine(err.to_string())
}

/// An install, adoption and explicit repair all hand off the same receipt.
/// Only a durable replacement retires a failed-save copy. A timeout produces
/// no new receipt and leaves an earlier retry available.
fn save_install_record(
    store: &ProvenanceStore,
    installed: &InstalledWindowsCodex,
) -> Result<(), AppError> {
    let result = store.save();
    #[cfg(windows)]
    if installed.source == "portable"
        && codex_win_engine::skydive::unsupported_location(Path::new(&installed.path))
    {
        return result;
    }
    #[cfg(target_os = "windows")]
    if let Some(receipt) = store
        .managed
        .iter()
        .find(|entry| {
            entry.path == installed.path && entry.build == version_key(&installed.version)
        })
        .and_then(|entry| entry.skydive_receipt.as_deref())
    {
        super::skydive_controls::remember_failed_install(
            installed,
            result.is_err().then_some(receipt),
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = installed;
    result
}

/// Record a managed install without failing the primary install/update when the
/// provenance store cannot be written. Surfaces the failure via [`OperationOutcome`].
fn record_managed_install(
    previous: Option<&InstalledWindowsCodex>,
    installed: &InstalledWindowsCodex,
    source: &str,
    skydive_files: Option<ButtonFiles>,
) -> OperationOutcome {
    let (mut store, _health) = ProvenanceStore::load_with_health();
    let receipt = button_receipt(installed, skydive_files.as_ref());
    #[cfg(windows)]
    let receipt = receipt.or_else(|| {
        if installed.source != "portable"
            || _health.status != super::config_health::ConfigStatus::Ok
            || _health.detail.is_some()
        {
            return None;
        }
        super::skydive_controls::retained_receipt(&store, installed, skydive_files.as_ref())
    });
    if let Some(previous) = previous {
        store.remove(&previous.path);
    }
    store
        .record(
            installed.path.clone(),
            version_key(&installed.version),
            source,
        )
        .skydive_receipt = receipt;
    save_managed_outcome(&store, installed)
}

fn save_managed_outcome(
    store: &ProvenanceStore,
    installed: &InstalledWindowsCodex,
) -> OperationOutcome {
    let mut outcome = OperationOutcome::full_success("present", Some("managed"))
        .with_path(installed.path.clone());
    outcome.cleanup = StepOutcome::not_applicable();
    match save_install_record(store, installed) {
        Ok(()) => outcome,
        Err(e) => {
            let detail = format!("托管记录保存失败（{e}）");
            outcome.provenance = StepOutcome::failed(detail.clone());
            outcome.install_class = Some("external".to_string());
            outcome.push_warning(format!(
                "{detail}；应用已安装，请用「开始管理」重试写入托管记录，勿重复安装"
            ));
            outcome.push_recovery(recovery::RECORD_PROVENANCE);
            outcome
        }
    }
}

/// Build a structured outcome after portable uninstall.
///
/// Primary success means the install tree is gone (removed this run **or**
/// already absent). Cleanup/metadata/provenance failures are partial, not hard
/// failures — the UI can offer ancillary-only recovery CTAs.
fn outcome_from_portable_uninstall(
    portable: &PortableUninstallReport,
    provenance: StepOutcome,
    path: &str,
) -> OperationOutcome {
    let provenance_failed = provenance.is_failed();
    // `removed_files == false` with `success` means the tree was already gone —
    // that is still a successful primary uninstall (nothing left to delete).
    let primary_ok = portable.success;
    let mut outcome = OperationOutcome {
        primary_ok,
        app_state: if primary_ok {
            "absent".to_string()
        } else {
            "present".to_string()
        },
        install_class: if primary_ok {
            Some("none".to_string())
        } else {
            None
        },
        path: Some(path.to_string()),
        provenance,
        cleanup: if portable.partial {
            StepOutcome::failed(
                portable
                    .notes
                    .iter()
                    .find(|n| n.contains("cleanup failed"))
                    .cloned()
                    .unwrap_or_else(|| "metadata cleanup failed".to_string()),
            )
        } else {
            StepOutcome::ok()
        },
        warnings: portable.notes.clone(),
        recovery_actions: Vec::new(),
    };
    if !portable.removed_files && primary_ok {
        outcome.push_warning(
            "Install tree was already absent; performed ancillary cleanup only.".to_string(),
        );
    }
    if outcome.cleanup.is_failed() {
        // Shortcut / uninstall-entry failures.
        if portable.notes.iter().any(|n| {
            n.contains("Start Menu")
                || n.contains("Apps & Features")
                || n.contains("uninstall entry")
        }) {
            outcome.push_recovery(recovery::CLEANUP_METADATA);
        }
        // User-data purge failures (non-fatal).
        if portable.notes.iter().any(|n| {
            let lower = n.to_ascii_lowercase();
            lower.contains("user data") && lower.contains("failed")
        }) {
            outcome.push_recovery(recovery::PURGE_USER_DATA);
        }
        // Fallback: any partial cleanup gets a metadata retry.
        if outcome.recovery_actions.is_empty() {
            outcome.push_recovery(recovery::CLEANUP_METADATA);
        }
    }
    if provenance_failed {
        outcome.push_recovery(recovery::CLEAR_PROVENANCE);
    }
    outcome
}

fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
        .to_string()
}

fn no_progress(_p: DownloadProgress) {}

fn portable_fallback_ready(_endpoints: &MirrorEndpoints) -> bool {
    true
}

fn msix_stem(file_name: &str) -> Option<&str> {
    let base = file_name.rsplit('/').find(|segment| !segment.is_empty())?;
    let suffix_start = base.len().checked_sub(5)?;
    let suffix = base.get(suffix_start..)?;
    if suffix.eq_ignore_ascii_case(".msix") {
        base.get(..suffix_start)
    } else {
        None
    }
}

fn package_file_name_from_url(package_url: &str) -> Result<String, AppError> {
    let parsed = url::Url::parse(package_url)
        .map_err(|e| AppError::Engine(format!("invalid Windows package URL: {e}")))?;
    parsed
        .path()
        .rsplit('/')
        .find(|segment| !segment.is_empty())
        .map(|segment| segment.to_string())
        .ok_or_else(|| AppError::Engine("Windows package URL has no file name".to_string()))
}

fn bind_manifest_checksums(
    release: &WindowsRelease,
    checksums_text: &str,
    package_url: &str,
) -> Result<String, AppError> {
    let package_file = package_file_name_from_url(package_url)?;
    if let Some(url_moniker) = msix_stem(&package_file) {
        if !url_moniker.eq_ignore_ascii_case(&release.package_moniker) {
            let err = AppError::Engine(format!(
                "Windows manifest package moniker {} does not match URL artifact {}",
                release.package_moniker, package_file
            ));
            log::error!("Windows manifest checksums binding mismatch error={err}");
            return Err(err);
        }
    } else {
        log::debug!(
            "Windows package URL has no direct MSIX artifact name; relying on manifest/checksums binding package_file={package_file}"
        );
    }
    if let Some(identity) = release.package_identity.as_deref() {
        if identity != codex_win_engine::OPENAI_PACKAGE_IDENTITY {
            let err = AppError::Engine(format!(
                "Windows manifest package identity {identity} does not match {}",
                codex_win_engine::OPENAI_PACKAGE_IDENTITY
            ));
            log::error!("Windows manifest checksums binding mismatch error={err}");
            return Err(err);
        }
    }
    find_msix_sha256(checksums_text, &release.package_moniker).map_err(|err| {
        log::error!("Windows manifest checksums binding mismatch error={err}");
        engine_err(err)
    })
}

fn read_windows_release(
    endpoints: &MirrorEndpoints,
    network: &NetworkConfig,
) -> Result<(WindowsRelease, String, String), AppError> {
    let manifest_text =
        fetch_text_with_network(&endpoints.manifest_url, network).map_err(engine_err)?;
    let checksums_text =
        fetch_text_with_network(&endpoints.checksums_url, network).map_err(engine_err)?;
    let release = parse_manifest(&manifest_text).map_err(engine_err)?;
    let package_url = endpoints
        .windows_msix_url_for_arch(release.download_architecture.as_deref())
        .to_string();
    let sha256 = bind_manifest_checksums(&release, &checksums_text, &package_url)?;
    Ok((release, sha256, package_url))
}

fn route_label(route: &WinInstallRoute) -> String {
    match route {
        WinInstallRoute::MsixSideload => "msix-sideload",
        WinInstallRoute::PortableFallback => "portable-fallback",
    }
    .to_string()
}

fn validate_perform_expectation(
    expected: &WinPerformExpectation,
    previous_installed: Option<&InstalledWindowsCodex>,
    stage: &WinStageReport,
) -> Result<(), AppError> {
    let actual_current = previous_installed.map(|installed| installed.version.as_str());
    if previous_installed.map(|app| app.path.as_str()) != expected.current_path.as_deref()
        || previous_installed.map(|app| app.source.as_str()) != expected.current_source.as_deref()
    {
        return Err(AppError::StaleExpectation(
            "安装路径或安装方式已变化，请重新检查并确认".to_string(),
        ));
    }
    if actual_current != expected.current_version.as_deref() {
        return Err(AppError::StaleExpectation(format!(
            "Windows Codex changed before install (expected current {:?}, found {:?}); please re-check and confirm again.",
            expected.current_version, actual_current
        )));
    }
    if stage.latest_version != expected.latest_version {
        return Err(AppError::StaleExpectation(format!(
            "Windows update target changed from {} to {}; please re-check and confirm again.",
            expected.latest_version, stage.latest_version
        )));
    }
    if stage.package_moniker != expected.package_moniker {
        return Err(AppError::StaleExpectation(format!(
            "Windows package changed from {} to {}; please re-check and confirm again.",
            expected.package_moniker, stage.package_moniker
        )));
    }
    if stage.route != expected.route {
        return Err(AppError::StaleExpectation(format!(
            "Windows install route changed from {} to {}; please re-check and confirm again.",
            expected.route, stage.route
        )));
    }
    Ok(())
}

fn close_existing_codex_before_portable_fallback(
    settings: &AppSettings,
    previous_installed: Option<&InstalledWindowsCodex>,
) -> Result<(), AppError> {
    log::info!("Windows portable fallback close existing source=portable-fallback");
    let configured_root = PathBuf::from(&settings.install_root);
    // A Store update can replace the registered MSIX after confirmation.
    // Close only the confirmed installation, never a newly discovered package.
    if let Some(previous) = previous_installed {
        close_codex_gracefully_for_root(30, Path::new(&previous.path)).map_err(engine_err)?;
    }
    if configured_root.exists()
        && !codex_win_engine::sys::is_msix_package_path(configured_root.as_path())
        && previous_installed
            .map(|previous| Path::new(&previous.path) != configured_root.as_path())
            .unwrap_or(true)
    {
        close_codex_gracefully_for_root(30, configured_root.as_path()).map_err(engine_err)?;
    }
    Ok(())
}

fn existing_codex_was_running(
    settings: &AppSettings,
    previous_installed: Option<&InstalledWindowsCodex>,
) -> Result<bool, AppError> {
    let mut roots = Vec::new();
    if let Some(installed) = detect_installed_codex(PathBuf::from(&settings.install_root).as_path())
    {
        roots.push(PathBuf::from(installed.path));
    }
    if let Some(previous) = previous_installed {
        let root = PathBuf::from(&previous.path);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }

    for root in roots {
        if codex_win_engine::sys::codex_desktop_running_for_root(&root).map_err(engine_err)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The most recently managed app wins, even if another installation
/// remains on disk. MSIX registration is authoritative for WindowsApps.
fn detect_managed_codex(
    settings: &AppSettings,
    store: &ProvenanceStore,
) -> Option<InstalledWindowsCodex> {
    detect_managed_with(store, || {
        detect_installed_codex(Path::new(&settings.install_root))
    })
}

fn detect_managed_with(
    store: &ProvenanceStore,
    probe: impl FnOnce() -> Option<InstalledWindowsCodex>,
) -> Option<InstalledWindowsCodex> {
    // The same WindowsApps registration may have several historical records.
    // Skip PowerShell altogether when the newest portable record is usable.
    let detected = std::cell::LazyCell::new(probe);
    for record in store.managed.iter().rev() {
        let path = Path::new(&record.path);
        if codex_win_engine::sys::is_msix_package_path(path) {
            if let Some(msix) = detected.as_ref().filter(|app| app.source == "msix") {
                return Some(msix.clone());
            }
        } else if let Some(portable) = detect_portable_install(path) {
            return Some(portable);
        }
    }
    (*detected).clone()
}

pub fn plan_windows_update(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
) -> Result<WinUpdateReport, AppError> {
    plan_windows_update_with_install_mode(endpoints, settings, "msix")
}

pub fn plan_windows_update_with_install_mode(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    install_mode: &str,
) -> Result<WinUpdateReport, AppError> {
    plan_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        install_mode,
        &NetworkConfig::system(),
    )
}

pub fn plan_windows_update_with_install_mode_and_network(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    install_mode: &str,
    network: &NetworkConfig,
) -> Result<WinUpdateReport, AppError> {
    log::info!("Windows plan start install_mode={install_mode}");
    let (release, sha256, package_url) = read_windows_release(endpoints, network)?;
    let installed = detect_managed_codex(settings, &ProvenanceStore::load());
    let capabilities = probe_capabilities();
    let mut plan = plan_update(
        &release,
        &sha256,
        &package_url,
        &installed,
        &capabilities,
        portable_fallback_ready(endpoints),
    );
    let intent = InstallIntent::ordinary(
        installed.as_ref().map(|app| app.source.as_str()),
        install_mode,
    );
    plan.route = intent.route(plan.route);
    plan.portable_fallback_ready &= intent != InstallIntent::KeepMsix;

    let report = WinUpdateReport {
        manifest_url: endpoints.manifest_url.clone(),
        checksums_url: endpoints.checksums_url.clone(),
        package_url,
        release,
        installed,
        capabilities,
        plan,
    };
    let route = route_label(&report.plan.route);
    let recommendation = match report.capabilities.recommendation {
        codex_win_engine::SideloadRecommendation::MsixPreferred => "msix-preferred",
        codex_win_engine::SideloadRecommendation::PortableFallback => "portable-fallback",
    };
    log::info!("Windows plan complete route={route} capabilities={recommendation}");
    Ok(report)
}

pub fn stage_windows_update(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
) -> Result<WinStageReport, AppError> {
    stage_windows_update_with_install_mode(endpoints, settings, "msix", &no_progress)
}

pub fn stage_windows_update_with_install_mode(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    install_mode: &str,
    progress: &dyn Fn(DownloadProgress),
) -> Result<WinStageReport, AppError> {
    stage_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        install_mode,
        progress,
        &NetworkConfig::system(),
    )
}

pub fn stage_windows_update_with_install_mode_and_network(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    install_mode: &str,
    progress: &dyn Fn(DownloadProgress),
    network: &NetworkConfig,
) -> Result<WinStageReport, AppError> {
    log::info!("Windows stage start install_mode={install_mode}");
    // Own a guard so EVERY stage caller — `perform` (nested, harmless), background
    // `auto_stage`, and the standalone `win_stage_update` command — resets the
    // latch on exit. Without it, a cancelled background/standalone stage would
    // leave the latch set and make the next user perform abort at its first check.
    // (Nesting under perform's guard can't lose a reachable cancel: once the
    // download completes the UI is in the "finishing" state with cancel disabled,
    // so no cancel lands during stage's post-download verify.)
    let _abort_guard = WinAbortGuard::new();
    let report = plan_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        install_mode,
        network,
    )?;
    // The plan above did the manifest/checksums fetch (the Windows "正在准备"
    // phase). Honor a cancel here — before the up-to-date early-return and the
    // download below; once curl runs, its own cancel flag takes over.
    check_win_update_abort()?;
    let route = route_label(&report.plan.route);
    let intent = InstallIntent::ordinary(
        report.installed.as_ref().map(|app| app.source.as_str()),
        install_mode,
    );
    if !report.plan.up_to_date {
        intent.check_capabilities(&report.capabilities)?;
    }
    if report.plan.up_to_date {
        log::info!(
            "Windows stage complete route={route} verified=false portable_fallback_ready={}",
            report.plan.portable_fallback_ready
        );
        return Ok(WinStageReport {
            up_to_date: true,
            route,
            latest_version: report.plan.latest_version,
            package_moniker: report.plan.package_moniker,
            download_size: 0,
            staged_path: None,
            local_package: false,
            sha256: report.plan.sha256,
            hash_verified: false,
            authenticode: None,
            skydive_files: ButtonVerification::Unsupported,
            identity: None,
            identity_verified: false,
            install_ready: false,
            portable_fallback_ready: report.plan.portable_fallback_ready,
            intent,
            notes: vec!["Installed Windows Codex is already current.".to_string()],
        });
    }

    let stage_result = (|| -> Result<WinStageReport, AppError> {
        // Downloads into the PERSISTENT cache so a paused `.part` survives for the
        // next resume instead of dying with a per-run staging dir. (A preparing-
        // phase cancel was already checked right after the plan above; the
        // transfer itself is interruptible via the download loop's cancel flag.)
        let dest = staging::download_cache_path(
            &report.package_url,
            &format!("{}.msix", report.release.package_moniker),
        )?;
        let expected_size = report.release.content_length.unwrap_or(0);
        if expected_size > MAX_PACKAGE_BYTES {
            return Err(AppError::Engine(format!(
                "MSIX content length {expected_size} exceeds {MAX_PACKAGE_BYTES} byte limit"
            )));
        }
        let expected_sha = report.plan.sha256.clone();
        let source = host_of(&report.package_url);

        let cached_ok = dest.exists()
            && sha256_file(&dest)
                .map(|actual| actual.eq_ignore_ascii_case(&expected_sha))
                .unwrap_or(false);
        if !cached_ok {
            if dest.exists() {
                let _ = std::fs::remove_file(&dest);
            }
            download_to_with_progress_bounded_with_network(
                &report.package_url,
                &dest,
                MAX_PACKAGE_BYTES,
                &|downloaded| {
                    progress(DownloadProgress {
                        downloaded,
                        total: expected_size,
                        source: source.clone(),
                    });
                },
                network,
            )
            .map_err(engine_err)?;
        }

        // A fully-cached MSIX is hash-verified above WITHOUT firing a progress
        // event, so the UI is still in "正在准备" (cancel enabled) during that
        // hash — unlike the download path, which fires progress and flips the UI
        // to the cancel-disabled "finishing" state. Honor a cancel that landed
        // during the cache hash here, before we commit to the artifact: otherwise
        // the stage guard (nested under perform) would clear the latch on success
        // and perform's later checkpoint would never see it.
        check_win_update_abort()?;

        let actual_size = std::fs::metadata(&dest)
            .map_err(|e| AppError::Engine(format!("read staged MSIX metadata: {e}")))?
            .len();
        if expected_size > 0 && actual_size != expected_size {
            return Err(AppError::Engine(format!(
                "MSIX size mismatch: {actual_size} != {expected_size}"
            )));
        }
        if actual_size > MAX_PACKAGE_BYTES {
            return Err(AppError::Engine(format!(
                "MSIX size {actual_size} exceeds {MAX_PACKAGE_BYTES} byte limit"
            )));
        }
        progress(DownloadProgress {
            downloaded: actual_size,
            total: if expected_size > 0 {
                expected_size
            } else {
                actual_size
            },
            source,
        });

        let actual_sha = sha256_file(&dest).map_err(engine_err)?;
        if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
            return Err(AppError::Engine(format!(
                "MSIX sha256 mismatch: {actual_sha} != {expected_sha}"
            )));
        }

        let (authenticode, skydive_files) = verify_install_signature(&dest)?;
        if !authenticode.is_valid_openai() {
            let err = AppError::Engine(format!(
                "MSIX Authenticode verification failed: status={}, subject={}",
                authenticode.status, authenticode.subject
            ));
            log::error!("Windows stage failed error={err}");
            return Err(err);
        }

        let identity = read_msix_identity(&dest).map_err(engine_err)?;
        validate_codex_identity(
            &identity,
            &report.release.package_version,
            report.release.architecture.as_deref(),
        )
        .map_err(engine_err)?;
        if let Some(expected_identity) = report.release.package_identity.as_deref() {
            if identity.name != expected_identity {
                let err = AppError::Engine(format!(
                    "MSIX identity {} does not match manifest package identity {}",
                    identity.name, expected_identity
                ));
                log::error!("Windows stage failed error={err}");
                return Err(err);
            }
        }

        let mut notes = report.plan.warnings.clone();
        notes.push(format!("MSIX staged and verified for {route}."));

        Ok(WinStageReport {
            up_to_date: false,
            route,
            latest_version: report.plan.latest_version,
            package_moniker: report.plan.package_moniker,
            download_size: actual_size,
            staged_path: Some(dest.to_string_lossy().into_owned()),
            local_package: false,
            sha256: actual_sha,
            hash_verified: true,
            authenticode: Some(authenticode),
            skydive_files,
            identity: Some(identity),
            identity_verified: true,
            install_ready: true,
            portable_fallback_ready: report.plan.portable_fallback_ready,
            intent,
            notes,
        })
    })();
    match stage_result {
        Ok(report) => {
            let route = &report.route;
            let verified = report.hash_verified && report.identity_verified;
            let portable_fallback_ready = report.portable_fallback_ready;
            log::info!(
                "Windows stage complete route={route} verified={verified} portable_fallback_ready={portable_fallback_ready}"
            );
            Ok(report)
        }
        Err(err) => {
            log::error!("Windows stage failed error={err}");
            Err(err)
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoricalWinExpectation {
    pub current_path: Option<String>,
    pub current_version: Option<String>,
    pub current_source: Option<String>,
    /// Frozen at confirmation, including on a first install with no source.
    pub target_mode: String,
    #[serde(default)]
    pub keep_installer: bool,
}

fn validate_historical_windows_expectation(
    expected: &HistoricalWinExpectation,
    current: Option<&InstalledWindowsCodex>,
    install_mode: &str,
) -> Result<(), AppError> {
    let actual_path = current.map(|installed| installed.path.as_str());
    let actual_version = current.map(|installed| installed.version.as_str());
    let actual_source = current.map(|installed| installed.source.as_str());
    if !matches!(install_mode, "msix" | "portable") || expected.target_mode != install_mode {
        return Err(AppError::StaleExpectation(
            "Windows 安装方式已变化，请重新确认安装方式".to_string(),
        ));
    }
    if actual_path != expected.current_path.as_deref()
        || actual_version != expected.current_version.as_deref()
        || actual_source != expected.current_source.as_deref()
    {
        return Err(AppError::StaleExpectation(format!(
            "Windows Codex 在确认后发生变化（确认时 {:?} {:?} {:?}，现在 {:?} {:?} {:?}），请重新检查后再试",
            expected.current_path,
            expected.current_version,
            expected.current_source,
            actual_path,
            actual_version,
            actual_source
        )));
    }
    Ok(())
}

fn verify_install_signature(
    path: &Path,
) -> Result<(AuthenticodeReport, ButtonVerification), AppError> {
    check_win_update_abort()?;
    let result = ButtonFiles::verify_package(
        path,
        Some(&WIN_UPDATE_ABORT),
    );
    // The UI treats cancellation differently from a rejected signature.
    check_win_update_abort()?;
    result.map_err(engine_err)
}

/// Inspect a local MSIX without consulting GitHub. Authenticode is the trust
/// anchor; package identity, publisher, architecture and internal Electron app
/// version are read directly from the signed package.
pub fn resolve_windows_local_package(
    path: &Path,
    architecture: ReleaseArchitecture,
    during_install: bool,
) -> Result<ResolvedReleaseAsset, AppError> {
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("msix"))
    {
        return Err(AppError::Internal(
            "请选择从 GitHub Release 下载的 MSIX 文件".to_string(),
        ));
    }
    let authenticode = if during_install {
        verify_install_signature(path)?.0
    } else {
        // A picker preview does not own the install operation's cancel latch.
        verify_openai_authenticode(path).map_err(engine_err)?
    };
    if !authenticode.is_valid_openai() {
        return Err(AppError::Engine(format!(
            "本地 MSIX Authenticode 验证失败：status={}，subject={}",
            authenticode.status, authenticode.subject
        )));
    }
    let identity = read_msix_identity(path).map_err(engine_err)?;
    validate_codex_identity(&identity, &identity.version, Some(architecture.as_str()))
        .map_err(engine_err)?;
    let version = read_codex_app_version_from_msix(path)
        .ok_or_else(|| AppError::Engine("无法读取 MSIX 内 Codex 应用版本，拒绝安装".to_string()))?;
    resolved_local_asset(
        path,
        &version,
        architecture,
        ReleasePackageFormat::Msix,
        Some(identity.version),
    )
}

#[allow(clippy::too_many_arguments)]
fn stage_windows_historical_release(
    resolved: &ResolvedReleaseAsset,
    local_path: Option<PathBuf>,
    save_dir: Option<&Path>,
    intent: InstallIntent,
    progress: &dyn Fn(DownloadProgress),
    network: &NetworkConfig,
) -> Result<WinStageReport, AppError> {
    if resolved.format != ReleasePackageFormat::Msix {
        return Err(AppError::Internal(
            "Windows 历史安装仅支持 GitHub Release 的 MSIX".to_string(),
        ));
    }
    if resolved.size == 0 || resolved.size > MAX_PACKAGE_BYTES {
        return Err(AppError::Engine(format!(
            "MSIX 大小 {} 超出允许范围",
            resolved.size
        )));
    }
    check_win_update_abort()?;
    let capabilities = probe_capabilities();
    if save_dir.is_none() {
        intent.check_capabilities(&capabilities)?;
    }
    let recommended = match capabilities.recommendation {
        codex_win_engine::SideloadRecommendation::MsixPreferred => WinInstallRoute::MsixSideload,
        codex_win_engine::SideloadRecommendation::PortableFallback => {
            WinInstallRoute::PortableFallback
        }
    };
    let route = route_label(&intent.route(recommended));
    log::info!("Windows historical stage route={route} intent={intent:?}");
    let is_local = local_path.is_some();
    let package = if let Some(path) = local_path {
        let actual_size = std::fs::metadata(&path)
            .map_err(|e| AppError::Engine(format!("读取本地 MSIX 信息失败: {e}")))?
            .len();
        if actual_size != resolved.size {
            return Err(AppError::StaleExpectation(format!(
                "本地 MSIX 在确认后发生变化（大小 {} → {}），请重新选择",
                resolved.size, actual_size
            )));
        }
        verify_file_digest(&path, &resolved.digest)?;
        path
    } else {
        let dest = staging::download_cache_path(&resolved.url, &resolved.name)?;
        let cached_ok = std::fs::metadata(&dest)
            .map(|metadata| metadata.len() == resolved.size)
            .unwrap_or(false)
            && verify_file_digest(&dest, &resolved.digest).is_ok();
        let source = host_of(&resolved.url);
        if !cached_ok {
            if dest.exists() {
                let _ = std::fs::remove_file(&dest);
            }
            download_to_with_progress_bounded_with_network(
                &resolved.url,
                &dest,
                MAX_PACKAGE_BYTES,
                &|downloaded| {
                    progress(DownloadProgress {
                        downloaded,
                        total: resolved.size,
                        source: source.clone(),
                    });
                },
                network,
            )
            .map_err(engine_err)?;
        } else {
            progress(DownloadProgress {
                downloaded: resolved.size,
                total: resolved.size,
                source,
            });
        }
        let actual_size = std::fs::metadata(&dest)
            .map_err(|e| AppError::Engine(format!("读取下载 MSIX 信息失败: {e}")))?
            .len();
        if actual_size != resolved.size {
            return Err(AppError::Engine(format!(
                "MSIX 大小不匹配（{actual_size} != {}）",
                resolved.size
            )));
        }
        verify_file_digest(&dest, &resolved.digest)?;
        dest
    };
    check_win_update_abort()?;

    let (authenticode, skydive_files) = verify_install_signature(&package)?;
    if !authenticode.is_valid_openai() {
        return Err(AppError::Engine(format!(
            "MSIX Authenticode 验证失败：status={}，subject={}",
            authenticode.status, authenticode.subject
        )));
    }
    let identity = read_msix_identity(&package).map_err(engine_err)?;
    let package_version = resolved.package_version.as_deref().ok_or_else(|| {
        AppError::Engine("GitHub Release MSIX 名称缺少 package version".to_string())
    })?;
    validate_codex_identity(
        &identity,
        package_version,
        Some(resolved.architecture.as_str()),
    )
    .map_err(engine_err)?;
    validate_historical_windows_app_version(
        read_codex_app_version_from_msix(&package),
        &resolved.version,
    )?;

    // Deployment events identify the package by its signed manifest identity,
    // not by the on-disk filename (which may be `... (1).Msix` offline).
    let package_moniker = canonical_codex_package_moniker(&identity).map_err(engine_err)?;
    if let Some(dir) = save_dir {
        check_win_update_abort()?;
        save_verified_msix(&package, dir, &package_moniker, &resolved.digest)?;
        // A verified copy remains useful on a machine where deployment is
        // blocked. Enforce the same gate before any installation or shutdown.
        intent.check_capabilities(&capabilities)?;
    }
    let mut notes = capabilities.notes;
    notes.push(if is_local {
        format!(
            "Verified local OpenAI-signed MSIX {} entirely on this PC; no GitHub or Sparkle request is required for offline installation.",
            resolved.name
        )
    } else {
        format!(
            "Verified GitHub Release {} asset {}; Sparkle is not used for historical installation.",
            resolved.release_tag, resolved.name
        )
    });
    notes.push(
        "MSIX Authenticode signature and package identity were verified before installation."
            .to_string(),
    );
    Ok(WinStageReport {
        up_to_date: false,
        route,
        latest_version: resolved.version.clone(),
        package_moniker,
        download_size: resolved.size,
        staged_path: Some(package.to_string_lossy().into_owned()),
        local_package: is_local,
        sha256: resolved.digest.clone(),
        hash_verified: true,
        authenticode: Some(authenticode),
        skydive_files,
        identity: Some(identity),
        identity_verified: true,
        install_ready: true,
        portable_fallback_ready: !matches!(
            intent,
            InstallIntent::KeepMsix | InstallIntent::SwitchToMsix
        ),
        intent,
        notes,
    })
}

/// Saving inside the portable root can make an empty destination unusable,
/// or move the requested file during a later swap.
fn validate_installer_destination(dir: &Path, root: &Path) -> Result<(), AppError> {
    let failure = |err: std::io::Error| AppError::MsixSaveFailed(err.to_string());
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(failure(err)),
    };
    let dir = dir.canonicalize().map_err(failure)?;
    if dir.ancestors().any(|ancestor| {
        ancestor == root
            || ancestor
                .to_string_lossy()
                .eq_ignore_ascii_case(&root.to_string_lossy())
    }) {
        return Err(AppError::MsixSaveFailed(
            "安装包不能保存在便携版安装目录中，请另选文件夹".into(),
        ));
    }
    Ok(())
}

/// Copy the already verified download under its canonical MSIX name. A retry
/// may reuse an identical copy, but must never overwrite an existing file.
fn save_verified_msix(
    source: &Path,
    dir: &Path,
    moniker: &str,
    digest: &str,
) -> Result<(), AppError> {
    let failure = |e: std::io::Error| AppError::MsixSaveFailed(e.to_string());
    let dir = dir.canonicalize().map_err(failure)?;
    if !moniker.starts_with("OpenAI.Codex_")
        || !moniker
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || staging::staging_root()
            .canonicalize()
            .is_ok_and(|root| dir.starts_with(root))
    {
        return Err(AppError::MsixSaveFailed(
            "无效的安装包名称或保存目录".into(),
        ));
    }
    let dest = dir.join(format!("{moniker}.msix"));
    let reuse_existing = || {
        verify_file_digest(&dest, digest).map(|_| ()).map_err(|_| {
            AppError::MsixSaveFailed(format!("已存在不同的同名文件 {}", dest.display()))
        })
    };
    if dest.is_file() {
        return reuse_existing();
    }
    // A crash or cancelled copy must not publish a truncated installer under
    // the final name. Keep the temporary file on the destination volume.
    let mut input = std::fs::File::open(source).map_err(failure)?;
    let mut output = tempfile::NamedTempFile::new_in(&dir).map_err(failure)?;
    std::io::copy(&mut input, &mut output).map_err(failure)?;
    output.as_file().sync_all().map_err(failure)?;
    verify_file_digest(output.path(), digest)
        .map_err(|err| AppError::MsixSaveFailed(err.to_string()))?;
    check_win_update_abort()?;
    match output.persist_noclobber(&dest) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => reuse_existing(),
        Err(e) => Err(failure(e.error)),
    }
}

fn validate_historical_windows_app_version(
    actual: Option<String>,
    expected: &str,
) -> Result<(), AppError> {
    let actual = actual
        .ok_or_else(|| AppError::Engine("无法读取 MSIX 内 Codex 应用版本，拒绝安装".to_string()))?;
    if actual != expected {
        return Err(AppError::Engine(format!(
            "MSIX 内 Codex 应用版本 {actual} 与所选 GitHub Release {expected} 不一致"
        )));
    }
    Ok(())
}

/// Verify and install a historical/local GitHub Release MSIX. The normal
/// Windows tail is reused verbatim, including ForceUpdateFromAnyVersion,
/// dependency pre-check, health probe, portable fallback, durable rollback and
/// provenance handling.
#[allow(clippy::too_many_arguments)]
pub fn install_windows_historical_release(
    resolved: ResolvedReleaseAsset,
    local_path: Option<PathBuf>,
    save_dir: Option<&Path>,
    settings: &AppSettings,
    install_mode: &str,
    expected: HistoricalWinExpectation,
    progress: &dyn Fn(DownloadProgress),
    network: &NetworkConfig,
    phase: Option<&PhaseHook<'_>>,
    evidence: Option<&EvidenceHook<'_>>,
    policy_transition: Option<SelfUpdatePolicyTransition>,
    before_commit: Option<&BeforeWinCommitHook<'_>>,
) -> Result<WinPerformReport, AppError> {
    let set_phase = |value: OperationPhase| {
        if let Some(hook) = phase {
            hook(value);
        }
    };
    let _abort_guard = WinAbortGuard::new();
    set_phase(OperationPhase::Preparing);
    let initial_status = win_install_status(settings);
    if initial_status.status == "external" {
        return Err(AppError::StaleExpectation(
            "当前 Windows Codex 尚未由管理器托管，请先“开始管理”再更换版本".to_string(),
        ));
    }
    validate_historical_windows_expectation(
        &expected,
        initial_status.installed.as_ref(),
        install_mode,
    )?;
    check_win_update_abort()?;
    let intent = InstallIntent::historical(&expected);
    if intent == InstallIntent::SwitchToPortable {
        require_empty_switch_destination(Path::new(&configured_portable_root(settings)))
            .map_err(engine_err)?;
    }
    if let Some(dir) = save_dir {
        let root = configured_portable_root(settings);
        let portable_path = initial_status
            .installed
            .as_ref()
            .filter(|app| app.source == "portable")
            .map_or(root.as_str(), |app| app.path.as_str());
        validate_installer_destination(dir, Path::new(portable_path))?;
    }
    set_phase(OperationPhase::Downloading);
    let stage = stage_windows_historical_release(
        &resolved, local_path, save_dir, intent, progress, network,
    )?;
    set_phase(OperationPhase::Verifying);
    let current_status = win_install_status(settings);
    if current_status.status == "external" {
        return Err(AppError::StaleExpectation(
            "当前 Windows Codex 在确认后变为外部安装，请重新检查并先开始管理".to_string(),
        ));
    }
    validate_historical_windows_expectation(
        &expected,
        current_status.installed.as_ref(),
        install_mode,
    )?;
    perform_verified_windows_stage_tail(
        settings,
        stage,
        current_status.installed,
        phase,
        evidence,
        policy_transition,
        before_commit,
    )
}

pub fn auto_stage_windows_update(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    enabled: bool,
    allow_metered: bool,
) -> Result<WinAutoStageReport, AppError> {
    auto_stage_windows_update_with_install_mode(endpoints, settings, enabled, allow_metered, "msix")
}

pub fn auto_stage_windows_update_with_install_mode(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    enabled: bool,
    allow_metered: bool,
    install_mode: &str,
) -> Result<WinAutoStageReport, AppError> {
    auto_stage_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        enabled,
        allow_metered,
        install_mode,
        &NetworkConfig::system(),
    )
}

pub fn auto_stage_windows_update_with_install_mode_and_network(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    enabled: bool,
    allow_metered: bool,
    install_mode: &str,
    network: &NetworkConfig,
) -> Result<WinAutoStageReport, AppError> {
    log::info!("Windows auto-stage decision enabled={enabled} allow_metered={allow_metered}");
    if !enabled {
        return Ok(WinAutoStageReport {
            enabled,
            allow_metered,
            attempted: false,
            skipped: true,
            reason: "disabled".to_string(),
            stage: None,
            capabilities: None,
            notes: vec!["Automatic Windows pre-download is disabled.".to_string()],
        });
    }

    let report = plan_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        install_mode,
        network,
    )?;
    let capabilities = report.capabilities.clone();
    if report.plan.up_to_date {
        return Ok(WinAutoStageReport {
            enabled,
            allow_metered,
            attempted: false,
            skipped: true,
            reason: "up-to-date".to_string(),
            stage: None,
            capabilities: Some(capabilities),
            notes: vec![
                "Windows Codex is already current; no background download needed.".to_string(),
            ],
        });
    }

    if !allow_metered {
        match report.capabilities.metered_network.state {
            CapabilityState::Available => {}
            CapabilityState::Unavailable => {
                let metered_state = report.capabilities.metered_network.state.as_str();
                log::warn!(
                    "Windows auto-stage skipped metered network metered_state={metered_state}"
                );
                return Ok(WinAutoStageReport {
                    enabled,
                    allow_metered,
                    attempted: false,
                    skipped: true,
                    reason: "metered-network".to_string(),
                    stage: None,
                    capabilities: Some(capabilities),
                    notes: vec![
                        "Automatic Windows pre-download was skipped because the current network is metered."
                            .to_string(),
                    ],
                });
            }
            CapabilityState::Unknown => {
                let metered_state = report.capabilities.metered_network.state.as_str();
                log::warn!(
                    "Windows auto-stage skipped metered network metered_state={metered_state}"
                );
                return Ok(WinAutoStageReport {
                    enabled,
                    allow_metered,
                    attempted: false,
                    skipped: true,
                    reason: "metered-unknown".to_string(),
                    stage: None,
                    capabilities: Some(capabilities),
                    notes: vec![
                        "Automatic Windows pre-download was skipped because metered-network status could not be determined."
                            .to_string(),
                    ],
                });
            }
        }
    }

    let stage = stage_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        install_mode,
        &no_progress,
        network,
    )?;
    let notes = if stage.install_ready {
        vec!["Windows package is staged and ready for user-confirmed installation.".to_string()]
    } else {
        stage.notes.clone()
    };

    Ok(WinAutoStageReport {
        enabled,
        allow_metered,
        attempted: true,
        skipped: false,
        reason: "staged".to_string(),
        stage: Some(stage),
        capabilities: Some(capabilities),
        notes,
    })
}

/// Preparing-phase abort latch (mirrors the macOS one). Covers the gap before
/// the first byte — manifest/checksums fetch, planning — that the curl-level
/// cancel flag can't reach. Reset on op end via `WinAbortGuard`, not at entry.
static WIN_UPDATE_ABORT: AtomicBool = AtomicBool::new(false);

pub(crate) fn clear_win_update_abort() {
    WIN_UPDATE_ABORT.store(false, Ordering::SeqCst);
}

/// Resets the latch when the owning operation ends — on every path. Clearing on
/// DROP (not at entry) keeps the cancel race-free: a cancel landing between the
/// UI showing its button and the op reaching its first checkpoint isn't wiped, so
/// the checkpoint observes it; the next op still starts clean. The cancel command
/// now validates the owning token under the op lock, but the worker can still be
/// between entry and its first checkpoint. Owned by both
/// `perform` and `stage` (so background `auto_stage` and the standalone
/// `win_stage_update` can't leak a set latch into the next op). Nested guards are
/// reference-counted: an inner stage return cannot clear a quit/cancel owned by
/// the still-running outer perform operation.
pub(crate) struct WinAbortGuard;

static WIN_ABORT_GUARD_DEPTH: AtomicUsize = AtomicUsize::new(0);

impl WinAbortGuard {
    pub(crate) fn new() -> Self {
        WIN_ABORT_GUARD_DEPTH.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for WinAbortGuard {
    fn drop(&mut self) {
        let previous = WIN_ABORT_GUARD_DEPTH.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(previous > 0, "WinAbortGuard depth underflow");
        if previous == 1 {
            clear_win_update_abort();
        }
    }
}

/// Bail out of the Windows preparing phase on a user cancel. Surfaces the same
/// "download cancelled" marker the curl-cancel path uses so the UI treats it as
/// a cancel uniformly.
fn check_win_update_abort() -> Result<(), AppError> {
    if WIN_UPDATE_ABORT.load(Ordering::SeqCst) {
        Err(AppError::Engine("download cancelled".to_string()))
    } else {
        Ok(())
    }
}

pub fn cancel_windows_download() -> bool {
    // Latch the preparing-phase abort too, so a cancel pressed before the first
    // byte (mid manifest-fetch) is honored at the next checkpoint. Report
    // actionable unconditionally — during preparing the latch IS the cancel.
    WIN_UPDATE_ABORT.store(true, Ordering::SeqCst);
    let requested = cancel_active_download();
    log::info!("Windows cancel download requested={requested}");
    true
}

pub fn pause_windows_download() -> bool {
    // Pause is only offered once bytes flow (UI disables it during preparing),
    // so it stays a pure download-loop operation — keep the `.part`.
    let requested = pause_active_download();
    log::info!("Windows pause download requested={requested}");
    requested
}

/// Paused-state cancel: the download already stopped and its `.part` is on disk.
/// Clear partial files so "继续" can't resume, and drop the abort latch. Surfaces a
/// removal failure rather than silently reporting a cancel that left the partial
/// behind (which a later run would resume).
pub fn discard_windows_download() -> Result<(), AppError> {
    clear_win_update_abort();
    staging::discard_partial_downloads(&staging::download_cache_root())
        .map_err(|e| AppError::Engine(format!("清理下载缓存失败: {e}")))?;
    log::info!("Windows discard partial downloads");
    Ok(())
}

pub fn perform_windows_update(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    confirm: bool,
) -> Result<WinPerformReport, AppError> {
    perform_windows_update_with_install_mode(
        endpoints,
        settings,
        confirm,
        "msix",
        None,
        &no_progress,
    )
}

pub fn perform_windows_update_with_install_mode(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    confirm: bool,
    install_mode: &str,
    expected: Option<WinPerformExpectation>,
    progress: &dyn Fn(DownloadProgress),
) -> Result<WinPerformReport, AppError> {
    perform_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        confirm,
        install_mode,
        expected,
        progress,
        &NetworkConfig::system(),
    )
}

pub fn perform_windows_update_with_install_mode_and_network(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    confirm: bool,
    install_mode: &str,
    expected: Option<WinPerformExpectation>,
    progress: &dyn Fn(DownloadProgress),
    network: &NetworkConfig,
) -> Result<WinPerformReport, AppError> {
    perform_windows_update_with_install_mode_network_and_phase(
        endpoints,
        settings,
        confirm,
        install_mode,
        expected,
        progress,
        network,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn perform_windows_update_with_install_mode_network_and_phase(
    endpoints: &MirrorEndpoints,
    settings: &AppSettings,
    confirm: bool,
    install_mode: &str,
    expected: Option<WinPerformExpectation>,
    progress: &dyn Fn(DownloadProgress),
    network: &NetworkConfig,
    phase: Option<&PhaseHook<'_>>,
    evidence: Option<&EvidenceHook<'_>>,
) -> Result<WinPerformReport, AppError> {
    let set_phase = |p: OperationPhase| {
        if let Some(hook) = phase {
            hook(p);
        }
    };
    log::info!("Windows perform start install_mode={install_mode}");
    // Reset the latch when THIS perform ends (not at stage entry) so a cancel
    // racing the op's startup isn't wiped, and `auto_stage` never clears it. See
    // WinAbortGuard.
    let _abort_guard = WinAbortGuard::new();
    set_phase(OperationPhase::Preparing);
    if !confirm {
        return Err(AppError::Internal(
            "explicit confirmation is required before installing Windows Codex".to_string(),
        ));
    }

    set_phase(OperationPhase::Downloading);
    let stage = stage_windows_update_with_install_mode_and_network(
        endpoints,
        settings,
        install_mode,
        progress,
        network,
    )?;
    // Staging can take long enough for Codex to self-update, be uninstalled, or
    // move between the user's confirmation and our destructive work. Re-detect
    // after staging and use this fresh snapshot for both consent validation and
    // every close/provenance/install-root decision below.
    let store = ProvenanceStore::load();
    let current_installed = detect_managed_codex(settings, &store);
    if let Some(expected) = &expected {
        validate_perform_expectation(expected, current_installed.as_ref(), &stage)?;
    }
    perform_verified_windows_stage_tail(
        settings,
        stage,
        current_installed,
        phase,
        evidence,
        None,
        None,
    )
}

fn perform_verified_windows_stage_tail(
    settings: &AppSettings,
    stage: WinStageReport,
    current_installed: Option<InstalledWindowsCodex>,
    phase: Option<&PhaseHook<'_>>,
    evidence: Option<&EvidenceHook<'_>>,
    policy_transition: Option<SelfUpdatePolicyTransition>,
    before_commit: Option<&BeforeWinCommitHook<'_>>,
) -> Result<WinPerformReport, AppError> {
    let set_phase = |p: OperationPhase| {
        if let Some(hook) = phase {
            hook(p);
        }
    };
    if stage.up_to_date {
        return Ok(WinPerformReport {
            success: true,
            skydive_repair: None,
            skydive_expected_receipt_id: None,
            action: WinPerformAction::None,
            message: "Windows Codex is already current.".to_string(),
            installed: win_install_status(settings).installed,
            sideload: None,
            portable: None,
            msix_health: None,
            fallback_available: stage.portable_fallback_ready,
            fallback_attempted: false,
            relaunch_failed: false,
            notes: stage.notes.clone(),
            stage,
            outcome: OperationOutcome::full_success(
                "present",
                Some(if win_install_status(settings).status == "managed" {
                    "managed"
                } else {
                    "external"
                }),
            ),
        });
    }

    // A transient probe failure during staging must never turn an update
    // into a fresh install with permission to change formats automatically.
    if !stage
        .intent
        .matches_source(current_installed.as_ref().map(|app| app.source.as_str()))
    {
        return Err(AppError::StaleExpectation(
            "暂存时检测到的安装方式与当前不符，请重新检查".into(),
        ));
    }
    let previous_portable = current_installed
        .as_ref()
        .filter(|app| app.source == "portable");

    // Capture the user's app state before any update path closes or probes
    // Codex. Both MSIX and portable installs perform a real launch health check;
    // this decides whether that checked process remains open afterward.
    let was_running = existing_codex_was_running(settings, current_installed.as_ref())?;

    // Point of no return. Honor a cancel one last time BEFORE closing Codex or
    // sideloading — closes the gap after staging where a fully-cached MSIX skips
    // the download loop (so its cancel flag never arms) yet still reaches here.
    // Completion classification remains independent from this quit phase and
    // changes only when the evidence hook records a real or ambiguous mutation.
    set_phase(OperationPhase::Committing);
    // Linearized with every native/window quit path by OperationManager.
    check_win_update_abort()?;

    if stage.route == "portable-fallback" {
        if stage.intent == InstallIntent::SwitchToPortable {
            require_empty_switch_destination(Path::new(&configured_portable_root(settings)))
                .map_err(engine_err)?;
        }
        log::info!("Windows installing portable payload as planned");
        close_existing_codex_before_portable_fallback(settings, current_installed.as_ref())?;
        return install_portable_after_stage(
            settings,
            stage,
            None,
            None,
            was_running,
            current_installed,
            phase,
            evidence,
            policy_transition,
            before_commit,
        );
    }

    let staged_path = stage
        .staged_path
        .as_ref()
        .ok_or_else(|| AppError::Engine("staged MSIX path missing".to_string()))?
        .clone();

    // PRE-check the staged MSIX's declared framework dependencies BEFORE touching
    // the running install or attempting the sideload. On a stripped / China /
    // Store-disabled Windows, `Add-AppxPackage` cannot auto-acquire a missing
    // framework (VCLibs / WindowsAppRuntime / UI.Xaml / NET.Native), so the
    // sideload is doomed — it either errors or registers a package that won't
    // launch. When a required framework is positively missing we route straight
    // to the portable build instead of burning a failed attempt. The probe is
    // conservative: if the manifest can't be read or the check can't run it
    // returns `checked = false` and we proceed to the sideload as before, where
    // the post-install health check + transparent fallback remain the backstop.
    let precheck = precheck_msix_dependencies(PathBuf::from(&staged_path).as_path());
    if precheck.should_route_portable() {
        stage
            .intent
            .require_fallback_consent(precheck.reason.clone())?;
        log::warn!("Windows route changed to portable fallback from_route=msix-sideload to_route=portable-fallback");
        // We're switching to portable, but the running build must be stopped first.
        close_existing_codex_before_portable_fallback(settings, current_installed.as_ref())?;
        let mut stage = stage;
        stage.notes.push(format!(
            "Skipped MSIX sideload before attempting it: {}. Routed to the portable build, which carries its own runtime and does not need these framework packages.",
            precheck.reason
        ));
        let mut report = install_portable_after_stage(
            settings,
            stage,
            None,
            None,
            was_running,
            current_installed,
            phase,
            evidence,
            policy_transition,
            before_commit,
        )?;
        report.action = WinPerformAction::PortableFallbackMissingFramework;
        return Ok(report);
    }

    let installed_before_sideload =
        detect_installed_codex(PathBuf::from(&settings.install_root).as_path());
    // Only a confirmed portable handoff permits a second installation. A
    // package appearing during a fresh install must be confirmed separately.
    if previous_portable.is_none()
        && !same_install_snapshot(
            current_installed.as_ref(),
            installed_before_sideload.as_ref(),
        )
    {
        return Err(AppError::StaleExpectation(
            "MSIX 部署前安装状态已变化，请重新确认".into(),
        ));
    }
    let target_preexisted = installed_before_sideload
        .as_ref()
        .is_some_and(|app| msix_install_matches_target(app, &stage.package_moniker));
    let mut msix_policy_tx: Option<ActiveMsixPolicyTransition> = None;
    // A timed-out first launch may leave the exact, signed target registered.
    // Re-probe that package without deploying it again. Another registration
    // is never covered by the user's confirmation to switch from portable.
    let reuse_registered = if previous_portable.is_some() {
        let registered = codex_win_engine::registered_msix_package_full_name()
            .map_err(|e| AppError::MsixSwitchFailed(e.to_string()))?;
        reuse_switch_registration(
            registered.as_deref(),
            installed_before_sideload.as_ref(),
            &stage.package_moniker,
        )?
    } else {
        false
    };
    let mut mark_recovery_ambiguous = || {
        set_phase(OperationPhase::Committing);
        if let Some(hook) = evidence {
            hook(OperationEvidence::OutcomeAmbiguous);
        }
    };
    // Keep the user's current Codex running while conflict detection and its
    // optional UAC recovery execute. The engine calls this fallible boundary
    // only after recovery succeeds and immediately before Add-AppxPackage can
    // mutate registration. A declined UAC prompt therefore leaves Codex open.
    let mut close_codex_and_mark_install_started = || -> Result<(), EngineError> {
        let current = codex_win_engine::registered_msix_package_full_name()?;
        let expected = installed_before_sideload
            .as_ref()
            .and_then(msix_package_name);
        if !registration_matches(current.as_deref(), expected) {
            return Err(EngineError::Install("MSIX 注册已变化，已停止安装".into()));
        }
        if let Some(installed) = &installed_before_sideload {
            if installed.source == "msix" {
                close_codex_gracefully_for_root(30, PathBuf::from(&installed.path).as_path())?;
            }
        }
        // A managed portable build (possibly under a previous install root) is
        // not stopped by an MSIX sideload, so close it at the same last safe
        // boundary. `current_installed` is provenance-aware.
        if let Some(previous) = &current_installed {
            if previous.source == "portable" {
                close_codex_gracefully_for_root(30, PathBuf::from(&previous.path).as_path())?;
            }
        }
        // The exact signed PackageFullName and the requested/previous policy are
        // durable before the child that can call Add-AppxPackage starts. Startup
        // can therefore resolve a crash after deployment from registered identity.
        if let Some(transition) = policy_transition {
            msix_policy_tx = Some(
                ActiveMsixPolicyTransition::begin(
                    &stage.package_moniker,
                    transition,
                    current_installed
                        .as_ref()
                        .filter(|_| target_preexisted)
                        .map(|app| app.path.as_str()),
                )
                    .map_err(|e| EngineError::Io(e.to_string()))?,
            );
        }
        if let Some(hook) = before_commit {
            if let Err(err) = hook() {
                let rollback_warnings = msix_policy_tx
                    .take()
                    .map(ActiveMsixPolicyTransition::rollback_not_landed)
                    .unwrap_or_default();
                let suffix = if rollback_warnings.is_empty() {
                    String::new()
                } else {
                    format!("；{}", rollback_warnings.join("；"))
                };
                return Err(EngineError::Io(format!(
                    "persist historical self-update policy before MSIX deployment: {err}{suffix}"
                )));
            }
        }
        set_phase(OperationPhase::Committing);
        if let Some(hook) = evidence {
            hook(OperationEvidence::OutcomeAmbiguous);
        }
        Ok(())
    };
    let sideload = if reuse_registered {
        close_codex_and_mark_install_started().map(|()| MsixSideloadReport {
            success: true,
            message: "Verified existing MSIX registration without redeploying".into(),
            installed: installed_before_sideload.clone(),
            fallback_recommended: false,
            raw_error: None,
        })
    } else {
        install_msix_sideload_with_observer(
            Path::new(&staged_path),
            &stage.package_moniker,
            &mut mark_recovery_ambiguous,
            &mut close_codex_and_mark_install_started,
        )
    }
    .map_err(|err| {
        if previous_portable.is_some() {
            AppError::MsixSwitchFailed(err.to_string())
        } else {
            engine_err(err)
        }
    })?;

    let finish_policy = |landed: bool| {
        msix_policy_tx
            .map(|active| {
                if landed {
                    active.commit_landed()
                } else {
                    active.rollback_not_landed()
                }
            })
            .unwrap_or_default()
    };

    if sideload.success {
        // Add-AppxPackage returning success only means the cmdlet didn't throw.
        // Verify the package is actually runnable before committing to it — on a
        // stripped Windows it can register yet fail to launch. If it's unhealthy,
        // first install the portable fallback so the user is never left without
        // a runnable build, then clean up the bad MSIX best-effort.
        let reopen_with_environment = should_relaunch_with_environment(was_running, settings);
        // Verify the installation on its standard launch path. The configured
        // session relaunch runs after this gate so its failure cannot trigger fallback.
        let health = codex_win_engine::sys::verify_msix_health_with_launch_arguments(
            was_running && !reopen_with_environment,
            &settings.codex_launch_arguments,
        );
        let startup_pending =
            health.failure_kind == codex_win_engine::sys::msix_failure::MAIN_WINDOW_TIMEOUT;
        // A pending first launch can continue after an in-place install.
        // During migration the portable app still owns the single-instance
        // slot, so close the timed-out probe without removing its registration.
        if !health.healthy && (!startup_pending || previous_portable.is_some()) {
            // Preserve selected app-level runtime evidence before uninstalling
            // the failed MSIX (which can remove its redirected logs).
            crate::app::diagnostics::record_windows_runtime_failure(sideload.installed.as_ref());
            // A failed probe may have started the target. Never sweep a
            // different package that Windows registered in the meantime.
            if let Err(err) = close_exact_msix_processes(settings, &stage.package_moniker) {
                log::warn!("close MSIX after unhealthy launch error={err}");
            }
            if previous_portable.is_some() {
                let rollback = rollback_failed_msix_switch(
                    !reuse_registered,
                    &health,
                    &stage.package_moniker,
                    codex_win_engine::sys::remove_exact_msix_package,
                );
                let mut details = vec![health.reason];
                // An existing registration predates this attempt. It is not
                // evidence that our requested policy should survive failure.
                details.extend(finish_policy(!reuse_registered && rollback.is_err()));
                if let Err(reason) = rollback {
                    details.push(format!("MSIX 可能仍在 Windows 中注册：{reason}"));
                }
                return Err(AppError::MsixSwitchFailed(details.join(" ")));
            }
            let msix_policy_warnings = finish_policy(true);
            if stage.intent == InstallIntent::KeepMsix {
                // The deployment already replaced the previous package. Keep
                // managing the exact new registration, but surface the failed
                // activation instead of reporting a successful update.
                let registered =
                    codex_win_engine::registered_msix_package_full_name().map_err(|err| {
                        AppError::MsixUpdateFailed(format!("{} ({err})", health.reason))
                    })?;
                let mut details = vec![health.reason];
                details.extend(msix_policy_warnings);
                details.extend(record_landed_msix_update(
                    settings,
                    current_installed.as_ref(),
                    registered.as_deref(),
                    &stage.package_moniker,
                ));
                return Err(AppError::MsixUpdateFailed(details.join(" ")));
            }
            log::warn!("Windows route changed to portable fallback after unhealthy MSIX");
            let mut report = install_portable_after_stage(
                settings,
                stage,
                Some(sideload),
                Some(health),
                was_running,
                current_installed,
                phase,
                evidence,
                None,
                None,
            )?;
            report.notes.extend(msix_policy_warnings.iter().cloned());
            for warning in msix_policy_warnings {
                report.outcome.push_warning(warning);
            }
            return Ok(report);
        }

        // A managed portable build deliberately wins win_install_status().
        // Never use it as evidence of a successful MSIX deployment.
        let installed = sideload.installed.clone().or_else(|| {
            detect_installed_codex(Path::new(&settings.install_root))
                .filter(|app| app.source == "msix")
        });
        if let Some(previous) = previous_portable {
            let registered = match codex_win_engine::registered_msix_package_full_name() {
                Ok(name) => name,
                Err(err) => {
                    if reuse_registered {
                        for warning in finish_policy(false) {
                            log::warn!("{warning}");
                        }
                    }
                    return Err(AppError::MsixSwitchFailed(err.to_string()));
                }
            };
            let target_landed = registered
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&stage.package_moniker));
            if let Err(err) = verify_msix_switch_target(
                &health,
                installed.as_ref(),
                registered.as_deref(),
                &stage.package_moniker,
            ) {
                for warning in finish_policy(!reuse_registered && target_landed) {
                    log::warn!("{warning}");
                }
                return Err(err);
            }
            if !ProvenanceStore::load()
                .is_managed_build(&previous.path, version_key(&previous.version))
            {
                for warning in finish_policy(!reuse_registered) {
                    log::warn!("{warning}");
                }
                return Err(AppError::MsixSwitchFailed("便携版托管记录已变化".into()));
            }
        }
        let mut notes = stage.notes.clone();
        let mut outcome = match &installed {
            Some(installed) => {
                let outcome = record_managed_install(
                    current_installed.as_ref(),
                    installed,
                    "manager-installed-msix",
                    None,
                );
                notes.extend(outcome.warnings.iter().cloned());
                outcome
            }
            None => {
                // Sideload claimed success but we cannot see an install — do not
                // pretend managed/ok provenance.
                let mut outcome = OperationOutcome {
                    primary_ok: true,
                    app_state: "unknown".to_string(),
                    install_class: None,
                    path: None,
                    provenance: StepOutcome::failed("安装完成但未检测到可记录的安装，托管状态未知"),
                    cleanup: StepOutcome::not_applicable(),
                    warnings: vec![
                        "MSIX sideload reported success but no install was detected afterward."
                            .to_string(),
                    ],
                    recovery_actions: vec![recovery::RECORD_PROVENANCE.to_string()],
                };
                notes.extend(outcome.warnings.iter().cloned());
                outcome.push_warning(
                    "请重新检查状态；若 Codex 已可用，用「开始管理」写入托管记录，勿盲目重装"
                        .to_string(),
                );
                outcome
            }
        };
        let msix_policy_warnings =
            finish_policy(!reuse_registered || !outcome.provenance.is_failed());
        if let Some(previous) = previous_portable {
            if outcome.provenance.is_failed() {
                outcome.warnings.extend(msix_policy_warnings);
                return Err(AppError::MsixSwitchFailed(outcome.warnings.join(" ")));
            }
            match cleanup_switched_portable(previous) {
                Ok(report) => {
                    outcome.cleanup = StepOutcome::ok();
                    notes.extend(report.notes);
                }
                Err(detail) => {
                    let warning = format!(
                        "MSIX 已安装，旧便携版未完全清理（{}）：{detail}",
                        previous.path
                    );
                    outcome.cleanup = StepOutcome::failed(warning.clone());
                    outcome.push_warning(warning.clone());
                    notes.push(warning);
                }
            }
        }
        for warning in &msix_policy_warnings {
            outcome.push_warning(warning.clone());
        }
        notes.extend(msix_policy_warnings);
        if startup_pending {
            let warning = if reopen_with_environment {
                "MSIX 已安装，主窗口仍未就绪。已保留进程，请稍后从管理器重启 Codex 以应用环境变量。"
            } else {
                "MSIX 已安装，主窗口仍未就绪。已保留进程，请稍后检查启动状态。"
            };
            notes.push(warning.to_string());
            outcome.push_warning(warning.to_string());
        }
        let relaunch_failed = !startup_pending
            && reopen_with_environment
            && !relaunch_configured_codex(settings, installed.as_ref(), &mut outcome);
        if settings.has_codex_launch_options() || previous_portable.is_some() {
            if let Err(error) = sync_launch_shortcut(settings) {
                let warning = format!("Codex 已安装，但启动参数快捷方式未能更新：{error}");
                notes.push(warning.clone());
                outcome.push_warning(warning);
            }
        }

        let report = WinPerformReport {
            success: true,
            skydive_repair: None,
            skydive_expected_receipt_id: None,
            action: WinPerformAction::MsixSideload,
            message: if outcome.provenance.is_failed() {
                format!(
                    "{}（已安装，但托管记录未写入 — 请「开始管理」重试，勿重复安装）",
                    sideload.message
                )
            } else if outcome.cleanup.is_failed() {
                "MSIX 已安装，旧便携版未完全清理".into()
            } else {
                sideload.message.clone()
            },
            installed,
            sideload: Some(sideload),
            portable: None,
            msix_health: Some(health),
            fallback_available: stage.portable_fallback_ready,
            fallback_attempted: false,
            relaunch_failed,
            notes,
            stage,
            outcome,
        };
        let action = report.action.as_str();
        let installed_version = report
            .installed
            .as_ref()
            .map(|installed| installed.version.as_str())
            .unwrap_or("none");
        log::info!("Windows perform success action={action} installed_version={installed_version}");
        return Ok(report);
    }

    // A structured failure can still follow a partially successful deployment.
    // Re-query exact PackageFullName before deciding whether the durable policy
    // intent commits or rolls back. If the probe itself is unavailable, retain
    // the safer requested policy: the package outcome is genuinely ambiguous.
    let registration = match codex_win_engine::registered_msix_package_full_name() {
        Ok(name) => Some(name),
        Err(err) => {
            log::warn!(
                    "could not resolve MSIX policy transaction after deployment error={err}; keeping requested policy"
                );
            None
        }
    };
    let msix_policy_warnings = finish_policy(
        !target_preexisted
            && registration.as_ref().is_none_or(|name| {
                registration_matches(name.as_deref(), Some(&stage.package_moniker))
            }),
    );
    if stage.intent == InstallIntent::KeepMsix && !target_preexisted {
        for warning in record_landed_msix_update(
            settings,
            current_installed.as_ref(),
            registration.as_ref().and_then(|name| name.as_deref()),
            &stage.package_moniker,
        ) {
            log::warn!("{warning}");
        }
    }

    // A packaged service needs an administrator. Reinstalling the same bytes
    // as Portable would hide the actionable error and lose package identity.
    if sideload.requires_admin() {
        if matches!(registration, Some(None)) && current_installed.is_none() {
            if let Some(hook) = evidence {
                hook(OperationEvidence::MsixAdminDenied);
            }
        }
        return Err(AppError::MsixAdminRequired(sideload.message));
    }
    stage
        .intent
        .require_fallback_consent(sideload.message.clone())?;

    let mut report = install_portable_after_stage(
        settings,
        stage,
        Some(sideload),
        None,
        was_running,
        current_installed,
        phase,
        evidence,
        policy_transition,
        before_commit,
    )?;
    report.notes.extend(msix_policy_warnings.iter().cloned());
    for warning in msix_policy_warnings {
        report.outcome.push_warning(warning);
    }
    Ok(report)
}

fn rollback_failed_msix_switch(
    started_unregistered: bool,
    health: &MsixHealthReport,
    target: &str,
    remove: impl FnOnce(&str) -> Result<MsixRemoveReport, EngineError>,
) -> Result<(), String> {
    use codex_win_engine::msix_failure;
    if !started_unregistered {
        return Err("切换前已有 MSIX，已跳过移除".into());
    }
    if !health.verified
        || health.healthy
        || matches!(
            health.failure_kind.as_str(),
            msix_failure::TIMEOUT | msix_failure::MAIN_WINDOW_TIMEOUT | msix_failure::PROBE_FAILED
        )
    {
        return Err("启动结果尚未确认，已跳过移除".into());
    }
    let result = remove(target).map_err(|err| err.to_string())?;
    if !result.success {
        return Err(result.message);
    }
    Ok(())
}

fn registration_matches(current: Option<&str>, expected: Option<&str>) -> bool {
    match (current, expected) {
        (None, None) => true,
        (Some(name), Some(target)) => name.eq_ignore_ascii_case(target),
        _ => false,
    }
}

fn record_landed_msix_update(
    settings: &AppSettings,
    previous: Option<&InstalledWindowsCodex>,
    registered: Option<&str>,
    target: &str,
) -> Vec<String> {
    if !registration_matches(registered, Some(target)) {
        return Vec::new();
    }
    let Some(installed) = detect_installed_codex(Path::new(&settings.install_root))
        .filter(|app| msix_install_matches_target(app, target))
    else {
        return Vec::new();
    };
    record_managed_install(previous, &installed, "manager-installed-msix", None).warnings
}

fn close_exact_msix_processes(settings: &AppSettings, target: &str) -> Result<(), EngineError> {
    if let Some(app) = detect_installed_codex(Path::new(&settings.install_root))
        .filter(|app| msix_install_matches_target(app, target))
    {
        close_codex_gracefully_for_root(20, Path::new(&app.path))?;
    }
    Ok(())
}

fn same_install_snapshot(
    confirmed: Option<&InstalledWindowsCodex>,
    current: Option<&InstalledWindowsCodex>,
) -> bool {
    match (confirmed, current) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.source == b.source
                && a.version == b.version
                && codex_win_engine::same_windows_path(Path::new(&a.path), Path::new(&b.path))
        }
        _ => false,
    }
}

fn msix_package_name(app: &InstalledWindowsCodex) -> Option<&str> {
    if app.source != "msix" {
        return None;
    }
    app.path
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
}

fn msix_install_matches_target(app: &InstalledWindowsCodex, target: &str) -> bool {
    msix_package_name(app).is_some_and(|name| name.eq_ignore_ascii_case(target))
}

fn reuse_switch_registration(
    registered: Option<&str>,
    installed: Option<&InstalledWindowsCodex>,
    target: &str,
) -> Result<bool, AppError> {
    let msix = installed.filter(|app| app.source == "msix");
    if registered.is_none() && msix.is_none() {
        return Ok(false);
    }
    if registration_matches(registered, Some(target))
        && msix.is_some_and(|app| msix_install_matches_target(app, target))
    {
        return Ok(true);
    }
    Err(AppError::MsixSwitchFailed(format!(
        "MSIX 注册与所选安装包不一致，已停止切换以免覆盖。请核对 Windows 已安装的应用。Expected {target}, found {registered:?}"
    )))
}

fn verify_msix_switch_target(
    health: &MsixHealthReport,
    installed: Option<&InstalledWindowsCodex>,
    registered: Option<&str>,
    target: &str,
) -> Result<(), AppError> {
    if !health.verified || !health.healthy || !health.activation_ok {
        return Err(AppError::MsixSwitchFailed(format!(
            "MSIX startup not confirmed ({}): {}",
            health.failure_kind, health.reason
        )));
    }
    if !reuse_switch_registration(registered, installed, target)? {
        return Err(AppError::MsixSwitchFailed(format!(
            "未找到已注册的目标包 {target}"
        )));
    }
    Ok(())
}

/// Run only after the MSIX has started and its new managed record is durable.
/// Check the old path again, then use the same file allowlist as a keep-data
/// uninstall. Never remove the directory wholesale.
fn cleanup_switched_portable(
    previous: &InstalledWindowsCodex,
) -> Result<PortableUninstallReport, String> {
    let root = Path::new(&previous.path);
    if previous.source != "portable"
        || detect_portable_install(root).is_none_or(|app| app.version != previous.version)
    {
        return Err("便携版路径或版本已变化，已跳过清理".into());
    }
    let report = codex_win_engine::portable::cleanup_portable_after_switch(root)
        .map_err(|e| e.to_string())?;
    if !report.success || report.partial {
        return Err(report.notes.join(" "));
    }
    Ok(report)
}

fn configured_portable_root(settings: &AppSettings) -> String {
    if codex_win_engine::sys::is_msix_package_path(Path::new(&settings.install_root)) {
        super::settings_store::default_install_root()
    } else {
        settings.install_root.clone()
    }
}

fn require_empty_switch_destination(root: &Path) -> Result<(), EngineError> {
    let mut entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(EngineError::Io(err.to_string())),
    };
    if entries.next().is_some() {
        return Err(EngineError::Install(format!(
            "目标目录非空，请在设置中选择其他位置：{}",
            root.display()
        )));
    }
    Ok(())
}

// A temporarily unreadable app.asar makes detection report the package
// version. Never seal that fallback as the app build or use it to decide
// that the verified download can be removed.
fn confirmed_portable_version(
    detected: &str,
    package: Option<&str>,
    expected: &str,
    read_payload: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if detected != "0.0.0.0" && Some(detected) != package {
        return Some(detected.to_owned());
    }
    read_payload().filter(|actual| actual == expected && actual != "0.0.0.0")
}

#[allow(clippy::too_many_arguments)]
fn install_portable_after_stage(
    settings: &AppSettings,
    stage: WinStageReport,
    sideload: Option<MsixSideloadReport>,
    health: Option<MsixHealthReport>,
    relaunch: bool,
    previous_installed: Option<InstalledWindowsCodex>,
    phase: Option<&PhaseHook<'_>>,
    evidence: Option<&EvidenceHook<'_>>,
    policy_transition: Option<SelfUpdatePolicyTransition>,
    before_commit: Option<&BeforeWinCommitHook<'_>>,
) -> Result<WinPerformReport, AppError> {
    let cleanup_registered_msix = portable_fallback_needs_msix_cleanup(
        previous_installed
            .as_ref()
            .map(|installed| installed.source.as_str()),
        sideload.is_some(),
    );
    let staged_path = stage
        .staged_path
        .as_ref()
        .ok_or_else(|| AppError::Engine("staged MSIX path missing".to_string()))?;
    let install_root = previous_installed
        .as_ref()
        .filter(|app| {
            app.source == "portable"
                && !codex_win_engine::sys::is_msix_package_path(Path::new(&app.path))
        })
        .map(|app| app.path.clone())
        .unwrap_or_else(|| configured_portable_root(settings));
    let install_root_path = PathBuf::from(&install_root);
    let msix_path = PathBuf::from(staged_path);
    let superseded_package = previous_installed
        .as_ref()
        .and_then(msix_package_name)
        .unwrap_or(&stage.package_moniker);
    // Persist the transaction log before the first possible rename using the
    // real paths chosen by the engine. Once that journal is durable, publish
    // `Committing` before the first rename so the app cannot exit in the narrow
    // gap between the boundary callback and the filesystem call. Completion
    // remains pre-write until a later boundary proves a rename succeeded.
    let mut tx: Option<ActiveInstallTx> = None;
    let mut observer = |boundary: PortableBoundary| -> Result<(), codex_win_engine::EngineError> {
        if matches!(&boundary, PortableBoundary::BeforeRollback { .. }) {
            if let Some(active) = tx.as_mut() {
                active
                    .mark_rollback_started()
                    .map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
            }
            return Ok(());
        }
        if matches!(&boundary, PortableBoundary::RollbackCompleted { .. }) {
            // Disk rollback is already complete. Persist and clear the durable
            // journal first; only then publish evidence that permits a retry.
            if let Some(active) = tx.take() {
                active
                    .mark_rolled_back()
                    .map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
            }
            if let Some(hook) = evidence {
                hook(OperationEvidence::MutationRolledBack);
            }
            return Ok(());
        }
        if portable_boundary_mutated_install_root(&boundary) {
            if let Some(hook) = evidence {
                hook(OperationEvidence::MutationStarted);
            }
        }
        match boundary {
            PortableBoundary::BeforeMoveOld {
                install_root,
                payload,
                backup,
                had_previous,
            } => {
                if stage.intent == InstallIntent::SwitchToPortable && had_previous {
                    require_empty_switch_destination(&install_root)?;
                }
                let mut started = ActiveInstallTx::begin(
                    InstallTxKind::WindowsPortable,
                    &install_root,
                    &payload,
                    &backup,
                    had_previous,
                    None,
                )
                .map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
                if let Some(transition) = policy_transition {
                    started
                        .set_self_update_policy_transition(transition)
                        .map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
                }
                tx = Some(started);
                if let Some(hook) = phase {
                    hook(OperationPhase::Committing);
                }
                // The journal now durably owns both the filesystem swap and the
                // policy transition. A crash before the first rename restores
                // the old policy; a landed payload finalizes the requested one.
                if let Some(hook) = before_commit {
                    hook().map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
                }
                Ok(())
            }
            PortableBoundary::AfterMoveOld { .. } => {
                if let Some(active) = tx.as_mut() {
                    active
                        .mark_old_moved()
                        .map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
                }
                Ok(())
            }
            PortableBoundary::BeforeMoveNew { .. } => Ok(()),
            PortableBoundary::AfterMoveNew { .. } => {
                if let Some(active) = tx.as_mut() {
                    active
                        .mark_new_installed()
                        .map_err(|e| codex_win_engine::EngineError::Io(e.to_string()))?;
                }
                Ok(())
            }
            PortableBoundary::BeforeRollback { .. }
            | PortableBoundary::RollbackCompleted { .. } => unreachable!("handled above"),
        }
    };
    #[cfg(target_os = "windows")]
    let reopen_for_controls = relaunch
        && settings.portable_skydive_controls
        && crate::app::paths::uses_production_data_dir()
        // A retryable source is not enough to close a healthy process.
        && stage.skydive_files.files().is_some()
        && stage.identity.as_ref().is_some_and(|identity| {
            codex_win_engine::skydive::controls::Session::supports_update(
                &install_root_path,
                &identity.processor_architecture,
                &settings.codex_launch_arguments,
            )
        });
    #[cfg(not(target_os = "windows"))]
    let reopen_for_controls = false;
    let reopen_with_environment = should_relaunch_with_environment(relaunch, settings) || reopen_for_controls;
    let mut portable = codex_win_engine::portable::install_portable_from_msix_with_launch_arguments(
        msix_path.as_path(),
        install_root_path.as_path(),
        true,
        relaunch && !reopen_with_environment,
        &settings.codex_launch_arguments,
        &mut observer,
    )
    .map_err(|err| {
        log::error!(
            "Windows portable install failed install_root={} error={err}",
            install_root_path.display()
        );
        engine_err(err)
    })?;
    let tx_finalize_warnings = tx.take().map(ActiveInstallTx::succeed).unwrap_or_default();
    if let Some(hook) = phase {
        hook(OperationPhase::Finishing);
    }

    // Detect the PORTABLE install we just wrote — not detect_installed_codex,
    // which prefers MSIX and would return a still-present older MSIX package
    // (e.g. when sideload was blocked by policy), recording the wrong target so
    // the user keeps seeing the same update and the portable build goes unmanaged.
    let installed = detect_portable_install(&install_root_path).and_then(|mut app| {
        if !matches!(stage.skydive_files, ButtonVerification::Unsupported) {
            app.version = confirmed_portable_version(
                &app.version,
                stage
                    .identity
                    .as_ref()
                    .map(|identity| identity.version.as_str()),
                &stage.latest_version,
                || read_codex_app_version_from_msix(&msix_path),
            )?;
        }
        Some(app)
    });
    let mut outcome = match &installed {
        Some(installed) => record_managed_install(
            previous_installed.as_ref(),
            installed,
            "manager-installed-portable",
            stage.skydive_files.files().cloned(),
        ),
        None => OperationOutcome {
            primary_ok: portable.success,
            app_state: if portable.success {
                "unknown".to_string()
            } else {
                "absent".to_string()
            },
            install_class: None,
            path: Some(install_root.clone()),
            provenance: StepOutcome::failed("便携安装完成但未检测到可记录的安装，托管状态未知"),
            cleanup: StepOutcome::not_applicable(),
            warnings: vec![
                "Portable install finished but no install was detected for provenance.".to_string(),
            ],
            recovery_actions: vec![recovery::RECORD_PROVENANCE.to_string()],
        },
    };
    for warning in &tx_finalize_warnings {
        outcome.push_warning(warning.clone());
    }

    let mut notes = stage.notes.clone();
    let msix_unhealthy = health.as_ref().is_some_and(|h| !h.healthy);
    if let Some(health) = &health {
        if !health.healthy {
            notes.push(format!(
                "MSIX installed but failed its post-install health check ({}); switched to the portable build.",
                health.reason
            ));
        }
    } else if let Some(sideload) = &sideload {
        notes.push(format!(
            "MSIX sideload failed without elevation or policy changes: {}",
            sideload.message
        ));
    }
    notes.extend(portable.notes.clone());

    // A portable fallback is not a complete downgrade while Windows still has
    // the superseded MSIX registered: Start Menu activation would continue to
    // launch that package, and uninstalling the portable tree would reveal it
    // again. Wait until the portable payload has passed its real launch health
    // check above, then remove any previous/attempted MSIX registration. Failure
    // is ancillary (the requested portable build is runnable) but must be shown
    // as a partial outcome instead of silently claiming a clean success.
    if cleanup_registered_msix && outcome.provenance.is_failed() {
        let detail = "便携版托管记录未写入，已保留原 MSIX";
        outcome.cleanup = StepOutcome::failed(detail);
        outcome.push_warning(detail);
    } else if cleanup_registered_msix {
        if let Err(err) = close_exact_msix_processes(settings, superseded_package) {
            notes.push(format!(
                "Portable fallback succeeded, but closing the superseded MSIX before cleanup reported: {err}"
            ));
        }
        match codex_win_engine::sys::remove_exact_msix_package(superseded_package) {
            Ok(remove) if remove.success => {
                outcome.cleanup = StepOutcome::ok_detail(
                    "superseded MSIX package removed after portable health check",
                );
                notes.push(
                    "Superseded MSIX package was removed after portable fallback passed its health check."
                        .to_string(),
                );
                notes.extend(remove.notes);
            }
            Ok(remove) => {
                let detail = format!(
                    "便携版已可运行，但移除仍注册的 MSIX 失败：{}",
                    remove.message
                );
                outcome.cleanup = StepOutcome::failed(detail.clone());
                outcome.push_warning(format!(
                    "{detail}；开始菜单仍可能启动旧 MSIX，请在 Windows 应用设置中移除 Codex MSIX"
                ));
                notes.extend(remove.notes);
            }
            Err(err) => {
                let detail = format!("便携版已可运行，但无法执行 MSIX 清理：{err}");
                outcome.cleanup = StepOutcome::failed(detail.clone());
                outcome.push_warning(format!(
                    "{detail}；开始菜单仍可能启动旧 MSIX，请在 Windows 应用设置中移除 Codex MSIX"
                ));
            }
        }
    }
    let relaunch_failed = if reopen_with_environment {
        portable.relaunched = relaunch_configured_codex(settings, installed.as_ref(), &mut outcome);
        !portable.relaunched
    } else {
        false
    };
    // Even default launches may need to retire a link to a removed
    // installation. Ownership checks need the newly recorded provenance.
    if let Err(error) = sync_launch_shortcut(settings) {
        outcome.push_warning(format!("Codex 已安装，但启动快捷方式未能更新。{error}"));
    }
    // A failed DPAPI write must not turn an installed app into a failed
    // installation or discard the only verified source for a later retry.
    // The shortcut refresh above may already have repaired a transient error.
    #[cfg(target_os = "windows")]
    let skydive_repair_pending = match &stage.skydive_files {
        ButtonVerification::Unsupported => false,
        // A failed inventory probe cannot prove that the package is too old.
        // Only a confirmed Unsupported result can retire an unverified source.
        ButtonVerification::Retry | ButtonVerification::NeedsLocalCopy => !installed
            .as_ref()
            .is_some_and(super::skydive_controls::has_matching_files),
        ButtonVerification::Verified(files) => !installed
            .as_ref()
            .is_some_and(|app| super::skydive_controls::has_install_receipt(app, files)),
    };
    #[cfg(not(target_os = "windows"))]
    let skydive_repair_pending = false;
    #[cfg(windows)]
    let move_install = skydive_repair_pending
        && codex_win_engine::skydive::unsupported_location(&install_root_path);
    #[cfg(not(windows))]
    let move_install = false;
    let skydive_repair = skydive_repair_pending.then_some(match &stage.skydive_files {
        _ if move_install => SkydiveRepair::MoveInstall,
        ButtonVerification::NeedsLocalCopy => SkydiveRepair::CopyLocal,
        _ if stage.local_package => SkydiveRepair::Reselect,
        _ => SkydiveRepair::Retry,
    });
    if matches!(skydive_repair, Some(SkydiveRepair::Retry)) && !stage.local_package {
        if let Err(error) = staging::retain_for_repair(&msix_path) {
            log::warn!("could not extend Skydive package cache lifetime: {error}");
        }
    }
    if move_install {
        outcome.push_warning("便携版已安装，但当前安装位置不支持 Skydive。");
    } else if skydive_repair_pending {
        outcome.push_warning("便携版已安装，但 Skydive 图标的校验记录暂时不可用。");
    }
    notes.extend(outcome.warnings.iter().cloned());

    let fallback_attempted = stage.intent == InstallIntent::PreferMsix;
    let action = if msix_unhealthy {
        WinPerformAction::PortableFallbackAfterMsixUnhealthy
    } else if sideload.is_some() {
        WinPerformAction::PortableFallbackAfterMsixFailure
    } else {
        WinPerformAction::PortableFallback
    };

    let message = portable_install_result_message(&portable.message, &outcome);
    let report = WinPerformReport {
        success: true,
        skydive_repair,
        skydive_expected_receipt_id: skydive_repair
            .and_then(|_| stage.skydive_files.files())
            .and_then(skydive_receipt_id),
        action,
        message,
        installed,
        sideload,
        portable: Some(portable),
        msix_health: health,
        fallback_available: true,
        fallback_attempted,
        relaunch_failed,
        notes,
        stage,
        outcome,
    };
    let action = report.action.as_str();
    let installed_version = report
        .installed
        .as_ref()
        .map(|installed| installed.version.as_str())
        .unwrap_or("none");
    log::info!("Windows perform success action={action} installed_version={installed_version}");
    Ok(report)
}

fn should_relaunch_with_environment(was_running: bool, settings: &AppSettings) -> bool {
    was_running && !settings.codex_launch_environment.trim().is_empty()
}

fn relaunch_configured_codex(
    settings: &AppSettings,
    installed: Option<&InstalledWindowsCodex>,
    outcome: &mut OperationOutcome,
) -> bool {
    let result = installed
        .ok_or_else(|| AppError::Engine("安装成功后找不到可重新打开的 Codex".into()))
        .and_then(|installed| launch_installed_codex(installed, settings, None));
    if let Err(error) = result {
        log::warn!("opening the updated Codex with its launch environment failed: {error}");
        outcome.push_warning("Codex 已安装，未能带启动环境变量重新打开");
        return false;
    }
    true
}

fn portable_install_result_message(base: &str, outcome: &OperationOutcome) -> String {
    if outcome.provenance.is_failed() {
        return format!("{base}（已安装，但托管记录未写入 — 请「开始管理」重试，勿重复安装）");
    }
    if outcome.cleanup.is_failed() {
        return format!(
            "{base}（便携版已安装，但旧 MSIX 未能移除；开始菜单仍可能启动旧版本，请在 Windows“已安装的应用”中移除 Codex MSIX）"
        );
    }
    base.to_string()
}

fn portable_fallback_needs_msix_cleanup(
    previous_source: Option<&str>,
    sideload_attempted: bool,
) -> bool {
    previous_source == Some("msix") || sideload_attempted
}

/// Whether a completed portable-engine boundary proves the install root was
/// mutated. An upgrade crosses this boundary after moving the old tree; a fresh
/// install has no old tree, so it crosses only after moving the new payload in.
fn portable_boundary_mutated_install_root(boundary: &PortableBoundary) -> bool {
    matches!(
        boundary,
        PortableBoundary::AfterMoveOld {
            had_previous: true,
            ..
        } | PortableBoundary::AfterMoveNew {
            had_previous: false,
            ..
        }
    )
}

pub fn win_install_status(settings: &AppSettings) -> WinInstallStatus {
    let (store, _health) = ProvenanceStore::load_with_health();
    let installed = detect_managed_codex(settings, &store);
    let status = match &installed {
        None => "none",
        // Build-aware (matching the macOS path): a self-updated or path-reused
        // install no longer matches its record and reads as "external" so the
        // user is prompted to re-adopt rather than silently treated as managed.
        Some(codex) if store.is_managed_build(&codex.path, version_key(&codex.version)) => {
            "managed"
        }
        Some(_) => "external",
    }
    .to_string();
    let portable_skydive = status == "managed"
        && crate::app::paths::uses_production_data_dir()
        && installed.as_ref().is_some_and(|app| {
            app.source == "portable" && codex_win_engine::skydive::available(Path::new(&app.path))
        });
    // Read only the saved and pending receipts. Rendering Home must never
    // trigger a download scan or call PowerShell, even after a launch retry.
    #[cfg(windows)]
    let skydive_receipt_id = if portable_skydive
        && _health.status == super::config_health::ConfigStatus::Ok
        && _health.detail.is_none()
    {
        installed
            .as_ref()
            .and_then(|app| super::skydive_controls::saved_files(&store, app))
            .as_ref()
            .and_then(skydive_receipt_id)
    } else {
        None
    };
    #[cfg(not(windows))]
    let skydive_receipt_id = None;
    WinInstallStatus {
        portable_skydive,
        skydive_receipt_id,
        installed,
        status,
        missing_recovery_path: None,
        msix_registered: None,
    }
}

pub fn win_adopt(settings: &AppSettings) -> Result<WinInstallStatus, AppError> {
    let mut store = ProvenanceStore::load();
    let installed = record_windows_adoption(settings, &mut store)?;
    save_install_record(&store, &installed)?;
    let status = win_install_status(settings);
    sync_launched_shortcuts(settings, &status);
    Ok(status)
}

fn button_receipt(
    installed: &InstalledWindowsCodex,
    files: Option<&ButtonFiles>,
) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let files = files?;
        if codex_win_engine::skydive::unsupported_location(Path::new(&installed.path)) {
            return None;
        }
        super::skydive_controls::seal(installed, files)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (installed, files);
        None
    }
}

fn recover_button_files(installed: &InstalledWindowsCodex) -> Option<ButtonFiles> {
    #[cfg(target_os = "windows")]
    return super::skydive_controls::files_for_adoption(installed);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = installed;
        None
    }
}

fn check_adoption_version(
    store: &ProvenanceStore,
    installed: &InstalledWindowsCodex,
) -> Result<(), AppError> {
    if installed.source != "portable" {
        return Ok(());
    }
    let root = Path::new(&installed.path);
    // A manifest-only legacy installation may have no app.asar. But when
    // adopting or replacing a Skydive record, require the real app build.
    let protected = store.managed.iter().any(|entry| {
        entry.skydive_receipt.is_some()
            && codex_win_engine::same_windows_path(Path::new(&entry.path), root)
    });
    if (protected || codex_win_engine::skydive::available(root))
        && codex_win_engine::read_codex_app_version_from_install_root(root).as_deref()
            != Some(installed.version.as_str())
    {
        return Err(AppError::StaleExpectation(
            "暂时无法确认便携版的应用版本，已保留原托管记录。请稍后重新检查。".into(),
        ));
    }
    Ok(())
}

fn adopt_windows_target(
    store: &mut ProvenanceStore,
    installed: &InstalledWindowsCodex,
    source: &str,
) -> Result<(), AppError> {
    let build = version_key(&installed.version);
    #[cfg(windows)]
    if installed.source == "portable"
        && codex_win_engine::skydive::unsupported_location(Path::new(&installed.path))
    {
        // A network drive or junction cannot be verified here. Ordinary
        // adoption still works and must not erase an existing local receipt.
        use codex_win_engine::normalize_windows_path_text;
        let path = normalize_windows_path_text(&installed.path);
        let retained = store
            .managed
            .iter()
            .rev()
            .filter(|entry| {
                entry.build == build && normalize_windows_path_text(&entry.path) == path
            })
            .find_map(|entry| entry.skydive_receipt.clone());
        store.managed.retain(|entry| {
            entry.build != build || normalize_windows_path_text(&entry.path) != path
        });
        store
            .record(installed.path.clone(), build, source)
            .skydive_receipt = retained;
        return Ok(());
    }
    check_adoption_version(store, installed)?;
    let files = recover_button_files(installed);
    let receipt = button_receipt(installed, files.as_ref());
    // Adoption does not replace the payload. If the same build cannot be
    // verified right now, leave its existing pins (and any retry copy) intact.
    if installed.source == "portable" {
        let same_build = |path: &str, recorded_build| {
            recorded_build == build
                && codex_win_engine::same_windows_path(Path::new(path), Path::new(&installed.path))
        };
        let same_identity = |sealed: &str| {
            #[cfg(windows)]
            return !super::skydive_controls::different_build(installed, sealed);
            #[cfg(not(windows))]
            {
                let _ = sealed;
                true
            }
        };
        if receipt.is_none()
            && store.managed.iter().any(|entry| {
                same_build(&entry.path, entry.build)
                    && entry.skydive_receipt.as_deref().is_some_and(same_identity)
            })
        {
            return Err(AppError::StaleExpectation(
                "暂时无法重新核对便携版 Skydive，已保留原托管记录。请稍后重试或用官方包重新安装。"
                    .into(),
            ));
        }
        store
            .managed
            .retain(|entry| !same_build(&entry.path, entry.build));
    }
    store
        .record(installed.path.clone(), build, source)
        .skydive_receipt = receipt;
    Ok(())
}

fn record_windows_adoption(
    settings: &AppSettings,
    store: &mut ProvenanceStore,
) -> Result<InstalledWindowsCodex, AppError> {
    // Refresh the exact install shown by status and used by launch. Raw
    // MSIX-first detection can adopt a leftover package while the UI continues
    // to show a portable install whose provenance build is still stale.
    let installed = detect_managed_codex(settings, store)
        .ok_or_else(|| AppError::Internal("no Windows Codex detected to adopt".to_string()))?;
    let path = &installed.path;
    log::info!("Windows adopt external install path={path}");
    adopt_windows_target(store, &installed, "adopted-external")?;
    Ok(installed)
}

pub fn detect_existing_windows_install_at_path(
    path: &Path,
) -> Result<InstalledWindowsCodex, AppError> {
    if !path.exists() {
        return Err(AppError::Internal(
            "所选位置不存在，请选择已安装的 Codex 文件夹".to_string(),
        ));
    }
    if !path.is_dir() {
        return Err(AppError::Internal(
            "所选位置必须是 Codex 安装文件夹".to_string(),
        ));
    }
    let installed = detect_portable_install(path).ok_or_else(|| {
        AppError::Internal(
            "未在所选位置识别到 Codex 安装：需要 ChatGPT.exe / Codex.exe 入口，且 AppxManifest.xml \
             声明的包身份必须是 OpenAI.Codex（其他产品如 ChatGPT Classic 不受本工具管理）"
                .to_string(),
        )
    })?;
    if installed.version.trim().is_empty() || installed.version == "0.0.0.0" {
        return Err(AppError::Internal(
            "无法读取所选 Codex 的版本信息，请确认这是完整的 Codex 安装目录".to_string(),
        ));
    }
    Ok(installed)
}

pub fn win_adopt_path(
    settings: &AppSettings,
    path: &Path,
    expected_version: &str,
) -> Result<WinInstallStatus, AppError> {
    let installed = detect_existing_windows_install_at_path(path)?;
    if installed.version != expected_version {
        return Err(AppError::StaleExpectation(
            "所选便携版已变化，请重新选择目录并核对版本".into(),
        ));
    }
    let install_path = &installed.path;
    log::info!("Windows adopt selected install path={install_path}");
    let mut store = ProvenanceStore::load();
    adopt_windows_target(&mut store, &installed, "adopted-external")?;
    save_install_record(&store, &installed)?;
    let mut status = win_install_status(settings);
    sync_launched_shortcuts(settings, &status);
    status.msix_registered = codex_win_engine::registered_msix_package_full_name()
        .ok()
        .map(|package| package.is_some());
    Ok(status)
}

/// Open the installed Codex (MSIX or portable). Uses the SAME managed-aware
/// detection as status/planning (`detect_managed_codex`) — not raw MSIX-first
/// `detect_installed_codex` — so we launch exactly the build the UI is showing,
/// never a stale MSIX that lingers behind a managed portable install.
/// Fully-qualified engine call to avoid shadowing this function's name.
pub(crate) fn ensure_fresh_codex_launch(settings: &AppSettings) -> Result<(), AppError> {
    codex_win_engine::sys::parse_launch_environment(&settings.codex_launch_environment)
        .map_err(engine_err)?;
    let installed = detect_managed_codex(settings, &ProvenanceStore::load())
        .ok_or_else(|| AppError::Engine("没有可打开的 Codex".to_string()))?;
    codex_win_engine::sys::ensure_fresh_codex_launch(Path::new(&installed.path)).map_err(engine_err)
}

pub(crate) fn launch_installed_codex(
    installed: &InstalledWindowsCodex,
    settings: &AppSettings,
    remote_debugging_port: Option<u16>,
) -> Result<(), AppError> {
    #[cfg(target_os = "windows")]
    if settings.portable_skydive_controls
        && codex_win_engine::skydive::controls::Session::supported(
            installed,
            &settings.codex_launch_arguments,
        )
        && codex_win_engine::skydive::controls::Session::standard_user()
        && crate::app::paths::uses_production_data_dir()
        && skydive_root(
            &win_install_status(settings),
            &installed.path,
            &installed.version,
        )
        .is_ok()
        && super::skydive_controls::ensure_files(installed)
    {
        return super::skydive_controls::launch(installed, remote_debugging_port);
    }
    codex_win_engine::launch_codex_with_options(
        installed,
        codex_win_engine::LaunchOptions {
            disable_codex_self_updates: settings.disable_codex_self_updates,
            remote_debugging_port,
            additional_arguments: &settings.codex_launch_arguments,
            additional_environment: &settings.codex_launch_environment,
        },
    )
    .map_err(engine_err)
}

/// Call under the operation lock before launching Codex or its install health
/// check. Startup reconciliation may still be waiting to acquire this lock.
pub(crate) fn recover_windows_launch_paths() -> Result<(), AppError> {
    #[cfg(target_os = "windows")]
    if crate::app::paths::uses_production_data_dir() {
        codex_win_engine::skydive::recover()?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn recover_skydive_environment(operations: &crate::app::oplock::OperationManager) {
    use crate::app::oplock::{OperationError, OperationKind};
    match codex_win_engine::skydive::recovery_pending() {
        Ok(false) => return,
        Ok(true) => {}
        Err(error) => {
            log::warn!("Could not check Skydive recovery journal: {error}");
            return;
        }
    }
    for attempt in 0..=120 {
        match operations.begin(OperationKind::LaunchSkydive) {
            Ok(_guard) => {
                if let Err(error) = codex_win_engine::skydive::recover() {
                    log::warn!("Skydive environment recovery failed: {error}");
                }
                break;
            }
            Err(OperationError::BusySameProcess(_) | OperationError::BusyOtherProcess)
                if attempt < 120 => {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            Err(error) => {
                log::warn!("Skydive environment recovery deferred: {error}");
                break;
            }
        }
    }
}

// The renderer supplies only an expectation. Never use its path for file access.
pub(super) fn skydive_root(
    status: &WinInstallStatus,
    expected_path: &str,
    expected_version: &str,
) -> Result<PathBuf, AppError> {
    status
        .installed
        .as_ref()
        .filter(|app| {
            status.status == "managed"
                && status.portable_skydive
                && app.source == "portable"
                && app.path == expected_path
                && app.version == expected_version
        })
        .map(|app| PathBuf::from(&app.path))
        .ok_or_else(|| {
            AppError::StaleExpectation(
                "Portable Codex changed. Check the installation again.".into(),
            )
        })
}

pub fn launch_skydive(
    settings: &AppSettings,
    expected_path: &str,
    expected_version: &str,
    before_open: impl FnOnce() -> bool,
) -> Result<(), AppError> {
    let root = skydive_root(&win_install_status(settings), expected_path, expected_version)?;
    codex_win_engine::skydive::start(
        &root,
        crate::app::paths::codex_home_dir(),
        &settings.codex_launch_environment,
        before_open,
    )?;
    Ok(())
}

/// A successful launch returns whether the shortcut refresh also succeeded.
pub fn launch_codex(settings: &AppSettings) -> Result<bool, AppError> {
    let status = win_install_status(settings);
    let installed = status
        .installed
        .as_ref()
        .ok_or_else(|| AppError::Engine("没有可打开的 Codex".to_string()))?;
    if settings.disable_codex_self_updates {
        crate::app::codex_self_update::sync_setting(true)?;
    }
    let path = &installed.path;
    log::info!("Windows launch Codex path={path}");
    launch_installed_codex(installed, settings, None).inspect_err(|_| {
        crate::app::diagnostics::record_windows_runtime_failure(Some(installed));
    })?;
    // Retry an interrupted restore too, including after the last option
    // was disabled. Reuse the launch snapshot instead of probing MSIX again.
    Ok(sync_launched_shortcuts(settings, &status))
}

/// Launch and adoption already attempted receipt recovery under this lock.
pub(crate) fn sync_launched_shortcuts(settings: &AppSettings, status: &WinInstallStatus) -> bool {
    // A failed re-probe after a themed launch does not prove that the Start
    // entry was updated. Keep the repair pending and leave both links alone.
    if status.installed.is_none() {
        return false;
    }
    #[cfg(not(target_os = "windows"))]
    let _ = settings;
    #[cfg(target_os = "windows")]
    if let Err(error) =
        sync_launch_shortcut_for(settings, status, None, super::skydive_controls::has_files)
    {
        log::warn!("Codex launched but shortcut refresh failed: {error}");
        return false;
    }
    true
}

#[cfg(target_os = "windows")]
fn desktop_folder() -> Result<Option<PathBuf>, AppError> {
    let dirs = directories::UserDirs::new();
    let desktop = dirs
        .as_ref()
        .and_then(|dirs| dirs.desktop_dir())
        .ok_or_else(|| AppError::Internal("无法定位桌面快捷方式目录".into()))?;
    match desktop.metadata() {
        Ok(meta) if meta.is_dir() => Ok(Some(desktop.to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(AppError::Internal("无法访问桌面快捷方式目录".into())),
    }
}

#[cfg(target_os = "windows")]
fn sync_desktop_link(manager: &Path, install: Option<&Path>) -> Result<(), AppError> {
    if let Some(desktop) = desktop_folder()? {
        codex_win_engine::portable::sync_skydive_desktop_shortcut(manager, &desktop, install)
            .map_err(engine_err)?;
    } else if install.is_some() {
        return Err(AppError::Internal("无法定位桌面快捷方式目录".into()));
    }
    Ok(())
}

/// An uninstall releases only links owned by this executable. A manual
/// reinstall reapplies saved preferences using the new executable's path.
#[cfg(target_os = "windows")]
pub(crate) fn installer_shortcuts(refresh: bool, previous: Option<&Path>) -> Result<(), AppError> {
    use crate::app::oplock::{OperationKind, OperationManager};
    use codex_win_engine::portable;
    if !crate::app::paths::uses_production_data_dir() {
        return Ok(());
    }
    let dir = crate::app::paths::data_dir().ok_or(AppError::UnsupportedPlatform)?;
    let operations = OperationManager::new(dir.join("operation.lock"));
    let _guard = operations.begin(OperationKind::ManagerUpdate)?;
    if refresh {
        let saved = crate::app::settings_store::AppSettings::load();
        let mut settings = AppSettings::new(String::new(), String::new());
        saved.apply_launch_preferences(&mut settings);
        let status = win_install_status(&settings);
        let migration = status
            .installed
            .as_ref()
            .filter(|app| app.source == "msix" || status.status == "managed")
            .map(|app| {
                portable::migrate_manager_entries(
                    previous,
                    Path::new(&app.path),
                    app.source == "portable",
                )
            })
            .transpose()
            .map_err(engine_err);
        return sync_launch_shortcut_for(
            &settings,
            &status,
            None,
            super::skydive_controls::ensure_shortcut_files,
        )
        .and(migration.map(|_| ()));
    }
    let manager = std::env::current_exe().map_err(|e| AppError::Internal(e.to_string()))?;
    let desktop = sync_desktop_link(&manager, None);
    let restored = restore_recorded_shortcut(&manager, &ProvenanceStore::load(), None, false);
    // A package has its own Start entry. Remove any remaining Manager link
    // pointing to the binary that is about to disappear.
    portable::remove_manager_launch_shortcut(None).map_err(engine_err)?;
    restored.and(desktop)
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
enum RecordedShortcut<'a> {
    KeepManager,
    Standalone(&'a Path),
    Remove,
}

#[cfg(any(target_os = "windows", test))]
fn recorded_shortcut_target<'a>(
    original: &'a Path,
    build: u64,
    current: Option<&'a WinInstallStatus>,
    has_launch_options: bool,
) -> RecordedShortcut<'a> {
    use RecordedShortcut::*;
    if let Some(status) = current {
        if let Some(app) = &status.installed {
            let selected = Path::new(&app.path);
            if app.source != "portable" {
                return Remove;
            }
            let same = codex_win_engine::same_windows_path(original, selected)
                && version_key(&app.version) == build;
            // Launch options still require Manager, even when the user
            // clears the record but detection finds exactly the same app.
            if has_launch_options {
                return if same { KeepManager } else { Remove };
            }
            return if status.status == "managed" || same {
                Standalone(selected)
            } else {
                Remove
            };
        }
    }
    // A custom location can disappear from detection when its record is
    // cleared. Never discard launch options or trust a reused directory.
    if !has_launch_options
        && detect_portable_install(original).is_some_and(|app| version_key(&app.version) == build)
    {
        Standalone(original)
    } else {
        Remove
    }
}

#[cfg(any(target_os = "windows", test))]
fn shortcut_records(records: &ProvenanceStore) -> impl Iterator<Item = (&Path, u64)> {
    let mut seen = std::collections::HashSet::new();
    records.managed.iter().rev().filter_map(move |record| {
        let root = Path::new(&record.path);
        (root.is_absolute()
            && root.parent().is_some()
            && !codex_win_engine::sys::is_msix_package_path(root)
            && seen.insert(codex_win_engine::normalized_windows_path(root)))
        .then_some((root, record.build))
    })
}

#[cfg(target_os = "windows")]
fn restore_recorded_shortcut(
    manager: &Path,
    records: &ProvenanceStore,
    current: Option<&WinInstallStatus>,
    has_launch_options: bool,
) -> Result<(), AppError> {
    // The icon path, not the latest preference, identifies the installation
    // when a save was interrupted. Never treat a package as a portable root.
    for (root, build) in shortcut_records(records) {
        match recorded_shortcut_target(root, build, current, has_launch_options) {
            RecordedShortcut::KeepManager => continue,
            RecordedShortcut::Standalone(selected) => {
                codex_win_engine::portable::restore_portable_shortcut(
                    manager,
                    selected,
                    Some(root),
                    |_| false,
                )
            }
            RecordedShortcut::Remove => {
                codex_win_engine::portable::remove_manager_launch_shortcut(Some(root))
            }
        }
        .map_err(engine_err)?;
    }
    Ok(())
}

fn remove_launch_shortcuts(root: &Path) -> Result<(), AppError> {
    if !crate::app::paths::uses_production_data_dir() {
        return Ok(());
    }
    let removed =
        codex_win_engine::portable::remove_manager_launch_shortcut(Some(root)).map_err(engine_err);
    #[cfg(target_os = "windows")]
    if let Some(desktop) = desktop_folder()? {
        let manager =
            std::env::current_exe().map_err(|error| AppError::Internal(error.to_string()))?;
        codex_win_engine::portable::remove_skydive_desktop_shortcut(&manager, &desktop, root)
            .map_err(engine_err)?;
    }
    removed
}

pub fn sync_launch_shortcut(settings: &AppSettings) -> Result<(), AppError> {
    sync_launch_shortcut_after_change(settings, None)
}

pub(crate) fn sync_launch_shortcut_after_change(
    settings: &AppSettings,
    previous: Option<&ProvenanceStore>,
) -> Result<(), AppError> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (settings, previous);
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        sync_launch_shortcut_for(
            settings,
            &win_install_status(settings),
            previous,
            super::skydive_controls::ensure_shortcut_files,
        )
    }
}

#[cfg(any(target_os = "windows", test))]
fn shortcut_install(
    status: &WinInstallStatus,
    records_changed: bool,
) -> Option<&InstalledWindowsCodex> {
    // A provenance reset/restore must not transfer an existing launcher's
    // arguments and environment to a different, unadopted installation.
    status
        .installed
        .as_ref()
        .filter(|_| !records_changed || status.status == "managed")
}

#[cfg(target_os = "windows")]
fn sync_launch_shortcut_for(
    settings: &AppSettings,
    status: &WinInstallStatus,
    previous: Option<&ProvenanceStore>,
    button_files: fn(&InstalledWindowsCodex) -> bool,
) -> Result<(), AppError> {
    if !crate::app::paths::uses_production_data_dir() {
        return Ok(());
    }
    let manager = std::env::current_exe().map_err(|error| AppError::Internal(error.to_string()))?;
    // Clearing the records may hide a custom install from detection. Only
    // release a Start entry whose Manager, arguments and old icon match.
    let release_previous = || {
        previous.map_or(Ok(()), |records| {
            restore_recorded_shortcut(
                &manager,
                records,
                Some(status),
                settings.has_codex_launch_options(),
            )
        })
    };
    let Some(installed) = shortcut_install(status, previous.is_some()) else {
        return sync_desktop_link(&manager, None).and(release_previous());
    };
    let root = Path::new(&installed.path);
    let controls = settings.portable_skydive_controls
        && status.portable_skydive
        && codex_win_engine::skydive::controls::Session::supported(
            installed,
            &settings.codex_launch_arguments,
        )
        && button_files(installed);
    // Refresh each location independently, including after a switch to MSIX.
    let desktop = sync_desktop_link(&manager, controls.then_some(root));
    let previously_managed = |old: &Path| {
        installed.source == "portable"
            && status.status == "managed"
            && ProvenanceStore::load()
                .managed
                .iter()
                .any(|record| codex_win_engine::same_windows_path(old, Path::new(&record.path)))
    };
    if controls || settings.has_codex_launch_options() {
        return codex_win_engine::portable::create_manager_launch_shortcut(
            &manager,
            root,
            previously_managed,
        )
        .map_err(engine_err)
        .and(desktop);
    }
    let start_menu = if installed.source == "portable" && status.status == "managed" {
        codex_win_engine::portable::restore_portable_shortcut(
            &manager,
            root,
            None,
            previously_managed,
        )
        .map_err(engine_err)
        .and(release_previous())
    } else if installed.source == "msix" {
        codex_win_engine::portable::remove_manager_launch_shortcut(None).map_err(engine_err)
    } else {
        release_previous()
    };
    start_menu.and(desktop)
}

pub fn uninstall_windows_codex(
    settings: &AppSettings,
    confirm: bool,
    purge_user_data: bool,
) -> Result<WinUninstallReport, AppError> {
    log::info!("Windows uninstall start purge_user_data={purge_user_data}");
    if !confirm {
        return Err(AppError::Internal(
            "explicit confirmation is required before uninstalling Windows Codex".to_string(),
        ));
    }

    let installed = detect_managed_codex(settings, &ProvenanceStore::load());
    let Some(installed_before) = installed else {
        return Ok(WinUninstallReport {
            success: true,
            action: "none".to_string(),
            message: "Windows Codex is not installed.".to_string(),
            installed_before: None,
            msix: None,
            portable: None,
            purged_user_data: false,
            notes: vec![],
            outcome: OperationOutcome::full_success("absent", Some("none")),
        });
    };

    let mut store = ProvenanceStore::load();
    // Boundary (matching the macOS uninstall): refuse to delete anything that
    // isn't an install we manage at this exact build. Path-only matching could
    // delete a path-reused external install or one left by a stale record —
    // more likely now that the install root is user-configurable.
    if !store.is_managed_build(
        &installed_before.path,
        version_key(&installed_before.version),
    ) {
        log::warn!("Windows uninstall rejected external install");
        return Ok(WinUninstallReport {
            success: false,
            action: "external-not-managed".to_string(),
            message:
                "Detected Windows Codex is external. Adopt it before uninstalling via manager."
                    .to_string(),
            installed_before: Some(installed_before),
            msix: None,
            portable: None,
            purged_user_data: false,
            notes: vec!["No files or packages were removed.".to_string()],
            outcome: OperationOutcome::primary_failed(
                "present",
                "external install — refuse to uninstall",
            ),
        });
    }

    if installed_before.source == "msix" {
        close_codex_gracefully_for_root(30, PathBuf::from(&installed_before.path).as_path())
            .map_err(engine_err)?;
        let msix = remove_msix_package().map_err(engine_err)?;
        let mut notes = Vec::new();
        let mut purged_user_data = false;
        let mut outcome = if msix.success {
            OperationOutcome::full_success("absent", Some("none"))
        } else {
            OperationOutcome::primary_failed("present", msix.message.clone())
        };
        if msix.success {
            store.remove(&installed_before.path);
            if let Err(e) = store.save() {
                let detail = format!("托管记录清除失败（{e}）");
                outcome.provenance = StepOutcome::failed(detail.clone());
                outcome.push_warning(detail);
                outcome.push_recovery(recovery::CLEAR_PROVENANCE);
                outcome.path = Some(installed_before.path.clone());
            }
            notes.extend(msix.notes.clone());
            // Honor the user's "don't keep my data" choice on the MSIX path too,
            // exactly like the portable path — remove ~/.codex when asked.
            if purge_user_data {
                match purge_codex_user_data(&mut notes) {
                    Ok(purged) => {
                        purged_user_data = purged;
                        if purged {
                            notes.push("User data was removed.".to_string());
                        }
                        outcome.cleanup = StepOutcome::ok();
                    }
                    Err(err) => {
                        let detail = format!("user data purge failed: {err}");
                        notes.push(detail.clone());
                        outcome.cleanup = StepOutcome::failed(detail);
                        outcome.push_recovery(recovery::PURGE_USER_DATA);
                    }
                }
            } else {
                notes.push("User data was preserved.".to_string());
                outcome.cleanup = StepOutcome::skipped("user data preserved");
            }
        }
        if msix.success {
            if let Err(error) = remove_launch_shortcuts(Path::new(&installed_before.path)) {
                let detail = format!("Codex 已卸载，但快捷方式清理失败：{error}");
                outcome.cleanup = StepOutcome::failed(detail.clone());
                outcome.push_recovery(recovery::CLEANUP_LAUNCH_SHORTCUT);
                outcome.path = Some(installed_before.path.clone());
                outcome.push_warning(detail);
            }
        }
        notes.extend(outcome.warnings.iter().cloned());
        let report = WinUninstallReport {
            success: msix.success,
            action: "remove-msix".to_string(),
            message: if outcome.is_partial() {
                format!(
                    "{}（主卸载已完成，附属步骤有失败 — 可仅重试清理）",
                    msix.message
                )
            } else {
                msix.message.clone()
            },
            installed_before: Some(installed_before),
            msix: Some(msix),
            portable: None,
            purged_user_data,
            notes,
            outcome,
        };
        log::info!("Windows uninstall complete purge_user_data={purge_user_data}");
        return Ok(report);
    }

    let portable = uninstall_portable(
        PathBuf::from(&installed_before.path).as_path(),
        purge_user_data,
    )
    .map_err(engine_err)?;
    let mut provenance = StepOutcome::ok();
    if portable.success {
        store.remove(&installed_before.path);
        if let Err(e) = store.save() {
            provenance = StepOutcome::failed(format!("托管记录清除失败（{e}）"));
        }
    }
    let mut outcome =
        outcome_from_portable_uninstall(&portable, provenance, &installed_before.path);
    if portable.success {
        if let Err(error) = remove_launch_shortcuts(Path::new(&installed_before.path)) {
            let detail = format!("Codex 已卸载，但快捷方式清理失败：{error}");
            outcome.cleanup = StepOutcome::failed(detail.clone());
            outcome.push_recovery(recovery::CLEANUP_LAUNCH_SHORTCUT);
            outcome.push_warning(detail);
        }
    }
    let mut notes = portable.notes.clone();
    notes.extend(outcome.warnings.iter().cloned());
    let report = WinUninstallReport {
        success: portable.success,
        action: "remove-portable".to_string(),
        message: if outcome.is_partial() {
            format!(
                "{}（主卸载已完成，附属步骤有失败 — 可仅重试清理）",
                portable.message
            )
        } else {
            portable.message.clone()
        },
        installed_before: Some(installed_before),
        msix: None,
        purged_user_data: portable.purged_user_data,
        notes,
        portable: Some(portable),
        outcome,
    };
    log::info!("Windows uninstall complete purge_user_data={purge_user_data}");
    Ok(report)
}

/// Retry only failed ancillary steps after a Windows install/uninstall.
/// Never re-runs full install or package removal.
pub fn retry_windows_ancillary(
    settings: &AppSettings,
    actions: &[String],
    path: Option<&str>,
    purge_user_data: bool,
) -> Result<AncillaryRetryReport, AppError> {
    let mut report = retry_windows_ancillary_with_detector(actions, path, purge_user_data, || {
        win_install_status(settings)
    })?;
    if report.outcome.install_class.as_deref() == Some("managed")
        && report.outcome.provenance.state == "ok"
        && !sync_launched_shortcuts(settings, &win_install_status(settings))
    {
        let warning = "托管记录已恢复，但快捷方式未能更新。请从 Manager 启动一次 Codex 以重试。";
        report.outcome.push_warning(warning);
        report.message.push_str(warning);
    }
    Ok(report)
}

fn retry_windows_ancillary_with_detector<F>(
    actions: &[String],
    path: Option<&str>,
    purge_user_data: bool,
    detect_status: F,
) -> Result<AncillaryRetryReport, AppError>
where
    F: FnOnce() -> WinInstallStatus,
{
    // A retry can outlive the uninstall. Reject the entire old cleanup
    // before touching provenance or metadata for a same-directory reinstall.
    let metadata = actions.iter().any(|a| a == recovery::CLEANUP_METADATA);
    let shortcuts = actions
        .iter()
        .any(|a| a == recovery::CLEANUP_LAUNCH_SHORTCUT);
    let cleanup_root = if metadata || shortcuts {
        let root = path
            .map(Path::new)
            .filter(|root| root.is_absolute() && root.parent().is_some())
            .ok_or_else(|| AppError::StaleExpectation("缺少原安装目录，无法重试清理".into()))?;
        let reinstalled = if codex_win_engine::sys::is_msix_package_path(root) {
            codex_win_engine::sys::registered_msix_package_full_name()
                .map_err(engine_err)?
                .is_some_and(|package| {
                    root.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.eq_ignore_ascii_case(&package))
                })
        } else {
            codex_win_engine::portable::installed_app_exe(root).is_some()
        };
        if reinstalled {
            return Err(AppError::StaleExpectation(
                "原目录已有 Codex 安装，已取消旧的卸载清理".into(),
            ));
        }
        Some(root)
    } else {
        None
    };
    let mut outcome = OperationOutcome {
        primary_ok: true,
        app_state: "unknown".to_string(),
        install_class: None,
        path: path.map(str::to_string),
        provenance: StepOutcome::not_applicable(),
        cleanup: StepOutcome::not_applicable(),
        warnings: Vec::new(),
        recovery_actions: Vec::new(),
    };
    let mut messages = Vec::new();

    if actions.iter().any(|a| a == recovery::RECORD_PROVENANCE) {
        let status = detect_status();
        match status.installed {
            Some(installed) => {
                let mut store = ProvenanceStore::load();
                adopt_windows_target(&mut store, &installed, "manager-installed-recovery")?;
                let recorded = save_managed_outcome(&store, &installed);
                outcome.provenance = recorded.provenance.clone();
                outcome.app_state = recorded.app_state;
                outcome.install_class = recorded.install_class;
                if recorded.provenance.is_failed() {
                    outcome.push_recovery(recovery::RECORD_PROVENANCE);
                    messages.push(
                        recorded
                            .warnings
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "托管记录写入失败".to_string()),
                    );
                } else {
                    messages.push("托管记录已重新写入".to_string());
                }
            }
            None => {
                outcome.provenance = StepOutcome::failed("未检测到可记录的 Codex 安装");
                outcome.app_state = "absent".to_string();
                messages.push("未检测到 Codex，无法写入托管记录".to_string());
            }
        }
        // A failed record attempt is always retryable. In particular, the
        // no-install-detected branch must not strand the UI without its CTA.
        outcome.retain_failed_provenance_recovery(recovery::RECORD_PROVENANCE);
    }

    if actions.iter().any(|a| a == recovery::CLEAR_PROVENANCE) {
        let mut store = ProvenanceStore::load();
        if let Some(path) = path {
            store.remove(path);
        } else {
            store.managed.retain(|r| Path::new(&r.path).exists());
        }
        match store.save() {
            Ok(()) => {
                outcome.provenance = StepOutcome::ok();
                messages.push("陈旧托管记录已清除".to_string());
            }
            Err(e) => {
                outcome.provenance = StepOutcome::failed(e.to_string());
                outcome.push_recovery(recovery::CLEAR_PROVENANCE);
                messages.push(format!("清除托管记录仍失败: {e}"));
            }
        }
    }

    if let Some(root) = cleanup_root.filter(|_| metadata) {
        match codex_win_engine::portable::cleanup_portable_metadata_for(false, Some(root))
            .map_err(engine_err)
        {
            Ok(report) => {
                if report.partial {
                    outcome.cleanup = StepOutcome::failed(report.message.clone());
                    outcome.push_recovery(recovery::CLEANUP_METADATA);
                } else {
                    outcome.cleanup = StepOutcome::ok();
                }
                messages.push(report.message);
                outcome.warnings.extend(report.notes);
            }
            Err(err) => {
                outcome.cleanup = StepOutcome::failed(err.to_string());
                outcome.push_recovery(recovery::CLEANUP_METADATA);
                messages.push(format!("元数据清理失败: {err}"));
            }
        }
    }

    if let Some(root) = cleanup_root.filter(|_| shortcuts) {
        match remove_launch_shortcuts(root) {
            Ok(()) => {
                record_cleanup_result(&mut outcome.cleanup, StepOutcome::ok());
                messages.push("管理器创建的 Codex 快捷方式已清理".to_string());
            }
            Err(error) => {
                record_cleanup_result(&mut outcome.cleanup, StepOutcome::failed(error.to_string()));
                outcome.push_recovery(recovery::CLEANUP_LAUNCH_SHORTCUT);
                messages.push(format!("Codex 快捷方式清理仍失败: {error}"));
            }
        }
    }

    if actions.iter().any(|a| a == recovery::PURGE_USER_DATA) && purge_user_data {
        let mut notes = Vec::new();
        match purge_codex_user_data(&mut notes).map_err(engine_err) {
            Ok(_) => {
                record_cleanup_result(
                    &mut outcome.cleanup,
                    StepOutcome::ok_detail("user data purged"),
                );
                messages.push("用户数据已清除".to_string());
            }
            Err(err) => {
                record_cleanup_result(&mut outcome.cleanup, StepOutcome::failed(err.to_string()));
                outcome.push_recovery(recovery::PURGE_USER_DATA);
                messages.push(format!("清除用户数据仍失败: {err}"));
            }
        }
        outcome.warnings.extend(notes);
    }

    if messages.is_empty() {
        return Err(AppError::Internal(
            "没有可执行的恢复步骤（请传入 record_provenance / clear_provenance / cleanup_metadata / cleanup_launch_shortcut / purge_user_data）"
                .to_string(),
        ));
    }

    Ok(AncillaryRetryReport {
        message: messages.join("; "),
        outcome,
    })
}

// Cleanup is one status in the frontend. Keep the first failure while the
// action list and messages identify each step that still needs a retry.
fn record_cleanup_result(status: &mut StepOutcome, result: StepOutcome) {
    if !status.is_failed() {
        *status = result;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bind_manifest_checksums, check_win_update_abort, detect_existing_windows_install_at_path,
        detect_managed_codex, outcome_from_portable_uninstall,
        portable_boundary_mutated_install_root, portable_fallback_needs_msix_cleanup,
        portable_install_result_message, record_windows_adoption,
        relaunch_configured_codex, retry_windows_ancillary_with_detector,
        should_relaunch_with_environment,
        validate_historical_windows_app_version, WinAbortGuard, WinInstallStatus, WinPerformAction,
        WIN_UPDATE_ABORT,
    };
    use crate::app::operation_outcome::{recovery, OperationOutcome, StepOutcome};
    use crate::app::provenance::ProvenanceStore;
    use crate::domain::settings::AppSettings;
    use codex_win_engine::{PortableBoundary, PortableUninstallReport, WindowsRelease};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("codex-manager-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn portable_receipt_confirms_the_app_build_instead_of_a_manifest_fallback() {
        let app = "27.101.30001";
        let package = "27.101.501.0";
        assert_eq!(
            super::confirmed_portable_version(app, Some(package), app, || panic!(
                "unnecessary read"
            ))
            .as_deref(),
            Some(app)
        );
        for detected in [package, "0.0.0.0"] {
            let resolve = |payload: Option<&str>| {
                super::confirmed_portable_version(detected, Some(package), app, || {
                    payload.map(str::to_owned)
                })
            };
            assert_eq!(resolve(Some(app)).as_deref(), Some(app));
            assert_eq!(resolve(None), None);
            assert_eq!(resolve(Some("27.101.30002")), None);
        }
    }

    fn write_fake_portable_install(dir: &std::path::Path, version: &str) {
        std::fs::write(dir.join("Codex.exe"), b"").unwrap();
        std::fs::write(
            dir.join("AppxManifest.xml"),
            format!(
                r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="OpenAI.Codex" Publisher="CN=OpenAI OpCo, LLC" Version="{version}" ProcessorArchitecture="x64" />
</Package>"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn portable_receipt_survives_adoption_while_the_app_version_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        write_fake_portable_install(dir.path(), "27.101.501.0");
        let detected = super::detect_portable_install(dir.path()).unwrap();
        let mut store = ProvenanceStore::default();
        let build = codex_win_engine::version_key("27.101.30001");
        store
            .record(detected.path.clone(), build, "manager-installed-portable")
            .skydive_receipt = Some("protected".into());
        assert!(matches!(
            super::adopt_windows_target(&mut store, &detected, "adopted-external"),
            Err(super::AppError::StaleExpectation(_))
        ));
        assert_eq!(store.managed.len(), 1);
        assert_eq!(store.managed[0].build, build);
        assert_eq!(
            store.managed[0].skydive_receipt.as_deref(),
            Some("protected")
        );
        // Now the ASAR is readable, but no other button file or signed
        // download is available. Neither adoption path may erase the pins.
        let payload = br#"{"version":"27.101.30001"}"#;
        let header = serde_json::json!({
            "files": { "package.json": { "size": payload.len(), "offset": "0" } }
        })
        .to_string();
        let mut asar = 4u32.to_le_bytes().to_vec();
        asar.extend_from_slice(&((4 + header.len()) as u32).to_le_bytes());
        asar.extend_from_slice(&(header.len() as u32).to_le_bytes());
        asar.extend_from_slice(header.as_bytes());
        asar.extend_from_slice(payload);
        let resources = dir.path().join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(resources.join("app.asar"), asar).unwrap();
        let mut readable = detected;
        readable.version = "27.101.30001".into();
        super::check_adoption_version(&store, &readable).unwrap();
        for source in ["adopted-external", "manager-installed-recovery"] {
            assert!(matches!(
                super::adopt_windows_target(&mut store, &readable, source),
                Err(super::AppError::StaleExpectation(_))
            ));
            assert_eq!(
                store.managed[0].skydive_receipt.as_deref(),
                Some("protected")
            );
        }
        #[cfg(windows)]
        {
            // Unsupported network paths are classified lexically and must
            // not require reading an ASAR or decrypting a legacy receipt.
            readable.path = r"\\server\share\Codex".into();
            store.managed[0].path = readable.path.to_ascii_uppercase();
            super::adopt_windows_target(&mut store, &readable, "adopted-external").unwrap();
            assert_eq!(store.managed.len(), 1);
            assert_eq!(store.managed[0].source, "adopted-external");
            assert_eq!(
                store.managed[0].skydive_receipt.as_deref(),
                Some("protected")
            );
        }
    }

    #[test]
    fn newest_shortcut_record_wins_across_windows_path_aliases() {
        let dir = temp_test_dir("shortcut-aliases");
        let mut records = ProvenanceStore::default();
        for (name, build) in [("Portable", 1), ("selected", 2), ("PORTABLE", 3)] {
            records.record(
                dir.join(name).to_string_lossy().into_owned(),
                build,
                "manager-installed",
            );
        }
        let builds: Vec<_> = super::shortcut_records(&records)
            .map(|(_, build)| build)
            .collect();
        assert_eq!(builds, [3, 2]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_launch_target_cannot_confirm_a_shortcut_repair() {
        let status = WinInstallStatus {
            missing_recovery_path: None,
            msix_registered: None,
            installed: None,
            status: "none".into(),
            portable_skydive: false,
            skydive_receipt_id: None,
        };
        let settings = AppSettings::new(String::new(), String::new());
        assert!(!super::sync_launched_shortcuts(&settings, &status));
    }

    #[test]
    fn restoring_records_never_rebinds_a_different_external_install() {
        use super::{recorded_shortcut_target, shortcut_install, version_key, RecordedShortcut::*};
        let base = temp_test_dir("shortcut-selection");
        let old = base.join("old");
        let selected = base.join("selected");
        std::fs::create_dir(&selected).unwrap();
        write_fake_portable_install(&selected, "26.1215.5372.0");
        let build = version_key("26.1215.5372.0");
        let mut status = WinInstallStatus {
            missing_recovery_path: None,
            msix_registered: None,
            installed: Some(detect_existing_windows_install_at_path(&selected).unwrap()),
            status: "external".into(),
            portable_skydive: false,
            skydive_receipt_id: None,
        };
        assert!(shortcut_install(&status, true).is_none());
        assert!(shortcut_install(&status, false).is_some());
        for options in [false, true] {
            assert_eq!(
                recorded_shortcut_target(&old, build, Some(&status), options),
                Remove
            );
        }
        assert_eq!(
            recorded_shortcut_target(&selected, build, Some(&status), false),
            Standalone(selected.as_path())
        );
        assert_eq!(
            recorded_shortcut_target(&selected, build + 1, Some(&status), false),
            Remove
        );
        assert_eq!(
            recorded_shortcut_target(&selected, build, Some(&status), true),
            KeepManager
        );
        assert_eq!(
            recorded_shortcut_target(&selected, build + 1, Some(&status), true),
            Remove
        );
        status.status = "managed".into();
        assert!(shortcut_install(&status, true).is_some());
        assert_eq!(
            recorded_shortcut_target(&old, build, Some(&status), false),
            Standalone(selected.as_path())
        );
        status.installed.as_mut().unwrap().source = "msix".into();
        assert_eq!(
            recorded_shortcut_target(&old, build, Some(&status), false),
            Remove
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn clearing_records_verifies_identity_build_and_launch_options_before_restoring() {
        use super::{
            recorded_shortcut_target, shortcut_install, version_key, AppSettings,
            RecordedShortcut::*,
        };
        let old = temp_test_dir("shortcut-custom-install");
        let status = WinInstallStatus {
            installed: None,
            status: "none".into(),
            portable_skydive: false,
            skydive_receipt_id: None,
            missing_recovery_path: None,
            msix_registered: None,
        };
        let build = version_key("26.1215.5372.0");
        assert!(shortcut_install(&status, true).is_none());
        assert_eq!(
            recorded_shortcut_target(&old, build, Some(&status), false),
            Remove
        );
        write_fake_portable_install(&old, "26.1215.5372.0");
        assert_eq!(
            recorded_shortcut_target(&old, build, Some(&status), false),
            Standalone(old.as_path())
        );
        assert_eq!(
            recorded_shortcut_target(&old, build, None, false),
            Standalone(old.as_path())
        );
        assert_eq!(
            recorded_shortcut_target(&old, build + 1, Some(&status), false),
            Remove
        );
        for (arguments, environment) in [("--no-proxy-server", ""), ("", "TEST=1")] {
            let mut settings = AppSettings::new(String::new(), String::new());
            settings.codex_launch_arguments = arguments.into();
            settings.codex_launch_environment = environment.into();
            assert_eq!(
                recorded_shortcut_target(
                    &old,
                    build,
                    Some(&status),
                    settings.has_codex_launch_options()
                ),
                Remove
            );
        }
        let manifest = old.join("AppxManifest.xml");
        let foreign = std::fs::read_to_string(&manifest)
            .unwrap()
            .replace("OpenAI.Codex", "Other.Product");
        std::fs::write(manifest, foreign).unwrap();
        assert_eq!(
            recorded_shortcut_target(&old, build, Some(&status), false),
            Remove
        );
        assert_eq!(recorded_shortcut_target(&old, build, None, false), Remove);
        std::fs::remove_dir_all(old).unwrap();
    }

    #[test]
    fn standalone_skydive_requires_the_exact_managed_portable_snapshot() {
        let dir = temp_test_dir("skydive-boundary");
        write_fake_portable_install(&dir, "26.1215.5372.0");
        let app = detect_existing_windows_install_at_path(&dir).unwrap();
        let (path, version) = (app.path.clone(), app.version.clone());
        let mut status = WinInstallStatus {
            missing_recovery_path: None,
            msix_registered: None,
            installed: Some(app),
            status: "managed".into(),
            portable_skydive: true,
            skydive_receipt_id: None,
        };
        let resolve = |st: &WinInstallStatus| super::skydive_root(st, &path, &version);
        assert_eq!(resolve(&status).unwrap(), dir);
        assert!(super::skydive_root(&status, "elsewhere", &version).is_err());
        assert!(super::skydive_root(&status, &path, "other").is_err());
        status.portable_skydive = false;
        assert!(resolve(&status).is_err());
        status.portable_skydive = true;
        status.status = "external".into();
        assert!(resolve(&status).is_err());
        status.status = "managed".into();
        status.installed.as_mut().unwrap().source = "msix".into();
        assert!(resolve(&status).is_err());
        status.installed = None;
        assert!(resolve(&status).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ordinary_updates_keep_the_current_format_and_new_installs_honor_settings() {
        use codex_win_engine::WinInstallRoute::{MsixSideload, PortableFallback};
        for (current, mode, expected) in [
            (Some("portable"), "msix", PortableFallback),
            (Some("msix"), "portable", MsixSideload),
            (None, "msix", MsixSideload),
            (None, "portable", PortableFallback),
        ] {
            assert_eq!(
                super::InstallIntent::ordinary(current, mode).route(MsixSideload),
                expected
            );
        }
        assert_eq!(
            super::InstallIntent::ordinary(None, "msix").route(PortableFallback),
            PortableFallback
        );
    }

    #[test]
    fn ordinary_download_cannot_replace_an_install_with_the_same_version_at_another_path() {
        let dir = temp_test_dir("ordinary-identity");
        write_fake_portable_install(&dir, "26.1215.5372.0");
        let mut current = detect_existing_windows_install_at_path(&dir).unwrap();
        let expected = super::WinPerformExpectation {
            current_path: Some(current.path.clone()),
            current_source: Some(current.source.clone()),
            current_version: Some(current.version.clone()),
            latest_version: "26.1220.10000".into(),
            package_moniker: "OpenAI.Codex_26.1220.9999.0_x64__2p2nqsd0c76g0".into(),
            route: "portable-fallback".into(),
        };
        let stage = super::WinStageReport {
            route: expected.route.clone(),
            latest_version: expected.latest_version.clone(),
            package_moniker: expected.package_moniker.clone(),
            intent: super::InstallIntent::Portable,
            up_to_date: false,
            download_size: 0,
            staged_path: None,
            local_package: false,
            sha256: String::new(),
            hash_verified: true,
            authenticode: None,
            skydive_files: super::ButtonVerification::Unsupported,
            identity: None,
            identity_verified: true,
            install_ready: true,
            portable_fallback_ready: true,
            notes: vec![],
        };
        let check = |app: &codex_win_engine::InstalledWindowsCodex| {
            super::validate_perform_expectation(&expected, Some(app), &stage)
        };
        assert!(check(&current).is_ok());
        current.path = r"D:\Another\Codex".into();
        assert!(check(&current).is_err());
        current.path = dir.to_string_lossy().into_owned();
        current.source = "msix".into();
        assert!(check(&current).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fresh_historical_resume_rejects_a_changed_install_mode() {
        for (confirmed, changed, intent) in [
            ("portable", "msix", super::InstallIntent::Portable),
            ("msix", "portable", super::InstallIntent::PreferMsix),
        ] {
            let expected = super::HistoricalWinExpectation {
                current_path: None,
                current_version: None,
                current_source: None,
                target_mode: confirmed.into(),
                keep_installer: false,
            };
            assert!(
                super::validate_historical_windows_expectation(&expected, None, confirmed).is_ok()
            );
            assert!(
                super::validate_historical_windows_expectation(&expected, None, changed).is_err()
            );
            assert_eq!(super::InstallIntent::historical(&expected), intent);
        }
    }

    #[test]
    fn migration_needs_explicit_consent_even_on_resume_and_same_version() {
        use codex_win_engine::WinInstallRoute::{MsixSideload, PortableFallback};
        let dir = temp_test_dir("switch-consent");
        write_fake_portable_install(&dir, "26.1215.5372.0");
        let app = detect_existing_windows_install_at_path(&dir).unwrap();
        let mut expected = super::HistoricalWinExpectation {
            current_path: Some(app.path.clone()),
            current_version: Some(app.version.clone()),
            current_source: Some(app.source.clone()),
            target_mode: "portable".into(),
            keep_installer: false,
        };
        let validate = |e: &super::HistoricalWinExpectation, mode: &str| {
            super::validate_historical_windows_expectation(e, Some(&app), mode)
        };
        assert!(validate(&expected, "portable").is_ok());
        assert!(validate(&expected, "msix").is_err());
        expected.target_mode = "msix".into();
        assert!(validate(&expected, "msix").is_ok());
        assert!(validate(&expected, "portable").is_err());
        expected.current_version = Some("26.1212.2500.0".into());
        assert!(validate(&expected, "msix").is_err());
        let mut caps = codex_win_engine::WinCapabilityReport::unknown_for_non_windows();
        let switch = super::InstallIntent::historical(&expected);
        assert_eq!(switch.route(MsixSideload), MsixSideload);
        assert_eq!(
            super::InstallIntent::SwitchToPortable.route(MsixSideload),
            PortableFallback
        );
        let keep = super::InstallIntent::ordinary(Some("msix"), "portable");
        assert_eq!(keep.route(PortableFallback), MsixSideload);
        assert!(keep.matches_source(Some("msix")));
        assert!(!super::InstallIntent::PreferMsix.matches_source(Some("msix")));
        assert!(!super::InstallIntent::Portable.matches_source(Some("msix")));
        assert!(!super::InstallIntent::PreferMsix.matches_source(Some("portable")));
        assert!(switch.matches_source(Some("portable")));
        caps.recommendation = codex_win_engine::SideloadRecommendation::PortableFallback;
        assert!(matches!(
            switch.check_capabilities(&caps),
            Err(crate::errors::AppError::MsixSwitchFailed(_))
        ));
        assert!(matches!(
            keep.check_capabilities(&caps),
            Err(crate::errors::AppError::MsixUpdateFailed(_))
        ));
        assert!(super::InstallIntent::PreferMsix
            .check_capabilities(&caps)
            .is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn msix_switch_needs_a_verified_launch_and_the_exact_registered_target() {
        let target = "OpenAI.Codex_26.1215.5372.0_x64__2p2nqsd0c76g0";
        let mut installed = codex_win_engine::InstalledWindowsCodex {
            path: format!(r"C:\Program Files\WindowsApps\{target}"),
            version: "26.1215.41732".into(),
            arch: Some("x64".into()),
            source: "msix".into(),
            package_family_name: Some("OpenAI.Codex_2p2nqsd0c76g0".into()),
            installed_at: None,
        };
        let mut health = codex_win_engine::MsixHealthReport {
            healthy: true,
            verified: true,
            package_registered: true,
            status: "Ok".into(),
            status_ok: true,
            aumid_resolved: true,
            missing_dependencies: Vec::new(),
            activation_ok: true,
            failure_kind: String::new(),
            reason: String::new(),
        };
        let verify = |h: &codex_win_engine::MsixHealthReport,
                      app: Option<&codex_win_engine::InstalledWindowsCodex>,
                      registered: Option<&str>| {
            super::verify_msix_switch_target(h, app, registered, target)
        };
        assert!(verify(&health, Some(&installed), Some(target)).is_ok());
        assert!(super::same_install_snapshot(None, None));
        assert!(!super::same_install_snapshot(None, Some(&installed)));
        assert!(!super::same_install_snapshot(Some(&installed), None));
        let confirmed = installed.clone();
        assert!(super::same_install_snapshot(
            Some(&confirmed),
            Some(&installed)
        ));
        assert!(!super::reuse_switch_registration(None, None, target).unwrap());
        assert!(super::reuse_switch_registration(Some(target), Some(&installed), target).unwrap());
        assert!(super::reuse_switch_registration(Some("other"), Some(&installed), target).is_err());
        assert!(!super::registration_matches(Some(target), None));
        assert!(verify(&health, None, Some(target)).is_err());
        assert!(verify(&health, Some(&installed), None).is_err());
        assert!(verify(&health, Some(&installed), Some("OpenAI.Codex_OLD")).is_err());
        let old_path = installed.path.clone();
        installed.path = r"C:\Program Files\WindowsApps\OpenAI.Codex_OLD".into();
        assert!(!super::same_install_snapshot(
            Some(&confirmed),
            Some(&installed)
        ));
        assert!(verify(&health, Some(&installed), Some(target)).is_err());
        installed.path = old_path;
        installed.source = "portable".into();
        assert!(verify(&health, Some(&installed), Some(target)).is_err());
        installed.source = "msix".into();
        health.healthy = false;
        health.verified = false;
        health.failure_kind = codex_win_engine::msix_failure::MAIN_WINDOW_TIMEOUT.into();
        assert!(verify(&health, Some(&installed), Some(target)).is_err());
        assert!(super::rollback_failed_msix_switch(true, &health, target, |_| panic!()).is_err());
        health.verified = true;
        health.failure_kind = codex_win_engine::msix_failure::PROBE_FAILED.into();
        assert!(super::rollback_failed_msix_switch(true, &health, target, |_| panic!()).is_err());
        health.failure_kind = codex_win_engine::msix_failure::STARTUP_DIALOG.into();
        assert!(verify(&health, Some(&installed), Some(target)).is_err());
        assert!(super::rollback_failed_msix_switch(false, &health, target, |_| panic!()).is_err());
        super::rollback_failed_msix_switch(true, &health, target, |name| {
            assert_eq!(name, target);
            Ok(codex_win_engine::MsixRemoveReport {
                success: true,
                message: String::new(),
                raw_error: None,
                notes: vec![],
            })
        })
        .unwrap();
    }

    #[test]
    fn switch_cleanup_never_touches_a_replaced_portable_install() {
        let dir = temp_test_dir("switch-replaced");
        write_fake_portable_install(&dir, "26.1215.5372.0");
        let before = detect_existing_windows_install_at_path(&dir).unwrap();
        write_fake_portable_install(&dir, "26.1215.9999.0");
        assert!(super::cleanup_switched_portable(&before).is_err());
        assert!(dir.join("Codex.exe").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn portable_switch_requires_an_empty_destination_even_for_unrecognized_files() {
        let dir = temp_test_dir("switch-occupied");
        super::require_empty_switch_destination(&dir).unwrap();
        assert!(super::validate_installer_destination(&dir, &dir).is_err());
        assert!(super::validate_installer_destination(dir.parent().unwrap(), &dir).is_ok());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        super::require_empty_switch_destination(&dir.join("missing")).unwrap();
        std::fs::create_dir(dir.join("resources")).unwrap();
        std::fs::write(dir.join("resources/project.txt"), "keep").unwrap();
        assert!(super::require_empty_switch_destination(&dir).is_err());
        assert!(dir.join("resources/project.txt").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Non-Windows engine stubs skip live Start Menu and HKCU changes.
    #[cfg(not(windows))]
    #[test]
    fn switched_portable_cleanup_keeps_project_files_and_user_data() {
        let dir = temp_test_dir("switch-project");
        write_fake_portable_install(&dir, "26.1215.5372.0");
        std::fs::write(dir.join("project.txt"), "keep").unwrap();
        let before = detect_existing_windows_install_at_path(&dir).unwrap();
        std::fs::create_dir(dir.join("resources")).unwrap();
        std::fs::write(dir.join("resources/project.txt"), "keep").unwrap();
        let partial = codex_win_engine::portable::cleanup_portable_after_switch(&dir).unwrap();
        assert!(partial.partial && !partial.removed_files && !partial.purged_user_data);
        assert!(partial
            .notes
            .iter()
            .any(|note| note.contains("精确文件清单")));
        assert!(super::cleanup_switched_portable(&before).is_err());
        assert!(dir.join("Codex.exe").is_file());
        assert!(dir.join("resources/project.txt").is_file());
        std::fs::write(
            dir.join("codex-portable-files.txt"),
            "Codex.exe\nAppxManifest.xml\ncodex-portable-files.txt\n",
        )
        .unwrap();
        let report = super::cleanup_switched_portable(&before).unwrap();
        assert!(dir.join("resources/project.txt").is_file());
        assert!(!report.purged_user_data);
        assert!(!dir.join("Codex.exe").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("project.txt")).unwrap(),
            "keep"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeping_an_installer_verifies_the_copy_and_never_overwrites_another_file() {
        let _serial = crate::app::oplock::CANCEL_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_test_dir("keep-msix");
        let input = dir.join("download.tmp");
        std::fs::write(&input, "verified bytes").unwrap();
        let digest = codex_win_engine::sha256_file(&input).unwrap();
        let name = "OpenAI.Codex_26.1215.5372.0_x64__2p2nqsd0c76g0";
        let saved = dir.join(format!("{name}.msix"));
        let save = |name: &str| super::save_verified_msix(&input, &dir, name, &digest);
        assert!(save("OpenAI.Codex_../../unsafe").is_err());
        save(name).unwrap();
        save(name).unwrap();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "verified bytes");
        std::fs::write(&saved, "user file").unwrap();
        assert!(save(name).is_err());
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "user file");
        std::fs::remove_file(&saved).unwrap();
        std::fs::write(&input, "changed").unwrap();
        assert!(save(name).is_err());
        assert!(!saved.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn historical_msix_app_version_must_match_selected_release() {
        assert!(validate_historical_windows_app_version(
            Some("26.707.31428".to_string()),
            "26.707.31428"
        )
        .is_ok());

        let mismatch = validate_historical_windows_app_version(
            Some("26.707.30751".to_string()),
            "26.707.31428",
        )
        .unwrap_err();
        assert!(mismatch.to_string().contains("不一致"));

        let unreadable = validate_historical_windows_app_version(None, "26.707.31428").unwrap_err();
        assert!(unreadable.to_string().contains("无法读取"));
    }

    #[test]
    fn portable_fallback_cleans_previous_or_attempted_msix_registration() {
        assert!(portable_fallback_needs_msix_cleanup(Some("msix"), false));
        assert!(portable_fallback_needs_msix_cleanup(None, true));
        assert!(portable_fallback_needs_msix_cleanup(Some("portable"), true));
        assert!(!portable_fallback_needs_msix_cleanup(
            Some("portable"),
            false
        ));
        assert!(!portable_fallback_needs_msix_cleanup(None, false));
    }

    #[test]
    fn portable_result_distinguishes_provenance_from_msix_cleanup_failure() {
        let mut outcome = OperationOutcome::full_success("present", Some("managed"));
        outcome.cleanup = StepOutcome::failed("old MSIX remains");
        let cleanup_message = portable_install_result_message("便携版安装完成", &outcome);
        assert!(cleanup_message.contains("旧 MSIX 未能移除"));
        assert!(cleanup_message.contains("已安装的应用"));
        assert!(!cleanup_message.contains("开始管理"));

        outcome.provenance = StepOutcome::failed("provenance write failed");
        let provenance_message = portable_install_result_message("便携版安装完成", &outcome);
        assert!(provenance_message.contains("开始管理"));
    }

    #[test]
    fn win_abort_guard_preserves_a_startup_race_cancel_and_resets_on_drop() {
        let _serial = crate::app::oplock::CANCEL_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Mirrors the macOS guard test: a cancel landing before `perform` reaches
        // its first checkpoint must survive the guard's creation (no entry-clear)
        // and still be observed; the guard resets the latch on drop so the next
        // op — and background auto_stage — start clean.
        WIN_UPDATE_ABORT.store(true, Ordering::SeqCst);
        {
            let outer = WinAbortGuard::new();
            let inner = WinAbortGuard::new();
            assert!(
                check_win_update_abort().is_err(),
                "guard creation must not wipe a pending cancel"
            );
            let cancelled = super::verify_install_signature(std::path::Path::new("unused.msix"))
                .expect_err("cancellation must precede the signature subprocess");
            assert!(matches!(
                cancelled,
                crate::errors::AppError::Engine(ref message) if message == "download cancelled"
            ));
            drop(inner);
            assert!(
                check_win_update_abort().is_err(),
                "a nested guard must not clear the owning operation's cancel"
            );
            drop(outer);
        }
        assert!(
            check_win_update_abort().is_ok(),
            "guard drop must reset the latch for the next op"
        );
    }

    #[test]
    fn portable_mutation_evidence_requires_a_successful_install_root_rename() {
        let install_root = PathBuf::from(r"C:\Codex");
        let payload = PathBuf::from(r"C:\staging\Codex");
        let backup = PathBuf::from(r"C:\Codex.rollback");

        assert!(!portable_boundary_mutated_install_root(
            &PortableBoundary::BeforeMoveOld {
                install_root: install_root.clone(),
                payload: payload.clone(),
                backup: backup.clone(),
                had_previous: false,
            }
        ));
        assert!(!portable_boundary_mutated_install_root(
            &PortableBoundary::AfterMoveOld {
                install_root: install_root.clone(),
                payload: payload.clone(),
                backup: backup.clone(),
                had_previous: false,
            }
        ));
        assert!(portable_boundary_mutated_install_root(
            &PortableBoundary::AfterMoveOld {
                install_root: install_root.clone(),
                payload: payload.clone(),
                backup: backup.clone(),
                had_previous: true,
            }
        ));
        assert!(!portable_boundary_mutated_install_root(
            &PortableBoundary::BeforeMoveNew {
                install_root: install_root.clone(),
                payload: payload.clone(),
                backup: backup.clone(),
                had_previous: false,
            }
        ));
        assert!(portable_boundary_mutated_install_root(
            &PortableBoundary::AfterMoveNew {
                install_root: install_root.clone(),
                backup: backup.clone(),
                had_previous: false,
            }
        ));
        assert!(!portable_boundary_mutated_install_root(
            &PortableBoundary::RollbackCompleted {
                install_root,
                backup,
                had_previous: false,
            }
        ));
    }

    #[test]
    fn serializes_win_perform_actions_as_frontend_contract() {
        let cases = [
            (WinPerformAction::None, "\"none\""),
            (WinPerformAction::MsixSideload, "\"msix-sideload\""),
            (WinPerformAction::PortableFallback, "\"portable-fallback\""),
            (
                WinPerformAction::PortableFallbackAfterMsixFailure,
                "\"portable-fallback-after-msix-failure\"",
            ),
            (
                WinPerformAction::PortableFallbackAfterMsixUnhealthy,
                "\"portable-fallback-after-msix-unhealthy\"",
            ),
            (
                WinPerformAction::PortableFallbackMissingFramework,
                "\"portable-fallback-missing-framework\"",
            ),
        ];

        for (action, expected) in cases {
            assert_eq!(serde_json::to_string(&action).unwrap(), expected);
        }
    }

    #[test]
    fn detects_user_selected_portable_install() {
        let dir = temp_test_dir("manual-existing-portable");
        write_fake_portable_install(&dir, "26.623.31921.0");

        let installed = detect_existing_windows_install_at_path(&dir).unwrap();
        assert_eq!(installed.path, dir.to_string_lossy());
        assert_eq!(installed.version, "26.623.31921.0");
        assert_eq!(installed.arch.as_deref(), Some("x64"));
        assert_eq!(installed.source, "portable");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_user_selected_non_codex_folder() {
        let dir = temp_test_dir("manual-existing-empty");
        let err = detect_existing_windows_install_at_path(&dir).unwrap_err();
        assert!(err.to_string().contains("Codex.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn historical_msix_records_share_one_registration_probe_even_when_absent() {
        let mut store = ProvenanceStore::default();
        for version in [1, 2, 3] {
            store.record(
                format!(r"C:\Program Files\WindowsApps\Codex_{version}"),
                version,
                "adopted-external",
            );
        }
        let mut calls = 0;
        let app = super::detect_managed_with(&store, || {
            calls += 1;
            None
        });
        assert!(app.is_none());
        assert_eq!(calls, 1);
    }

    #[test]
    fn managed_detection_prefers_latest_provenance_record() {
        let old_dir = temp_test_dir("managed-old-portable");
        let new_dir = temp_test_dir("managed-new-portable");
        write_fake_portable_install(&old_dir, "26.623.31921.0");
        write_fake_portable_install(&new_dir, "26.623.42026.0");

        let mut store = ProvenanceStore::default();
        store.record(
            old_dir.to_string_lossy().into_owned(),
            codex_win_engine::version_key("26.623.31921.0"),
            "adopted-external",
        );
        store.record(
            new_dir.to_string_lossy().into_owned(),
            codex_win_engine::version_key("26.623.42026.0"),
            "adopted-external",
        );
        let settings = AppSettings::new(
            "https://codexapp.agentsmirror.com".to_string(),
            temp_test_dir("managed-missing-root")
                .join("missing")
                .to_string_lossy()
                .into_owned(),
        );

        let installed = detect_managed_codex(&settings, &store).unwrap();
        assert_eq!(installed.path, new_dir.to_string_lossy());
        assert_eq!(installed.version, "26.623.42026.0");

        let _ = std::fs::remove_dir_all(&old_dir);
        let _ = std::fs::remove_dir_all(&new_dir);
    }

    #[test]
    fn adoption_refreshes_the_install_shown_by_managed_detection() {
        let default_dir = temp_test_dir("adopt-default-portable");
        let selected_dir = temp_test_dir("adopt-selected-portable");
        write_fake_portable_install(&default_dir, "26.623.31921.0");
        write_fake_portable_install(&selected_dir, "26.623.42026.0");
        let settings = AppSettings::new(
            "https://codexapp.agentsmirror.com".to_string(),
            default_dir.to_string_lossy().into_owned(),
        );
        let mut store = ProvenanceStore::default();
        // The previously managed install updated outside Manager. Its path
        // still selects the visible install, but the stale build needs consent.
        store.record(
            selected_dir.to_string_lossy().into_owned(),
            codex_win_engine::version_key("26.623.31921.0"),
            "manager-installed",
        );
        let visible_before = detect_managed_codex(&settings, &store).unwrap();
        assert_eq!(visible_before.path, selected_dir.to_string_lossy());
        assert!(!store.is_managed_build(
            &visible_before.path,
            codex_win_engine::version_key(&visible_before.version),
        ));

        record_windows_adoption(&settings, &mut store).unwrap();

        let visible_after = detect_managed_codex(&settings, &store).unwrap();
        assert_eq!(visible_after.path, visible_before.path);
        assert!(store.is_managed_build(
            &visible_after.path,
            codex_win_engine::version_key(&visible_after.version),
        ));
        assert!(!store.is_managed(&default_dir.to_string_lossy()));
        assert_eq!(store.managed.len(), 1);
        assert_eq!(store.managed[0].source, "adopted-external");
        let _ = std::fs::remove_dir_all(&default_dir);
        let _ = std::fs::remove_dir_all(&selected_dir);
    }

    fn release() -> WindowsRelease {
        WindowsRelease {
            version: "26.602.3474.0".to_string(),
            package_version: "26.602.3474.0".to_string(),
            released_at: None,
            package_moniker: "OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0".to_string(),
            architecture: Some("x64".to_string()),
            download_architecture: None,
            content_length: Some(566_504_666),
            etag: None,
            store_product_id: Some("9PLM9XGG6VKS".to_string()),
            package_identity: Some("OpenAI.Codex".to_string()),
        }
    }

    #[test]
    fn binds_manifest_checksums_to_url_moniker() {
        let checksums = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.Msix
";
        let sha = bind_manifest_checksums(
            &release(),
            checksums,
            "https://example.com/OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.Msix",
        )
        .unwrap();
        assert_eq!(
            sha,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn accepts_stable_windows_short_url_without_msix_suffix() {
        let checksums = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.Msix
";
        let sha = bind_manifest_checksums(&release(), checksums, "https://example.com/latest/win")
            .unwrap();
        assert_eq!(
            sha,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn rejects_manifest_url_moniker_mismatch() {
        let checksums = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.Msix
";
        let err = bind_manifest_checksums(
            &release(),
            checksums,
            "https://example.com/OpenAI.Codex_26.602.3474.0_arm64__2p2nqsd0c76g0.Msix",
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not match URL artifact"));
    }

    #[test]
    fn rejects_manifest_identity_mismatch() {
        let mut release = release();
        release.package_identity = Some("OpenAI.Other".to_string());
        let checksums = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.Msix
";
        assert!(bind_manifest_checksums(
            &release,
            checksums,
            "https://example.com/OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.Msix",
        )
        .is_err());
    }

    #[test]
    fn portable_uninstall_primary_ok_when_tree_already_absent() {
        let portable = PortableUninstallReport {
            success: true,
            partial: true,
            install_root: r"C:\Codex".into(),
            removed_files: false, // already gone
            removed_shortcut: false,
            removed_uninstall_entry: false,
            purged_user_data: false,
            message: "cleanup warnings".into(),
            notes: vec!["Start Menu shortcut cleanup failed: access denied".into()],
        };
        let outcome = outcome_from_portable_uninstall(&portable, StepOutcome::ok(), r"C:\Codex");
        assert!(outcome.primary_ok, "absent tree is still primary success");
        assert_eq!(outcome.app_state, "absent");
        assert_eq!(outcome.path.as_deref(), Some(r"C:\Codex"));
        assert!(outcome.is_partial());
        assert!(outcome
            .recovery_actions
            .iter()
            .any(|a| a == recovery::CLEANUP_METADATA));
        // Path lives in the field, not smuggled through warnings.
        assert!(!outcome.warnings.iter().any(|w| w.starts_with("path:")));
    }

    #[test]
    fn portable_uninstall_surfaces_user_data_purge_failure_as_partial() {
        let portable = PortableUninstallReport {
            success: true,
            partial: true,
            install_root: r"C:\Codex".into(),
            removed_files: true,
            removed_shortcut: true,
            removed_uninstall_entry: true,
            purged_user_data: false,
            message: "cleanup warnings".into(),
            notes: vec!["User data cleanup failed: access denied".into()],
        };
        let outcome = outcome_from_portable_uninstall(&portable, StepOutcome::ok(), r"C:\Codex");
        assert!(outcome.primary_ok);
        assert!(outcome.is_partial());
        assert!(outcome
            .recovery_actions
            .iter()
            .any(|a| a == recovery::PURGE_USER_DATA));
    }

    #[test]
    fn portable_uninstall_hard_failure_is_not_partial() {
        let portable = PortableUninstallReport {
            success: false,
            partial: false,
            install_root: r"C:\Codex".into(),
            removed_files: false,
            removed_shortcut: false,
            removed_uninstall_entry: false,
            purged_user_data: false,
            message: "remove failed".into(),
            notes: vec![],
        };
        let outcome = outcome_from_portable_uninstall(&portable, StepOutcome::ok(), r"C:\Codex");
        assert!(!outcome.primary_ok);
        assert!(!outcome.is_partial());
        assert_eq!(outcome.app_state, "present");
    }

    #[test]
    fn cleanup_retry_requires_the_original_install_path() {
        for action in [
            recovery::CLEANUP_METADATA,
            recovery::CLEANUP_LAUNCH_SHORTCUT,
        ] {
            for path in [None, Some(""), Some("relative/portable")] {
                let result = retry_windows_ancillary_with_detector(
                    &[action.to_string()],
                    path,
                    false,
                    || panic!("unexpected detection"),
                );
                assert!(matches!(
                    result,
                    Err(crate::errors::AppError::StaleExpectation(_))
                ));
            }
        }
    }

    #[test]
    fn subsequent_cleanup_success_cannot_erase_a_failed_retry() {
        let mut outcome = OperationOutcome::full_success("absent", Some("none"));
        for result in [
            StepOutcome::failed("metadata"),
            StepOutcome::ok(),
            StepOutcome::ok_detail("purged"),
        ] {
            super::record_cleanup_result(&mut outcome.cleanup, result);
        }
        assert!(outcome.is_partial());
        assert_eq!(outcome.cleanup.detail.as_deref(), Some("metadata"));
    }

    #[test]
    fn old_cleanup_retry_preserves_a_same_directory_reinstall() {
        let dir = temp_test_dir("skydive-reinstalled");
        write_fake_portable_install(&dir, "26.1215.5372.0");
        for action in [
            recovery::CLEANUP_LAUNCH_SHORTCUT,
            recovery::CLEANUP_METADATA,
        ] {
            let result = retry_windows_ancillary_with_detector(
                &[action.to_string()],
                dir.to_str(),
                false,
                || panic!("must inspect the old root"),
            );
            assert!(matches!(
                result,
                Err(crate::errors::AppError::StaleExpectation(_))
            ));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retry_record_provenance_without_detected_install_keeps_retry_action() {
        let report = retry_windows_ancillary_with_detector(
            &[recovery::RECORD_PROVENANCE.to_string()],
            None,
            false,
            || WinInstallStatus {
                portable_skydive: false,
                skydive_receipt_id: None,
                missing_recovery_path: None,
                msix_registered: None,
                installed: None,
                status: "none".to_string(),
            },
        )
        .expect("a missing install is a retryable ancillary result");

        assert!(report.outcome.provenance.is_failed());
        assert!(report
            .outcome
            .recovery_actions
            .iter()
            .any(|action| action == recovery::RECORD_PROVENANCE));
    }

    #[test]
    fn launch_environment_reopen_requires_previous_running_and_nonempty_config() {
        let mut settings = AppSettings::new(String::new(), String::new());
        assert!(!should_relaunch_with_environment(true, &settings));
        settings.codex_launch_environment = "HTTP_PROXY=http://127.0.0.1:7890".into();
        assert!(!should_relaunch_with_environment(false, &settings));
        assert!(should_relaunch_with_environment(true, &settings));
        let mut outcome = OperationOutcome::full_success("present", Some("managed"));
        assert!(!relaunch_configured_codex(&settings, None, &mut outcome));
        assert!(outcome.primary_ok);
        assert_eq!(outcome.app_state, "present");
        assert_eq!(outcome.warnings.len(), 1);
        assert!(!outcome.warnings[0].contains("127.0.0.1"));
    }
}
