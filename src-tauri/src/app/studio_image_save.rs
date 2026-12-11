use std::io::{self, Write};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use tauri_plugin_dialog::DialogExt;

use super::image_studio::{raster_mime, MAX_IMAGE};
use crate::errors::{AppError, CommandError};

fn decode_raster(data_url: &str) -> Option<(&'static str, Vec<u8>)> {
    let (header, encoded) = data_url.split_once(',')?;
    let mime = header.strip_prefix("data:")?.strip_suffix(";base64")?;
    let extension = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    if encoded.len() > MAX_IMAGE.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    (bytes.len() <= MAX_IMAGE && raster_mime(&bytes) == Some(mime)).then_some((extension, bytes))
}

fn write_new_image(directory: &Path, extension: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    let now = time::OffsetDateTime::now_utc();
    let timestamp = format!(
        "{}-{:02}{:02}{:02}Z",
        now.date(),
        now.hour(),
        now.minute(),
        now.second()
    );
    loop {
        let random = uuid::Uuid::new_v4().simple().to_string();
        let filename = format!("GPT-Image-{timestamp}-{}.{extension}", &random[..12]);
        let path = directory.join(filename);
        match temporary.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                temporary = error.file
            }
            Err(error) => return Err(error.error),
        }
    }
}

#[tauri::command]
pub async fn save_studio_image(
    window: tauri::WebviewWindow,
    data_url: String,
) -> Result<Option<String>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, AppError> {
        let (extension, bytes) = decode_raster(&data_url)
            .ok_or_else(|| AppError::Internal("Invalid image data".into()))?;
        let mut dialog = window.dialog().file().set_parent(&window);
        if let Some(dirs) = directories::UserDirs::new() {
            if let Some(pictures) = dirs.picture_dir().filter(|p| p.is_dir()) {
                dialog = dialog.set_directory(pictures);
            }
        }
        let Some(folder) = dialog.blocking_pick_folder() else {
            return Ok(None);
        };
        let directory = folder
            .into_path()
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let path = write_new_image(&directory, extension, &bytes)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn saved_image_uses_its_real_format() {
        let data = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jWQAAAABJRU5ErkJggg==";
        let (extension, bytes) = decode_raster(data).unwrap();
        assert_eq!(extension, "png");
        assert!(decode_raster(&data.replace("image/png", "image/jpeg")).is_none());
        let directory = tempfile::tempdir().unwrap();
        let path = write_new_image(directory.path(), extension, &bytes).unwrap();
        assert_eq!(path.parent(), Some(directory.path()));
        assert!(path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("GPT-Image-"));
        assert_eq!(path.extension().unwrap(), extension);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn saving_twice_creates_separate_files_and_preserves_existing_images() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.png");
        fs::write(&original, b"original").unwrap();
        let first = write_new_image(directory.path(), "png", b"first").unwrap();
        let second = write_new_image(directory.path(), "png", b"second").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(first).unwrap(), b"first");
        assert_eq!(fs::read(second).unwrap(), b"second");
        assert_eq!(fs::read(original).unwrap(), b"original");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 3);
    }
}
