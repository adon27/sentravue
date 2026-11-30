//! SQLite connection pool, migrations, backup and restore.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::error::{AppError, AppResult};

pub type Db = SqlitePool;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(10))
        // After a burst of writes (retention, restore) the write-ahead log
        // is cut back to this size at the next checkpoint, instead of
        // staying at its largest until the application closes.
        .pragma("journal_size_limit", "67108864")
}

/// A migration this build knows.
struct Known {
    version: i64,
    checksum: Vec<u8>,
    /// Checksum of the same SQL with the other line endings (LF <-> CRLF).
    /// A build made from a Windows checkout with CRLF files records a
    /// different checksum for identical SQL, so a database made by one kind
    /// of build must still open in the other.
    other_eol: Vec<u8>,
}

/// `sql` with LF and CRLF line endings swapped.
fn swap_line_endings(sql: &str) -> String {
    if sql.contains("\r\n") {
        sql.replace("\r\n", "\n")
    } else {
        sql.replace('\n', "\r\n")
    }
}

/// SHA-384 of `sql` with its line endings swapped, as sqlx would record it.
fn other_eol_checksum(sql: &str) -> Vec<u8> {
    use sha2::{Digest, Sha384};
    let swapped = swap_line_endings(sql);
    Sha384::digest(swapped.as_bytes()).to_vec()
}

/// Migration versions and checksums this build knows, oldest first.
fn known_migrations() -> Vec<Known> {
    MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .map(|m| Known {
            version: m.version,
            checksum: m.checksum.to_vec(),
            other_eol: other_eol_checksum(m.sql.as_str()),
        })
        .collect()
}

/// The newest schema version this build knows.
pub fn latest_migration() -> i64 {
    known_migrations().last().map(|m| m.version).unwrap_or(0)
}

/// One row of `_sqlx_migrations`.
#[derive(Debug, Clone)]
pub struct AppliedMigration {
    pub version: i64,
    pub checksum: Vec<u8>,
    pub success: bool,
}

/// Migrations recorded in a database, oldest first; empty for a new file.
pub async fn applied_migrations(db: &Db) -> AppResult<Vec<AppliedMigration>> {
    let has_table: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'")
            .fetch_one(db)
            .await?;
    if has_table == 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(i64, Vec<u8>, bool)> =
        sqlx::query_as("SELECT version, checksum, success FROM _sqlx_migrations ORDER BY version")
            .fetch_all(db)
            .await?;
    Ok(rows.into_iter().map(|(version, checksum, success)| AppliedMigration { version, checksum, success }).collect())
}

/// Compares a database's applied migrations with this build. Refuses a
/// database that holds a migration this build does not know (made by a
/// newer version), a changed migration, or an unfinished one. Returns the
/// versions still to apply.
pub fn check_schema(applied: &[AppliedMigration]) -> AppResult<Vec<i64>> {
    let known = known_migrations();
    let latest = latest_migration();
    for m in applied {
        match known.iter().find(|k| k.version == m.version) {
            None => {
                return Err(AppError::IncompatibleDatabase(format!(
                    "the database has schema version {} but this version of Sentravue ({}) knows only up to {latest}. \
                     It was created or upgraded by a newer Sentravue. Install that newer version again, or restore \
                     a backup made by this version (for example a pre-migration backup in the backups folder).",
                    m.version,
                    env!("CARGO_PKG_VERSION"),
                )))
            }
            Some(k) if k.checksum != m.checksum && k.other_eol != m.checksum => {
                return Err(AppError::IncompatibleDatabase(format!(
                    "schema migration {} in the database differs from the one in this version of Sentravue",
                    m.version
                )))
            }
            Some(_) if !m.success => {
                return Err(AppError::IncompatibleDatabase(format!(
                    "schema migration {} did not finish; restore a backup",
                    m.version
                )))
            }
            Some(_) => {}
        }
    }
    Ok(known.iter().map(|k| k.version).filter(|v| !applied.iter().any(|m| m.version == *v)).collect())
}

/// Applied migrations whose recorded checksum differs from this build's
/// only by line endings, with the checksum this build expects. sqlx refuses
/// them until the record is brought in line.
fn line_ending_repairs(applied: &[AppliedMigration]) -> Vec<(i64, Vec<u8>)> {
    let known = known_migrations();
    applied
        .iter()
        .filter_map(|m| {
            let k = known.iter().find(|k| k.version == m.version)?;
            (k.checksum != m.checksum && k.other_eol == m.checksum).then(|| (m.version, k.checksum.clone()))
        })
        .collect()
}

/// Name of the automatic copy taken before migrating from `from` to `to`.
pub fn pre_migration_backup_name(from: i64, to: i64) -> String {
    format!("pre-migration-{from:04}-to-{to:04}-{}.db", chrono::Local::now().format("%Y%m%d-%H%M%S"))
}

/// Opens (creating if necessary) the database at `path` and applies pending
/// migrations.
///
/// A database with migrations newer than this build is refused with
/// [`AppError::IncompatibleDatabase`] and left untouched. Before any
/// pending migration is applied to an existing database, a copy is written
/// to the `backups` folder beside it
/// (`pre-migration-<from>-to-<to>-<time>.db`); if that copy cannot be
/// made, nothing is migrated.
pub async fn open(path: &Path) -> AppResult<Db> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existed = std::fs::metadata(path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
    if existed {
        // Refuse a newer schema before anything writes to the file (even
        // switching it to WAL mode).
        let ro = SqliteConnectOptions::new().filename(path).read_only(true);
        let probe = SqlitePoolOptions::new().max_connections(1).connect_with(ro).await?;
        let applied = applied_migrations(&probe).await;
        probe.close().await;
        check_schema(&applied?)?;
    }
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(Duration::from_secs(15))
        .connect_with(options(path))
        .await?;
    if let Err(e) = prepare_migration(&pool, path, existed).await {
        pool.close().await;
        return Err(e);
    }
    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

async fn prepare_migration(pool: &Db, path: &Path, existed: bool) -> AppResult<()> {
    let applied = applied_migrations(pool).await?;
    let pending = check_schema(&applied)?;
    let repairs = line_ending_repairs(&applied);
    let Some(from) = applied.last().map(|m| m.version) else {
        return Ok(());
    };
    let to = pending.last().copied().unwrap_or(from);
    if !existed || (pending.is_empty() && repairs.is_empty()) {
        return Ok(());
    }
    let dir = path.parent().map(|p| p.join("backups")).unwrap_or_else(|| PathBuf::from("backups"));
    let dest = dir.join(pre_migration_backup_name(from, to));
    backup(pool, &dest).await.map_err(|e| {
        AppError::Storage(format!(
            "the database was not upgraded because the safety copy before the upgrade could not be written: {e}"
        ))
    })?;
    tracing::info!(from, to, backup = %dest.display(), "database backed up before migration");
    if !repairs.is_empty() {
        let mut tx = pool.begin().await?;
        for (version, checksum) in &repairs {
            sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
                .bind(checksum)
                .bind(version)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        tracing::info!(versions = ?repairs.iter().map(|r| r.0).collect::<Vec<_>>(), "migration records from a build with other line endings accepted");
    }
    Ok(())
}

/// In-memory database for tests. A single connection is used so that every
/// query sees the same in-memory database.
pub async fn open_in_memory() -> AppResult<Db> {
    let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
    let pool =
        SqlitePoolOptions::new().max_connections(1).idle_timeout(None).max_lifetime(None).connect_with(opts).await?;
    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

/// Writes a consistent copy of the live database to `dest` using
/// `VACUUM INTO`, which is safe while the application is running.
pub async fn backup(db: &Db, dest: &Path) -> AppResult<()> {
    if dest.exists() {
        return Err(AppError::Conflict(format!("backup file already exists: {}", dest.display())));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let dest_str = dest.to_str().ok_or_else(|| AppError::invalid("backup path is not valid UTF-8"))?;
    if let Err(e) = sqlx::query("VACUUM INTO ?").bind(dest_str).execute(db).await {
        // Never leave a partial file that looks like a backup.
        let _ = std::fs::remove_file(dest);
        return Err(e.into());
    }
    Ok(())
}

/// Checks that `candidate` is a readable Sentravue database before it is
/// accepted for restoration.
pub async fn verify_backup(candidate: &Path) -> AppResult<()> {
    if !candidate.is_file() {
        return Err(AppError::not_found("backup file"));
    }
    // A backup is a single self-contained file. SQLite would silently read
    // a write-ahead log or journal lying beside it, and a mismatched
    // sidecar is the attack vector of CVE-2026-119375 (RUSTSEC-2026-0459)
    // in the bundled SQLite. Refuse such a file set outright.
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = candidate.as_os_str().to_owned();
        sidecar.push(suffix);
        if Path::new(&sidecar).exists() {
            return Err(AppError::invalid(format!(
                "the backup has a '{suffix}' companion file; a valid backup is a single .db file"
            )));
        }
    }
    let opts = SqliteConnectOptions::new().filename(candidate).read_only(true);
    let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await?;
    // Every path closes the connection: on Windows an open handle would
    // stop the file from being moved or deleted afterwards.
    let result = async {
        let check: String = sqlx::query_scalar("PRAGMA integrity_check").fetch_one(&pool).await?;
        let tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
             AND name IN ('users', 'devices', 'channels', 'audit_log')",
        )
        .fetch_one(&pool)
        .await?;
        let applied = if check == "ok" { applied_migrations(&pool).await? } else { Vec::new() };
        AppResult::Ok((check, tables, applied))
    }
    .await;
    pool.close().await;
    let (check, tables, applied) = result?;
    if check != "ok" {
        return Err(AppError::Storage(format!("backup failed integrity check: {check}")));
    }
    if tables != 4 || applied.is_empty() {
        return Err(AppError::invalid("file is not a Sentravue database backup"));
    }
    // A backup from a newer version would stop Sentravue from starting.
    check_schema(&applied)?;
    Ok(())
}

/// Location where a verified backup is staged. It replaces the live database
/// on the next start, before the pool is opened.
pub fn pending_restore_path(db_path: &Path) -> PathBuf {
    db_path.with_extension("db.restore")
}

/// Who staged a restore and from which backup, kept beside the staged
/// file so the restored database can record it after the swap.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RestoreRequest {
    pub backup: String,
    pub user_id: Option<i64>,
    pub username: String,
    pub staged_at: String,
}

pub fn restore_request_path(db_path: &Path) -> PathBuf {
    db_path.with_extension("db.restore.json")
}

/// What happened to a staged restore at start-up.
#[derive(Debug)]
pub enum RestoreOutcome {
    /// Nothing was staged.
    None,
    /// The staged backup replaced the database. `kept` is the previous
    /// database (with its write-ahead log merged in), for undoing.
    Applied { request: RestoreRequest, kept: Option<PathBuf> },
    /// The staged file failed verification and was set aside; the current
    /// database is unchanged.
    Rejected { request: RestoreRequest, reason: String, set_aside: PathBuf },
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// `sentravue.db.<label>-<time>`, with a counter added if that name (or its
/// log) is already taken, so nothing set aside is ever overwritten.
fn unused_name(db_path: &Path, label: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut n = 0;
    loop {
        let candidate = if n == 0 {
            db_path.with_extension(format!("db.{label}-{stamp}"))
        } else {
            db_path.with_extension(format!("db.{label}-{stamp}-{n}"))
        };
        if ["", "-wal", "-shm"].iter().all(|s| !with_suffix(&candidate, s).exists()) {
            return candidate;
        }
        n += 1;
    }
}

/// Moves a database together with its `-wal` and `-shm` files. Committed
/// transactions may exist only in the write-ahead log (after a crash or
/// power loss), so the log belongs to the database. If any move fails,
/// the moves already made are reversed.
pub fn move_database(from: &Path, to: &Path) -> AppResult<()> {
    if !from.is_file() {
        return Err(AppError::not_found(format!("database file {}", from.display())));
    }
    for suffix in ["", "-wal", "-shm"] {
        if with_suffix(to, suffix).exists() {
            return Err(AppError::Conflict(format!("{} already exists", with_suffix(to, suffix).display())));
        }
    }
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    for suffix in ["-wal", "-shm", ""] {
        let (src, dst) = (with_suffix(from, suffix), with_suffix(to, suffix));
        if !src.exists() {
            continue;
        }
        if let Err(e) = std::fs::rename(&src, &dst) {
            for (s, d) in done.iter().rev() {
                let _ = std::fs::rename(d, s);
            }
            return Err(e.into());
        }
        done.push((src, dst));
    }
    Ok(())
}

/// Merges a database's write-ahead log into its main file, so it is a
/// single self-contained file.
pub async fn checkpoint_file(path: &Path) -> AppResult<()> {
    let opts = SqliteConnectOptions::new().filename(path).journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await?;
    let r = sqlx::query_as::<_, (i64, i64, i64)>("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(&pool).await;
    pool.close().await;
    match r? {
        (0, _, _) => Ok(()),
        (busy, _, _) => Err(AppError::Storage(format!("checkpoint incomplete (busy {busy})"))),
    }
}

/// Applies a staged restore, if any. The staged file is verified again
/// (integrity, Sentravue tables, schema no newer than this build); a file
/// that fails is set aside and the current database is kept. Otherwise
/// the current database, its write-ahead log and shared-memory file are
/// moved together to `sentravue.db.before-restore-<time>` so the operation
/// can be undone, and the staged file takes its place.
pub async fn apply_pending_restore(db_path: &Path) -> AppResult<RestoreOutcome> {
    let staged = pending_restore_path(db_path);
    if !staged.is_file() {
        return Ok(RestoreOutcome::None);
    }
    let request_file = restore_request_path(db_path);
    let request: RestoreRequest = std::fs::read(&request_file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| RestoreRequest { backup: "(unknown)".into(), ..Default::default() });
    if let Err(e) = verify_backup(&staged).await {
        let set_aside = unused_name(db_path, "restore-rejected");
        std::fs::rename(&staged, &set_aside)?;
        let _ = std::fs::remove_file(&request_file);
        return Ok(RestoreOutcome::Rejected { request, reason: e.to_string(), set_aside });
    }
    let kept = if db_path.exists() {
        let kept = unused_name(db_path, "before-restore");
        move_database(db_path, &kept)?;
        Some(kept)
    } else {
        None
    };
    if let Err(e) = std::fs::rename(&staged, db_path) {
        if let Some(k) = &kept {
            let _ = move_database(k, db_path);
        }
        return Err(e.into());
    }
    let _ = std::fs::remove_file(&request_file);
    if let Some(k) = &kept {
        if let Err(e) = checkpoint_file(k).await {
            // The log stays beside the kept copy, which is still complete.
            tracing::warn!(error = %e, kept = %k.display(), "the replaced database keeps its write-ahead log");
        }
    }
    Ok(RestoreOutcome::Applied { request, kept })
}

/// Undoes an applied restore whose database could not be opened: the
/// restored file is set aside as `sentravue.db.restore-failed-<time>` and the
/// previous database is put back. Returns the set-aside path.
pub fn roll_back_restore(db_path: &Path, kept: &Path) -> AppResult<PathBuf> {
    let failed = unused_name(db_path, "restore-failed");
    move_database(db_path, &failed)?;
    move_database(kept, db_path)?;
    Ok(failed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    async fn migrations_apply_and_enforce_unique_channels() {
        let db = open_in_memory().await.unwrap();
        let t = now();
        sqlx::query(
            "INSERT INTO devices (name, kind, driver, host, created_at, updated_at) \
             VALUES ('nvr', 'nvr', 'rtsp', '192.0.2.1', ?, ?)",
        )
        .bind(&t)
        .bind(&t)
        .execute(&db)
        .await
        .unwrap();
        let insert = "INSERT INTO channels (device_id, channel_number, name, created_at, updated_at) \
                      VALUES (1, 1, 'ch1', ?, ?)";
        sqlx::query(insert).bind(&t).bind(&t).execute(&db).await.unwrap();
        let dup = sqlx::query(insert).bind(&t).bind(&t).execute(&db).await;
        assert!(crate::error::is_unique_violation(&dup.unwrap_err()));
    }

    #[tokio::test]
    async fn backup_and_verify_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir.path().join("live.db")).await.unwrap();
        let dest = dir.path().join("copy.db");
        backup(&db, &dest).await.unwrap();
        verify_backup(&dest).await.unwrap();
        // Refuses to overwrite.
        assert!(backup(&db, &dest).await.is_err());
        // Rejects a backup accompanied by a write-ahead log or journal.
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = dir.path().join(format!("copy.db{suffix}"));
            std::fs::write(&sidecar, b"x").unwrap();
            assert!(verify_backup(&dest).await.is_err(), "{suffix} sidecar must be refused");
            std::fs::remove_file(&sidecar).unwrap();
        }
        verify_backup(&dest).await.unwrap();
        // Rejects files that are not Sentravue databases.
        let junk = dir.path().join("junk.db");
        std::fs::write(&junk, b"not a database").unwrap();
        assert!(verify_backup(&junk).await.is_err());
    }

    async fn insert_device(db: &Db, host: &str) {
        let t = now();
        sqlx::query(
            "INSERT INTO devices (name, kind, driver, host, created_at, updated_at) VALUES ('d', 'nvr', 'rtsp', ?, ?, ?)",
        )
        .bind(host)
        .bind(&t)
        .bind(&t)
        .execute(db)
        .await
        .unwrap();
    }

    async fn device_count(path: &Path) -> i64 {
        let opts = SqliteConnectOptions::new().filename(path).read_only(true);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
        let n = sqlx::query_scalar("SELECT COUNT(*) FROM devices").fetch_one(&pool).await.unwrap();
        pool.close().await;
        n
    }

    fn files_starting(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Adds a migration row this build does not know, as a newer Sentravue
    /// would. The file is left as a single file (no write-ahead log).
    pub(crate) async fn add_future_migration(path: &Path) {
        let opts = SqliteConnectOptions::new().filename(path).journal_mode(SqliteJournalMode::Delete);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (9999, 'from a newer version', 1, x'00', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    /// BE-04 / ARC-11 / OPS-12: committed rows that exist only in the
    /// write-ahead log (the previous run crashed) survive in the kept
    /// "before-restore" copy, and the old log is not applied to the
    /// restored database.
    #[tokio::test]
    async fn restore_keeps_the_write_ahead_log_with_the_replaced_database() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live").join("sentravue.db");
        let db = open(&live).await.unwrap();
        let empty_backup = dir.path().join("empty.db");
        backup(&db, &empty_backup).await.unwrap();
        insert_device(&db, "192.0.2.1").await;
        insert_device(&db, "192.0.2.2").await;

        // Simulate a crash: copy the files while the database is open, so
        // the new rows are only in the copied -wal file.
        let crash = dir.path().join("crash");
        std::fs::create_dir_all(&crash).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::copy(with_suffix(&live, suffix), with_suffix(&crash.join("sentravue.db"), suffix));
        }
        db.close().await;
        let crashed = crash.join("sentravue.db");
        let wal_len = std::fs::metadata(with_suffix(&crashed, "-wal")).map(|m| m.len()).unwrap_or(0);
        assert!(wal_len > 0, "precondition: the rows are in the write-ahead log");

        std::fs::copy(&empty_backup, pending_restore_path(&crashed)).unwrap();
        let outcome = apply_pending_restore(&crashed).await.unwrap();
        let RestoreOutcome::Applied { kept: Some(kept), .. } = outcome else { panic!("not applied: {outcome:?}") };
        let kept_wal = std::fs::metadata(with_suffix(&kept, "-wal")).map(|m| m.len()).unwrap_or(0);
        assert_eq!(kept_wal, 0, "the log was merged into the kept copy");
        assert_eq!(device_count(&kept).await, 2, "the kept copy has the rows from the log");
        assert_eq!(device_count(&crashed).await, 0, "the restored database is the backup, untouched by the old log");
        assert!(!pending_restore_path(&crashed).exists());
    }

    /// ARC-03 / BE-14 / OPS-02 / QA-05: a database or backup holding a
    /// migration this build does not know is refused, and left unchanged.
    #[tokio::test]
    async fn newer_schema_is_refused_by_open_and_by_verify() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sentravue.db");
        let db = open(&path).await.unwrap();
        insert_device(&db, "192.0.2.1").await;
        db.close().await;
        add_future_migration(&path).await;
        let before = std::fs::read(&path).unwrap();

        let err = open(&path).await.unwrap_err();
        assert!(matches!(err, AppError::IncompatibleDatabase(_)), "{err:?}");
        assert_eq!(err.code(), "incompatible_database");
        assert!(err.to_string().contains("9999"), "{err}");
        let err = verify_backup(&path).await.unwrap_err();
        assert!(matches!(err, AppError::IncompatibleDatabase(_)), "{err:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "the refused database is not modified");
        assert!(files_starting(&dir.path().join("backups"), "pre-migration").is_empty());
    }

    /// ARC-03 / QA-06: a database built by the migrations of an older
    /// version (0001-0004, not the current migrator) is copied to the
    /// backups folder before 0005 is applied, and keeps its data.
    #[tokio::test]
    async fn upgrade_from_an_older_schema_takes_a_pre_migration_backup() {
        let dir = tempfile::tempdir().unwrap();
        let old_migrations = dir.path().join("migrations-0004");
        std::fs::create_dir_all(&old_migrations).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut copied = 0;
        for entry in std::fs::read_dir(&src).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".sql") && name.as_str() < "0005" {
                std::fs::copy(entry.path(), old_migrations.join(&name)).unwrap();
                copied += 1;
            }
        }
        assert_eq!(copied, 4);
        let older = sqlx::migrate::Migrator::new(old_migrations.as_path()).await.unwrap();

        let data = dir.path().join("data");
        let path = data.join("sentravue.db");
        std::fs::create_dir_all(&data).unwrap();
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options(&path)).await.unwrap();
        older.run(&pool).await.unwrap();
        insert_device(&pool, "192.0.2.4").await;
        assert!(sqlx::query("SELECT group_id FROM channels").fetch_all(&pool).await.is_err(), "no 0005 column yet");
        pool.close().await;

        let db = open(&path).await.unwrap();
        let backups = files_starting(&data.join("backups"), "pre-migration-0004-to-");
        assert_eq!(backups.len(), 1, "one safety copy before the upgrade");
        sqlx::query("SELECT group_id FROM channels").fetch_all(&db).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM devices").fetch_one(&db).await.unwrap(), 1);
        db.close().await;

        // The copy is a valid, restorable backup at the old level.
        verify_backup(&backups[0]).await.unwrap();
        assert_eq!(device_count(&backups[0]).await, 1);
        let opts = SqliteConnectOptions::new().filename(&backups[0]).read_only(true);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
        let max: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations").fetch_one(&pool).await.unwrap();
        pool.close().await;
        assert_eq!(max, 4);

        // Up to date now: opening again takes no further copy; nor does a
        // brand-new database.
        open(&path).await.unwrap().close().await;
        assert_eq!(files_starting(&data.join("backups"), "pre-migration").len(), 1);
        let fresh = dir.path().join("fresh");
        open(&fresh.join("sentravue.db")).await.unwrap().close().await;
        assert!(files_starting(&fresh.join("backups"), "pre-migration").is_empty());
    }

    /// 0010 clears the PTZ marks the first detection rule set on Dahua
    /// channels and lets the check run again; marks set by hand, ONVIF
    /// channels and other drivers keep theirs.
    #[tokio::test]
    async fn upgrade_to_0010_clears_automatic_dahua_ptz_marks_only() {
        let dir = tempfile::tempdir().unwrap();
        let old_migrations = dir.path().join("migrations-0009");
        std::fs::create_dir_all(&old_migrations).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        for entry in std::fs::read_dir(&src).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".sql") && name.as_str() < "0010" {
                std::fs::copy(entry.path(), old_migrations.join(&name)).unwrap();
            }
        }
        let older = sqlx::migrate::Migrator::new(old_migrations.as_path()).await.unwrap();
        let data = dir.path().join("data");
        let path = data.join("sentravue.db");
        std::fs::create_dir_all(&data).unwrap();
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options(&path)).await.unwrap();
        older.run(&pool).await.unwrap();
        let t = now();
        for (id, driver) in [(1, "dahua"), (2, "onvif"), (3, "hikvision")] {
            sqlx::query(
                "INSERT INTO devices (id, name, kind, driver, host, created_at, updated_at, ptz_checked_at) \
                 VALUES (?, 'd', 'nvr', ?, ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(driver)
            .bind(format!("192.0.2.{id}"))
            .bind(&t)
            .bind(&t)
            .bind(&t)
            .execute(&pool)
            .await
            .unwrap();
        }
        // (device, channel, ptz_capable, ptz_manual, onvif token)
        let rows: [(i64, i64, i64, Option<i64>, &str); 6] = [
            (1, 1, 1, None, ""),     // Dahua, marked by the first rule: cleared
            (1, 2, 1, Some(1), ""),  // Dahua, marked by hand: kept
            (1, 3, 0, Some(0), ""),  // Dahua, unmarked by hand: stays unmarked
            (1, 4, 1, None, "prof"), // Dahua device, ONVIF route: kept
            (2, 1, 1, None, "prof"), // ONVIF device: kept
            (3, 1, 1, None, ""),     // another driver: kept
        ];
        for (d, n, capable, manual, token) in rows {
            sqlx::query(
                "INSERT INTO channels (device_id, channel_number, name, ptz_capable, ptz_manual, onvif_main_token, \
                 created_at, updated_at) VALUES (?, ?, 'c', ?, ?, ?, ?, ?)",
            )
            .bind(d)
            .bind(n)
            .bind(capable)
            .bind(manual)
            .bind(token)
            .bind(&t)
            .bind(&t)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;

        let db = open(&path).await.unwrap();
        let marks: Vec<(i64, i64, i64)> = sqlx::query_as(
            "SELECT device_id, channel_number, ptz_capable FROM channels ORDER BY device_id, channel_number",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(marks, vec![(1, 1, 0), (1, 2, 1), (1, 3, 0), (1, 4, 1), (2, 1, 1), (3, 1, 1)]);
        let checked: Vec<(i64, Option<String>)> =
            sqlx::query_as("SELECT id, ptz_checked_at FROM devices ORDER BY id").fetch_all(&db).await.unwrap();
        assert_eq!(checked[0], (1, None), "the Dahua device is checked again");
        assert!(checked[1].1.is_some() && checked[2].1.is_some(), "other drivers are left alone");
        db.close().await;
    }

    /// A database made by a build whose migration files had the other line
    /// endings (CRLF on a Windows checkout vs LF) opens, keeps its data and
    /// is recorded with this build's checksums after a safety copy.
    #[tokio::test]
    async fn database_from_a_build_with_other_line_endings_opens() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("migrations-other-eol");
        std::fs::create_dir_all(&other).unwrap();
        for m in MIGRATOR.iter().filter(|m| !m.migration_type.is_down_migration()) {
            let sql = swap_line_endings(m.sql.as_str());
            std::fs::write(other.join(format!("{:04}_{}.sql", m.version, m.description.replace(' ', "_"))), sql)
                .unwrap();
        }
        let older = sqlx::migrate::Migrator::new(other.as_path()).await.unwrap();
        let data = dir.path().join("data");
        let path = data.join("sentravue.db");
        std::fs::create_dir_all(&data).unwrap();
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options(&path)).await.unwrap();
        older.run(&pool).await.unwrap();
        insert_device(&pool, "192.0.2.7").await;
        pool.close().await;

        let db = open(&path).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM devices").fetch_one(&db).await.unwrap(), 1);
        db.close().await;
        assert_eq!(files_starting(&data.join("backups"), "pre-migration").len(), 1, "one safety copy");
        // Second start: records already match, no further copy.
        open(&path).await.unwrap().close().await;
        assert_eq!(files_starting(&data.join("backups"), "pre-migration").len(), 1);
    }

    /// OPS-02 / BE-14: a staged file that fails verification at start-up
    /// is set aside and the current database is kept.
    #[tokio::test]
    async fn staged_file_failing_verification_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sentravue.db");
        let db = open(&path).await.unwrap();
        insert_device(&db, "192.0.2.1").await;
        let future = dir.path().join("future.db");
        backup(&db, &future).await.unwrap();
        db.close().await;
        add_future_migration(&future).await;
        let junk = dir.path().join("junk.db");
        std::fs::write(&junk, b"not a database").unwrap();

        for staged in [future, junk] {
            std::fs::copy(&staged, pending_restore_path(&path)).unwrap();
            let outcome = apply_pending_restore(&path).await.unwrap();
            let RestoreOutcome::Rejected { set_aside, .. } = outcome else { panic!("{outcome:?}") };
            assert!(set_aside.is_file());
            assert!(!pending_restore_path(&path).exists());
            assert_eq!(device_count(&path).await, 1, "current database kept");
            assert!(files_starting(dir.path(), "sentravue.db.before-restore").is_empty());
        }
        // Two rejections in the same second do not overwrite each other.
        assert_eq!(files_starting(dir.path(), "sentravue.db.restore-rejected-").len(), 2);
    }

    /// OPS-02 / BE-14: the previous database (and its log) can be put back
    /// when the restored one will not open.
    #[tokio::test]
    async fn roll_back_restore_puts_the_previous_database_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sentravue.db");
        let kept = dir.path().join("sentravue.db.before-restore-x");
        let db = open(&kept).await.unwrap();
        insert_device(&db, "192.0.2.1").await;
        db.close().await;
        std::fs::write(&path, b"restored but broken").unwrap();
        let failed = roll_back_restore(&path, &kept).unwrap();
        assert_eq!(std::fs::read(&failed).unwrap(), b"restored but broken");
        assert!(!kept.exists());
        assert_eq!(device_count(&path).await, 1);
        // Never overwrites: moving onto an existing database is refused.
        std::fs::write(&kept, b"x").unwrap();
        assert!(matches!(move_database(&kept, &path), Err(AppError::Conflict(_))));
    }
}
