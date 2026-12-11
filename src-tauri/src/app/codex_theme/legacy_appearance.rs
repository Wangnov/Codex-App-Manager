use super::native_paths;
use crate::errors::{AppError, CommandError};
use codex_theme_engine::native::{managed_state, read_backup_plan, NativeThemePaths, UnitPlan};
use serde::Serialize;

#[derive(Serialize)]
pub struct AppearanceField {
    key: &'static str,
    current: Option<String>,
    original: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearancePreview {
    config_path: String,
    fields: Vec<AppearanceField>,
}

fn inspect(paths: &NativeThemePaths) -> Result<Option<AppearancePreview>, AppError> {
    match std::fs::metadata(&paths.backup) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() => {}
        _ => return Err(AppError::Engine("无法读取旧版外观备份".into())),
    }
    let backup =
        read_backup_plan(paths).map_err(|_| AppError::Engine("外观备份格式无法识别".into()))?;
    let current = match std::fs::read_to_string(&paths.config) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(AppError::Engine("无法读取 Codex 配置".into())),
    };
    let now =
        managed_state(&current).map_err(|_| AppError::Engine("无法读取当前外观设置".into()))?;
    let fields = [
        (
            "appearanceTheme",
            now.appearance_theme,
            backup.appearance_theme,
        ),
        (
            "appearanceDarkCodeThemeId",
            now.dark_code_id,
            backup.dark_code_id,
        ),
        (
            "appearanceLightCodeThemeId",
            now.light_code_id,
            backup.light_code_id,
        ),
        (
            "desktop.appearanceDarkChromeTheme",
            now.dark_chrome,
            backup.dark_chrome,
        ),
        (
            "desktop.appearanceLightChromeTheme",
            now.light_chrome,
            backup.light_chrome,
        ),
    ]
    .into_iter()
    .filter_map(|(key, current, original)| {
        let original = match original {
            UnitPlan::Keep => return None,
            UnitPlan::Remove => None,
            UnitPlan::Set(value) => Some(value),
        };
        Some(AppearanceField {
            key,
            current,
            original,
        })
    })
    .collect();
    Ok(Some(AppearancePreview {
        config_path: paths.config.display().to_string(),
        fields,
    }))
}

#[tauri::command]
pub async fn legacy_appearance_preview() -> Result<Option<AppearancePreview>, CommandError> {
    tauri::async_runtime::spawn_blocking(|| inspect(&native_paths()?))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_theme_engine::native::backup_native_theme;

    #[test]
    fn compares_the_baseline_without_changing_either_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = NativeThemePaths {
            config: dir.path().join("config.toml"),
            backup: dir.path().join("backup.json"),
        };
        assert!(inspect(&paths).unwrap().is_none());
        std::fs::write(&paths.config, "appearanceTheme = \"light\"\n").unwrap();
        backup_native_theme(&paths).unwrap();
        let backup = std::fs::read(&paths.backup).unwrap();
        let changed = "appearanceTheme = \"dark\"\nappearanceDarkCodeThemeId = \"current\"\nmodel = \"private\"\n";
        std::fs::write(&paths.config, changed).unwrap();
        let report = inspect(&paths).unwrap().unwrap();
        assert_eq!(
            report.fields[0].current.as_deref(),
            Some("appearanceTheme = \"dark\"")
        );
        assert_eq!(
            report.fields[0].original.as_deref(),
            Some("appearanceTheme = \"light\"")
        );
        assert!(report.fields[1].original.is_none());
        assert!(!serde_json::to_string(&report).unwrap().contains("private"));
        assert_eq!(std::fs::read_to_string(&paths.config).unwrap(), changed);
        assert_eq!(std::fs::read(&paths.backup).unwrap(), backup);
        std::fs::remove_file(&paths.config).unwrap();
        assert!(inspect(&paths).unwrap().unwrap().fields[0]
            .current
            .is_none());
        std::fs::write(&paths.backup, "{invalid").unwrap();
        assert!(inspect(&paths).is_err());
    }
}
