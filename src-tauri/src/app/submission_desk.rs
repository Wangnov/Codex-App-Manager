use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use url::Url;

use super::brand::{PRODUCT_NAME, SERVICE_BASE_URL};
use crate::errors::{AppError, CommandError};

const WINDOW_LABEL: &str = "submission-desk";

fn allowed_navigation(url: &Url, desk: &Url) -> bool {
    url.scheme() == "https"
        && url.origin() == desk.origin()
        && url.username().is_empty()
        && url.password().is_none()
}

#[tauri::command]
pub async fn open_submission_desk(app: AppHandle) -> Result<(), CommandError> {
    // Creating a WebView2 window from a synchronous IPC handler can deadlock.
    // Reuse the open editor so clicking the launcher never discards a live draft.
    let failed = |err: tauri::Error| AppError::Internal(err.to_string());
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        window.unminimize().map_err(failed)?;
        window.show().map_err(failed)?;
        return window.set_focus().map_err(|err| failed(err).into());
    }

    let desk = Url::parse(SERVICE_BASE_URL)
        .and_then(|base| base.join("/studio/submission"))
        .map_err(|err| AppError::Internal(err.to_string()))?;
    if desk.scheme() != "https" {
        return Err(AppError::Internal("Submission desk requires HTTPS".into()).into());
    }
    let builder = WebviewWindowBuilder::new(&app, WINDOW_LABEL, WebviewUrl::External(desk.clone()))
        .title(format!("{PRODUCT_NAME} · 投稿工作台"))
        .inner_size(1120.0, 760.0)
        .min_inner_size(440.0, 460.0)
        .center()
        .disable_drag_drop_handler() // Let the website receive HTML5 manuscript drops.
        .on_navigation(move |url| allowed_navigation(url, &desk))
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
    #[cfg(target_os = "windows")]
    let builder = builder.data_directory(
        app.path()
            .app_local_data_dir()
            .map_err(failed)?
            .join("submission-webview"),
    );
    builder.build().map_err(failed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_platform_origin_can_navigate_in_the_submission_window() {
        let desk = Url::parse("https://site.example/studio/submission").unwrap();
        for path in ["/studio/submission/directory", "/login?redirect=%2Fstudio%2Fsubmission"] {
            assert!(allowed_navigation(&desk.join(path).unwrap(), &desk));
        }
        for other in [
            "http://site.example/", "https://site.example:444/", "https://user@site.example/",
            "https://site.example.evil.test/", "https://tauri.localhost/", "tauri://localhost/",
            "file:///folder/file.html", "javascript:void(0)",
        ] {
            assert!(!allowed_navigation(&Url::parse(other).unwrap(), &desk), "{other}");
        }
    }
}
