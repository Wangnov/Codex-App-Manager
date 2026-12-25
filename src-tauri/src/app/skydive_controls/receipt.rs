//! Protect both the durable receipt and the failed-save retry with the
//! current Windows user's DPAPI. Bind the bytes to this installation. This
//! guards against editing or moving the record, not code running as the user.
use std::{path::Path, ptr};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use codex_win_engine::{skydive::ButtonFiles, InstalledWindowsCodex};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};

pub(super) const MAX_LENGTH: usize = 16 * 1024;

// Both the failed-save copy and DPAPI must use the same Windows path
// identity, including when there is no provenance entry to recover from.
pub(super) fn directory_key(app: &InstalledWindowsCodex) -> String {
    codex_win_engine::normalized_windows_path(Path::new(&app.path))
}

#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    version: String,
    arch: String,
    #[serde(flatten)]
    pub(super) files: ButtonFiles,
    #[serde(default)]
    stamp: Option<[[u64; 5]; 4]>,
}

impl Receipt {
    fn same_build(&self, app: &InstalledWindowsCodex) -> Option<bool> {
        if self.version != app.version {
            return Some(false);
        }
        Some(
            self.arch
                .eq_ignore_ascii_case(super::Session::architecture(app)?),
        )
    }

    pub(super) fn is_current(&self, app: &InstalledWindowsCodex) -> bool {
        self.stamp.is_some()
            && self.stamp == super::Session::install_stamp(Path::new(&app.path), &self.files)
    }
}

pub(crate) fn seal(app: &InstalledWindowsCodex, files: &ButtonFiles) -> Option<String> {
    let bytes = serde_json::to_vec(&Receipt {
        version: app.version.clone(),
        arch: super::Session::architecture(app)?.to_ascii_lowercase(),
        files: files.clone(),
        stamp: super::Session::install_stamp(Path::new(&app.path), files),
    })
    .ok()?;
    let encoded = STANDARD.encode(dpapi(app, bytes, true)?);
    (encoded.len() <= MAX_LENGTH).then_some(encoded)
}

pub(super) fn open(app: &InstalledWindowsCodex, receipt: &str) -> Option<Receipt> {
    let value = decode(app, receipt)?;
    value.same_build(app)?.then_some(value)
}

// version_key saturates large components and omits architecture. Keep the
// exact identity inside the protected payload so adoption can distinguish a
// real build change from a temporarily unreadable receipt at the same path.
pub(crate) fn different_build(app: &InstalledWindowsCodex, receipt: &str) -> bool {
    decode(app, receipt).and_then(|value| value.same_build(app)) == Some(false)
}

fn decode(app: &InstalledWindowsCodex, receipt: &str) -> Option<Receipt> {
    if receipt.len() > MAX_LENGTH {
        return None;
    }
    let bytes = STANDARD.decode(receipt).ok()?;
    serde_json::from_slice(&dpapi(app, bytes, false)?).ok()
}

fn dpapi(app: &InstalledWindowsCodex, mut data: Vec<u8>, seal: bool) -> Option<Vec<u8>> {
    if app.source != "portable" || data.is_empty() {
        return None;
    }
    let mut context =
        serde_json::to_vec(&("codex-app-manager/skydive/v1", directory_key(app))).ok()?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().ok()?,
        pbData: data.as_mut_ptr(),
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: context.len().try_into().ok()?,
        pbData: context.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: both slices live across the synchronous call. No prompts or
    // additional allocations for a description. DPAPI owns the output until
    // we copy it and free it with LocalFree.
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &input,
                ptr::null(),
                &entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                &entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_only_opens_for_its_installation_and_unmodified_data() {
        let mut app = InstalledWindowsCodex {
            path: r"C:\便携版\Codex".into(),
            version: "27.101.1000".into(),
            arch: Some("x64".into()),
            source: "portable".into(),
            package_family_name: None,
            installed_at: None,
        };
        let files: ButtonFiles = serde_json::from_value(serde_json::json!({
            "desktop": "01".repeat(32), "app": "02".repeat(32),
            "webview": "03".repeat(32), "skydive": "04".repeat(32),
        }))
        .unwrap();
        let receipt = seal(&app, &files).unwrap();
        assert_eq!(open(&app, &receipt).unwrap().files, files);
        app.arch = Some("arm64".into());
        assert!(open(&app, &receipt).is_none());
        assert!(different_build(&app, &receipt));
        assert!(!different_build(&app, "damaged"));
        app.arch = Some("X64".into());
        assert!(!different_build(&app, &receipt));
        assert_eq!(open(&app, &receipt).unwrap().files, files);
        assert!(open(&app, &STANDARD.encode(serde_json::to_vec(&files).unwrap())).is_none());
        let mut broken = STANDARD.decode(&receipt).unwrap();
        *broken.last_mut().unwrap() ^= 1;
        assert!(open(&app, &STANDARD.encode(broken)).is_none());
        assert!(open(&app, &"A".repeat(MAX_LENGTH + 1)).is_none());
        app.version.push('1');
        assert!(open(&app, &receipt).is_none());
        app.version.pop();
        app.path.push('2');
        assert!(open(&app, &receipt).is_none());
        app.path.pop();
        app.version = "26.1123.101703".into();
        let receipt = seal(&app, &files).unwrap();
        app.version = "26.1123.101704".into();
        assert_eq!(
            codex_win_engine::version_key(&app.version),
            codex_win_engine::version_key("26.1123.101703")
        );
        assert!(different_build(&app, &receipt));
        assert!(open(&app, &receipt).is_none());
        app.version = "26.1123.101703".into();
        app.source = "msix".into();
        assert!(open(&app, &receipt).is_none());
    }
}
