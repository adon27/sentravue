//! Where snapshots and downloaded clips are saved (Settings > General >
//! Files), saving snapshots there, and opening those folders.

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Serialize;
use serde_json::json;

use super::{audit_ok, permit, session};
use crate::app::Core;
use crate::error::{AppError, AppResult};
use crate::security::permissions;
use crate::settings;

async fn folder(core: &Core, key: &str, default: &Path) -> PathBuf {
    match settings::get(&core.db, key).await {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => default.to_path_buf(),
    }
}

/// Folder for snapshots: the setting, or the default in the data folder.
pub async fn snapshot_dir(core: &Core) -> PathBuf {
    folder(core, settings::SNAPSHOT_DIR, &core.paths.snapshot_dir).await
}

/// Folder for downloaded clips and exported recordings.
pub async fn clip_dir(core: &Core) -> PathBuf {
    folder(core, settings::CLIP_DIR, &core.paths.export_dir).await
}

#[derive(Debug, Clone, Serialize)]
pub struct Folders {
    pub snapshots: String,
    pub clips: String,
    pub default_snapshots: String,
    pub default_clips: String,
}

pub async fn folders(core: &Core, token: &str) -> AppResult<Folders> {
    session(core, token)?;
    Ok(Folders {
        snapshots: snapshot_dir(core).await.display().to_string(),
        clips: clip_dir(core).await.display().to_string(),
        default_snapshots: core.paths.snapshot_dir.display().to_string(),
        default_clips: core.paths.export_dir.display().to_string(),
    })
}

/// A file name with nothing that could leave the folder.
fn safe_name(name: &str, ext: &str) -> String {
    let stem: String = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("snapshot")
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') { c } else { '_' })
        .take(120)
        .collect();
    let stem = stem.trim_matches(['.', ' ']);
    format!("{}.{ext}", if stem.is_empty() { "snapshot" } else { stem })
}

/// Saves a JPEG snapshot (base64) in the snapshot folder; returns its path.
pub async fn save_snapshot(core: &Core, token: &str, name: &str, data_base64: &str) -> AppResult<String> {
    let s = session(core, token)?;
    permit(core, &s, permissions::EXPORT_VIDEO).await?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64)
        .map_err(|_| AppError::invalid("the snapshot data is not valid"))?;
    if bytes.len() > 40 * 1024 * 1024 {
        return Err(AppError::invalid("the snapshot is too large"));
    }
    let dir = snapshot_dir(core).await;
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| AppError::Storage(format!("the snapshot folder {} cannot be used: {e}", dir.display())))?;
    let mut path = dir.join(safe_name(name, "jpg"));
    let mut n = 1;
    while tokio::fs::try_exists(&path).await.unwrap_or(false) {
        n += 1;
        path = dir.join(safe_name(&format!("{}_{n}", name.trim_end_matches(".jpg")), "jpg"));
    }
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| AppError::Storage(format!("the snapshot could not be saved: {e}")))?;
    let shown = path.display().to_string();
    audit_ok(core, &s, "export.snapshot", &shown, json!({ "bytes": bytes.len() })).await;
    Ok(shown)
}

/// Opens the snapshot or clip folder in Windows Explorer. Only these two
/// folders can be opened, never a path from the caller.
pub async fn open_folder(core: &Core, token: &str, which: &str) -> AppResult<()> {
    session(core, token)?;
    let dir = match which {
        "snapshots" => snapshot_dir(core).await,
        "clips" => clip_dir(core).await,
        _ => return Err(AppError::invalid("unknown folder")),
    };
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| AppError::Storage(format!("the folder {} cannot be used: {e}", dir.display())))?;
    #[cfg(windows)]
    std::process::Command::new("explorer.exe")
        .arg(&dir)
        .spawn()
        .map_err(|e| AppError::internal(format!("Explorer could not be opened: {e}")))?;
    Ok(())
}

/// Before a folder setting is saved: the folder must exist or be creatable.
pub async fn check_folder(value: &str) -> AppResult<()> {
    if value.is_empty() {
        return Ok(());
    }
    tokio::fs::create_dir_all(value)
        .await
        .map_err(|e| AppError::invalid(format!("the folder {value} cannot be created or used: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_the_folder() {
        assert_eq!(safe_name("..\\..\\Windows\\evil.jpg", "jpg"), "evil.jpg");
        assert_eq!(safe_name("Gate cam_2026-11-17T10-00-00.jpg", "jpg"), "Gate cam_2026-11-17T10-00-00.jpg");
        assert_eq!(safe_name("b*c?.jpg", "jpg"), "b_c_.jpg");
        assert_eq!(safe_name("", "jpg"), "snapshot.jpg");
    }
}
