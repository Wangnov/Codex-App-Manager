//! File identities from the *signed* MSIX block map. Never learn them from a
//! running desktop or the writable files in a portable installation.
use std::{fs::File, io::Read, path::Path, sync::atomic::AtomicBool};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};

use crate::{AuthenticodeReport, EngineError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ButtonFiles {
    pub(super) desktop: String,
    pub(super) app: String,
    pub(super) webview: String,
    pub(super) skydive: String,
}

/// A transient lock failure should keep a verified download available for
/// a later attempt. A package lacking the button payload needs no retry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ButtonVerification {
    #[default]
    Unsupported,
    /// An unchanged network or redirected path can never be pinned.
    NeedsLocalCopy,
    Retry,
    Verified(ButtonFiles),
}

impl ButtonVerification {
    pub fn files(&self) -> Option<&ButtonFiles> {
        match self {
            Self::Verified(files) => Some(files),
            _ => None,
        }
    }
}

impl ButtonFiles {
    /// Hold the same package and parent directories across the Windows trust
    /// check and the block-map read. A package that cannot be pinned is still
    /// checked normally, but must not authorize a future debugging session.
    pub fn verify_package(
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<(AuthenticodeReport, ButtonVerification), EngineError> {
        Self::verify(path, false, || {
            crate::authenticode::verify_openai_authenticode_with_cancel(path, cancel)
        })
    }

    /// Migration runs during ordinary startup. Never use the much longer
    /// installation timeout for a best-effort cache lookup.
    #[cfg(windows)]
    pub fn from_cache(path: &Path, budget: std::time::Duration) -> Option<Self> {
        Self::verify(path, true, || {
            crate::authenticode::verify_with_timeout(path, None, budget)
        })
        .ok()?
        .1
        .files()
        .cloned()
    }

    fn verify(
        path: &Path,
        require_lock: bool,
        check: impl FnOnce() -> Result<AuthenticodeReport, EngineError>,
    ) -> Result<(AuthenticodeReport, ButtonVerification), EngineError> {
        #[cfg(windows)]
        let held = path.parent().and_then(|parent| {
            let dirs = super::launch::hold_directories(parent, false).ok()?;
            Some((super::launch::lock_binary(path).ok()?, dirs))
        });
        #[cfg(not(windows))]
        let held = File::open(path).ok().map(|file| (file, ()));
        // Only the installer still needs a signature report without pins.
        // Never run a verifier for an unusable startup cache entry.
        if require_lock && held.is_none() {
            return Err(EngineError::Msix("cannot lock cached package".into()));
        }
        let report = check()?;
        let files = match held {
            _ if !report.is_valid_openai() => ButtonVerification::Unsupported,
            #[cfg(windows)]
            None if super::unsupported_location(path) => ButtonVerification::NeedsLocalCopy,
            None => ButtonVerification::Retry,
            Some((file, _dirs)) => match Self::from_verified_msix(file) {
                Ok(Some(files)) => ButtonVerification::Verified(files),
                Ok(None) => ButtonVerification::Unsupported,
                Err(_) => ButtonVerification::Retry,
            },
        };
        Ok((report, files))
    }

    /// Only a successfully read package can establish that the button payload
    /// or whole-file hashes are absent. Keep the source on transient I/O errors.
    fn from_verified_msix(file: File) -> Result<Option<Self>, EngineError> {
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|err| EngineError::Msix(format!("open button package: {err}")))?;
        let mut manifest = String::new();
        archive
            .by_name("AppxManifest.xml")
            .map_err(|err| EngineError::Msix(format!("read button manifest: {err}")))?
            .take(2 * 1024 * 1024)
            .read_to_string(&mut manifest)
            .map_err(|err| EngineError::Msix(format!("decode button manifest: {err}")))?;
        let identity = crate::msix::parse_appx_manifest_xml(&manifest)?;
        crate::msix::canonical_codex_package_moniker(&identity)?;
        let Some(entry) = crate::msix::parse_appx_application_executable(&manifest) else {
            return Ok(None);
        };
        let map = crate::portable::read_appx_block_map_xml(&mut archive)?;
        Ok(map.and_then(|xml| Self::parse(&entry, &xml)))
    }

    fn parse(entry: &str, xml: &str) -> Option<Self> {
        let entry = entry.replace('\\', "/").to_ascii_lowercase();
        if !matches!(entry.as_str(), "app/chatgpt.exe" | "app/codex.exe") {
            return None;
        }
        let doc = roxmltree::Document::parse(xml).ok()?;
        let root = doc.root_element();
        if !root.has_tag_name("BlockMap")
            || root.attribute("HashMethod")? != "http://www.w3.org/2001/04/xmlenc#sha256"
        {
            return None;
        }
        let (mut desktop, mut app, mut webview, mut skydive) = (None, None, None, None);
        for file in root.children().filter(|n| n.has_tag_name("File")) {
            let name = file
                .attribute("Name")?
                .replace('\\', "/")
                .to_ascii_lowercase();
            let slot = match name.as_str() {
                path if path == entry => &mut desktop,
                "app/resources/app.asar" => &mut app,
                "app/resources/webview.asar" => &mut webview,
                "app/resources/skydive/skydive.exe" => &mut skydive,
                _ => continue,
            };
            let mut hashes = file.children().filter(|n| n.has_tag_name("FileHash"));
            let hash = hashes.next()?.attribute("Hash")?;
            if slot.is_some() || hashes.next().is_some() || hash.len() != 44 {
                return None;
            }
            let bytes: [u8; 32] = STANDARD.decode(hash).ok()?.try_into().ok()?;
            *slot = Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
        }
        Some(Self {
            desktop: desktop?,
            app: app?,
            webview: webview?,
            skydive: skydive?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_map() -> String {
        let mut xml = String::from(
            r#"<BlockMap HashMethod="http://www.w3.org/2001/04/xmlenc#sha256" xmlns:b4="http://schemas.microsoft.com/appx/2021/blockmap">"#,
        );
        for (i, path) in [
            r"app\ChatGPT.exe",
            "app/resources/app.asar",
            "app/resources/webview.asar",
            r"app\resources\skydive\Skydive.exe",
        ]
        .iter()
        .enumerate()
        {
            let hash = STANDARD.encode([i as u8; 32]);
            xml.push_str(&format!(r#"<File Name="{path}"><Block Hash="not-a-file-digest"/><b4:FileHash Hash="{hash}"/></File>"#));
        }
        xml + "</BlockMap>"
    }

    #[test]
    fn uses_all_four_signed_file_hashes_without_a_release_list() {
        let xml = block_map();
        let files = ButtonFiles::parse("app/ChatGPT.exe", &xml).unwrap();
        assert_eq!(files.desktop, "00".repeat(32));
        assert_eq!(files.app, "01".repeat(32));
        assert_eq!(files.webview, "02".repeat(32));
        assert_eq!(files.skydive, "03".repeat(32));
        assert_eq!(
            ButtonFiles::parse(r"App\Codex.exe", &xml.replace("ChatGPT", "Codex")),
            Some(files.clone())
        );
        let updated = xml.replace(&STANDARD.encode([3; 32]), &STANDARD.encode([5; 32]));
        assert_ne!(ButtonFiles::parse("app/ChatGPT.exe", &updated), Some(files));
    }

    #[test]
    fn unpinned_package_never_authorizes_a_session_and_can_retry_after_valid_signature() {
        let report = |trusted| {
            Ok(AuthenticodeReport {
                trusted,
                publisher_is_openai: true,
                status: String::new(),
                status_message: String::new(),
                subject: String::new(),
                issuer: String::new(),
                thumbprint: String::new(),
            })
        };
        let path = std::env::temp_dir().join(format!("absent-{}-skydive.msix", std::process::id()));
        let check = |trusted| {
            ButtonFiles::verify(&path, false, || report(trusted))
                .unwrap()
                .1
        };
        assert!(
            ButtonFiles::verify(&path, true, || panic!("unpinned cache verification")).is_err()
        );
        assert_eq!(check(true), ButtonVerification::Retry);
        assert_eq!(check(false), ButtonVerification::Unsupported);
        #[cfg(windows)]
        assert_eq!(
            ButtonFiles::verify(Path::new(r"\\server\share\Codex.msix"), false, || report(
                true
            ))
            .unwrap()
            .1,
            ButtonVerification::NeedsLocalCopy,
        );
        // A failed archive read is not evidence that the hashes are absent.
        let unreadable = std::env::current_exe().unwrap();
        assert_eq!(
            ButtonFiles::verify(&unreadable, false, || report(true))
                .unwrap()
                .1,
            ButtonVerification::Retry
        );
    }

    #[test]
    fn missing_ambiguous_or_invalid_digests_are_not_usable() {
        let xml = block_map();
        let digest = STANDARD.encode([1; 32]);
        for bad in [
            xml.replace("sha256", "sha384"),
            xml.replace("FileHash", "Other"),
            xml.replace("Skydive.exe", "Missing.exe"),
            xml.replace("webview.asar", "app.asar"),
            xml.replace(&digest, "garbage"),
            xml.replace(&digest, &STANDARD.encode([1; 31])),
            xml.replace(
                "</BlockMap>",
                r#"<File Name="APP/RESOURCES/App.asar"/></BlockMap>"#,
            ),
            xml.replace("</File>", r#"<b4:FileHash Hash="duplicate"/></File>"#),
        ] {
            assert!(ButtonFiles::parse("app/ChatGPT.exe", &bad).is_none());
        }
        assert!(ButtonFiles::parse("app/other.exe", &xml).is_none());
    }

    #[test]
    #[ignore = "requires CODEX_REAL_MSIX containing the portable Skydive payload"]
    fn real_msix_button_files_match_extracted_bytes() {
        let path = std::env::var_os("CODEX_REAL_MSIX").unwrap();
        let pins = ButtonFiles::from_verified_msix(File::open(&path).unwrap())
            .unwrap()
            .unwrap();
        let mut package = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let mut manifest = String::new();
        package
            .by_name("AppxManifest.xml")
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        let desktop = crate::msix::parse_appx_application_executable(&manifest)
            .unwrap()
            .replace('\\', "/");
        for (name, hash) in [
            (desktop.as_str(), pins.desktop),
            ("app/resources/app.asar", pins.app),
            ("app/resources/webview.asar", pins.webview),
            ("app/resources/skydive/Skydive.exe", pins.skydive),
        ] {
            let file = package.by_name(name).unwrap();
            assert_eq!(
                crate::download::sha256_reader(file).unwrap(),
                hash,
                "{name}"
            );
        }
    }
}
