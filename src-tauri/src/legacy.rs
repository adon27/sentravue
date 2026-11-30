//! Upgrading an installation of CUL VMS, the name this project had before
//! it became Sentravue.
//!
//! Everything that still refers to the old name lives in this module, so it
//! can be deleted in one place once no installation needs it. What changes
//! with the rename, and how an existing computer is carried over:
//!
//! | CUL VMS                          | Sentravue                          | Carried over by            |
//! |----------------------------------|------------------------------------|----------------------------|
//! | `%ProgramData%\CUL VMS`          | `%ProgramData%\Sentravue`          | installer, else [`migrate_machine_folder`] |
//! | `culvms.db`                      | `sentravue.db`                     | [`migrate_machine_folder`] |
//! | group `CUL VMS Operators`        | group `Sentravue Operators`        | installer (renamed, SID kept) |
//! | DPAPI entropy of the old app id  | DPAPI entropy of the new app id    | [`DPAPI_ENTROPY`] fallback in `security::dpapi` |
//! | per-user `autologin.bin`         | same file, new per-user folder     | [`migrate_user_secret`]    |
//! | `Run` value `CUL VMS`            | `Run` value `Sentravue`            | installer and `platform`   |

use std::path::{Path, PathBuf};

use crate::error::AppResult;

macro_rules! legacy_identifier {
    () => {
        "in.christuniversity.lavasa.culvms"
    };
}

/// Application identifier of CUL VMS: the name of its per-user folders under
/// `%APPDATA%` and `%LOCALAPPDATA%`.
pub const IDENTIFIER: &str = legacy_identifier!();

/// DPAPI entropy CUL VMS used for device passwords and the automatic
/// sign-in secret. Blobs written by CUL VMS are still read with it.
pub const DPAPI_ENTROPY: &[u8] = concat!(legacy_identifier!(), "/device-credential/v1").as_bytes();

/// Name of the shared data folder under `%ProgramData%`.
pub const MACHINE_DIR_NAME: &str = "CUL VMS";

/// Database file name inside the data folder.
pub const DB_FILE: &str = "culvms.db";

/// Name of the value CUL VMS wrote under the user's `Run` key.
pub const RUN_VALUE: &str = "CUL VMS";

/// Note left in a CUL VMS folder whose contents were moved.
pub const MOVED_NOTE: &str = "MOVED-TO-SENTRAVUE.txt";

/// What [`migrate_machine_folder`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderMigration {
    /// Nothing to do: no CUL VMS data, or Sentravue already has a database.
    None,
    /// Data moved from `from`; stored paths inside it must be rewritten.
    Moved { from: PathBuf },
}

/// Moves the shared CUL VMS data folder to `new_dir` (the Sentravue folder)
/// and renames its database.
///
/// Runs only when `new_dir` has no Sentravue database and the old folder,
/// next to it, has a CUL VMS one. Normally the installer has already renamed
/// the folder and only the database file is renamed here. When `new_dir`
/// already exists (made by the installer or a first start), each entry of
/// the old folder is moved into it; anything already present is kept.
/// Moving within one drive keeps each file's permissions.
pub fn migrate_machine_folder(new_dir: &Path) -> AppResult<FolderMigration> {
    let new_db = new_dir.join("sentravue.db");
    if new_db.exists() {
        return Ok(FolderMigration::None);
    }
    let old_dir = match new_dir.parent() {
        Some(parent) => parent.join(MACHINE_DIR_NAME),
        None => return Ok(FolderMigration::None),
    };
    // The installer renamed the folder: only the database name is old.
    if new_dir.join(DB_FILE).is_file() {
        rename_database(new_dir)?;
        return Ok(FolderMigration::Moved { from: old_dir });
    }
    if !old_dir.join(DB_FILE).is_file() {
        return Ok(FolderMigration::None);
    }
    if !new_dir.exists() {
        std::fs::rename(&old_dir, new_dir)?;
    } else {
        for entry in std::fs::read_dir(&old_dir)? {
            let entry = entry?;
            let dest = new_dir.join(entry.file_name());
            if !dest.exists() {
                std::fs::rename(entry.path(), dest)?;
            }
        }
        let note = format!(
            "The data in this folder was moved to {} when CUL VMS became Sentravue.\r\n\
             Anything left here was already present there and was not moved.\r\n",
            new_dir.display()
        );
        let _ = std::fs::write(old_dir.join(MOVED_NOTE), note);
    }
    rename_database(new_dir)?;
    Ok(FolderMigration::Moved { from: old_dir })
}

/// `culvms.db` and its write-ahead log files become `sentravue.db*`.
fn rename_database(dir: &Path) -> AppResult<()> {
    for suffix in ["", "-wal", "-shm"] {
        let from = dir.join(format!("{DB_FILE}{suffix}"));
        let to = dir.join(format!("sentravue.db{suffix}"));
        if from.is_file() && !to.exists() {
            std::fs::rename(from, to)?;
        }
    }
    Ok(())
}

/// Rewrites paths stored in the database that pointed inside the old data
/// folder: storage locations, recording files and the snapshot and clip
/// folder settings. Other paths (another drive, a network share) are left
/// as they are. Returns the number of rows changed.
pub async fn rewrite_stored_paths(db_file: &Path, old_dir: &Path, new_dir: &Path) -> AppResult<u64> {
    let old = old_dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
    let new = new_dir.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
    // ?1 = new prefix, ?2 = old prefix. Same prefix, compared without case
    // (Windows paths), followed by a separator or the end: `...\CUL VMS2`
    // is a different folder.
    const UPDATES: [&str; 3] = [
        "UPDATE storage_locations SET path = ?1 || substr(path, length(?2) + 1) \
         WHERE lower(substr(path, 1, length(?2))) = lower(?2) \
         AND (length(path) = length(?2) OR substr(path, length(?2) + 1, 1) IN ('\\', '/'))",
        "UPDATE recordings SET file_path = ?1 || substr(file_path, length(?2) + 1) \
         WHERE lower(substr(file_path, 1, length(?2))) = lower(?2) \
         AND (length(file_path) = length(?2) OR substr(file_path, length(?2) + 1, 1) IN ('\\', '/'))",
        "UPDATE settings SET value = ?1 || substr(value, length(?2) + 1) \
         WHERE lower(substr(value, 1, length(?2))) = lower(?2) \
         AND (length(value) = length(?2) OR substr(value, length(?2) + 1, 1) IN ('\\', '/'))",
    ];
    let db = crate::db::open(db_file).await?;
    let mut changed = 0;
    for sql in UPDATES {
        changed += sqlx::query(sql).bind(&new).bind(&old).execute(&db).await?.rows_affected();
    }
    db.close().await;
    Ok(changed)
}

/// Copies the automatic sign-in secret from the CUL VMS per-user folder
/// (a sibling of `user_dir`) when Sentravue has none yet.
pub fn migrate_user_secret(user_dir: &Path) -> AppResult<bool> {
    let secret = user_dir.join("autologin.bin");
    let Some(old) = user_dir.parent().map(|p| p.join(IDENTIFIER).join("autologin.bin")) else {
        return Ok(false);
    };
    if secret.exists() || !old.is_file() {
        return Ok(false);
    }
    std::fs::create_dir_all(user_dir)?;
    std::fs::copy(old, secret)?;
    Ok(true)
}

/// The per-user folder version 0.1 of CUL VMS kept its database in
/// (`%APPDATA%\<old identifier>`), given Sentravue's own `%APPDATA%` folder.
pub fn per_user_data_dir(app_data_dir: &Path) -> Option<PathBuf> {
    app_data_dir.parent().map(|p| p.join(IDENTIFIER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_to_move_without_old_data() {
        let root = tempfile::tempdir().unwrap();
        let new = root.path().join("Sentravue");
        assert_eq!(migrate_machine_folder(&new).unwrap(), FolderMigration::None);
        assert!(!new.exists());
    }

    #[test]
    fn old_folder_is_renamed_with_its_database() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(MACHINE_DIR_NAME);
        std::fs::create_dir_all(old.join("backups")).unwrap();
        std::fs::write(old.join(DB_FILE), b"db").unwrap();
        std::fs::write(old.join(format!("{DB_FILE}-wal")), b"wal").unwrap();
        std::fs::write(old.join("backups").join("b.db"), b"b").unwrap();
        let new = root.path().join("Sentravue");

        assert_eq!(migrate_machine_folder(&new).unwrap(), FolderMigration::Moved { from: old.clone() });
        assert!(!old.exists());
        assert_eq!(std::fs::read(new.join("sentravue.db")).unwrap(), b"db");
        assert_eq!(std::fs::read(new.join("sentravue.db-wal")).unwrap(), b"wal");
        assert!(new.join("backups").join("b.db").is_file());
        // Second start: nothing left to do.
        assert_eq!(migrate_machine_folder(&new).unwrap(), FolderMigration::None);
    }

    #[test]
    fn contents_move_into_an_existing_new_folder() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(MACHINE_DIR_NAME);
        let new = root.path().join("Sentravue");
        std::fs::create_dir_all(old.join("logs")).unwrap();
        std::fs::create_dir_all(new.join("logs")).unwrap();
        std::fs::write(old.join(DB_FILE), b"db").unwrap();
        std::fs::write(old.join("logs").join("old.log"), b"x").unwrap();

        assert!(matches!(migrate_machine_folder(&new).unwrap(), FolderMigration::Moved { .. }));
        assert_eq!(std::fs::read(new.join("sentravue.db")).unwrap(), b"db");
        assert!(old.join(MOVED_NOTE).is_file());
        assert!(old.join("logs").join("old.log").is_file(), "an entry already present is not merged");
    }

    #[test]
    fn folder_renamed_by_the_installer_only_needs_the_database_renamed() {
        let root = tempfile::tempdir().unwrap();
        let new = root.path().join("Sentravue");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join(DB_FILE), b"db").unwrap();
        assert!(matches!(migrate_machine_folder(&new).unwrap(), FolderMigration::Moved { .. }));
        assert!(new.join("sentravue.db").is_file() && !new.join(DB_FILE).exists());
    }

    #[tokio::test]
    async fn stored_paths_inside_the_old_folder_are_rewritten() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(MACHINE_DIR_NAME);
        let new = root.path().join("Sentravue");
        std::fs::create_dir_all(&new).unwrap();
        let file = new.join("sentravue.db");
        let db = crate::db::open(&file).await.unwrap();
        let t = crate::db::now();
        let inside = format!("{}\\recordings", old.to_string_lossy().to_uppercase());
        let sibling = format!("{}2\\recordings", old.to_string_lossy());
        for (name, path) in [("in", &inside), ("sibling", &sibling)] {
            sqlx::query("INSERT INTO storage_locations (name, path, created_at) VALUES (?, ?, ?)")
                .bind(name)
                .bind(path)
                .bind(&t)
                .execute(&db)
                .await
                .unwrap();
        }
        db.close().await;

        assert_eq!(rewrite_stored_paths(&file, &old, &new).await.unwrap(), 1);
        let db = crate::db::open(&file).await.unwrap();
        let paths: Vec<String> =
            sqlx::query_scalar("SELECT path FROM storage_locations ORDER BY name").fetch_all(&db).await.unwrap();
        assert_eq!(paths, [format!("{}\\recordings", new.to_string_lossy()), sibling]);
    }

    #[test]
    fn sign_in_secret_is_copied_once() {
        let root = tempfile::tempdir().unwrap();
        let user = root.path().join("io.github.adon27.sentravue");
        let old = root.path().join(IDENTIFIER);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("autologin.bin"), b"blob").unwrap();
        assert!(migrate_user_secret(&user).unwrap());
        assert_eq!(std::fs::read(user.join("autologin.bin")).unwrap(), b"blob");
        assert!(!migrate_user_secret(&user).unwrap());
    }
}
