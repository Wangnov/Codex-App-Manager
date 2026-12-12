//! Manager-owned Codex renderer localization payload.
//!
//! Supplements the official catalog and also works when the account has no
//! renderer i18n provider. Plugin descriptions have a narrower scope than UI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::{Result, ThemeEngineError};

const RUNTIME_TEMPLATE: &str = include_str!("runtime/locale-runtime.js");

const UI_CATALOG: &str = include_str!("runtime/zh-cn.json");
const PLUGIN_CATALOG: &str = include_str!("runtime/zh-cn-plugins.json");
const CATALOG_NOTICE: &str = include_str!("runtime/codex-zh-CN-LICENSE.txt");

#[derive(Debug, Clone)]
pub struct LocalePayload {
    pub payload: String,
    pub stamp: String,
    pub catalog_entries: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocaleRuntimeReport {
    pub version: u32,
    pub stamp: String,
    pub observer_active: bool,
    pub catalog_entries: usize,
    pub translated_nodes: usize,
}

pub fn validate_runtime_installation(
    payload: &LocalePayload,
    report: &LocaleRuntimeReport,
) -> Result<()> {
    if report.version != 1
        || report.stamp != payload.stamp
        || !report.observer_active
        || report.catalog_entries != payload.catalog_entries
    {
        return Err(ThemeEngineError::Cdp(
            "codex-locale-runtime-install-failed: runtime verification mismatch".to_string(),
        ));
    }
    Ok(())
}

pub fn validate_runtime_report(
    payload: &LocalePayload,
    report: &LocaleRuntimeReport,
) -> Result<()> {
    validate_runtime_installation(payload, report)?;
    if report.translated_nodes == 0 {
        return Err(ThemeEngineError::Cdp(
            "codex-locale-zero-translated-ui: compatibility runtime translated no visible UI"
                .to_string(),
        ));
    }
    Ok(())
}

pub fn build_zh_cn_payload() -> Result<LocalePayload> {
    let parse = |raw: &str| {
        serde_json::from_str::<BTreeMap<String, String>>(raw)
            .map_err(|error| ThemeEngineError::Theme(format!("locale catalog parse: {error}")))
    };
    let ui = parse(UI_CATALOG)?;
    let plugins = parse(PLUGIN_CATALOG)?;
    let catalog_entries = ui.len() + plugins.len();
    let catalog_json = serde_json::to_string(&serde_json::json!({"ui": ui, "plugins": plugins}))
        .map_err(|error| ThemeEngineError::Theme(format!("locale catalog serialize: {error}")))?;
    let mut hasher = Sha1::new();
    hasher.update(RUNTIME_TEMPLATE.as_bytes());
    hasher.update(catalog_json.as_bytes());
    let digest = hasher.finalize();
    let short = digest[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let stamp = format!("cam-locale-v1:zh-CN:{short}");
    let stamp_json = serde_json::to_string(&stamp)
        .map_err(|error| ThemeEngineError::Theme(format!("locale stamp serialize: {error}")))?;
    let runtime = RUNTIME_TEMPLATE
        .replace("__CAM_LOCALE_CATALOG__", &catalog_json)
        .replace("__CAM_LOCALE_STAMP__", &stamp_json);
    let payload = format!("/*\n{CATALOG_NOTICE}\n*/\n{runtime}");

    Ok(LocalePayload {
        payload,
        stamp,
        catalog_entries,
    })
}

pub const CURRENT_LOCALE_REPORT_EXPRESSION: &str =
    r#"window.__camLocaleRuntimeV1?.report?.() ?? null"#;

pub const REMOVE_LOCALE_EXPRESSION: &str = r#"(() => {
  const runtime = window.__camLocaleRuntimeV1;
  if (runtime?.remove) runtime.remove();
  else document.documentElement?.removeAttribute("data-cam-locale");
  return !window.__camLocaleRuntimeV1;
})()"#;
