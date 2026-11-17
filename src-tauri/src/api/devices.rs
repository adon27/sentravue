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

pub async fn create_device(core: &Core, token: &str, input: DeviceInput) -> AppResult<Device> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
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
            let _ = import_from_device(&core, id).await;
        });
    }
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
pub async fn import_from_device(core: &Core, device_id: i64) -> AppResult<SyncResult> {
    let _serial = core.import_lock.lock().await;
    let d = repo::get_device(&core.db, device_id).await?;
    let result = read_device(core, &d).await;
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
            let detail = format!("channels not read: {e}");
            repo::set_device_status(&core.db, device_id, "error", &detail).await?;
            core.publish_status("device", device_id, device_id, "error", &detail);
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

async fn read_device(core: &Core, d: &Device) -> AppResult<(SyncResult, &'static str)> {
    use crate::devices::drivers;
    if drivers::supports(&d.driver) {
        let creds = repo::credentials(&core.db, d.id).await?;
        match drivers::probe(&creds).await {
            Ok(report) => {
                let id = &report.identity;
                repo::set_device_identity(&core.db, d.id, &id.manufacturer, &id.model, &id.firmware, &id.serial_number)
                    .await?;
                repo::set_device_clock(&core.db, d.id, report.clock_skew_secs).await?;
                // Hikvision's deviceType is unreliable on these DVRs; Dahua's class is not.
                if d.driver == "dahua" {
                    use crate::devices::vendor_import::{dahua_kind, dahua_kind_from_model};
                    if let Some(kind) = dahua_kind(&id.device_class).or_else(|| dahua_kind_from_model(&id.model)) {
                        repo::set_device_kind(&core.db, d.id, kind).await?;
                    }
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
                return Ok((r, if d.driver == "dahua" { "Dahua HTTP API" } else { "Hikvision ISAPI" }));
            }
            Err(AppError::DeviceAuth) => return Err(AppError::DeviceAuth),
            Err(e) => {
                tracing::info!(device_id = d.id, error = %e, "vendor API failed; trying ONVIF");
                return match read_onvif(core, d.id).await {
                    Ok(r) => Ok((r, "ONVIF")),
                    // Report the vendor API's error: it is the expected path.
                    Err(_) => Err(e),
                };
            }
        }
    }
    if d.driver == "onvif" {
        return Ok((read_onvif(core, d.id).await?, "ONVIF"));
    }
    Err(AppError::Unsupported("generic RTSP devices cannot be probed; add their channels manually".into()))
}

async fn read_onvif(core: &Core, device_id: i64) -> AppResult<SyncResult> {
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
    let channels = client.channels().await?;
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
pub async fn test_connection(core: &Core, token: &str, req: TestRequest) -> AppResult<TestResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let creds = request_credentials(core, &req).await?;
    let mut result = TestResult {
        http_reachable: probe_reachable(&creds.host, creds.http_port).await,
        rtsp_reachable: probe_reachable(&creds.host, creds.rtsp_port).await,
        ..Default::default()
    };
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
    let r = import_from_device(core, device_id).await?;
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
    let (onvif, sadp, dhip) =
        tokio::join!(discovery::ws_discover(None, wait), vd::sadp_discover(wait), vd::dhip_discover(wait));
    // One method failing (for example a blocked port) does not hide the others.
    let mut errors = Vec::new();
    let mut lists = Vec::new();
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

/// Scans an address range. The range must lie inside a network that an
/// administrator has authorised.
pub async fn scan_network(core: &Core, token: &str, cidr: &str) -> AppResult<DiscoveryResult> {
    let s = session(core, token)?;
    permit(core, &s, p::DISCOVERY_RUN).await?;
    let target = Cidr::parse(cidr)?;
    let authorised = super::admin::authorised_cidrs(core).await?;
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
    /// Password used for every device without an override.
    #[serde(default)]
    pub password: Option<String>,
    /// Per-address passwords, `host → password`.
    #[serde(default)]
    pub passwords: std::collections::HashMap<String, String>,
    /// User name for entries whose file gives none (iVMS lists).
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub group_id: Option<i64>,
}

#[derive(Debug, Default, Serialize)]
pub struct VendorImportResult {
    pub created: Vec<Device>,
    /// One line per entry not added, with the reason.
    pub skipped: Vec<String>,
}

/// Adds the devices in a SmartPSS or iVMS-4200 export. Passwords come from
/// the request, never the file. Each new device then reads its channels
/// in the background, as when it is added by hand; a wrong password shows
/// as "credentials rejected" on that device.
pub async fn import_vendor_devices(
    core: &Core,
    token: &str,
    req: VendorImportRequest,
) -> AppResult<VendorImportResult> {
    use crate::devices::vendor_import;
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let parsed = vendor_import::parse_any(&req.text)?;
    let mut result = VendorImportResult { skipped: parsed.skipped, ..Default::default() };
    for v in parsed.devices {
        let password = req.passwords.get(&v.host).cloned().or_else(|| req.password.clone());
        let username = if v.username.is_empty() { req.username.clone().unwrap_or_default() } else { v.username };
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
            enabled: true,
            notes: String::new(),
            manufacturer: String::new(),
            model: String::new(),
        };
        match repo::create_device(&core.db, input).await {
            Ok(d) => {
                if !v.serial_number.is_empty() {
                    repo::set_device_identity(&core.db, d.id, "", "", "", &v.serial_number).await?;
                }
                result.created.push(d);
            }
            Err(AppError::Conflict(_)) => result.skipped.push(format!("{}: already added", v.host)),
            Err(e) => result.skipped.push(format!("{}: {e}", v.host)),
        }
    }
    audit_ok(
        core,
        &s,
        "device.import_vendor_list",
        "",
        json!({ "created": result.created.len(), "skipped": result.skipped.len() }),
    )
    .await;
    // Channel import, one device after another (imports are serialised).
    let ids: Vec<i64> = result.created.iter().filter(|d| imports_channels(&d.driver)).map(|d| d.id).collect();
    if !ids.is_empty() {
        let core = core.self_arc();
        tokio::spawn(async move {
            for id in ids {
                let _ = import_from_device(&core, id).await;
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

    #[tokio::test]
    async fn failed_import_says_why_in_the_device_status() {
        let f = fixture().await;
        let t = &f.admin.token;
        // An HTTP server that is not a Dahua device (every path is 404).
        let port = crate::devices::drivers::http::testserver::start(vec![], None).await;
        let mut dev = input("Wrong box", "127.0.0.1", "dahua");
        dev.http_port = port as i64;
        let d = create_device(&f.core, t, dev).await.unwrap();
        assert!(import_from_device(&f.core, d.id).await.is_err());
        let d = repo::get_device(&f.core.db, d.id).await.unwrap();
        assert_eq!(d.status, "error");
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
        // Even an administrator cannot scan a range that was not authorised.
        assert!(matches!(scan_network(&f.core, t, "192.168.77.0/24").await, Err(AppError::Forbidden(_))));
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

    // Audit lead devices:stored-credential-not-bound-to-destination-host.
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
}
