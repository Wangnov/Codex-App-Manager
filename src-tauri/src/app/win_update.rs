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

use codex_win_engine::{
    cancel_active_download, canonical_codex_package_moniker, cleanup_portable_metadata,
    close_codex_gracefully_for_root, close_msix_codex_processes, codex_running_for_root,
    detect_installed_codex, detect_portable_install,
    download_to_with_progress_bounded_with_network, fetch_text_with_network, find_msix_sha256,
    install_msix_sideload_with_observer, limits::MAX_PACKAGE_BYTES, parse_manifest,
    pause_active_download, plan_update, precheck_msix_dependencies, probe_capabilities,
    purge_codex_user_data, read_codex_app_version_from_msix, read_msix_identity,
    remove_msix_package, sha256_file, uninstall_portable, validate_codex_identity,
    verify_openai_authenticode, version_key, AuthenticodeReport, CapabilityState, EngineError,
    InstalledWindowsCodex, MsixHealthReport, MsixIdentity, MsixRemoveReport, MsixSideloadReport,
    NetworkConfig, PortableBoundary, PortableInstallReport, PortableUninstallReport,
    WinCapabilityReport, WinInstallRoute, WindowsRelease, WindowsUpdatePlan,
};

use crate::app::install_tx::{ActiveInstallTx, InstallTxKind, SelfUpdatePolicyTransition};
use crate::app::msix_policy_tx::ActiveMsixPolicyTransition;
use crate::app::codex_theme::LocaleRelaunch;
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
    pub sha256: String,
    pub hash_verified: bool,
    pub authenticode: Option<AuthenticodeReport>,
    pub identity: Option<MsixIdentity>,
    pub identity_verified: bool,
    pub install_ready: bool,
    pub portable_fallback_ready: bool,
    pub notes: Vec<String>,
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
    /// The command layer can resume the locale daemon without restarting Codex again.
    #[serde(skip)]
    pub(crate) locale_relaunched: LocaleRelaunch,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale_warning: Option<String>,
    pub notes: Vec<String>,
    /// Structured primary/ancillary result (provenance save, residual cleanup).
    #[serde(default)]
    pub outcome: OperationOutcome,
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

/// Record a managed install without failing the primary install/update when the
/// provenance store cannot be written. Surfaces the failure via [`OperationOutcome`].
fn record_managed_install(
    previous: Option<&InstalledWindowsCodex>,
    installed: &InstalledWindowsCodex,
    source: &str,
) -> OperationOutcome {
    let mut outcome = OperationOutcome::full_success("present", Some("managed"))
        .with_path(installed.path.clone());
    outcome.cleanup = StepOutcome::not_applicable();
    let mut store = ProvenanceStore::load();
    if let Some(previous) = previous {
        store.remove(&previous.path);
    }
    store.record(
        installed.path.clone(),
        version_key(&installed.version),
        source,
    );
    match store.save() {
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

fn route_label(plan: &WindowsUpdatePlan) -> String {
    match plan.route {
        codex_win_engine::WinInstallRoute::MsixSideload => "msix-sideload",
        codex_win_engine::WinInstallRoute::PortableFallback => "portable-fallback",
    }
    .to_string()
}

fn validate_perform_expectation(
    expected: &WinPerformExpectation,
    previous_installed: Option<&InstalledWindowsCodex>,
    stage: &WinStageReport,
) -> Result<(), AppError> {
    let actual_current = previous_installed.map(|installed| installed.version.as_str());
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
    if let Some(installed) = detect_installed_codex(configured_root.as_path()) {
        if installed.source == "msix" {
            close_codex_gracefully_for_root(30, PathBuf::from(&installed.path).as_path())
                .map_err(engine_err)?;
        }
    }
    if let Err(err) = close_msix_codex_processes(20) {
        log::warn!("close MSIX Codex before portable fallback (package sweep) error={err}");
    }
    if let Some(previous) = previous_installed {
        if previous.source == "portable" {
            close_codex_gracefully_for_root(30, PathBuf::from(&previous.path).as_path())
                .map_err(engine_err)?;
        }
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
        let running = if settings.codex_launch_environment.trim().is_empty() {
            codex_running_for_root(&root)
        } else {
            codex_win_engine::sys::codex_session_running_for_root(&root)
        };
        if running.map_err(engine_err)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Detect the installed Codex, preferring a manager-managed PORTABLE build over
/// a still-present (possibly stale) MSIX package.
///
/// `detect_installed_codex` is MSIX-first, which is correct for a clean machine.
/// But after a portable fallback an older MSIX can linger — e.g. sideload was
/// blocked by policy and the package couldn't be removed — and it would shadow
/// the portable build we just installed and recorded, leaving status, planning
/// and uninstall all resolving to the stale package (shown as external, planned
/// against the old version, and impossible to uninstall). When a managed portable
/// build is present it wins; otherwise fall back to normal MSIX-first detection.
fn detect_managed_codex(
    settings: &AppSettings,
    store: &ProvenanceStore,
) -> Option<InstalledWindowsCodex> {
    let root = PathBuf::from(&settings.install_root);
    if let Some(portable) = detect_portable_install(root.as_path()) {
        if store.is_managed(&portable.path) {
            return Some(portable);
        }
    }
    for record in store.managed.iter().rev() {
        if let Some(portable) = detect_portable_install(PathBuf::from(&record.path).as_path()) {
            if store.is_managed(&portable.path) {
                return Some(portable);
            }
        }
    }
    detect_installed_codex(root.as_path())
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
    if install_mode == "portable" {
        log::info!("Windows user selected portable; skipping MSIX sideload");
        plan.route = WinInstallRoute::PortableFallback;
        plan.warnings.push(
            "User selected the portable Windows install mode; MSIX sideload will be skipped."
                .to_string(),
        );
    }

    let report = WinUpdateReport {
        manifest_url: endpoints.manifest_url.clone(),
        checksums_url: endpoints.checksums_url.clone(),
        package_url,
        release,
        installed,
        capabilities,
        plan,
    };
    let route = route_label(&report.plan);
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
    let route = route_label(&report.plan);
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
            sha256: report.plan.sha256,
            hash_verified: false,
            authenticode: None,
            identity: None,
            identity_verified: false,
            install_ready: false,
            portable_fallback_ready: report.plan.portable_fallback_ready,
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

        let authenticode = verify_openai_authenticode(&dest).map_err(engine_err)?;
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
        notes.push(
            "MSIX is staged and verified; install execution will sideload first and fall back transparently to the portable path if sideloading fails."
                .to_string(),
        );

        Ok(WinStageReport {
            up_to_date: false,
            route,
            latest_version: report.plan.latest_version,
            package_moniker: report.plan.package_moniker,
            download_size: actual_size,
            staged_path: Some(dest.to_string_lossy().into_owned()),
            sha256: actual_sha,
            hash_verified: true,
            authenticode: Some(authenticode),
            identity: Some(identity),
            identity_verified: true,
            install_ready: true,
            portable_fallback_ready: report.plan.portable_fallback_ready,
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
}

fn validate_historical_windows_expectation(
    expected: &HistoricalWinExpectation,
    current: Option<&InstalledWindowsCodex>,
) -> Result<(), AppError> {
    let actual_path = current.map(|installed| installed.path.as_str());
    let actual_version = current.map(|installed| installed.version.as_str());
    let actual_source = current.map(|installed| installed.source.as_str());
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

/// Inspect a local MSIX without consulting GitHub. Authenticode is the trust
/// anchor; package identity, publisher, architecture and internal Electron app
/// version are read directly from the signed package.
pub fn resolve_windows_local_package(
    path: &Path,
    architecture: ReleaseArchitecture,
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
    let authenticode = verify_openai_authenticode(path).map_err(engine_err)?;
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
    settings: &AppSettings,
    install_mode: &str,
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

    let authenticode = verify_openai_authenticode(&package).map_err(engine_err)?;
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
    let release = WindowsRelease {
        version: resolved.version.clone(),
        package_version: package_version.to_string(),
        released_at: resolved.published_at.clone(),
        package_moniker: package_moniker.clone(),
        architecture: Some(resolved.architecture.as_str().to_string()),
        download_architecture: Some(resolved.architecture.as_str().to_string()),
        content_length: Some(resolved.size),
        etag: None,
        store_product_id: None,
        package_identity: Some(codex_win_engine::OPENAI_PACKAGE_IDENTITY.to_string()),
    };
    let capabilities = probe_capabilities();
    let mut plan = plan_update(
        &release,
        &resolved.digest,
        &resolved.url,
        &None,
        &capabilities,
        true,
    );
    // Preserve a managed portable install in-place. Switching it to MSIX would
    // leave the old portable tree behind after provenance moves to the package.
    let managed = detect_managed_codex(settings, &ProvenanceStore::load());
    if install_mode == "portable"
        || managed
            .as_ref()
            .is_some_and(|installed| installed.source == "portable")
    {
        plan.route = WinInstallRoute::PortableFallback;
    }
    let route = route_label(&plan);
    let mut notes = plan.warnings;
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
        sha256: resolved.digest.clone(),
        hash_verified: true,
        authenticode: Some(authenticode),
        identity: Some(identity),
        identity_verified: true,
        install_ready: true,
        portable_fallback_ready: true,
        notes,
    })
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
    validate_historical_windows_expectation(&expected, initial_status.installed.as_ref())?;
    check_win_update_abort()?;
    set_phase(OperationPhase::Downloading);
    let stage = stage_windows_historical_release(
        &resolved,
        local_path,
        settings,
        install_mode,
        progress,
        network,
    )?;
    set_phase(OperationPhase::Verifying);
    let current_status = win_install_status(settings);
    if current_status.status == "external" {
        return Err(AppError::StaleExpectation(
            "当前 Windows Codex 在确认后变为外部安装，请重新检查并先开始管理".to_string(),
        ));
    }
    validate_historical_windows_expectation(&expected, current_status.installed.as_ref())?;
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
/// Clear the cache so "继续" can't resume, and drop the abort latch. Surfaces a
/// removal failure rather than silently reporting a cancel that left the partial
/// behind (which a later run would resume).
pub fn discard_windows_download() -> Result<(), AppError> {
    clear_win_update_abort();
    staging::clear_download_cache()
        .map_err(|e| AppError::Engine(format!("清理下载缓存失败: {e}")))?;
    log::info!("Windows discard download cache");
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
    let current_installed = detect_managed_codex(settings, &store)
        .or_else(|| detect_installed_codex(PathBuf::from(&settings.install_root).as_path()));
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
            action: WinPerformAction::None,
            message: "Windows Codex is already current.".to_string(),
            installed: win_install_status(settings).installed,
            sideload: None,
            portable: None,
            msix_health: None,
            fallback_available: stage.portable_fallback_ready,
            fallback_attempted: false,
            relaunch_failed: false,
            locale_relaunched: LocaleRelaunch::NotRequested,
            locale_warning: None,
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
        log::warn!("Windows route changed to portable fallback from_route=msix-sideload to_route=portable-fallback");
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
    let mut msix_policy_tx: Option<ActiveMsixPolicyTransition> = None;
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
                ActiveMsixPolicyTransition::begin(&stage.package_moniker, transition)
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
    let sideload = install_msix_sideload_with_observer(
        PathBuf::from(&staged_path).as_path(),
        &stage.package_moniker,
        &mut mark_recovery_ambiguous,
        &mut close_codex_and_mark_install_started,
    )
    .map_err(engine_err)?;

    // A structured failure can still follow a partially successful deployment.
    // Re-query exact PackageFullName before deciding whether the durable policy
    // intent commits or rolls back. If the probe itself is unavailable, retain
    // the safer requested policy: the package outcome is genuinely ambiguous.
    let msix_target_landed_or_unknown = if sideload.success {
        true
    } else {
        match codex_win_engine::registered_msix_package_full_name() {
            Ok(current) => current
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&stage.package_moniker)),
            Err(err) => {
                log::warn!(
                    "could not resolve MSIX policy transaction after deployment error={err}; keeping requested policy"
                );
                true
            }
        }
    };
    let msix_policy_warnings = msix_policy_tx
        .take()
        .map(|active| {
            if msix_target_landed_or_unknown {
                active.commit_landed()
            } else {
                active.rollback_not_landed()
            }
        })
        .unwrap_or_default();

    if sideload.success {
        // Add-AppxPackage returning success only means the cmdlet didn't throw.
        // Verify the package is actually runnable before committing to it — on a
        // stripped Windows it can register yet fail to launch. If it's unhealthy,
        // first install the portable fallback so the user is never left without
        // a runnable build, then clean up the bad MSIX best-effort.
        let reopen_with_settings = should_relaunch_with_settings(was_running, settings);
        // Verify the installation on its standard launch path. The configured
        // session relaunch runs after this gate so its failure cannot trigger fallback.
        let health = codex_win_engine::sys::verify_msix_health_with_launch_arguments(
            was_running && !reopen_with_settings,
            &settings.codex_launch_arguments,
        );
        if !health.healthy {
            log::warn!("Windows route changed to portable fallback from_route=msix-sideload to_route=portable-fallback");
            // Preserve selected app-level runtime evidence before uninstalling
            // the failed MSIX (which can remove its redirected logs).
            crate::app::diagnostics::record_windows_runtime_failure(sideload.installed.as_ref());
            // Activation probe may have started Codex (or left a half-started
            // process). Close it before portable install and Remove-AppxPackage
            // so package files unlock cleanly. Prefer the sideload install path
            // when known; always also sweep via the registered package location.
            if let Some(installed) = sideload.installed.as_ref() {
                if let Err(err) =
                    close_codex_gracefully_for_root(20, PathBuf::from(&installed.path).as_path())
                {
                    log::warn!(
                        "close MSIX Codex after unhealthy health check (install path) error={err}"
                    );
                }
            }
            if let Err(err) = close_msix_codex_processes(20) {
                log::warn!(
                    "close MSIX Codex after unhealthy health check (package sweep) error={err}"
                );
            }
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

        let installed = sideload
            .installed
            .clone()
            .or_else(|| win_install_status(settings).installed);
        let mut notes = stage.notes.clone();
        let mut outcome = match &installed {
            Some(installed) => {
                let outcome = record_managed_install(
                    current_installed.as_ref(),
                    installed,
                    "manager-installed-msix",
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
        for warning in &msix_policy_warnings {
            outcome.push_warning(warning.clone());
        }
        notes.extend(msix_policy_warnings);
        let locale_launch = locale_relaunch(reopen_with_settings, settings, installed.as_ref());
        let relaunch_failed = reopen_with_settings
            && !relaunch_configured_codex(settings, installed.as_ref(), locale_launch.port(), &mut outcome);
        if settings.has_codex_launch_options() {
            if let Err(error) = sync_launch_shortcut(settings) {
                let warning = format!("Codex 已安装，但启动参数快捷方式未能更新：{error}");
                notes.push(warning.clone());
                outcome.push_warning(warning);
            }
        }

        let report = WinPerformReport {
            success: true,
            action: WinPerformAction::MsixSideload,
            message: if outcome.is_partial() || outcome.provenance.is_failed() {
                format!(
                    "{}（已安装，但托管记录未写入 — 请「开始管理」重试，勿重复安装）",
                    sideload.message
                )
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
            locale_relaunched: if relaunch_failed { LocaleRelaunch::NotRequested } else { locale_launch },
            locale_warning: None,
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
        .filter(|installed| {
            installed.source == "portable"
                && !codex_win_engine::sys::is_msix_package_path(
                    PathBuf::from(&installed.path).as_path(),
                )
        })
        .map(|installed| installed.path.clone())
        .unwrap_or_else(|| {
            if codex_win_engine::sys::is_msix_package_path(
                PathBuf::from(&settings.install_root).as_path(),
            ) {
                super::settings_store::default_install_root()
            } else {
                settings.install_root.clone()
            }
        });
    let install_root_path = PathBuf::from(&install_root);
    let msix_path = PathBuf::from(staged_path);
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
    let reopen_with_settings = should_relaunch_with_settings(relaunch, settings);
    let mut portable =
        codex_win_engine::portable::install_portable_from_msix_with_launch_arguments(
            msix_path.as_path(),
            install_root_path.as_path(),
            true,
            relaunch && !reopen_with_settings,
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
    let installed = detect_portable_install(PathBuf::from(&install_root).as_path());
    let mut outcome = match &installed {
        Some(installed) => record_managed_install(
            previous_installed.as_ref(),
            installed,
            "manager-installed-portable",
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
    if cleanup_registered_msix {
        if let Err(err) = close_msix_codex_processes(20) {
            notes.push(format!(
                "Portable fallback succeeded, but closing the superseded MSIX before cleanup reported: {err}"
            ));
        }
        match remove_msix_package() {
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
    let locale_launch = locale_relaunch(reopen_with_settings, settings, installed.as_ref());
    let relaunch_failed = if reopen_with_settings {
        portable.relaunched =
            relaunch_configured_codex(settings, installed.as_ref(), locale_launch.port(), &mut outcome);
        !portable.relaunched
    } else {
        false
    };
    if settings.has_codex_launch_options() {
        if let Err(error) = sync_launch_shortcut(settings) {
            outcome.push_warning(format!("Codex 已安装，但启动参数快捷方式未能更新：{error}"));
        }
    }
    notes.extend(outcome.warnings.iter().cloned());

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
        action,
        message,
        installed,
        sideload,
        portable: Some(portable),
        msix_health: health,
        fallback_available: true,
        fallback_attempted: true,
        relaunch_failed,
        locale_relaunched: if relaunch_failed { LocaleRelaunch::NotRequested } else { locale_launch },
        locale_warning: None,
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

fn should_relaunch_with_settings(was_running: bool, settings: &AppSettings) -> bool {
    was_running
        && (settings
            .locale
            .as_deref()
            .is_some_and(|locale| !locale.trim().is_empty())
            || !settings.codex_launch_environment.trim().is_empty())
}

fn locale_relaunch(
    reopen_with_settings: bool,
    settings: &AppSettings,
    installed: Option<&InstalledWindowsCodex>,
) -> LocaleRelaunch {
    if reopen_with_settings
        && settings.locale_compatibility
        && settings.locale.as_deref() == Some("zh-CN")
    {
        if let Some(installation) = installed {
            return LocaleRelaunch::prepare(Path::new(&installation.path));
        }
    }
    LocaleRelaunch::NotRequested
}

fn relaunch_configured_codex(
    settings: &AppSettings,
    installed: Option<&InstalledWindowsCodex>,
    locale_port: Option<u16>,
    outcome: &mut OperationOutcome,
) -> bool {
    let result = installed
        .ok_or_else(|| AppError::Engine("安装成功后找不到可重新打开的 Codex".into()))
        .and_then(|installed| launch_installed_codex(installed, settings, locale_port));
    if let Err(error) = result {
        log::warn!("opening the updated Codex with its launch settings failed: {error}");
        outcome.push_warning("Codex 已安装，未能按保存的启动设置重新打开");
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
    let store = ProvenanceStore::load();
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
    WinInstallStatus { installed, status }
}

pub fn win_adopt(settings: &AppSettings) -> Result<WinInstallStatus, AppError> {
    let mut store = ProvenanceStore::load();
    record_windows_adoption(settings, &mut store)?;
    store.save()?;
    Ok(win_install_status(settings))
}

fn record_windows_adoption(
    settings: &AppSettings,
    store: &mut ProvenanceStore,
) -> Result<(), AppError> {
    // Refresh the exact install shown by status and used by launch. Raw
    // MSIX-first detection can adopt a leftover package while the UI continues
    // to show a portable install whose provenance build is still stale.
    let installed = detect_managed_codex(settings, store)
        .ok_or_else(|| AppError::Internal("no Windows Codex detected to adopt".to_string()))?;
    let path = &installed.path;
    log::info!("Windows adopt external install path={path}");
    store.record(
        installed.path.clone(),
        version_key(&installed.version),
        "adopted-external",
    );
    Ok(())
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

pub fn win_adopt_path(settings: &AppSettings, path: &Path) -> Result<WinInstallStatus, AppError> {
    let installed = detect_existing_windows_install_at_path(path)?;
    let install_path = &installed.path;
    log::info!("Windows adopt selected install path={install_path}");
    let mut store = ProvenanceStore::load();
    store.record(
        installed.path.clone(),
        version_key(&installed.version),
        "adopted-external",
    );
    store.save()?;
    Ok(win_install_status(settings))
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
    codex_win_engine::launch_codex_with_options(
        installed,
        codex_win_engine::LaunchOptions {
            disable_codex_self_updates: settings.disable_codex_self_updates,
            remote_debugging_port,
            locale: settings.locale.as_deref(),
            additional_arguments: &settings.codex_launch_arguments,
            additional_environment: &settings.codex_launch_environment,
        },
    )
    .map_err(engine_err)
}

pub fn launch_codex(settings: &AppSettings) -> Result<(), AppError> {
    let store = ProvenanceStore::load();
    let installed = detect_managed_codex(settings, &store)
        .ok_or_else(|| AppError::Engine("没有可打开的 Codex".to_string()))?;
    if settings.disable_codex_self_updates {
        crate::app::codex_self_update::sync_setting(true)?;
    }
    let path = &installed.path;
    log::info!("Windows launch Codex path={path}");
    launch_installed_codex(&installed, settings, None).inspect_err(|_| {
        crate::app::diagnostics::record_windows_runtime_failure(Some(&installed));
    })?;
    if settings.has_codex_launch_options() {
        if let Err(error) = sync_launch_shortcut(settings) {
            log::warn!("Codex launched but shortcut refresh failed: {error}");
        }
    }
    Ok(())
}

pub fn sync_launch_shortcut(settings: &AppSettings) -> Result<(), AppError> {
    let Some(installed) = detect_managed_codex(settings, &ProvenanceStore::load()) else {
        return Ok(());
    };
    let manager = std::env::current_exe().map_err(|error| AppError::Internal(error.to_string()))?;
    codex_win_engine::portable::create_manager_launch_shortcut(&manager, Path::new(&installed.path))
        .map_err(engine_err)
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
            if let Err(error) = codex_win_engine::portable::remove_manager_launch_shortcut() {
                let detail = format!("Codex 已卸载，但开始菜单快捷方式清理失败：{error}");
                outcome.cleanup = StepOutcome::failed(detail.clone());
                outcome.push_recovery(recovery::CLEANUP_LAUNCH_SHORTCUT);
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
    let outcome = outcome_from_portable_uninstall(&portable, provenance, &installed_before.path);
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
    retry_windows_ancillary_with_detector(actions, path, purge_user_data, || {
        win_install_status(settings)
    })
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
                let recorded =
                    record_managed_install(None, &installed, "manager-installed-recovery");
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

    if actions.iter().any(|a| a == recovery::CLEANUP_METADATA) {
        match cleanup_portable_metadata(false).map_err(engine_err) {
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

    if actions.iter().any(|a| a == recovery::CLEANUP_LAUNCH_SHORTCUT) {
        match codex_win_engine::portable::remove_manager_launch_shortcut().map_err(engine_err) {
            Ok(()) => {
                outcome.cleanup = StepOutcome::ok();
                messages.push("管理器创建的 Codex 快捷方式已清理".to_string());
            }
            Err(error) => {
                outcome.cleanup = StepOutcome::failed(error.to_string());
                outcome.push_recovery(recovery::CLEANUP_LAUNCH_SHORTCUT);
                messages.push(format!("Codex 快捷方式清理仍失败: {error}"));
            }
        }
    }

    if actions.iter().any(|a| a == recovery::PURGE_USER_DATA) && purge_user_data {
        let mut notes = Vec::new();
        match purge_codex_user_data(&mut notes).map_err(engine_err) {
            Ok(_) => {
                outcome.cleanup = StepOutcome::ok_detail("user data purged");
                messages.push("用户数据已清除".to_string());
            }
            Err(err) => {
                outcome.cleanup = StepOutcome::failed(err.to_string());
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

#[cfg(test)]
mod tests {
    use super::{
        bind_manifest_checksums, check_win_update_abort, detect_existing_windows_install_at_path,
        detect_managed_codex, outcome_from_portable_uninstall,
        portable_boundary_mutated_install_root, portable_fallback_needs_msix_cleanup,
        portable_install_result_message, record_windows_adoption, relaunch_configured_codex,
        retry_windows_ancillary_with_detector, should_relaunch_with_settings,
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
    fn retry_record_provenance_without_detected_install_keeps_retry_action() {
        let report = retry_windows_ancillary_with_detector(
            &[recovery::RECORD_PROVENANCE.to_string()],
            None,
            false,
            || WinInstallStatus {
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
    fn only_confirmed_chinese_relaunches_restore_the_renderer_connection() {
        let mut settings = AppSettings::new(String::new(), String::new());
        settings.locale = Some("zh-CN".into());
        let installation = codex_win_engine::InstalledWindowsCodex {
            path: "C:/Codex".into(),
            version: "26.12".into(),
            arch: None,
            source: "portable".into(),
            package_family_name: None,
            installed_at: None,
        };
        let requested = |running, settings: &AppSettings| {
            super::locale_relaunch(should_relaunch_with_settings(running, settings), settings, Some(&installation))
                != super::LocaleRelaunch::NotRequested
        };
        assert!(!requested(true, &settings));
        settings.locale_compatibility = true;
        assert!(!requested(false, &settings));
        assert!(requested(true, &settings));
        settings.locale = None;
        settings.codex_launch_environment = "EXAMPLE=1".into();
        assert!(!requested(true, &settings));
    }

    #[test]
    fn launch_environment_reopen_requires_previous_running_and_nonempty_config() {
        let mut settings = AppSettings::new(String::new(), String::new());
        assert!(!should_relaunch_with_settings(true, &settings));
        settings.codex_launch_environment = "HTTP_PROXY=http://127.0.0.1:7890".into();
        assert!(!should_relaunch_with_settings(false, &settings));
        assert!(should_relaunch_with_settings(true, &settings));
        let mut outcome = OperationOutcome::full_success("present", Some("managed"));
        assert!(!relaunch_configured_codex(
            &settings,
            None,
            None,
            &mut outcome
        ));
        assert!(outcome.primary_ok);
        assert_eq!(outcome.app_state, "present");
        assert_eq!(outcome.warnings.len(), 1);
        assert!(!outcome.warnings[0].contains("127.0.0.1"));
    }
}
