//! Persistence for devices, channels and groups.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::db::{now, Db};
use crate::devices::model::*;
use crate::error::{is_unique_violation, AppError, AppResult};
use crate::security::dpapi;

macro_rules! device_select {
    () => {
        "SELECT d.id, d.name, d.kind, d.driver, d.manufacturer, d.model, d.firmware, \
     d.serial_number, d.host, d.http_port, d.rtsp_port, d.use_https, d.username, \
     (d.password_enc IS NOT NULL AND length(d.password_enc) > 0) AS has_password, \
     d.rtsp_transport, d.group_id, d.enabled, d.status, d.status_detail, d.last_seen_at, d.notes, \
     (SELECT COUNT(*) FROM channels c WHERE c.device_id = d.id) AS channel_count, \
     d.clock_skew_secs, d.clock_checked_at, d.created_at, d.updated_at FROM devices d"
    };
}

/// Connection details for talking to a device. Holds the decrypted
/// password; `Debug` is implemented by hand so it can never be logged.
#[derive(Clone)]
pub struct DeviceCredentials {
    pub device_id: i64,
    pub driver: String,
    pub host: String,
    pub http_port: u16,
    pub rtsp_port: u16,
    pub use_https: bool,
    pub username: String,
    pub password: String,
    pub rtsp_transport: String,
}

impl std::fmt::Debug for DeviceCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCredentials")
            .field("device_id", &self.device_id)
            .field("host", &self.host)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

fn map_device_conflict(e: sqlx::Error) -> AppError {
    if is_unique_violation(&e) {
        AppError::Conflict("a device with this address, ports and driver is already registered".into())
    } else {
        e.into()
    }
}

async fn check_group(db: &Db, group_id: Option<i64>) -> AppResult<()> {
    if let Some(g) = group_id {
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM device_groups WHERE id = ?").bind(g).fetch_one(db).await?;
        if n == 0 {
            return Err(AppError::invalid("group does not exist"));
        }
    }
    Ok(())
}

pub async fn list_devices(db: &Db) -> AppResult<Vec<Device>> {
    Ok(sqlx::query_as(concat!(device_select!(), " ORDER BY d.name COLLATE NOCASE")).fetch_all(db).await?)
}

pub async fn get_device(db: &Db, id: i64) -> AppResult<Device> {
    sqlx::query_as(concat!(device_select!(), " WHERE d.id = ?"))
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::not_found("device"))
}

pub async fn create_device(db: &Db, mut input: DeviceInput) -> AppResult<Device> {
    input.validate()?;
    check_group(db, input.group_id).await?;
    let password_enc = match input.password.as_deref() {
        Some(p) if !p.is_empty() => Some(dpapi::protect(p, dpapi::Scope::Machine)?),
        _ => None,
    };
    let t = now();
    let id = sqlx::query(
        "INSERT INTO devices (name, kind, driver, manufacturer, model, host, http_port, rtsp_port, \
         use_https, username, password_enc, rtsp_transport, group_id, enabled, notes, created_at, updated_at, \
         credential_scope) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'machine')",
    )
    .bind(&input.name)
    .bind(&input.kind)
    .bind(&input.driver)
    .bind(&input.manufacturer)
    .bind(&input.model)
    .bind(&input.host)
    .bind(input.http_port)
    .bind(input.rtsp_port)
    .bind(input.use_https)
    .bind(&input.username)
    .bind(password_enc)
    .bind(&input.rtsp_transport)
    .bind(input.group_id)
    .bind(input.enabled)
    .bind(&input.notes)
    .bind(&t)
    .bind(&t)
    .execute(db)
    .await
    .map_err(map_device_conflict)?
    .last_insert_rowid();
    get_device(db, id).await
}

pub async fn update_device(db: &Db, id: i64, mut input: DeviceInput) -> AppResult<Device> {
    input.validate()?;
    get_device(db, id).await?;
    check_group(db, input.group_id).await?;
    // None keeps the stored password; Some("") clears it; Some(x) replaces it.
    let (change_pw, password_enc) = match input.password.as_deref() {
        None => (false, None),
        Some("") => (true, None),
        Some(p) => (true, Some(dpapi::protect(p, dpapi::Scope::Machine)?)),
    };
    sqlx::query(
        "UPDATE devices SET name = ?, kind = ?, driver = ?, manufacturer = ?, model = ?, host = ?, \
         http_port = ?, rtsp_port = ?, use_https = ?, username = ?, \
         credential_scope = CASE WHEN ? THEN 'machine' ELSE credential_scope END, \
         password_enc = CASE WHEN ? THEN ? ELSE password_enc END, \
         rtsp_transport = ?, group_id = ?, enabled = ?, notes = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&input.name)
    .bind(&input.kind)
    .bind(&input.driver)
    .bind(&input.manufacturer)
    .bind(&input.model)
    .bind(&input.host)
    .bind(input.http_port)
    .bind(input.rtsp_port)
    .bind(input.use_https)
    .bind(&input.username)
    .bind(change_pw)
    .bind(change_pw)
    .bind(password_enc)
    .bind(&input.rtsp_transport)
    .bind(input.group_id)
    .bind(input.enabled)
    .bind(&input.notes)
    .bind(now())
    .bind(id)
    .execute(db)
    .await
    .map_err(map_device_conflict)?;
    get_device(db, id).await
}

/// Result of [`rescope_credentials`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rescoped {
    /// Passwords re-encrypted to machine scope.
    pub upgraded: u64,
    /// Passwords this Windows account could not decrypt. They stay
    /// user-scoped and are retried on every start, so they upgrade when the
    /// account that encrypted them next runs Sentravue.
    pub pending: u64,
}

/// Re-encrypts device passwords stored with DPAPI user scope (before
/// version 0.2) to machine scope, so every Windows account on this
/// computer can use them.
pub async fn rescope_credentials(db: &Db) -> AppResult<Rescoped> {
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT id, password_enc FROM devices \
         WHERE credential_scope = 'user' AND password_enc IS NOT NULL AND length(password_enc) > 0",
    )
    .fetch_all(db)
    .await?;
    let mut result = Rescoped::default();
    for (id, blob) in rows {
        let Ok(password) = dpapi::unprotect(&blob) else {
            result.pending += 1;
            continue;
        };
        let machine = dpapi::protect(&password, dpapi::Scope::Machine)?;
        // Only replace the blob that was read, in case it changed meanwhile.
        sqlx::query(
            "UPDATE devices SET password_enc = ?, credential_scope = 'machine' \
             WHERE id = ? AND credential_scope = 'user' AND password_enc = ?",
        )
        .bind(machine)
        .bind(id)
        .bind(&blob)
        .execute(db)
        .await?;
        result.upgraded += 1;
    }
    // Rows without a password have nothing to re-encrypt.
    sqlx::query(
        "UPDATE devices SET credential_scope = 'machine' \
         WHERE credential_scope = 'user' AND (password_enc IS NULL OR length(password_enc) = 0)",
    )
    .execute(db)
    .await?;
    Ok(result)
}

pub async fn delete_device(db: &Db, id: i64) -> AppResult<Device> {
    let d = get_device(db, id).await?;
    sqlx::query("DELETE FROM devices WHERE id = ?").bind(id).execute(db).await?;
    Ok(d)
}

pub async fn set_devices_enabled(db: &Db, ids: &[i64], enabled: bool) -> AppResult<u64> {
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let mut n = 0;
    for id in ids {
        n += sqlx::query("UPDATE devices SET enabled = ?, updated_at = ? WHERE id = ?")
            .bind(enabled)
            .bind(now())
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(n)
}

pub async fn move_devices_to_group(db: &Db, ids: &[i64], group_id: Option<i64>) -> AppResult<u64> {
    check_group(db, group_id).await?;
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let mut n = 0;
    for id in ids {
        n += sqlx::query("UPDATE devices SET group_id = ?, updated_at = ? WHERE id = ?")
            .bind(group_id)
            .bind(now())
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(n)
}

pub async fn set_device_identity(
    db: &Db,
    id: i64,
    manufacturer: &str,
    model: &str,
    firmware: &str,
    serial: &str,
) -> AppResult<()> {
    sqlx::query(
        // An empty value means "not reported" and keeps what is stored.
        "UPDATE devices SET manufacturer = COALESCE(NULLIF(?, ''), manufacturer), \
         model = COALESCE(NULLIF(?, ''), model), firmware = COALESCE(NULLIF(?, ''), firmware), \
         serial_number = COALESCE(NULLIF(?, ''), serial_number), updated_at = ? WHERE id = ?",
    )
    .bind(manufacturer)
    .bind(model)
    .bind(firmware)
    .bind(serial)
    .bind(now())
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Updates connection status. Returns the previous status when it changed.
/// Corrects the device kind from what the device reports.
pub async fn set_device_kind(db: &Db, id: i64, kind: &str) -> AppResult<()> {
    if !KINDS.contains(&kind) {
        return Err(AppError::invalid("unknown device kind"));
    }
    sqlx::query("UPDATE devices SET kind = ? WHERE id = ?").bind(kind).bind(id).execute(db).await?;
    Ok(())
}

/// Stores the device clock skew read by a driver probe.
pub async fn set_device_clock(db: &Db, id: i64, skew_secs: Option<i64>) -> AppResult<()> {
    sqlx::query("UPDATE devices SET clock_skew_secs = ?, clock_checked_at = ? WHERE id = ?")
        .bind(skew_secs)
        .bind(now())
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// How stale a stored "last seen" of an online device may get before a
/// health check refreshes it.
const LAST_SEEN_REFRESH: chrono::TimeDelta = chrono::TimeDelta::seconds(120);

pub async fn set_device_status(db: &Db, id: i64, status: &str, detail: &str) -> AppResult<Option<String>> {
    let prev: Option<(String, String, Option<String>)> =
        sqlx::query_as("SELECT status, status_detail, last_seen_at FROM devices WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?;
    let Some((prev, prev_detail, last_seen)) = prev else {
        return Ok(None);
    };
    // Nothing new to store: same state, and (when online) seen recently.
    // Each health pass used to rewrite every device's row; under disk load
    // (installer builds on the same PC, 17 Nov 2026) those writes queued
    // behind each other for seconds.
    let seen_recently = last_seen
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .is_some_and(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)) < LAST_SEEN_REFRESH);
    if prev == status && prev_detail == detail && (status != "online" || seen_recently) {
        return Ok(None);
    }
    let seen = if status == "online" { Some(now()) } else { None };
    sqlx::query(
        "UPDATE devices SET status = ?, status_detail = ?, last_seen_at = COALESCE(?, last_seen_at) WHERE id = ?",
    )
    .bind(status)
    .bind(detail)
    .bind(seen)
    .bind(id)
    .execute(db)
    .await?;
    Ok(if prev != status { Some(prev) } else { None })
}

pub async fn credentials(db: &Db, device_id: i64) -> AppResult<DeviceCredentials> {
    #[derive(sqlx::FromRow)]
    struct Row {
        driver: String,
        host: String,
        http_port: i64,
        rtsp_port: i64,
        use_https: bool,
        username: String,
        password_enc: Option<Vec<u8>>,
        rtsp_transport: String,
    }
    let row: Row = sqlx::query_as(
        "SELECT driver, host, http_port, rtsp_port, use_https, username, password_enc, rtsp_transport \
         FROM devices WHERE id = ?",
    )
    .bind(device_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::not_found("device"))?;
    let password = match row.password_enc {
        Some(blob) if !blob.is_empty() => dpapi::unprotect(&blob)?,
        _ => String::new(),
    };
    Ok(DeviceCredentials {
        device_id,
        driver: row.driver,
        host: row.host,
        http_port: row.http_port as u16,
        rtsp_port: row.rtsp_port as u16,
        use_https: row.use_https,
        username: row.username,
        password,
        rtsp_transport: row.rtsp_transport,
    })
}

// ---- channels ------------------------------------------------------------

pub async fn list_channels(db: &Db, device_id: Option<i64>) -> AppResult<Vec<Channel>> {
    let rows = match device_id {
        Some(d) => {
            sqlx::query_as("SELECT * FROM channels WHERE device_id = ? ORDER BY channel_number")
                .bind(d)
                .fetch_all(db)
                .await?
        }
        None => sqlx::query_as("SELECT * FROM channels ORDER BY device_id, channel_number").fetch_all(db).await?,
    };
    Ok(rows)
}

pub async fn get_channel(db: &Db, id: i64) -> AppResult<Channel> {
    sqlx::query_as("SELECT * FROM channels WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::not_found("channel"))
}

pub async fn create_channel(db: &Db, device_id: i64, mut input: ChannelInput) -> AppResult<Channel> {
    input.validate()?;
    get_device(db, device_id).await?;
    let group_id = input.group_id.flatten();
    check_group(db, group_id).await?;
    let t = now();
    let res = sqlx::query(
        "INSERT INTO channels (device_id, channel_number, name, enabled, main_stream_url, sub_stream_url, \
         onvif_main_token, onvif_sub_token, ptz_capable, codec, width, height, created_at, updated_at, \
         group_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(device_id)
    .bind(input.channel_number)
    .bind(&input.name)
    .bind(input.enabled)
    .bind(&input.main_stream_url)
    .bind(&input.sub_stream_url)
    .bind(&input.onvif_main_token)
    .bind(&input.onvif_sub_token)
    .bind(input.ptz_capable)
    .bind(&input.codec)
    .bind(input.width)
    .bind(input.height)
    .bind(&t)
    .bind(&t)
    .bind(group_id)
    .execute(db)
    .await;
    match res {
        Ok(r) => get_channel(db, r.last_insert_rowid()).await,
        Err(e) if is_unique_violation(&e) => {
            Err(AppError::Conflict(format!("channel {} is already registered on this device", input.channel_number)))
        }
        Err(e) => Err(e.into()),
    }
}

/// Edits a channel. `ptz_capable` is written only for channels with no
/// manual PTZ choice on devices other than Dahua: on a Dahua device PTZ
/// belongs to the check and the manual choice, and the camera dialog's
/// value may be older than a check that finished while it was open.
pub async fn update_channel(db: &Db, id: i64, mut input: ChannelInput) -> AppResult<Channel> {
    input.validate()?;
    get_channel(db, id).await?;
    if let Some(g) = input.group_id {
        check_group(db, g).await?;
    }
    let res = sqlx::query(
        "UPDATE channels SET channel_number = ?, name = ?, enabled = ?, main_stream_url = ?, \
         sub_stream_url = ?, onvif_main_token = ?, onvif_sub_token = ?, \
         ptz_capable = CASE WHEN ptz_manual IS NOT NULL \
           OR (SELECT driver FROM devices WHERE devices.id = channels.device_id) = 'dahua' \
           THEN ptz_capable ELSE ? END, codec = ?, \
         width = ?, height = ?, group_id = CASE WHEN ? THEN ? ELSE group_id END, updated_at = ? WHERE id = ?",
    )
    .bind(input.channel_number)
    .bind(&input.name)
    .bind(input.enabled)
    .bind(&input.main_stream_url)
    .bind(&input.sub_stream_url)
    .bind(&input.onvif_main_token)
    .bind(&input.onvif_sub_token)
    .bind(input.ptz_capable)
    .bind(&input.codec)
    .bind(input.width)
    .bind(input.height)
    .bind(input.group_id.is_some())
    .bind(input.group_id.flatten())
    .bind(now())
    .bind(id)
    .execute(db)
    .await;
    match res {
        Ok(_) => get_channel(db, id).await,
        Err(e) if is_unique_violation(&e) => {
            Err(AppError::Conflict(format!("channel {} is already registered on this device", input.channel_number)))
        }
        Err(e) => Err(e.into()),
    }
}

/// Places cameras in a group (`None`: not placed). Returns how many
/// existed and were changed.
pub async fn move_channels(db: &Db, ids: &[i64], group_id: Option<i64>) -> AppResult<u64> {
    if ids.len() > 4096 {
        return Err(AppError::invalid("too many cameras in one request"));
    }
    check_group(db, group_id).await?;
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let mut changed = 0;
    for id in ids {
        changed += sqlx::query("UPDATE channels SET group_id = ?, updated_at = ? WHERE id = ?")
            .bind(group_id)
            .bind(now())
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(changed)
}

pub async fn delete_channel(db: &Db, id: i64) -> AppResult<Channel> {
    let c = get_channel(db, id).await?;
    sqlx::query("DELETE FROM channels WHERE id = ?").bind(id).execute(db).await?;
    Ok(c)
}

#[derive(Debug, Default, Serialize)]
pub struct SyncResult {
    pub added: u32,
    pub updated: u32,
}

/// One channel whose "no camera" mark changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoCameraChange {
    pub channel_id: i64,
    pub channel_number: i64,
    pub name: String,
    pub no_camera: bool,
}

/// Stores the recorder's "no camera behind this channel" per channel
/// number. Channels not in `states` are unmarked (an empty map clears every
/// mark of the device), so a mark never outlives the answer that set it;
/// nothing else changes
/// (name, enabled state and place stay as the user left them). Returns the
/// channels whose mark changed.
pub async fn set_no_camera(
    db: &Db,
    device_id: i64,
    states: &std::collections::BTreeMap<i64, bool>,
) -> AppResult<Vec<NoCameraChange>> {
    let mut changes = Vec::new();
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let rows: Vec<(i64, i64, String, bool)> =
        sqlx::query_as("SELECT id, channel_number, name, no_camera FROM channels WHERE device_id = ?")
            .bind(device_id)
            .fetch_all(&mut *tx)
            .await?;
    for (channel_id, channel_number, name, current) in rows {
        let no_camera = states.get(&channel_number).copied().unwrap_or(false);
        if no_camera == current {
            continue;
        }
        sqlx::query("UPDATE channels SET no_camera = ?, updated_at = ? WHERE id = ?")
            .bind(no_camera)
            .bind(now())
            .bind(channel_id)
            .execute(&mut *tx)
            .await?;
        changes.push(NoCameraChange { channel_id, channel_number, name, no_camera });
    }
    tx.commit().await?;
    changes.sort_by_key(|c| c.channel_number);
    Ok(changes)
}

/// Registers channels reported by a device. Existing channels (matched by
/// channel number) keep their user-given name and enabled state; only
/// stream information is refreshed. Never creates duplicates.
pub async fn sync_channels(db: &Db, device_id: i64, found: Vec<ChannelInput>) -> AppResult<SyncResult> {
    let mut result = SyncResult::default();
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    for mut ch in found {
        ch.validate()?;
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM channels WHERE device_id = ? AND channel_number = ?")
                .bind(device_id)
                .bind(ch.channel_number)
                .fetch_optional(&mut *tx)
                .await?;
        let t = now();
        match existing {
            Some(id) => {
                sqlx::query(
                    "UPDATE channels SET main_stream_url = ?, sub_stream_url = ?, onvif_main_token = ?, \
                     onvif_sub_token = ?, \
                     ptz_capable = CASE WHEN ? IS NULL OR ptz_manual IS NOT NULL THEN ptz_capable ELSE ? END, \
                     codec = ?, width = ?, height = ?, updated_at = ? WHERE id = ?",
                )
                .bind(&ch.main_stream_url)
                .bind(&ch.sub_stream_url)
                .bind(&ch.onvif_main_token)
                .bind(&ch.onvif_sub_token)
                .bind(ch.ptz_detected)
                .bind(ch.ptz_detected)
                .bind(&ch.codec)
                .bind(ch.width)
                .bind(ch.height)
                .bind(&t)
                .bind(id)
                .execute(&mut *tx)
                .await?;
                result.updated += 1;
            }
            None => {
                sqlx::query(
                    "INSERT INTO channels (device_id, channel_number, name, enabled, main_stream_url, \
                     sub_stream_url, onvif_main_token, onvif_sub_token, ptz_capable, codec, width, height, \
                     created_at, updated_at) VALUES (?, ?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(device_id)
                .bind(ch.channel_number)
                .bind(&ch.name)
                .bind(&ch.main_stream_url)
                .bind(&ch.sub_stream_url)
                .bind(&ch.onvif_main_token)
                .bind(&ch.onvif_sub_token)
                .bind(ch.ptz_detected.unwrap_or(false))
                .bind(&ch.codec)
                .bind(ch.width)
                .bind(ch.height)
                .bind(&t)
                .bind(&t)
                .execute(&mut *tx)
                .await?;
                result.added += 1;
            }
        }
    }
    tx.commit().await?;
    Ok(result)
}

/// When the device's PTZ check last finished (`None`: never, or only partly).
pub async fn ptz_checked_at(db: &Db, device_id: i64) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT ptz_checked_at FROM devices WHERE id = ?").bind(device_id).fetch_one(db).await?)
}

/// Stores what a PTZ check found, per channel number. A channel the user
/// marked by hand keeps its mark; channels not in `marks` are untouched.
/// `complete` says every channel was checked: only then is the device's
/// `ptz_checked_at` set, so a partial check never counts as done.
pub async fn set_ptz_detected(db: &Db, device_id: i64, marks: &BTreeMap<i64, bool>, complete: bool) -> AppResult<()> {
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    for (&channel_number, &ptz) in marks {
        sqlx::query(
            "UPDATE channels SET ptz_capable = ?, updated_at = ? \
             WHERE device_id = ? AND channel_number = ? AND ptz_manual IS NULL AND ptz_capable <> ?",
        )
        .bind(ptz)
        .bind(now())
        .bind(device_id)
        .bind(channel_number)
        .bind(ptz)
        .execute(&mut *tx)
        .await?;
    }
    if complete {
        sqlx::query("UPDATE devices SET ptz_checked_at = ? WHERE id = ?")
            .bind(now())
            .bind(device_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Marks a channel PTZ or not by hand (`None`: back to detection, the stored
/// mark stays until the next check). `Some` also sets `ptz_capable` now.
pub async fn set_channel_ptz_manual(db: &Db, channel_id: i64, value: Option<bool>) -> AppResult<Channel> {
    let res = sqlx::query(
        "UPDATE channels SET ptz_manual = ?, ptz_capable = COALESCE(?, ptz_capable), updated_at = ? WHERE id = ?",
    )
    .bind(value)
    .bind(value)
    .bind(now())
    .bind(channel_id)
    .execute(db)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::not_found("channel"));
    }
    get_channel(db, channel_id).await
}

pub async fn set_channel_status(db: &Db, id: i64, status: &str) -> AppResult<Option<String>> {
    let prev: Option<String> =
        sqlx::query_scalar("SELECT status FROM channels WHERE id = ?").bind(id).fetch_optional(db).await?;
    let Some(prev) = prev else {
        return Ok(None);
    };
    if prev == status {
        return Ok(None);
    }
    sqlx::query("UPDATE channels SET status = ? WHERE id = ?").bind(status).bind(id).execute(db).await?;
    Ok(Some(prev))
}

// ---- groups --------------------------------------------------------------

pub async fn list_groups(db: &Db) -> AppResult<Vec<DeviceGroup>> {
    Ok(sqlx::query_as(
        "SELECT id, parent_id, name, kind, sort_order FROM device_groups ORDER BY sort_order, name COLLATE NOCASE",
    )
    .fetch_all(db)
    .await?)
}

pub async fn create_group(db: &Db, mut input: GroupInput) -> AppResult<DeviceGroup> {
    input.validate()?;
    check_group(db, input.parent_id).await?;
    let id =
        sqlx::query("INSERT INTO device_groups (parent_id, name, kind, sort_order, created_at) VALUES (?, ?, ?, ?, ?)")
            .bind(input.parent_id)
            .bind(&input.name)
            .bind(&input.kind)
            .bind(input.sort_order)
            .bind(now())
            .execute(db)
            .await?
            .last_insert_rowid();
    Ok(DeviceGroup { id, parent_id: input.parent_id, name: input.name, kind: input.kind, sort_order: input.sort_order })
}

pub async fn update_group(db: &Db, id: i64, mut input: GroupInput) -> AppResult<DeviceGroup> {
    input.validate()?;
    check_group(db, Some(id)).await.map_err(|_| AppError::not_found("group"))?;
    check_group(db, input.parent_id).await?;
    if let Some(parent) = input.parent_id {
        // A group cannot be placed under itself or one of its descendants.
        let cyclic: i64 = sqlx::query_scalar(
            "WITH RECURSIVE sub(id) AS (SELECT ?1 UNION SELECT g.id FROM device_groups g JOIN sub s ON g.parent_id = s.id) \
             SELECT COUNT(*) FROM sub WHERE id = ?2",
        )
        .bind(id)
        .bind(parent)
        .fetch_one(db)
        .await?;
        if cyclic > 0 {
            return Err(AppError::invalid("a group cannot be moved inside itself"));
        }
    }
    sqlx::query("UPDATE device_groups SET parent_id = ?, name = ?, kind = ?, sort_order = ? WHERE id = ?")
        .bind(input.parent_id)
        .bind(&input.name)
        .bind(&input.kind)
        .bind(input.sort_order)
        .bind(id)
        .execute(db)
        .await?;
    Ok(DeviceGroup { id, parent_id: input.parent_id, name: input.name, kind: input.kind, sort_order: input.sort_order })
}

/// Deletes a group and its sub-groups. Devices in them become ungrouped.
pub async fn delete_group(db: &Db, id: i64) -> AppResult<()> {
    let n = sqlx::query("DELETE FROM device_groups WHERE id = ?").bind(id).execute(db).await?.rows_affected();
    if n == 0 {
        return Err(AppError::not_found("group"));
    }
    Ok(())
}

// ---- configuration export / import ----------------------------------------

/// Portable inventory description. Contains no passwords by design.
#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigExport {
    pub format: String,
    pub version: u32,
    pub exported_at: String,
    pub groups: Vec<ExportGroup>,
    pub devices: Vec<ExportDevice>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportGroup {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub sort_order: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportDevice {
    pub name: String,
    pub kind: String,
    pub driver: String,
    #[serde(default)]
    pub manufacturer: String,
    #[serde(default)]
    pub model: String,
    pub host: String,
    pub http_port: i64,
    pub rtsp_port: i64,
    #[serde(default)]
    pub use_https: bool,
    #[serde(default)]
    pub username: String,
    #[serde(default = "tcp")]
    pub rtsp_transport: String,
    #[serde(default)]
    pub group_id: Option<i64>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub channels: Vec<ExportChannel>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportChannel {
    pub channel_number: i64,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub main_stream_url: String,
    #[serde(default)]
    pub sub_stream_url: String,
    #[serde(default)]
    pub onvif_main_token: String,
    #[serde(default)]
    pub onvif_sub_token: String,
    #[serde(default)]
    pub ptz_capable: bool,
}

fn tcp() -> String {
    "tcp".into()
}
fn yes() -> bool {
    true
}

pub const EXPORT_FORMAT: &str = "sentravue-inventory";

pub async fn export_config(db: &Db) -> AppResult<ConfigExport> {
    let groups = list_groups(db)
        .await?
        .into_iter()
        .map(|g| ExportGroup { id: g.id, parent_id: g.parent_id, name: g.name, kind: g.kind, sort_order: g.sort_order })
        .collect();
    let mut devices = Vec::new();
    for d in list_devices(db).await? {
        let channels = list_channels(db, Some(d.id))
            .await?
            .into_iter()
            .map(|c| ExportChannel {
                channel_number: c.channel_number,
                name: c.name,
                enabled: c.enabled,
                main_stream_url: c.main_stream_url,
                sub_stream_url: c.sub_stream_url,
                onvif_main_token: c.onvif_main_token,
                onvif_sub_token: c.onvif_sub_token,
                ptz_capable: c.ptz_capable,
            })
            .collect();
        devices.push(ExportDevice {
            name: d.name,
            kind: d.kind,
            driver: d.driver,
            manufacturer: d.manufacturer,
            model: d.model,
            host: d.host,
            http_port: d.http_port,
            rtsp_port: d.rtsp_port,
            use_https: d.use_https,
            username: d.username,
            rtsp_transport: d.rtsp_transport,
            group_id: d.group_id,
            enabled: d.enabled,
            notes: d.notes,
            channels,
        });
    }
    Ok(ConfigExport { format: EXPORT_FORMAT.into(), version: 1, exported_at: now(), groups, devices })
}

#[derive(Debug, Default, Serialize)]
pub struct ImportResult {
    pub groups_created: u32,
    pub devices_created: u32,
    pub devices_skipped: u32,
    pub channels_created: u32,
    pub errors: Vec<String>,
}

/// Imports an inventory. Devices that already exist (same address, ports
/// and driver) are skipped, never overwritten. Imported devices have no
/// password until an administrator enters one.
pub async fn import_config(db: &Db, cfg: ConfigExport) -> AppResult<ImportResult> {
    if cfg.format != EXPORT_FORMAT || cfg.version != 1 {
        return Err(AppError::invalid("file is not a Sentravue inventory export (version 1)"));
    }
    if cfg.devices.len() > 100_000 || cfg.groups.len() > 100_000 {
        return Err(AppError::invalid("inventory file is unreasonably large"));
    }
    let mut result = ImportResult::default();
    let mut group_map = std::collections::HashMap::<i64, i64>::new();

    // Parents before children; anything left over has a missing parent and
    // is attached at the top level.
    let mut pending: Vec<&ExportGroup> = cfg.groups.iter().collect();
    while !pending.is_empty() {
        let before = pending.len();
        let mut next = Vec::new();
        for g in pending {
            let parent = match g.parent_id {
                None => Some(None),
                Some(p) => group_map.get(&p).map(|id| Some(*id)),
            };
            match parent {
                Some(parent_id) => {
                    let input =
                        GroupInput { name: g.name.clone(), parent_id, kind: g.kind.clone(), sort_order: g.sort_order };
                    match create_group(db, input).await {
                        Ok(created) => {
                            group_map.insert(g.id, created.id);
                            result.groups_created += 1;
                        }
                        Err(e) => result.errors.push(format!("group '{}': {e}", g.name)),
                    }
                }
                None => next.push(g),
            }
        }
        if next.len() == before {
            for g in next {
                result.errors.push(format!("group '{}': parent not found; skipped", g.name));
            }
            break;
        }
        pending = next;
    }

    for d in cfg.devices {
        let input = DeviceInput {
            name: d.name.clone(),
            kind: d.kind,
            driver: d.driver,
            host: d.host,
            http_port: d.http_port,
            rtsp_port: d.rtsp_port,
            use_https: d.use_https,
            username: d.username,
            password: None,
            rtsp_transport: d.rtsp_transport,
            group_id: d.group_id.and_then(|g| group_map.get(&g).copied()),
            enabled: d.enabled,
            notes: d.notes,
            manufacturer: d.manufacturer,
            model: d.model,
        };
        let device = match create_device(db, input).await {
            Ok(dev) => dev,
            Err(AppError::Conflict(_)) => {
                result.devices_skipped += 1;
                continue;
            }
            Err(e) => {
                result.errors.push(format!("device '{}': {e}", d.name));
                continue;
            }
        };
        result.devices_created += 1;
        for c in d.channels {
            let input = ChannelInput {
                channel_number: c.channel_number,
                name: c.name,
                enabled: c.enabled,
                main_stream_url: c.main_stream_url,
                sub_stream_url: c.sub_stream_url,
                onvif_main_token: c.onvif_main_token,
                onvif_sub_token: c.onvif_sub_token,
                ptz_capable: c.ptz_capable,
                ..Default::default()
            };
            match create_channel(db, device.id, input).await {
                Ok(_) => result.channels_created += 1,
                Err(e) => result.errors.push(format!("device '{}' channel {}: {e}", d.name, c.channel_number)),
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, host: &str) -> DeviceInput {
        DeviceInput {
            name: name.into(),
            kind: "nvr".into(),
            driver: "rtsp".into(),
            host: host.into(),
            http_port: 80,
            rtsp_port: 554,
            use_https: false,
            username: "admin".into(),
            password: Some("cam-secret-123".into()),
            rtsp_transport: "tcp".into(),
            group_id: None,
            enabled: true,
            notes: String::new(),
            manufacturer: String::new(),
            model: String::new(),
        }
    }

    fn channel(n: i64) -> ChannelInput {
        ChannelInput {
            channel_number: n,
            name: format!("Cam {n}"),
            enabled: true,
            main_stream_url: format!("rtsp://192.0.2.10:554/ch{n}/main"),
            sub_stream_url: format!("rtsp://192.0.2.10:554/ch{n}/sub"),
            ..Default::default()
        }
    }

    async fn db() -> Db {
        crate::db::open_in_memory().await.unwrap()
    }

    #[tokio::test]
    async fn password_is_encrypted_at_rest_and_never_returned() {
        let db = db().await;
        let d = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        assert!(d.has_password);
        let json = serde_json::to_string(&d).unwrap();
        assert!(!json.contains("cam-secret-123"));
        let blob: Vec<u8> = sqlx::query_scalar("SELECT password_enc FROM devices WHERE id = ?")
            .bind(d.id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(!blob.windows(14).any(|w| w == b"cam-secret-123"));
        let creds = credentials(&db, d.id).await.unwrap();
        assert_eq!(creds.password, "cam-secret-123");
        assert!(!format!("{creds:?}").contains("cam-secret-123"));
    }

    #[tokio::test]
    async fn unchanged_status_is_not_rewritten_every_check() {
        let db = db().await;
        let d = create_device(&db, device("NVR 02", "192.0.2.11")).await.unwrap();
        let seen = |db: Db| async move {
            sqlx::query_scalar::<_, Option<String>>("SELECT last_seen_at FROM devices WHERE id = ?")
                .bind(d.id)
                .fetch_one(&db)
                .await
                .unwrap()
        };
        set_device_status(&db, d.id, "online", "").await.unwrap();
        let first = seen(db.clone()).await.expect("seen");
        assert_eq!(set_device_status(&db, d.id, "online", "").await.unwrap(), None);
        assert_eq!(seen(db.clone()).await.as_deref(), Some(first.as_str()));

        // A stale "last seen" is refreshed; a new detail or status is written.
        sqlx::query("UPDATE devices SET last_seen_at = '2026-01-01T00:00:00.000Z' WHERE id = ?")
            .bind(d.id)
            .execute(&db)
            .await
            .unwrap();
        set_device_status(&db, d.id, "online", "").await.unwrap();
        assert_ne!(seen(db.clone()).await.as_deref(), Some("2026-01-01T00:00:00.000Z"));
        set_device_status(&db, d.id, "online", "clock 40 s off").await.unwrap();
        let detail: String = sqlx::query_scalar("SELECT status_detail FROM devices WHERE id = ?")
            .bind(d.id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(detail, "clock 40 s off");
        assert_eq!(set_device_status(&db, d.id, "offline", "x").await.unwrap().as_deref(), Some("online"));
    }

    async fn scope_of(db: &Db, id: i64) -> String {
        sqlx::query_scalar("SELECT credential_scope FROM devices WHERE id = ?").bind(id).fetch_one(db).await.unwrap()
    }

    #[tokio::test]
    async fn new_passwords_are_machine_scoped() {
        let db = db().await;
        let d = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        assert_eq!(scope_of(&db, d.id).await, "machine");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn user_scoped_passwords_are_rescoped_to_machine() {
        let db = db().await;
        let with_pw = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        let mut input = device("NVR 02", "192.0.2.11");
        input.password = None;
        let without_pw = create_device(&db, input).await.unwrap();
        // Simulate rows written by version 0.1 (user scope).
        let old = dpapi::protect("cam-secret-123", dpapi::Scope::User).unwrap();
        sqlx::query("UPDATE devices SET password_enc = ?, credential_scope = 'user' WHERE id = ?")
            .bind(&old)
            .bind(with_pw.id)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE devices SET credential_scope = 'user' WHERE id = ?")
            .bind(without_pw.id)
            .execute(&db)
            .await
            .unwrap();
        // A blob from another account cannot be decrypted and stays pending.
        let foreign = create_device(&db, device("NVR 03", "192.0.2.12")).await.unwrap();
        sqlx::query("UPDATE devices SET password_enc = X'00010203', credential_scope = 'user' WHERE id = ?")
            .bind(foreign.id)
            .execute(&db)
            .await
            .unwrap();

        let r = rescope_credentials(&db).await.unwrap();
        assert_eq!(r, Rescoped { upgraded: 1, pending: 1 });
        assert_eq!(scope_of(&db, with_pw.id).await, "machine");
        assert_eq!(scope_of(&db, without_pw.id).await, "machine");
        assert_eq!(scope_of(&db, foreign.id).await, "user");
        let blob: Vec<u8> = sqlx::query_scalar("SELECT password_enc FROM devices WHERE id = ?")
            .bind(with_pw.id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_ne!(blob, old, "the blob was re-encrypted");
        assert_eq!(credentials(&db, with_pw.id).await.unwrap().password, "cam-secret-123");

        // Running again changes nothing.
        assert_eq!(rescope_credentials(&db).await.unwrap(), Rescoped { upgraded: 0, pending: 1 });
    }

    #[tokio::test]
    async fn update_keeps_clears_or_replaces_password() {
        let db = db().await;
        let d = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        let mut input = device("NVR 01 renamed", "192.0.2.10");
        input.password = None;
        update_device(&db, d.id, input).await.unwrap();
        assert_eq!(credentials(&db, d.id).await.unwrap().password, "cam-secret-123");
        let mut input = device("NVR 01", "192.0.2.10");
        input.password = Some("new-secret".into());
        update_device(&db, d.id, input).await.unwrap();
        assert_eq!(credentials(&db, d.id).await.unwrap().password, "new-secret");
        let mut input = device("NVR 01", "192.0.2.10");
        input.password = Some(String::new());
        let d = update_device(&db, d.id, input).await.unwrap();
        assert!(!d.has_password);
    }

    #[tokio::test]
    async fn duplicate_devices_and_channels_are_rejected() {
        let db = db().await;
        let d = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        assert!(matches!(create_device(&db, device("Same box", "192.0.2.10")).await, Err(AppError::Conflict(_))));
        create_channel(&db, d.id, channel(1)).await.unwrap();
        assert!(matches!(create_channel(&db, d.id, channel(1)).await, Err(AppError::Conflict(_))));
    }

    #[tokio::test]
    async fn many_channels_can_be_registered_without_a_limit() {
        let db = db().await;
        let d = create_device(&db, device("Big NVR", "192.0.2.10")).await.unwrap();
        let found: Vec<_> = (1..=600).map(channel).collect();
        let r = sync_channels(&db, d.id, found).await.unwrap();
        assert_eq!(r.added, 600);
        assert_eq!(get_device(&db, d.id).await.unwrap().channel_count, 600);
    }

    #[tokio::test]
    async fn sync_is_idempotent_and_preserves_names() {
        let db = db().await;
        let d = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        sync_channels(&db, d.id, vec![channel(1), channel(2)]).await.unwrap();
        let first = list_channels(&db, Some(d.id)).await.unwrap();
        let mut renamed = channel(1);
        renamed.name = "Entrance".into();
        update_channel(&db, first[0].id, renamed).await.unwrap();
        let r = sync_channels(&db, d.id, vec![channel(1), channel(2), channel(3)]).await.unwrap();
        assert_eq!((r.added, r.updated), (1, 2));
        let after = list_channels(&db, Some(d.id)).await.unwrap();
        assert_eq!(after.len(), 3);
        assert_eq!(after[0].name, "Entrance");
    }

    #[tokio::test]
    async fn deleting_device_removes_channels() {
        let db = db().await;
        let d = create_device(&db, device("NVR 01", "192.0.2.10")).await.unwrap();
        sync_channels(&db, d.id, vec![channel(1), channel(2)]).await.unwrap();
        delete_device(&db, d.id).await.unwrap();
        assert!(list_channels(&db, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn group_cycles_are_rejected_and_delete_ungroups_devices() {
        let db = db().await;
        let g = |name: &str, parent| GroupInput {
            name: name.into(),
            parent_id: parent,
            kind: "building".into(),
            sort_order: 0,
        };
        let a = create_group(&db, g("A", None)).await.unwrap();
        let b = create_group(&db, g("B", Some(a.id))).await.unwrap();
        assert!(update_group(&db, a.id, g("A", Some(b.id))).await.is_err());
        assert!(update_group(&db, a.id, g("A", Some(a.id))).await.is_err());
        let mut input = device("NVR", "192.0.2.10");
        input.group_id = Some(b.id);
        let d = create_device(&db, input).await.unwrap();
        delete_group(&db, a.id).await.unwrap();
        assert!(list_groups(&db).await.unwrap().is_empty());
        assert_eq!(get_device(&db, d.id).await.unwrap().group_id, None);
    }

    #[tokio::test]
    async fn export_contains_no_passwords_and_round_trips() {
        let db = db().await;
        let g = create_group(
            &db,
            GroupInput { name: "Building A".into(), parent_id: None, kind: "building".into(), sort_order: 0 },
        )
        .await
        .unwrap();
        let mut input = device("NVR 01", "192.0.2.10");
        input.group_id = Some(g.id);
        let d = create_device(&db, input).await.unwrap();
        sync_channels(&db, d.id, vec![channel(1), channel(2)]).await.unwrap();

        let json = serde_json::to_string(&export_config(&db).await.unwrap()).unwrap();
        assert!(!json.contains("cam-secret-123"));
        assert!(!json.to_lowercase().contains("password"));

        let other = self::db().await;
        let r = import_config(&other, serde_json::from_str(&json).unwrap()).await.unwrap();
        assert_eq!((r.groups_created, r.devices_created, r.channels_created), (1, 1, 2));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let imported = list_devices(&other).await.unwrap();
        assert!(!imported[0].has_password);
        assert!(imported[0].group_id.is_some());
        // Importing again skips the existing device.
        let again = import_config(&other, serde_json::from_str(&json).unwrap()).await.unwrap();
        assert_eq!((again.devices_created, again.devices_skipped), (0, 1));
    }

    #[tokio::test]
    async fn import_rejects_foreign_files() {
        let db = db().await;
        let cfg = ConfigExport {
            format: "something-else".into(),
            version: 1,
            exported_at: String::new(),
            groups: vec![],
            devices: vec![],
        };
        assert!(import_config(&db, cfg).await.is_err());
    }

    async fn ptz_of(db: &Db, device_id: i64, n: i64) -> bool {
        sqlx::query_scalar("SELECT ptz_capable FROM channels WHERE device_id = ? AND channel_number = ?")
            .bind(device_id)
            .bind(n)
            .fetch_one(db)
            .await
            .unwrap()
    }

    async fn checked_at(db: &Db, device_id: i64) -> Option<String> {
        sqlx::query_scalar("SELECT ptz_checked_at FROM devices WHERE id = ?")
            .bind(device_id)
            .fetch_one(db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn sync_keeps_ptz_mark_when_not_checked() {
        let db = db().await;
        let d = create_device(&db, device("NVR P1", "192.0.2.50")).await.unwrap();
        sync_channels(&db, d.id, vec![channel(1)]).await.unwrap();
        set_ptz_detected(&db, d.id, &BTreeMap::from([(1, true)]), true).await.unwrap();
        assert!(ptz_of(&db, d.id, 1).await);
        // A re-sync that did not check PTZ (ptz_detected None) keeps the mark.
        sync_channels(&db, d.id, vec![channel(1)]).await.unwrap();
        assert!(ptz_of(&db, d.id, 1).await);
    }

    #[tokio::test]
    async fn sync_sets_ptz_mark_when_detected() {
        let db = db().await;
        let d = create_device(&db, device("NVR P2", "192.0.2.51")).await.unwrap();
        let yes = ChannelInput { ptz_detected: Some(true), ..channel(1) };
        let no = ChannelInput { ptz_detected: Some(false), ..channel(2) };
        sync_channels(&db, d.id, vec![yes, no]).await.unwrap();
        assert!(ptz_of(&db, d.id, 1).await);
        assert!(!ptz_of(&db, d.id, 2).await);
        let flip = ChannelInput { ptz_detected: Some(false), ..channel(1) };
        sync_channels(&db, d.id, vec![flip]).await.unwrap();
        assert!(!ptz_of(&db, d.id, 1).await);
    }

    #[tokio::test]
    async fn manual_mark_survives_detection_and_import() {
        let db = db().await;
        let d = create_device(&db, device("NVR P3", "192.0.2.52")).await.unwrap();
        sync_channels(&db, d.id, vec![channel(1), channel(2)]).await.unwrap();
        let all = list_channels(&db, Some(d.id)).await.unwrap();
        let ch1 = all.iter().find(|c| c.channel_number == 1).unwrap();
        let ch2 = all.iter().find(|c| c.channel_number == 2).unwrap();
        assert_eq!(ch1.ptz_manual, None);
        let on = set_channel_ptz_manual(&db, ch1.id, Some(true)).await.unwrap();
        assert_eq!(on.ptz_manual, Some(true));
        assert!(on.ptz_capable);
        let off = set_channel_ptz_manual(&db, ch2.id, Some(false)).await.unwrap();
        assert_eq!(off.ptz_manual, Some(false));
        assert!(!off.ptz_capable);

        // Detection and a sync both say the opposite; the manual marks win.
        set_ptz_detected(&db, d.id, &BTreeMap::from([(1, false), (2, true)]), true).await.unwrap();
        let opposite = vec![
            ChannelInput { ptz_detected: Some(false), ..channel(1) },
            ChannelInput { ptz_detected: Some(true), ..channel(2) },
        ];
        sync_channels(&db, d.id, opposite).await.unwrap();
        assert!(ptz_of(&db, d.id, 1).await);
        assert!(!ptz_of(&db, d.id, 2).await);

        // Clearing the override hands the mark back to detection.
        let cleared = set_channel_ptz_manual(&db, ch1.id, None).await.unwrap();
        assert_eq!(cleared.ptz_manual, None);
        set_ptz_detected(&db, d.id, &BTreeMap::from([(1, false)]), true).await.unwrap();
        assert!(!ptz_of(&db, d.id, 1).await);
    }

    #[tokio::test]
    async fn update_channel_keeps_manual_ptz_mark() {
        let db = db().await;
        let d = create_device(&db, device("NVR P5", "192.0.2.54")).await.unwrap();
        let a = create_channel(&db, d.id, channel(1)).await.unwrap();
        let b = create_channel(&db, d.id, channel(2)).await.unwrap();
        set_channel_ptz_manual(&db, a.id, Some(true)).await.unwrap();
        // An edit that omits ptz_capable (false) leaves the manual mark alone.
        let edited = update_channel(&db, a.id, ChannelInput { name: "Renamed".into(), ..channel(1) }).await.unwrap();
        assert_eq!(edited.name, "Renamed");
        assert!(edited.ptz_capable);
        assert_eq!(edited.ptz_manual, Some(true));
        // Without a manual mark the edit still sets it.
        let plain = update_channel(&db, b.id, ChannelInput { ptz_capable: true, ..channel(2) }).await.unwrap();
        assert!(plain.ptz_capable);
        // Clearing the override leaves the stored mark as it was.
        let cleared = set_channel_ptz_manual(&db, a.id, None).await.unwrap();
        assert_eq!(cleared.ptz_manual, None);
        assert!(cleared.ptz_capable);
    }

    /// The camera dialog sends the `ptz_capable` it read when it opened; on a
    /// Dahua device PTZ belongs to the check and the manual choice, so a
    /// stale value from the dialog must not undo a check that came meanwhile.
    #[tokio::test]
    async fn update_channel_keeps_dahua_ptz_detection() {
        let db = db().await;
        let d =
            create_device(&db, DeviceInput { driver: "dahua".into(), ..device("NVR P6", "192.0.2.55") }).await.unwrap();
        let a = create_channel(&db, d.id, channel(1)).await.unwrap();
        let b = create_channel(&db, d.id, ChannelInput { ptz_capable: true, ..channel(2) }).await.unwrap();
        // The dialogs open (a: no PTZ, b: PTZ), then the check finds the opposite.
        set_ptz_detected(&db, d.id, &BTreeMap::from([(1, true), (2, false)]), true).await.unwrap();
        let a = update_channel(&db, a.id, ChannelInput { name: "Renamed".into(), ..channel(1) }).await.unwrap();
        assert_eq!(a.name, "Renamed");
        assert!(a.ptz_capable, "the check's mark is kept");
        let b = update_channel(&db, b.id, ChannelInput { ptz_capable: true, ..channel(2) }).await.unwrap();
        assert!(!b.ptz_capable, "the check's 'no PTZ' is kept");
    }

    #[tokio::test]
    async fn ptz_checked_at_set_only_when_complete() {
        let db = db().await;
        let d = create_device(&db, device("NVR P4", "192.0.2.53")).await.unwrap();
        sync_channels(&db, d.id, vec![channel(1)]).await.unwrap();
        assert_eq!(checked_at(&db, d.id).await, None);
        set_ptz_detected(&db, d.id, &BTreeMap::from([(1, true)]), false).await.unwrap();
        assert_eq!(checked_at(&db, d.id).await, None);
        assert!(ptz_of(&db, d.id, 1).await);
        set_ptz_detected(&db, d.id, &BTreeMap::from([(1, true)]), true).await.unwrap();
        assert!(checked_at(&db, d.id).await.is_some());
    }
}
