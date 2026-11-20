//! Dahua driver: HTTP CGI API with Digest authentication.
//!
//! Requests used (tested read-only on DH-XVR5216AN-4KL-X .68, firmware
//! 4.000.001E002.1, 16 Nov 2026, through its web session; the CGI form
//! itself is from Dahua's published HTTP API):
//!
//! - `magicBox.cgi?action=getDeviceType | getSoftwareVersion | getSerialNo
//!   | getDeviceClass`: identity, answered as `key=value` lines.
//! - `configManager.cgi?action=getConfig&name=ChannelTitle`: one title per
//!   logical channel, `table.ChannelTitle[i].Name=...` with `i` 0-based. On
//!   an NVR this includes the cameras behind it, so it is the channel list.
//! - `global.cgi?action=getCurrentTime`: `result=YYYY-MM-DD HH:MM:SS`.
//! - `LogicDeviceManager.cgi?action=getCameraState&uniqueChannels[0]=-1`
//!   (`-1` = all channels): the recorder's connection state of the camera
//!   behind each channel, `states[i].channel=<0-based channel>` and
//!   `states[i].connectionState=Connecting|Connected|Unconnect|Empty|Disable`
//!   (the values Dahua's MIB lists for remote devices). Only the state comes
//!   back: no address, user name or password. It tells a slot that merely
//!   keeps a title (no camera, or its camera moved to another recorder) from
//!   a camera that is offline. Recorders without the call (404/405/501), and
//!   channels it does not list, count as "not known". Not yet seen on site.
//!
//! `RemoteDevice` and `LogicDeviceManager getCameraAll` (camera credentials
//! behind an NVR) are deliberately not read: they would bring other
//! devices' passwords into memory and logs.

use std::collections::BTreeMap;

use chrono::NaiveDateTime;

use super::http::DeviceHttp;
use super::{DeviceIdentity, FoundChannel};
use crate::error::{AppError, AppResult};

/// Parses Dahua `key=value` lines. Later keys win; blank lines and lines
/// without `=` are ignored.
pub fn parse_kv(body: &str) -> BTreeMap<String, String> {
    body.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.trim_end_matches('\r').trim().to_string()))
        })
        .collect()
}

async fn cgi(http: &DeviceHttp, path: &str) -> AppResult<BTreeMap<String, String>> {
    let r = http.get(path).await?;
    if refused_login(&r.body) {
        return Err(AppError::DeviceAuth);
    }
    if !r.ok() {
        let detail = r.body.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
        return Err(match r.status {
            404 | 405 | 501 => AppError::Unsupported(format!("not available on this device ({path})")),
            _ => AppError::Device(format!(
                "HTTP {} from device: {}",
                r.status,
                detail.chars().take(120).collect::<String>()
            )),
        });
    }
    Ok(parse_kv(&r.body))
}

pub async fn identity(http: &DeviceHttp) -> AppResult<DeviceIdentity> {
    let get = |action: &'static str| async move { cgi(http, &format!("/cgi-bin/magicBox.cgi?action={action}")).await };
    // Device type is required: it proves this is a Dahua API.
    let model = get("getDeviceType").await?.remove("type").unwrap_or_default();
    let firmware = get("getSoftwareVersion").await.ok().and_then(|mut m| m.remove("version")).unwrap_or_default();
    let serial_number = get("getSerialNo").await.ok().and_then(|mut m| m.remove("sn")).unwrap_or_default();
    let device_class = get("getDeviceClass").await.ok().map(parse_device_class).unwrap_or_default();
    Ok(DeviceIdentity { manufacturer: "Dahua".into(), model, firmware, serial_number, device_class })
}

/// Device class from `getDeviceClass`. The CGI answers `class=HCVR` (seen on
/// site, 17 Nov 2026, firmware 3.210); `type` is the key of the RPC2 JSON
/// form and is kept as a fallback.
pub fn parse_device_class(mut kv: BTreeMap<String, String>) -> String {
    kv.remove("class").or_else(|| kv.remove("type")).unwrap_or_default()
}

/// Channels from `ChannelTitle`, sorted by number.
pub fn parse_channel_titles(kv: &BTreeMap<String, String>) -> Vec<FoundChannel> {
    let mut out: BTreeMap<i64, String> = BTreeMap::new();
    for (k, v) in kv {
        let Some(rest) = k.strip_prefix("table.ChannelTitle[") else { continue };
        let Some((index, field)) = rest.split_once(']') else { continue };
        let Ok(index) = index.parse::<i64>() else { continue };
        if !(0..4096).contains(&index) {
            continue;
        }
        let entry = out.entry(index + 1).or_default();
        if field == ".Name" {
            *entry = v.clone();
        }
    }
    out.into_iter().map(|(number, name)| FoundChannel { number, name }).collect()
}

pub async fn channels(http: &DeviceHttp) -> AppResult<Vec<FoundChannel>> {
    let kv = cgi(http, "/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle").await?;
    Ok(parse_channel_titles(&kv))
}

pub const CAMERA_STATE_PATH: &str = "/cgi-bin/LogicDeviceManager.cgi?action=getCameraState&uniqueChannels[0]=-1";

/// Connection state per channel from `getCameraState`, keyed by the 1-based
/// channel number. Entries without a channel or a state are skipped.
pub fn parse_camera_states(kv: &BTreeMap<String, String>) -> BTreeMap<i64, String> {
    let mut channel: BTreeMap<&str, i64> = BTreeMap::new();
    let mut state: BTreeMap<&str, &str> = BTreeMap::new();
    for (k, v) in kv {
        let Some(rest) = k.strip_prefix("states[") else { continue };
        let Some((index, field)) = rest.split_once(']') else { continue };
        match field {
            ".channel" => {
                if let Ok(n) = v.trim().parse::<i64>() {
                    if (0..4096).contains(&n) {
                        channel.insert(index, n + 1);
                    }
                }
            }
            ".connectionState" if !v.trim().is_empty() => {
                state.insert(index, v.trim());
            }
            _ => {}
        }
    }
    channel.into_iter().filter_map(|(i, n)| Some((n, state.get(i)?.to_string()))).collect()
}

/// True for a state that means no camera is behind the channel: an empty
/// slot, or a slot switched off at the recorder. "Unconnect" and
/// "Connecting" are a camera that is set up but not answering: that is an
/// offline camera, which must keep showing as one.
pub fn no_camera(state: &str) -> bool {
    state.eq_ignore_ascii_case("Empty") || state.eq_ignore_ascii_case("Disable")
}

/// Reads `getCameraState` (one read-only request).
///
/// - `Ok(Some(states))`: the recorder answered.
/// - `Ok(None)`: the recorder does not offer the call (404/405/501) or
///   lists no channel.
/// - `Err(DeviceAuth)`: refused; the caller must stop asking (it may count
///   as a failed login on some firmware).
/// - Other errors (time-out, connection): try again later.
pub async fn camera_states(http: &DeviceHttp) -> AppResult<Option<BTreeMap<i64, String>>> {
    match cgi(http, CAMERA_STATE_PATH).await {
        Ok(kv) => {
            let states = parse_camera_states(&kv);
            Ok((!states.is_empty()).then_some(states))
        }
        Err(AppError::Unsupported(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn parse_time(kv: &BTreeMap<String, String>) -> AppResult<NaiveDateTime> {
    let raw = kv.get("result").ok_or_else(|| AppError::Device("device time missing from reply".into()))?;
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
        .map_err(|_| AppError::Device(format!("unrecognised device time '{raw}'")))
}

pub async fn clock(http: &DeviceHttp) -> AppResult<NaiveDateTime> {
    let path = "/cgi-bin/global.cgi?action=getCurrentTime";
    let r = http.get(path).await?;
    if refused_login(&r.body) {
        return Err(AppError::DeviceAuth);
    }
    if !r.ok() {
        // Same reporting as other CGI calls (status and the device's words).
        return parse_time(&cgi(http, path).await?);
    }
    parse_time(&parse_kv(&r.body)).map_err(|e| match e {
        // Say what the recorder sent instead, so the cause is visible in the log
        // (some firmwares answer a refused login with "Error ... Invalid Authority").
        AppError::Device(m) => AppError::Device(format!("{m} (the device said: \"{}\")", reply_excerpt(&r.body))),
        other => other,
    })
}

/// Older Dahua firmware (3.210, 2017; seen on .52 on 17 Nov 2026) answers a
/// wrong password with HTTP 200 and "Error ErrorID=0, Detail=Invalid Authority!"
/// instead of 401.
pub fn refused_login(body: &str) -> bool {
    body.contains("Invalid Authority")
}

/// The first 120 characters of a device reply, on one line.
fn reply_excerpt(body: &str) -> String {
    let one_line = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.is_empty() {
        "an empty reply".into()
    } else {
        one_line.chars().take(120).collect()
    }
}

/// Pages read from one search; 100 files per page covers about four days
/// of hourly files per channel.
const SEARCH_PAGE: usize = 100;
const SEARCH_MAX_PAGES: usize = 50;

fn dahua_time(t: NaiveDateTime) -> String {
    t.format("%Y-%m-%d%%20%H:%M:%S").to_string()
}

/// Parses one `findNextFile` page into spans. Returns the spans and the
/// `found` count of the page.
pub fn parse_found_files(kv: &BTreeMap<String, String>) -> (Vec<super::RecordSpan>, usize) {
    let found = kv.get("found").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut items: BTreeMap<usize, (Option<NaiveDateTime>, Option<NaiveDateTime>, String)> = BTreeMap::new();
    for (k, v) in kv {
        let Some(rest) = k.strip_prefix("items[") else { continue };
        let Some((index, field)) = rest.split_once(']') else { continue };
        let Ok(index) = index.parse::<usize>() else { continue };
        let entry = items.entry(index).or_default();
        let time = || NaiveDateTime::parse_from_str(v, "%Y-%m-%d %H:%M:%S").ok();
        match field {
            ".StartTime" => entry.0 = time(),
            ".EndTime" => entry.1 = time(),
            ".Flags[0]" => entry.2 = v.to_ascii_lowercase(),
            _ => {}
        }
    }
    let spans = items
        .into_values()
        .filter_map(|(s, e, kind)| match (s, e) {
            (Some(start), Some(end)) if end > start => Some(super::RecordSpan { start, end, kind }),
            _ => None,
        })
        .collect();
    (spans, found)
}

/// Lists recordings of channel `n` (1-based) between `from` and `to`, in
/// the recorder's clock, with `mediaFileFind`: create a finder, start the
/// search, read pages, then always close and destroy it (recorders allow
/// only a few open finders).
pub async fn search(
    http: &DeviceHttp,
    n: i64,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> AppResult<Vec<super::RecordSpan>> {
    Ok(found_pages(http, n, from, to).await?.iter().flat_map(|kv| parse_found_files(kv).0).collect())
}

/// One recording file as the recorder stores it: where it is on disk, which
/// playback over the private protocol (TCP 37777) needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordFile {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub disk: u32,
    pub cluster: u32,
    pub partition: u32,
}

/// The recording files of channel `n` (1-based) between `from` and `to`,
/// in the recorder's clock, oldest first.
pub async fn find_files(
    http: &DeviceHttp,
    n: i64,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> AppResult<Vec<RecordFile>> {
    let mut files: Vec<RecordFile> =
        found_pages(http, n, from, to).await?.iter().flat_map(parse_record_files).collect();
    files.sort_by_key(|f| (f.start, f.end));
    files.dedup();
    Ok(files)
}

/// Parses one `findNextFile` page into files; entries without a disk
/// location are left out.
pub fn parse_record_files(kv: &BTreeMap<String, String>) -> Vec<RecordFile> {
    #[derive(Default)]
    struct Item {
        start: Option<NaiveDateTime>,
        end: Option<NaiveDateTime>,
        disk: Option<u32>,
        cluster: Option<u32>,
        partition: u32,
    }
    let mut items: BTreeMap<usize, Item> = BTreeMap::new();
    for (k, v) in kv {
        let Some(rest) = k.strip_prefix("items[") else { continue };
        let Some((index, field)) = rest.split_once(']') else { continue };
        let Ok(index) = index.parse::<usize>() else { continue };
        let e = items.entry(index).or_default();
        let time = || NaiveDateTime::parse_from_str(v, "%Y-%m-%d %H:%M:%S").ok();
        match field {
            ".StartTime" => e.start = time(),
            ".EndTime" => e.end = time(),
            ".Disk" => e.disk = v.trim().parse().ok(),
            ".Cluster" => e.cluster = v.trim().parse().ok(),
            ".Partition" => e.partition = v.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    items
        .into_values()
        .filter_map(|i| match (i.start, i.end, i.disk, i.cluster) {
            (Some(start), Some(end), Some(disk), Some(cluster)) if end > start => {
                Some(RecordFile { start, end, disk, cluster, partition: i.partition })
            }
            _ => None,
        })
        .collect()
}

/// The raw `findNextFile` pages of a search: create a finder, start the
/// search, read pages, then always close and destroy it.
async fn found_pages(
    http: &DeviceHttp,
    n: i64,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> AppResult<Vec<BTreeMap<String, String>>> {
    let object = cgi(http, "/cgi-bin/mediaFileFind.cgi?action=factory.create")
        .await?
        .remove("result")
        .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
        .ok_or_else(|| AppError::Device("the recorder did not open a recording search".into()))?;
    let result = async {
        cgi_set(
            http,
            &format!(
                "/cgi-bin/mediaFileFind.cgi?action=findFile&object={object}&condition.Channel={n}\
                 &condition.StartTime={}&condition.EndTime={}&condition.Types[0]=dav",
                dahua_time(from),
                dahua_time(to)
            ),
        )
        .await?;
        let mut pages = Vec::new();
        for _ in 0..SEARCH_MAX_PAGES {
            let kv = cgi(
                http,
                &format!("/cgi-bin/mediaFileFind.cgi?action=findNextFile&object={object}&count={SEARCH_PAGE}"),
            )
            .await?;
            let found = kv.get("found").and_then(|v| v.parse().ok()).unwrap_or(0usize);
            pages.push(kv);
            if found < SEARCH_PAGE {
                break;
            }
        }
        Ok(pages)
    }
    .await;
    // Release the finder whatever happened.
    let _ = http.get(&format!("/cgi-bin/mediaFileFind.cgi?action=close&object={object}")).await;
    let _ = http.get(&format!("/cgi-bin/mediaFileFind.cgi?action=destroy&object={object}")).await;
    result
}

/// Sends a setting change and requires Dahua's plain `OK` reply.
async fn cgi_set(http: &DeviceHttp, path: &str) -> AppResult<()> {
    let r = http.get(path).await?;
    if refused_login(&r.body) {
        return Err(AppError::DeviceAuth);
    }
    if r.ok() && r.body.trim().eq_ignore_ascii_case("ok") {
        return Ok(());
    }
    let detail = r.body.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    Err(match r.status {
        404 | 501 => AppError::Unsupported("the device does not offer this setting".into()),
        _ => AppError::Device(format!(
            "device refused the change (HTTP {}): {}",
            r.status,
            detail.chars().take(120).collect::<String>()
        )),
    })
}

/// Path that sets the device's wall-clock time. The device keeps its own
/// time zone; the value is its local time.
pub fn set_time_path(t: NaiveDateTime) -> String {
    format!("/cgi-bin/global.cgi?action=setCurrentTime&time={}", t.format("%Y-%m-%d%%20%H:%M:%S"))
}

/// Sets the device clock (Dahua HTTP API, `global.cgi setCurrentTime`).
/// From Dahua's published API; not yet run against the site's recorders.
pub async fn set_time(http: &DeviceHttp, t: NaiveDateTime) -> AppResult<()> {
    cgi_set(http, &set_time_path(t)).await
}

/// Path that turns on NTP against `server`, re-syncing every
/// `period_minutes` (Dahua `configManager setConfig NTP`).
pub fn set_ntp_path(server: &str, period_minutes: u32) -> String {
    let server = url::form_urlencoded::byte_serialize(server.as_bytes()).collect::<String>();
    format!(
        "/cgi-bin/configManager.cgi?action=setConfig&NTP.Enable=true&NTP.Address={server}&NTP.Port=123&NTP.UpdatePeriod={period_minutes}"
    )
}

/// Path that renames channel `number` (1-based) on the device
/// (`configManager setConfig ChannelTitle[n].Name`, `n` 0-based).
pub fn rename_path(number: i64, name: &str) -> String {
    let name = url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>().replace('+', "%20"); // a literal + is already %2B
    format!("/cgi-bin/configManager.cgi?action=setConfig&ChannelTitle[{}].Name={name}", number - 1)
}

/// Renames a channel on the recorder, as SmartPSS does.
pub async fn rename_channel(http: &DeviceHttp, number: i64, name: &str) -> AppResult<()> {
    if number < 1 {
        return Err(AppError::invalid("this channel has no number on the device"));
    }
    cgi_set(http, &rename_path(number, name)).await
}

/// Turns on NTP. From Dahua's published API; not yet run on site.
pub async fn set_ntp(http: &DeviceHttp, server: &str, period_minutes: u32) -> AppResult<()> {
    cgi_set(http, &set_ntp_path(server, period_minutes)).await
}

// ---- storage (recording health check) ----------------------------------------
//
// `storageDevice.cgi?action=getDeviceAllInfo` answers with key=value lines
// such as (Dahua HTTP API documentation; NOT yet seen from the site's XVRs):
//
//   list.info[0].Name=/dev/sda
//   list.info[0].State=Success
//   list.info[0].Detail[0].Path=/dev/sda1
//   list.info[0].Detail[0].TotalBytes=1000194015232.000000
//   list.info[0].Detail[0].UsedBytes=1000194015232.000000
//   list.info[0].Detail[0].IsError=false
//
// Every field is optional here: a missing size leaves the size unknown and
// an unknown `State` gives `DiskState::Unknown`, never an error.

/// Maps a Dahua disk `State` (and the partitions' `IsError`) to a state.
fn dahua_disk_state(state: &str, any_partition_error: bool) -> super::DiskState {
    use super::DiskState as S;
    if any_partition_error {
        return S::Error;
    }
    match state.trim().to_ascii_lowercase().as_str() {
        "success" | "normal" | "ok" | "idle" | "sleep" | "sleeping" | "running" => S::Ok,
        "error" | "fault" | "abnormal" | "failed" | "fail" | "offline" | "notexist" => S::Error,
        "unformatted" | "noformat" | "notformat" | "notformatted" | "raw" => S::Unformatted,
        "formatting" | "repairing" | "checking" => S::Busy,
        _ => S::Unknown,
    }
}

fn bytes(v: &str) -> Option<u64> {
    let f = v.trim().parse::<f64>().ok()?;
    (f.is_finite() && f >= 0.0).then_some(f as u64)
}

/// Parses a `getDeviceAllInfo` reply. An empty reply is read as "no disk"
/// (what a recorder without a disk is expected to send); a reply with
/// other keys but no `list.info` is not recognised.
pub fn parse_storage(kv: &BTreeMap<String, String>) -> super::StorageStatus {
    #[derive(Default)]
    struct Disk {
        name: String,
        state: String,
        total: Option<u64>,
        used: Option<u64>,
        free: Option<u64>,
        part_error: bool,
    }
    let mut disks: BTreeMap<usize, Disk> = BTreeMap::new();
    for (k, v) in kv {
        let Some(rest) = k.strip_prefix("list.info[") else { continue };
        let Some((index, field)) = rest.split_once(']') else { continue };
        let Ok(index) = index.parse::<usize>() else { continue };
        if index >= 256 {
            continue;
        }
        let d = disks.entry(index).or_default();
        // Partition fields are summed: `.Detail[j].TotalBytes` etc.
        let leaf = field.rsplit('.').next().unwrap_or_default();
        let in_detail = field.starts_with(".Detail[");
        match (in_detail, leaf) {
            (false, "Name") => d.name = v.clone(),
            (false, "State") => d.state = v.clone(),
            (_, "TotalBytes") => d.total = Some(d.total.unwrap_or(0) + bytes(v).unwrap_or(0)),
            (_, "UsedBytes") => d.used = Some(d.used.unwrap_or(0) + bytes(v).unwrap_or(0)),
            (_, "FreeBytes") => d.free = Some(d.free.unwrap_or(0) + bytes(v).unwrap_or(0)),
            (true, "IsError") => d.part_error |= v.trim().eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    let recognised = !disks.is_empty() || kv.is_empty() || kv.keys().any(|k| k.starts_with("list"));
    let disks = disks
        .into_iter()
        .map(|(i, d)| {
            let free = d.free.or(match (d.total, d.used) {
                (Some(t), Some(u)) => Some(t.saturating_sub(u)),
                _ => None,
            });
            super::DiskInfo {
                name: if d.name.trim().is_empty() { format!("Disk {}", i + 1) } else { d.name.trim().to_string() },
                state: dahua_disk_state(&d.state, d.part_error),
                raw_state: if d.part_error && d.state.is_empty() { "IsError=true".into() } else { d.state },
                total_bytes: d.total,
                free_bytes: free,
            }
        })
        .collect();
    super::StorageStatus { disks, overwrite: None, recognised }
}

/// Finds an overwrite flag in a config reply: any key whose last part is
/// `OverWrite` / `Overwrite` (the exact config name varies by firmware
/// and is not verified on site), with a `true`/`false` value.
pub fn parse_overwrite(kv: &BTreeMap<String, String>) -> Option<bool> {
    kv.iter().find_map(|(k, v)| {
        let leaf = k.rsplit('.').next().unwrap_or_default();
        if !leaf.eq_ignore_ascii_case("overwrite") {
            return None;
        }
        match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    })
}

/// Reads disk health. The overwrite setting is read best effort from
/// `StorageGlobal`; a refusal there leaves it unknown.
pub async fn storage(http: &DeviceHttp) -> AppResult<super::StorageStatus> {
    let kv = cgi(http, "/cgi-bin/storageDevice.cgi?action=getDeviceAllInfo").await?;
    let mut status = parse_storage(&kv);
    if let Ok(cfg) = cgi(http, "/cgi-bin/configManager.cgi?action=getConfig&name=StorageGlobal").await {
        status.overwrite = parse_overwrite(&cfg);
    }
    Ok(status)
}

/// Dahua PTZ command for a pan/tilt/zoom request (each -1.0..1.0, positive
/// is right, up and zoom in) and its speed 1..=8. `None` when all three are
/// near zero. Pan and tilt both above 0.3 make a diagonal; otherwise the
/// axis with the largest magnitude wins. Zoom is ignored when a diagonal is chosen.
pub fn ptz_code(pan: f32, tilt: f32, zoom: f32) -> Option<(&'static str, u8)> {
    const DEAD: f32 = 0.05;
    let speed = |v: f32| (v.abs() * 8.0).ceil().clamp(1.0, 8.0) as u8;
    let (ap, at, az) = (pan.abs(), tilt.abs(), zoom.abs());
    if ap.max(at).max(az) < DEAD {
        return None;
    }
    if ap > 0.3 && at > 0.3 {
        let code = match (pan > 0.0, tilt > 0.0) {
            (true, true) => "RightUp",
            (true, false) => "RightDown",
            (false, true) => "LeftUp",
            (false, false) => "LeftDown",
        };
        return Some((code, speed(ap.max(at))));
    }
    if az >= ap && az >= at {
        Some((if zoom > 0.0 { "ZoomTele" } else { "ZoomWide" }, speed(az)))
    } else if ap >= at {
        Some((if pan > 0.0 { "Right" } else { "Left" }, speed(ap)))
    } else {
        Some((if tilt > 0.0 { "Up" } else { "Down" }, speed(at)))
    }
}

/// Whether the channel has a PTZ head: it reports pan or tilt **and** a
/// movement range (`caps.PtzMotionRange.*`).
///
/// On site (19 Nov 2026), every channel behind a Dahua NVR reports
/// `caps.Pan=true` and `caps.Tile=true`, because the reply describes the
/// channel's PTZ protocol settings, not the camera. Some fixed cameras also
/// claim presets, focus and tours. Only the two real PTZ heads (.125
/// channels 7 and 16) reported a movement range; see
/// `verification/reports/ptz-caps-*.txt`. Zoom alone does not count (the
/// user, 19 Nov 2026: "Pan/tilt only"); an admin marks such a camera by hand.
/// A device (or channel) that says the request is unsupported answers
/// `Ok(false)`.
pub async fn ptz_caps(http: &DeviceHttp, channel: i64) -> AppResult<bool> {
    let path = format!("/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel={channel}");
    let r = http.get(&path).await?;
    if refused_login(&r.body) {
        return Err(AppError::DeviceAuth);
    }
    if !r.ok() {
        return match r.status {
            400 | 404 | 405 | 501 => Ok(false),
            s => Err(AppError::Device(format!("HTTP {s} from device: {}", reply_excerpt(&r.body)))),
        };
    }
    let kv = parse_kv(&r.body);
    let has = |key: &str| kv.get(key).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let pan_or_tilt = has("caps.Pan") || has("caps.Tile") || has("caps.Tilt");
    let has_range = kv.keys().any(|k| k.starts_with("caps.PtzMotionRange."));
    Ok(pan_or_tilt && has_range)
}

/// Diagonal codes take arg1 = vertical speed and arg2 = horizontal speed;
/// every other code takes arg1 = 0 and the speed in arg2.
pub async fn ptz_start(http: &DeviceHttp, channel: i64, code: &str, speed: u8) -> AppResult<()> {
    let vertical = if matches!(code, "LeftUp" | "RightUp" | "LeftDown" | "RightDown") { speed } else { 0 };
    cgi_set(
        http,
        &format!("/cgi-bin/ptz.cgi?action=start&channel={channel}&code={code}&arg1={vertical}&arg2={speed}&arg3=0"),
    )
    .await
}

pub async fn ptz_stop(http: &DeviceHttp, channel: i64, code: &str) -> AppResult<()> {
    cgi_set(http, &format!("/cgi-bin/ptz.cgi?action=stop&channel={channel}&code={code}&arg1=0&arg2=0&arg3=0")).await
}

/// Presets as `(number, name)`, by number.
pub async fn ptz_presets(http: &DeviceHttp, channel: i64) -> AppResult<Vec<(u16, String)>> {
    let kv = cgi(http, &format!("/cgi-bin/ptz.cgi?action=getPresets&channel={channel}")).await?;
    let mut out: BTreeMap<u16, String> = BTreeMap::new();
    for (k, v) in &kv {
        let Some(rest) = k.strip_prefix("presets[") else { continue };
        let Some((i, field)) = rest.split_once(']') else { continue };
        if field != ".Index" {
            continue;
        }
        let Ok(n) = v.parse::<u16>() else { continue };
        let name = kv.get(&format!("presets[{i}].Name")).cloned().unwrap_or_default();
        out.insert(n, name);
    }
    Ok(out.into_iter().collect())
}

async fn ptz_preset(http: &DeviceHttp, channel: i64, code: &str, n: u16) -> AppResult<()> {
    cgi_set(http, &format!("/cgi-bin/ptz.cgi?action=start&channel={channel}&code={code}&arg1=0&arg2={n}&arg3=0")).await
}

pub async fn ptz_goto(http: &DeviceHttp, channel: i64, n: u16) -> AppResult<()> {
    ptz_preset(http, channel, "GotoPreset", n).await
}

/// Saves the current position as preset `n`. ptz.cgi has no name argument.
pub async fn ptz_set(http: &DeviceHttp, channel: i64, n: u16) -> AppResult<()> {
    ptz_preset(http, channel, "SetPreset", n).await
}

pub async fn ptz_clear(http: &DeviceHttp, channel: i64, n: u16) -> AppResult<()> {
    ptz_preset(http, channel, "ClearPreset", n).await
}

/// Current `(pan, tilt, zoom)`. Dahua spells the key `Postion`; `Position`
/// is accepted too. `None` when the reply has no complete position.
pub async fn ptz_position(http: &DeviceHttp, channel: i64) -> AppResult<Option<(f64, f64, f64)>> {
    let kv = cgi(http, &format!("/cgi-bin/ptz.cgi?action=getStatus&channel={channel}")).await?;
    let get = |i: usize| {
        ["Postion", "Position"].iter().find_map(|name| kv.get(&format!("status.{name}[{i}]"))?.parse::<f64>().ok())
    };
    Ok(match (get(0), get(1), get(2)) {
        (Some(p), Some(t), Some(z)) => Some((p, t, z)),
        _ => None,
    })
}

pub async fn ptz_move_absolute(http: &DeviceHttp, channel: i64, pan: f64, tilt: f64, zoom: f64) -> AppResult<()> {
    cgi_set(
        http,
        &format!("/cgi-bin/ptz.cgi?action=moveAbsolutely&channel={channel}&arg1={pan}&arg2={tilt}&arg3={zoom}"),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::super::http::testserver;
    use super::*;

    #[test]
    fn rename_asks_for_the_zero_based_title_with_the_name_encoded() {
        assert_eq!(
            rename_path(3, "MB Lab & Store"),
            "/cgi-bin/configManager.cgi?action=setConfig&ChannelTitle[2].Name=MB%20Lab%20%26%20Store"
        );
    }
    use crate::devices::repo::DeviceCredentials;

    #[test]
    fn storage_reply_is_parsed_with_partitions_summed() {
        let body = "list.info[0].Detail[0].IsError=false\r\n\
            list.info[0].Detail[0].Path=/dev/sda1\r\n\
            list.info[0].Detail[0].TotalBytes=1000000000000.000000\r\n\
            list.info[0].Detail[0].UsedBytes=990000000000.000000\r\n\
            list.info[0].Detail[1].TotalBytes=1000.000000\r\n\
            list.info[0].Detail[1].UsedBytes=0.000000\r\n\
            list.info[0].Name=/dev/sda\r\n\
            list.info[0].State=Success\r\n\
            list.info[1].Name=/dev/sdb\r\n\
            list.info[1].State=Error\r\n\
            list.info[2].Detail[0].IsError=true\r\n";
        let s = parse_storage(&parse_kv(body));
        assert!(s.recognised);
        assert_eq!(s.disks.len(), 3);
        let a = &s.disks[0];
        assert_eq!((a.name.as_str(), a.state), ("/dev/sda", super::super::DiskState::Ok));
        assert_eq!(a.total_bytes, Some(1_000_000_001_000));
        assert_eq!(a.free_bytes, Some(10_000_001_000));
        assert_eq!(s.disks[1].state, super::super::DiskState::Error);
        assert_eq!(s.disks[1].total_bytes, None, "missing sizes stay unknown");
        assert_eq!((s.disks[2].name.as_str(), s.disks[2].state), ("Disk 3", super::super::DiskState::Error));
    }

    #[test]
    fn storage_reply_edge_cases() {
        // Empty reply: no disk.
        let empty = parse_storage(&parse_kv(""));
        assert!(empty.recognised && empty.disks.is_empty());
        // Something else entirely: not recognised, so not "no disk".
        let other = parse_storage(&parse_kv("result=OK\r\n"));
        assert!(!other.recognised);
        // Unknown state words are unknown, not errors.
        let odd = parse_storage(&parse_kv("list.info[0].State=Strange\r\n"));
        assert_eq!(odd.disks[0].state, super::super::DiskState::Unknown);
        assert_eq!(parse_overwrite(&parse_kv("table.StorageGlobal.OverWrite=true\r\n")), Some(true));
        assert_eq!(parse_overwrite(&parse_kv("table.X.Overwrite=false\r\n")), Some(false));
        assert_eq!(parse_overwrite(&parse_kv("table.X.Other=true\r\n")), None);
    }

    #[tokio::test]
    async fn storage_reads_disks_and_overwrite_after_a_digest_challenge() {
        let port = testserver::start(
            vec![
                (
                    "/cgi-bin/storageDevice.cgi?action=getDeviceAllInfo",
                    200,
                    "list.info[0].Name=/dev/sda\r\nlist.info[0].State=Success\r\n",
                ),
                (
                    "/cgi-bin/configManager.cgi?action=getConfig&name=StorageGlobal",
                    200,
                    "table.StorageGlobal.OverWrite=true\r\n",
                ),
            ],
            Some("Login to X"),
        )
        .await;
        let creds = DeviceCredentials {
            device_id: 1,
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "v".into(),
            password: "p".into(),
            rtsp_transport: "tcp".into(),
        };
        let s = super::super::storage_status(&creds).await.unwrap();
        assert_eq!(s.disks.len(), 1);
        assert_eq!(s.overwrite, Some(true));
    }

    const TITLES: &str = "table.ChannelTitle[0].Name=Channel 1\r\n\
        table.ChannelTitle[1].Name=MB Cafe Concerto\r\n\
        table.ChannelTitle[5].Name=MB Reception\r\n\
        table.ChannelTitle[5].Other=x\r\n\
        table.ChannelTitle[2].Name=\r\n\
        junk line\r\n";

    #[test]
    fn channel_titles_become_numbered_channels() {
        let ch = parse_channel_titles(&parse_kv(TITLES));
        let got: Vec<(i64, &str)> = ch.iter().map(|c| (c.number, c.name.as_str())).collect();
        assert_eq!(got, vec![(1, "Channel 1"), (2, "MB Cafe Concerto"), (3, ""), (6, "MB Reception")]);
    }

    #[tokio::test]
    async fn search_pages_and_always_releases_the_finder() {
        let page = "found=2\r\n\
            items[0].Channel=6\r\nitems[0].StartTime=2026-11-16 08:00:00\r\nitems[0].EndTime=2026-11-16 09:00:00\r\n\
            items[0].Type=dav\r\nitems[0].Flags[0]=Timing\r\n\
            items[1].StartTime=2026-11-16 09:00:00\r\nitems[1].EndTime=2026-11-16 09:12:30\r\nitems[1].Flags[0]=Event\r\n";
        let (port, _, log) = testserver::start_recorded(
            vec![
                ("/cgi-bin/mediaFileFind.cgi?action=factory.create", 200, "result=308137\r\n"),
                ("/cgi-bin/mediaFileFind.cgi?action=findFile*", 200, "OK\r\n"),
                ("/cgi-bin/mediaFileFind.cgi?action=findNextFile*", 200, page),
                ("/cgi-bin/mediaFileFind.cgi?action=close*", 200, "OK\r\n"),
                ("/cgi-bin/mediaFileFind.cgi?action=destroy*", 200, "OK\r\n"),
            ],
            Some("Login to X"),
        )
        .await;
        let http = DeviceHttp::new(
            &DeviceCredentials {
                device_id: 1,
                driver: "dahua".into(),
                host: "127.0.0.1".into(),
                http_port: port,
                rtsp_port: 554,
                use_https: false,
                username: "v".into(),
                password: "p".into(),
                rtsp_transport: "tcp".into(),
            },
            std::time::Duration::from_secs(3),
        )
        .unwrap();
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        let spans = search(&http, 6, t("2026-11-16 00:00:00"), t("2026-11-16 23:59:59")).await.unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!((spans[0].kind.as_str(), spans[1].kind.as_str()), ("timing", "event"));
        let log = log.lock().unwrap();
        let find = log.iter().find(|l| l.contains("action=findFile")).unwrap();
        assert!(find.contains("object=308137&condition.Channel=6&condition.StartTime=2026-11-16%2000:00:00"), "{find}");
        assert!(log.iter().any(|l| l.contains("action=close&object=308137")));
        assert!(log.iter().any(|l| l.contains("action=destroy&object=308137")));
    }

    #[test]
    fn setting_paths_are_encoded() {
        let t = NaiveDateTime::parse_from_str("2026-11-16 18:14:28", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(set_time_path(t), "/cgi-bin/global.cgi?action=setCurrentTime&time=2026-11-16%2018:14:28");
        assert_eq!(
            set_ntp_path("pool.ntp.org", 60),
            "/cgi-bin/configManager.cgi?action=setConfig&NTP.Enable=true&NTP.Address=pool.ntp.org&NTP.Port=123&NTP.UpdatePeriod=60"
        );
        assert!(set_ntp_path("a&b=c", 60).contains("NTP.Address=a%26b%3Dc&"));
    }

    #[test]
    fn invalid_authority_is_a_refused_login() {
        assert!(refused_login("Error\r\nErrorID=0, Detail=Invalid Authority!\r\n"));
        assert!(!refused_login("result=2026-11-17 10:50:39\r\n"));
    }

    #[test]
    fn device_class_reads_class_then_type() {
        assert_eq!(parse_device_class(parse_kv("class=HCVR\r\n")), "HCVR");
        assert_eq!(parse_device_class(parse_kv("type=NVR\r\n")), "NVR");
        assert_eq!(parse_device_class(parse_kv("class=XVR\r\ntype=other\r\n")), "XVR");
        assert_eq!(parse_device_class(parse_kv("Error\r\n")), "");
    }

    #[test]
    fn time_reply_is_parsed() {
        let t = parse_time(&parse_kv("result=2026-11-16 18:14:28\r\n")).unwrap();
        assert_eq!(t.to_string(), "2026-11-16 18:14:28");
        assert!(parse_time(&parse_kv("result=garbage")).is_err());
    }

    #[tokio::test]
    async fn probe_reads_identity_channels_and_clock() {
        let port = testserver::start(
            vec![
                ("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=DH-XVR5216AN-4KL-X\r\n"),
                (
                    "/cgi-bin/magicBox.cgi?action=getSoftwareVersion",
                    200,
                    "version=4.000.001E002.1,build:2019-04-01\r\n",
                ),
                ("/cgi-bin/magicBox.cgi?action=getSerialNo", 200, "sn=9Z0000SIMA00001\r\n"),
                ("/cgi-bin/magicBox.cgi?action=getDeviceClass", 200, "class=HCVR\r\n"),
                ("/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle", 200, TITLES),
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-16 18:14:28\r\n"),
            ],
            Some("Login to 9Z0000SIMA00001"),
        )
        .await;
        let creds = DeviceCredentials {
            device_id: 1,
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        };
        let r = super::super::probe(&creds).await.unwrap();
        assert_eq!(r.identity.model, "DH-XVR5216AN-4KL-X");
        assert_eq!(r.identity.serial_number, "9Z0000SIMA00001");
        assert_eq!(r.identity.device_class, "HCVR");
        assert_eq!(r.identity.manufacturer, "Dahua");
        assert_eq!(r.channels.len(), 4);
        assert!(r.clock_skew_secs.is_some());
    }

    #[test]
    fn camera_states_are_read_per_channel_and_only_empty_slots_count_as_no_camera() {
        let kv = parse_kv(
            "states[0].channel=0\r\nstates[0].connectionState=Connected\r\n\
             states[1].channel=12\r\nstates[1].connectionState=Empty\r\n\
             states[2].channel=13\r\nstates[2].connectionState=Unconnect\r\n\
             states[3].channel=14\r\nstates[3].connectionState=Disable\r\n\
             states[4].channel=15\r\n\
             states[5].connectionState=Empty\r\n\
             states[6].channel=x\r\nstates[6].connectionState=Empty\r\n",
        );
        let states = parse_camera_states(&kv);
        assert_eq!(
            states.iter().map(|(n, s)| (*n, s.as_str())).collect::<Vec<_>>(),
            [(1, "Connected"), (13, "Empty"), (14, "Unconnect"), (15, "Disable")],
            "1-based numbers; entries without a channel or state are dropped"
        );
        assert!(no_camera("Empty") && no_camera("Disable") && no_camera("empty"));
        assert!(!no_camera("Connected") && !no_camera("Unconnect") && !no_camera("Connecting"));
    }

    fn creds(port: u16) -> DeviceCredentials {
        DeviceCredentials {
            device_id: 1,
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        }
    }

    #[tokio::test]
    async fn camera_state_answers_are_told_apart() {
        let state = (CAMERA_STATE_PATH, 200, "states[0].channel=5\r\nstates[0].connectionState=Empty\r\n");
        let (port, _, log) = testserver::start_recorded(vec![state], Some("Login to X")).await;
        let http = DeviceHttp::new(&creds(port), std::time::Duration::from_secs(3)).unwrap();
        let states = camera_states(&http).await.unwrap().unwrap();
        assert_eq!(states.get(&6).map(String::as_str), Some("Empty"));
        // Read-only, and RemoteDevice / getCameraAll (camera passwords) are never asked for.
        let log = log.lock().unwrap().clone();
        assert!(log.iter().all(|r| r.starts_with("GET ")), "{log:?}");
        assert!(!log.iter().any(|r| r.contains("RemoteDevice") || r.contains("getCameraAll")));

        // Not offered (404 or 405): "not known", not an error.
        for status in [404, 405] {
            let routes = if status == 404 { vec![] } else { vec![(CAMERA_STATE_PATH, 405, "")] };
            let port = testserver::start(routes, Some("Login to X")).await;
            let http = DeviceHttp::new(&creds(port), std::time::Duration::from_secs(3)).unwrap();
            assert!(camera_states(&http).await.unwrap().is_none(), "{status}");
        }
        // Refused: told apart, so the caller stops asking.
        let port = testserver::start(
            vec![(CAMERA_STATE_PATH, 200, "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n")],
            Some("Login to X"),
        )
        .await;
        let http = DeviceHttp::new(&creds(port), std::time::Duration::from_secs(3)).unwrap();
        assert!(matches!(camera_states(&http).await, Err(AppError::DeviceAuth)));
    }

    #[tokio::test]
    async fn non_dahua_http_server_is_rejected() {
        let port = testserver::start(vec![], None).await;
        let http = DeviceHttp::new(
            &DeviceCredentials {
                device_id: 1,
                driver: "dahua".into(),
                host: "127.0.0.1".into(),
                http_port: port,
                rtsp_port: 554,
                use_https: false,
                username: String::new(),
                password: String::new(),
                rtsp_transport: "tcp".into(),
            },
            std::time::Duration::from_secs(3),
        )
        .unwrap();
        assert!(matches!(identity(&http).await, Err(AppError::Unsupported(_))));
    }

    #[test]
    fn ptz_code_maps_directions_and_speed() {
        assert_eq!(ptz_code(0.0, 0.0, 0.0), None);
        assert_eq!(ptz_code(0.01, -0.02, 0.0), None);
        assert_eq!(ptz_code(0.1, 0.0, 0.0), Some(("Right", 1)));
        assert_eq!(ptz_code(-0.5, 0.0, 0.0), Some(("Left", 4)));
        assert_eq!(ptz_code(0.0, 1.0, 0.0), Some(("Up", 8)));
        assert_eq!(ptz_code(0.0, -0.9, 0.0), Some(("Down", 8)));
        assert_eq!(ptz_code(0.5, 0.5, 0.0), Some(("RightUp", 4)));
        assert_eq!(ptz_code(-0.5, 0.6, 0.0), Some(("LeftUp", 5)));
        assert_eq!(ptz_code(0.4, -0.4, 0.0), Some(("RightDown", 4)));
        assert_eq!(ptz_code(-0.4, -0.4, 0.0), Some(("LeftDown", 4)));
        // Only one axis above 0.3: not a diagonal.
        assert_eq!(ptz_code(0.8, 0.2, 0.0), Some(("Right", 7)));
        assert_eq!(ptz_code(0.0, 0.0, 0.5), Some(("ZoomTele", 4)));
        assert_eq!(ptz_code(0.0, 0.0, -1.0), Some(("ZoomWide", 8)));
    }

    type PtzLog = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    async fn ptz_http(routes: Vec<(&'static str, u16, &'static str)>) -> (DeviceHttp, PtzLog) {
        let (port, _, log) = testserver::start_recorded(routes, Some("Login to X")).await;
        (DeviceHttp::new(&creds(port), std::time::Duration::from_secs(3)).unwrap(), log)
    }

    /// The movement range a real PTZ head reports (.125 channels 7 and 16).
    const RANGE: &str = "caps.PtzMotionRange.HorizontalAngle[0]=0\r\ncaps.PtzMotionRange.HorizontalAngle[1]=360\r\n\
                         caps.PtzMotionRange.VerticalAngle[0]=-15\r\ncaps.PtzMotionRange.VerticalAngle[1]=90\r\n";

    /// Replies recorded on site, 19 Nov 2026 (shortened to the keys that
    /// differ). A fixed camera behind an NVR answers with the NVR's PTZ
    /// protocol defaults, pan and tilt included, but no movement range.
    const SITE_PTZ: &str = "caps.Focus=true\r\ncaps.Name=DH-SD\r\ncaps.Pan=true\r\ncaps.PanSpeedMax=255\r\n\
                            caps.Preset=true\r\ncaps.PtzMotionRange.HorizontalAngle[0]=0\r\n\
                            caps.PtzMotionRange.HorizontalAngle[1]=360\r\ncaps.PtzMotionRange.VerticalAngle[0]=-15\r\n\
                            caps.PtzMotionRange.VerticalAngle[1]=90\r\ncaps.Tile=true\r\ncaps.Zoom=true\r\n";
    const SITE_FIXED_DEFAULTS: &str = "caps.Focus=false\r\ncaps.Name=DH-SD\r\ncaps.Pan=true\r\ncaps.PanSpeedMax=8\r\n\
                                       caps.Preset=false\r\ncaps.Tile=true\r\ncaps.Zoom=true\r\n";
    const SITE_FIXED_CLAIMS_PRESETS: &str = "caps.Focus=true\r\ncaps.Name=DH-SD\r\ncaps.Pan=true\r\n\
                                             caps.PanSpeedMax=8\r\ncaps.Preset=true\r\ncaps.Tile=true\r\n\
                                             caps.Tour=true\r\ncaps.Zoom=true\r\n";

    #[tokio::test]
    async fn caps_true_false_and_not_available() {
        let p = "/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel=2";
        let reply = |axes: &str, range: bool| format!("{axes}{}", if range { RANGE } else { "" });
        let caps = |body: String| async move {
            let body: &'static str = Box::leak(body.into_boxed_str());
            let (http, _) = ptz_http(vec![(p, 200, body)]).await;
            ptz_caps(&http, 2).await.unwrap()
        };
        let (http, log) = ptz_http(vec![(p, 200, SITE_PTZ)]).await;
        assert!(ptz_caps(&http, 2).await.unwrap());
        assert_eq!(log.lock().unwrap()[0], format!("GET {p}\n"));
        // Pan or tilt (Dahua spells it Tile, newer firmware Tilt), with a movement range.
        assert!(caps(reply("caps.Pan=false\r\ncaps.Tile=true\r\ncaps.Zoom=false\r\n", true)).await);
        assert!(caps(reply("caps.Pan=true\r\ncaps.Tile=false\r\ncaps.Zoom=false\r\n", true)).await);
        assert!(caps(reply("caps.Pan=false\r\ncaps.Tilt=true\r\ncaps.Zoom=false\r\n", true)).await);
        // No movement range: a fixed camera behind an NVR, whatever else it claims.
        assert!(!caps(reply("caps.Pan=true\r\ncaps.Tile=true\r\ncaps.Zoom=true\r\n", false)).await);
        assert!(!caps(SITE_FIXED_DEFAULTS.to_string()).await);
        assert!(!caps(SITE_FIXED_CLAIMS_PRESETS.to_string()).await);
        // Zoom alone (a motorised lens) is not PTZ: the arrows would do nothing.
        assert!(!caps(reply("caps.Pan=false\r\ncaps.Tile=false\r\ncaps.Zoom=true\r\n", true)).await);
        assert!(!caps(reply("caps.Pan=false\r\ncaps.Tilt=false\r\ncaps.Zoom=false\r\n", true)).await);
        let (http, _) = ptz_http(vec![(p, 200, "Error\r\nErrorID=0, Detail=Not supported\r\n")]).await;
        assert!(!ptz_caps(&http, 2).await.unwrap());
        for status in [400, 404, 501] {
            let (http, _) = ptz_http(vec![(p, status, "Error")]).await;
            assert!(!ptz_caps(&http, 2).await.unwrap(), "{status}");
        }
        let (http, _) = ptz_http(vec![(p, 500, "boom")]).await;
        assert!(ptz_caps(&http, 2).await.is_err());
    }

    #[tokio::test]
    async fn start_and_stop_paths() {
        let (http, log) = ptz_http(vec![("/cgi-bin/ptz.cgi*", 200, "OK\r\n")]).await;
        ptz_start(&http, 3, "LeftUp", 5).await.unwrap();
        ptz_start(&http, 3, "Right", 6).await.unwrap();
        ptz_stop(&http, 3, "LeftUp").await.unwrap();
        ptz_goto(&http, 3, 7).await.unwrap();
        ptz_set(&http, 3, 8).await.unwrap();
        ptz_clear(&http, 3, 9).await.unwrap();
        let log = log.lock().unwrap().clone();
        // Each request is logged twice: the digest challenge, then the signed retry.
        let mut paths: Vec<&str> = log.iter().map(|l| l.lines().next().unwrap()).collect();
        paths.dedup();
        assert_eq!(
            paths,
            vec![
                "GET /cgi-bin/ptz.cgi?action=start&channel=3&code=LeftUp&arg1=5&arg2=5&arg3=0",
                "GET /cgi-bin/ptz.cgi?action=start&channel=3&code=Right&arg1=0&arg2=6&arg3=0",
                "GET /cgi-bin/ptz.cgi?action=stop&channel=3&code=LeftUp&arg1=0&arg2=0&arg3=0",
                "GET /cgi-bin/ptz.cgi?action=start&channel=3&code=GotoPreset&arg1=0&arg2=7&arg3=0",
                "GET /cgi-bin/ptz.cgi?action=start&channel=3&code=SetPreset&arg1=0&arg2=8&arg3=0",
                "GET /cgi-bin/ptz.cgi?action=start&channel=3&code=ClearPreset&arg1=0&arg2=9&arg3=0",
            ]
        );
    }

    #[tokio::test]
    async fn presets_parse() {
        let p = "/cgi-bin/ptz.cgi?action=getPresets&channel=1";
        let body = "presets[0].Index=1\r\npresets[0].Name=Door\r\npresets[1].Index=12\r\npresets[1].Name=\r\npresets[2].Index=3\r\n";
        let (http, log) = ptz_http(vec![(p, 200, body)]).await;
        assert_eq!(
            ptz_presets(&http, 1).await.unwrap(),
            vec![(1, "Door".to_string()), (3, String::new()), (12, String::new())]
        );
        assert!(log.lock().unwrap()[0].starts_with(&format!("GET {p}")));
        let (http, _) = ptz_http(vec![(p, 200, "")]).await;
        assert!(ptz_presets(&http, 1).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn position_parses_postion_spelling() {
        let p = "/cgi-bin/ptz.cgi?action=getStatus&channel=1";
        let body = "status.Postion[0]=12.5\r\nstatus.Postion[1]=-3\r\nstatus.Postion[2]=1.0\r\n";
        let (http, log) = ptz_http(vec![(p, 200, body)]).await;
        assert_eq!(ptz_position(&http, 1).await.unwrap(), Some((12.5, -3.0, 1.0)));
        assert!(log.lock().unwrap()[0].starts_with(&format!("GET {p}")));
        let body = "status.Position[0]=1\r\nstatus.Position[1]=2\r\nstatus.Position[2]=3\r\n";
        let (http, _) = ptz_http(vec![(p, 200, body)]).await;
        assert_eq!(ptz_position(&http, 1).await.unwrap(), Some((1.0, 2.0, 3.0)));
        let (http, _) = ptz_http(vec![(p, 200, "status.MoveStatus=Idle\r\n")]).await;
        assert_eq!(ptz_position(&http, 1).await.unwrap(), None);
    }

    #[tokio::test]
    async fn move_absolute_path() {
        let (http, log) = ptz_http(vec![("/cgi-bin/ptz.cgi*", 200, "OK\r\n")]).await;
        ptz_move_absolute(&http, 2, 90.5, -10.0, 4.0).await.unwrap();
        assert_eq!(
            log.lock().unwrap()[0],
            "GET /cgi-bin/ptz.cgi?action=moveAbsolutely&channel=2&arg1=90.5&arg2=-10&arg3=4\n"
        );
    }

    #[tokio::test]
    async fn refused_login_is_device_auth() {
        // Old firmware: HTTP 200 with an Invalid Authority body.
        let body = "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n";
        let (http, _) = ptz_http(vec![("/cgi-bin/ptz.cgi*", 200, body)]).await;
        assert!(matches!(ptz_start(&http, 1, "Up", 3).await, Err(AppError::DeviceAuth)));
        assert!(matches!(ptz_caps(&http, 1).await, Err(AppError::DeviceAuth)));
        assert!(matches!(ptz_presets(&http, 1).await, Err(AppError::DeviceAuth)));
        assert!(matches!(ptz_position(&http, 1).await, Err(AppError::DeviceAuth)));
        // Rejected password (401 after the digest challenge).
        let (port, _, _) = testserver::start_recorded(vec![("/cgi-bin/ptz.cgi*", 200, "OK\r\n")], Some("reject")).await;
        let http = DeviceHttp::new(&creds(port), std::time::Duration::from_secs(3)).unwrap();
        assert!(matches!(ptz_start(&http, 1, "Up", 3).await, Err(AppError::DeviceAuth)));
        assert!(matches!(ptz_caps(&http, 1).await, Err(AppError::DeviceAuth)));
    }
}
