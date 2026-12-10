use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use tauri::{DragDropEvent, Emitter, Manager};

const MAX_LOCAL_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Default)]
pub struct PendingDrop(Mutex<(u32, Option<PathBuf>)>);

// Only the path supplied by the native drop event can be claimed by the UI.
pub fn register(app: &tauri::AppHandle, label: &str, event: &DragDropEvent) {
    let DragDropEvent::Drop { paths, .. } = event else {
        return;
    };
    if label != "main" {
        return;
    }
    let pending = app.state::<PendingDrop>();
    let id = {
        let mut slot = pending.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.0 = slot.0.wrapping_add(1);
        slot.1 = match paths.as_slice() {
            [path] => Some(path.clone()),
            _ => None,
        };
        slot.0
    };
    let _ = app.emit_to(label, "cam:image-reference-drop", id);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageReference {
    name: String,
    data_url: String,
}

fn read_image(path: &Path) -> Result<ImageReference, &'static str> {
    let invalid = "image_reference_invalid";
    let unreadable = "image_reference_read";
    if !path.is_file() {
        return Err(invalid);
    }
    let file = File::open(path).map_err(|_| unreadable)?;
    let size = file.metadata().map_err(|_| unreadable)?.len();
    if size > MAX_LOCAL_BYTES {
        return Err("image_reference_too_large");
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_LOCAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable)?;
    if bytes.len() as u64 > MAX_LOCAL_BYTES {
        return Err("image_reference_too_large");
    }
    let mime = super::image_studio::reference_mime(&bytes).ok_or(invalid)?;
    Ok(ImageReference {
        name: path
            .file_name()
            .ok_or(invalid)?
            .to_string_lossy()
            .into_owned(),
        data_url: format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
    })
}

#[tauri::command]
pub async fn read_dropped_image(
    id: u32,
    pending: tauri::State<'_, PendingDrop>,
) -> Result<ImageReference, &'static str> {
    let path = {
        let mut slot = pending.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 != id {
            return Err("image_reference_read");
        }
        slot.1.take().ok_or("image_reference_multiple")?
    };
    tauri::async_runtime::spawn_blocking(move || read_image(&path))
        .await
        .map_err(|_| "image_reference_read")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_drop_returns_only_the_basename_and_image_bytes() {
        let icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons");
        let img = read_image(&icons.join("StoreLogo.png")).unwrap();
        assert_eq!(img.name, "StoreLogo.png");
        assert!(img.data_url.starts_with("data:image/png;base64,"));
        assert!(matches!(read_image(&icons), Err("image_reference_invalid")));
        assert!(matches!(
            read_image(&icons.join("../Cargo.toml")),
            Err("image_reference_invalid")
        ));
    }
}
