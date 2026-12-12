use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub mirror_base_url: String,
    pub install_root: String,
    pub preserve_user_data_by_default: bool,
    pub disable_codex_self_updates: bool,
    /// Codex UI locale for Chromium `--lang` and official `localeOverride`;
    /// `None` follows the system.
    pub locale: Option<String>,
    /// Only a confirmed supplementary translation requires a renderer connection.
    #[serde(skip)]
    pub(crate) locale_compatibility: bool,
    pub codex_launch_arguments: String,
    pub codex_launch_environment: String,
}

impl AppSettings {
    pub fn new(mirror_base_url: String, install_root: String) -> Self {
        Self {
            mirror_base_url,
            install_root,
            preserve_user_data_by_default: true,
            disable_codex_self_updates: false,
            locale: None,
            locale_compatibility: false,
            codex_launch_arguments: String::new(),
            codex_launch_environment: String::new(),
        }
    }

    pub fn has_codex_launch_options(&self) -> bool {
        self.locale
            .as_deref()
            .is_some_and(|locale| !locale.trim().is_empty())
            || !self.codex_launch_arguments.is_empty()
            || !self.codex_launch_environment.trim().is_empty()
    }
}
