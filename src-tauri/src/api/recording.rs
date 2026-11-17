//! Local recording, storage locations and access to recorded video.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{audit_ok, channel_scope, permit, permit_channel, session, session_passive};
use crate::app::Core;
use crate::db::now;
use crate::error::{AppError, AppResult};
use crate::recording::{mp4, validate_weekly, ActiveRecording, Trigger};
use crate::security::permissions as p;
use crate::security::session::Session;
use crate::stream::types::StreamProfile;
use crate::sysinfo;

// ---- storage locations -------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct StorageLocation {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub enabled: bool,
    pub min_free_gb: i64,
    pub retention_days: i64,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub recordings: i64,
    pub recorded_bytes: i64,
    pub oldest_recording: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LocationInput {
    pub name: String,
    /// Used only when creating a location; the path cannot be changed later.
    #[serde(default)]
    pub path: String,
    #[serde(default = "default_min_free")]
    pub min_free_gb: i64,
    #[serde(default = "default_retention")]
    pub retention_days: i64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_min_free() -> i64 {
    10
}
fn default_retention() -> i64 {
    30
}
fn default_true() -> bool {
    true
}

fn validate_location(input: &LocationInput) -> AppResult<String> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::invalid("location name must be 1-64 characters"));
    }
    if !(1..=100_000).contains(&input.min_free_gb) {
        return Err(AppError::invalid("free-space reserve must be between 1 and 100000 GB"));
    }
    if !(1..=3650).contains(&input.retention_days) {
        return Err(AppError::invalid("retention must be between 1 and 3650 days"));
    }
    Ok(name.to_string())
}

/// Checks that a folder chosen by an administrator can hold recordings:
/// an absolute path on a local or network drive, creatable and writable.
fn prepare_folder(raw: &str) -> AppResult<PathBuf> {
    let raw = raw.trim();
    let path = PathBuf::from(raw);
    if raw.is_empty() || raw.len() > 240 || !path.is_absolute() || raw.contains("..") {
        return Err(AppError::invalid("enter a full folder path such as D:\\CCTV or \\\\server\\share\\cctv"));
    }
    std::fs::create_dir_all(&path).map_err(|e| AppError::Storage(format!("the folder cannot be created: {e}")))?;
    let probe = path.join(format!(".culvms-write-test-{}", crate::util::random_hex(4)));
    std::fs::write(&probe, b"ok").map_err(|e| AppError::Storage(format!("the folder is not writable: {e}")))?;
    let _ = std::fs::remove_file(&probe);
    Ok(path)
}

pub async fn list_locations(core: &Core, token: &str) -> AppResult<Vec<StorageLocation>> {
    let s = session_passive(core, token)?;
    if !s.has(p::RECORDING_MANAGE) {
        permit(core, &s, p::STORAGE_MANAGE).await?;
    }
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        name: String,
        path: String,
        enabled: bool,
        min_free_gb: i64,
        retention_days: i64,
        recordings: i64,
        recorded_bytes: i64,
        oldest_recording: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT l.id, l.name, l.path, l.enabled, l.min_free_gb, l.retention_days, \
         (SELECT COUNT(*) FROM recordings r WHERE r.location_id = l.id) AS recordings, \
         (SELECT COALESCE(SUM(size_bytes), 0) FROM recordings r WHERE r.location_id = l.id) AS recorded_bytes, \
         (SELECT MIN(started_at) FROM recordings r WHERE r.location_id = l.id) AS oldest_recording \
         FROM storage_locations l ORDER BY l.id",
    )
    .fetch_all(&core.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let space = sysinfo::disk_space(Path::new(&r.path));
            StorageLocation {
                id: r.id,
                name: r.name,
                path: r.path,
                enabled: r.enabled,
                min_free_gb: r.min_free_gb,
                retention_days: r.retention_days,
                total_bytes: space.map(|s| s.total_bytes),
                free_bytes: space.map(|s| s.free_bytes),
                recordings: r.recordings,
                recorded_bytes: r.recorded_bytes,
                oldest_recording: r.oldest_recording,
            }
        })
        .collect())
}

pub async fn add_location(core: &Core, token: &str, input: LocationInput) -> AppResult<i64> {
    let s = session(core, token)?;
    permit(core, &s, p::STORAGE_MANAGE).await?;
    let name = validate_location(&input)?;
    let path = prepare_folder(&input.path)?;
    let res = sqlx::query(
        "INSERT INTO storage_locations (name, path, enabled, min_free_gb, retention_days, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&name)
    .bind(path.to_string_lossy().as_ref())
    .bind(input.enabled)
    .bind(input.min_free_gb)
    .bind(input.retention_days)
    .bind(now())
    .execute(&core.db)
    .await;
    let id = match res {
        Ok(r) => r.last_insert_rowid(),
        Err(e) if crate::error::is_unique_violation(&e) => {
            return Err(AppError::Conflict("this folder is already a storage location".into()))
        }
        Err(e) => return Err(e.into()),
    };
    audit_ok(core, &s, "storage.location_added", format!("location:{id}"), json!({ "name": name, "path": path })).await;
    Ok(id)
}

pub async fn update_location(core: &Core, token: &str, id: i64, input: LocationInput) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::STORAGE_MANAGE).await?;
    let name = validate_location(&input)?;
    let n = sqlx::query(
        "UPDATE storage_locations SET name = ?, enabled = ?, min_free_gb = ?, retention_days = ? WHERE id = ?",
    )
    .bind(&name)
    .bind(input.enabled)
    .bind(input.min_free_gb)
    .bind(input.retention_days)
    .bind(id)
    .execute(&core.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::not_found("storage location"));
    }
    audit_ok(
        core,
        &s,
        "storage.location_updated",
        format!("location:{id}"),
        json!({ "name": name, "enabled": input.enabled, "min_free_gb": input.min_free_gb, "retention_days": input.retention_days }),
    )
    .await;
    Ok(())
}

/// Removes a location from CUL VMS. Its recordings must be deleted first,
/// so video never becomes unreachable by accident. Files are not touched.
pub async fn remove_location(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::STORAGE_MANAGE).await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recordings WHERE location_id = ?")
        .bind(id)
        .fetch_one(&core.db)
        .await?;
    if count > 0 {
        return Err(AppError::invalid(format!(
            "this location still holds {count} recording(s); delete them first or disable the location instead"
        )));
    }
    let n = sqlx::query("DELETE FROM storage_locations WHERE id = ?").bind(id).execute(&core.db).await?.rows_affected();
    if n == 0 {
        return Err(AppError::not_found("storage location"));
    }
    audit_ok(core, &s, "storage.location_removed", format!("location:{id}"), json!({})).await;
    Ok(())
}

/// Applies retention and free-space rules now instead of waiting for the
/// periodic pass. Returns the number of recordings removed.
pub async fn run_retention(core: &Core, token: &str) -> AppResult<u64> {
    let s = session(core, token)?;
    permit(core, &s, p::STORAGE_MANAGE).await?;
    let removed = core.recorder.storage_pass().await?;
    audit_ok(core, &s, "storage.retention_run", "", json!({ "removed": removed })).await;
    Ok(removed)
}

// ---- channels ------------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct RecordableChannel {
    pub id: i64,
    pub name: String,
    pub device_name: String,
    /// The channel and its device are both enabled.
    pub enabled: bool,
    pub has_sub_stream: bool,
}

/// Channels in the session's scope, for the recording and playback pages.
/// Needs either recording management or playback, not live view.
pub async fn recording_channels(core: &Core, token: &str) -> AppResult<Vec<RecordableChannel>> {
    let s = session_passive(core, token)?;
    if !s.has(p::RECORDING_MANAGE) {
        permit(core, &s, p::PLAYBACK_VIEW).await?;
    }
    let scope = channel_scope(core, &s).await?;
    let rows: Vec<RecordableChannel> = sqlx::query_as(
        "SELECT c.id, c.name, d.name AS device_name, (c.enabled = 1 AND d.enabled = 1) AS enabled, \
         (c.sub_stream_url <> '') AS has_sub_stream FROM channels c JOIN devices d ON d.id = c.device_id \
         ORDER BY d.name, c.channel_number",
    )
    .fetch_all(&core.db)
    .await?;
    Ok(rows.into_iter().filter(|c| scope.as_ref().map(|set| set.contains(&c.id)).unwrap_or(true)).collect())
}

// ---- recording control ---------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Schedule {
    pub channel_id: i64,
    pub mode: String,
    pub profile: String,
    pub weekly: String,
}

#[derive(Debug, Serialize)]
pub struct RecordingStatus {
    pub active: Vec<ActiveRecording>,
    pub schedules: Vec<Schedule>,
    pub storage_ready: bool,
    pub storage_message: String,
}

pub async fn recording_status(core: &Core, token: &str) -> AppResult<RecordingStatus> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::RECORDING_MANAGE).await?;
    let scope = channel_scope(core, &s).await?;
    let visible = |id: i64| scope.as_ref().map(|set| set.contains(&id)).unwrap_or(true);
    let schedules: Vec<Schedule> =
        sqlx::query_as("SELECT channel_id, mode, profile, weekly FROM recording_schedules WHERE enabled = 1")
            .fetch_all(&core.db)
            .await?;
    let storage = crate::recording::usable_location(&core.db).await;
    Ok(RecordingStatus {
        active: core.recorder.list_active().into_iter().filter(|a| visible(a.channel_id)).collect(),
        schedules: schedules.into_iter().filter(|x| visible(x.channel_id)).collect(),
        storage_ready: storage.is_ok(),
        storage_message: storage.err().map(|e| e.to_string()).unwrap_or_default(),
    })
}

pub async fn start_recording(core: &Core, token: &str, channel_id: i64, profile: StreamProfile) -> AppResult<()> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::RECORDING_MANAGE, channel_id).await?;
    let channel = crate::devices::repo::get_channel(&core.db, channel_id).await?;
    if !channel.enabled {
        return Err(AppError::invalid("channel is disabled"));
    }
    core.recorder.start(channel_id, profile, Trigger::Manual).await?;
    audit_ok(core, &s, "recording.start", format!("channel:{channel_id}"), json!({ "profile": profile.as_str() }))
        .await;
    Ok(())
}

pub async fn stop_recording(core: &Core, token: &str, channel_id: i64) -> AppResult<bool> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::RECORDING_MANAGE, channel_id).await?;
    // Stopping a schedule-driven recording by hand would only make the
    // scheduler start it again; the schedule must be changed instead.
    if matches!(core.recorder.trigger_of(channel_id), Some(Trigger::Continuous | Trigger::Scheduled)) {
        return Err(AppError::invalid("this recording is controlled by a schedule; change the schedule to stop it"));
    }
    let stopped = core.recorder.stop(channel_id).await;
    if stopped {
        audit_ok(core, &s, "recording.stop", format!("channel:{channel_id}"), json!({})).await;
    }
    Ok(stopped)
}

#[derive(Debug, Deserialize)]
pub struct ScheduleInput {
    /// "none", "continuous" or "scheduled".
    pub mode: String,
    #[serde(default = "default_profile")]
    pub profile: StreamProfile,
    /// Seven arrays (Monday first) of [start_minute, end_minute) ranges.
    #[serde(default)]
    pub weekly: Vec<Vec<(u32, u32)>>,
}

fn default_profile() -> StreamProfile {
    StreamProfile::Main
}

pub async fn set_schedule(core: &Core, token: &str, channel_id: i64, input: ScheduleInput) -> AppResult<()> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::RECORDING_MANAGE, channel_id).await?;
    crate::devices::repo::get_channel(&core.db, channel_id).await?;
    match input.mode.as_str() {
        "none" => {
            sqlx::query("DELETE FROM recording_schedules WHERE channel_id = ?")
                .bind(channel_id)
                .execute(&core.db)
                .await?;
        }
        "continuous" | "scheduled" => {
            let weekly = if input.mode == "scheduled" {
                let json = validate_weekly(&input.weekly)?;
                if input.weekly.iter().all(|d| d.is_empty()) {
                    return Err(AppError::invalid("choose at least one day and time range"));
                }
                json
            } else {
                "[]".to_string()
            };
            sqlx::query(
                "INSERT INTO recording_schedules (channel_id, mode, profile, weekly, enabled, created_at) VALUES (?, ?, ?, ?, 1, ?) \
                 ON CONFLICT(channel_id) DO UPDATE SET mode = excluded.mode, profile = excluded.profile, weekly = excluded.weekly, enabled = 1",
            )
            .bind(channel_id)
            .bind(&input.mode)
            .bind(input.profile.as_str())
            .bind(weekly)
            .bind(now())
            .execute(&core.db)
            .await?;
        }
        _ => return Err(AppError::invalid("unknown recording mode")),
    }
    audit_ok(
        core,
        &s,
        "recording.schedule",
        format!("channel:{channel_id}"),
        json!({ "mode": input.mode, "profile": input.profile.as_str() }),
    )
    .await;
    // Take effect now rather than at the next periodic pass. A schedule
    // change restarts a schedule-driven recorder so a new profile applies.
    if core.recorder.trigger_of(channel_id).map(|t| t != Trigger::Manual).unwrap_or(false) {
        core.recorder.stop(channel_id).await;
    }
    core.recorder.apply_schedules(chrono::Local::now()).await
}

// ---- recorded video --------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Recording {
    pub id: i64,
    pub channel_id: Option<i64>,
    pub channel_name: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub trigger: String,
    pub codec: String,
    pub size_bytes: i64,
    pub frame_count: i64,
    pub status: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct RecordingQuery {
    #[serde(default)]
    pub channel_ids: Vec<i64>,
    /// Recordings overlapping [from, to) are returned (RFC 3339, UTC).
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

macro_rules! recording_select {
    () => {
        "SELECT r.id, r.channel_id, c.name AS channel_name, r.started_at, r.ended_at, r.trigger, r.codec, \
         r.size_bytes, r.frame_count, r.status FROM recordings r LEFT JOIN channels c ON c.id = r.channel_id"
    };
}

pub async fn search_recordings(core: &Core, token: &str, query: RecordingQuery) -> AppResult<Vec<Recording>> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::PLAYBACK_VIEW).await?;
    let scope = channel_scope(core, &s).await?;
    if query.channel_ids.len() > 1000 {
        return Err(AppError::invalid("too many channels in one search"));
    }
    // BE-07: the camera scope goes into the SQL, before the LIMIT, so a
    // scoped user is not shown a list truncated by other people's cameras.
    let channel_ids: Vec<i64> = match &scope {
        None => query.channel_ids.clone(),
        Some(set) if query.channel_ids.is_empty() => set.iter().copied().collect(),
        Some(set) => query.channel_ids.iter().copied().filter(|id| set.contains(id)).collect(),
    };
    if scope.is_some() && channel_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut qb = sqlx::QueryBuilder::new(concat!(recording_select!(), " WHERE 1 = 1"));
    if !channel_ids.is_empty() {
        qb.push(" AND r.channel_id IN (");
        let mut sep = qb.separated(", ");
        for id in &channel_ids {
            sep.push_bind(*id);
        }
        qb.push(")");
    }
    if let Some(from) = query.from.as_deref().filter(|v| !v.is_empty()) {
        // Still-open recordings have no end time and always overlap.
        qb.push(" AND (r.ended_at IS NULL OR r.ended_at > ").push_bind(from.to_string()).push(")");
    }
    if let Some(to) = query.to.as_deref().filter(|v| !v.is_empty()) {
        qb.push(" AND r.started_at < ").push_bind(to.to_string());
    }
    qb.push(" ORDER BY r.started_at LIMIT ").push_bind(query.limit.unwrap_or(2000).clamp(1, 5000));
    let rows: Vec<Recording> = qb.build_query_as().fetch_all(&core.db).await?;
    Ok(rows
        .into_iter()
        // Recordings of deleted channels are visible only with access to
        // every channel.
        .filter(|r| match (&scope, r.channel_id) {
            (None, _) => true,
            (Some(set), Some(id)) => set.contains(&id),
            (Some(_), None) => false,
        })
        .collect())
}

struct Stored {
    recording: Recording,
    path: String,
    sha256: Option<String>,
}

/// Loads a recording and checks that the session may use it.
async fn stored(core: &Core, s: &Session, id: i64, permission: &str) -> AppResult<Stored> {
    permit(core, s, permission).await?;
    let recording: Option<Recording> =
        sqlx::query_as(concat!(recording_select!(), " WHERE r.id = ?")).bind(id).fetch_optional(&core.db).await?;
    let recording = recording.ok_or_else(|| AppError::not_found("recording"))?;
    let allowed = match recording.channel_id {
        Some(ch) => {
            s.all_channels() || crate::security::users::role_can_access_channel(&core.db, s.role_id, ch).await?
        }
        None => s.all_channels(),
    };
    if !allowed {
        return Err(AppError::not_found("recording"));
    }
    let (path, sha256): (String, Option<String>) =
        sqlx::query_as("SELECT file_path, sha256 FROM recordings WHERE id = ?").bind(id).fetch_one(&core.db).await?;
    Ok(Stored { recording, path, sha256 })
}

/// Fragment positions of a recording, so the player can seek without
/// reading the whole file.
pub async fn recording_index(core: &Core, token: &str, id: i64) -> AppResult<mp4::Index> {
    let s = session_passive(core, token)?;
    let rec = stored(core, &s, id, p::PLAYBACK_VIEW).await?;
    let path = rec.path.clone();
    let index = tokio::task::spawn_blocking(move || -> std::io::Result<Option<mp4::Index>> {
        let mut file = std::io::BufReader::new(std::fs::File::open(&path)?);
        let len = file.get_ref().metadata()?.len();
        mp4::scan_index(&mut file, len)
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?
    .map_err(|_| AppError::Storage("the recording file is missing from storage".into()))?;
    index.ok_or_else(|| AppError::Storage("the recording file is damaged and cannot be played".into()))
}

pub const MAX_CHUNK: u64 = 4 * 1024 * 1024;

/// Reads part of a recording file for playback. The file is identified by
/// its recording id only; no path is accepted from the caller.
pub async fn read_recording(core: &Core, token: &str, id: i64, offset: u64, length: u64) -> AppResult<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let s = session_passive(core, token)?;
    let rec = stored(core, &s, id, p::PLAYBACK_VIEW).await?;
    let mut file = tokio::fs::File::open(&rec.path)
        .await
        .map_err(|_| AppError::Storage("the recording file is missing from storage".into()))?;
    let size = file.metadata().await?.len();
    if offset >= size {
        return Ok(Vec::new());
    }
    let length = length.min(MAX_CHUNK).min(size - offset) as usize;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; length];
    file.read_exact(&mut buf).await?;
    Ok(buf)
}

#[derive(Debug, Serialize)]
pub struct ExportResult {
    pub path: String,
    pub size_bytes: u64,
}

/// Copies a recording into the exports folder. The destination name is
/// generated; the caller cannot choose where the file goes.
pub async fn export_recording(core: &Core, token: &str, id: i64) -> AppResult<ExportResult> {
    let s = session(core, token)?;
    let rec = stored(core, &s, id, p::EXPORT_VIDEO).await?;
    permit(core, &s, p::PLAYBACK_VIEW).await?;
    if rec.recording.status == "recording" {
        return Err(AppError::invalid("this recording is still in progress; export it once it has finished"));
    }
    let stamp: String = rec.recording.started_at.chars().filter(|c| c.is_ascii_digit()).take(14).collect();
    let name = format!(
        "culvms_channel-{}_{}_{}.mp4",
        rec.recording.channel_id.map(|c| c.to_string()).unwrap_or_else(|| "deleted".into()),
        stamp,
        crate::util::random_hex(3)
    );
    let dir = super::files::clip_dir(core).await;
    let dest = dir.join(name);
    tokio::fs::create_dir_all(&dir).await?;
    let size_bytes = tokio::fs::copy(&rec.path, &dest)
        .await
        .map_err(|e| AppError::Storage(format!("the recording could not be copied: {e}")))?;
    audit_ok(
        core,
        &s,
        "export.recording",
        format!("recording:{id}"),
        json!({ "channel_id": rec.recording.channel_id, "started_at": rec.recording.started_at, "size_bytes": size_bytes }),
    )
    .await;
    Ok(ExportResult { path: dest.display().to_string(), size_bytes })
}

#[derive(Debug, Serialize)]
pub struct VerifyResult {
    pub status: String,
    pub intact: bool,
    pub detail: String,
}

/// Checks a finished recording against its stored SHA-256 and the expected
/// file structure, and records the outcome.
pub async fn verify_recording(core: &Core, token: &str, id: i64) -> AppResult<VerifyResult> {
    let s = session(core, token)?;
    let rec = stored(core, &s, id, p::RECORDING_MANAGE).await?;
    if rec.recording.status == "recording" {
        return Err(AppError::invalid("this recording is still in progress"));
    }
    let path = rec.path.clone();
    let data = tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let (status, detail) = match data {
        Err(_) => ("missing", "the file is not in storage".to_string()),
        Ok(bytes) => {
            let digest = hex::encode(Sha256::digest(&bytes));
            match (&rec.sha256, mp4::inspect(&bytes)) {
                (Some(expected), _) if *expected != digest => {
                    ("corrupt", "the file has changed since it was recorded".to_string())
                }
                (Some(_), None) => ("corrupt", "the file structure is damaged".to_string()),
                // No checksum exists for a recording cut short by a crash;
                // it is usable up to its last complete fragment.
                (None, _) => ("interrupted", "recorded without a clean end; no checksum is available".to_string()),
                (Some(_), Some(layout)) => (
                    "complete",
                    format!("{} pictures in {} fragments, checksum matches", layout.samples, layout.fragments),
                ),
            }
        }
    };
    sqlx::query("UPDATE recordings SET status = ? WHERE id = ?").bind(status).bind(id).execute(&core.db).await?;
    audit_ok(core, &s, "recording.verify", format!("recording:{id}"), json!({ "status": status })).await;
    Ok(VerifyResult { status: status.to_string(), intact: status == "complete", detail })
}

pub async fn delete_recordings(core: &Core, token: &str, ids: Vec<i64>) -> AppResult<u64> {
    let s = session(core, token)?;
    // AUTHZ-02: checked up front, also for an empty list.
    permit(core, &s, p::RECORDING_MANAGE).await?;
    if ids.len() > 5000 {
        return Err(AppError::invalid("too many recordings in one request"));
    }
    let mut removed = 0;
    for id in ids {
        let rec = stored(core, &s, id, p::RECORDING_MANAGE).await?;
        if rec.recording.status == "recording" {
            return Err(AppError::invalid("a recording in progress cannot be deleted; stop it first"));
        }
        if core.recorder.remove_recording(id, &rec.path).await {
            removed += 1;
            audit_ok(
                core,
                &s,
                "recording.delete",
                format!("recording:{id}"),
                json!({ "channel_id": rec.recording.channel_id, "started_at": rec.recording.started_at }),
            )
            .await;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;

    fn location(path: &Path) -> LocationInput {
        LocationInput {
            name: "Disk".into(),
            path: path.display().to_string(),
            min_free_gb: 1,
            retention_days: 30,
            enabled: true,
        }
    }

    #[tokio::test]
    async fn storage_locations_are_validated_and_admin_only() {
        let f = fixture().await;
        let dir = tempfile::tempdir().unwrap();
        let t = &f.admin.token;
        let id = add_location(&f.core, t, location(&dir.path().join("cctv"))).await.unwrap();
        assert!(dir.path().join("cctv").is_dir(), "the folder is created");
        assert!(matches!(
            add_location(&f.core, t, location(&dir.path().join("cctv"))).await,
            Err(AppError::Conflict(_))
        ));
        for bad in ["", "relative\\folder", "..\\up", "C:\\a\\..\\b"] {
            let mut input = location(dir.path());
            input.path = bad.into();
            assert!(add_location(&f.core, t, input).await.is_err(), "{bad:?}");
        }
        let mut input = location(dir.path());
        input.retention_days = 0;
        assert!(update_location(&f.core, t, id, input).await.is_err());
        let list = list_locations(&f.core, t).await.unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].free_bytes.unwrap() > 0);

        let viewer = f.user_with("viewer", &[p::LIVE_VIEW, p::PLAYBACK_VIEW], &[]).await;
        assert!(matches!(
            add_location(&f.core, &viewer.token, location(dir.path())).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(list_locations(&f.core, &viewer.token).await, Err(AppError::Forbidden(_))));
        assert!(matches!(remove_location(&f.core, &viewer.token, id).await, Err(AppError::Forbidden(_))));
        assert!(matches!(recording_status(&f.core, &viewer.token).await, Err(AppError::Forbidden(_))));

        remove_location(&f.core, t, id).await.unwrap();
        assert!(dir.path().join("cctv").is_dir(), "removing a location never deletes the folder");
    }

    #[tokio::test]
    async fn recording_needs_a_storage_location() {
        let f = fixture().await;
        let d = crate::devices::repo::create_device(
            &f.core.db,
            super::super::devices::tests::input("NVR", "192.0.2.90", "rtsp"),
        )
        .await
        .unwrap();
        let c = crate::devices::repo::create_channel(
            &f.core.db,
            d.id,
            crate::devices::model::ChannelInput {
                channel_number: 1,
                name: "Cam".into(),
                enabled: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let status = recording_status(&f.core, &f.admin.token).await.unwrap();
        assert!(!status.storage_ready);
        assert!(matches!(
            start_recording(&f.core, &f.admin.token, c.id, StreamProfile::Main).await,
            Err(AppError::Storage(_))
        ));
        assert!(f.core.recorder.list_active().is_empty());
        // Schedule validation.
        let bad = ScheduleInput { mode: "sometimes".into(), profile: StreamProfile::Main, weekly: vec![] };
        assert!(set_schedule(&f.core, &f.admin.token, c.id, bad).await.is_err());
        let empty =
            ScheduleInput { mode: "scheduled".into(), profile: StreamProfile::Main, weekly: vec![Vec::new(); 7] };
        assert!(set_schedule(&f.core, &f.admin.token, c.id, empty).await.is_err());
    }

    #[tokio::test]
    async fn recordings_respect_channel_scope_and_ids_only() {
        let f = fixture().await;
        let dir = tempfile::tempdir().unwrap();
        let d = crate::devices::repo::create_device(
            &f.core.db,
            super::super::devices::tests::input("NVR", "192.0.2.90", "rtsp"),
        )
        .await
        .unwrap();
        let mut channels = vec![];
        for n in 1..=2 {
            let c = crate::devices::repo::create_channel(
                &f.core.db,
                d.id,
                crate::devices::model::ChannelInput {
                    channel_number: n,
                    name: format!("Cam {n}"),
                    enabled: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            channels.push(c.id);
        }
        // Two finished recordings, one per channel, with real files.
        let mut ids = vec![];
        for (i, ch) in channels.iter().enumerate() {
            let path = dir.path().join(format!("rec{i}.mp4"));
            let mut bytes = mp4::init_segment(&[0, 0, 0, 16, b'a', b'v', b'c', b'1', 0, 0, 0, 0, 0, 0, 0, 0], 16, 16);
            bytes.extend_from_slice(&mp4::fragment(1, &[mp4::Sample { data: &[1, 2, 3], time: 0, key: true }], 9000));
            std::fs::write(&path, &bytes).unwrap();
            let id = sqlx::query(
                "INSERT INTO recordings (channel_id, file_path, started_at, ended_at, trigger, codec, size_bytes, frame_count, sha256, status) \
                 VALUES (?, ?, '2026-11-16T10:00:00.000Z', '2026-11-16T10:02:00.000Z', 'manual', 'avc1.42C01F', ?, 1, ?, 'complete')",
            )
            .bind(ch)
            .bind(path.to_string_lossy().as_ref())
            .bind(bytes.len() as i64)
            .bind(hex::encode(Sha256::digest(&bytes)))
            .execute(&f.core.db)
            .await
            .unwrap()
            .last_insert_rowid();
            ids.push(id);
        }
        let t = &f.admin.token;
        assert_eq!(search_recordings(&f.core, t, RecordingQuery::default()).await.unwrap().len(), 2);
        let window = RecordingQuery {
            from: Some("2026-11-16T10:01:00.000Z".into()),
            to: Some("2026-11-16T10:05:00.000Z".into()),
            ..Default::default()
        };
        assert_eq!(search_recordings(&f.core, t, window).await.unwrap().len(), 2, "overlapping the window");
        let later = RecordingQuery { from: Some("2026-11-16T11:00:00.000Z".into()), ..Default::default() };
        assert!(search_recordings(&f.core, t, later).await.unwrap().is_empty());

        // A scoped operator sees and reads only their channel's recording.
        let op = f.user_with("operator", &[p::PLAYBACK_VIEW], &[channels[0]]).await;
        let seen = search_recordings(&f.core, &op.token, RecordingQuery::default()).await.unwrap();
        assert_eq!(seen.iter().map(|r| r.id).collect::<Vec<_>>(), vec![ids[0]]);

        // BE-07: the scope is applied before the LIMIT. With limit 1 and an
        // out-of-scope recording first in order, a user scoped to the second
        // camera still gets their recording (the old code returned nothing).
        let op2 = f.user_with("operator2", &[p::PLAYBACK_VIEW], &[channels[1]]).await;
        let one = RecordingQuery { limit: Some(1), ..Default::default() };
        let seen = search_recordings(&f.core, &op2.token, one).await.unwrap();
        assert_eq!(seen.iter().map(|r| r.id).collect::<Vec<_>>(), vec![ids[1]]);
        // Asking for an out-of-scope camera explicitly gives nothing.
        let other = RecordingQuery { channel_ids: vec![channels[0]], ..Default::default() };
        assert!(search_recordings(&f.core, &op2.token, other).await.unwrap().is_empty());
        let visible = recording_channels(&f.core, &op.token).await.unwrap();
        assert_eq!(visible.iter().map(|c| c.id).collect::<Vec<_>>(), vec![channels[0]]);
        assert!(visible[0].enabled && !visible[0].has_sub_stream);
        assert_eq!(recording_channels(&f.core, t).await.unwrap().len(), 2);
        assert!(!read_recording(&f.core, &op.token, ids[0], 0, 1 << 20).await.unwrap().is_empty());
        assert!(matches!(read_recording(&f.core, &op.token, ids[1], 0, 1 << 20).await, Err(AppError::NotFound(_))));
        // Viewing does not imply exporting, verifying or deleting.
        assert!(matches!(export_recording(&f.core, &op.token, ids[0]).await, Err(AppError::Forbidden(_))));
        assert!(matches!(verify_recording(&f.core, &op.token, ids[0]).await, Err(AppError::Forbidden(_))));
        assert!(matches!(delete_recordings(&f.core, &op.token, vec![ids[0]]).await, Err(AppError::Forbidden(_))));
        let live_only = f.user_with("liveonly", &[p::LIVE_VIEW], &[channels[0]]).await;
        assert!(matches!(
            search_recordings(&f.core, &live_only.token, RecordingQuery::default()).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(read_recording(&f.core, &live_only.token, ids[0], 0, 100).await, Err(AppError::Forbidden(_))));

        // Reads are bounded and clamp to the file.
        let all = read_recording(&f.core, t, ids[0], 0, u64::MAX).await.unwrap();
        assert_eq!(all.len() as u64, std::fs::metadata(dir.path().join("rec0.mp4")).unwrap().len());
        assert_eq!(read_recording(&f.core, t, ids[0], 4, 4).await.unwrap(), b"ftyp");
        assert!(read_recording(&f.core, t, ids[0], 1 << 40, 10).await.unwrap().is_empty());
        let idx = recording_index(&f.core, t, ids[0]).await.unwrap();
        assert_eq!(idx.fragments.len(), 1);
        assert!(matches!(recording_index(&f.core, &op.token, ids[1]).await, Err(AppError::NotFound(_))));

        // Integrity: intact, then tampered, then missing.
        let v = verify_recording(&f.core, t, ids[0]).await.unwrap();
        assert!(v.intact, "{}", v.detail);
        let path = dir.path().join("rec0.mp4");
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(verify_recording(&f.core, t, ids[0]).await.unwrap().status, "corrupt");

        // Export goes to the exports folder under a generated name and is audited.
        let e = export_recording(&f.core, t, ids[1]).await.unwrap();
        assert!(Path::new(&e.path).starts_with(&f.core.paths.export_dir));
        assert!(Path::new(&e.path).is_file());
        let audit = f.core.audit.list(Some("export.recording"), None, None, None, 10, 0).await.unwrap();
        assert_eq!(audit.len(), 1);

        // Delete removes file and row.
        assert_eq!(delete_recordings(&f.core, t, vec![ids[1]]).await.unwrap(), 1);
        assert!(!dir.path().join("rec1.mp4").exists());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(verify_recording(&f.core, t, ids[0]).await.unwrap().status, "missing");
        assert!(read_recording(&f.core, t, ids[0], 0, 10).await.is_err());
    }
}
