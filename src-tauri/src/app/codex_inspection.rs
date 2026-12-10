use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde_json::Value as Json;
use toml::Value as Toml;
use url::Url;

use super::config_inspection::{CheckState, InspectedFile, InspectionReport, InspectionSource};
use super::orange_api::ORANGE_BASE_URL;

// The writer replaces these files atomically. A handle that shares reads but
// denies deletes prevents that replacement, even though parsing succeeds.
#[cfg(windows)]
fn blocks_replacement(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
        .is_err_and(|error| matches!(error.raw_os_error(), Some(32 | 33)))
}

fn inspect_file<T>(
    path: &Path,
    files: &mut Vec<InspectedFile>,
    parse: impl FnOnce(&[u8]) -> Option<T>,
) -> Result<T, CheckState> {
    const MAX_BYTES: u64 = 8 * 1024 * 1024;
    let io_state = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => CheckState::Missing,
        #[cfg(windows)]
        _ if matches!(error.raw_os_error(), Some(32 | 33)) => CheckState::Locked,
        _ => CheckState::Unreadable,
    };
    let value = (|| {
        let metadata = fs::symlink_metadata(path).map_err(io_state)?;
        if !metadata.is_file() || metadata.len() > MAX_BYTES {
            return Err(CheckState::Invalid);
        }
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(io_state)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_state)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(CheckState::Invalid);
        }
        parse(&bytes).ok_or(CheckState::Invalid)
    })();
    files.push(InspectedFile {
        path: path.to_string_lossy().into_owned(),
        state: match &value {
            Err(state) => *state,
            #[cfg(windows)]
            Ok(_) if blocks_replacement(path) => CheckState::Locked,
            Ok(_) => CheckState::Present,
        },
    });
    value
}

fn contains_key(text: &str, keys: &[&str]) -> bool {
    keys.iter()
        .any(|key| !key.is_empty() && text.contains(*key))
}

fn inspect_endpoint(raw: &str, keys: &[&str], report: &mut InspectionReport) {
    let Ok(url) = Url::parse(raw) else {
        report.service_state = CheckState::Invalid;
        return;
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.bytes().any(|b| b.is_ascii_control())
    {
        report.service_state = CheckState::Invalid;
        return;
    }
    let path = url.path().trim_end_matches('/');
    let origin = url.origin().ascii_serialization();
    if contains_key(&origin, keys) {
        report.service_state = CheckState::Invalid;
        return;
    }
    // A private gateway may embed a credential in a custom URL path.
    report.service_url = Some(if path == "/v1" {
        format!("{origin}/v1")
    } else {
        origin
    });
    report.service_state = if url.as_str().trim_end_matches('/')
        == format!("{}/v1", ORANGE_BASE_URL.trim_end_matches('/'))
    {
        CheckState::Match
    } else {
        CheckState::Mismatch
    };
}

fn file_key_applies(config: &Toml, provider: Option<&Toml>, builtin: bool) -> bool {
    let file_store = config
        .get("cli_auth_credentials_store")
        .is_none_or(|v| v.as_str() == Some("file"));
    let api_login = config
        .get("forced_login_method")
        .is_none_or(|v| v.as_str() == Some("api"));
    if !file_store || !api_login {
        return false;
    }
    if let Some(provider) = provider {
        if [
            "env_key",
            "experimental_bearer_token",
            "auth",
            "aws",
            "gateway_oauth",
        ]
        .iter()
        .any(|k| provider.get(*k).is_some())
        {
            return false;
        }
        for name in ["http_headers", "env_http_headers"] {
            if let Some(headers) = provider.get(name) {
                if headers.as_table().is_none_or(|table| {
                    table.keys().any(|k| {
                        k.eq_ignore_ascii_case("authorization")
                            || k.eq_ignore_ascii_case("api-key")
                            || k.eq_ignore_ascii_case("x-api-key")
                    })
                }) {
                    return false;
                }
            }
        }
        return provider.get("requires_openai_auth").and_then(Toml::as_bool) == Some(true);
    }
    builtin
}

fn key_suffix(key: &str) -> Option<String> {
    if key.len() <= 4 || !key.is_ascii() || key.bytes().any(|b| !b.is_ascii_graphic()) {
        return None;
    }
    Some(key[key.len() - 4..].to_owned())
}

pub fn inspect_at(home: &Path, selected_key: &str) -> InspectionReport {
    let mut report = InspectionReport {
        source: InspectionSource::CodexFiles,
        ..Default::default()
    };
    let config = inspect_file(&home.join("config.toml"), &mut report.files, |bytes| {
        let config = toml::from_str::<Toml>(std::str::from_utf8(bytes).ok()?).ok()?;
        // Current Codex rejects the legacy root profile selector. The writer migrates it.
        (config.is_table() && config.get("profile").is_none()).then_some(config)
    });
    let doc = config.as_ref().ok();
    let id = doc.and_then(|config| match config.get("model_provider") {
        None => Some("openai"),
        Some(v) => v.as_str(),
    });
    let builtin = id == Some("openai");
    let provider = id.and_then(|id| doc?.get("model_providers")?.get(id));
    let use_file_key = doc.map(|config| file_key_applies(config, provider, builtin));
    let auth_path = home.join("auth.json");
    let auth = if use_file_key == Some(false) {
        // The selected credential source does not use auth.json. A stale, absent
        // or locked file must not prompt a rewrite of this external configuration.
        report.files.push(InspectedFile {
            path: auth_path.to_string_lossy().into_owned(),
            state: CheckState::Unverified,
        });
        Err(CheckState::Unverified)
    } else {
        inspect_file(&auth_path, &mut report.files, |bytes| {
            serde_json::from_slice::<Json>(bytes)
                .ok()
                .filter(Json::is_object)
        })
    };
    let local_key = auth
        .as_ref()
        .ok()
        .and_then(|a| a.get("OPENAI_API_KEY"))
        .and_then(Json::as_str);
    let keys = [selected_key, local_key.unwrap_or_default()];
    match &config {
        Ok(config) => {
            match config.get("model") {
                None => report.model_state = CheckState::Missing,
                Some(value) => {
                    let model = value.as_str().filter(|m| {
                        m.trim() == *m
                            && super::codex_model_config::valid_model_id(m)
                            && !m.contains("://")
                            && !m.to_ascii_lowercase().starts_with("sk-")
                            && !contains_key(m, &keys)
                    });
                    if let Some(model) = model {
                        report.models.push(model.to_owned());
                        report.model_state = CheckState::Present;
                    } else {
                        report.model_state = CheckState::Invalid;
                    }
                }
            }
            // A matching unused provider does not determine this Codex session's endpoint.
            let endpoint = if builtin && provider.is_none() {
                config.get("openai_base_url")
            } else {
                provider.and_then(|p| p.get("base_url"))
            };
            if let Some(endpoint) = endpoint.and_then(Toml::as_str) {
                inspect_endpoint(endpoint, &keys, &mut report);
            } else if endpoint.is_none() && builtin {
                // Its built-in fallback depends on the authentication mode and can
                // also be overridden outside these files.
                report.service_state = CheckState::Unverified;
            } else {
                report.service_state = CheckState::Invalid;
            }
        }
        Err(state) => {
            report.model_state = *state;
            report.service_state = *state;
        }
    };
    report.key_state = match auth {
        Err(state) => state,
        Ok(ref auth) if use_file_key == Some(true) => {
            let api_mode = match auth.get("auth_mode") {
                Some(mode) => mode.as_str() == Some("apikey"),
                None => auth.get("tokens").is_none_or(Json::is_null),
            };
            match (api_mode, local_key, auth.get("OPENAI_API_KEY")) {
                (false, _, _) => CheckState::Unverified,
                (true, Some(key), _) if !key.is_empty() => {
                    report.key_suffix = key_suffix(key);
                    if key == selected_key {
                        CheckState::Match
                    } else {
                        CheckState::Mismatch
                    }
                }
                (true, None, Some(v)) if !v.is_null() => CheckState::Invalid,
                _ => CheckState::Missing,
            }
        }
        _ => CheckState::Unverified,
    };
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::codex_model_config::{merge_codex_auth, merge_codex_config, CATALOG_NAME};
    use std::path::PathBuf;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("test-data")
                .join(format!("inspect-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
            fs::write(self.0.join(name), contents).unwrap();
        }

        fn generated(&self, key: &str) {
            let url = format!("{}/v1", ORANGE_BASE_URL.trim_end_matches('/'));
            let config =
                merge_codex_config(None, &url, &self.0.join(CATALOG_NAME), "gpt-5").unwrap();
            self.write("config.toml", config);
            self.write("auth.json", merge_codex_auth(None, key).unwrap());
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn compares_complete_keys_without_mutating_or_disclosing_them() {
        let files = Fixture::new();
        let key = "sk-test-current-7890";
        files.generated(key);
        let config = fs::read(files.0.join("config.toml")).unwrap();
        let report = inspect_at(&files.0, key);
        assert_eq!(report.key_state, CheckState::Match);
        assert_eq!(report.service_state, CheckState::Match);
        assert_eq!(report.model_state, CheckState::Present);
        assert_eq!(report.models, ["gpt-5"]);
        assert_eq!(report.key_suffix.as_deref(), Some("7890"));
        assert!(report.files.iter().all(|f| f.state == CheckState::Present));
        assert!(!serde_json::to_string(&report).unwrap().contains(key));
        let other = inspect_at(&files.0, "sk-test-other-7890");
        assert_eq!(other.key_state, CheckState::Mismatch);
        assert_eq!(fs::read(files.0.join("config.toml")).unwrap(), config);
        assert_eq!(
            fs::read(files.0.join("auth.json")).unwrap(),
            merge_codex_auth(None, key).unwrap()
        );
    }

    #[test]
    fn reads_only_the_selected_provider_and_masks_custom_paths() {
        let files = Fixture::new();
        files.write("auth.json", br#"{"OPENAI_API_KEY":"sk-fixture-1234"}"#);
        files.write(
            "config.toml",
            format!(
                r#"model="gpt-5"
model_provider="other"
openai_base_url="{ORANGE_BASE_URL}/v1"
[model_providers.app_manager]
base_url="{ORANGE_BASE_URL}/v1"
[model_providers.other]
base_url="https://other.invalid/secret-path"
env_key="TEST_FIXTURE"
"#
            ),
        );
        let report = inspect_at(&files.0, "sk-fixture-1234");
        assert_eq!(report.service_url.as_deref(), Some("https://other.invalid"));
        assert_eq!(report.service_state, CheckState::Mismatch);
        assert_eq!(report.key_state, CheckState::Unverified);
        assert!(report.key_suffix.is_none());
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("secret-path"));
    }

    #[test]
    fn distinguishes_invalid_and_missing_files() {
        let files = Fixture::new();
        let report = inspect_at(&files.0, "irrelevant");
        assert!(report.files.iter().all(|f| f.state == CheckState::Missing));
        assert_eq!(fs::read_dir(&files.0).unwrap().count(), 0);
        files.write("config.toml", "model = [");
        files.write("auth.json", "[]");
        let report = inspect_at(&files.0, "irrelevant");
        assert!(report.files.iter().all(|f| f.state == CheckState::Invalid));
        assert_eq!(report.model_state, CheckState::Invalid);
        assert_eq!(report.key_state, CheckState::Invalid);
    }

    #[test]
    #[cfg(windows)]
    fn exclusive_open_reports_a_lock_and_rechecking_after_close_succeeds() {
        use std::os::windows::fs::OpenOptionsExt;
        let files = Fixture::new();
        files.generated("sk-lock-fixture");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(files.0.join("auth.json"))
            .unwrap();
        let report = inspect_at(&files.0, "sk-lock-fixture");
        assert_eq!(report.key_state, CheckState::Locked);
        assert_eq!(report.files[1].state, CheckState::Locked);
        drop(lock);
        assert_eq!(
            inspect_at(&files.0, "sk-lock-fixture").key_state,
            CheckState::Match
        );
    }

    #[test]
    #[cfg(windows)]
    fn readable_file_can_block_replacement_while_showing_the_configured_value() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let files = Fixture::new();
        files.generated("sk-readable-lock");
        let path = files.0.join("config.toml");
        let guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&path)
            .unwrap();
        let before = fs::read(&path).unwrap();
        let report = inspect_at(&files.0, "sk-readable-lock");
        assert_eq!(report.files[0].state, CheckState::Locked);
        assert_eq!(report.models, ["gpt-5"]);
        assert_eq!(report.service_state, CheckState::Match);
        assert_eq!(report.key_state, CheckState::Match);
        drop(guard);
        assert_eq!(
            inspect_at(&files.0, "sk-readable-lock").files[0].state,
            CheckState::Present
        );
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[test]
    fn alternate_auth_settings_do_not_report_a_stale_file_key_as_active() {
        let files = Fixture::new();
        files.write("auth.json", br#"{"OPENAI_API_KEY":"sk-unchanged"}"#);
        for setting in [
            "cli_auth_credentials_store='keyring'",
            "forced_login_method='chatgpt'",
            "profile='legacy'",
        ] {
            files.write("config.toml", setting);
            let report = inspect_at(&files.0, "sk-unchanged");
            assert_eq!(report.key_state, CheckState::Unverified);
            assert!(report.key_suffix.is_none());
        }
        files.write("config.toml", "");
        files.write(
            "auth.json",
            br#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"sk-unchanged"}"#,
        );
        assert_eq!(
            inspect_at(&files.0, "sk-unchanged").key_state,
            CheckState::Unverified
        );
    }

    #[test]
    fn externally_managed_keys_do_not_require_a_valid_auth_file() {
        let files = Fixture::new();
        files.write("config.toml", "model_provider='external'\n[model_providers.external]\nenv_key='MY_TEST_KEY'\nbase_url='https://other.invalid/v1'");
        for contents in [None, Some("{broken")] {
            if let Some(contents) = contents {
                files.write("auth.json", contents);
            }
            let report = inspect_at(&files.0, "sk-other");
            assert_eq!(report.key_state, CheckState::Unverified);
            assert_eq!(report.files[1].state, CheckState::Unverified);
            assert!(report.key_suffix.is_none());
        }
    }

    #[test]
    fn accepts_writer_supported_model_ids_and_suppresses_embedded_credentials() {
        let files = Fixture::new();
        files.write("auth.json", br#"{"OPENAI_API_KEY":"sk-fixture-original"}"#);
        for model in ["gpt-5.5+fast", "gpt-别名 (fast)"] {
            let config = merge_codex_config(
                None,
                &format!("{ORANGE_BASE_URL}/v1"),
                &files.0.join(CATALOG_NAME),
                model,
            )
            .unwrap();
            files.write("config.toml", config);
            let report = inspect_at(&files.0, "another-secret");
            assert_eq!(report.models, [model]);
            assert_eq!(report.model_state, CheckState::Present);
        }
        for secret in ["sk-fixture-original", "another-secret"] {
            files.write("config.toml", format!("model='gpt-5.5+{secret}'"));
            let report = inspect_at(&files.0, "another-secret");
            assert_eq!(report.model_state, CheckState::Invalid);
            assert!(!serde_json::to_string(&report).unwrap().contains(secret));
        }
    }

    #[test]
    fn rejects_credentialed_endpoints_and_never_returns_a_whole_short_key() {
        let files = Fixture::new();
        files.write("auth.json", br#"{"OPENAI_API_KEY":"abc"}"#);
        for url in [
            "https://foo:secret-marker@other.invalid/v1",
            "https://other.invalid/v1?token=secret-marker",
        ] {
            files.write("config.toml", format!("openai_base_url='{url}'"));
            let report = inspect_at(&files.0, "abc");
            assert_eq!(report.service_state, CheckState::Invalid);
            assert!(report.service_url.is_none());
            assert_eq!(report.key_state, CheckState::Match);
            assert!(report.key_suffix.is_none());
            assert!(!serde_json::to_string(&report)
                .unwrap()
                .contains("secret-marker"));
        }
    }
}
