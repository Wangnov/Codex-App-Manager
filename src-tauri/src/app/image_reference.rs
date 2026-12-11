use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use tauri::{DragDropEvent, Emitter, Manager};

const MAX_LOCAL_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Default)]
pub struct PendingDrop(Mutex<DropQueue>);

#[derive(Default)]
struct DropQueue {
    next_id: u32,
    batches: VecDeque<(u32, Result<Vec<PathBuf>, &'static str>)>,
}

impl DropQueue {
    fn record(&mut self, paths: &[PathBuf]) -> u32 {
        self.next_id = self.next_id.wrapping_add(1);
        let batch = if (1..=super::image_studio::MAX_REFERENCE_IMAGES).contains(&paths.len()) {
            Ok(paths.to_vec())
        } else {
            Err("image_reference_count")
        };
        // Other views may receive drops without ever claiming the event.
        if self.batches.len() == 16 {
            self.batches.pop_front();
        }
        self.batches.push_back((self.next_id, batch));
        self.next_id
    }

    fn take(&mut self, id: u32) -> Result<Vec<PathBuf>, &'static str> {
        let index = self
            .batches
            .iter()
            .position(|(key, _)| *key == id)
            .ok_or("image_reference_read")?;
        self.batches.remove(index).ok_or("image_reference_read")?.1
    }
}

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
        slot.record(paths)
    };
    let _ = app.emit_to(label, "cam:image-reference-drop", id);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageReference {
    name: String,
    data_url: String,
}

fn read_image(path: &Path, remaining: &mut u64) -> Result<ImageReference, &'static str> {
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
    if size > *remaining {
        return Err("image_reference_total_size");
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_LOCAL_BYTES.min(*remaining) + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable)?;
    if bytes.len() as u64 > MAX_LOCAL_BYTES {
        return Err("image_reference_too_large");
    }
    *remaining = remaining
        .checked_sub(bytes.len() as u64)
        .ok_or("image_reference_total_size")?;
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
    let paths = pending
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(id)?;
    if paths.len() != 1 {
        return Err("image_reference_multiple");
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut remaining = MAX_LOCAL_BYTES;
        read_image(&paths[0], &mut remaining)
    })
    .await
    .map_err(|_| "image_reference_read")?
}

#[tauri::command]
pub async fn read_dropped_images(
    id: u32,
    pending: tauri::State<'_, PendingDrop>,
) -> Result<Vec<ImageReference>, &'static str> {
    let paths = pending
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut remaining = super::image_studio::MAX_IMAGE as u64;
        paths
            .iter()
            .map(|path| read_image(path, &mut remaining))
            .collect()
    })
    .await
    .map_err(|_| "image_reference_read")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_drop_returns_only_the_basename_and_image_bytes() {
        let icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons");
        let mut budget = MAX_LOCAL_BYTES;
        let img = read_image(&icons.join("StoreLogo.png"), &mut budget).unwrap();
        assert_eq!(img.name, "StoreLogo.png");
        assert!(img.data_url.starts_with("data:image/png;base64,"));
        assert!(matches!(
            read_image(&icons, &mut budget),
            Err("image_reference_invalid")
        ));
        assert!(matches!(
            read_image(&icons.join("../Cargo.toml"), &mut budget),
            Err("image_reference_invalid")
        ));
    }

    #[test]
    fn native_drop_batches_keep_selection_order_and_can_only_be_claimed_once() {
        let mut queue = DropQueue::default();
        let paths = [PathBuf::from("b.png"), PathBuf::from("a.png")];
        let first = queue.record(&paths);
        let second = queue.record(&paths[1..]);
        assert_eq!(queue.take(first).unwrap(), paths);
        assert_eq!(queue.take(first), Err("image_reference_read"));
        assert_eq!(queue.take(second).unwrap(), paths[1..]);
    }
}
