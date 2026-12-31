//! Device management: inventory, channels, groups, connection tests,
//! ONVIF probing, discovery and configuration import/export.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{audit_ok, permit, session};
use crate::app::{probe_reachable, Core};
use crate::devices::model::*;
use crate::devices::onvif::discovery::{self, Cidr, Discovered};
use crate::devices::onvif::{DeviceInfo, OnvifClient};
use crate::devices::repo::{self, ConfigExport, DeviceCredentials, ImportResult, SyncResult};
use crate::devices::templates;
use crate::error::{AppError, AppResult};
use crate::security::permissions as p;

const ONVIF_TIMEOUT: Duration = Duration::from_secs(8);

pub async fn list_devices(core: &Core, token: &str) -> AppResult<Vec<Device>> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_VIEW).await?;
    repo::list_devices(&core.db).await
}

/// Fills in the driver when the form left it to Sentravue (`"auto"`), by
/// asking the device without logging in. The type (NVR, DVR...) is then
/// read from the device after the first login, as SmartPSS does.
async fn resolve_driver(input: &mut DeviceInput) -> AppResult<()> {
    if input.driver != "auto" {
        return Ok(());
    }
    let host = crate::devices::model::validate_host(&input.host)?;
    let port = u16::try_from(input.http_port).map_err(|_| AppError::invalid("HTTP port must be 1 to 65535"))?;
    input.driver = match crate::devices::drivers::detect_driver(&host, port, input.use_https).await {
        Some(d) => d.to_string(),
        None => {
            return Err(AppError::invalid(format!(
                "no device answered at {host} on port {port}: check the address and that the device is on"
            )))
        }
    };
    Ok(())
}

pub async fn create_device(core: &Core, token: &str, mut input: DeviceInput) -> AppResult<Device> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    resolve_driver(&mut input).await?;
    let d = repo::create_device(&core.db, input).await?;
    audit_ok(
        core,
        &s,
        "device.create",
        format!("device:{}", d.id),
        json!({ "name": d.name, "host": d.host, "driver": d.driver }),
    )
    .await;
    // Read the channels straight away, as SmartPSS does on add, so the
    // cameras are in Live View without a separate step. It runs in the
    // background: a slow or unreachable device must not hold the window.
    if d.enabled && imports_channels(&d.driver) {
        let (core, id) = (core.self_arc(), d.id);
        tokio::spawn(async move {
            let _ = import_from_device(&core, id, true).await;
        });
    }
    // Online / offline / password rejected within seconds, not at the next pass.
    crate::supervisor::check_soon(core.self_arc(), d.id);
    Ok(d)
}

/// Drivers whose channels can be read from the device.
pub fn imports_channels(driver: &str) -> bool {
    crate::devices::drivers::supports(driver) || driver == "onvif"
}

const CLOCK_SKEW_WARN_SECS: i64 = 30;

/// Reads identity, clock and channels from a device and stores them.
/// Dahua and Hikvision devices use their HTTP API, falling back to ONVIF
/// if that fails for a reason other than rejected credentials. The result
/// is recorded as an event and in the device's status detail, so the
/// operator sees why cameras are missing.
pub async fn import_from_device(core: &Core, device_id: i64, check_ptz: bool) -> AppResult<SyncResult> {
    let _serial = core.import_lock.lock().await;
    let d = repo::get_device(&core.db, device_id).await?;
    let result = read_device(core, &d, check_ptz).await;
    let (severity, message) = match &result {
        Ok((r, via)) => {
            let total = r.added + r.updated;
            repo::set_device_status(&core.db, device_id, "online", "").await?;
            core.publish_status("device", device_id, device_id, "online", "");
            tracing::info!(device_id, via, added = r.added, updated = r.updated, "channels imported");
            ("info", format!("{}: {total} channels read ({} new) via {via}", d.name, r.added))
        }
        Err(AppError::DeviceAuth) => {
            repo::set_device_status(&core.db, device_id, "auth_failed", "credentials rejected").await?;
            core.publish_status("device", device_id, device_id, "auth_failed", "credentials rejected");
            ("critical", format!("{}: the device rejected the user name or password", d.name))
        }
        Err(e) => {
            // Unreachable is "offline", as the status check reports it; only
            // other failures are "error" (T-M11-10).
            let status = crate::supervisor::outcome_for_error(e).status;
            let detail = format!("channels not read: {e}");
            repo::set_device_status(&core.db, device_id, status, &detail).await?;
            core.publish_status("device", device_id, device_id, status, &detail);
            tracing::warn!(device_id, error = %e, "channel import failed");
            ("warning", format!("{}: {detail}", d.name))
        }
    };
    core.events
        .record_logged(crate::events::NewEvent {
            kind: crate::events::kind::DEVICE_EVENT,
            severity,
            source: "system",
            device_id: Some(device_id),
            channel_id: None,
            message,
            details: json!({ "action": "channel_import" }),
        })
        .await;
    result.map(|(r, _)| r)
}

async fn read_device(core: &Core, d: &Device, check_ptz: bool) -> AppResult<(SyncResult, &'static str)> {
    use crate::devices::drivers;
    if drivers::supports(&d.driver) {
        let creds = repo::credentials(&core.db, d.id).await?;
        match drivers::probe(&creds).await {
            Ok(report) => {
                let id = &report.identity;
                repo::set_device_identity(&core.db, d.id, &id.manufacturer, &id.model, &id.firmware, &id.serial_number)
                    .await?;
                repo::set_device_clock(&core.db, d.id, report.clock_skew_secs).await?;
                // The type comes from the device, as in SmartPSS: Dahua's class
                // (or its model name); Hikvision's model name (its deviceType is
                // unreliable on these DVRs).
                let kind = if d.driver == "dahua" {
                    use crate::devices::vendor_import::{dahua_kind, dahua_kind_from_model};
                    dahua_kind(&id.device_class).or_else(|| dahua_kind_from_model(&id.model))
                } else {
                    drivers::hikvision_kind_from_model(&id.model)
                };
                if let Some(kind) = kind {
                    repo::set_device_kind(&core.db, d.id, kind).await?;
                }
                if let Some(skew) = report.clock_skew_secs.filter(|s| s.abs() >= CLOCK_SKEW_WARN_SECS) {
                    core.events
                        .record_logged(crate::events::NewEvent {
                            kind: crate::events::kind::CLOCK_SKEW,
                            severity: "warning",
                            source: "system",
                            device_id: Some(d.id),
                            channel_id: None,
                            message: format!("{}: device clock is {} this computer", d.name, describe_skew(skew)),
                            details: json!({ "skew_secs": skew }),
                        })
                        .await;
                }
                let inputs = drivers::channel_inputs(&creds, &report.channels);
                let r = repo::sync_channels(&core.db, d.id, inputs).await?;
                // Optional: a time-out here does not fail the import.
                let _ = read_camera_presence(core, d.id).await;
                if check_ptz && d.driver == "dahua" {
                    // The import itself succeeded; a failed check only logs.
                    if let Err(e) = detect_ptz(core, d.id, &creds).await {
                        tracing::warn!(device_id = d.id, error = %e, "PTZ check failed");
                    }
                }
                return Ok((r, if d.driver == "dahua" { "Dahua HTTP API" } else { "Hikvision ISAPI" }));
            }
            Err(AppError::DeviceAuth) => return Err(AppError::DeviceAuth),
            Err(e) => {
                tracing::info!(device_id = d.id, error = %e, "vendor API failed; trying ONVIF");
                return match read_onvif(core, d.id, true).await {
                    Ok(r) => Ok((r, "ONVIF")),
                    // Report the vendor API's error: it is the expected path.
                    Err(_) => Err(e),
                };
            }
        }
    }
    if d.driver == "onvif" {
        return Ok((read_onvif(core, d.id, false).await?, "ONVIF"));
    }
    Err(AppError::Unsupported("generic RTSP devices cannot be probed; add their channels manually".into()))
}

/// Asks a Dahua recorder or IP camera which of its channels have a PTZ head
/// and stores the answer (a hand mark wins). Channels with no camera are not
/// asked. Other device kinds (DVRs) are left alone (`None`). An incomplete
/// check stores what it found but does not count as done.
pub(crate) async fn detect_ptz(
    core: &Core,
    device_id: i64,
    creds: &repo::DeviceCredentials,
) -> AppResult<Option<crate::devices::drivers::PtzScan>> {
    let d = repo::get_device(&core.db, device_id).await?;
    if !matches!(d.kind.as_str(), "nvr" | "ip_camera") {
        return Ok(None);
    }
    let channels: Vec<(i64, bool)> = repo::list_channels(&core.db, Some(device_id))
        .await?
        .iter()
        .map(|c| (c.channel_number, !c.no_camera))
        .collect();
    let scan = crate::devices::drivers::ptz_scan(creds, &channels).await;
    repo::set_ptz_detected(&core.db, device_id, &scan.marks, scan.complete).await?;
    if scan.refused {
        tracing::info!(device_id, "PTZ check: the device refused the login");
        // Whoever asked (a manual read or the health supervisor), the
        // background check does not try again until the settings change.
        crate::supervisor::note_ptz_refused(&d);
    }
    Ok(Some(scan))
}

/// Why a channel's "no camera" mark was cleared, for the event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmarked {
    /// The recorder reports a camera (or stopped listing the channel).
    CameraReported,
    /// The recorder no longer answers the camera-state request, or refused
    /// it: without its word, the channel is dialled as before.
    NoAnswer,
    /// The device settings changed; the marks are read again.
    SettingsChanged,
}

/// Reads which channels have a camera behind them (Dahua `getCameraState`,
/// one read-only request) and stores the marks. A recorder that refused the
/// request, or does not offer it (NVR .52, firmware 3.210, 17 Nov 2026,
/// answers "Error ErrorID=2, Detail=Invalid Request!"), is not asked again
/// until its settings change or the application restarts. A refusal, or no
/// answer, clears the device's marks so a mark never outlives the answer
/// that set it. A time-out keeps them.
pub async fn read_camera_presence(core: &Core, device_id: i64) -> AppResult<()> {
    if core.camera_state_skipped.lock().map(|s| s.contains(&device_id)).unwrap_or(true) {
        return Ok(());
    }
    let skip_from_now = |why: &str| {
        tracing::info!(device_id, why, "camera state not asked again until the device settings change");
        if let Ok(mut s) = core.camera_state_skipped.lock() {
            s.insert(device_id);
        }
    };
    let d = repo::get_device(&core.db, device_id).await?;
    let creds = repo::credentials(&core.db, device_id).await?;
    let (states, why) = match crate::devices::drivers::empty_slots(&creds).await {
        Ok(Some(states)) => (states, Unmarked::CameraReported),
        Ok(None) => {
            skip_from_now("not offered");
            (Default::default(), Unmarked::NoAnswer)
        }
        Err(AppError::DeviceAuth) => {
            skip_from_now("refused");
            (Default::default(), Unmarked::NoAnswer)
        }
        Err(e) => {
            tracing::debug!(device_id, error = %e, "camera state not read; marks kept");
            return Err(e);
        }
    };
    store_camera_presence(core, device_id, &d.name, &states, why).await?;
    Ok(())
}

/// Called when a device's settings change: forgets a refusal and clears the
/// marks, which the next import or health pass reads again with the new
/// settings.
pub async fn reset_camera_presence(core: &Core, device_id: i64, device_name: &str) -> AppResult<()> {
    if let Ok(mut s) = core.camera_state_skipped.lock() {
        s.remove(&device_id);
    }
    store_camera_presence(core, device_id, device_name, &Default::default(), Unmarked::SettingsChanged).await?;
    Ok(())
}

/// Stores which channels have no camera behind them (from the recorder's
/// own camera state) and logs each change once, so an operator sees why a
/// channel stopped being dialled, or started again. Channels are never
/// deleted or switched off here.
pub async fn store_camera_presence(
    core: &Core,
    device_id: i64,
    device_name: &str,
    states: &std::collections::BTreeMap<i64, bool>,
    why_unmarked: Unmarked,
) -> AppResult<Vec<repo::NoCameraChange>> {
    let changes = repo::set_no_camera(&core.db, device_id, states).await?;
    let describe = |list: Vec<&repo::NoCameraChange>| {
        list.iter().map(|c| format!("{} ({})", c.channel_number, c.name)).collect::<Vec<_>>().join(", ")
    };
    let back = match why_unmarked {
        Unmarked::CameraReported => "the recorder reports a camera again on channel(s) {}",
        Unmarked::NoAnswer => "the recorder no longer says which channels are empty; channel(s) {} are dialled again",
        Unmarked::SettingsChanged => "settings changed; channel(s) {} are dialled again until the recorder is read",
    };
    let (empty, cleared): (Vec<_>, Vec<_>) = changes.iter().partition(|c| c.no_camera);
    for (list, message) in [
        (empty, "the recorder reports no camera on channel(s) {}; they are kept but not dialled in Live View"),
        (cleared, back),
    ] {
        if list.is_empty() {
            continue;
        }
        let numbers: Vec<i64> = list.iter().map(|c| c.channel_number).collect();
        tracing::info!(device_id, channels = ?numbers, no_camera = list[0].no_camera, "camera presence changed");
        core.events
            .record_logged(crate::events::NewEvent {
                kind: crate::events::kind::DEVICE_EVENT,
                severity: "info",
                source: "system",
                device_id: Some(device_id),
                channel_id: None,
                message: format!("{device_name}: {}", message.replace("{}", &describe(list))),
                details: json!({ "action": "camera_presence", "channels": numbers }),
            })
            .await;
    }
    Ok(changes)
}

/// Reads the channels over ONVIF. `vendor_fallback`: a Dahua or Hikvision
/// device whose own API failed. Its PTZ marks come from the vendor check
/// (and the manual choice), which ONVIF knows nothing of, so ONVIF's PTZ
/// answer is not stored for it (a recorder's ONVIF often lists no PTZ).
async fn read_onvif(core: &Core, device_id: i64, vendor_fallback: bool) -> AppResult<SyncResult> {
    core.forget_onvif(device_id);
    let client = core.onvif(device_id).await?;
    let info = client.device_information().await?;
    repo::set_device_identity(
        &core.db,
        device_id,
        &info.manufacturer,
        &info.model,
        &info.firmware,
        &info.serial_number,
    )
    .await?;
    let mut channels = client.channels().await?;
    if vendor_fallback {
        for c in &mut channels {
            c.ptz_detected = None;
        }
    }
    repo::sync_channels(&core.db, device_id, channels).await
}

/// "3 h 47 min behind", "2 min 23 s ahead of".
pub fn describe_skew(skew_secs: i64) -> String {
    let a = skew_secs.unsigned_abs();
    let (h, m, s) = (a / 3600, (a % 3600) / 60, a % 60);
    let amount = match (h, m) {
        (0, 0) => format!("{s} s"),
        (0, _) => format!("{m} min {s} s"),
        _ => format!("{h} h {m} min"),
    };
    format!("{amount} {}", if skew_secs < 0 { "behind" } else { "ahead of" })
}

pub async fn update_device(core: &Core, token: &str, id: i64, input: DeviceInput) -> AppResult<Device> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let password_changed = input.password.is_some();
    // Moving a device to another address must not carry its stored
    // password there: require it to be entered again.
    let before = repo::get_device(&core.db, id).await?;
    if !password_changed && before.has_password && !crate::devices::model::same_host(&before.host, &input.host) {
        return Err(AppError::invalid(
            "enter the device's password again when changing its address; the stored password is only sent to the original address",
        ));
    }
    let d = repo::update_device(&core.db, id, input).await?;
    reset_camera_presence(core, id, &d.name).await?;
    // Connection details may have changed: drop cached clients and
    // reconnect running streams with the new settings.
    core.forget_onvif(id);
    for ch in repo::list_channels(&core.db, Some(id)).await? {
        if d.enabled {
            core.streams.restart_channel(ch.id);
        } else {
            core.recorder.stop(ch.id).await;
            core.streams.stop_channel(ch.id);
        }
    }
    audit_ok(
        core,
        &s,
        "device.update",
        format!("device:{id}"),
        json!({ "name": d.name, "host": d.host, "enabled": d.enabled, "password_changed": password_changed }),
    )
    .await;
    // Show the result of the new settings straight away.
    crate::supervisor::check_soon(core.self_arc(), d.id);
    Ok(d)
}

pub async fn delete_device(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let channels = repo::list_channels(&core.db, Some(id)).await?;
    let d = repo::delete_device(&core.db, id).await?;
    core.forget_onvif(id);
    for ch in channels {
        core.recorder.stop(ch.id).await;
        core.streams.stop_channel(ch.id);
    }
    audit_ok(core, &s, "device.delete", format!("device:{id}"), json!({ "name": d.name, "host": d.host })).await;
    Ok(())
}

pub async fn set_devices_enabled(core: &Core, token: &str, ids: Vec<i64>, enabled: bool) -> AppResult<u64> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let n = repo::set_devices_enabled(&core.db, &ids, enabled).await?;
    for id in &ids {
        for ch in repo::list_channels(&core.db, Some(*id)).await? {
            if enabled {
                core.streams.restart_channel(ch.id);
            } else {
                core.recorder.stop(ch.id).await;
                core.streams.stop_channel(ch.id);
            }
        }
    }
    audit_ok(core, &s, "device.bulk_enable", "", json!({ "ids": ids, "enabled": enabled })).await;
    Ok(n)
}

pub async fn move_devices(core: &Core, token: &str, ids: Vec<i64>, group_id: Option<i64>) -> AppResult<u64> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let n = repo::move_devices_to_group(&core.db, &ids, group_id).await?;
    audit_ok(core, &s, "device.bulk_move", "", json!({ "ids": ids, "group_id": group_id })).await;
    Ok(n)
}

/// Places cameras in a group of their own (null: not placed), independent
/// of the recorder they are connected to.
pub async fn move_channels(core: &Core, token: &str, ids: Vec<i64>, group_id: Option<i64>) -> AppResult<u64> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let n = repo::move_channels(&core.db, &ids, group_id).await?;
    audit_ok(core, &s, "channel.bulk_move", "", json!({ "ids": ids, "group_id": group_id, "changed": n })).await;
    Ok(n)
}

pub async fn delete_devices(core: &Core, token: &str, ids: Vec<i64>) -> AppResult<u64> {
    // AUTHZ-01: checked up front, also for an empty list.
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let mut n = 0;
    for id in ids {
        delete_device(core, token, id).await?;
        n += 1;
    }
    Ok(n)
}

// ---- channels --------------------------------------------------------------

pub async fn list_channels(core: &Core, token: &str, device_id: Option<i64>) -> AppResult<Vec<Channel>> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_VIEW).await?;
    repo::list_channels(&core.db, device_id).await
}

pub async fn create_channel(core: &Core, token: &str, device_id: i64, input: ChannelInput) -> AppResult<Channel> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let c = repo::create_channel(&core.db, device_id, input).await?;
    audit_ok(
        core,
        &s,
        "device.channel_create",
        format!("channel:{}", c.id),
        json!({ "device_id": device_id, "number": c.channel_number, "name": c.name }),
    )
    .await;
    Ok(c)
}

pub async fn update_channel(core: &Core, token: &str, id: i64, input: ChannelInput) -> AppResult<Channel> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let c = repo::update_channel(&core.db, id, input).await?;
    if c.enabled {
        core.streams.restart_channel(id);
    } else {
        core.recorder.stop(id).await;
        core.streams.stop_channel(id);
    }
    audit_ok(
        core,
        &s,
        "device.channel_update",
        format!("channel:{id}"),
        json!({ "name": c.name, "enabled": c.enabled }),
    )
    .await;
    Ok(c)
}

/// Sets the manual PTZ choice for a camera: `Some(true)` has PTZ, `Some(false)`
/// has none, `None` leaves it to the automatic check.
pub async fn set_channel_ptz(core: &Core, token: &str, id: i64, value: Option<bool>) -> AppResult<Channel> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let c = repo::set_channel_ptz_manual(&core.db, id, value).await?;
    audit_ok(core, &s, "device.channel_ptz", format!("channel:{id}"), json!({ "value": value })).await;
    Ok(c)
}

#[derive(Debug, Clone, Serialize)]
pub struct RenameResult {
    pub channel: Channel,
    /// The recorder (or camera) took the new name too.
    pub on_device: bool,
    /// Why the device kept its old name, when it did.
    pub device_message: String,
}

/// Renames a camera, on its recorder too where possible (SmartPSS "Rename").
/// The name in Sentravue changes even when the device refuses.
pub async fn rename_channel(core: &Core, token: &str, id: i64, name: &str) -> AppResult<RenameResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 63 || name.chars().any(char::is_control) {
        return Err(AppError::invalid("a camera name has 1 to 63 characters"));
    }
    let before = repo::get_channel(&core.db, id).await?;
    let device = repo::get_device(&core.db, before.device_id).await?;
    let (on_device, device_message) = if crate::devices::drivers::supports(&device.driver) && device.enabled {
        match repo::credentials(&core.db, device.id).await {
            Ok(creds) => match crate::devices::drivers::rename_channel(&creds, before.channel_number, name).await {
                Ok(()) => (true, String::new()),
                Err(e) => (false, e.to_string()),
            },
            Err(e) => (false, e.to_string()),
        }
    } else {
        (false, "this device type is renamed in Sentravue only".to_string())
    };
    sqlx::query("UPDATE channels SET name = ?, updated_at = ? WHERE id = ?")
        .bind(name)
        .bind(crate::db::now())
        .bind(id)
        .execute(&core.db)
        .await?;
    let channel = repo::get_channel(&core.db, id).await?;
    audit_ok(
        core,
        &s,
        "device.channel_rename",
        format!("channel:{id}"),
        json!({ "from": before.name, "to": channel.name, "on_device": on_device, "device_message": device_message }),
    )
    .await;
    Ok(RenameResult { channel, on_device, device_message })
}

pub async fn delete_channel(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let c = repo::delete_channel(&core.db, id).await?;
    core.recorder.stop(id).await;
    core.streams.stop_channel(id);
    audit_ok(core, &s, "device.channel_delete", format!("channel:{id}"), json!({ "name": c.name })).await;
    Ok(())
}

/// Registers channels `first..first+count` using the manufacturer's
/// documented RTSP address scheme. Existing channels are refreshed, not
/// duplicated.
pub async fn generate_channels(
    core: &Core,
    token: &str,
    device_id: i64,
    first: i64,
    count: i64,
) -> AppResult<SyncResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    // Bounds one request, not the device: call again for further ranges.
    if first < 1 || !(1..=4096).contains(&count) {
        return Err(AppError::invalid("channel range is out of bounds"));
    }
    let d = repo::get_device(&core.db, device_id).await?;
    let mut found = Vec::with_capacity(count as usize);
    for n in first..first + count {
        let (main, sub) = templates::stream_urls(&d.driver, &d.host, d.rtsp_port as u16, n).ok_or_else(|| {
            AppError::Unsupported(format!(
                "no address scheme is known for driver '{}'; add channels manually or probe the device with ONVIF",
                d.driver
            ))
        })?;
        found.push(ChannelInput {
            channel_number: n,
            name: format!("Channel {n:02}"),
            enabled: true,
            main_stream_url: main,
            sub_stream_url: sub,
            ..Default::default()
        });
    }
    let r = repo::sync_channels(&core.db, device_id, found).await?;
    audit_ok(
        core,
        &s,
        "device.channels_generated",
        format!("device:{device_id}"),
        json!({ "first": first, "count": count, "added": r.added }),
    )
    .await;
    Ok(r)
}

// ---- groups ----------------------------------------------------------------

pub async fn list_groups(core: &Core, token: &str) -> AppResult<Vec<DeviceGroup>> {
    let s = session(core, token)?;
    if !s.has(p::LIVE_VIEW) {
        permit(core, &s, p::DEVICES_VIEW).await?;
    }
    repo::list_groups(&core.db).await
}

pub async fn create_group(core: &Core, token: &str, input: GroupInput) -> AppResult<DeviceGroup> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let g = repo::create_group(&core.db, input).await?;
    audit_ok(core, &s, "device.group_create", format!("group:{}", g.id), json!({ "name": g.name, "kind": g.kind }))
        .await;
    Ok(g)
}

pub async fn update_group(core: &Core, token: &str, id: i64, input: GroupInput) -> AppResult<DeviceGroup> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let g = repo::update_group(&core.db, id, input).await?;
    audit_ok(core, &s, "device.group_update", format!("group:{id}"), json!({ "name": g.name })).await;
    Ok(g)
}

pub async fn delete_group(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    repo::delete_group(&core.db, id).await?;
    audit_ok(core, &s, "device.group_delete", format!("group:{id}"), json!({})).await;
    Ok(())
}

// ---- connection test and probing --------------------------------------------

#[derive(Debug, Deserialize)]
pub struct TestRequest {
    /// Test a stored device (uses its stored password unless one is given).
    #[serde(default)]
    pub device_id: Option<i64>,
    pub driver: String,
    pub host: String,
    #[serde(default = "d80")]
    pub http_port: i64,
    #[serde(default = "d554")]
    pub rtsp_port: i64,
    #[serde(default)]
    pub use_https: bool,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
}

fn d80() -> i64 {
    80
}
fn d554() -> i64 {
    554
}

#[derive(Debug, Default, Serialize)]
pub struct TestResult {
    pub http_reachable: bool,
    pub rtsp_reachable: bool,
    pub onvif: Option<DeviceInfo>,
    pub onvif_error: Option<String>,
    pub auth_failed: bool,
    pub channels_found: usize,
    pub ptz: bool,
    pub summary: String,
}

async fn request_credentials(core: &Core, req: &TestRequest) -> AppResult<DeviceCredentials> {
    let host = validate_host(&req.host)?;
    if !(1..=65535).contains(&req.http_port) || !(1..=65535).contains(&req.rtsp_port) {
        return Err(AppError::invalid("port must be between 1 and 65535"));
    }
    let password = match (&req.password, req.device_id) {
        (Some(pw), _) => pw.clone(),
        (None, Some(id)) => {
            // The stored password is only tested against the device's own
            // address; a different address needs the password typed in.
            let stored = repo::credentials(&core.db, id).await?;
            if !crate::devices::model::same_host(&stored.host, &host) {
                return Err(AppError::invalid(
                    "enter the device's password to test a different address; the stored password is only sent to the device's own address",
                ));
            }
            stored.password
        }
        (None, None) => String::new(),
    };
    Ok(DeviceCredentials {
        device_id: req.device_id.unwrap_or(0),
        driver: req.driver.clone(),
        host,
        http_port: req.http_port as u16,
        rtsp_port: req.rtsp_port as u16,
        use_https: req.use_https,
        username: req.username.trim().to_string(),
        password,
        rtsp_transport: "tcp".into(),
    })
}

/// Tests reachability and, for ONVIF-capable drivers, authentication and
/// capability discovery. Nothing is stored.
pub async fn test_connection(core: &Core, token: &str, mut req: TestRequest) -> AppResult<TestResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    if req.driver == "auto" {
        let host = crate::devices::model::validate_host(&req.host)?;
        let port = u16::try_from(req.http_port).map_err(|_| AppError::invalid("HTTP port must be 1 to 65535"))?;
        req.driver =
            crate::devices::drivers::detect_driver(&host, port, req.use_https).await.unwrap_or("rtsp").to_string();
    }
    let creds = request_credentials(core, &req).await?;
    let mut result = TestResult {
        http_reachable: probe_reachable(&creds.host, creds.http_port).await,
        rtsp_reachable: probe_reachable(&creds.host, creds.rtsp_port).await,
        ..Default::default()
    };
    // Dahua and Hikvision: test the recorder's own API, which is what Sentravue
    // uses (as SmartPSS uses its own protocol). ONVIF has separate accounts on
    // many of these recorders, or is switched off, so an ONVIF rejection said
    // "wrong password" for logins that work.
    if crate::devices::drivers::supports(&creds.driver) && result.http_reachable {
        match crate::devices::drivers::probe(&creds).await {
            Ok(report) => {
                let id = &report.identity;
                result.channels_found = report.channels.len();
                result.summary = format!(
                    "Connected: {} {} with {} channel(s){}.",
                    id.manufacturer,
                    id.model,
                    report.channels.len(),
                    report.clock_skew_secs.map(|s| format!(", clock {}", describe_skew(s))).unwrap_or_default()
                );
                result.onvif = Some(DeviceInfo {
                    manufacturer: id.manufacturer.clone(),
                    model: id.model.clone(),
                    firmware: id.firmware.clone(),
                    serial_number: id.serial_number.clone(),
                    hardware_id: String::new(),
                });
                return Ok(result);
            }
            Err(AppError::DeviceAuth) => {
                result.auth_failed = true;
                result.summary = "The device is reachable but rejected the user name or password.".into();
                return Ok(result);
            }
            // Login worked but the reply was unexpected: say what the device said.
            Err(e) => {
                result.summary = format!("The device accepted the login but its answer could not be read: {e}");
                return Ok(result);
            }
        }
    }
    if creds.driver != "rtsp" && result.http_reachable {
        match OnvifClient::connect(creds, ONVIF_TIMEOUT).await {
            Ok(client) => {
                result.ptz = client.services.ptz.is_some();
                match client.device_information().await {
                    Ok(info) => result.onvif = Some(info),
                    Err(AppError::DeviceAuth) => result.auth_failed = true,
                    Err(e) => result.onvif_error = Some(e.to_string()),
                }
                if !result.auth_failed {
                    match client.profiles().await {
                        Ok(profiles) => result.channels_found = crate::devices::onvif::group_profiles(&profiles).len(),
                        Err(AppError::DeviceAuth) => result.auth_failed = true,
                        Err(e) => result.onvif_error = Some(e.to_string()),
                    }
                }
            }
            Err(AppError::DeviceAuth) => result.auth_failed = true,
            Err(e) => result.onvif_error = Some(e.to_string()),
        }
    }
    result.summary = if result.auth_failed {
        "The device is reachable but rejected the user name or password.".into()
    } else if let Some(info) = &result.onvif {
        format!(
            "Connected: {} {} with {} channel(s){}.",
            info.manufacturer,
            info.model,
            result.channels_found,
            if result.ptz { ", PTZ service available" } else { "" }
        )
    } else if result.rtsp_reachable {
        match &result.onvif_error {
            Some(e) if req.driver != "rtsp" => format!("RTSP port is reachable. ONVIF is not available: {e}"),
            _ => "RTSP port is reachable. Stream access is verified when a channel is opened.".into(),
        }
    } else if result.http_reachable {
        "The device answers on its HTTP port, but the RTSP port is closed.".into()
    } else {
        "No response from the device. Check the address, ports and network route.".into()
    };
    Ok(result)
}

/// Reads identity, clock and channels from a device (vendor API, or
/// ONVIF) and stores them. See [`import_from_device`].
pub async fn probe_device(core: &Core, token: &str, device_id: i64) -> AppResult<SyncResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let d = repo::get_device(&core.db, device_id).await?;
    if !imports_channels(&d.driver) {
        return Err(AppError::Unsupported("generic RTSP devices cannot be probed; add their channels manually".into()));
    }
    let r = import_from_device(core, device_id, true).await?;
    audit_ok(
        core,
        &s,
        "device.probe",
        format!("device:{device_id}"),
        json!({ "added": r.added, "updated": r.updated }),
    )
    .await;
    Ok(r)
}

// ---- discovery -------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct DiscoveryResult {
    pub devices: Vec<DiscoveredEntry>,
}

#[derive(Debug, Serialize)]
pub struct DiscoveredEntry {
    #[serde(flatten)]
    pub device: Discovered,
    /// True when a device with this address is already in the inventory.
    pub registered: bool,
}

async fn mark_registered(core: &Core, found: Vec<Discovered>) -> AppResult<DiscoveryResult> {
    let hosts: std::collections::HashSet<String> =
        repo::list_devices(&core.db).await?.into_iter().map(|d| d.host).collect();
    Ok(DiscoveryResult {
        devices: found
            .into_iter()
            .map(|device| DiscoveredEntry { registered: hosts.contains(&device.address), device })
            .collect(),
    })
}

/// Searches the local network segment with ONVIF WS-Discovery, Hikvision
/// SADP and Dahua's device search at once, merged by address. These are
/// multicast and do not cross routers; use [`scan_network`] for other
/// subnets.
pub async fn discover(core: &Core, token: &str) -> AppResult<DiscoveryResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DISCOVERY_RUN).await?;
    use crate::devices::vendor_discovery as vd;
    let wait = Duration::from_secs(4);
    // Multicast searches stay inside this computer's own network segment. The
    // recorders are usually behind a router (here 192.0.2.0/24 from
    // 198.51.100.0/24), so also scan the networks the known devices are
    // already on, plus any an administrator has authorised: one connection
    // per port and one unauthenticated request per hit, never a login.
    let nets = search_networks(core).await?;
    let scan = async {
        let mut tasks = tokio::task::JoinSet::new();
        for net in nets.clone() {
            let allowed = nets.clone();
            tasks.spawn(async move {
                discovery::scan_range(net, &allowed, discovery::SCAN_PORTS, Duration::from_millis(700)).await
            });
        }
        let mut all = Vec::new();
        while let Some(r) = tasks.join_next().await {
            if let Ok(Ok(found)) = r {
                all.extend(found);
            }
        }
        Ok::<_, AppError>(vd::enrich(all).await)
    };
    let (onvif, sadp, dhip, scanned) =
        tokio::join!(discovery::ws_discover(None, wait), vd::sadp_discover(wait), vd::dhip_discover(wait), scan);
    // One method failing (for example a blocked port) does not hide the others.
    let mut errors = Vec::new();
    let mut lists = Vec::new();
    if let Ok(l) = scanned {
        lists.push(l);
    }
    for (method, r) in [("onvif", onvif), ("sadp", sadp), ("dahua", dhip)] {
        match r {
            Ok(l) => lists.push(l),
            Err(e) => errors.push(format!("{method}: {e}")),
        }
    }
    if lists.is_empty() {
        return Err(AppError::Device(format!("device search failed: {}", errors.join("; "))));
    }
    let found = vd::merge(lists);
    audit_ok(core, &s, "discovery.onvif", "", json!({ "found": found.len(), "errors": errors })).await;
    mark_registered(core, found).await
}

/// Networks Auto Search scans: the private /24 networks of devices already
/// added (the camera networks in use), plus administrator-authorised
/// networks of up to 1024 addresses. At most 8 networks.
async fn search_networks(core: &Core) -> AppResult<Vec<Cidr>> {
    let mut nets: Vec<Cidr> = Vec::new();
    for d in repo::list_devices(&core.db).await? {
        let Ok(ip) = d.host.parse::<std::net::Ipv4Addr>() else { continue };
        let o = ip.octets();
        if let Ok(net) = Cidr::parse(&format!("{}.{}.{}.0/24", o[0], o[1], o[2])) {
            if net.is_site_network() && !nets.contains(&net) {
                nets.push(net);
            }
        }
    }
    for net in super::admin::authorised_cidrs(core).await? {
        if net.size() <= 1024 && !nets.iter().any(|n| n.contains_cidr(&net)) {
            nets.push(net);
        }
    }
    nets.truncate(8);
    Ok(nets)
}

/// Scans an address range (SmartPSS "segment search"): a network of this
/// site of up to 1024 addresses, or a range inside an administrator-authorised
/// network. Never a login: one connection per port, one unauthenticated request.
pub async fn scan_network(core: &Core, token: &str, cidr: &str) -> AppResult<DiscoveryResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DISCOVERY_RUN).await?;
    let target = Cidr::parse(cidr)?;
    let mut authorised = super::admin::authorised_cidrs(core).await?;
    if target.size() <= 1024 && target.is_site_network() {
        authorised.push(target);
    }
    if let Err(e) = discovery::authorise_scan(&target, &authorised) {
        core.audit
            .record_best_effort(
                &s.actor(),
                "discovery.scan",
                &target.to_string(),
                crate::security::audit::Outcome::Denied,
                json!({}),
            )
            .await;
        return Err(e);
    }
    let found = discovery::scan_range(target, &authorised, discovery::SCAN_PORTS, Duration::from_millis(700)).await?;
    // Identify Dahua and Hikvision devices (no credentials are sent).
    let found = crate::devices::vendor_discovery::enrich(found).await;
    audit_ok(core, &s, "discovery.scan", target.to_string(), json!({ "found": found.len() })).await;
    mark_registered(core, found).await
}

// ---- import / export -------------------------------------------------------

/// Returns the inventory as JSON text. Passwords are never included.
pub async fn export_inventory(core: &Core, token: &str) -> AppResult<String> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let cfg: ConfigExport = repo::export_config(&core.db).await?;
    let text = serde_json::to_string_pretty(&cfg).map_err(|e| AppError::internal(e.to_string()))?;
    audit_ok(core, &s, "config.export", "inventory", json!({ "devices": cfg.devices.len() })).await;
    Ok(text)
}

#[derive(Debug, Clone, Deserialize)]
pub struct VendorImportRequest {
    /// Contents of a SmartPSS XML export or an iVMS-4200 CSV list.
    pub text: String,
    /// Password used for every device without an override. With
    /// `candidates`, it is tried first.
    #[serde(default)]
    pub password: Option<String>,
    /// Further passwords to try on every device, in order. With two or
    /// more passwords in all, each device is given the first one it
    /// accepts (at most [`MAX_PASSWORD_TRIES`] tries per device).
    #[serde(default)]
    pub candidates: Vec<CandidateLogin>,
    /// Per-address passwords, `host → password`. Used as given, not tried.
    #[serde(default)]
    pub passwords: std::collections::HashMap<String, String>,
    /// User name for entries whose file gives none (iVMS lists).
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub group_id: Option<i64>,
}

/// One user name and password to try on the imported devices.
#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct CandidateLogin {
    /// Replaces the user name from the file when set.
    #[serde(default)]
    pub username: Option<String>,
    pub password: String,
}

impl std::fmt::Debug for CandidateLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CandidateLogin").field("username", &self.username).field("password", &"…").finish()
    }
}

/// What the import did with one device's password, when it had passwords
/// to choose from. Never contains a password.
#[derive(Debug, Clone, Serialize)]
pub struct PasswordMatch {
    pub host: String,
    pub name: String,
    /// `matched`, `no_match` (added disabled, without a password),
    /// `unverified` (could not be checked; a password was stored) or
    /// `override` (password entered for this address).
    pub outcome: &'static str,
    /// 1-based number of the password stored, if any.
    pub candidate: Option<usize>,
    pub detail: String,
}

#[derive(Debug, Default, Serialize)]
pub struct VendorImportResult {
    pub created: Vec<Device>,
    /// One line per entry not added, with the reason.
    pub skipped: Vec<String>,
    /// Per-device result of password matching (empty with one password).
    pub matches: Vec<PasswordMatch>,
    /// Passwords given beyond [`MAX_PASSWORD_TRIES`], which were not tried.
    pub candidates_ignored: usize,
}

/// Most passwords tried on one device during an import. Dahua and
/// Hikvision lock an account after about five failed logins, so a device
/// that accepts none of the candidates must cost fewer than that.
pub const MAX_PASSWORD_TRIES: usize = 4;
const _: () = assert!(MAX_PASSWORD_TRIES < 5, "must stay below the recorders' lockout threshold");
/// Devices checked at the same time while matching passwords.
const MATCH_CONCURRENCY: usize = 8;
/// Wait for one login answer while matching.
const MATCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of trying the candidate passwords on one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginMatch {
    /// 0-based index of the accepted candidate.
    Matched(usize),
    /// Every candidate tried was rejected.
    NoMatch { tried: usize },
    /// The device could not be asked; `at` is the candidate being tried.
    Unverified { at: usize, reason: String },
}

/// Tries candidates `0..count` in order with `try_one`, stopping at the
/// first accepted one, after [`MAX_PASSWORD_TRIES`] rejections, or as soon
/// as the device cannot be asked (more attempts would only spend logins).
pub async fn match_login<F, Fut>(count: usize, mut try_one: F) -> LoginMatch
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = AppResult<bool>>,
{
    let count = count.min(MAX_PASSWORD_TRIES);
    for i in 0..count {
        match try_one(i).await {
            Ok(true) => return LoginMatch::Matched(i),
            Ok(false) => {}
            Err(e) => return LoginMatch::Unverified { at: i, reason: e.to_string() },
        }
    }
    LoginMatch::NoMatch { tried: count }
}

/// What to store for one device after matching: the candidate (0-based),
/// whether the device is enabled, and the report line. `None` is a device
/// that was not matched because its driver has no login check (ONVIF).
fn choose(m: Option<LoginMatch>) -> (Option<usize>, bool, &'static str, String) {
    match m {
        Some(LoginMatch::Matched(k)) => (Some(k), true, "matched", format!("password {} accepted", k + 1)),
        Some(LoginMatch::NoMatch { tried }) => (
            None,
            false,
            "no_match",
            format!("none of the {tried} passwords was accepted; added disabled: enter its password to enable it"),
        ),
        Some(LoginMatch::Unverified { at, reason }) => (
            Some(at),
            true,
            "unverified",
            format!("could not check the password ({reason}); password {} stored", at + 1),
        ),
        None => (Some(0), true, "unverified", "password not checked for this kind of device; password 1 stored".into()),
    }
}

/// The candidates to try, in order: the single `password` first, then the
/// list, without blanks or repeats.
fn candidate_list(single: Option<&str>, list: &[CandidateLogin]) -> Vec<CandidateLogin> {
    let first = single.filter(|p| !p.is_empty()).map(|p| CandidateLogin { username: None, password: p.to_string() });
    let mut out: Vec<CandidateLogin> = Vec::new();
    for c in first.into_iter().chain(list.iter().cloned()) {
        let c = CandidateLogin { username: c.username.filter(|u| !u.trim().is_empty()), password: c.password };
        if !c.password.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Adds the devices in a SmartPSS or iVMS-4200 export. Passwords come from
/// the request, never the file. Given several passwords, each device is
/// tried with them (all devices at once, at most [`MAX_PASSWORD_TRIES`]
/// tries each) and keeps the first it accepts; a device that accepts none
/// is added disabled, so it is not asked again until its password is
/// entered. Each new enabled device then reads its channels in the
/// background, as when it is added by hand.
pub async fn import_vendor_devices(
    core: &Core,
    token: &str,
    req: VendorImportRequest,
) -> AppResult<VendorImportResult> {
    use crate::devices::{drivers, vendor_import};
    use std::sync::Arc;
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let parsed = vendor_import::parse_any(&req.text)?;
    let mut result = VendorImportResult { skipped: parsed.skipped, ..Default::default() };

    let all = candidate_list(req.password.as_deref(), &req.candidates);
    result.candidates_ignored = all.len().saturating_sub(MAX_PASSWORD_TRIES);
    let candidates: Vec<CandidateLogin> = all.into_iter().take(MAX_PASSWORD_TRIES).collect();
    // With a single password there is nothing to choose: it is stored as
    // given, without spending a login on each device.
    let matching = candidates.len() >= 2;
    let fallback_user = req.username.clone().unwrap_or_default();
    let user_for = |file_user: &str, c: Option<&CandidateLogin>| -> String {
        c.and_then(|c| c.username.clone()).unwrap_or_else(|| {
            if file_user.is_empty() {
                fallback_user.clone()
            } else {
                file_user.to_string()
            }
        })
    };

    // Match passwords on all devices at once, bounded.
    let mut found: Vec<Option<LoginMatch>> = vec![None; parsed.devices.len()];
    if matching {
        let limiter = Arc::new(tokio::sync::Semaphore::new(MATCH_CONCURRENCY));
        let mut tasks = tokio::task::JoinSet::new();
        for (i, v) in parsed.devices.iter().enumerate() {
            // A password read from the file (SmartPSS) or entered for this
            // address is used as given, so no login is spent matching it.
            if req.passwords.contains_key(&v.host) || v.password.is_some() || !drivers::supports(v.driver) {
                continue;
            }
            let logins: Vec<(String, String)> =
                candidates.iter().map(|c| (user_for(&v.username, Some(c)), c.password.clone())).collect();
            let (limiter, driver, host) = (limiter.clone(), v.driver.to_string(), v.host.clone());
            tasks.spawn(async move {
                let _permit = limiter.acquire_owned().await;
                let m = match_login(logins.len(), |k| {
                    let creds = DeviceCredentials {
                        device_id: 0,
                        driver: driver.clone(),
                        host: host.clone(),
                        http_port: 80,
                        rtsp_port: 554,
                        use_https: false,
                        username: logins[k].0.clone(),
                        password: logins[k].1.clone(),
                        rtsp_transport: "tcp".into(),
                    };
                    async move { drivers::verify_login(&creds, MATCH_TIMEOUT).await }
                })
                .await;
                (i, m)
            });
        }
        while let Some(joined) = tasks.join_next().await {
            if let Ok((i, m)) = joined {
                found[i] = Some(m);
            }
        }
    }

    for (i, v) in parsed.devices.into_iter().enumerate() {
        let (username, password, enabled, report) = if let Some(p) = req.passwords.get(&v.host) {
            let report = matching.then(|| ("override", None, "password entered for this device".to_string()));
            (user_for(&v.username, None), Some(p.clone()), true, report)
        } else if let Some(p) = v.password.clone() {
            // Decoded from the SmartPSS export: stored as given, like an override.
            let report = matching.then(|| ("imported", None, "password read from the file".to_string()));
            (user_for(&v.username, None), Some(p), true, report)
        } else if !matching {
            let c = candidates.first();
            (user_for(&v.username, c), c.map(|c| c.password.clone()), true, None)
        } else {
            let (k, enabled, outcome, detail) = choose(found[i].take());
            let c = k.map(|k| &candidates[k]);
            let report = Some((outcome, k.map(|k| k + 1), detail));
            (user_for(&v.username, c.or(candidates.first())), c.map(|c| c.password.clone()), enabled, report)
        };
        let input = DeviceInput {
            name: v.name.clone(),
            kind: v.kind.into(),
            driver: v.driver.into(),
            host: v.host.clone(),
            http_port: 80,
            rtsp_port: 554,
            use_https: false,
            username,
            password,
            rtsp_transport: "tcp".into(),
            group_id: req.group_id,
            enabled,
            notes: String::new(),
            manufacturer: String::new(),
            model: String::new(),
        };
        match repo::create_device(&core.db, input).await {
            Ok(d) => {
                if !v.serial_number.is_empty() {
                    repo::set_device_identity(&core.db, d.id, "", "", "", &v.serial_number).await?;
                }
                if let Some((outcome, candidate, detail)) = report {
                    result.matches.push(PasswordMatch {
                        host: v.host.clone(),
                        name: v.name.clone(),
                        outcome,
                        candidate,
                        detail,
                    });
                }
                result.created.push(d);
            }
            Err(AppError::Conflict(_)) => result.skipped.push(format!("{}: already added", v.host)),
            Err(e) => result.skipped.push(format!("{}: {e}", v.host)),
        }
    }
    let count = |o: &str| result.matches.iter().filter(|m| m.outcome == o).count();
    let (matched, no_match, unverified) = (count("matched"), count("no_match"), count("unverified"));
    audit_ok(
        core,
        &s,
        "device.import_vendor_list",
        "",
        json!({
            "created": result.created.len(),
            "skipped": result.skipped.len(),
            "passwords_tried": candidates.len(),
            "matched": matched,
            "no_match": no_match,
            "unverified": unverified,
        }),
    )
    .await;
    // Channel import, one device after another (imports are serialised).
    // Devices added disabled (no password matched) are left alone.
    let ids: Vec<i64> =
        result.created.iter().filter(|d| d.enabled && imports_channels(&d.driver)).map(|d| d.id).collect();
    if !ids.is_empty() {
        let core = core.self_arc();
        tokio::spawn(async move {
            for id in ids {
                let _ = import_from_device(&core, id, true).await;
            }
        });
    }
    Ok(result)
}

pub async fn import_inventory(core: &Core, token: &str, text: &str) -> AppResult<ImportResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    if text.len() > 64 * 1024 * 1024 {
        return Err(AppError::invalid("inventory file is too large"));
    }
    let cfg: ConfigExport =
        serde_json::from_str(text).map_err(|e| AppError::invalid(format!("not a valid inventory file: {e}")))?;
    let r = repo::import_config(&core.db, cfg).await?;
    audit_ok(
        core,
        &s,
        "config.import",
        "inventory",
        json!({ "devices_created": r.devices_created, "devices_skipped": r.devices_skipped, "channels_created": r.channels_created, "errors": r.errors.len() }),
    )
    .await;
    Ok(r)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::testkit::*;
    use super::*;

    pub(crate) fn input(name: &str, host: &str, driver: &str) -> DeviceInput {
        DeviceInput {
            name: name.into(),
            kind: "nvr".into(),
            driver: driver.into(),
            host: host.into(),
            http_port: 80,
            rtsp_port: 554,
            use_https: false,
            username: "admin".into(),
            password: Some("device-secret-9".into()),
            rtsp_transport: "tcp".into(),
            group_id: None,
            enabled: true,
            notes: String::new(),
            manufacturer: String::new(),
            model: String::new(),
        }
    }

    const DAHUA_ROUTES: [(&str, u16, &str); 6] = [
        ("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=DHI-NVR5216-EI\r\n"),
        ("/cgi-bin/magicBox.cgi?action=getSoftwareVersion", 200, "version=4.001.0000000.3\r\n"),
        ("/cgi-bin/magicBox.cgi?action=getSerialNo", 200, "sn=9Z0000SIMA00003\r\n"),
        ("/cgi-bin/magicBox.cgi?action=getDeviceClass", 200, "type=NVR\r\n"),
        (
            "/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle",
            200,
            "table.ChannelTitle[0].Name=CB Computer Lab 1\r\ntable.ChannelTitle[1].Name=MB Director Office\r\n\
             table.ChannelTitle[2].Name=CB Auditorium\r\n",
        ),
        ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2000-01-01 00:00:00\r\n"),
    ];

    /// The 0.1 defect: adding a recorder created no channels, so Live View
    /// kept saying "No cameras yet". Adding one now reads them by itself.
    #[tokio::test]
    async fn adding_a_dahua_recorder_imports_its_channels_without_another_step() {
        let f = fixture().await;
        let t = &f.admin.token;
        let port = crate::devices::drivers::http::testserver::start(DAHUA_ROUTES.to_vec(), Some("Login to BA01")).await;
        let mut nvr = input("NVR .125", "127.0.0.1", "dahua");
        nvr.http_port = port as i64;
        let d = create_device(&f.core, t, nvr).await.unwrap();

        let mut chans = Vec::new();
        for _ in 0..100 {
            chans = list_channels(&f.core, t, Some(d.id)).await.unwrap();
            if !chans.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let names: Vec<&str> = chans.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["CB Computer Lab 1", "MB Director Office", "CB Auditorium"]);
        assert_eq!(chans[1].main_stream_url, "rtsp://127.0.0.1:554/cam/realmonitor?channel=2&subtype=0");

        // Identity and clock follow once the import has finished.
        let mut dev = repo::get_device(&f.core.db, d.id).await.unwrap();
        for _ in 0..100 {
            if dev.status == "online" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            dev = repo::get_device(&f.core.db, d.id).await.unwrap();
        }
        assert_eq!((dev.model.as_str(), dev.serial_number.as_str()), ("DHI-NVR5216-EI", "9Z0000SIMA00003"));
        assert_eq!(dev.status, "online");
        assert!(dev.clock_skew_secs.unwrap() < -3600, "a clock set to 2000 is far behind");
        let events = f.core.events.list(&Default::default(), None).await.unwrap();
        assert!(events.iter().any(|e| e.kind == crate::events::kind::CLOCK_SKEW));

        // Probing again refreshes without duplicating.
        let r = probe_device(&f.core, t, d.id).await.unwrap();
        assert_eq!((r.added, r.updated), (0, 3));
    }

    /// Waits for the import that adding a device starts, so later steps do
    /// not race it.
    async fn imported(f: &Fixture, device_id: i64) -> Vec<crate::devices::model::Channel> {
        for _ in 0..200 {
            if !repo::list_channels(&f.core.db, Some(device_id)).await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // The import holds this lock from reading to storing the marks.
        drop(f.core.import_lock.lock().await);
        repo::list_channels(&f.core.db, Some(device_id)).await.unwrap()
    }

    fn with_camera_state(state: &'static str) -> Vec<(&'static str, u16, &'static str)> {
        let mut routes = DAHUA_ROUTES.to_vec();
        routes.push((crate::devices::drivers::dahua::CAMERA_STATE_PATH, 200, state));
        routes
    }

    /// NVR .52 on 17 Nov 2026: titles for channels 13-16 but no camera
    /// behind them; Sentravue listed and dialled them, SmartPSS did not.
    #[tokio::test]
    async fn empty_recorder_slots_are_imported_marked_and_not_dialled() {
        let f = fixture().await;
        let t = &f.admin.token;
        let port = crate::devices::drivers::http::testserver::start(
            with_camera_state(
                "states[0].channel=0\r\nstates[0].connectionState=Connected\r\n\
                 states[1].channel=1\r\nstates[1].connectionState=Unconnect\r\n\
                 states[2].channel=2\r\nstates[2].connectionState=Empty\r\n",
            ),
            Some("Login to BA01"),
        )
        .await;
        let mut nvr = input("NVR .52", "127.0.0.1", "dahua");
        nvr.http_port = port as i64;
        let d = create_device(&f.core, t, nvr).await.unwrap();
        imported(&f, d.id).await;
        import_from_device(&f.core, d.id, false).await.unwrap();
        let chans = repo::list_channels(&f.core.db, Some(d.id)).await.unwrap();

        // Kept, named, enabled; only the empty slot is marked. An offline
        // camera ("Unconnect") is not an empty slot.
        assert_eq!(chans.len(), 3);
        assert_eq!(chans.iter().map(|c| c.no_camera).collect::<Vec<_>>(), [false, false, true]);
        assert!(chans.iter().all(|c| c.enabled));
        assert_eq!(chans[2].name, "CB Auditorium");

        // Live View does not dial it, and says why.
        let err = crate::api::live::open_stream(&f.core, t, chans[2].id, crate::stream::types::StreamProfile::Sub)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no camera"), "{err}");
        assert!(crate::api::live::open_stream(&f.core, t, chans[0].id, crate::stream::types::StreamProfile::Sub)
            .await
            .is_ok());
        let tree = crate::api::live::camera_tree(&f.core, t).await.unwrap();
        let slot = tree.channels.iter().find(|c| c.id == chans[2].id).unwrap();
        assert_eq!((slot.status.as_str(), slot.no_camera), ("no_camera", true));

        // Logged once, by name, even though the recorder was read twice.
        let events = f.core.events.list(&Default::default(), None).await.unwrap();
        let marks: Vec<_> = events.iter().filter(|e| e.message.contains("no camera on channel")).collect();
        assert_eq!(marks.len(), 1, "{marks:?}");
        assert!(marks[0].message.contains("3 (CB Auditorium)"), "{}", marks[0].message);
    }

    /// Channels imported before this existed (or before the camera left)
    /// are marked by the health pass, and unmarked when a camera is back.
    #[tokio::test]
    async fn health_pass_marks_existing_empty_slots_and_clears_the_mark() {
        let f = fixture().await;
        let t = &f.admin.token;
        // A recorder (or firmware) without getCameraState: nothing marked.
        let port = crate::devices::drivers::http::testserver::start(DAHUA_ROUTES.to_vec(), Some("Login to BA01")).await;
        let mut nvr = input("NVR .52", "127.0.0.1", "dahua");
        nvr.http_port = port as i64;
        let d = create_device(&f.core, t, nvr).await.unwrap();
        assert!(imported(&f, d.id).await.iter().all(|c| !c.no_camera));
        let device = repo::get_device(&f.core.db, d.id).await.unwrap();
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        assert!(repo::list_channels(&f.core.db, Some(d.id)).await.unwrap().iter().all(|c| !c.no_camera));
        // Not offered: not asked again until the settings change (simulated
        // below by forgetting, which the settings change does).
        assert!(f.core.camera_state_skipped.lock().unwrap().contains(&d.id));
        let forget = || f.core.camera_state_skipped.lock().unwrap().remove(&d.id);
        forget();

        let move_to = |port: u16| {
            let db = f.core.db.clone();
            async move {
                sqlx::query("UPDATE devices SET http_port = ? WHERE id = ?")
                    .bind(port as i64)
                    .bind(d.id)
                    .execute(&db)
                    .await
                    .unwrap();
            }
        };
        // Channel 2's camera moves to another recorder.
        let port = crate::devices::drivers::http::testserver::start(
            with_camera_state(
                "states[0].channel=0\r\nstates[0].connectionState=Connected\r\n\
                 states[1].channel=1\r\nstates[1].connectionState=Empty\r\n",
            ),
            Some("Login to BA01"),
        )
        .await;
        move_to(port).await;
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        let chans = repo::list_channels(&f.core.db, Some(d.id)).await.unwrap();
        assert_eq!(
            chans.iter().map(|c| c.no_camera).collect::<Vec<_>>(),
            [false, true, false],
            "ch 3 not listed: not marked"
        );
        let marks = || async {
            repo::list_channels(&f.core.db, Some(d.id)).await.unwrap().iter().map(|c| c.no_camera).collect::<Vec<_>>()
        };
        let empty_ch2 = "states[0].channel=1\r\nstates[0].connectionState=Empty\r\n";
        let core = &f.core;
        let events_with = |text: &'static str| async move {
            let events = core.events.list(&Default::default(), None).await.unwrap();
            events.iter().filter(|e| e.message.contains(text)).count()
        };

        // A camera is connected again: the mark clears by itself.
        let port = crate::devices::drivers::http::testserver::start(
            with_camera_state("states[0].channel=1\r\nstates[0].connectionState=Connected\r\n"),
            Some("Login to BA01"),
        )
        .await;
        move_to(port).await;
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        assert_eq!(marks().await, [false, false, false]);
        assert_eq!(events_with("a camera again on channel(s) 2 (MB Director Office)").await, 1);

        // The recorder stops offering the call (firmware update): without its
        // word the mark does not stay for ever.
        let port =
            crate::devices::drivers::http::testserver::start(with_camera_state(empty_ch2), Some("Login to BA01")).await;
        move_to(port).await;
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        assert_eq!(marks().await, [false, true, false]);
        // NVR .52's own answer (firmware 3.210, 17 Nov 2026).
        let port = crate::devices::drivers::http::testserver::start(
            with_camera_state("Error\r\nErrorID=2, Detail=Invalid Request!\r\n"),
            Some("Login to BA01"),
        )
        .await;
        move_to(port).await;
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        assert_eq!(marks().await, [false, false, false]);
        assert_eq!(events_with("no longer says which channels are empty").await, 1);
        assert!(f.core.camera_state_skipped.lock().unwrap().contains(&d.id), "not asked again");
        forget();

        // Refused (e.g. an account without that right): marks cleared, and
        // neither the health pass nor a "Re-read channels" asks again.
        let port =
            crate::devices::drivers::http::testserver::start(with_camera_state(empty_ch2), Some("Login to BA01")).await;
        move_to(port).await;
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        assert_eq!(marks().await, [false, true, false]);
        let (port, _, log) = crate::devices::drivers::http::testserver::start_recorded(
            with_camera_state("Error\r\nErrorID=0, Detail=Invalid Authority!\r\n"),
            Some("Login to BA01"),
        )
        .await;
        move_to(port).await;
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        assert_eq!(marks().await, [false, false, false]);
        assert!(f.core.camera_state_skipped.lock().unwrap().contains(&d.id));
        let asked = || log.lock().unwrap().iter().filter(|r| r.contains("getCameraState")).count();
        let after_refusal = asked();
        crate::supervisor::refresh_camera_presence(&f.core, &device).await.unwrap();
        probe_device(&f.core, t, d.id).await.unwrap();
        assert_eq!(asked(), after_refusal, "a refused recorder is not asked again");

        // New settings: the refusal is forgotten, to be tried once more.
        let mut changed = input("NVR .52 (MBA)", "127.0.0.1", "dahua");
        changed.http_port = port as i64;
        update_device(&f.core, t, d.id, changed).await.unwrap();
        assert!(!f.core.camera_state_skipped.lock().unwrap().contains(&d.id));
    }

    const CAPS1: &str = "/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel=1";
    const CAPS2: &str = "/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel=2";
    const CAPS3: &str = "/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel=3";
    /// A PTZ head: pan/tilt and a movement range.
    const PTZ_YES: &str =
        "caps.Pan=true\r\ncaps.Tilt=true\r\ncaps.Zoom=true\r\ncaps.PtzMotionRange.HorizontalAngle[1]=360\r\n";
    /// A fixed camera behind an NVR: pan/tilt claimed, no movement range.
    const PTZ_NO: &str = "caps.Pan=true\r\ncaps.Tilt=true\r\ncaps.Zoom=true\r\n";

    /// A disabled Dahua device (so adding it starts no background import)
    /// on a recording test server with the given extra routes.
    async fn ptz_device(
        f: &Fixture,
        extra: Vec<(&'static str, u16, &'static str)>,
    ) -> (i64, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let mut routes = DAHUA_ROUTES.to_vec();
        routes.extend(extra);
        let (port, _, log) =
            crate::devices::drivers::http::testserver::start_recorded(routes, Some("Login to BA01")).await;
        let mut nvr = input("NVR PTZ", "127.0.0.1", "dahua");
        nvr.http_port = port as i64;
        nvr.enabled = false;
        let d = create_device(&f.core, &f.admin.token, nvr).await.unwrap();
        (d.id, log)
    }

    async fn ptz_marks(f: &Fixture, id: i64) -> Vec<bool> {
        repo::list_channels(&f.core.db, Some(id)).await.unwrap().iter().map(|c| c.ptz_capable).collect()
    }

    fn asked_ptz(log: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
        log.lock().unwrap().iter().filter(|r| r.contains("ptz.cgi")).cloned().collect()
    }

    #[tokio::test]
    async fn explicit_read_marks_ptz_channels() {
        let f = fixture().await;
        let (id, _) = ptz_device(&f, vec![(CAPS1, 200, PTZ_YES), (CAPS2, 200, PTZ_NO), (CAPS3, 200, PTZ_NO)]).await;
        import_from_device(&f.core, id, true).await.unwrap();
        assert_eq!(ptz_marks(&f, id).await, [true, false, false]);
        let checked: Option<String> = sqlx::query_scalar("SELECT ptz_checked_at FROM devices WHERE id = ?")
            .bind(id)
            .fetch_one(&f.core.db)
            .await
            .unwrap();
        assert!(checked.is_some());
    }

    #[tokio::test]
    async fn automatic_import_does_not_check_ptz() {
        let f = fixture().await;
        let (id, log) = ptz_device(&f, vec![(CAPS1, 200, PTZ_YES)]).await;
        import_from_device(&f.core, id, false).await.unwrap();
        assert!(asked_ptz(&log).is_empty(), "{:?}", asked_ptz(&log));
        assert_eq!(ptz_marks(&f, id).await, [false, false, false]);
    }

    #[tokio::test]
    async fn dvr_channels_are_not_marked() {
        let f = fixture().await;
        let (id, log) = ptz_device(
            &f,
            vec![("/cgi-bin/magicBox.cgi?action=getDeviceClass", 200, "type=DVR\r\n"), (CAPS1, 200, PTZ_YES)],
        )
        .await;
        import_from_device(&f.core, id, true).await.unwrap();
        assert_eq!(repo::get_device(&f.core.db, id).await.unwrap().kind, "dvr");
        assert!(asked_ptz(&log).is_empty());
        assert_eq!(ptz_marks(&f, id).await, [false, false, false]);
    }

    #[tokio::test]
    async fn channels_without_camera_are_not_checked() {
        let f = fixture().await;
        let (id, log) = ptz_device(
            &f,
            vec![
                (
                    crate::devices::drivers::dahua::CAMERA_STATE_PATH,
                    200,
                    "states[0].channel=0\r\nstates[0].connectionState=Connected\r\n\
                     states[1].channel=1\r\nstates[1].connectionState=Connected\r\n\
                     states[2].channel=2\r\nstates[2].connectionState=Empty\r\n",
                ),
                (CAPS1, 200, PTZ_YES),
                (CAPS2, 200, PTZ_NO),
                (CAPS3, 200, PTZ_YES),
            ],
        )
        .await;
        import_from_device(&f.core, id, true).await.unwrap();
        let mut asked = asked_ptz(&log);
        // Each request is sent twice: unsigned, then signed after the login challenge.
        asked.dedup();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked.iter().all(|r| !r.contains("channel=3")));
        assert_eq!(ptz_marks(&f, id).await, [true, false, false]);
    }

    #[tokio::test]
    async fn refused_login_stops_the_ptz_check() {
        let f = fixture().await;
        let (id, log) = ptz_device(
            &f,
            vec![
                (CAPS1, 200, PTZ_YES),
                (CAPS2, 200, "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n"),
                (CAPS3, 200, PTZ_YES),
            ],
        )
        .await;
        import_from_device(&f.core, id, true).await.unwrap();
        assert_eq!(ptz_marks(&f, id).await, [true, false, false]);
        assert!(asked_ptz(&log).iter().all(|r| !r.contains("channel=3")), "{:?}", asked_ptz(&log));
        assert_eq!(ptz_checked_at(&f, id).await, None);
    }

    #[tokio::test]
    async fn refusal_seen_by_a_manual_read_stops_the_background_ptz_check() {
        let f = fixture().await;
        let (id, log) = ptz_device(
            &f,
            vec![(CAPS1, 200, "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n"), (CAPS2, 200, PTZ_YES)],
        )
        .await;
        import_from_device(&f.core, id, true).await.unwrap();
        let asked = asked_ptz(&log).len();
        assert!(asked >= 1);
        // The health supervisor now checks it (same settings): no PTZ request.
        sqlx::query("UPDATE devices SET enabled = 1 WHERE id = ?").bind(id).execute(&f.core.db).await.unwrap();
        crate::supervisor::pass(&f.core, &mut Default::default()).await.unwrap();
        assert_eq!(repo::get_device(&f.core.db, id).await.unwrap().status, "online");
        assert_eq!(asked_ptz(&log).len(), asked, "{:?}", asked_ptz(&log));
    }

    #[tokio::test]
    async fn an_http_error_answer_counts_as_not_ptz_and_the_check_goes_on() {
        let f = fixture().await;
        let (id, log) = ptz_device(&f, vec![(CAPS1, 200, PTZ_YES), (CAPS2, 500, "boom"), (CAPS3, 200, PTZ_YES)]).await;
        import_from_device(&f.core, id, true).await.unwrap();
        assert_eq!(ptz_marks(&f, id).await, [true, false, true]);
        assert!(asked_ptz(&log).iter().any(|r| r.contains("channel=3")));
        assert!(ptz_checked_at(&f, id).await.is_some());
    }

    /// Serves channel 1's caps and drops the connection on anything else,
    /// as a recorder that stops answering mid-check does.
    async fn caps_then_silence() -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    if req.contains("channel=1") {
                        let body = PTZ_YES;
                        let resp = format!(
                            "HTTP/1.1 200 X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                    // else: dropped without a reply
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn an_unreachable_device_stops_the_ptz_check_and_keeps_earlier_marks() {
        let f = fixture().await;
        let (id, _) = ptz_device(&f, vec![]).await;
        import_from_device(&f.core, id, false).await.unwrap();
        // The recorder now stops answering after channel 1.
        let port = caps_then_silence().await;
        sqlx::query("UPDATE devices SET http_port = ? WHERE id = ?")
            .bind(port as i64)
            .bind(id)
            .execute(&f.core.db)
            .await
            .unwrap();
        let creds = repo::credentials(&f.core.db, id).await.unwrap();
        detect_ptz(&f.core, id, &creds).await.unwrap();
        assert_eq!(ptz_marks(&f, id).await, [true, false, false]);
        assert_eq!(ptz_checked_at(&f, id).await, None);
    }

    async fn ptz_checked_at(f: &Fixture, id: i64) -> Option<String> {
        sqlx::query_scalar("SELECT ptz_checked_at FROM devices WHERE id = ?")
            .bind(id)
            .fetch_one(&f.core.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn failed_import_says_why_in_the_device_status() {
        let f = fixture().await;
        let t = &f.admin.token;
        // An HTTP server that is not a Dahua device (every path is 404).
        let port = crate::devices::drivers::http::testserver::start(vec![], None).await;
        let mut dev = input("Wrong box", "127.0.0.1", "dahua");
        dev.http_port = port as i64;
        // Disabled, so the import and health check that adding a device
        // starts in the background cannot overwrite the status under test.
        dev.enabled = false;
        let d = create_device(&f.core, t, dev).await.unwrap();
        assert!(import_from_device(&f.core, d.id, false).await.is_err());
        let d = repo::get_device(&f.core.db, d.id).await.unwrap();
        assert_eq!(d.status, "error");
        assert!(d.status_detail.starts_with("channels not read:"), "{}", d.status_detail);
    }

    #[tokio::test]
    async fn unreachable_device_import_shows_offline_not_error() {
        let f = fixture().await;
        let t = &f.admin.token;
        // A port with nothing listening: the connection is refused.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut dev = input("Switched off", "127.0.0.1", "dahua");
        dev.http_port = port as i64;
        dev.enabled = false;
        let d = create_device(&f.core, t, dev).await.unwrap();
        assert!(import_from_device(&f.core, d.id, false).await.is_err());
        let d = repo::get_device(&f.core.db, d.id).await.unwrap();
        assert_eq!(d.status, "offline", "{}", d.status_detail);
        assert!(d.status_detail.starts_with("channels not read:"), "{}", d.status_detail);
    }

    #[tokio::test]
    async fn smartpss_and_ivms_exports_are_imported_with_entered_passwords() {
        let f = fixture().await;
        let t = &f.admin.token;
        let xml = r#"<DeviceManager version="2.0">
            <Device name="NVR A" domain="192.0.2.61" port="37777" username="admin" password="ENC1" protocol="1" connect="0"/>
            <Device name="NVR B" domain="192.0.2.62" port="37777" username="viewer" password="ENC2" protocol="1" connect="0"/>
            <Device name="PC-NVR" domain="127.0.0.1" port="37777" username="admin" password="ENC3" protocol="1" connect="0"/>
        </DeviceManager>"#;
        let mut passwords = std::collections::HashMap::new();
        passwords.insert("192.0.2.62".to_string(), "override-pass-2".to_string());
        let req = VendorImportRequest {
            text: xml.into(),
            password: Some("shared-pass-1".into()),
            candidates: vec![],
            passwords,
            username: None,
            group_id: None,
        };
        let r = import_vendor_devices(&f.core, t, req.clone()).await.unwrap();
        assert_eq!(r.created.len(), 2);
        assert_eq!(r.skipped.len(), 1, "the PC-NVR");
        let a = repo::credentials(&f.core.db, r.created[0].id).await.unwrap();
        let b = repo::credentials(&f.core.db, r.created[1].id).await.unwrap();
        assert_eq!((a.driver.as_str(), a.username.as_str(), a.password.as_str()), ("dahua", "admin", "shared-pass-1"));
        assert_eq!((b.username.as_str(), b.password.as_str()), ("viewer", "override-pass-2"));

        // Importing the same list again adds nothing.
        let again = import_vendor_devices(&f.core, t, req).await.unwrap();
        assert!(again.created.is_empty());
        assert_eq!(again.skipped.iter().filter(|s| s.ends_with("already added")).count(), 2);

        // iVMS list: no user name in the file, so the request's is used;
        // the serial number is kept.
        let csv = "Device Type,Name,IP Address,Port No.,Serial No.,User Name (Fill in if Needed),Password (Fill in if Needed),TLS\n\
                   Encoding Device,DVR 227,192.0.2.227,8000,DS-7A08HQHI-K1SERIAL,,,0\n";
        let r = import_vendor_devices(
            &f.core,
            t,
            VendorImportRequest {
                text: csv.into(),
                password: Some("hik-pass-1".into()),
                candidates: vec![],
                passwords: Default::default(),
                username: Some("viewer".into()),
                group_id: None,
            },
        )
        .await
        .unwrap();
        let d = repo::get_device(&f.core.db, r.created[0].id).await.unwrap();
        assert_eq!(
            (d.driver.as_str(), d.username.as_str(), d.serial_number.as_str()),
            ("hikvision", "viewer", "DS-7A08HQHI-K1SERIAL")
        );

        // The audit record carries counts only.
        let audit = f.core.audit.list(Some("device.import_vendor_list"), None, None, None, 10, 0).await.unwrap();
        let text = serde_json::to_string(&audit).unwrap();
        assert!(!text.contains("shared-pass-1") && !text.contains("override-pass-2") && !text.contains("ENC1"));
    }

    #[tokio::test]
    async fn password_matching_stops_at_the_first_accepted_and_never_exceeds_the_cap() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // Password 3 is the right one: three tries, then stop.
        let calls = AtomicUsize::new(0);
        let m = match_login(4, |k| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move { Ok(k == 2) }
        })
        .await;
        assert_eq!((m, calls.load(Ordering::SeqCst)), (LoginMatch::Matched(2), 3));

        // Six passwords given, none right: only MAX_PASSWORD_TRIES logins
        // reach the device, below the recorders' lockout of about five.
        let calls = AtomicUsize::new(0);
        let m = match_login(6, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        })
        .await;
        assert_eq!(m, LoginMatch::NoMatch { tried: MAX_PASSWORD_TRIES });
        assert_eq!(calls.load(Ordering::SeqCst), MAX_PASSWORD_TRIES);

        // Unreachable on the second try: stop, no more logins spent.
        let calls = AtomicUsize::new(0);
        let m = match_login(4, |k| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if k == 0 {
                    Ok(false)
                } else {
                    Err(AppError::Timeout("device did not respond in time".into()))
                }
            }
        })
        .await;
        assert!(matches!(m, LoginMatch::Unverified { at: 1, .. }), "{m:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn match_results_decide_what_is_stored() {
        assert_eq!(choose(Some(LoginMatch::Matched(1))).0, Some(1));
        let (k, enabled, outcome, _) = choose(Some(LoginMatch::NoMatch { tried: 4 }));
        assert_eq!((k, enabled, outcome), (None, false, "no_match"), "no password and disabled: no further logins");
        let (k, enabled, outcome, _) = choose(Some(LoginMatch::Unverified { at: 2, reason: "x".into() }));
        assert_eq!((k, enabled, outcome), (Some(2), true, "unverified"));
        assert_eq!(choose(None).0, Some(0));
    }

    #[test]
    fn candidates_are_ordered_without_blanks_or_repeats() {
        let c = |u: Option<&str>, p: &str| CandidateLogin { username: u.map(String::from), password: p.into() };
        let list = vec![c(None, "pw-a"), c(Some(" "), "pw-b"), c(None, ""), c(Some("viewer"), "pw-b"), c(None, "pw-b")];
        let out = candidate_list(Some("pw-a"), &list);
        assert_eq!(out, vec![c(None, "pw-a"), c(None, "pw-b"), c(Some("viewer"), "pw-b")]);
        assert!(!format!("{:?}", out[0]).contains("pw-a"), "Debug never shows a password");
    }

    #[tokio::test]
    async fn login_check_against_recorders_spends_at_most_the_cap() {
        use crate::devices::drivers::{self, http::testserver};
        let creds = |port: u16, pw: &str| DeviceCredentials {
            device_id: 0,
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "admin".into(),
            password: pw.into(),
            rtsp_transport: "tcp".into(),
        };
        // A recorder that accepts the login.
        let ok = testserver::start(
            vec![("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=DH-XVR5108HS\r\n")],
            Some("Login to 9Z0000SIMA00002"),
        )
        .await;
        assert!(drivers::verify_login(&creds(ok, "pw"), MATCH_TIMEOUT).await.unwrap());

        // A recorder that rejects every password: four candidates, and
        // the device sees four login attempts (each a challenge plus one
        // answer), never a fifth.
        let (bad, hits) = testserver::start_counted(vec![], Some("reject")).await;
        let m = match_login(6, |k| {
            let c = creds(bad, &format!("pw-{k}"));
            async move { drivers::verify_login(&c, MATCH_TIMEOUT).await }
        })
        .await;
        assert_eq!(m, LoginMatch::NoMatch { tried: MAX_PASSWORD_TRIES });
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2 * MAX_PASSWORD_TRIES);

        // Nothing listening: one try, reported as not checked.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let m = match_login(4, |k| {
            let c = creds(port, &format!("pw-{k}"));
            async move { drivers::verify_login(&c, MATCH_TIMEOUT).await }
        })
        .await;
        assert!(matches!(m, LoginMatch::Unverified { at: 0, .. }), "{m:?}");
    }

    #[tokio::test]
    async fn old_dahua_firmware_with_basic_login_works() {
        use crate::devices::drivers::{self, http::testserver};
        // As .63 (HCVR, 17 Nov 2026): only "Basic realm=Device_CGI" is offered.
        let port = testserver::start(
            vec![
                ("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=HCVR\r\n"),
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 14:20:00\r\n"),
            ],
            Some("basic:Device_CGI"),
        )
        .await;
        let creds = |pw: &str| DeviceCredentials {
            device_id: 0,
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "admin".into(),
            password: pw.into(),
            rtsp_transport: "tcp".into(),
        };
        assert!(
            drivers::verify_login(&creds("pw"), MATCH_TIMEOUT).await.unwrap(),
            "right password accepted over Basic"
        );
        assert!(!drivers::verify_login(&creds("wrong"), MATCH_TIMEOUT).await.unwrap(), "wrong password is a rejection");
        assert!(drivers::check(&creds("pw")).await.unwrap().is_some(), "health check reads the clock");
        // Detected as Dahua even though the realm is not "Login to ...".
        assert_eq!(drivers::detect_driver("127.0.0.1", port, false).await, Some("dahua"));
    }

    #[tokio::test]
    async fn device_type_is_found_without_logging_in() {
        use crate::devices::drivers::{self, http::testserver};
        // Dahua: the CGI challenges with "Login to <serial>".
        let (dahua, dahua_hits) = testserver::start_counted(vec![], Some("Login to 9Z0000SIMA00002")).await;
        assert_eq!(drivers::detect_driver("127.0.0.1", dahua, false).await, Some("dahua"));
        assert_eq!(dahua_hits.load(std::sync::atomic::Ordering::SeqCst), 1, "one request, no login");

        // Hikvision: no Dahua CGI, but /ISAPI/ asks for a login.
        let hik = testserver::start(vec![], None).await;
        let hik_auth = testserver::start(vec![("/ISAPI/System/deviceInfo", 401, "")], None).await;
        assert_eq!(drivers::detect_driver("127.0.0.1", hik_auth, false).await, Some("hikvision"));
        // Nothing recognised: a plain RTSP source.
        assert_eq!(drivers::detect_driver("127.0.0.1", hik, false).await, Some("rtsp"));

        // Nothing listening at all.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        assert_eq!(drivers::detect_driver("127.0.0.1", port, false).await, None);

        // Adding with driver "auto" stores the detected one.
        let f = fixture().await;
        let mut dev = input("New recorder", "127.0.0.1", "auto");
        dev.http_port = dahua as i64;
        let d = create_device(&f.core, &f.admin.token, dev).await.unwrap();
        assert_eq!(d.driver, "dahua");
    }

    #[test]
    fn hikvision_type_comes_from_the_model_name() {
        use crate::devices::drivers::hikvision_kind_from_model as k;
        assert_eq!(k("DS-7A08HQHI-K1"), Some("dvr"), "Turbo HD DVRs");
        assert_eq!(k("DS-7608NI-K2"), Some("nvr"));
        assert_eq!(k("DS-7732NXI-K4"), Some("nvr"));
        assert_eq!(k("DS-2CD2143G2-I"), Some("ip_camera"));
        assert_eq!(k(""), None);
    }

    #[tokio::test]
    async fn saving_a_new_password_shows_online_within_seconds() {
        use crate::devices::drivers::http::testserver;
        let f = fixture().await;
        let t = &f.admin.token;
        let port = testserver::start(
            vec![
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 12:00:00\r\n"),
                // Coming online starts the channel import; answer it as .70 does.
                ("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=DH-XVR5108HS\r\n"),
                ("/cgi-bin/magicBox.cgi?action=getDeviceClass", 200, "class=HCVR\r\n"),
                (
                    "/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle",
                    200,
                    "table.ChannelTitle[0].Name=CB IV Hall\r\n",
                ),
            ],
            Some("Login to X"),
        )
        .await;
        let mut dev = input("XVR .70", "127.0.0.1", "dahua");
        dev.http_port = port as i64;
        let d = repo::create_device(&f.core.db, dev.clone()).await.unwrap();
        // As after a rejected login: paused, waiting for new settings.
        repo::set_device_status(&f.core.db, d.id, "auth_failed", "user name or password rejected").await.unwrap();

        dev.password = Some("the-right-one".into());
        update_device(&f.core, t, d.id, dev).await.unwrap();
        let started = std::time::Instant::now();
        let mut status = String::new();
        while started.elapsed() < Duration::from_secs(5) {
            status = repo::get_device(&f.core.db, d.id).await.unwrap().status;
            if status == "online" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(status, "online", "checked right after saving, not at the next pass");
    }

    #[tokio::test]
    async fn cameras_can_be_placed_independently_of_their_recorder() {
        let f = fixture().await;
        let t = &f.admin.token;
        let group =
            |name: &str| GroupInput { name: name.into(), parent_id: None, kind: "building".into(), sort_order: 0 };
        let block_a = create_group(&f.core, t, group("Block A")).await.unwrap();
        let hostel = create_group(&f.core, t, group("Hostel")).await.unwrap();
        // The recorder sits in Block A; two of its cameras are in the hostel.
        let mut nvr = input("NVR A", "192.0.2.70", "rtsp");
        nvr.group_id = Some(block_a.id);
        let d = create_device(&f.core, t, nvr).await.unwrap();
        let mut ids = Vec::new();
        for n in 1..=3 {
            let c = create_channel(
                &f.core,
                t,
                d.id,
                ChannelInput {
                    channel_number: n,
                    name: format!("Cam {n}"),
                    enabled: true,
                    main_stream_url: format!("rtsp://192.0.2.70:554/ch{n}"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(c.group_id, None, "a new camera is not placed");
            ids.push(c.id);
        }
        assert_eq!(move_channels(&f.core, t, ids[..2].to_vec(), Some(hostel.id)).await.unwrap(), 2);
        assert!(move_channels(&f.core, t, vec![ids[2]], Some(99_999)).await.is_err(), "unknown group");

        let tree = crate::api::live::camera_tree(&f.core, t).await.unwrap();
        let place = |id: i64| tree.channels.iter().find(|c| c.id == id).unwrap().group_id;
        assert_eq!((place(ids[0]), place(ids[2])), (Some(hostel.id), None));

        // An update that does not mention the place keeps it; null clears it.
        let keep: ChannelInput = serde_json::from_value(json!({
            "channel_number": 1, "name": "Hostel gate", "main_stream_url": "rtsp://192.0.2.70:554/ch1"
        }))
        .unwrap();
        assert_eq!(update_channel(&f.core, t, ids[0], keep).await.unwrap().group_id, Some(hostel.id));
        let clear: ChannelInput = serde_json::from_value(json!({
            "channel_number": 1, "name": "Hostel gate", "main_stream_url": "rtsp://192.0.2.70:554/ch1", "group_id": null
        }))
        .unwrap();
        assert_eq!(update_channel(&f.core, t, ids[0], clear).await.unwrap().group_id, None);

        // Re-probing a device keeps places (sync never touches them).
        repo::sync_channels(
            &f.core.db,
            d.id,
            vec![ChannelInput {
                channel_number: 2,
                name: "x".into(),
                enabled: true,
                main_stream_url: "rtsp://192.0.2.70:554/ch2".into(),
                ..Default::default()
            }],
        )
        .await
        .unwrap();
        assert_eq!(repo::get_channel(&f.core.db, ids[1]).await.unwrap().group_id, Some(hostel.id));

        // Deleting the place unplaces its cameras; the cameras remain.
        delete_group(&f.core, t, hostel.id).await.unwrap();
        assert_eq!(repo::get_channel(&f.core.db, ids[1]).await.unwrap().group_id, None);

        let audit = f.core.audit.list(Some("channel.bulk_move"), None, None, None, 10, 0).await.unwrap();
        // Invalid input is refused before anything changes, so only the move is audited.
        assert_eq!(audit.len(), 1);
    }

    #[test]
    fn skew_is_described_for_operators() {
        assert_eq!(describe_skew(-(3 * 3600 + 47 * 60)), "3 h 47 min behind");
        assert_eq!(describe_skew(143), "2 min 23 s ahead of");
        assert_eq!(describe_skew(5), "5 s ahead of");
    }

    #[tokio::test]
    async fn device_lifecycle_is_audited_without_secrets() {
        let f = fixture().await;
        let t = &f.admin.token;
        let d = create_device(&f.core, t, input("NVR 01", "192.0.2.50", "hikvision")).await.unwrap();
        let r = generate_channels(&f.core, t, d.id, 1, 32).await.unwrap();
        assert_eq!(r.added, 32);
        let again = generate_channels(&f.core, t, d.id, 1, 40).await.unwrap();
        assert_eq!((again.added, again.updated), (8, 32), "no duplicates");
        let chans = list_channels(&f.core, t, Some(d.id)).await.unwrap();
        assert_eq!(chans[0].main_stream_url, "rtsp://192.0.2.50:554/Streaming/Channels/101");
        assert_eq!(chans[0].sub_stream_url, "rtsp://192.0.2.50:554/Streaming/Channels/102");
        let mut upd = input("NVR 01", "192.0.2.50", "hikvision");
        upd.password = Some("rotated-secret-10".into());
        update_device(&f.core, t, d.id, upd).await.unwrap();
        delete_device(&f.core, t, d.id).await.unwrap();
        assert!(list_devices(&f.core, t).await.unwrap().is_empty());

        let records = f.core.audit.list(Some("device."), None, None, None, 100, 0).await.unwrap();
        let actions: Vec<_> = records.iter().rev().map(|r| r.action.as_str()).collect();
        assert_eq!(
            actions,
            vec![
                "device.create",
                "device.channels_generated",
                "device.channels_generated",
                "device.update",
                "device.delete"
            ]
        );
        let all = serde_json::to_string(&records).unwrap();
        assert!(!all.contains("device-secret-9") && !all.contains("rotated-secret-10"));
    }

    #[tokio::test]
    async fn read_only_user_cannot_modify_inventory() {
        let f = fixture().await;
        let d = create_device(&f.core, &f.admin.token, input("NVR", "192.0.2.50", "rtsp")).await.unwrap();
        let ro = f.user_with("auditor", &[p::DEVICES_VIEW], &[]).await;
        let t = &ro.token;
        assert_eq!(list_devices(&f.core, t).await.unwrap().len(), 1);
        assert!(matches!(
            create_device(&f.core, t, input("X", "192.0.2.51", "rtsp")).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(
            update_device(&f.core, t, d.id, input("X", "192.0.2.50", "rtsp")).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(delete_device(&f.core, t, d.id).await, Err(AppError::Forbidden(_))));
        assert!(matches!(export_inventory(&f.core, t).await, Err(AppError::Forbidden(_))));
        assert!(matches!(scan_network(&f.core, t, "192.168.1.0/24").await, Err(AppError::Forbidden(_))));
        let viewer = f.user_with("viewer", &[p::LIVE_VIEW], &[]).await;
        assert!(matches!(list_devices(&f.core, &viewer.token).await, Err(AppError::Forbidden(_))));
    }

    #[tokio::test]
    async fn scan_requires_an_authorised_network() {
        let f = fixture().await;
        let t = &f.admin.token;
        // A site network of up to 1024 addresses may be scanned directly (SmartPSS segment
        // search); a larger one must be authorised, and an outside network never.
        assert!(matches!(scan_network(&f.core, t, "10.20.0.0/16").await, Err(AppError::Forbidden(_))));
        assert!(matches!(scan_network(&f.core, t, "8.8.8.0/24").await, Err(AppError::Forbidden(_))));
        super::super::admin::add_network(&f.core, t, "127.0.0.0/24", "loopback").await.unwrap();
        let r = scan_network(&f.core, t, "127.0.0.1/32").await.unwrap();
        assert!(r.devices.iter().all(|d| d.device.address == "127.0.0.1"));
        let denied = f.core.audit.list(Some("discovery.scan"), None, None, None, 10, 0).await.unwrap();
        assert_eq!(denied.iter().filter(|r| r.outcome == "denied").count(), 2);
    }

    #[tokio::test]
    async fn connection_test_reports_unreachable_and_validates_input() {
        let f = fixture().await;
        let t = &f.admin.token;
        let req = |host: &str| TestRequest {
            device_id: None,
            driver: "onvif".into(),
            host: host.into(),
            http_port: 1,
            rtsp_port: 1,
            use_https: false,
            username: "admin".into(),
            password: Some("x".into()),
        };
        let r = test_connection(&f.core, t, req("127.0.0.1")).await.unwrap();
        assert!(!r.http_reachable && !r.rtsp_reachable);
        assert!(r.summary.starts_with("No response"));
        assert!(test_connection(&f.core, t, req("http://evil/")).await.is_err());
        assert!(test_connection(&f.core, t, req("127.0.0.1; whoami")).await.is_err());
    }

    #[tokio::test]
    async fn import_export_round_trip_through_api() {
        let f = fixture().await;
        let t = &f.admin.token;
        let d = create_device(&f.core, t, input("NVR 01", "192.0.2.50", "dahua")).await.unwrap();
        generate_channels(&f.core, t, d.id, 1, 4).await.unwrap();
        let text = export_inventory(&f.core, t).await.unwrap();
        assert!(!text.contains("device-secret-9"));
        delete_device(&f.core, t, d.id).await.unwrap();
        let r = import_inventory(&f.core, t, &text).await.unwrap();
        assert_eq!((r.devices_created, r.channels_created), (1, 4));
        assert!(import_inventory(&f.core, t, "{not json").await.is_err());
        assert!(import_inventory(
            &f.core,
            t,
            r#"{"format":"x","version":1,"exported_at":"","groups":[],"devices":[]}"#
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn stored_password_is_never_sent_to_another_host() {
        let f = fixture().await;
        let t = &f.admin.token;
        let d = create_device(&f.core, t, input("NVR", "192.0.2.10", "rtsp")).await.unwrap();
        let req = |host: &str| TestRequest {
            device_id: Some(d.id),
            driver: "onvif".into(),
            host: host.into(),
            http_port: 80,
            rtsp_port: 554,
            use_https: false,
            username: "admin".into(),
            password: None,
        };
        assert!(matches!(test_connection(&f.core, t, req("198.51.100.7")).await, Err(AppError::Invalid(_))));
        // Moving the device needs the password again.
        let mut moved = input("NVR", "198.51.100.7", "rtsp");
        moved.password = None;
        assert!(matches!(update_device(&f.core, t, d.id, moved).await, Err(AppError::Invalid(_))));
        let mut same = input("NVR renamed", "192.0.2.10", "rtsp");
        same.password = None;
        update_device(&f.core, t, d.id, same).await.unwrap();
        // A camera whose stream address names another host gets no password.
        let ch = repo::create_channel(
            &f.core.db,
            d.id,
            crate::devices::model::ChannelInput {
                channel_number: 1,
                name: "Gate".into(),
                enabled: true,
                main_stream_url: "rtsp://198.51.100.7/live".into(),
                sub_stream_url: String::new(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let key = crate::stream::types::StreamKey {
            channel_id: ch.id,
            profile: crate::stream::types::StreamProfile::Main,
            playback: 0,
        };
        assert!(matches!(crate::app::resolve_stream(&f.core.db, key).await, Err(AppError::Invalid(_))));
        assert!(crate::devices::model::same_host("192.0.2.10", "192.0.2.10"));
        assert!(crate::devices::model::same_host("[::1]", "0:0::1"));
        assert!(crate::devices::model::same_host("NVR1.local", "nvr1.local"));
        assert!(!crate::devices::model::same_host("192.0.2.10", "192.0.2.100"));
        assert!(crate::devices::model::url_host_is("rtsp://192.0.2.10:554/x", "192.0.2.10"));
    }

    #[tokio::test]
    async fn manual_ptz_choice_is_audited_under_devices() {
        let f = fixture().await;
        let t = &f.admin.token;
        let mut d = input("NVR audit", "192.0.2.77", "dahua");
        d.enabled = false;
        let d = repo::create_device(&f.core.db, d).await.unwrap();
        let ch = repo::create_channel(
            &f.core.db,
            d.id,
            crate::devices::model::ChannelInput { channel_number: 1, name: "Gate".into(), ..Default::default() },
        )
        .await
        .unwrap();
        set_channel_ptz(&f.core, t, ch.id, Some(true)).await.unwrap();
        // Settings -> Audit's "Devices" filter lists actions starting "device.".
        let rows = f.core.audit.list(Some("device."), None, None, None, 100, 0).await.unwrap();
        let row = rows.iter().find(|r| r.action == "device.channel_ptz").expect("audited under device.");
        assert_eq!(row.target, format!("channel:{}", ch.id));
    }

    const ONVIF_DEVICE_SERVICE: &str = "<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\" \
        xmlns:tt=\"http://www.onvif.org/ver10/schema\" xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\"><s:Body>\
        <tds:GetCapabilitiesResponse><tds:Capabilities><tt:Media>\
        <tt:XAddr>http://127.0.0.1/onvif/media_service</tt:XAddr></tt:Media></tds:Capabilities>\
        </tds:GetCapabilitiesResponse>\
        <tds:GetDeviceInformationResponse><tds:Manufacturer>Dahua</tds:Manufacturer>\
        <tds:Model>DH-SD59225U-HNI</tds:Model><tds:FirmwareVersion>2.8</tds:FirmwareVersion>\
        <tds:SerialNumber>SN1</tds:SerialNumber><tds:HardwareId>1</tds:HardwareId>\
        </tds:GetDeviceInformationResponse></s:Body></s:Envelope>";
    /// One profile with no PTZ configuration: ONVIF says "no PTZ".
    const ONVIF_MEDIA_SERVICE: &str = "<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\" \
        xmlns:tt=\"http://www.onvif.org/ver10/schema\" xmlns:trt=\"http://www.onvif.org/ver10/media/wsdl\"><s:Body>\
        <trt:GetProfilesResponse><trt:Profiles token=\"Profile_1\"><tt:Name>Main</tt:Name>\
        <tt:VideoSourceConfiguration><tt:SourceToken>src1</tt:SourceToken></tt:VideoSourceConfiguration>\
        <tt:VideoEncoderConfiguration><tt:Encoding>H264</tt:Encoding><tt:Resolution><tt:Width>1920</tt:Width>\
        <tt:Height>1080</tt:Height></tt:Resolution></tt:VideoEncoderConfiguration></trt:Profiles>\
        </trt:GetProfilesResponse><trt:GetStreamUriResponse><trt:MediaUri>\
        <tt:Uri>rtsp://127.0.0.1:554/live</tt:Uri></trt:MediaUri></trt:GetStreamUriResponse></s:Body></s:Envelope>";

    /// A Dahua device whose HTTP API fails reads its channels over ONVIF.
    /// ONVIF knows nothing of the Dahua PTZ check, so it must not clear the
    /// mark that check made; a device on the ONVIF driver still takes ONVIF's word.
    #[tokio::test]
    async fn onvif_fallback_keeps_dahua_ptz_marks() {
        let f = fixture().await;
        let port = crate::devices::drivers::http::testserver::start(
            vec![
                ("/onvif/device_service", 200, ONVIF_DEVICE_SERVICE),
                ("/onvif/media_service", 200, ONVIF_MEDIA_SERVICE),
            ],
            None,
        )
        .await;
        let mut ids = Vec::new();
        for driver in ["dahua", "onvif"] {
            let mut d = input(&format!("Dome {driver}"), "127.0.0.1", driver);
            d.kind = "ip_camera".into();
            d.http_port = port as i64;
            d.enabled = false;
            let d = repo::create_device(&f.core.db, d).await.unwrap();
            repo::create_channel(
                &f.core.db,
                d.id,
                crate::devices::model::ChannelInput { channel_number: 1, name: "Dome".into(), ..Default::default() },
            )
            .await
            .unwrap();
            repo::set_ptz_detected(&f.core.db, d.id, &std::collections::BTreeMap::from([(1, true)]), true)
                .await
                .unwrap();
            ids.push(d.id);
        }
        for &id in &ids {
            import_from_device(&f.core, id, false).await.unwrap();
        }
        let first =
            |chans: Vec<crate::devices::model::Channel>| (chans[0].ptz_capable, chans[0].onvif_main_token.clone());
        let dahua = first(repo::list_channels(&f.core.db, Some(ids[0])).await.unwrap());
        assert_eq!(dahua, (true, "Profile_1".to_string()), "read over ONVIF, the Dahua PTZ mark is kept");
        let onvif = first(repo::list_channels(&f.core.db, Some(ids[1])).await.unwrap());
        assert_eq!(onvif, (false, "Profile_1".to_string()), "an ONVIF device takes ONVIF's answer");
    }
}
