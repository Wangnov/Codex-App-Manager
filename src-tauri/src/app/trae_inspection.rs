use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::atomic_file::write_atomic;
use super::brand::SERVICE_BASE_URL;
use super::config_inspection::{CheckState, InspectedProcess, InspectionReport, InspectionSource};
use super::traecode_import::{TraeCodeImportOutcome, TraeCodeImportReport};

// The import API confirms model names, but does not provide a read-back of the
// active key, server, or default model. Preserve that distinction after restart.
#[derive(Serialize, Deserialize)]
struct ImportReceipt {
    recorded_at_unix: u64,
    models: Vec<String>,
}

fn receipt_path(data_dir: &Path, key: &str) -> PathBuf {
    let mut digest = Sha256::new();
    digest.update(SERVICE_BASE_URL.as_bytes());
    digest.update([0]);
    digest.update(key.as_bytes());
    let fingerprint: String = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    data_dir
        .join("traecode-imports")
        .join(format!("{fingerprint}.json"))
}

fn displayable_model(name: &str, key: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 512
        && !name.chars().any(char::is_control)
        && !name
            .split(['/', ':', '@', '+', ' '])
            .any(|part| part.to_ascii_lowercase().starts_with("sk-"))
        && !name.contains(key)
}

pub fn record_import(key: &str, report: &TraeCodeImportReport) -> io::Result<()> {
    if matches!(report.outcome, TraeCodeImportOutcome::FailedBeforeMutation) {
        return Ok(());
    }
    let dir =
        super::paths::data_dir().ok_or_else(|| io::Error::other("data directory unavailable"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    save_receipt(&dir, key, &report.added_models, now)
}

fn save_receipt(dir: &Path, key: &str, models: &[String], now: u64) -> io::Result<()> {
    let receipt = ImportReceipt {
        recorded_at_unix: now,
        models: models
            .iter()
            .filter(|name| displayable_model(name, key))
            .cloned()
            .collect(),
    };
    write_atomic(&receipt_path(dir, key), &serde_json::to_vec(&receipt)?)
}

fn load_receipt(path: &Path, key: &str) -> Result<ImportReceipt, CheckState> {
    // Imported selections are bounded at 256 IDs of up to 512 bytes each.
    const MAX_RECEIPT: u64 = 256 * 1024;
    let file = File::open(path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            CheckState::Unverified
        } else {
            CheckState::Unreadable
        }
    })?;
    let mut buf = Vec::new();
    file.take(MAX_RECEIPT + 1)
        .read_to_end(&mut buf)
        .map_err(|_| CheckState::Unreadable)?;
    if buf.len() as u64 > MAX_RECEIPT {
        return Err(CheckState::Invalid);
    }
    let receipt: ImportReceipt = serde_json::from_slice(&buf).map_err(|_| CheckState::Invalid)?;
    if receipt.recorded_at_unix == 0
        || receipt.models.len() > 256
        || !receipt
            .models
            .iter()
            .all(|name| displayable_model(name, key))
    {
        return Err(CheckState::Invalid);
    }
    Ok(receipt)
}

pub fn inspect(key: &str) -> InspectionReport {
    #[cfg(target_os = "windows")]
    let running = super::traecode_cdp::running_traecode_processes();
    #[cfg(not(target_os = "windows"))]
    let running = Vec::new();
    inspect_at(super::paths::data_dir().as_deref(), key, running)
}

fn inspect_at(dir: Option<&Path>, key: &str, running: Vec<(u32, PathBuf)>) -> InspectionReport {
    let mut processes: Vec<_> = running
        .into_iter()
        .filter_map(|(pid, path)| {
            Some(InspectedProcess {
                name: path.file_name()?.to_string_lossy().into_owned(),
                pid,
            })
        })
        .collect();
    processes.sort_by_key(|process| process.pid);
    let mut report = InspectionReport {
        source: InspectionSource::TraeProcess,
        processes,
        ..Default::default()
    };
    match dir
        .ok_or(CheckState::Unreadable)
        .and_then(|dir| load_receipt(&receipt_path(dir, key), key))
    {
        Ok(receipt) => {
            report.source = InspectionSource::LastImport;
            report.recorded_at_unix = Some(receipt.recorded_at_unix);
            if !receipt.models.is_empty() {
                report.model_state = CheckState::Present;
            }
            report.models = receipt.models;
        }
        Err(state) => report.model_state = state,
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_only_the_selected_keys_latest_confirmed_import() {
        let dir = std::env::temp_dir().join(format!("trae-check-{}", uuid::Uuid::new_v4()));
        let key = "example-fixture-token";
        let other = "different-key";
        let running = vec![(7, PathBuf::from("Trae CN.exe"))];
        let old = inspect_at(Some(&dir), key, running.clone());
        assert!(matches!(old.source, InspectionSource::TraeProcess));
        assert!(matches!(old.model_state, CheckState::Unverified));
        assert_eq!(
            (old.processes[0].name.as_str(), old.processes[0].pid),
            ("Trae CN.exe", 7)
        );
        assert!(!dir.exists());

        save_receipt(&dir, key, &["old-model".into()], 1).unwrap();
        save_receipt(
            &dir,
            key,
            &[
                "xai/grok".into(),
                "gemini:latest".into(),
                "vendor/A [vision] (preview)".into(),
                format!("custom/{key}"),
            ],
            2,
        )
        .unwrap();
        let latest = inspect_at(Some(&dir), key, vec![]);
        assert!(matches!(latest.source, InspectionSource::LastImport));
        assert!(matches!(latest.key_state, CheckState::Unverified));
        assert!(matches!(latest.service_state, CheckState::Unverified));
        assert!(latest.key_suffix.is_none());
        assert_eq!(
            latest.models,
            ["xai/grok", "gemini:latest", "vendor/A [vision] (preview)"]
        );
        assert_eq!(latest.recorded_at_unix, Some(2));
        assert!(inspect_at(Some(&dir), other, vec![]).models.is_empty());
        assert!(!fs::read_to_string(receipt_path(&dir, key))
            .unwrap()
            .contains(key));

        save_receipt(&dir, key, &[], 3).unwrap();
        let partial = inspect_at(Some(&dir), key, vec![]);
        assert!(partial.models.is_empty());
        assert_eq!(partial.recorded_at_unix, Some(3));
        fs::write(receipt_path(&dir, key), b"{broken").unwrap();
        assert!(matches!(
            inspect_at(Some(&dir), key, vec![]).model_state,
            CheckState::Invalid
        ));
        fs::remove_dir_all(dir).unwrap();
    }
}
