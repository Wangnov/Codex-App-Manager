use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app_version::read_codex_app_version_from_install_root;
use crate::capability::WinCapabilityReport;
#[cfg(windows)]
use crate::capability::{CapabilityCheck, CapabilityState};
use crate::limits::MAX_TEXT_BYTES;
use crate::msix::parse_appx_manifest_xml;
use crate::network::{
    is_schannel_revocation_check_failure, NetworkConfig, SchannelRevocationCheck,
};
use crate::process::{
    curl_exe, hidden_command, run_capturing, LivenessResult, RunLimits, PORTABLE_LIVENESS_WINDOW,
    PORTABLE_STARTUP_WINDOW,
};
#[cfg(windows)]
use crate::process::{
    RunError, TimeoutKind, MSIX_ACTIVATION_WINDOW_SECS, MSIX_LIVENESS_WINDOW_SECS,
};
use crate::EngineError;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledWindowsCodex {
    pub path: String,
    /// Human-facing Codex app version read from app.asar/package.json when available.
    /// Falls back to the Windows package version if the app payload is unreadable.
    pub version: String,
    pub arch: Option<String>,
    /// "msix" | "portable"
    pub source: String,
    pub package_family_name: Option<String>,
    /// Install-dir / executable mtime as Unix seconds — when this build landed
    /// on disk. Surfaced as the "installed" date (Windows has no Sparkle feed).
    #[serde(default)]
    pub installed_at: Option<u64>,
}

#[derive(Clone, Copy, Default)]
pub struct LaunchOptions<'a> {
    pub disable_codex_self_updates: bool,
    /// Start Electron's loopback DevTools endpoint for renderer theme injection.
    /// `None` preserves the ordinary launch path.
    pub remote_debugging_port: Option<u16>,
    pub additional_arguments: &'a str,
    pub additional_environment: &'a str,
}

pub const MAX_LAUNCH_ENVIRONMENT_BYTES: usize = 16 * 1024;

/// Variables owned by the Manager itself; case-insensitively reserved so user
/// entries cannot fight the portable launcher or self-update policy.
pub const MANAGER_MANAGED_ENV_NAMES: &[&str] = &[
    "CODEX_CLI_PATH",
    "CODEX_HOME",
    "CODEX_SPARKLE_ENABLED",
    "CODEX_WINDOWS_REGISTERED_CORE",
];

/// Windows core path/profile variables and cross-runtime code-injection or
/// dynamic-library hijacking variables that must never be overridden here.
/// Proxy and TLS certificate variables (HTTP_PROXY, HTTPS_PROXY, ALL_PROXY,
/// NO_PROXY, NODE_EXTRA_CA_CERTS, SSL_CERT_FILE, etc.) stay allowed.
pub const BLOCKED_LAUNCH_ENV_NAMES: &[&str] = &[
    // Windows core system, path, shell, and profile directories
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "HOMEDRIVE",
    "HOMEPATH",
    "ALLUSERSPROFILE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMW6432",
    "PSMODULEPATH",
    "__COMPAT_LAYER",
    // Electron and Node.js code-injection, integrity-bypass, or TLS-disable variables
    "ELECTRON_RUN_AS_NODE",
    "ELECTRON_NO_ASAR",
    "ELECTRON_FORCE_IS_PACKAGED",
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_TLS_REJECT_UNAUTHORIZED",
    // Dynamic library, OpenSSL, .NET profiler, and shell startup hijacking
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "OPENSSL_CONF",
    "OPENSSL_ENGINES",
    "OPENSSL_MODULES",
    "COR_ENABLE_PROFILING",
    "COR_PROFILER",
    "COR_PROFILER_PATH",
    "COR_PROFILER_PATH_32",
    "COR_PROFILER_PATH_64",
    "CORECLR_ENABLE_PROFILING",
    "CORECLR_PROFILER",
    "CORECLR_PROFILER_PATH",
    "CORECLR_PROFILER_PATH_32",
    "CORECLR_PROFILER_PATH_64",
    "DOTNET_STARTUP_HOOKS",
    "BASH_ENV",
];

pub fn parse_launch_environment(input: &str) -> Result<BTreeMap<String, String>, EngineError> {
    if input.len() > MAX_LAUNCH_ENVIRONMENT_BYTES {
        return Err(EngineError::Io(format!(
            "Codex 启动环境变量总长度不能超过 {MAX_LAUNCH_ENVIRONMENT_BYTES} 字节"
        )));
    }
    let mut values = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let row = index + 1;
        let invalid = || EngineError::Io(format!("Codex 启动环境变量第 {row} 行应为名称=值"));
        if line
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        {
            return Err(invalid());
        }
        if line.trim().is_empty() {
            continue;
        }
        let (name, value) = line.split_once('=').ok_or_else(invalid)?;
        let mut bytes = name.bytes();
        if !bytes
            .next()
            .is_some_and(|ch| ch == b'_' || ch.is_ascii_alphabetic())
            || !bytes.all(|ch| ch == b'_' || ch.is_ascii_alphanumeric())
        {
            return Err(invalid());
        }
        let canonical = name.to_ascii_uppercase();
        if MANAGER_MANAGED_ENV_NAMES.contains(&canonical.as_str()) {
            return Err(EngineError::Io(format!(
                "Codex 启动环境变量第 {row} 行由管理器管理"
            )));
        }
        if BLOCKED_LAUNCH_ENV_NAMES.contains(&canonical.as_str()) {
            return Err(EngineError::Io(format!(
                "Codex 启动环境变量第 {row} 行的系统或安全受限变量不允许覆盖"
            )));
        }
        if !seen.insert(canonical) {
            return Err(EngineError::Io(format!(
                "Codex 启动环境变量第 {row} 行名称重复（不区分大小写）"
            )));
        }
        if value.trim().is_empty() {
            return Err(EngineError::Io(format!(
                "Codex 启动环境变量第 {row} 行的值不能为空"
            )));
        }
        values.insert(name.to_string(), value.to_string());
    }
    Ok(values)
}

pub fn validate_launch_arguments(arguments: &str) -> Result<(), EngineError> {
    // No shell is involved. Keep quoting and backslashes verbatim for Windows.
    if arguments.encode_utf16().count() > 16_384 || arguments.chars().any(|ch| ch.is_control()) {
        return Err(EngineError::Io(
            "Codex 启动参数不能包含换行或控制字符，且不能超过 16384 个字符".into(),
        ));
    }
    Ok(())
}

pub(crate) fn apply_launch_arguments(
    command: &mut std::process::Command,
    arguments: &str,
) -> Result<(), EngineError> {
    validate_launch_arguments(arguments)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if !arguments.is_empty() {
            command.raw_arg(arguments);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        if !arguments.is_empty() {
            return Err(EngineError::Io(
                "Windows launch arguments are unavailable on this platform".into(),
            ));
        }
    }
    Ok(())
}

const CODEX_SELF_UPDATE_ENV_KEY: &str = "CODEX_SPARKLE_ENABLED";
const CODEX_SELF_UPDATE_ENV_DISABLED: &str = "false";

fn apply_configured_launch_environment(
    command: &mut std::process::Command,
    environment: &BTreeMap<String, String>,
    disable_self_updates: bool,
) {
    command.envs(environment);
    if disable_self_updates {
        command.env(CODEX_SELF_UPDATE_ENV_KEY, CODEX_SELF_UPDATE_ENV_DISABLED);
    } else {
        // The Manager can inherit an earlier value from Explorer.
        command.env_remove(CODEX_SELF_UPDATE_ENV_KEY);
    }
}

fn remote_debugging_arguments(port: u16) -> [String; 2] {
    [
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--remote-debugging-port={port}"),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg(any(windows, test))]
struct RegisteredMsixApp {
    package_family_name: String,
    app_id: String,
}

#[cfg(any(windows, test))]
fn registered_msix_aumid(json: &str, expected_family: &str) -> Result<String, EngineError> {
    let entry: RegisteredMsixApp = serde_json::from_str(json)
        .map_err(|e| EngineError::Io(format!("parse registered MSIX app entry: {e}")))?;
    if !entry
        .package_family_name
        .eq_ignore_ascii_case(expected_family)
    {
        return Err(EngineError::Io(format!(
            "registered MSIX package family changed: expected {expected_family}, got {}",
            entry.package_family_name
        )));
    }
    let app_id = entry.app_id.trim();
    if app_id.is_empty() {
        return Err(EngineError::Io(
            "registered MSIX app entry has no application id".to_string(),
        ));
    }
    Ok(format!("{}!{app_id}", entry.package_family_name))
}

#[cfg(any(windows, test))]
fn registered_msix_launch_alias(value: &serde_json::Value) -> Result<&'static str, EngineError> {
    const ALIAS: &str = "chatgpt-desktop.exe";
    if value
        .get("launchAlias")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|alias| alias.eq_ignore_ascii_case(ALIAS))
    {
        return Ok(ALIAS);
    }
    Err(EngineError::Io(
        "已注册的 Codex MSIX 缺少桌面启动别名，无法带启动环境变量打开".into(),
    ))
}

/// Desktop relaunch decisions must ignore standalone Skydive and its CLI.
/// The update close gate still accounts for all processes under the root.
pub fn codex_desktop_running_for_root(root: &Path) -> Result<bool, EngineError> {
    crate::windows_process::codex_gui_running_for_root(root)
}

#[cfg(windows)]
pub fn close_desktop_for_root(timeout_secs: u64, root: &Path) -> Result<(), EngineError> {
    crate::windows_process::close_desktop_for_root(timeout_secs, root)
}

pub fn codex_session_running_for_root(root: &Path) -> Result<bool, EngineError> {
    crate::windows_process::codex_session_running_for_root(root)
}

pub fn ensure_fresh_codex_launch(root: &Path) -> Result<(), EngineError> {
    if codex_session_running_for_root(root)? {
        return Err(EngineError::Io(
            "请完全退出 Codex（包括托盘进程），然后从管理器重新启动".into(),
        ));
    }
    Ok(())
}

/// Filesystem mtime of `path` as Unix seconds, best-effort (None if unreadable).
fn path_mtime_secs(path: &str) -> Option<u64> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn prefer_codex_app_version(mut codex: InstalledWindowsCodex) -> InstalledWindowsCodex {
    if let Some(version) = read_codex_app_version_from_install_root(Path::new(&codex.path)) {
        codex.version = version;
    }
    codex
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsixSideloadReport {
    pub success: bool,
    pub message: String,
    pub installed: Option<InstalledWindowsCodex>,
    pub fallback_recommended: bool,
    pub raw_error: Option<String>,
}

impl MsixSideloadReport {
    pub fn requires_admin(&self) -> bool {
        !self.success
            && [Some(self.message.as_str()), self.raw_error.as_deref()]
                .into_iter()
                .flatten()
                .any(|text| text.to_ascii_lowercase().contains("0x80073d28"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsixRemoveReport {
    pub success: bool,
    pub message: String,
    pub raw_error: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Post-install sanity check for a sideloaded MSIX. `Add-AppxPackage` returning
/// success only means the cmdlet did not throw — on a stripped Windows (no
/// Store / App Installer, missing framework packages) the package can register
/// yet fail to launch, which is exactly the failure users hit. We verify the
/// package is registered, its Status is Ok, the app entry (AUMID) resolves,
/// every declared framework dependency is present, **and** a real shell
/// activation opens a stable main window without a startup error dialog. When
/// these fail the caller verifies a portable fallback before removing the MSIX.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsixHealthReport {
    pub healthy: bool,
    /// Whether the health probe actually ran and the `healthy` verdict reflects
    /// real checks. `false` means the probe could not run (e.g. PowerShell
    /// missing) — not a clean bill of health that was observed.
    pub verified: bool,
    pub package_registered: bool,
    /// Raw `Get-AppxPackage` Status string (e.g. "Ok", "Modified").
    pub status: String,
    pub status_ok: bool,
    /// The app entry (AUMID) could be resolved from the package manifest.
    pub aumid_resolved: bool,
    /// Declared framework dependencies that are NOT installed on this machine —
    /// the usual reason an MSIX installs but won't launch on a stripped Windows.
    pub missing_dependencies: Vec<String>,
    /// Shell activation succeeded and the main window under the package install
    /// location stayed ready without a startup dialog for the settling window.
    #[serde(default)]
    pub activation_ok: bool,
    /// Machine-stable failure class for UI / fallback routing. Empty when healthy.
    /// Values: `not-registered` | `status-bad` | `aumid-unresolved` |
    /// `missing-dependencies` | `activation-failed` | `immediate-exit` |
    /// `timeout` | `probe-failed` | `policy` | `cleanup-failed` |
    /// `startup-dialog` | `main-window-timeout`.
    #[serde(default)]
    pub failure_kind: String,
    /// Human-facing reason when unhealthy; empty when healthy.
    pub reason: String,
}

/// Stable failure-kind strings shared with the frontend and notes.
pub mod msix_failure {
    pub const NOT_REGISTERED: &str = "not-registered";
    pub const STATUS_BAD: &str = "status-bad";
    pub const AUMID_UNRESOLVED: &str = "aumid-unresolved";
    pub const MISSING_DEPENDENCIES: &str = "missing-dependencies";
    pub const ACTIVATION_FAILED: &str = "activation-failed";
    pub const IMMEDIATE_EXIT: &str = "immediate-exit";
    pub const TIMEOUT: &str = "timeout";
    pub const PROBE_FAILED: &str = "probe-failed";
    pub const POLICY: &str = "policy";
    pub const CLEANUP_FAILED: &str = "cleanup-failed";
    pub const STARTUP_DIALOG: &str = "startup-dialog";
    pub const MAIN_WINDOW_TIMEOUT: &str = "main-window-timeout";
}

/// Result of the framework-dependency PRE-check run BEFORE attempting an MSIX
/// sideload. On a stripped / China / Store-disabled Windows, `Add-AppxPackage`
/// cannot auto-acquire missing framework packages (VCLibs, WindowsAppRuntime,
/// UI.Xaml, NET.Native), so a sideload that needs an absent framework is doomed:
/// it either errors outright or registers a package that won't launch. When a
/// required framework is missing we proactively route to the portable build
/// instead of burning a failed install attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsixDependencyPrecheck {
    /// Whether the pre-check could actually evaluate framework presence. False
    /// when the manifest could not be read or the `Get-AppxPackage` probe could
    /// not run — in that case we do NOT block the sideload on an unknown signal.
    pub checked: bool,
    /// True when every required framework dependency is present (or none are
    /// declared). When false, `missing_frameworks` lists what is absent.
    pub frameworks_ok: bool,
    /// Framework packages the manifest requires that are NOT installed.
    pub missing_frameworks: Vec<String>,
    /// Human-facing reason; empty when `frameworks_ok` and there is nothing to say.
    pub reason: String,
}

impl MsixDependencyPrecheck {
    /// The pre-check has positively determined a required framework is missing,
    /// so the sideload should be skipped in favor of the portable build.
    pub fn should_route_portable(&self) -> bool {
        self.checked && !self.frameworks_ok && !self.missing_frameworks.is_empty()
    }
}

pub fn fetch_text(url: &str) -> Result<String, EngineError> {
    fetch_text_with_network(url, &NetworkConfig::system())
}

fn fetch_text_output(
    url: &str,
    network: &NetworkConfig,
    revocation_check: SchannelRevocationCheck,
) -> Result<std::process::Output, EngineError> {
    let max_text = MAX_TEXT_BYTES.to_string();
    let mut command = hidden_command(curl_exe());
    network.apply_to_command_with_schannel_revocation(&mut command, revocation_check);
    if crate::github_rate_limit::is_github_api(url) {
        command.arg("--include");
    }
    command.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "20",
        "--max-time",
        "60",
        "--max-filesize",
        &max_text,
        url,
    ]);
    // curl's own --max-time is the primary budget; the outer deadline is a
    // backstop that also kills a hung curl that ignored max-time.
    run_capturing(
        command,
        RunLimits::total(std::time::Duration::from_secs(75)),
        None,
    )
    .map_err(|e| EngineError::Io(format!("curl: {}", e.message())))
}

const TEXT_FETCH_RETRY_DELAYS_MS: [u64; 2] = [250, 750];

pub fn fetch_text_with_network(url: &str, network: &NetworkConfig) -> Result<String, EngineError> {
    fetch_text_with_output(url, network, fetch_text_output)
}

fn fetch_text_with_output(
    url: &str,
    network: &NetworkConfig,
    fetch_output: impl FnMut(
        &str,
        &NetworkConfig,
        SchannelRevocationCheck,
    ) -> Result<std::process::Output, EngineError>,
) -> Result<String, EngineError> {
    fetch_text_with_output_and_sleep(url, network, fetch_output, std::thread::sleep)
}

fn fetch_text_with_output_and_sleep(
    url: &str,
    network: &NetworkConfig,
    mut fetch_output: impl FnMut(
        &str,
        &NetworkConfig,
        SchannelRevocationCheck,
    ) -> Result<std::process::Output, EngineError>,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<String, EngineError> {
    let github_api = crate::github_rate_limit::is_github_api(url);
    let route = github_api.then(|| network.curl_proxy_args());
    if let Some(deadline) = route
        .as_ref()
        .and_then(|args| crate::github_rate_limit::blocked_until(args))
    {
        return Err(EngineError::Io(crate::github_rate_limit::message(deadline)));
    }
    let source = url_host(url);
    log::debug!("fetch Windows text source={source}");

    let mut revocation = SchannelRevocationCheck::Strict;
    let total_attempts = TEXT_FETCH_RETRY_DELAYS_MS.len() + 1;
    let mut attempt = 1usize;
    let output = loop {
        let mut current = fetch_output(url, network, revocation)?;
        let should_retry_without_revocation = {
            let stderr = String::from_utf8_lossy(&current.stderr);
            revocation == SchannelRevocationCheck::Strict
                && !current.status.success()
                && is_schannel_revocation_check_failure(current.status.code(), stderr.as_ref())
        };
        if should_retry_without_revocation {
            log::warn!(
                "Windows curl Schannel revocation check failed; retrying with --ssl-no-revoke source={source}"
            );
            revocation = SchannelRevocationCheck::Disabled;
            current = fetch_output(url, network, revocation)?;
        }

        if github_api {
            if let Some(response) = crate::github_rate_limit::response(&current.stdout) {
                if let Some(deadline) = response.retry_at(crate::github_rate_limit::unix_now()) {
                    crate::github_rate_limit::remember(route.unwrap_or_default(), deadline);
                    return Err(EngineError::Io(crate::github_rate_limit::message(deadline)));
                }
                current.stdout = response.body.to_vec();
            } else if current.status.success() {
                return Err(EngineError::Io(
                    "invalid GitHub API response headers".to_string(),
                ));
            }
        }

        if current.status.success() {
            break current;
        }

        let exit_code = current.status.code();
        if let Some(delay_ms) = is_transient_curl_exit(exit_code)
            .then(|| TEXT_FETCH_RETRY_DELAYS_MS.get(attempt - 1).copied())
            .flatten()
        {
            log::warn!(
                "transient Windows text fetch failure attempt={attempt}/{total_attempts} source={source} exit={exit_code:?}; retrying_in_ms={delay_ms}"
            );
            sleep(std::time::Duration::from_millis(delay_ms));
            attempt += 1;
            continue;
        }

        let err = EngineError::Io(curl_failure_message(
            url,
            exit_code,
            &String::from_utf8_lossy(&current.stderr),
            network,
        ));
        log::warn!("fetch Windows text failed source={source} error={err}");
        return Err(err);
    };

    if output.stdout.len() > MAX_TEXT_BYTES as usize {
        let err = EngineError::Io(format!("text response exceeded {MAX_TEXT_BYTES} bytes"));
        log::warn!("fetch Windows text failed source={source} error={err}");
        return Err(err);
    }

    let text = String::from_utf8(output.stdout).map_err(|e| EngineError::Io(e.to_string()))?;
    let bytes = text.len();
    log::debug!("fetch Windows text completed source={source} bytes={bytes}");
    Ok(text)
}

fn curl_failure_message(
    url: &str,
    exit_code: Option<i32>,
    stderr: &str,
    network: &NetworkConfig,
) -> String {
    let base = format!(
        "curl failed for host={} exit={}: stderr='{}'",
        url_host(url),
        exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_string()),
        stderr.trim(),
    );
    // Append the proxy diagnostic only for connectivity failures — pasting it
    // onto write / disk / HTTP errors (e.g. exit 23) only misleads.
    if is_connectivity_exit(exit_code) {
        format!("{base}; {}", proxy_env_summary(network))
    } else {
        base
    }
}

fn is_transient_curl_exit(exit_code: Option<i32>) -> bool {
    matches!(exit_code, Some(6 | 7 | 18 | 28 | 35 | 52 | 55 | 56))
}

fn is_connectivity_exit(exit_code: Option<i32>) -> bool {
    matches!(
        exit_code,
        Some(
            5 | 6
                | 7
                | 18
                | 28
                | 35
                | 52
                | 53
                | 54
                | 55
                | 56
                | 58
                | 59
                | 60
                | 67
                | 77
                | 80
                | 82
                | 83
                | 91
        )
    )
}

fn url_host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
}

fn proxy_env_summary(network: &NetworkConfig) -> String {
    let vars = ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY"];
    let configured = vars
        .iter()
        .filter(|name| std::env::var_os(name).is_some())
        .copied()
        .collect::<Vec<_>>();
    let env = if configured.is_empty() {
        "no curl proxy environment variables set".to_string()
    } else {
        format!(
            "curl proxy environment variables set: {}",
            configured.join(", ")
        )
    };
    format!("{env}; proxy mode: {}", network.proxy_summary())
}

pub fn detect_installed_codex(portable_root: &Path) -> Option<InstalledWindowsCodex> {
    detect_msix_install().or_else(|| detect_portable_install(portable_root))
}

#[cfg(any(windows, test))]
fn parse_registered_msix_package_full_name(output: &str) -> Result<Option<String>, EngineError> {
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(None);
    }
    let value: String = serde_json::from_str(trimmed)
        .map_err(|e| EngineError::Io(format!("parse registered MSIX package full name: {e}")))?;
    let value = value.trim();
    Ok((!value.is_empty()).then(|| value.to_string()))
}

/// Exact PackageFullName of the currently registered Codex MSIX. Historical
/// policy recovery compares this signed-package identity with the durable target
/// recorded immediately before Add-AppxPackage, rather than guessing from the
/// human-facing app version inside app.asar.
#[cfg(windows)]
pub fn registered_msix_package_full_name() -> Result<Option<String>, EngineError> {
    let script = format!(
        r#"
$p = Get-AppxPackage -Name {name} -ErrorAction Stop |
  Sort-Object -Property Version -Descending |
  Select-Object -First 1
if ($null -eq $p) {{
  'null'
}} else {{
  [string]$p.PackageFullName | ConvertTo-Json -Compress
}}
"#,
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY),
    );
    let output = run_powershell_json(&script)?;
    parse_registered_msix_package_full_name(&output)
}

#[cfg(not(windows))]
pub fn registered_msix_package_full_name() -> Result<Option<String>, EngineError> {
    Ok(None)
}

#[cfg(windows)]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(windows)]
fn ps_nullable(value: Option<&str>) -> String {
    value.map(ps_quote).unwrap_or_else(|| "$null".to_string())
}

#[cfg(windows)]
fn powershell_exe() -> PathBuf {
    std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .map(|windir| {
            windir
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|path| path.exists())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

/// Typed PowerShell runner failure so callers can branch on timeout without
/// string-matching human messages.
#[cfg(windows)]
#[derive(Debug)]
enum PowerShellRunError {
    Timeout(TimeoutKind),
    Other(String),
}

#[cfg(windows)]
impl PowerShellRunError {
    fn message(&self) -> String {
        match self {
            Self::Timeout(TimeoutKind::Total) => {
                "powershell: process exceeded total deadline".to_string()
            }
            Self::Timeout(TimeoutKind::Stall) => {
                "powershell: process made no progress within stall timeout".to_string()
            }
            Self::Other(msg) => msg.clone(),
        }
    }

    fn into_capability(self) -> EngineError {
        EngineError::Capability(self.message())
    }

    fn into_install(self) -> EngineError {
        EngineError::Install(self.message())
    }
}

#[cfg(windows)]
fn run_powershell_json(script: &str) -> Result<String, EngineError> {
    run_powershell_json_with_limits(script, RunLimits::probe()).map_err(|e| e.into_capability())
}

#[cfg(windows)]
fn run_powershell_json_with_limits(
    script: &str,
    limits: RunLimits,
) -> Result<String, PowerShellRunError> {
    let mut command = hidden_command(powershell_exe());
    // Windows PowerShell otherwise writes the inherited/OEM console encoding.
    // CLM may forbid changing Console.OutputEncoding; keep that environment
    // supported and decode its code page below instead of corrupting Chinese.
    let script = format!(
        "try {{ [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) }} catch {{ }}\n{script}"
    );
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    let output = run_capturing(command, limits, None).map_err(|e| match e {
        RunError::Timeout { kind, .. } => PowerShellRunError::Timeout(kind),
        other => PowerShellRunError::Other(format!("powershell: {}", other.message())),
    })?;
    if !output.status.success() {
        return Err(PowerShellRunError::Other(format!(
            "powershell failed: {}",
            decode_powershell_output(&output.stderr)?.trim()
        )));
    }
    Ok(decode_powershell_output(&output.stdout)?.trim().to_string())
}

#[cfg(windows)]
fn decode_powershell_output(bytes: &[u8]) -> Result<String, PowerShellRunError> {
    use windows_sys::Win32::{Globalization::GetOEMCP, System::Console::GetConsoleOutputCP};
    let console_cp = unsafe { GetConsoleOutputCP() };
    let code_page = if console_cp == 0 {
        unsafe { GetOEMCP() }
    } else {
        console_cp
    };
    decode_powershell_bytes(bytes, code_page).map_err(PowerShellRunError::Other)
}

#[cfg(windows)]
fn decode_powershell_bytes(bytes: &[u8], code_page: u32) -> Result<String, String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, MB_ERR_INVALID_CHARS};
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.trim_start_matches('\u{feff}').to_string());
    }
    let len = i32::try_from(bytes.len()).map_err(|_| "PowerShell output too large")?;
    let required = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    if required == 0 {
        return Err("PowerShell output has an unsupported encoding".to_string());
    }
    let mut wide = vec![0; required as usize];
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            required,
        )
    };
    if written != required {
        return Err("Could not decode PowerShell output".to_string());
    }
    String::from_utf16(&wide).map_err(|_| "Invalid UTF-16 in PowerShell output".to_string())
}

// Plain hashtables keep the same JSON contract as PSCustomObject without using
// a type conversion that PowerShell ConstrainedLanguage rejects.
#[cfg(windows)]
const INSTALLED_MSIX_OBJECT: &str = r#"@{
  path = [string]$p.InstallLocation
  version = [string]$p.Version
  arch = $null
  source = 'msix'
  packageFamilyName = [string]$p.PackageFamilyName
}"#;

#[cfg(windows)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfflineAppxConflictReport {
    active: bool,
    activity_id: Option<String>,
    file_id: Option<String>,
    message: String,
}

#[cfg(windows)]
fn parse_offline_appx_conflict_probe(
    result: Result<String, PowerShellRunError>,
) -> Option<OfflineAppxConflictReport> {
    let json = match result {
        Ok(json) => json,
        Err(err) => {
            log::warn!(
                "offline AppX conflict probe unavailable; proceeding with verified local MSIX error={}",
                err.message()
            );
            return None;
        }
    };
    match serde_json::from_str(&json) {
        Ok(report) => Some(report),
        Err(err) => {
            log::warn!(
                "offline AppX conflict probe returned invalid JSON; proceeding with verified local MSIX error={err}"
            );
            None
        }
    }
}

#[cfg(windows)]
fn validated_delivery_optimization_file_id(value: Option<String>) -> String {
    let value = value.unwrap_or_default();
    if value.is_empty()
        || ((40..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return value;
    }
    // The AppX event names this field `Path`; builds may emit an actual path or
    // URI instead of a Delivery Optimization FileId. Cache cleanup is optional,
    // so ignore an untrusted shape without blocking the verified local MSIX.
    log::warn!(
        "AppX conflict event had a non-FileId Path payload; skipping Delivery Optimization cache cleanup"
    );
    String::new()
}

#[cfg(windows)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElevatedRecoveryLaunchReport {
    started: bool,
    exit_code: i32,
    error: String,
}

#[cfg(windows)]
struct OfflineAppxRestoreGuard {
    signal: Option<PathBuf>,
}

#[cfg(windows)]
const OFFLINE_APPX_RESTORE_WATCHDOG_SECS: u64 = 10 * 60;

/// Leave enough time before the unelevated launcher's hard deadline for the
/// elevated watchdog to terminate a wedged recovery helper and restart the
/// services it paused. This deadline is absolute, so time spent on the UAC
/// prompt cannot create a detached five-minute recovery window of its own.
#[cfg(windows)]
const OFFLINE_APPX_RECOVERY_CLEANUP_MARGIN_SECS: u64 = 60;

#[cfg(windows)]
impl Drop for OfflineAppxRestoreGuard {
    fn drop(&mut self) {
        if let Some(path) = self.signal.take() {
            if let Err(err) = std::fs::write(&path, b"restore") {
                log::error!(
                    "signal Windows update service restoration failed path={} error={err}",
                    path.display()
                );
            } else {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    let _ = std::fs::remove_file(path);
                });
            }
        }
    }
}

#[cfg(windows)]
fn detect_offline_appx_conflict_script(package_moniker: &str) -> String {
    format!(
        r#"
$ErrorActionPreference = 'Stop'
$TargetMoniker = {package_moniker}
$DeploymentLog = 'Microsoft-Windows-AppXDeploymentServer/Operational'

function Get-ActiveWindowsUpdateDeployment {{
  try {{
    $starts = @(Get-WinEvent -FilterHashtable @{{
      LogName = $DeploymentLog
      Id = 10002
      StartTime = (Get-Date).AddDays(-7)
    }} -ErrorAction Stop)
    foreach ($event in $starts) {{
      $xml = [xml]$event.ToXml()
      $moniker = @($xml.Event.EventData.Data |
        Where-Object {{ $_.Name -eq 'MainPackageMoniker' }} |
        Select-Object -First 1)
      if ($moniker.Count -eq 0 -or [string]$moniker[0].'#text' -ne $TargetMoniker) {{ continue }}
      $activityId = $event.ActivityId.ToString('B')
      $related = @(Get-WinEvent -LogName $DeploymentLog -FilterXPath "*[System[Correlation[@ActivityID='$activityId']]]" -ErrorAction Stop)
      # 400 with Opcode=2 (Stop) is the provider's successful-completion
      # record. 401/404 are failed-completion records; 603 is the start record.
      $terminal = @($related | Where-Object {{
        ([int]$_.Id -eq 400 -and [int]$_.Opcode -eq 2) -or
        (401, 404 -contains [int]$_.Id)
      }})
      if ($terminal.Count -gt 0) {{ continue }}
      $wuStart = @($related | Where-Object {{ [int]$_.Id -eq 603 }} | Select-Object -First 1)
      if ($wuStart.Count -eq 0) {{ continue }}
      $wuXml = [xml]$wuStart[0].ToXml()
      $operation = [string](@($wuXml.Event.EventData.Data | Where-Object {{ $_.Name -eq 'DeploymentOperation' }} | Select-Object -First 1)[0].'#text')
      $caller = [string](@($wuXml.Event.EventData.Data | Where-Object {{ $_.Name -eq 'CallingProcess' }} | Select-Object -First 1)[0].'#text')
      $owner = [string]$wuXml.Event.System.Security.UserID
      if ($operation -ne '4' -or $caller -notmatch '(^|,)wuauserv($|,)' -or $owner -ne 'S-1-5-18') {{ continue }}
      $pathData = @($wuXml.Event.EventData.Data | Where-Object {{ $_.Name -eq 'Path' }} | Select-Object -First 1)
      $fileId = if ($pathData.Count -gt 0) {{ [string]$pathData[0].'#text' }} else {{ '' }}
      return @{{ activityId = $activityId; fileId = $fileId }}
    }}
  }} catch {{
    return $null
  }}
  return $null
}}

$activeDeployment = Get-ActiveWindowsUpdateDeployment
if ($null -eq $activeDeployment) {{
  @{{ active = $false; activityId = $null; fileId = $null; message = 'No conflicting SYSTEM Windows Update deployment' }} |
    ConvertTo-Json -Compress -Depth 3
  exit 0
}}
@{{
  active = $true
  activityId = [string]$activeDeployment.activityId
  fileId = [string]$activeDeployment.fileId
  message = 'SYSTEM Windows Update owns an active stage operation for the exact target package'
}} | ConvertTo-Json -Compress -Depth 3
"#,
        package_moniker = ps_quote(package_moniker),
    )
}

#[cfg(windows)]
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(TABLE[(first >> 2) as usize] as char);
        encoded.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            TABLE[(third & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    encoded
}

#[cfg(windows)]
pub(crate) fn encode_powershell_command(script: &str) -> String {
    let bytes = script
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect::<Vec<_>>();
    base64_encode(&bytes)
}

/// Builds the narrowly scoped elevated recovery as an inline command. No
/// executable script is written to a user-writable directory; temporary paths
/// are one-way state markers shared with the elevated watchdogs.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)] // Explicit fields are interpolated into a fixed recovery script.
fn offline_appx_recovery_script(
    package_moniker: &str,
    activity_id: &str,
    file_id: &str,
    restore_signal: &Path,
    recovery_started_signal: &Path,
    recovery_done_signal: &Path,
    recovery_timed_out_signal: &Path,
    recovery_deadline_unix_ms: u64,
) -> String {
    format!(
        r#"
$ErrorActionPreference = 'Stop'
$DeploymentLog = 'Microsoft-Windows-AppXDeploymentServer/Operational'
$TargetMoniker = {package_moniker}
$ActivityId = {activity_id}
$FileId = {file_id}
$RestoreSignal = {restore_signal}
$RecoveryStartedSignal = {recovery_started_signal}
$RecoveryDoneSignal = {recovery_done_signal}
$RecoveryTimedOutSignal = {recovery_timed_out_signal}
$RecoveryDeadlineUnixMs = [int64]{recovery_deadline_unix_ms}
$stopped = @()

# This marker is written before any service/process mutation. The unelevated
# caller uses it to distinguish a harmless UAC/launcher timeout from an
# elevated helper whose outcome must be treated as ambiguous.
Set-Content -LiteralPath $RecoveryStartedSignal -Value 'started' -Force -ErrorAction Stop

function Restore-PausedServices([string]$Names) {{
  foreach ($name in @($Names -split ',' | Where-Object {{ -not [string]::IsNullOrWhiteSpace($_) }})) {{
    try {{ Start-Service -Name $name -ErrorAction Stop }} catch {{}}
  }}
}}

function Signal-RecoveryFinished {{
  Set-Content -LiteralPath $RecoveryDoneSignal -Value 'done' -Force -ErrorAction SilentlyContinue
}}

function Start-RecoveryDeadlineWatchdog([string]$Names) {{
  $helperPid = [uint32]$PID
  $helperStarted = (Get-Process -Id $helperPid -ErrorAction Stop).StartTime.ToFileTimeUtc()
  $escapedServices = $Names.Replace("'", "''")
  $escapedSignal = $RecoveryDoneSignal.Replace("'", "''")
  $escapedTimedOutSignal = $RecoveryTimedOutSignal.Replace("'", "''")
  $deadlineTemplate = @'
$ErrorActionPreference = 'SilentlyContinue'
$deadline = [DateTimeOffset]::FromUnixTimeMilliseconds(__DEADLINE__).UtcDateTime
$signal = '__SIGNAL__'
while (-not (Test-Path -LiteralPath $signal) -and [DateTime]::UtcNow -lt $deadline) {{ Start-Sleep -Seconds 1 }}
if (Test-Path -LiteralPath $signal) {{ Remove-Item -LiteralPath $signal -Force -ErrorAction SilentlyContinue; exit 0 }}
$timedOutSignal = '__TIMED_OUT_SIGNAL__'
$null = New-Item -ItemType File -Path $timedOutSignal -Force -ErrorAction SilentlyContinue
$helper = Get-Process -Id __HELPER_PID__ -ErrorAction SilentlyContinue
if ($null -ne $helper -and $helper.StartTime.ToFileTimeUtc() -eq [int64]__HELPER_STARTED__) {{ Stop-Process -Id __HELPER_PID__ -Force -ErrorAction SilentlyContinue }}
foreach ($name in @('__SERVICES__' -split ',' | Where-Object {{ -not [string]::IsNullOrWhiteSpace($_) }})) {{ Start-Service -Name $name -ErrorAction SilentlyContinue }}
'@
  $deadlineScript = $deadlineTemplate.Replace('__DEADLINE__', [string]$RecoveryDeadlineUnixMs).Replace('__SIGNAL__', $escapedSignal).Replace('__TIMED_OUT_SIGNAL__', $escapedTimedOutSignal).Replace('__HELPER_PID__', [string]$helperPid).Replace('__HELPER_STARTED__', [string]$helperStarted).Replace('__SERVICES__', $escapedServices)
  $encodedDeadline = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($deadlineScript))
  Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList ('-NoProfile -NonInteractive -EncodedCommand ' + $encodedDeadline) -WindowStyle Hidden -ErrorAction Stop | Out-Null
}}

function Start-RestoreWatchdog([string]$Names) {{
  $escapedServices = $Names.Replace("'", "''")
  $escapedSignal = $RestoreSignal.Replace("'", "''")
  $restoreTemplate = @'
$ErrorActionPreference = 'SilentlyContinue'
$deadline = (Get-Date).AddSeconds({restore_watchdog_secs})
$signal = '__SIGNAL__'
while (-not (Test-Path -LiteralPath $signal) -and (Get-Date) -lt $deadline) {{ Start-Sleep -Seconds 1 }}
foreach ($name in @('__SERVICES__' -split ',' | Where-Object {{ -not [string]::IsNullOrWhiteSpace($_) }})) {{ Start-Service -Name $name -ErrorAction SilentlyContinue }}
'@
  $restoreScript = $restoreTemplate.Replace('__SIGNAL__', $escapedSignal).Replace('__SERVICES__', $escapedServices)
  $encodedRestore = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($restoreScript))
  Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList ('-NoProfile -NonInteractive -EncodedCommand ' + $encodedRestore) -WindowStyle Hidden -ErrorAction Stop | Out-Null
}}

try {{
  # Arm restoration before the first service/process mutation. If this elevated
  # helper itself hangs, the independent elevated watchdog still restores every
  # service that was running when recovery began.
  foreach ($name in @('InstallService', 'wuauserv', 'DoSvc', 'AppXSvc', 'ClipSVC')) {{
    $service = Get-Service -Name $name -ErrorAction SilentlyContinue
    if ($null -ne $service -and $service.Status -eq 'Running' -and $stopped -notcontains $name) {{
      $stopped += $name
    }}
  }}
  if ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -ge $RecoveryDeadlineUnixMs) {{
    throw 'Offline AppX recovery deadline expired before mutation began'
  }}
  Start-RecoveryDeadlineWatchdog ($stopped -join ',')
  Start-RestoreWatchdog ($stopped -join ',')

  $related = @(Get-WinEvent -LogName $DeploymentLog -FilterXPath "*[System[Correlation[@ActivityID='$ActivityId']]]" -ErrorAction Stop)
  # Accept event 400 only when its ETW opcode is Stop. This avoids treating a
  # differently shaped provider event as completion while preserving the
  # documented success record emitted by AppXDeploymentServer.
  $terminal = @($related | Where-Object {{
    ([int]$_.Id -eq 400 -and [int]$_.Opcode -eq 2) -or
    (401, 404 -contains [int]$_.Id)
  }})
  if ($terminal.Count -gt 0) {{
    Signal-RecoveryFinished
    exit 0
  }}
  $packageStart = @($related | Where-Object {{ [int]$_.Id -eq 10002 }} | Select-Object -First 1)
  $wuStart = @($related | Where-Object {{ [int]$_.Id -eq 603 }} | Select-Object -First 1)
  if ($packageStart.Count -eq 0 -or $wuStart.Count -eq 0) {{ throw 'AppX activity no longer has the expected start events' }}
  $packageXml = [xml]$packageStart[0].ToXml()
  $wuXml = [xml]$wuStart[0].ToXml()
  $moniker = [string](@($packageXml.Event.EventData.Data | Where-Object {{ $_.Name -eq 'MainPackageMoniker' }} | Select-Object -First 1)[0].'#text')
  $operation = [string](@($wuXml.Event.EventData.Data | Where-Object {{ $_.Name -eq 'DeploymentOperation' }} | Select-Object -First 1)[0].'#text')
  $caller = [string](@($wuXml.Event.EventData.Data | Where-Object {{ $_.Name -eq 'CallingProcess' }} | Select-Object -First 1)[0].'#text')
  $owner = [string]$wuXml.Event.System.Security.UserID
  if ($moniker -ne $TargetMoniker -or $operation -ne '4' -or $caller -notmatch '(^|,)wuauserv($|,)' -or $owner -ne 'S-1-5-18') {{
    throw 'Refusing to reset an AppX activity that is not the exact SYSTEM Windows Update stage operation'
  }}

  foreach ($name in @('InstallService', 'wuauserv')) {{
    $service = Get-Service -Name $name -ErrorAction SilentlyContinue
    if ($null -ne $service -and $service.Status -eq 'Running') {{
      Stop-Service -Name $name -Force -ErrorAction Stop
    }}
  }}

  if (-not [string]::IsNullOrWhiteSpace($FileId)) {{
    $delivery = @()
    if ($null -ne (Get-Command Get-DeliveryOptimizationStatus -ErrorAction SilentlyContinue)) {{
      $delivery = @(Get-DeliveryOptimizationStatus -ErrorAction SilentlyContinue |
        Where-Object {{ $_.FileId -eq $FileId }} | Select-Object -First 1)
    }}
    if ($delivery.Count -gt 0 -and [string]$delivery[0].PredefinedCallerApplication -ne 'WU Client Download') {{
      throw 'Refusing to clear a Delivery Optimization entry not owned by Windows Update'
    }}
    if ($delivery.Count -gt 0 -and $null -ne (Get-Command Delete-DeliveryOptimizationCache -ErrorAction SilentlyContinue)) {{
      try {{ Delete-DeliveryOptimizationCache -FileId $FileId -Force -ErrorAction Stop }} catch {{}}
    }}
  }}

  $deliveryService = Get-Service -Name DoSvc -ErrorAction SilentlyContinue
  if ($null -ne $deliveryService -and $deliveryService.Status -eq 'Running') {{
    Stop-Service -Name DoSvc -Force -ErrorAction Stop
  }}

  $appx = Get-CimInstance Win32_Service -Filter "Name='AppXSvc'" -ErrorAction Stop
  if ($null -ne $appx -and [uint32]$appx.ProcessId -ne 0) {{
    $hosted = @(Get-CimInstance Win32_Service -Filter ("ProcessId=" + [uint32]$appx.ProcessId) -ErrorAction Stop |
      Where-Object {{ $_.State -eq 'Running' }})
    $unexpected = @($hosted | Where-Object {{ @('AppXSvc', 'ClipSVC') -notcontains [string]$_.Name }})
    if ($unexpected.Count -gt 0 -or @($hosted | Where-Object {{ [string]$_.Name -eq 'AppXSvc' }}).Count -ne 1) {{
      throw 'Refusing to terminate an AppX service host containing unrelated services'
    }}
    $cohostedServices = @($hosted | Where-Object {{ [string]$_.Name -ne 'AppXSvc' }})
    foreach ($cohosted in $cohostedServices) {{
      if ($stopped -notcontains [string]$cohosted.Name) {{ $stopped += [string]$cohosted.Name }}
    }}
    if ($cohostedServices.Count -gt 0) {{
      Start-RestoreWatchdog ((@($cohostedServices | ForEach-Object {{ [string]$_.Name }})) -join ',')
    }}
    Stop-Process -Id ([uint32]$appx.ProcessId) -Force -ErrorAction Stop
    Start-Sleep -Milliseconds 500
  }}
  Start-Service -Name AppXSvc -ErrorAction SilentlyContinue
  Signal-RecoveryFinished
  exit 0
}} catch {{
  Restore-PausedServices ($stopped -join ',')
  Signal-RecoveryFinished
  exit 1
}}
"#,
        package_moniker = ps_quote(package_moniker),
        activity_id = ps_quote(activity_id),
        file_id = ps_quote(file_id),
        restore_signal = ps_quote(&restore_signal.to_string_lossy()),
        recovery_started_signal = ps_quote(&recovery_started_signal.to_string_lossy()),
        recovery_done_signal = ps_quote(&recovery_done_signal.to_string_lossy()),
        recovery_timed_out_signal = ps_quote(&recovery_timed_out_signal.to_string_lossy()),
        recovery_deadline_unix_ms = recovery_deadline_unix_ms,
        restore_watchdog_secs = OFFLINE_APPX_RESTORE_WATCHDOG_SECS,
    )
}

#[cfg(windows)]
fn launch_elevated_recovery(script: &str) -> Result<ElevatedRecoveryLaunchReport, EngineError> {
    let arguments = format!(
        "-NoProfile -NonInteractive -EncodedCommand {}",
        encode_powershell_command(script)
    );
    let launcher = format!(
        r#"
$ErrorActionPreference = 'Stop'
try {{
  $process = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -Verb RunAs -ArgumentList {arguments} -WindowStyle Hidden -Wait -PassThru -ErrorAction Stop
  @{{ started = $true; exitCode = [int]$process.ExitCode; error = '' }} | ConvertTo-Json -Compress
}} catch {{
  @{{ started = $false; exitCode = -1; error = [string]$_.Exception.Message }} | ConvertTo-Json -Compress
}}
"#,
        arguments = ps_quote(&arguments),
    );
    let json =
        run_powershell_json_with_limits(&launcher, RunLimits::appx_recovery()).map_err(|e| {
            EngineError::Install(format!(
                "run administrator-approved offline AppX recovery: {}",
                e.message()
            ))
        })?;
    serde_json::from_str(&json)
        .map_err(|e| EngineError::Install(format!("parse elevated AppX recovery result: {e}")))
}

#[cfg(windows)]
fn prepare_offline_appx_install(
    package_moniker: &str,
    recovery_outcome_ambiguous: &mut dyn FnMut(),
) -> Result<OfflineAppxRestoreGuard, EngineError> {
    let detection = detect_offline_appx_conflict_script(package_moniker);
    let Some(conflict) = parse_offline_appx_conflict_probe(run_powershell_json_with_limits(
        &detection,
        RunLimits::probe(),
    )) else {
        // This probe only decides whether an exact SYSTEM transaction needs to
        // be released. It must never become a prerequisite for trying the
        // already-downloaded, already-verified local package.
        return Ok(OfflineAppxRestoreGuard { signal: None });
    };
    log::info!(
        "offline AppX conflict active={} message={}",
        conflict.active,
        conflict.message
    );
    if !conflict.active {
        return Ok(OfflineAppxRestoreGuard { signal: None });
    }

    let activity_id = conflict.activity_id.ok_or_else(|| {
        EngineError::Install("SYSTEM AppX conflict had no activity id".to_string())
    })?;
    let activity_uuid = activity_id.trim_matches(['{', '}']);
    uuid::Uuid::parse_str(activity_uuid).map_err(|_| {
        EngineError::Install("SYSTEM AppX conflict had an invalid activity id".to_string())
    })?;
    let file_id = validated_delivery_optimization_file_id(conflict.file_id);

    let base = std::env::temp_dir().join(format!(
        "codex-offline-appx-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let restore_signal = base.with_extension("restore");
    let recovery_started_signal = base.with_extension("recovery-started");
    let recovery_done_signal = base.with_extension("recovery-done");
    let recovery_timed_out_signal = base.with_extension("recovery-timed-out");
    let recovery_deadline = std::time::SystemTime::now()
        + (crate::process::APPX_RECOVERY_TIMEOUT
            - std::time::Duration::from_secs(OFFLINE_APPX_RECOVERY_CLEANUP_MARGIN_SECS));
    let recovery_deadline_unix_ms = recovery_deadline
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| EngineError::Install(format!("compute AppX recovery deadline: {e}")))?
        .as_millis() as u64;
    let recovery = offline_appx_recovery_script(
        package_moniker,
        &activity_id,
        &file_id,
        &restore_signal,
        &recovery_started_signal,
        &recovery_done_signal,
        &recovery_timed_out_signal,
        recovery_deadline_unix_ms,
    );
    let launched = match launch_elevated_recovery(&recovery) {
        Ok(launched) => launched,
        Err(err) => {
            // The unelevated launcher cannot directly terminate a process that
            // has crossed the UAC boundary. The elevated absolute-deadline
            // watchdog will stop it, while this marker prevents the operation
            // from being classified as a clean, immediately retryable failure.
            if recovery_started_signal.exists() {
                recovery_outcome_ambiguous();
            }
            let _ = std::fs::remove_file(&recovery_started_signal);
            let _ = std::fs::remove_file(&recovery_timed_out_signal);
            return Err(err);
        }
    };
    if recovery_timed_out_signal.exists() {
        recovery_outcome_ambiguous();
    }
    let _ = std::fs::remove_file(&recovery_started_signal);
    let _ = std::fs::remove_file(&recovery_timed_out_signal);
    if !launched.started {
        let _ = std::fs::remove_file(&recovery_done_signal);
        // An exact active SYSTEM transaction is not evidence that MSIX is
        // unsupported. Returning a failed sideload report here would make the
        // app route to portable, violating the mirror-first contract. Keep the
        // verified staged package and expose a retryable permission failure.
        return Err(EngineError::Install(format!(
            "Windows Update owns this Codex deployment; administrator approval is required to release only that transaction. The verified local MSIX remains staged; retry and approve the prompt: {}",
            launched.error
        )));
    }
    if launched.exit_code != 0 {
        let _ = std::fs::remove_file(&restore_signal);
        return Err(EngineError::Install(format!(
            "could not release the exact SYSTEM Windows Update deployment (exit {})",
            launched.exit_code
        )));
    }
    log::info!(
        "SYSTEM Windows Update deployment was released or had already completed; proceeding with verified local MSIX"
    );
    Ok(OfflineAppxRestoreGuard {
        signal: Some(restore_signal),
    })
}

#[cfg(windows)]
fn install_msix_script(path: &Path) -> String {
    format!(
        r#"
$ErrorActionPreference = 'Stop'
try {{
  $cmd = Get-Command Add-AppxPackage -ErrorAction Stop
  $args = @{{ ErrorAction = 'Stop' }}
  if ($cmd.Parameters.Keys -contains 'LiteralPath') {{
    $args['LiteralPath'] = {path}
  }} else {{
    $args['Path'] = {path}
  }}
  if ($cmd.Parameters.Keys -contains 'ForceUpdateFromAnyVersion') {{
    $args['ForceUpdateFromAnyVersion'] = $true
  }}
  if ($cmd.Parameters.Keys -contains 'ForceTargetApplicationShutdown') {{
    $args['ForceTargetApplicationShutdown'] = $true
  }} elseif ($cmd.Parameters.Keys -contains 'ForceApplicationShutdown') {{
    $args['ForceApplicationShutdown'] = $true
  }}
  Add-AppxPackage @args
  $p = Get-AppxPackage -Name {name} -ErrorAction SilentlyContinue |
    Sort-Object -Property Version -Descending |
    Select-Object -First 1
  @{{
    success = $true
    message = 'Add-AppxPackage succeeded'
    fallbackRecommended = $false
    rawError = $null
    installed = if ($null -ne $p) {{
      {installed_msix_object}
    }} else {{ $null }}
  }} | ConvertTo-Json -Compress -Depth 4
}} catch {{
  @{{
    success = $false
    message = [string]$_.Exception.Message
    fallbackRecommended = $true
    rawError = ('0x{{0:X8}} {{1}}' -f $_.Exception.HResult, [string]$_)
    installed = $null
  }} | ConvertTo-Json -Compress -Depth 4
}}
"#,
        path = ps_quote(&path.to_string_lossy()),
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY),
        installed_msix_object = INSTALLED_MSIX_OBJECT,
    )
}

#[cfg(windows)]
pub fn install_msix_sideload(
    path: &Path,
    package_moniker: &str,
) -> Result<MsixSideloadReport, EngineError> {
    let mut recovery_outcome_ambiguous = || {};
    let mut before_install = || Ok(());
    install_msix_sideload_with_observer(
        path,
        package_moniker,
        &mut recovery_outcome_ambiguous,
        &mut before_install,
    )
}

#[cfg(windows)]
pub fn install_msix_sideload_with_observer(
    path: &Path,
    package_moniker: &str,
    recovery_outcome_ambiguous: &mut dyn FnMut(),
    before_install: &mut dyn FnMut() -> Result<(), EngineError>,
) -> Result<MsixSideloadReport, EngineError> {
    let path_display = path.display();
    log::info!("MSIX sideload start path={path_display}");
    // The mirror package is already fully downloaded and verified. Never wait
    // for Microsoft to download the same package: if SYSTEM owns an exact
    // Windows Update Stage transaction, narrowly release it and immediately
    // submit our local MSIX. The guard restores any paused services on every
    // return path, including Add-AppxPackage timeout/failure.
    let _restore_guard = prepare_offline_appx_install(package_moniker, recovery_outcome_ambiguous)?;
    let script = install_msix_script(path);
    // Everything above is pre-package-mutation. An optional elevated recovery
    // may have paused services, but its own watchdog restores them. The app
    // records an ambiguous package outcome from this boundary onward,
    // immediately before the child that can invoke Add-AppxPackage is started.
    before_install()?;
    let json = run_powershell_json_with_limits(&script, RunLimits::install())
        .map_err(|e| EngineError::Install(format!("run Add-AppxPackage: {}", e.message())))?;
    let mut report: MsixSideloadReport = serde_json::from_str(&json)
        .map_err(|e| EngineError::Install(format!("parse Add-AppxPackage result: {e}")))?;
    if let Some(installed) = report.installed.take() {
        report.installed = Some(prefer_codex_app_version(installed));
    }
    if report.requires_admin() {
        report.fallback_recommended = false;
    }
    if report.success {
        let path_display = path.display();
        log::info!("MSIX sideload completed path={path_display}");
    } else {
        let path_display = path.display();
        let error = &report.message;
        log::error!("MSIX sideload failed path={path_display} error={error}");
    }
    Ok(report)
}

#[cfg(not(windows))]
pub fn install_msix_sideload(
    _path: &Path,
    _package_moniker: &str,
) -> Result<MsixSideloadReport, EngineError> {
    log::info!("MSIX sideload start path=unsupported-platform");
    log::error!("MSIX sideload failed error=unsupported-platform");
    Ok(MsixSideloadReport {
        success: false,
        message: "MSIX sideloading is only available on Windows".to_string(),
        installed: None,
        fallback_recommended: true,
        raw_error: None,
    })
}

#[cfg(not(windows))]
pub fn install_msix_sideload_with_observer(
    path: &Path,
    package_moniker: &str,
    _recovery_outcome_ambiguous: &mut dyn FnMut(),
    _before_install: &mut dyn FnMut() -> Result<(), EngineError>,
) -> Result<MsixSideloadReport, EngineError> {
    install_msix_sideload(path, package_moniker)
}

/// PRE-check, before sideloading, that every redistributable framework the
/// staged MSIX declares as a `PackageDependency` is already installed. Reads the
/// staged manifest's `PackageDependency` entries (same source the post-install
/// `verify_msix_health` inspects), filters to the framework packages, and asks
/// `Get-AppxPackage` whether each is present. A missing framework means the
/// sideload cannot succeed on this machine (no Store / App Installer to acquire
/// it), so the caller routes straight to the portable build.
///
/// This is intentionally conservative: if the manifest cannot be read or the
/// PowerShell probe cannot run, it returns `checked = false` and does NOT block
/// the sideload — the existing post-install health check + portable fallback
/// remain the backstop.
#[cfg(windows)]
pub fn precheck_msix_dependencies(path: &Path) -> MsixDependencyPrecheck {
    let frameworks = match crate::msix::read_msix_dependencies(path) {
        Ok(deps) => crate::msix::framework_dependencies(&deps),
        Err(err) => {
            log::warn!("MSIX dependency precheck could not read manifest error={err}");
            return MsixDependencyPrecheck {
                checked: false,
                frameworks_ok: true,
                missing_frameworks: vec![],
                reason: format!("could not read staged MSIX dependencies: {err}"),
            };
        }
    };

    if frameworks.is_empty() {
        log::info!("MSIX dependency precheck completed missing=[]");
        return MsixDependencyPrecheck {
            checked: true,
            frameworks_ok: true,
            missing_frameworks: vec![],
            reason: String::new(),
        };
    }

    let package_architecture = crate::msix::read_msix_identity(path)
        .ok()
        .map(|identity| identity.processor_architecture);
    let deps_literal = frameworks
        .iter()
        .map(|dep| {
            format!(
                "@{{ Name = {name}; Publisher = {publisher}; MinVersion = {min_version}; ProcessorArchitecture = {arch} }}",
                name = ps_quote(&dep.name),
                publisher = ps_nullable(dep.publisher.as_deref()),
                min_version = ps_nullable(dep.min_version.as_deref()),
                arch = ps_nullable(dep.processor_architecture.as_deref()),
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let package_arch_literal = ps_nullable(package_architecture.as_deref());
    let script = format!(
        r#"
	$ErrorActionPreference = 'SilentlyContinue'
	$deps = @({deps_literal})
	$mainArch = {package_arch_literal}
	$missing = @()
	function Convert-ToVersion($value) {{
	  try {{
	    $text = [string]$value
	    if ([string]::IsNullOrWhiteSpace($text)) {{ return $null }}
	    return [version]$text
	  }} catch {{
	    return $null
	  }}
	}}
	function Same-Publisher($package, [string]$publisher) {{
	  if ([string]::IsNullOrWhiteSpace($publisher)) {{ return $true }}
	  return [string]$package.Publisher -eq $publisher
	}}
	function Same-Architecture($package, [string]$required) {{
	  if ([string]::IsNullOrWhiteSpace($required) -or $required -eq 'neutral') {{ return $true }}
	  $arch = [string]$package.Architecture
	  return [string]::IsNullOrWhiteSpace($arch) -or $arch -eq 'Neutral' -or $arch -eq $required
	}}
	foreach ($d in $deps) {{
	  $name = [string]$d.Name
	  if ([string]::IsNullOrWhiteSpace($name)) {{ continue }}
	  $publisher = [string]$d.Publisher
	  $requiredArch = [string]$d.ProcessorArchitecture
	  if ([string]::IsNullOrWhiteSpace($requiredArch)) {{ $requiredArch = $mainArch }}
	  $candidates = @(Get-AppxPackage -Name $name -ErrorAction SilentlyContinue)
	  if ($candidates.Count -eq 0) {{
	    $missing += "$name not installed"
	    continue
	  }}
	  $publisherCandidates = @($candidates | Where-Object {{ Same-Publisher $_ $publisher }})
	  if ($candidates.Count -gt 0 -and $publisherCandidates.Count -eq 0) {{
	    $missing += "$name publisher $publisher not installed"
	    continue
	  }}
	  $archCandidates = @($publisherCandidates | Where-Object {{ Same-Architecture $_ $requiredArch }})
	  if ($publisherCandidates.Count -gt 0 -and $archCandidates.Count -eq 0) {{
	    $missing += "$name architecture $requiredArch not installed"
	    continue
	  }}
	  $depPkg = $archCandidates |
	    Sort-Object -Property @{{ Expression = {{ Convert-ToVersion $_.Version }}; Descending = $true }} |
	    Select-Object -First 1
	  if ($null -eq $depPkg) {{
	    $missing += "$name not installed"
	    continue
	  }}
	  $minText = [string]$d.MinVersion
	  $min = Convert-ToVersion $minText
	  $installedVersion = Convert-ToVersion $depPkg.Version
	  if ($null -ne $min -and $null -ne $installedVersion -and $installedVersion -lt $min) {{
	    $missing += "$name >= $minText required (installed $($depPkg.Version))"
	  }}
	}}
	@{{
	  missing = ($missing -join ', ')
	}} | ConvertTo-Json -Compress
	"#,
    );

    let parsed = run_powershell_json(&script)
        .ok()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());

    let Some(value) = parsed else {
        // Probe could not run — don't overturn the sideload on an unknown signal.
        return MsixDependencyPrecheck {
            checked: false,
            frameworks_ok: true,
            missing_frameworks: vec![],
            reason: "framework dependency probe could not run; proceeding with sideload"
                .to_string(),
        };
    };

    let missing_frameworks: Vec<String> = value
        .get("missing")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let frameworks_ok = missing_frameworks.is_empty();
    if !frameworks_ok {
        let missing = missing_frameworks.join(",");
        log::warn!("MSIX dependency precheck missing frameworks missing={missing}");
    }
    let reason = if frameworks_ok {
        String::new()
    } else {
        format!(
            "required framework packages are not installed: {}",
            missing_frameworks.join(", ")
        )
    };

    MsixDependencyPrecheck {
        checked: true,
        frameworks_ok,
        missing_frameworks,
        reason,
    }
}

#[cfg(not(windows))]
pub fn precheck_msix_dependencies(_path: &Path) -> MsixDependencyPrecheck {
    // Non-Windows builds never sideload, so there is nothing to pre-check. Report
    // checked = false / frameworks_ok = true so this can never block a path that
    // does not exist off Windows.
    MsixDependencyPrecheck {
        checked: false,
        frameworks_ok: true,
        missing_frameworks: vec![],
        reason: "MSIX dependency pre-checks are only meaningful on Windows".to_string(),
    }
}

#[cfg(windows)]
pub fn remove_msix_package() -> Result<MsixRemoveReport, EngineError> {
    remove_registered_msix(None)
}

/// A failed migration can undo only its own new registration. Never remove
/// another build if Windows Update or the Store raced the health check.
#[cfg(windows)]
pub fn remove_exact_msix_package(target: &str) -> Result<MsixRemoveReport, EngineError> {
    remove_registered_msix(Some(target))
}

#[cfg(not(windows))]
pub fn remove_exact_msix_package(_target: &str) -> Result<MsixRemoveReport, EngineError> {
    remove_msix_package()
}

#[cfg(windows)]
fn remove_registered_msix(target: Option<&str>) -> Result<MsixRemoveReport, EngineError> {
    let package = crate::OPENAI_PACKAGE_IDENTITY;
    log::info!("remove MSIX package package={package}");
    let script = format!(
        r#"
	$ErrorActionPreference = 'Stop'
	$script:notes = @()
	function Add-ResidualNotes {{
	  try {{
	    $allUsers = @(Get-AppxPackage -AllUsers -Name {name} -ErrorAction SilentlyContinue)
	    if ($allUsers.Count -gt 0) {{
	      $script:notes += 'MSIX package still exists for another user or elevated context: ' + (($allUsers | ForEach-Object {{ $_.PackageFullName }}) -join ', ')
	    }}
	  }} catch {{
	    $script:notes += 'Could not query all-user MSIX registrations: ' + [string]$_.Exception.Message
	  }}
	  try {{
	    $provisioned = @(Get-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue | Where-Object {{ $_.DisplayName -eq {name} }})
	    if ($provisioned.Count -gt 0) {{
	      $script:notes += 'Provisioned MSIX package remains and may be reinstalled for new users; remove it from an elevated shell with Remove-AppxProvisionedPackage if desired.'
	    }}
	  }} catch {{
	    $script:notes += 'Could not query provisioned MSIX packages: ' + [string]$_.Exception.Message
	  }}
	}}
	try {{
	  $expected = {expected}
	  $packages = @(Get-AppxPackage -Name {name} -ErrorAction Stop)
	  if ($expected -and $packages.Count -gt 0 -and
	      ($packages.Count -ne 1 -or $packages[0].PackageFullName -ne $expected)) {{
	    throw 'Registered Codex package changed before removal'
	  }}
	  if (-not $packages) {{
	    Add-ResidualNotes
	    @{{
	      success = $true
	      message = 'MSIX package was not installed'
	      rawError = $null
	      notes = $script:notes
	    }} | ConvertTo-Json -Compress
	    exit 0
	  }}
	  foreach ($p in $packages) {{
	    Remove-AppxPackage -Package $p.PackageFullName -ErrorAction Stop
	  }}
	  Add-ResidualNotes
	  @{{
	    success = $true
	    message = 'Remove-AppxPackage succeeded'
	    rawError = $null
	    notes = $script:notes
	  }} | ConvertTo-Json -Compress
	}} catch {{
	  @{{
	    success = $false
	    message = [string]$_.Exception.Message
	    rawError = [string]$_
	    notes = $script:notes
	  }} | ConvertTo-Json -Compress
	}}
"#,
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY),
        expected = ps_nullable(target),
    );
    let json = run_powershell_json_with_limits(&script, RunLimits::install())
        .map_err(|e| EngineError::Install(format!("run Remove-AppxPackage: {}", e.message())))?;
    let report: MsixRemoveReport = serde_json::from_str(&json)
        .map_err(|e| EngineError::Install(format!("parse Remove-AppxPackage result: {e}")))?;
    if report.success {
        let package = crate::OPENAI_PACKAGE_IDENTITY;
        log::info!("remove MSIX package completed package={package}");
    } else {
        let package = crate::OPENAI_PACKAGE_IDENTITY;
        let error = &report.message;
        log::error!("remove MSIX package failed package={package} error={error}");
    }
    Ok(report)
}

#[cfg(not(windows))]
pub fn remove_msix_package() -> Result<MsixRemoveReport, EngineError> {
    let package = crate::OPENAI_PACKAGE_IDENTITY;
    log::info!("remove MSIX package package={package}");
    Ok(MsixRemoveReport {
        success: false,
        message: "MSIX removal is only available on Windows".to_string(),
        raw_error: None,
        notes: vec![],
    })
}

/// Best-effort: close Codex processes belonging to the registered OpenAI.Codex
/// MSIX package (by InstallLocation). Used after an activation probe that may
/// have started the app, and before portable fallback / Remove-AppxPackage.
/// Failures are logged and swallowed — cleanup must not block fallback.
#[cfg(windows)]
pub fn close_msix_codex_processes(timeout_secs: u64) -> Result<(), EngineError> {
    let script = format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$pkg = Get-AppxPackage -Name {name} |
  Sort-Object -Property Version -Descending |
  Select-Object -First 1
if ($null -eq $pkg) {{ 'no-package'; exit 0 }}
$loc = [string]$pkg.InstallLocation
if ([string]::IsNullOrWhiteSpace($loc)) {{ 'no-location'; exit 0 }}
try {{ $loc = ([string](Convert-Path -LiteralPath $loc -ErrorAction Stop)).TrimEnd('\') }} catch {{}}
Write-Output $loc
"#,
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY)
    );
    let loc = match run_powershell_json_with_limits(&script, RunLimits::probe()) {
        Ok(s) => s.trim().to_string(),
        Err(err) => {
            log::warn!(
                "close MSIX Codex processes: could not resolve install location error={}",
                err.message()
            );
            return Ok(());
        }
    };
    if loc.is_empty() || loc == "no-package" || loc == "no-location" {
        return Ok(());
    }
    crate::portable::close_codex_gracefully_for_root(timeout_secs, Path::new(&loc))
}

#[cfg(not(windows))]
pub fn close_msix_codex_processes(_timeout_secs: u64) -> Result<(), EngineError> {
    Ok(())
}

#[cfg(windows)]
fn best_effort_close_msix_after_probe() {
    // Start-Process detaches from the PowerShell tree, so killing the probe on
    // timeout leaves Codex running. Always try to reap it before the caller
    // falls back / removes the package.
    if let Err(err) = close_msix_codex_processes(15) {
        log::warn!("best-effort MSIX process cleanup after probe failed error={err}");
    }
}

pub fn verify_msix_health() -> MsixHealthReport {
    verify_msix_health_with_options(false)
}

#[cfg(any(windows, test))]
#[derive(Debug)]
struct MsixStartupFailure {
    kind: &'static str,
    detail: String,
}

#[cfg(any(windows, test))]
fn finish_install_probe(
    startup: Result<(), MsixStartupFailure>,
    keep_running: bool,
    cleanup: impl FnOnce() -> Result<(), String>,
) -> Result<(), MsixStartupFailure> {
    // A live package without a stable window may still be warming up.
    if matches!(&startup, Err(f) if f.kind == msix_failure::MAIN_WINDOW_TIMEOUT) {
        return startup;
    }
    finish_msix_startup_probe(startup, keep_running, cleanup)
}

#[cfg(any(windows, test))]
fn finish_msix_startup_probe(
    startup: Result<(), MsixStartupFailure>,
    keep_running: bool,
    cleanup: impl FnOnce() -> Result<(), String>,
) -> Result<(), MsixStartupFailure> {
    if keep_running && startup.is_ok() {
        return startup;
    }
    match (startup, cleanup()) {
        (Ok(()), Err(detail)) => Err(MsixStartupFailure {
            kind: msix_failure::CLEANUP_FAILED,
            detail,
        }),
        (Err(mut failure), Err(cleanup)) => {
            failure
                .detail
                .push_str(&format!("; cleanup also failed: {cleanup}"));
            Err(failure)
        }
        (result, Ok(())) => result,
    }
}

#[cfg(windows)]
fn wait_for_msix_startup(root: &Path) -> Result<(), MsixStartupFailure> {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    let mut progress = crate::startup_window::StartupProgress::default();
    let mut saw_process = false;
    loop {
        let (running, window) =
            crate::windows_process::startup_window_for_root(root).map_err(|err| {
                MsixStartupFailure {
                    kind: msix_failure::PROBE_FAILED,
                    detail: err.to_string(),
                }
            })?;
        saw_process |= running;
        if progress
            .observe(
                started.elapsed(),
                &window,
                Duration::from_secs(MSIX_LIVENESS_WINDOW_SECS),
            )
            .map_err(|detail| MsixStartupFailure {
                kind: msix_failure::STARTUP_DIALOG,
                detail,
            })?
        {
            return Ok(());
        }
        if started.elapsed() >= Duration::from_secs(MSIX_ACTIVATION_WINDOW_SECS) {
            let (kind, detail) = if running {
                (
                    msix_failure::MAIN_WINDOW_TIMEOUT,
                    "Codex did not open a stable main window within 30 seconds",
                )
            } else if saw_process {
                (
                    msix_failure::IMMEDIATE_EXIT,
                    "package process started then exited before its main window was ready",
                )
            } else {
                (
                    msix_failure::ACTIVATION_FAILED,
                    "no process under install location after activation",
                )
            };
            return Err(MsixStartupFailure {
                kind,
                detail: detail.into(),
            });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(windows)]
fn msix_health_script() -> String {
    msix_health_script_with_activation(true)
}

#[cfg(windows)]
fn msix_health_script_with_activation(activate: bool) -> String {
    format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$pkg = Get-AppxPackage -Name {name} |
  Sort-Object -Property Version -Descending |
  Select-Object -First 1
if ($null -eq $pkg) {{
  @{{
    packageRegistered = $false
    statusOk = $false
    status = 'not-registered'
    aumidResolved = $false
    missingDependencies = ''
    activationOk = $false
    failureKind = 'not-registered'
    activationDetail = ''
  }} | ConvertTo-Json -Compress
  exit 0
}}
$statusStr = [string]$pkg.Status
$statusOk = ([string]::IsNullOrEmpty($statusStr) -or $statusStr -eq 'Ok')
$aumidResolved = $false
$missing = @()
$activationOk = $false
$failureKind = ''
$activationDetail = ''
$appId = ''
$installLoc = ''
function Convert-ToVersion($value) {{
  try {{
    $text = [string]$value
    if ([string]::IsNullOrWhiteSpace($text)) {{ return $null }}
    return [version]$text
  }} catch {{
    return $null
  }}
}}
function Same-Publisher($package, [string]$publisher) {{
  if ([string]::IsNullOrWhiteSpace($publisher)) {{ return $true }}
  return [string]$package.Publisher -eq $publisher
}}
function Same-Architecture($package, [string]$required) {{
  if ([string]::IsNullOrWhiteSpace($required) -or $required -eq 'neutral') {{ return $true }}
  $arch = [string]$package.Architecture
  return [string]::IsNullOrWhiteSpace($arch) -or $arch -eq 'Neutral' -or $arch -eq $required
}}
try {{
  $manifest = Get-AppxPackageManifest $pkg -ErrorAction Stop
  $app = $manifest.Package.Applications.Application
  if ($app -is [array]) {{ $app = $app[0] }}
  $appId = [string]$app.Id
  if (-not [string]::IsNullOrEmpty($appId)) {{ $aumidResolved = $true }}
  $mainArch = [string]$pkg.Architecture
  $deps = $manifest.Package.Dependencies.PackageDependency
  foreach ($d in @($deps)) {{
    if ($null -ne $d) {{
      $dn = [string]$d.Name
      if (-not [string]::IsNullOrEmpty($dn)) {{
        $depPublisher = [string]$d.Publisher
        $depMinText = [string]$d.MinVersion
        $depMin = Convert-ToVersion $depMinText
        $depArch = [string]$d.ProcessorArchitecture
        if ([string]::IsNullOrWhiteSpace($depArch)) {{ $depArch = $mainArch }}
        $candidates = @(Get-AppxPackage -Name $dn -ErrorAction SilentlyContinue |
          Where-Object {{ Same-Publisher $_ $depPublisher }})
        $archCandidates = @($candidates | Where-Object {{ Same-Architecture $_ $depArch }})
        if ($candidates.Count -gt 0 -and $archCandidates.Count -eq 0) {{
          $missing += "$dn architecture $depArch not installed"
          continue
        }}
        $depPkg = $archCandidates |
          Sort-Object -Property @{{ Expression = {{ Convert-ToVersion $_.Version }}; Descending = $true }} |
          Select-Object -First 1
        if ($null -eq $depPkg) {{
          $missing += "$dn not installed"
        }} else {{
          $installedVersion = Convert-ToVersion $depPkg.Version
          if ($null -ne $depMin -and $null -ne $installedVersion -and $installedVersion -lt $depMin) {{
            $missing += "$dn >= $depMinText required (installed $($depPkg.Version))"
          }}
        }}
      }}
    }}
  }}
}} catch {{}}

# Shell activation only submits the launch. Rust observes the actual package
# windows and performs bounded cleanup after this script returns.
if ($statusOk -and $aumidResolved -and $missing.Count -eq 0) {{
  $aumid = [string]$pkg.PackageFamilyName + '!' + $appId
  $installLoc = [string]$pkg.InstallLocation
  try {{
    if ({activate}) {{ Start-Process ("shell:AppsFolder\" + $aumid) -ErrorAction Stop | Out-Null }}
    $activationOk = $true
  }} catch {{
    $msg = [string]$_.Exception.Message
    $activationDetail = $msg
    if ($msg -match '0x80073|policy|denied|Access is denied|0x80070005|blocked') {{
      $failureKind = 'policy'
    }} else {{
      $failureKind = 'activation-failed'
    }}
  }}
}}

@{{
  packageRegistered = $true
  statusOk = $statusOk
  status = $statusStr
  aumidResolved = $aumidResolved
  missingDependencies = ($missing -join ', ')
  activationOk = $activationOk
  failureKind = $failureKind
  activationDetail = $activationDetail
  installLocation = $installLoc
}} | ConvertTo-Json -Compress
"#,
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY),
        activate = if activate { "$true" } else { "$false" },
    )
}

#[cfg(windows)]
pub fn verify_msix_health_with_options(keep_running: bool) -> MsixHealthReport {
    verify_msix_health_with_launch_arguments(keep_running, "")
}

#[cfg(windows)]
pub fn verify_msix_health_with_launch_arguments(
    keep_running: bool,
    arguments: &str,
) -> MsixHealthReport {
    log::info!("MSIX health check start");
    // Package queries and shell activation are bounded separately from native
    // window observation. A live error dialog must never count as readiness.
    let limits = RunLimits::probe();
    let script = if arguments.is_empty() {
        msix_health_script()
    } else {
        msix_health_script_with_activation(false)
    };

    let run_result = run_powershell_json_with_limits(&script, limits);
    let parsed = match &run_result {
        Ok(json) => serde_json::from_str::<serde_json::Value>(json).ok(),
        Err(PowerShellRunError::Timeout(kind)) => {
            log::info!("MSIX health check result healthy=false status=timeout kind={kind:?}");
            // Start-Process detaches; kill any process the timed-out probe left running.
            best_effort_close_msix_after_probe();
            return MsixHealthReport {
                healthy: false,
                verified: true,
                package_registered: true,
                status: "timeout".to_string(),
                status_ok: false,
                aumid_resolved: false,
                missing_dependencies: vec![],
                activation_ok: false,
                failure_kind: msix_failure::TIMEOUT.to_string(),
                reason: "health probe timed out; routed to portable fallback".to_string(),
            };
        }
        Err(_) => None,
    };

    let Some(mut value) = parsed else {
        // The health probe itself could not run. On managed/stripped Windows this
        // is exactly the situation where an MSIX can register but fail to launch,
        // so treat the verdict as degraded and let the caller fall back to the
        // portable build instead of silently keeping an unverifiable package.
        log::info!("MSIX health check result healthy=false status=probe-failed");
        best_effort_close_msix_after_probe();
        return MsixHealthReport {
            healthy: false,
            verified: false,
            package_registered: true,
            status: "probe-failed".to_string(),
            status_ok: false,
            aumid_resolved: false,
            missing_dependencies: vec![],
            activation_ok: false,
            failure_kind: msix_failure::PROBE_FAILED.to_string(),
            reason: "health probe could not run; routed to portable fallback".to_string(),
        };
    };

    if !arguments.is_empty() && value.get("activationOk").and_then(|v| v.as_bool()) == Some(true) {
        let activation = validate_launch_arguments(arguments).and_then(|_| {
            let installed = detect_msix_install()
                .ok_or_else(|| EngineError::Io("registered Codex package not found".into()))?;
            launch_msix_app_with_arguments(&installed, arguments, &BTreeMap::new(), false)
        });
        if let Err(error) = activation {
            value["activationOk"] = false.into();
            value["failureKind"] = msix_failure::ACTIVATION_FAILED.into();
            value["activationDetail"] = error.to_string().into();
        }
    }
    if value.get("activationOk").and_then(|v| v.as_bool()) == Some(true) {
        let root = value
            .get("installLocation")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if root.trim().is_empty() {
            value["activationOk"] = false.into();
            value["failureKind"] = msix_failure::PROBE_FAILED.into();
            value["activationDetail"] = "registered package has no install location".into();
            best_effort_close_msix_after_probe();
        } else {
            let root = PathBuf::from(root);
            let startup = wait_for_msix_startup(&root);
            let result = finish_install_probe(startup, keep_running, || {
                crate::windows_process::close_startup_gui_for_root(&root).map_err(|e| e.to_string())
            });
            if let Err(failure) = result {
                log::warn!(
                    "MSIX startup failed kind={} detail={}",
                    failure.kind,
                    failure.detail
                );
                value["activationOk"] = false.into();
                value["failureKind"] = failure.kind.into();
                value["activationDetail"] = failure.detail.into();
            }
        }
    } else if let Some(root) = value
        .get("installLocation")
        .and_then(|v| v.as_str())
        .filter(|root| !root.trim().is_empty())
    {
        // Start-Process can fail after partially activating an application.
        if let Err(err) = crate::windows_process::close_startup_gui_for_root(Path::new(root)) {
            log::warn!("MSIX failed activation cleanup: {err}");
        }
    }
    msix_health_from_probe(&value)
}

#[cfg(any(windows, test))]
fn msix_health_from_probe(value: &serde_json::Value) -> MsixHealthReport {
    let package_registered = value
        .get("packageRegistered")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let status_ok = value
        .get("statusOk")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let status = value
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let aumid_resolved = value
        .get("aumidResolved")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let missing_text = value
        .get("missingDependencies")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let missing_dependencies: Vec<String> = missing_text
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let activation_ok = value
        .get("activationOk")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let activation_detail = value
        .get("activationDetail")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let reported_kind = value
        .get("failureKind")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (healthy, failure_kind, reason) = if !package_registered {
        (
            false,
            msix_failure::NOT_REGISTERED.to_string(),
            "the package is not registered after install".to_string(),
        )
    } else if !status_ok {
        (
            false,
            msix_failure::STATUS_BAD.to_string(),
            format!("package status is {status}"),
        )
    } else if !aumid_resolved {
        (
            false,
            msix_failure::AUMID_UNRESOLVED.to_string(),
            "could not resolve the app entry (AUMID)".to_string(),
        )
    } else if !missing_dependencies.is_empty() {
        (
            false,
            msix_failure::MISSING_DEPENDENCIES.to_string(),
            format!(
                "missing framework dependencies: {}",
                missing_dependencies.join(", ")
            ),
        )
    } else if !activation_ok {
        let kind = if reported_kind.is_empty() {
            msix_failure::ACTIVATION_FAILED.to_string()
        } else {
            reported_kind
        };
        let reason = if activation_detail.is_empty() {
            "package failed real activation / liveness check".to_string()
        } else {
            format!("package activation failed: {activation_detail}")
        };
        (false, kind, reason)
    } else {
        (true, String::new(), String::new())
    };

    let report = MsixHealthReport {
        healthy,
        verified: failure_kind != msix_failure::MAIN_WINDOW_TIMEOUT,
        package_registered,
        status,
        status_ok,
        aumid_resolved,
        missing_dependencies,
        activation_ok,
        failure_kind,
        reason,
    };
    let healthy = report.healthy;
    let status = &report.status;
    let kind = &report.failure_kind;
    log::info!("MSIX health check result healthy={healthy} status={status} failure_kind={kind}");
    report
}

#[cfg(not(windows))]
pub fn verify_msix_health_with_launch_arguments(
    keep_running: bool,
    _arguments: &str,
) -> MsixHealthReport {
    verify_msix_health_with_options(keep_running)
}

#[cfg(not(windows))]
pub fn verify_msix_health_with_options(_keep_running: bool) -> MsixHealthReport {
    // Non-Windows builds never sideload, so there is nothing to verify; report
    // healthy so this can never be the thing that blocks a (non-existent) path,
    // but leave verified = false since no real check was performed.
    log::info!("MSIX health check start");
    log::info!("MSIX health check result healthy=true status=not-windows");
    MsixHealthReport {
        healthy: true,
        verified: false,
        package_registered: false,
        status: "not-windows".to_string(),
        status_ok: true,
        aumid_resolved: true,
        missing_dependencies: vec![],
        activation_ok: true,
        failure_kind: String::new(),
        reason: "MSIX health checks are only meaningful on Windows".to_string(),
    }
}

#[cfg(windows)]
fn detect_msix_script() -> String {
    format!(
        r#"
$p = Get-AppxPackage -Name {name} -ErrorAction SilentlyContinue |
  Sort-Object -Property Version -Descending |
  Select-Object -First 1
if ($null -ne $p) {{
  {installed_msix_object} | ConvertTo-Json -Compress
}}
"#,
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY),
        installed_msix_object = INSTALLED_MSIX_OBJECT,
    )
}

#[cfg(windows)]
fn detect_msix_install() -> Option<InstalledWindowsCodex> {
    let script = detect_msix_script();
    let json = run_powershell_json(&script).ok()?;
    if json.trim().is_empty() {
        return None;
    }
    let mut codex: InstalledWindowsCodex = serde_json::from_str(&json).ok()?;
    codex.installed_at = path_mtime_secs(&codex.path);
    Some(prefer_codex_app_version(codex))
}

#[cfg(not(windows))]
fn detect_msix_install() -> Option<InstalledWindowsCodex> {
    None
}

/// Registered MSIX payloads are read-only package storage, even when they have
/// the same executable/manifest layout as an extracted portable installation.
pub fn is_msix_package_path(path: &Path) -> bool {
    fn contains_windows_apps(path: &Path) -> bool {
        path.to_string_lossy()
            .split(['\\', '/'])
            .any(|component| component.eq_ignore_ascii_case("WindowsApps"))
    }
    contains_windows_apps(path)
        || path
            .canonicalize()
            .is_ok_and(|resolved| contains_windows_apps(&resolved))
}

pub fn detect_portable_install(portable_root: &Path) -> Option<InstalledWindowsCodex> {
    if is_msix_package_path(portable_root) {
        return None;
    }
    // Entry-exe aware (manifest-declared, ChatGPT.exe/Codex.exe fallback) so
    // both pre- and post-rebrand portable payloads are recognized.
    let exe = crate::portable::installed_app_exe(portable_root)?;
    // Identity gate: an entry executable alone is not product identity — a
    // ChatGPT Classic payload also ships a root-level ChatGPT.exe.
    //   - With a manifest present (our installer always writes one), it must
    //     declare exactly the Codex package identity; a foreign or unparseable
    //     manifest is never a Codex install.
    //   - Without a manifest (a user-unpacked `app/` dir or a legacy adopted
    //     root), fall back to the payload's package-level identity: the
    //     `name` in app.asar's package.json. MSIX-internal executables carry
    //     no embedded Authenticode (integrity lives in the package-level
    //     AppxSignature.p7x, which does not survive unpacking), so signature
    //     checks cannot recognize these roots — the asar marker can.
    let identity = match std::fs::read_to_string(portable_root.join("AppxManifest.xml")) {
        Ok(xml) => match parse_appx_manifest_xml(&xml) {
            Ok(identity) if identity.name == crate::OPENAI_PACKAGE_IDENTITY => Some(identity),
            Ok(identity) => {
                log::debug!(
                    "portable root at {} declares identity {} (expected {}); not a Codex install",
                    portable_root.display(),
                    identity.name,
                    crate::OPENAI_PACKAGE_IDENTITY
                );
                return None;
            }
            Err(err) => {
                log::debug!(
                    "portable root at {} has an unparseable AppxManifest.xml ({err}); not a Codex install",
                    portable_root.display()
                );
                return None;
            }
        },
        Err(_) => {
            let asar_name =
                crate::app_version::read_asar_package_name_from_install_root(portable_root);
            if asar_name.as_deref() != Some(crate::app_version::CODEX_ASAR_PACKAGE_NAME) {
                log::debug!(
                    "portable root at {} has no manifest and its app payload name is {:?} (expected {}); not a Codex install",
                    portable_root.display(),
                    asar_name,
                    crate::app_version::CODEX_ASAR_PACKAGE_NAME
                );
                return None;
            }
            None
        }
    };

    let installed = InstalledWindowsCodex {
        path: portable_root.to_string_lossy().into_owned(),
        version: identity
            .as_ref()
            .map(|identity| identity.version.clone())
            .unwrap_or_else(|| "0.0.0.0".to_string()),
        arch: identity
            .as_ref()
            .map(|identity| identity.processor_architecture.clone()),
        source: "portable".to_string(),
        package_family_name: None,
        installed_at: path_mtime_secs(&exe.to_string_lossy()),
    };
    let installed = prefer_codex_app_version(installed);
    let path = &installed.path;
    log::debug!("detected portable install path={path}");
    Some(installed)
}

/// Open the installed Codex: run the portable `Codex.exe`, or hand the MSIX
/// app's resolved AUMID to the Windows shell.
pub fn launch_codex(installed: &InstalledWindowsCodex) -> Result<(), EngineError> {
    launch_codex_with_options(installed, LaunchOptions::default())
}

pub fn launch_codex_with_options(
    installed: &InstalledWindowsCodex,
    options: LaunchOptions<'_>,
) -> Result<(), EngineError> {
    validate_launch_arguments(options.additional_arguments)?;
    let environment = parse_launch_environment(options.additional_environment)?;
    if installed.source == "portable" {
        launch_portable(
            installed,
            options,
            environment,
            || true,
            |_| Ok(|_: &std::process::Child| {}),
        )
        .map(drop)
    } else {
        if options.disable_codex_self_updates {
            log::debug!(
                "launching MSIX Codex with updater disabled via persisted user environment"
            );
        }
        let arguments = match options.remote_debugging_port {
            Some(port) => format!(
                "{} {}",
                remote_debugging_arguments(port).join(" "),
                options.additional_arguments
            ),
            None => options.additional_arguments.to_string(),
        };
        launch_msix_app_with_arguments(
            installed,
            &arguments,
            &environment,
            options.disable_codex_self_updates,
        )
    }
}

// Only a fresh launch can inherit private handles. Return the actual process
// handle, never a guessed PID after an activation or a self-relaunch.
pub(crate) fn launch_portable<F: FnOnce(&std::process::Child)>(
    installed: &InstalledWindowsCodex,
    options: LaunchOptions<'_>,
    environment: BTreeMap<String, String>,
    requested: impl Fn() -> bool,
    prepare: impl FnOnce(&mut std::process::Command) -> Result<F, EngineError>,
) -> Result<Option<std::process::Child>, EngineError> {
    let root = Path::new(&installed.path);
    if is_msix_package_path(root) {
        return Err(EngineError::Io(
                "MSIX package storage cannot be launched as a portable installation; re-check the installed Codex".to_string(),
            ));
    }
    let exe = crate::portable::installed_app_exe(root).ok_or_else(|| {
        EngineError::Io(format!(
            "no app entry executable (ChatGPT.exe / Codex.exe) in {}",
            root.display()
        ))
    })?;
    // CREATE_NO_WINDOW only suppresses a console flash; the GUI still shows.
    // Require a short liveness window so an immediate crash is reported as a
    // launch failure instead of a silent no-op.
    let check_request = || {
        requested()
            .then_some(())
            .ok_or_else(|| EngineError::Io("Manager cancelled the portable launch".into()))
    };
    check_request()?;
    crate::portable::repair_portable_launch_entry(root)?;
    let mut command = crate::portable::portable_launch_command(&exe)?;
    if environment.is_empty() && options.disable_codex_self_updates {
        command.env(CODEX_SELF_UPDATE_ENV_KEY, CODEX_SELF_UPDATE_ENV_DISABLED);
    }
    if let Some(port) = options.remote_debugging_port {
        command.args(remote_debugging_arguments(port));
    }
    let was_running = if environment.is_empty() {
        // Only an active GUI entry makes this a warm activation; background
        // sandbox services or CLI helpers must still follow cold self-relaunch
        // startup. Default to `true` on snapshot failure so cleanup never
        // closes an unknown existing user session.
        crate::windows_process::codex_gui_running_for_root(root).unwrap_or(true)
    } else {
        ensure_fresh_codex_launch(root)?;
        apply_configured_launch_environment(
            &mut command,
            &environment,
            options.disable_codex_self_updates,
        );
        false
    };
    let attached = (!was_running).then(|| prepare(&mut command)).transpose()?;
    apply_launch_arguments(&mut command, options.additional_arguments)?;
    check_request()?;
    match crate::process::spawn_and_observe_startup_for_root(
        command,
        (!was_running).then_some(root),
        PORTABLE_LIVENESS_WINDOW,
        PORTABLE_STARTUP_WINDOW,
        crate::app_version::requires_portable_cli(root),
        |child| {
            if let Some(attach) = attached {
                attach(child);
            }
        },
    ) {
        Ok(LivenessResult::Survived { child }) => Ok(Some(child)),
        Ok(LivenessResult::SurvivedReplacement) => Ok(None),
        Ok(LivenessResult::ExitedEarly { code })
            if portable_activation_succeeded(root, was_running, code) =>
        {
            Ok(None)
        }
        Ok(LivenessResult::ExitedEarly { code }) => Err(EngineError::Io(format!(
            "Codex exited immediately after launch (exit={})",
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string())
        ))),
        Err(err) => Err(EngineError::Io(format!("launch Codex: {}", err.message()))),
    }
}

fn portable_activation_succeeded(root: &Path, was_running: bool, code: Option<i32>) -> bool {
    if !was_running || code != Some(0) {
        return false;
    }
    #[cfg(windows)]
    {
        // A worker alone or a startup error dialog does not prove activation.
        crate::windows_process::startup_window_for_root(root)
            .is_ok_and(|(_, window)| window.ready && window.failure.is_none())
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        false
    }
}

#[cfg(windows)]
fn launch_msix_app_with_arguments(
    installed: &InstalledWindowsCodex,
    arguments: &str,
    environment: &BTreeMap<String, String>,
    disable_self_updates: bool,
) -> Result<(), EngineError> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        ApplicationActivationManager, IApplicationActivationManager, AO_NONE,
    };

    let family = installed.package_family_name.as_deref().ok_or_else(|| {
        EngineError::Io("MSIX Codex has no package family name for activation".to_string())
    })?;
    // Resolve through package registration instead of reading WindowsApps
    // directly; its ACL is not guaranteed to grant ordinary desktop apps
    // access to AppxManifest.xml.
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$pkg = Get-AppxPackage -Name {name} |
  Where-Object {{ $_.PackageFamilyName -eq {family} }} |
  Sort-Object -Property Version -Descending |
  Select-Object -First 1
if ($null -eq $pkg) {{ throw 'registered Codex package not found' }}
$app = (Get-AppxPackageManifest $pkg -ErrorAction Stop).Package.Applications.Application
if ($app -is [array]) {{ $app = $app[0] }}
$alias = $null
if ({resolve_alias}) {{
  $alias = $app.Extensions.Extension |
    Where-Object {{ $_.Category -eq 'windows.appExecutionAlias' -and -not $_.Executable }} |
    ForEach-Object {{ $_.AppExecutionAlias.ExecutionAlias }} |
    Where-Object Alias -eq 'chatgpt-desktop.exe' |
    Select-Object -First 1
}}
@{{
  packageFamilyName = [string]$pkg.PackageFamilyName
  appId = [string]$app.Id
  installLocation = [string]$pkg.InstallLocation
  launchAlias = [string]$alias.Alias
}} | ConvertTo-Json -Compress
"#,
        name = ps_quote(crate::OPENAI_PACKAGE_IDENTITY),
        family = ps_quote(family),
        resolve_alias = if environment.is_empty() {
            "$false"
        } else {
            "$true"
        },
    );
    let registered = run_powershell_json_with_limits(&script, RunLimits::probe())
        .map_err(|e| e.into_install())?;
    let aumid = HSTRING::from(registered_msix_aumid(&registered, family)?);
    // Follow registration if an external updater changed the version/path
    // since detection. Never accept a window from the stale install root.
    let value: serde_json::Value = serde_json::from_str(&registered)
        .map_err(|e| EngineError::Io(format!("parse registered MSIX install location: {e}")))?;
    let root = value
        .get("installLocation")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if root.trim().is_empty() {
        return Err(EngineError::Io(
            "registered MSIX package has no install location".into(),
        ));
    }
    let root = PathBuf::from(root);
    if !environment.is_empty() {
        ensure_fresh_codex_launch(&root)?;
        let alias = registered_msix_launch_alias(&value)?;
        let local = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| EngineError::Io("LOCALAPPDATA is unavailable".into()))?;
        // The per-package App Execution Alias preserves the MSIX identity.
        // Starting the EXE directly from WindowsApps does not.
        let launcher = PathBuf::from(local)
            .join("Microsoft")
            .join("WindowsApps")
            .join(family)
            .join(alias);
        let mut command = hidden_command(&launcher);
        command.current_dir(&root);
        apply_configured_launch_environment(&mut command, environment, disable_self_updates);
        apply_launch_arguments(&mut command, arguments)?;
        let mut child = command
            .spawn()
            .map_err(|e| EngineError::Io(format!("使用 MSIX 启动别名打开 Codex 失败: {e}")))?;
        return finish_configured_msix_launch(&root, &mut child, wait_for_msix_startup(&root));
    }
    let arguments = HSTRING::from(arguments);

    // Blocking launch calls run on a pool thread whose COM apartment is
    // normally uninitialized. If the host initialized it differently already,
    // RPC_E_CHANGED_MODE is safe to tolerate: COM is still available there.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if initialized.is_err() && initialized != RPC_E_CHANGED_MODE {
        return Err(EngineError::Io(format!(
            "initialize COM for MSIX activation: {initialized:?}"
        )));
    }
    let uninitialize = initialized.is_ok();
    let outcome = (|| unsafe {
        let manager: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER).map_err(
                |e| EngineError::Io(format!("create application activation manager: {e}")),
            )?;
        let pid = manager
            .ActivateApplication(&aumid, &arguments, AO_NONE)
            .map_err(|e| EngineError::Io(format!("activate MSIX Codex with arguments: {e}")))?;
        log::debug!("activated MSIX Codex pid={pid}");
        Ok(())
    })();
    if uninitialize {
        unsafe { CoUninitialize() };
    }
    outcome?;
    wait_for_msix_startup(&root).map_err(|failure| {
        log::warn!("MSIX launch failed kind={} detail={}", failure.kind, failure.detail);
        EngineError::Io(format!(
            "MSIX Codex failed to start ({}): {}. Reinstall this version in Codex App Manager to verify startup and automatically try the portable fallback. If that also fails, copy diagnostics for further investigation.",
            failure.kind, failure.detail
        ))
    })
}

#[cfg(windows)]
fn finish_configured_msix_launch(
    root: &Path,
    child: &mut std::process::Child,
    startup: Result<(), MsixStartupFailure>,
) -> Result<(), EngineError> {
    finish_msix_startup_probe(startup, true, || {
        crate::process::terminate_tree(child);
        Ok(())
    })
    .map_err(|failure| {
        EngineError::Io(format!(
            "带启动环境变量打开 Codex 失败 ({}): {}",
            failure.kind, failure.detail,
        ))
    })?;
    if let Some(status) = child
        .try_wait()
        .map_err(|e| EngineError::Io(e.to_string()))?
    {
        // Electron can relaunch under a new PID. Recheck the package after
        // the original child exits in case the stable window disappeared.
        if status.success() {
            let (gui_running, window) = crate::windows_process::gui_startup_window_for_root(root)?;
            if gui_running && window.ready && window.failure.is_none() {
                return Ok(());
            }
        }
        return Err(EngineError::Io(format!(
            "带启动环境变量的 Codex 进程已退出 ({status})"
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
fn launch_msix_app_with_arguments(
    _installed: &InstalledWindowsCodex,
    _arguments: &str,
    _environment: &BTreeMap<String, String>,
    _disable_self_updates: bool,
) -> Result<(), EngineError> {
    Err(EngineError::Io(
        "MSIX launch with arguments is only available on Windows".to_string(),
    ))
}

#[cfg(windows)]
const CAPABILITY_PROBE_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$languageMode = [string]$ExecutionContext.SessionState.LanguageMode
$isConstrained = $languageMode -eq 'ConstrainedLanguage'
$add = Get-Command Add-AppxPackage -ErrorAction SilentlyContinue
$svc = Get-Service AppXSvc -ErrorAction SilentlyContinue
$appInstaller = Get-AppxPackage -Name Microsoft.DesktopAppInstaller -ErrorAction SilentlyContinue |
  Select-Object -First 1

$policy = $null
$policySource = ''
foreach ($p in @(
  'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Appx',
  'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock'
)) {
  try {
    $value = (Get-ItemProperty -Path $p -Name AllowAllTrustedApps -ErrorAction Stop).AllowAllTrustedApps
    $policy = [int]$value
    $policySource = $p
    break
  } catch {}
}

$meteredKnown = $false
$metered = $null
$costType = ''
if (-not $isConstrained) {
  try {
    $profile = [Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]::GetInternetConnectionProfile()
    if ($null -ne $profile) {
      $cost = $profile.GetConnectionCost()
      $meteredKnown = $true
      $costType = [string]$cost.NetworkCostType
      $metered = [bool]($cost.NetworkCostType -ne 'Unrestricted' -or $cost.Roaming -or $cost.OverDataLimit)
    }
  } catch {}
}

$msixDeploymentKnown = $false
$msixDeploymentOk = $false
$msixDeploymentError = ''
if ($isConstrained) {
  $msixDeploymentError = 'PackageManager probe skipped in ConstrainedLanguage'
} else {
  try {
    $pm = New-Object -TypeName Windows.Management.Deployment.PackageManager -ErrorAction Stop
    $msixDeploymentKnown = $true
    $msixDeploymentOk = ($null -ne $pm)
  } catch {
    $msixDeploymentKnown = $true
    $msixDeploymentOk = $false
    $hr = 0
    try { $hr = [int]$_.Exception.HResult } catch {}
    if ($hr -ne 0) {
      $msixDeploymentError = ('{0} (HRESULT=0x{1:X8})' -f $_.Exception.Message, $hr)
    } else {
      $msixDeploymentError = [string]$_.Exception.Message
    }
  }
}

@{
  languageMode = $languageMode
  addAppxPackage = [bool]$add
  appxSvcExists = [bool]$svc
  appxSvcStatus = if ($svc) { [string]$svc.Status } else { '' }
  appxSvcStartType = if ($svc) { [string]$svc.StartType } else { '' }
  appInstallerInstalled = [bool]$appInstaller
  appInstallerVersion = if ($appInstaller) { [string]$appInstaller.Version } else { '' }
  allowAllTrustedApps = $policy
  allowAllTrustedAppsSource = $policySource
  meteredKnown = $meteredKnown
  metered = $metered
  networkCostType = $costType
  msixDeploymentKnown = $msixDeploymentKnown
  msixDeploymentOk = $msixDeploymentOk
  msixDeploymentError = $msixDeploymentError
} | ConvertTo-Json -Compress
"#;

#[cfg(windows)]
pub fn probe_capabilities() -> WinCapabilityReport {
    match run_powershell_json(CAPABILITY_PROBE_SCRIPT)
        .ok()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
    {
        Some(value) => capabilities_from_probe_json(&value),
        None => WinCapabilityReport::from_checks(
            CapabilityCheck::unknown("PowerShell capability probe failed"),
            CapabilityCheck::unknown("PowerShell capability probe failed"),
            CapabilityCheck::unknown("PowerShell capability probe failed"),
            CapabilityCheck::unknown("PowerShell capability probe failed"),
            CapabilityCheck::unknown("PowerShell capability probe failed"),
            CapabilityCheck::unknown("PowerShell capability probe failed"),
            vec!["Could not complete Windows capability probe.".to_string()],
        ),
    }
}

#[cfg(not(windows))]
pub fn probe_capabilities() -> WinCapabilityReport {
    WinCapabilityReport::unknown_for_non_windows()
}

#[cfg(windows)]
fn capabilities_from_probe_json(value: &serde_json::Value) -> WinCapabilityReport {
    let add = if value
        .get("addAppxPackage")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        CapabilityCheck::available("Add-AppxPackage command is present")
    } else {
        CapabilityCheck::unavailable("Add-AppxPackage command is not present")
    };

    let svc_exists = value
        .get("appxSvcExists")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let svc_status = value
        .get("appxSvcStatus")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let svc_start = value
        .get("appxSvcStartType")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let appx_service = if !svc_exists {
        CapabilityCheck::unavailable("AppXSvc service is missing")
    } else if svc_start.eq_ignore_ascii_case("Disabled") {
        CapabilityCheck::unavailable("AppXSvc service is disabled")
    } else {
        CapabilityCheck::available(format!("AppXSvc is {svc_status}, start type {svc_start}"))
    };

    let policy = value.get("allowAllTrustedApps").and_then(|v| v.as_i64());
    let policy_source = value
        .get("allowAllTrustedAppsSource")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let sideload_policy = match policy {
        Some(0) => {
            CapabilityCheck::unavailable(format!("AllowAllTrustedApps=0 at {policy_source}"))
        }
        Some(1) => CapabilityCheck::available(format!("AllowAllTrustedApps=1 at {policy_source}")),
        Some(other) => {
            CapabilityCheck::unknown(format!("AllowAllTrustedApps={other} at {policy_source}"))
        }
        None => CapabilityCheck::unknown("AllowAllTrustedApps is not explicitly set"),
    };

    let app_installer = if value
        .get("appInstallerInstalled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let version = value
            .get("appInstallerVersion")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        CapabilityCheck::available(format!("Desktop App Installer {version}"))
    } else {
        CapabilityCheck::unknown("Desktop App Installer package was not detected")
    };

    let metered_network = if !value
        .get("meteredKnown")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        CapabilityCheck::unknown("WinRT network cost could not be read")
    } else if value
        .get("metered")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let cost = value
            .get("networkCostType")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        CapabilityCheck {
            state: CapabilityState::Unavailable,
            detail: format!("current connection is metered ({cost})"),
        }
    } else {
        let cost = value
            .get("networkCostType")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        CapabilityCheck::available(format!("current connection is not metered ({cost})"))
    };

    // The functional probe: did the WinRT PackageManager actually activate? Only
    // an explicit activation failure (known && !ok) flips this to Unavailable —
    // an unrun probe stays Unknown so a good machine is never steered to portable
    // on a signal we couldn't read. This is the check that catches 0x80040154.
    let msix_deployment = if !value
        .get("msixDeploymentKnown")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        CapabilityCheck::unknown("MSIX deployment (PackageManager) could not be probed")
    } else if value
        .get("msixDeploymentOk")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        CapabilityCheck::available("PackageManager (MSIX deployment runtime) activates")
    } else {
        let err = value
            .get("msixDeploymentError")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        CapabilityCheck::unavailable(format!(
            "PackageManager (MSIX deployment runtime) cannot activate: {err}"
        ))
    };

    let mut notes = vec!["Certificate trust is verified after the MSIX is staged.".to_string()];
    if value
        .get("languageMode")
        .and_then(|v| v.as_str())
        .is_some_and(|mode| mode.eq_ignore_ascii_case("ConstrainedLanguage"))
    {
        notes.push(
            "PowerShell is running in ConstrainedLanguage; restricted WinRT probes remain unknown."
                .to_string(),
        );
    }

    WinCapabilityReport::from_checks(
        add,
        appx_service,
        sideload_policy,
        app_installer,
        msix_deployment,
        metered_network,
        notes,
    )
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::*;
    use super::{
        parse_launch_environment, parse_registered_msix_package_full_name, registered_msix_aumid,
        registered_msix_launch_alias, remote_debugging_arguments, BLOCKED_LAUNCH_ENV_NAMES,
        CODEX_SELF_UPDATE_ENV_KEY, MANAGER_MANAGED_ENV_NAMES, MAX_LAUNCH_ENVIRONMENT_BYTES,
    };

    #[test]
    fn packaged_service_admin_failure_checks_both_powershell_fields() {
        let mut response = super::MsixSideloadReport {
            success: false,
            message: "安装失败".into(),
            installed: None,
            fallback_recommended: true,
            raw_error: Some("0x80073d28 Add-AppxPackage".into()),
        };
        assert!(response.requires_admin());
        response.raw_error = None;
        response.message = "Deployment failed with HRESULT: 0x80073D28".into();
        assert!(response.requires_admin());
        response.message = "0x80073D27".into();
        assert!(!response.requires_admin());
    }

    #[cfg(windows)]
    #[test]
    fn packaged_service_permission_error_survives_powershell_serialization() {
        let production = install_msix_script(std::path::Path::new(r"C:\stage\Codex.msix"));
        let mock = r#"
function Add-AppxPackage {
  [CmdletBinding()]
  param([string]$Path)
  throw [System.Runtime.InteropServices.COMException]::new('Administrator required', [int]0x80073D28)
}
"#;
        let json = run_powershell_json(&format!("{mock}\n{production}")).unwrap();
        let report: MsixSideloadReport = serde_json::from_str(&json).unwrap();
        assert!(report.requires_admin(), "{json}");
    }

    #[test]
    fn launch_environment_preserves_original_case_and_values() {
        let input = " \r\nhttp_proxy=http://127.0.0.1:7890\r\nHTTPS_PROXY=http://127.0.0.1:7890\nALL_PROXY=socks5://127.0.0.1:7890\nNO_PROXY=localhost,127.0.0.1,::1\nNODE_EXTRA_CA_CERTS=C:\\certs\\corp ca.pem\nSSL_CERT_FILE=C:\\certs\\ca.pem\nExample=a=b 中文 \n";
        let values = parse_launch_environment(input).unwrap();
        assert_eq!(
            values.get("http_proxy").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        assert!(!values.contains_key("HTTP_PROXY"));
        assert_eq!(
            values.get("HTTPS_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            values.get("ALL_PROXY").map(String::as_str),
            Some("socks5://127.0.0.1:7890")
        );
        assert_eq!(
            values.get("NO_PROXY").map(String::as_str),
            Some("localhost,127.0.0.1,::1")
        );
        assert_eq!(
            values.get("NODE_EXTRA_CA_CERTS").map(String::as_str),
            Some("C:\\certs\\corp ca.pem")
        );
        assert_eq!(
            values.get("SSL_CERT_FILE").map(String::as_str),
            Some("C:\\certs\\ca.pem")
        );
        assert_eq!(values.get("Example").map(String::as_str), Some("a=b 中文 "));
        assert!(!values.contains_key("EXAMPLE"));
        assert!(parse_launch_environment("\n  \n").unwrap().is_empty());
    }

    #[test]
    fn launch_environment_rejects_invalid_syntax_control_chars_and_empty_values() {
        for invalid in [
            "INVALID",
            "=secret",
            " NAME=secret",
            "NAME =secret",
            "1NAME=secret",
            "HTTP-PROXY=secret",
            "\u{feff}NAME=secret",
            "NAME=secret\0",
            "NAME\0X=secret",
            "NAME=secret\rvalue",
            "NAME=secret\tvalue",
            "NAME=secret\x1b[31m",
            "NAME=secret\u{0085}next",
            "NAME=secret\u{2028}next",
            "NAME=secret\u{2029}next",
            "EMPTY=",
            "EMPTY=   ",
        ] {
            let error = parse_launch_environment(&format!("HTTP_PROXY=one\n{invalid}"))
                .unwrap_err()
                .to_string();
            assert!(error.contains('2'), "{invalid:?} -> {error}");
            assert!(
                !error.contains("secret"),
                "{invalid:?} leaked value: {error}"
            );
        }
        let empty_err = parse_launch_environment("HTTP_PROXY=")
            .unwrap_err()
            .to_string();
        assert!(empty_err.contains("不能为空"), "{empty_err}");
    }

    #[test]
    fn launch_environment_rejects_case_insensitive_duplicates_managed_and_blocked_vars() {
        assert!(MANAGER_MANAGED_ENV_NAMES.contains(&CODEX_SELF_UPDATE_ENV_KEY));

        let dup_err = parse_launch_environment("HTTP_PROXY=one\nhttp_proxy=secret")
            .unwrap_err()
            .to_string();
        assert!(
            dup_err.contains('2') && dup_err.contains("重复"),
            "{dup_err}"
        );
        assert!(!dup_err.contains("secret"));

        for managed in MANAGER_MANAGED_ENV_NAMES {
            for candidate in [managed.to_string(), managed.to_ascii_lowercase()] {
                let error =
                    parse_launch_environment(&format!("HTTP_PROXY=one\n{candidate}=secret"))
                        .unwrap_err()
                        .to_string();
                assert!(
                    error.contains('2') && error.contains("管理器管理"),
                    "{candidate}: {error}"
                );
                assert!(!error.contains("secret"));
            }
        }

        for blocked in BLOCKED_LAUNCH_ENV_NAMES {
            let mixed = format!(
                "{}{}",
                blocked[..1].to_ascii_uppercase(),
                blocked[1..].to_ascii_lowercase()
            );
            for candidate in [blocked.to_string(), blocked.to_ascii_lowercase(), mixed] {
                let error =
                    parse_launch_environment(&format!("HTTP_PROXY=one\n{candidate}=secret"))
                        .unwrap_err()
                        .to_string();
                assert!(
                    error.contains('2') && error.contains("不允许覆盖"),
                    "{candidate}: {error}"
                );
                assert!(!error.contains("secret"));
            }
        }
    }

    #[test]
    fn launch_environment_enforces_byte_length_limit() {
        let prefix = "A=";
        let exact = format!(
            "{prefix}{}",
            "x".repeat(MAX_LAUNCH_ENVIRONMENT_BYTES - prefix.len())
        );
        assert_eq!(exact.len(), MAX_LAUNCH_ENVIRONMENT_BYTES);
        assert!(parse_launch_environment(&exact).is_ok());

        let too_long_ascii = format!("{exact}y");
        let err = parse_launch_environment(&too_long_ascii)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&MAX_LAUNCH_ENVIRONMENT_BYTES.to_string()),
            "{err}"
        );
        assert!(!err.contains("xxxx"));

        let too_long_utf8 = format!(
            "{prefix}{}",
            "中".repeat((MAX_LAUNCH_ENVIRONMENT_BYTES / 3) + 1)
        );
        assert!(too_long_utf8.len() > MAX_LAUNCH_ENVIRONMENT_BYTES);
        assert!(parse_launch_environment(&too_long_utf8).is_err());
    }

    #[test]
    fn launch_environment_accepts_only_the_registered_desktop_alias() {
        let valid = serde_json::json!({ "launchAlias": "CHATGPT-DESKTOP.EXE" });
        assert_eq!(
            registered_msix_launch_alias(&valid).unwrap(),
            "chatgpt-desktop.exe"
        );
        for invalid in [
            serde_json::json!({}),
            serde_json::json!({ "launchAlias": "../chatgpt-desktop.exe" }),
            serde_json::json!({ "launchAlias": "codex-core-command-runner.exe" }),
        ] {
            assert!(registered_msix_launch_alias(&invalid).is_err());
        }
    }

    #[test]
    fn launch_environment_uses_saved_updater_policy_and_preserves_original_case() {
        let environment =
            parse_launch_environment("http_proxy=http://127.0.0.1:7890\nCustomCase=value").unwrap();
        let mut command = std::process::Command::new("codex.exe");
        for disabled in [true, false] {
            super::apply_configured_launch_environment(&mut command, &environment, disabled);
            let vars: std::collections::BTreeMap<_, _> = command.get_envs().collect();
            assert_eq!(
                vars[std::ffi::OsStr::new(super::CODEX_SELF_UPDATE_ENV_KEY)],
                disabled.then_some(std::ffi::OsStr::new("false")),
            );
            assert_eq!(
                vars[std::ffi::OsStr::new("http_proxy")],
                Some(std::ffi::OsStr::new("http://127.0.0.1:7890")),
            );
            assert_eq!(
                vars[std::ffi::OsStr::new("CustomCase")],
                Some(std::ffi::OsStr::new("value")),
            );
            assert!(!vars.contains_key(std::ffi::OsStr::new("HTTP_PROXY")));
        }
    }

    #[cfg(windows)]
    #[test]
    fn launch_environment_reaps_the_child_after_failed_msix_startup() {
        let mut child = hidden_command(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "startup_window::tests::native_window_fixture",
            ])
            .env("CODEX_STARTUP_WINDOW_FIXTURE", "ready")
            .spawn()
            .unwrap();
        let result = finish_configured_msix_launch(
            std::env::current_exe().unwrap().parent().unwrap(),
            &mut child,
            Err(MsixStartupFailure {
                kind: msix_failure::TIMEOUT,
                detail: "fixture timeout".into(),
            }),
        );
        let status = child.try_wait().unwrap();
        if status.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(result.unwrap_err().to_string().contains("fixture timeout"));
        assert!(status.is_some(), "the failed launch process was not reaped");
    }

    #[test]
    fn builds_loopback_remote_debugging_arguments() {
        assert_eq!(
            remote_debugging_arguments(9345),
            [
                "--remote-debugging-address=127.0.0.1".to_string(),
                "--remote-debugging-port=9345".to_string(),
            ]
        );
    }

    #[test]
    fn registered_app_entry_must_match_the_detected_package_family() {
        let json = r#"{"packageFamilyName":"OpenAI.Codex_abc","appId":"CodexApp"}"#;
        assert_eq!(
            registered_msix_aumid(json, "openai.codex_ABC").unwrap(),
            "OpenAI.Codex_abc!CodexApp"
        );
        assert!(registered_msix_aumid(json, "OpenAI.Codex_other").is_err());
        assert!(registered_msix_aumid(
            r#"{"packageFamilyName":"OpenAI.Codex_abc","appId":""}"#,
            "OpenAI.Codex_abc"
        )
        .is_err());
    }

    #[test]
    fn parses_exact_registered_msix_package_full_name() {
        assert_eq!(
            parse_registered_msix_package_full_name(
                r#""OpenAI.Codex_26.803.10989.0_x64__2p2nqsd0c76g0""#
            )
            .unwrap()
            .as_deref(),
            Some("OpenAI.Codex_26.803.10989.0_x64__2p2nqsd0c76g0")
        );
        assert_eq!(
            parse_registered_msix_package_full_name("null").unwrap(),
            None
        );
        assert!(parse_registered_msix_package_full_name("not-json").is_err());
    }

    #[cfg(windows)]
    const CONSTRAINED_APPX_MOCKS: &str = r#"
$ErrorActionPreference = 'Stop'
$ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'
if ($ExecutionContext.SessionState.LanguageMode -ne 'ConstrainedLanguage') {
  throw 'failed to enter ConstrainedLanguage'
}
function Add-AppxPackage {
  param($LiteralPath, $Path, $ForceUpdateFromAnyVersion, $ErrorAction)
  if ($LiteralPath -ne 'C:\staging\Codex.msix' -or $null -ne $Path -or -not $ForceUpdateFromAnyVersion) {
    throw 'unexpected Add-AppxPackage arguments'
  }
}
function Get-AppxPackage {
  param($Name, $ErrorAction)
  if ($Name -ne 'OpenAI.Codex') { throw 'unexpected Get-AppxPackage name' }
  '{"InstallLocation":"C:\\Program Files\\WindowsApps\\OpenAI.Codex","Version":"26.707.3748.0","PackageFamilyName":"OpenAI.Codex_2p2nqsd0c76g0"}' |
    ConvertFrom-Json
}
"#;

    #[cfg(windows)]
    #[test]
    fn parses_probe_json_into_portable_recommendation_when_policy_blocks() {
        let value = serde_json::json!({
            "addAppxPackage": true,
            "appxSvcExists": true,
            "appxSvcStatus": "Running",
            "appxSvcStartType": "Manual",
            "appInstallerInstalled": true,
            "appInstallerVersion": "1.0.0.0",
            "allowAllTrustedApps": 0,
            "allowAllTrustedAppsSource": "HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\Appx",
            "meteredKnown": true,
            "metered": false,
            "networkCostType": "Unrestricted",
            "msixDeploymentKnown": true,
            "msixDeploymentOk": true,
            "msixDeploymentError": ""
        });
        let report = capabilities_from_probe_json(&value);
        assert_eq!(
            report.recommendation,
            crate::capability::SideloadRecommendation::PortableFallback
        );
    }

    #[cfg(windows)]
    #[test]
    fn parses_probe_json_into_portable_when_deployment_broken() {
        // Every existence check looks fine, but the functional PackageManager
        // probe failed (0x80040154). The recommendation must be portable and the
        // deployment check must read Unavailable — this is the issue #13 machine.
        let value = serde_json::json!({
            "addAppxPackage": true,
            "appxSvcExists": true,
            "appxSvcStatus": "Running",
            "appxSvcStartType": "Manual",
            "appInstallerInstalled": true,
            "appInstallerVersion": "1.0.0.0",
            "allowAllTrustedApps": 1,
            "allowAllTrustedAppsSource": "HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock",
            "meteredKnown": true,
            "metered": false,
            "networkCostType": "Unrestricted",
            "msixDeploymentKnown": true,
            "msixDeploymentOk": false,
            "msixDeploymentError": "没有注册类 (HRESULT=0x80040154)"
        });
        let report = capabilities_from_probe_json(&value);
        assert_eq!(
            report.recommendation,
            crate::capability::SideloadRecommendation::PortableFallback
        );
        assert_eq!(
            report.msix_deployment.state,
            crate::capability::CapabilityState::Unavailable
        );
    }

    #[cfg(windows)]
    #[test]
    fn powershell_transport_preserves_chinese_json_and_errors() {
        let json = run_powershell_json(
            "@{ message = '需要管理员权限；路径：C:\\用户\\测试' } | ConvertTo-Json -Compress",
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["message"], "需要管理员权限；路径：C:\\用户\\测试");
        let error = run_powershell_json("throw '需要管理员权限'")
            .unwrap_err()
            .to_string();
        assert!(error.contains("需要管理员权限"), "{error}");
        let gbk = b"{\"message\":\"\xd6\xd0\xce\xc4\"}";
        assert_eq!(
            super::decode_powershell_bytes(gbk, 936).unwrap(),
            "{\"message\":\"中文\"}"
        );
        assert!(super::decode_powershell_bytes(b"\xff", 65001).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn constrained_language_capability_probe_keeps_restricted_checks_unknown() {
        let script = format!(
            "$ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'; if ($ExecutionContext.SessionState.LanguageMode -ne 'ConstrainedLanguage') {{ throw 'CLM was not enabled' }}; {}",
            super::CAPABILITY_PROBE_SCRIPT
        );
        let json = run_powershell_json(&script).expect("run constrained-language capability probe");
        let value: serde_json::Value =
            serde_json::from_str(&json).expect("parse constrained-language capability JSON");
        assert_eq!(
            value.get("languageMode").and_then(|v| v.as_str()),
            Some("ConstrainedLanguage")
        );
        assert_eq!(
            value.get("msixDeploymentKnown").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(
            value.get("msixDeploymentOk").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert!(value
            .get("msixDeploymentError")
            .and_then(|v| v.as_str())
            .is_some_and(|error| error.contains("skipped")));
        assert_eq!(
            value.get("meteredKnown").and_then(|v| v.as_bool()),
            Some(false)
        );
        let report = capabilities_from_probe_json(&value);
        assert_eq!(report.msix_deployment.state, CapabilityState::Unknown);
        assert_eq!(report.metered_network.state, CapabilityState::Unknown);
        assert!(report
            .notes
            .iter()
            .any(|note| note.contains("ConstrainedLanguage")));
    }

    #[cfg(windows)]
    #[test]
    fn constrained_language_msix_install_script_preserves_json_contract() {
        let production = install_msix_script(std::path::Path::new(r"C:\staging\Codex.msix"));
        let script = format!("{}\n{}", CONSTRAINED_APPX_MOCKS, production);
        let json = run_powershell_json(&script).expect("run constrained-language MSIX install");
        let report: MsixSideloadReport =
            serde_json::from_str(&json).expect("parse constrained-language install report");
        assert!(report.success);
        let installed = report.installed.expect("mock install should be detected");
        assert_eq!(installed.version, "26.707.3748.0");
        assert_eq!(installed.source, "msix");
        assert_eq!(
            installed.package_family_name.as_deref(),
            Some("OpenAI.Codex_2p2nqsd0c76g0")
        );
    }

    #[cfg(windows)]
    #[test]
    fn constrained_language_msix_detection_preserves_json_contract() {
        let script = format!("{}\n{}", CONSTRAINED_APPX_MOCKS, detect_msix_script());
        let json = run_powershell_json(&script).expect("run constrained-language MSIX detection");
        let installed: InstalledWindowsCodex =
            serde_json::from_str(&json).expect("parse constrained-language detected install");
        assert_eq!(installed.version, "26.707.3748.0");
        assert_eq!(installed.source, "msix");
    }

    #[cfg(windows)]
    #[test]
    fn constrained_language_health_probe_returns_root_for_native_observation() {
        let mocks = r#"
$ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'
function Get-AppxPackage {
  @{ Status = 'Ok'; Version = '26.917.6896.0'; Architecture = 'X64';
     PackageFamilyName = 'OpenAI.Codex_2p2nqsd0c76g0'; InstallLocation = 'C:\fixture\Codex' }
}
function Get-AppxPackageManifest {
  @{ Package = @{ Applications = @{ Application = @{ Id = 'App' } }; Dependencies = @{} } }
}
function Start-Process {
  param([string]$FilePath)
  if ($FilePath -ne 'shell:AppsFolder\OpenAI.Codex_2p2nqsd0c76g0!App') { throw 'wrong activation target' }
}
"#;
        let script = format!("{mocks}\n{}", super::msix_health_script());
        let json = run_powershell_json(&script).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["packageRegistered"], true);
        assert_eq!(value["activationOk"], true);
        assert_eq!(value["installLocation"], r"C:\fixture\Codex");
        assert_eq!(value["failureKind"], "");
    }

    #[test]
    fn msix_health_failure_kinds_are_stable_strings() {
        // Keep these stable: frontend / notes may switch on them.
        assert_eq!(super::msix_failure::NOT_REGISTERED, "not-registered");
        assert_eq!(super::msix_failure::ACTIVATION_FAILED, "activation-failed");
        assert_eq!(super::msix_failure::IMMEDIATE_EXIT, "immediate-exit");
        assert_eq!(super::msix_failure::TIMEOUT, "timeout");
        assert_eq!(super::msix_failure::POLICY, "policy");
        assert_eq!(super::msix_failure::CLEANUP_FAILED, "cleanup-failed");
        assert_eq!(super::msix_failure::STARTUP_DIALOG, "startup-dialog");
        assert_eq!(
            super::msix_failure::MAIN_WINDOW_TIMEOUT,
            "main-window-timeout"
        );
    }

    #[test]
    fn healthy_registration_with_a_runtime_dialog_routes_to_fallback() {
        let value = serde_json::json!({
            "packageRegistered": true, "statusOk": true, "status": "Ok",
            "aumidResolved": true, "missingDependencies": "",
            "activationOk": false, "failureKind": "startup-dialog",
            "activationDetail": "Unable to locate the Codex CLI binary or required runtime components."
        });
        let report = super::msix_health_from_probe(&value);
        assert!(!report.healthy);
        assert!(report.verified);
        assert!(report.status_ok);
        assert_eq!(report.failure_kind, "startup-dialog");
        assert!(report.reason.contains("required runtime components"));
        let mut ready = value;
        ready["activationOk"] = true.into();
        ready["failureKind"] = "".into();
        ready["activationDetail"] = "".into();
        assert!(super::msix_health_from_probe(&ready).healthy);
    }

    #[test]
    fn startup_probe_preserves_keep_running_and_never_hides_cleanup_failure() {
        use super::{finish_msix_startup_probe, msix_failure, MsixStartupFailure};
        assert!(finish_msix_startup_probe(Ok(()), true, || panic!("must keep running")).is_ok());
        for keep in [false, true] {
            let timeout = Err(MsixStartupFailure {
                kind: msix_failure::MAIN_WINDOW_TIMEOUT,
                detail: "still loading".into(),
            });
            let pending = super::finish_install_probe(timeout, keep, || panic!("slow launch killed"));
            assert_eq!(pending.unwrap_err().kind, msix_failure::MAIN_WINDOW_TIMEOUT);
        }
        let mut cleaned = false;
        assert!(finish_msix_startup_probe(Ok(()), false, || {
            cleaned = true;
            Ok(())
        })
        .is_ok());
        assert!(cleaned);
        let failed_cleanup =
            finish_msix_startup_probe(Ok(()), false, || Err("access denied".into())).unwrap_err();
        assert_eq!(failed_cleanup.kind, msix_failure::CLEANUP_FAILED);
        let dialog = || {
            Err(MsixStartupFailure {
                kind: msix_failure::STARTUP_DIALOG,
                detail: "runtime missing".into(),
            })
        };
        cleaned = false;
        let failure = finish_msix_startup_probe(dialog(), true, || {
            cleaned = true;
            Ok(())
        })
        .unwrap_err();
        assert!(cleaned);
        assert_eq!(failure.kind, msix_failure::STARTUP_DIALOG);
        let failure =
            finish_msix_startup_probe(dialog(), false, || Err("access denied".into())).unwrap_err();
        assert_eq!(failure.kind, msix_failure::STARTUP_DIALOG);
        assert!(failure.detail.contains("runtime missing"));
        assert!(failure.detail.contains("access denied"));
    }

    #[cfg(windows)]
    #[test]
    fn native_startup_windows_are_scoped_and_reject_errors() {
        use std::process::Stdio;
        let root =
            std::env::temp_dir().join(format!("codex-startup-window-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let exe = root.join("fixture.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        for mode in ["ready", "title", "body", "late-error"] {
            let mut child = crate::process::hidden_command(&exe)
                .args([
                    "--ignored",
                    "--exact",
                    "startup_window::tests::native_window_fixture",
                ])
                .env("CODEX_STARTUP_WINDOW_FIXTURE", mode)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let result = super::wait_for_msix_startup(&root);
            // Always reap the isolated fixture before checking assertions.
            let _ = child.kill();
            let _ = child.wait();
            if mode == "ready" {
                assert!(result.is_ok(), "{result:?}");
            } else {
                let failure = result.unwrap_err();
                assert_eq!(
                    failure.kind,
                    super::msix_failure::STARTUP_DIALOG,
                    "{mode}: {failure:?}"
                );
            }
        }
        // Another installation's window must never satisfy this root's probe.
        let mut child = crate::process::hidden_command(&exe)
            .args([
                "--ignored",
                "--exact",
                "startup_window::tests::native_window_fixture",
            ])
            .env("CODEX_STARTUP_WINDOW_FIXTURE", "ready")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready = super::wait_for_msix_startup(&root);
        let other = crate::windows_process::startup_window_for_root(&root.join("other-install"));
        let _ = child.kill();
        let _ = child.wait();
        assert!(ready.is_ok());
        let (running, window) = other.unwrap();
        assert!(!running && !window.ready && window.failure.is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn msix_liveness_window_matches_portable() {
        assert_eq!(
            crate::process::MSIX_LIVENESS_WINDOW_SECS,
            crate::process::PORTABLE_LIVENESS_WINDOW.as_secs()
        );
        const { assert!(crate::process::MSIX_ACTIVATION_WINDOW_SECS >= 20) };
    }

    #[cfg(windows)]
    #[test]
    fn offline_appx_recovery_targets_only_the_exact_system_update_activity() {
        let detection =
            detect_offline_appx_conflict_script("OpenAI.Codex_26.715.2305.0_x64__2p2nqsd0c76g0");
        let recovery = offline_appx_recovery_script(
            "OpenAI.Codex_26.715.2305.0_x64__2p2nqsd0c76g0",
            "{9afe3240-101d-0002-37b9-8aa11d10dd01}",
            "4cecd7e61f209785343c5808b459e94818b9627f",
            Path::new(r"C:\Temp\codex.restore"),
            Path::new(r"C:\Temp\codex.recovery-started"),
            Path::new(r"C:\Temp\codex.recovery-done"),
            Path::new(r"C:\Temp\codex.recovery-timed-out"),
            1_800_000_000_000,
        );
        for script in [&detection, &recovery] {
            assert!(script.contains("MainPackageMoniker"));
            assert!(script.contains("ActivityID"));
            assert!(script.contains("[int]$_.Id -eq 400 -and [int]$_.Opcode -eq 2"));
            assert!(script.contains("401, 404 -contains [int]$_.Id"));
            assert!(script.contains("DeploymentOperation"));
            assert!(script.contains("wuauserv"));
            assert!(script.contains("S-1-5-18"));
            assert!(!script.contains("QueueDeadline"));
            assert!(!script.contains("FileSizeInCache"));
            assert!(!script.contains("$_.Message"));
        }
        assert!(recovery.contains("Delete-DeliveryOptimizationCache -FileId"));
        assert!(recovery.contains("PredefinedCallerApplication"));
        assert!(recovery.contains("Stop-Process -Id"));
        assert!(recovery.contains("EncodedCommand"));
        assert!(recovery.contains("AddSeconds(600)"));
        assert!(recovery.contains("$RecoveryDeadlineUnixMs = [int64]1800000000000"));
        assert!(recovery.contains("codex.recovery-timed-out"));
        assert!(!recovery.contains("-File \""));
        assert!(
            encode_powershell_command(&recovery).len() < 30_000,
            "elevated recovery must leave room below the Windows command-line limit"
        );
        assert!(
            recovery
                .find("Start-RecoveryDeadlineWatchdog ($stopped -join ',')")
                .expect("deadline watchdog must be armed")
                < recovery
                    .find("Stop-Service -Name $name")
                    .expect("service stop must follow watchdog")
        );
        assert!(
            recovery
                .find("Start-RestoreWatchdog ($stopped -join ',')")
                .expect("watchdog must be armed")
                < recovery
                    .find("Stop-Service -Name $name")
                    .expect("service stop must follow watchdog")
        );
        assert!(recovery.contains("@('InstallService', 'wuauserv', 'DoSvc', 'AppXSvc', 'ClipSVC')"));
        assert!(
            std::time::Duration::from_secs(OFFLINE_APPX_RESTORE_WATCHDOG_SECS)
                > crate::process::APPX_RECOVERY_TIMEOUT + crate::process::INSTALL_TIMEOUT
        );
        assert!(
            std::time::Duration::from_secs(OFFLINE_APPX_RECOVERY_CLEANUP_MARGIN_SECS)
                < crate::process::APPX_RECOVERY_TIMEOUT
        );
    }

    #[cfg(windows)]
    #[test]
    fn offline_appx_prepare_skips_elevation_without_an_exact_conflict() {
        let production =
            detect_offline_appx_conflict_script("OpenAI.Codex_26.715.2305.0_x64__2p2nqsd0c76g0");
        let script = format!(
            "function Get-WinEvent {{ param($FilterHashtable, $LogName, $FilterXPath, $ErrorAction); @() }}\n{production}"
        );
        let json = run_powershell_json(&script).expect("run no-conflict AppX preparation");
        let report: OfflineAppxConflictReport =
            serde_json::from_str(&json).expect("parse no-conflict AppX preparation");
        assert!(!report.active);
        assert!(report.activity_id.is_none());
        assert!(report.file_id.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn offline_appx_probe_failures_do_not_block_the_verified_local_msix() {
        assert!(
            parse_offline_appx_conflict_probe(Err(PowerShellRunError::Timeout(
                crate::process::TimeoutKind::Total
            )))
            .is_none()
        );
        assert!(parse_offline_appx_conflict_probe(Ok("not-json".to_string())).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn appx_path_payload_only_enables_cache_cleanup_for_a_valid_file_id() {
        let valid = "4cecd7e61f209785343c5808b459e94818b9627f";
        assert_eq!(
            validated_delivery_optimization_file_id(Some(valid.to_string())),
            valid
        );
        assert_eq!(
            validated_delivery_optimization_file_id(Some(
                r"C:\Windows\SoftwareDistribution\Download\Codex.msix".to_string()
            )),
            ""
        );
        assert_eq!(
            validated_delivery_optimization_file_id(Some("https://example.invalid".to_string())),
            ""
        );
    }

    #[cfg(windows)]
    #[test]
    fn offline_appx_elevated_helper_is_valid_powershell() {
        let recovery = offline_appx_recovery_script(
            "OpenAI.Codex_26.715.2305.0_x64__2p2nqsd0c76g0",
            "{9afe3240-101d-0002-37b9-8aa11d10dd01}",
            "4cecd7e61f209785343c5808b459e94818b9627f",
            Path::new(r"C:\Temp\codex.restore"),
            Path::new(r"C:\Temp\codex.recovery-started"),
            Path::new(r"C:\Temp\codex.recovery-done"),
            Path::new(r"C:\Temp\codex.recovery-timed-out"),
            1_800_000_000_000,
        );
        let script = format!(
            "$null = [scriptblock]::Create({}); @{{ ok = $true }} | ConvertTo-Json -Compress",
            ps_quote(&recovery)
        );
        // Exercise the same encoded transport used in production. Passing this
        // large nested script through `-Command` adds a second quoting layer
        // that can hang Windows PowerShell near its command-line limit.
        let encoded = encode_powershell_command(&script);
        let mut command = hidden_command(powershell_exe());
        command.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
        let output = run_capturing(command, RunLimits::probe(), None)
            .expect("parse elevated AppX recovery helper");
        assert!(
            output.status.success(),
            "PowerShell syntax validation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout)
                .expect("parse helper syntax result")
                .get("ok")
                .and_then(|value| value.as_bool()),
            Some(true)
        );
    }

    #[cfg(windows)]
    #[test]
    fn encoded_powershell_transport_executes_without_a_script_file() {
        let script = "@{ ok = $true } | ConvertTo-Json -Compress";
        let encoded = encode_powershell_command(script);
        let mut command = hidden_command(powershell_exe());
        command.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
        let output =
            run_capturing(command, RunLimits::probe(), None).expect("run encoded PowerShell");
        assert!(output.status.success());
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("parse encoded PowerShell output");
        assert_eq!(
            value.get("ok").and_then(|value| value.as_bool()),
            Some(true)
        );
    }

    #[cfg(windows)]
    #[test]
    fn powershell_timeout_is_typed_not_string_matched() {
        let err = super::PowerShellRunError::Timeout(crate::process::TimeoutKind::Total);
        assert!(matches!(
            err,
            super::PowerShellRunError::Timeout(crate::process::TimeoutKind::Total)
        ));
        // Callers classify via the enum arm, not by scraping message text.
        let msg = err.message();
        assert!(msg.contains("deadline"));
    }

    #[test]
    fn msix_health_report_defaults_new_fields_on_deserialize() {
        // Older fixtures without activationOk / failureKind still parse.
        let report: super::MsixHealthReport = serde_json::from_value(serde_json::json!({
            "healthy": true,
            "verified": true,
            "packageRegistered": true,
            "status": "Ok",
            "statusOk": true,
            "aumidResolved": true,
            "missingDependencies": [],
            "reason": ""
        }))
        .unwrap();
        assert!(report.healthy);
        assert!(!report.activation_ok); // default false when absent
        assert!(report.failure_kind.is_empty());
    }

    // Pure routing logic for the framework pre-check — verified on every host so
    // the steer-to-portable decision is covered even though the probe that fills
    // the struct only runs on Windows.
    #[test]
    fn precheck_routes_portable_only_when_a_framework_is_positively_missing() {
        // Missing framework, positively determined -> route to portable.
        let missing = super::MsixDependencyPrecheck {
            checked: true,
            frameworks_ok: false,
            missing_frameworks: vec!["Microsoft.VCLibs.140.00".to_string()],
            reason: "required framework packages are not installed: Microsoft.VCLibs.140.00"
                .to_string(),
        };
        assert!(missing.should_route_portable());

        // All frameworks present -> proceed with the sideload.
        let ok = super::MsixDependencyPrecheck {
            checked: true,
            frameworks_ok: true,
            missing_frameworks: vec![],
            reason: String::new(),
        };
        assert!(!ok.should_route_portable());

        // Probe could not run (manifest unreadable / PowerShell failed) -> do NOT
        // block on an unknown signal; let the sideload + health check decide.
        let unknown = super::MsixDependencyPrecheck {
            checked: false,
            frameworks_ok: true,
            missing_frameworks: vec![],
            reason: "framework dependency probe could not run; proceeding with sideload"
                .to_string(),
        };
        assert!(!unknown.should_route_portable());

        // Defensive: even if flags say not-ok, an empty list must not route (we
        // only steer when we can name the missing framework).
        let inconsistent = super::MsixDependencyPrecheck {
            checked: true,
            frameworks_ok: false,
            missing_frameworks: vec![],
            reason: String::new(),
        };
        assert!(!inconsistent.should_route_portable());
    }
}

#[cfg(test)]
mod portable_identity_tests {
    use super::detect_portable_install;
    use std::path::Path;

    fn write_root(name: &str, exe: &str, manifest: Option<&str>) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("codex-sys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(exe), b"fake exe").unwrap();
        if let Some(identity_name) = manifest {
            std::fs::write(
                root.join("AppxManifest.xml"),
                format!(
                    r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="{identity_name}" Publisher="CN=OpenAI OpCo, LLC" Version="26.707.3748.0" ProcessorArchitecture="x64" />
  <Applications><Application Id="App" Executable="app/{exe}" /></Applications>
</Package>"#
                ),
            )
            .unwrap();
        }
        root
    }

    fn cleanup(root: &Path) {
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn normal_second_activation_keeps_existing_gui_but_first_launch_still_checks_liveness() {
        use std::time::{Duration, Instant};
        let root = write_root("second-activation", "ChatGPT.exe", Some("OpenAI.Codex"));
        let exe = root.join("ChatGPT.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let fixture = "startup_window::tests::native_window_fixture";
        let mut child = std::process::Command::new(&exe)
            .args(["--ignored", "--exact", fixture])
            .env("CODEX_STARTUP_WINDOW_FIXTURE", "ready")
            .spawn()
            .unwrap();
        let ready = {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if crate::windows_process::startup_window_for_root(&root)
                    .is_ok_and(|(_, window)| window.ready && window.failure.is_none())
                {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        };
        let installed = detect_portable_install(&root).unwrap();
        let arguments = format!("--ignored --exact {fixture}");
        let options = super::LaunchOptions {
            additional_arguments: &arguments,
            ..Default::default()
        };
        let result = if ready {
            super::launch_codex_with_options(&installed, options)
        } else {
            Err(crate::EngineError::Io(
                "fixture window did not become ready".into(),
            ))
        };
        let configured = super::LaunchOptions {
            additional_environment: "CODEX_STARTUP_WINDOW_FIXTURE=ready",
            ..options
        };
        let blocked = super::launch_codex_with_options(&installed, configured);
        let _ = child.kill();
        let _ = child.wait();
        let first_launch = super::launch_codex_with_options(&installed, options);
        let configured_launch = super::launch_codex_with_options(&installed, configured);
        let _ = crate::windows_process::close_startup_gui_for_root(&root);
        cleanup(&root);
        result.unwrap();
        assert!(blocked
            .unwrap_err()
            .to_string()
            .contains("请完全退出 Codex"));
        assert!(first_launch
            .unwrap_err()
            .to_string()
            .contains("exited immediately"));
        configured_launch.unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn configured_msix_launch_accepts_a_stable_window_after_clean_relaunch() {
        let root = write_root("msix-relaunch", "ChatGPT.exe", Some("OpenAI.Codex"));
        let exe = root.join("ChatGPT.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut child = super::hidden_command(&exe)
            .args([
                "--ignored",
                "--exact",
                "startup_window::tests::native_window_fixture",
            ])
            .env("CODEX_STARTUP_WINDOW_FIXTURE", "relaunch-ready")
            .spawn()
            .unwrap();
        let status = child.wait().unwrap();
        let startup = super::wait_for_msix_startup(&root);
        let result = super::finish_configured_msix_launch(&root, &mut child, startup);
        crate::windows_process::close_startup_gui_for_root(&root).unwrap();
        // A previously successful probe must not mask loss of the last window.
        let gone = super::finish_configured_msix_launch(&root, &mut child, Ok(()));
        cleanup(&root);
        assert!(status.success());
        result.expect("the replacement process owns a stable main window");
        assert!(gone.unwrap_err().to_string().contains("进程已退出"));
    }

    #[cfg(windows)]
    #[test]
    fn first_launch_follows_in_root_self_relaunch_to_ready_window() {
        let root = write_root("self-relaunch", "ChatGPT.exe", Some("OpenAI.Codex"));
        let exe = root.join("ChatGPT.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let installed = detect_portable_install(&root).unwrap();
        let options = super::LaunchOptions {
            additional_arguments: "--ignored --exact startup_window::tests::native_window_fixture",
            additional_environment: "CODEX_STARTUP_WINDOW_FIXTURE=relaunch-ready",
            ..Default::default()
        };
        let result = super::launch_codex_with_options(&installed, options);
        let _ = crate::windows_process::close_codex_processes_for_root(10, &root);
        cleanup(&root);
        result.expect("cold launch must follow in-root Electron self-relaunch");
    }

    #[test]
    fn launch_arguments_accept_proxy_quotes_and_reject_control_characters() {
        assert!(super::validate_launch_arguments(
            r#"--proxy-server=http://127.0.0.1:7890 --proxy-pac-url="http://localhost/my pac""#
        )
        .is_ok());
        for arguments in ["--flag\nother", "--flag\0other", "--flag\r"] {
            assert!(super::validate_launch_arguments(arguments).is_err());
        }
        assert!(super::validate_launch_arguments(&"x".repeat(16385)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn launch_environment_does_not_treat_package_services_as_a_running_session() {
        let service = "codex-windows-sandbox-service.exe";
        let root = write_root("launch-env-service", service, Some("OpenAI.Codex"));
        let exe = root.join(service);
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut child = std::process::Command::new(&exe)
            .args([
                "--ignored",
                "--exact",
                "startup_window::tests::native_window_fixture",
            ])
            .env("CODEX_STARTUP_WINDOW_FIXTURE", "ready")
            .spawn()
            .unwrap();
        let broad = crate::windows_process::codex_processes_running_for_root(&root);
        let result = super::ensure_fresh_codex_launch(&root);
        let _ = child.kill();
        let _ = child.wait();
        cleanup(&root);
        assert!(broad.unwrap());
        result.unwrap();
    }

    #[test]
    fn registered_package_payload_is_not_a_portable_install() {
        let parent =
            std::env::temp_dir().join(format!("codex-package-store-{}", std::process::id()));
        let root = parent.join("WindowsApps").join("OpenAI.Codex");
        std::fs::create_dir_all(root.join("app")).unwrap();
        std::fs::write(root.join("app/ChatGPT.exe"), b"fake exe").unwrap();
        std::fs::write(root.join("AppxManifest.xml"), r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"><Identity Name="OpenAI.Codex" Publisher="CN=OpenAI OpCo, LLC" Version="26.930.7945.0" ProcessorArchitecture="x64" /><Applications><Application Id="App" Executable="app/ChatGPT.exe" /></Applications></Package>"#).unwrap();
        assert!(detect_portable_install(&root).is_none());
        let result = crate::portable::install_portable_from_msix_with_observer(
            &parent.join("missing.msix"),
            &root,
            false,
            false,
            &mut |_| Ok(()),
        );
        assert!(result.unwrap_err().to_string().contains("WindowsApps"));
        assert!(!root
            .parent()
            .unwrap()
            .join(".codex-app-manager-staging")
            .exists());
        cleanup(&parent);
    }

    #[test]
    fn package_path_detection_handles_windows_spelling() {
        for path in [
            r"C:\Program Files\WindowsApps\OpenAI.Codex",
            r"\\?\C:\Program Files\windowsapps\OpenAI.Codex\app",
            "C:/Program Files/WindowsApps/OpenAI.Codex",
        ] {
            assert!(super::is_msix_package_path(Path::new(path)));
        }
        assert!(!super::is_msix_package_path(Path::new(
            r"C:\Users\user\Programs\Codex"
        )));
    }

    #[test]
    fn accepts_rebranded_portable_with_codex_identity() {
        let root = write_root("rebrand", "ChatGPT.exe", Some("OpenAI.Codex"));
        let installed = detect_portable_install(&root).expect("codex identity accepted");
        assert_eq!(installed.version, "26.707.3748.0");
        assert_eq!(installed.source, "portable");
        cleanup(&root);
    }

    #[test]
    fn rejects_portable_with_foreign_identity() {
        // Same file shape as an unpacked ChatGPT Classic: entry exe + manifest,
        // but the identity is not OpenAI.Codex — never a Codex install.
        let root = write_root("classic", "ChatGPT.exe", Some("OpenAI.ChatGPT"));
        assert!(detect_portable_install(&root).is_none());
        cleanup(&root);
    }

    #[test]
    fn rejects_portable_without_manifest_identity() {
        // Without a manifest the gate falls back to the app.asar package-name
        // marker; this root has no asar at all, so it is not recognized.
        let root = write_root("no-manifest", "Codex.exe", None);
        assert!(detect_portable_install(&root).is_none());
        cleanup(&root);
    }

    #[test]
    fn accepts_manifestless_portable_with_codex_asar_marker() {
        // A user-unpacked official `app/` dir: no package-root manifest, but
        // the payload's asar carries the Codex package name — the supported
        // self-extracted layout must stay detectable/adoptable.
        let root = write_root("selfextracted", "ChatGPT.exe", None);
        let resources = root.join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        crate::app_version::write_test_asar(
            &resources.join("app.asar"),
            br#"{"version":"26.707.31428","name":"openai-codex-electron"}"#,
        );
        let installed = detect_portable_install(&root).expect("asar marker accepted");
        assert_eq!(installed.version, "26.707.31428");
        cleanup(&root);
    }

    #[test]
    fn rejects_manifestless_portable_with_foreign_asar_name() {
        // Same shape but a non-Codex Electron payload (e.g. an unpacked
        // Classic): the asar package name differs, so it is never adopted.
        let root = write_root("foreign-asar", "ChatGPT.exe", None);
        let resources = root.join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        crate::app_version::write_test_asar(
            &resources.join("app.asar"),
            br#"{"version":"1.2026.160","name":"chatgpt-desktop"}"#,
        );
        assert!(detect_portable_install(&root).is_none());
        cleanup(&root);
    }
}

#[cfg(test)]
mod github_rate_limit_tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    use std::{
        cell::Cell,
        process::{ExitStatus, Output},
    };

    fn output(success: bool, headers: &[u8]) -> Output {
        #[cfg(unix)]
        let status = ExitStatus::from_raw(if success { 0 } else { 22 << 8 });
        #[cfg(windows)]
        let status = ExitStatus::from_raw(if success { 0 } else { 22 });
        Output {
            status,
            stdout: headers.to_vec(),
            stderr: b"curl HTTP failure".to_vec(),
        }
    }

    fn route() -> NetworkConfig {
        NetworkConfig::custom(format!("http://{}.invalid:18441", uuid::Uuid::new_v4()))
    }

    #[test]
    fn a_confirmed_limit_prevents_another_transport_request_until_reset() {
        let network = route();
        let calls = Cell::new(0);
        let reset = crate::github_rate_limit::unix_now() + 300;
        let headers =
            format!("HTTP/2 403\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: {reset}\r\n\r\n");
        let first = fetch_text_with_output(
            "https://api.github.com/repos/test/repo/releases",
            &network,
            |_, _, _| {
                calls.set(calls.get() + 1);
                Ok(output(false, headers.as_bytes()))
            },
        )
        .unwrap_err();
        assert!(first
            .to_string()
            .contains(&format!("retry_after_unix={reset}")));
        let second = fetch_text_with_output(
            "https://api.github.com/repos/test/repo/releases?page=2",
            &network,
            |_, _, _| panic!("cooldown must stop the transport request"),
        )
        .unwrap_err();
        assert!(second
            .to_string()
            .contains("GitHub API rate limit exceeded"));
        assert_eq!(calls.get(), 1);
        let mirror = fetch_text_with_output(
            "https://codexapp.agentsmirror.com/latest/manifest",
            &network,
            |_, _, _| Ok(output(true, b"{}")),
        )
        .unwrap();
        assert_eq!(mirror, "{}");
    }

    #[test]
    fn successful_api_json_has_no_header_prefix() {
        let text = fetch_text_with_output(
            "https://api.github.com/repos/test/repo/releases",
            &route(),
            |_, _, _| {
                Ok(output(
                    true,
                    b"HTTP/2 200\r\nx-ratelimit-remaining: 12\r\n\r\n[]",
                ))
            },
        )
        .unwrap();
        assert_eq!(text, "[]");
    }

    #[test]
    fn ordinary_forbidden_does_not_start_a_rate_limit_cooldown() {
        let network = route();
        let calls = Cell::new(0);
        for _ in 0..2 {
            let error = fetch_text_with_output(
                "https://api.github.com/repos/test/repo/releases",
                &network,
                |_, _, _| {
                    calls.set(calls.get() + 1);
                    Ok(output(
                        false,
                        b"HTTP/2 403\r\nx-ratelimit-remaining: 20\r\n\r\n",
                    ))
                },
            )
            .unwrap_err();
            assert!(!error.to_string().contains("rate limit exceeded"));
        }
        assert_eq!(calls.get(), 2);
    }

    fn output_with_code(exit_code: i32, stdout: &[u8], stderr: &[u8]) -> Output {
        #[cfg(unix)]
        let status = ExitStatus::from_raw(exit_code << 8);
        #[cfg(windows)]
        let status = ExitStatus::from_raw(exit_code as u32);
        Output {
            status,
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    #[test]
    fn transient_partial_transfer_exit_18_retries_and_succeeds() {
        let network = route();
        let calls = Cell::new(0usize);
        let sleeps = Cell::new(0usize);
        let text = fetch_text_with_output_and_sleep(
            "https://codexapp.agentsmirror.com/latest/manifest",
            &network,
            |_, _, _| {
                let current = calls.get() + 1;
                calls.set(current);
                if current < 3 {
                    Ok(output_with_code(
                        18,
                        b"{\"partial\":",
                        b"curl: (18) transfer closed with 19936 bytes remaining to read",
                    ))
                } else {
                    Ok(output_with_code(0, br#"{"version":"26.1120.50957"}"#, b""))
                }
            },
            |_| sleeps.set(sleeps.get() + 1),
        )
        .unwrap();

        assert_eq!(text, r#"{"version":"26.1120.50957"}"#);
        assert_eq!(calls.get(), 3);
        assert_eq!(sleeps.get(), 2);
    }

    #[test]
    fn exhausted_partial_transfer_exit_18_reports_connectivity_diagnostic() {
        let network = route();
        let calls = Cell::new(0usize);
        let err = fetch_text_with_output_and_sleep(
            "https://codexapp.agentsmirror.com/latest/manifest",
            &network,
            |_, _, _| {
                calls.set(calls.get() + 1);
                Ok(output_with_code(
                    18,
                    b"",
                    b"curl: (18) transfer closed with 19936 bytes remaining to read",
                ))
            },
            |_| {},
        )
        .unwrap_err();

        assert_eq!(calls.get(), 3);
        let msg = err.to_string();
        assert!(msg.contains("exit=18"));
        assert!(msg.contains("proxy mode:"));
    }
}
