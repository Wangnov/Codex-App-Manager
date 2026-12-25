use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::path::PathBuf;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use crate::process::{hidden_command, run_capturing, RunLimits};
use crate::EngineError;

// Verifying a full Store package (or both bundled binaries) can hash hundreds
// of MiB and fetch the certificate chain. Keep a hard deadline, independent
// of the short PowerShell inventory probes.
#[cfg(windows)]
pub(crate) const SIGNATURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

// The mirror currently serves Store-re-signed MSIX packages; add a separate
// exact direct-signing anchor here if the Windows source changes in the future.
pub const OPENAI_MARKETPLACE_PUBLISHER_SUBJECT: &str =
    "cn=50bdfd77-8903-4850-9ffe-6e8522f64d5b";
#[cfg(any(windows, test))]
const MICROSOFT_MARKETPLACE_ISSUER_CN_PREFIX: &str = "cn=microsoft marketplace ca";
#[cfg(any(windows, test))]
const MICROSOFT_MARKETPLACE_ISSUER_ORG: &str = "o=microsoft corporation";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticodeReport {
    pub trusted: bool,
    pub publisher_is_openai: bool,
    pub status: String,
    pub status_message: String,
    pub subject: String,
    pub issuer: String,
    pub thumbprint: String,
}

impl AuthenticodeReport {
    pub fn is_valid_openai(&self) -> bool {
        self.trusted && self.publisher_is_openai
    }
}

#[cfg(any(windows, test))]
fn normalized_dn_components(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|component| component.trim().to_ascii_lowercase())
        .filter(|component| !component.is_empty())
        .collect()
}

#[cfg(any(windows, test))]
fn has_pinned_marketplace_issuer(issuer: &str) -> bool {
    let components = normalized_dn_components(issuer);
    components
        .iter()
        .any(|component| component.starts_with(MICROSOFT_MARKETPLACE_ISSUER_CN_PREFIX))
        && components
            .iter()
            .any(|component| component == MICROSOFT_MARKETPLACE_ISSUER_ORG)
}

#[cfg(any(windows, test))]
fn is_pinned_openai_publisher(subject: &str, issuer: &str) -> bool {
    let subject = subject.trim().to_ascii_lowercase();
    subject == OPENAI_MARKETPLACE_PUBLISHER_SUBJECT && has_pinned_marketplace_issuer(issuer)
}

#[cfg(any(windows, test))]
fn report_from_json(json: &str) -> Result<AuthenticodeReport, EngineError> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| EngineError::Authenticode(format!("PowerShell JSON: {e}")))?;
    let s = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let status = s("status");
    let subject = s("subject");
    let issuer = s("issuer");
    let publisher_is_openai = is_pinned_openai_publisher(&subject, &issuer);

    Ok(AuthenticodeReport {
        trusted: status.eq_ignore_ascii_case("Valid"),
        publisher_is_openai,
        status,
        status_message: s("statusMessage"),
        subject,
        issuer,
        thumbprint: s("thumbprint"),
    })
}

#[cfg(windows)]
pub(crate) fn powershell_exe() -> PathBuf {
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

// PowerShell custom-object casts are rejected by ConstrainedLanguage. A plain
// hashtable serializes to the same JSON shape while remaining usable under
// AppLocker / WDAC-managed sessions.
#[cfg(windows)]
const AUTHENTICODE_REPORT_PROJECTION: &str = r#"
@{
  status = [string]$sig.Status
  statusMessage = [string]$sig.StatusMessage
  subject = if ($sig.SignerCertificate) { [string]$sig.SignerCertificate.Subject } else { '' }
  issuer = if ($sig.SignerCertificate) { [string]$sig.SignerCertificate.Issuer } else { '' }
  thumbprint = if ($sig.SignerCertificate) { [string]$sig.SignerCertificate.Thumbprint } else { '' }
} | ConvertTo-Json -Compress
"#;

#[cfg(windows)]
fn authenticode_script() -> String {
    format!(
        r#"
$ErrorActionPreference = 'Stop'
$securityModule = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1'
Import-Module $securityModule -ErrorAction Stop
# A scanner can briefly hold the downloaded MSIX. Retry only sharing and
# lock violations, under the original cancellable process deadline.
for ($retry = 0; ; $retry++) {{
  try {{
    $sig = Get-AuthenticodeSignature -LiteralPath $env:CAM_AUTHENTICODE_INPUT
    break
  }} catch {{
    if ($retry -ge 12 -or $_.Exception.HResult -notin 0x80070020, 0x80070021) {{ throw }}
    Start-Sleep -Seconds 5
  }}
}}
{report_projection}
"#,
        report_projection = AUTHENTICODE_REPORT_PROJECTION,
    )
}

// Pass the native path as data, even for an offline package or a user
// directory whose name includes characters interpreted by PowerShell.
#[cfg(windows)]
fn authenticode_command(path: &Path, script: &str) -> std::process::Command {
    let mut command = hidden_command(powershell_exe());
    command.env("CAM_AUTHENTICODE_INPUT", path).args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    command
}

pub fn verify_openai_authenticode(path: &Path) -> Result<AuthenticodeReport, EngineError> {
    verify_openai_authenticode_with_cancel(path, None)
}

#[cfg(windows)]
pub fn verify_openai_authenticode_with_cancel(
    path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<AuthenticodeReport, EngineError> {
    verify_with_timeout(path, cancel, SIGNATURE_TIMEOUT)
}

#[cfg(windows)]
pub(crate) fn verify_with_timeout(
    path: &Path,
    cancel: Option<&AtomicBool>,
    timeout: std::time::Duration,
) -> Result<AuthenticodeReport, EngineError> {
    log::info!("Authenticode verification start");
    let command = authenticode_command(path, &authenticode_script());
    let output = run_capturing(command, RunLimits::total(timeout), cancel).map_err(|e| {
        EngineError::Authenticode(format!("Get-AuthenticodeSignature: {}", e.message()))
    })?;

    if !output.status.success() {
        let err = EngineError::Authenticode(format!(
            "Get-AuthenticodeSignature failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
        log::error!("Authenticode verification failed error={err}");
        return Err(err);
    }

    let report = report_from_json(String::from_utf8_lossy(&output.stdout).trim())?;
    if report.is_valid_openai() {
        let signer = &report.subject;
        log::info!("Authenticode verification passed signer={signer}");
    } else {
        log::error!(
            "Authenticode verification failed error=status={} subject={}",
            report.status,
            report.subject
        );
    }
    Ok(report)
}

#[cfg(not(windows))]
pub fn verify_openai_authenticode_with_cancel(
    _path: &Path,
    _cancel: Option<&AtomicBool>,
) -> Result<AuthenticodeReport, EngineError> {
    log::info!("Authenticode verification start");
    log::error!("Authenticode verification failed error=unsupported-platform");
    Ok(AuthenticodeReport {
        trusted: false,
        publisher_is_openai: false,
        status: "unsupported-platform".to_string(),
        status_message: "Authenticode verification is only available on Windows".to_string(),
        subject: String::new(),
        issuer: String::new(),
        thumbprint: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::report_from_json;

    #[test]
    fn rejects_direct_openai_subject_without_marketplace_anchor() {
        let report = report_from_json(
            r#"{
              "status":"Valid",
              "statusMessage":"Signature verified.",
              "subject":"CN=OpenAI OpCo, LLC, O=OpenAI OpCo, LLC, C=US",
              "issuer":"CN=Trusted CA",
              "thumbprint":"ABC"
            }"#,
        )
        .unwrap();
        assert!(!report.is_valid_openai());
    }

    #[test]
    fn accepts_current_store_publisher_guid_for_codex() {
        let report = report_from_json(
            r#"{
              "status":"Valid",
              "statusMessage":"Signature verified.",
              "subject":"CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B",
              "issuer":"CN=Microsoft Marketplace CA G 028, O=Microsoft Corporation, C=US",
              "thumbprint":"ABC"
            }"#,
        )
        .unwrap();
        assert!(report.is_valid_openai());
    }

    #[test]
    fn rejects_marketplace_subject_with_wrong_issuer() {
        let report = report_from_json(
            r#"{
              "status":"Valid",
              "statusMessage":"Signature verified.",
              "subject":"CN=50BDFD77-8903-4850-9FFE-6E8522F64D5B",
              "issuer":"CN=Contoso Marketplace CA, O=Contoso, C=US",
              "thumbprint":"ABC"
            }"#,
        )
        .unwrap();
        assert!(!report.is_valid_openai());
    }

    #[cfg(windows)]
    #[test]
    fn authenticode_retries_only_transient_file_locks() {
        let path = std::path::Path::new(r"C:\本地 [1]\O’Neill's Codex.msix");
        let script = super::authenticode_script();
        assert!(!script.contains("Neill"));
        // Exercise the production script with a deterministic lock sequence.
        // A rejected signature must be returned unchanged, with no more retries.
        let fixture = r#"
function Start-Sleep { param($Seconds) }
function Get-AuthenticodeSignature {
  param($LiteralPath)
  if (!$LiteralPath -or $LiteralPath -cne $env:CAM_AUTHENTICODE_INPUT) { throw 'wrong verification path' }
  $script:calls++
  if ($script:calls -le $errors.Count) {
    throw [System.IO.IOException]::new('test', $errors[$script:calls - 1])
  }
  @{ Status = 'HashMismatch' }
}
"#;
        let test = format!(
            r#"
{fixture}
$verify = {{ {script} }}
$calls = 0
$errors = @(0x80070020, 0x80070021)
$report = & $verify | ConvertFrom-Json
if ($calls -ne 3 -or $report.status -ne 'HashMismatch') {{ exit 1 }}
$calls = 0
$errors = @(0x80070005)
try {{ & $verify; exit 2 }} catch {{ if ($calls -ne 1 -or $_.Exception.HResult -ne 0x80070005) {{ exit 3 }} }}
$calls = 0
$errors = @(0x80070020) * 20
try {{ & $verify; exit 4 }} catch {{ if ($calls -ne 13 -or $_.Exception.HResult -ne 0x80070020) {{ exit 5 }} }}
exit 0
"#
        );
        let output = super::authenticode_command(path, &test)
            .output()
            .expect("run Authenticode retry fixture");
        assert!(
            output.status.success(),
            "retry fixture failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(windows)]
    #[test]
    fn authenticode_script_runs_in_constrained_language() {
        let path = std::env::current_exe().expect("resolve current test executable");
        let production_script = super::authenticode_script();
        let script = format!(
            r#"$ErrorActionPreference = 'Stop'
$ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'
if ($ExecutionContext.SessionState.LanguageMode -ne 'ConstrainedLanguage') {{
  throw 'failed to enter ConstrainedLanguage'
}}
{production_script}
"#,
            production_script = production_script,
        );
        let output = super::authenticode_command(&path, &script)
            .output()
            .expect("run constrained-language Authenticode script");
        assert!(
            output.status.success(),
            "Authenticode script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = report_from_json(String::from_utf8_lossy(&output.stdout).trim())
            .expect("parse constrained-language Authenticode report");
        assert!(!report.status.is_empty());
    }
}
