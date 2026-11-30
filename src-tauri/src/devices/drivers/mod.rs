//! Vendor drivers: open HTTP APIs used instead of the manufacturers'
//! closed SDKs (see `AD-ASSETS/Sentravue-Handover.md`, sections 8 and 10).
//!
//! - Dahua recorders and cameras: CGI over HTTP with Digest
//!   (`/cgi-bin/magicBox.cgi`, `configManager.cgi`, `global.cgi`).
//! - Hikvision recorders and cameras: ISAPI over HTTP with Digest.
//!
//! A driver reads the device's identity, its channels (including cameras
//! behind an NVR) and its clock. Live video still uses the RTSP address
//! schemes in `devices::templates`. ONVIF stays available as a fallback
//! for devices whose vendor API does not answer.

pub mod dahua;
pub mod hikvision;
pub mod http;

use std::time::Duration;

use chrono::NaiveDateTime;

use crate::devices::model::ChannelInput;
use crate::devices::repo::DeviceCredentials;
use crate::error::{AppError, AppResult};

/// Identity as reported by the device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub manufacturer: String,
    pub model: String,
    pub firmware: String,
    pub serial_number: String,
    /// Vendor's device class, e.g. Dahua "HCVR" / "NVR", Hikvision "DVR".
    pub device_class: String,
}

/// A video channel found on the device. `number` is 1-based and is the
/// number used in the vendor's RTSP address scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundChannel {
    pub number: i64,
    pub name: String,
}

/// What a probe learned about a device.
#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub identity: DeviceIdentity,
    pub channels: Vec<FoundChannel>,
    /// Device local time minus this computer's local time, in seconds.
    /// `None` when the clock could not be read.
    pub clock_skew_secs: Option<i64>,
}

pub const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// True for drivers implemented in this module.
pub fn supports(driver: &str) -> bool {
    matches!(driver, "dahua" | "hikvision")
}

/// Reads identity, channels and clock through the vendor API.
pub async fn probe(creds: &DeviceCredentials) -> AppResult<ProbeReport> {
    let http = http::DeviceHttp::new(creds, PROBE_TIMEOUT)?;
    let (identity, channels, clock) = match creds.driver.as_str() {
        "dahua" => {
            let identity = dahua::identity(&http).await?;
            let channels = dahua::channels(&http).await?;
            (identity, channels, dahua::clock(&http).await)
        }
        "hikvision" => {
            let identity = hikvision::identity(&http).await?;
            let channels = hikvision::channels(&http).await?;
            (identity, channels, hikvision::clock(&http).await)
        }
        other => return Err(AppError::Unsupported(format!("no vendor driver for '{other}'"))),
    };
    if channels.is_empty() {
        return Err(AppError::Device("the device reported no video channels".into()));
    }
    let clock_skew_secs = match clock {
        Ok(device_time) => Some(skew_secs(device_time, chrono::Local::now().naive_local())),
        Err(e) => {
            tracing::debug!(device_id = creds.device_id, error = %e, "device clock not read");
            None
        }
    };
    Ok(ProbeReport { identity, channels, clock_skew_secs })
}

/// A stretch of recording on the recorder, in the recorder's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordSpan {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    /// Recording type as the device names it ("timing", "event", "motion",
    /// "alarm", "manual"...), lower case; empty when not reported.
    pub kind: String,
}

/// Searches the recorder's storage for channel `n` (the number in the
/// vendor's addressing), in the recorder's clock.
pub async fn search_recordings(
    creds: &DeviceCredentials,
    n: i64,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> AppResult<Vec<RecordSpan>> {
    // A day of hourly files over a slow link can take a while.
    let http = http::DeviceHttp::new(creds, Duration::from_secs(20))?;
    let mut spans = match creds.driver.as_str() {
        "dahua" => dahua::search(&http, n, from, to).await?,
        "hikvision" => hikvision::search(&http, n, from, to).await?,
        other => return Err(AppError::Unsupported(format!("recorder search is not available for '{other}' devices"))),
    };
    spans.sort_by_key(|s| s.start);
    Ok(spans)
}

/// Time allowed for one PTZ command; a camera that does not answer
/// quickly is not worth holding the operator's joystick for.
const PTZ_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn ptz_unavailable(driver: &str) -> AppError {
    match driver {
        "hikvision" => AppError::Unsupported("PTZ through Hikvision recorders is not available yet".into()),
        other => AppError::Unsupported(format!("PTZ is not available for '{other}' devices")),
    }
}

pub async fn ptz_caps(creds: &DeviceCredentials, channel: i64) -> AppResult<bool> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_caps(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel).await,
        other => Err(ptz_unavailable(other)),
    }
}

/// True when the device answered with an HTTP error status (the driver words
/// it "HTTP <status> from device: ..." for reads and "device refused the
/// change (HTTP <status>...)" for commands), as opposed to not being reached
/// (`Timeout`, "could not connect", "HTTP error: <transport>") or refusing
/// the login (`DeviceAuth`).
pub(crate) fn answered_with_status(e: &AppError) -> bool {
    let status_follows = |r: &str| r.starts_with(|c: char| c.is_ascii_digit());
    matches!(e, AppError::Device(m)
        if m.strip_prefix("HTTP ").is_some_and(status_follows)
            || m.strip_prefix("device refused the change (HTTP ").is_some_and(status_follows))
}

/// What a PTZ check of a recorder's channels found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PtzScan {
    /// Channel number -> has a PTZ head, for each channel that was asked.
    pub marks: std::collections::BTreeMap<i64, bool>,
    /// Every channel with a camera was checked.
    pub complete: bool,
    /// The device refused the login; nothing more was asked.
    pub refused: bool,
}

/// Asks each channel (`number`, `has_camera`) whether it has a PTZ head, one
/// after another. Channels with no camera get no request. A refused login
/// stops the scan (`refused`). A device that cannot be reached (time-out,
/// connection or transport error) stops it too, so it is not asked again and
/// again; marks so far are kept and the scan is not `complete`. A device that
/// answered with an HTTP error status counts as "answered, not PTZ" for that
/// channel and the scan goes on.
pub async fn ptz_scan(creds: &DeviceCredentials, channels: &[(i64, bool)]) -> PtzScan {
    let mut scan = PtzScan::default();
    for &(number, has_camera) in channels {
        if !has_camera {
            continue;
        }
        match ptz_caps(creds, number).await {
            Ok(ptz) => {
                scan.marks.insert(number, ptz);
            }
            Err(AppError::DeviceAuth) => {
                scan.refused = true;
                return scan;
            }
            Err(e) if answered_with_status(&e) => {
                scan.marks.insert(number, false);
            }
            Err(e) => {
                tracing::info!(channel = number, error = %e, "PTZ check stopped; marks so far kept");
                return scan;
            }
        }
    }
    scan.complete = true;
    scan
}

pub async fn ptz_start(creds: &DeviceCredentials, channel: i64, code: &str, speed: u8) -> AppResult<()> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_start(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel, code, speed).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_stop(creds: &DeviceCredentials, channel: i64, code: &str) -> AppResult<()> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_stop(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel, code).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_presets(creds: &DeviceCredentials, channel: i64) -> AppResult<Vec<(u16, String)>> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_presets(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_goto(creds: &DeviceCredentials, channel: i64, n: u16) -> AppResult<()> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_goto(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel, n).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_set(creds: &DeviceCredentials, channel: i64, n: u16) -> AppResult<()> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_set(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel, n).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_clear(creds: &DeviceCredentials, channel: i64, n: u16) -> AppResult<()> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_clear(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel, n).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_position(creds: &DeviceCredentials, channel: i64) -> AppResult<Option<(f64, f64, f64)>> {
    match creds.driver.as_str() {
        "dahua" => dahua::ptz_position(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel).await,
        other => Err(ptz_unavailable(other)),
    }
}

pub async fn ptz_move_absolute(
    creds: &DeviceCredentials,
    channel: i64,
    pan: f64,
    tilt: f64,
    zoom: f64,
) -> AppResult<()> {
    match creds.driver.as_str() {
        "dahua" => {
            dahua::ptz_move_absolute(&http::DeviceHttp::new(creds, PTZ_TIMEOUT)?, channel, pan, tilt, zoom).await
        }
        other => Err(ptz_unavailable(other)),
    }
}

/// Health of one disk as the recorder reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskState {
    /// Working (also idle or sleeping disks).
    Ok,
    /// Failed, missing from its bay, S.M.A.R.T. failure or similar.
    Error,
    /// Present but not formatted for recording.
    Unformatted,
    /// Being formatted or repaired: neither healthy nor failed.
    Busy,
    /// A status this code does not recognise.
    Unknown,
}

/// One disk (or network storage) of a recorder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiskInfo {
    pub name: String,
    pub state: DiskState,
    /// The status text as the device sent it, for the operator.
    pub raw_state: String,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

/// What a recorder says about its storage.
///
/// The requests and reply formats come from the vendors' published APIs
/// and have NOT been run against the site's recorders yet, so parsing is
/// tolerant: a missing field leaves a value unknown rather than failing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageStatus {
    pub disks: Vec<DiskInfo>,
    /// Whether the recorder overwrites the oldest footage when full;
    /// `None` when the device did not say.
    pub overwrite: Option<bool>,
    /// False when the reply did not look like a storage report at all, so
    /// an empty `disks` must not be read as "no disk".
    pub recognised: bool,
}

/// Reads the recorder's disk list and health through the vendor API.
pub async fn storage_status(creds: &DeviceCredentials) -> AppResult<StorageStatus> {
    let http = http::DeviceHttp::new(creds, PROBE_TIMEOUT)?;
    match creds.driver.as_str() {
        "dahua" => dahua::storage(&http).await,
        "hikvision" => hikvision::storage(&http).await,
        other => Err(AppError::Unsupported(format!("disk status is not available for '{other}' devices"))),
    }
}

/// Short timeout for routine health checks.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Routine health check: one authenticated request that also reads the
/// clock. Returns the skew in seconds (`None` when the device does not
/// report its time but did accept the login).
pub async fn check(creds: &DeviceCredentials) -> AppResult<Option<i64>> {
    let http = http::DeviceHttp::new(creds, CHECK_TIMEOUT)?;
    let clock = match creds.driver.as_str() {
        "dahua" => dahua::clock(&http).await,
        "hikvision" => match hikvision::clock(&http).await {
            // Time not offered: device information proves the login works.
            Err(AppError::Unsupported(_)) => return hikvision::identity(&http).await.map(|_| None),
            other => other,
        },
        other => return Err(AppError::Unsupported(format!("no vendor driver for '{other}'"))),
    }?;
    Ok(Some(skew_secs(clock, chrono::Local::now().naive_local())))
}

/// Which channels have no camera behind them, by channel number, as the
/// recorder reports it (Dahua `getCameraState`, one read-only request).
/// `Ok(None)` when the driver or the recorder does not offer this.
pub async fn empty_slots(creds: &DeviceCredentials) -> AppResult<Option<std::collections::BTreeMap<i64, bool>>> {
    if creds.driver != "dahua" {
        return Ok(None);
    }
    let http = http::DeviceHttp::new(creds, CHECK_TIMEOUT)?;
    Ok(dahua::camera_states(&http)
        .await?
        .map(|states| states.into_iter().map(|(n, s)| (n, dahua::no_camera(&s))).collect()))
}

/// Recognises the kind of device at an address without logging in, so
/// detection never counts as a failed login. Dahua answers its CGI with
/// `401` and the realm "Login to <serial>"; Hikvision answers `/ISAPI/`
/// with `401`; anything that offers ONVIF's device service is ONVIF;
/// otherwise the device is treated as a plain RTSP source. `None` when
/// nothing answers on the HTTP port.
pub async fn detect_driver(host: &str, http_port: u16, use_https: bool) -> Option<&'static str> {
    let http = crate::devices::onvif::soap::http_client(use_https, Duration::from_secs(4)).ok()?;
    let scheme = if use_https { "https" } else { "http" };
    let base = format!("{scheme}://{}:{http_port}", crate::devices::model::url_host(host));
    let get = |path: &'static str| {
        let req = http.get(format!("{base}{path}"));
        async move { req.send().await.ok() }
    };
    let challenge = |r: &reqwest::Response| {
        r.headers()
            .get_all("www-authenticate")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(|v| v.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let dahua = get("/cgi-bin/magicBox.cgi?action=getDeviceType").await?;
    // "Device_CGI": very old Dahua HCVR firmware (Basic login; .63 on 17 Nov 2026).
    if dahua.status() == reqwest::StatusCode::UNAUTHORIZED
        && (challenge(&dahua).contains("login to") || challenge(&dahua).contains("device_cgi"))
    {
        return Some("dahua");
    }
    if let Some(r) = get("/ISAPI/System/deviceInfo").await {
        if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Some("hikvision");
        }
    }
    // A Dahua device whose realm is worded differently still has the CGI.
    if dahua.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Some("dahua");
    }
    if let Some(r) = get("/onvif/device_service").await {
        if r.status() != reqwest::StatusCode::NOT_FOUND {
            return Some("onvif");
        }
    }
    Some("rtsp")
}

/// Device kind from a Hikvision model name. Hikvision's own `deviceType`
/// is unreliable on these DVRs (the site's DS-7A08HQHI-K1 reports "IPC").
pub fn hikvision_kind_from_model(model: &str) -> Option<&'static str> {
    let m = model.trim().to_ascii_uppercase();
    if m.starts_with("DS-2C") || m.starts_with("DS-2D") || m.starts_with("DS-2X") {
        Some("ip_camera")
    } else if ["HQHI", "HUHI", "HGHI", "HTHI", "HQHR", "HUHR"].iter().any(|t| m.contains(t)) {
        Some("dvr")
    } else if m.contains("NI-") || m.contains("NXI") || m.contains("NI/") || m.ends_with("NI") {
        Some("nvr")
    } else if m.starts_with("DS-7") || m.starts_with("DS-9") || m.starts_with("IDS-7") || m.starts_with("IDS-9") {
        // Recorders without a recognised suffix: most of these are DVRs.
        Some("dvr")
    } else {
        None
    }
}

/// Tries one user name and password with a single request. `Ok(true)`:
/// accepted. `Ok(false)`: rejected, and the device has counted one failed
/// login. `Err`: the device could not be asked (unreachable, timed out).
pub async fn verify_login(creds: &DeviceCredentials, timeout: Duration) -> AppResult<bool> {
    let path = match creds.driver.as_str() {
        "dahua" => "/cgi-bin/magicBox.cgi?action=getDeviceType",
        "hikvision" => "/ISAPI/System/deviceInfo",
        other => return Err(AppError::Unsupported(format!("no vendor driver for '{other}'"))),
    };
    match http::DeviceHttp::new(creds, timeout)?.get(path).await {
        // Any answer after the Digest handshake means the login was accepted.
        Ok(_) => Ok(true),
        Err(AppError::DeviceAuth) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Sets the device clock to this computer's local time.
pub async fn set_time(creds: &DeviceCredentials) -> AppResult<()> {
    let http = http::DeviceHttp::new(creds, PROBE_TIMEOUT)?;
    let now = chrono::Local::now().naive_local();
    match creds.driver.as_str() {
        "dahua" => dahua::set_time(&http, now).await,
        "hikvision" => hikvision::set_time(&http, now).await,
        other => Err(AppError::Unsupported(format!("setting the time is not available for '{other}' devices"))),
    }
}

/// Renames channel `number` on the device itself.
pub async fn rename_channel(creds: &DeviceCredentials, number: i64, name: &str) -> AppResult<()> {
    let http = http::DeviceHttp::new(creds, PROBE_TIMEOUT)?;
    match creds.driver.as_str() {
        "dahua" => dahua::rename_channel(&http, number, name).await,
        "hikvision" => hikvision::rename_channel(&http, number, name).await,
        other => Err(AppError::Unsupported(format!("renaming on the device is not available for '{other}' devices"))),
    }
}

/// Turns on NTP against `server`.
pub async fn set_ntp(creds: &DeviceCredentials, server: &str, interval_minutes: u32) -> AppResult<()> {
    let http = http::DeviceHttp::new(creds, PROBE_TIMEOUT)?;
    match creds.driver.as_str() {
        "dahua" => dahua::set_ntp(&http, server, interval_minutes).await,
        "hikvision" => hikvision::set_ntp(&http, server, interval_minutes).await,
        other => Err(AppError::Unsupported(format!("NTP settings are not available for '{other}' devices"))),
    }
}

/// Device local time minus PC local time. Both are wall-clock times in
/// their own zone; the site runs one zone (IST), so a difference is drift.
pub fn skew_secs(device: NaiveDateTime, pc: NaiveDateTime) -> i64 {
    (device - pc).num_seconds()
}

/// Channel records for the inventory, with stream addresses from the
/// vendor's RTSP scheme. Names are the device's own channel titles.
pub fn channel_inputs(creds: &DeviceCredentials, found: &[FoundChannel]) -> Vec<ChannelInput> {
    found
        .iter()
        .filter_map(|c| {
            let (main, sub) =
                crate::devices::templates::stream_urls(&creds.driver, &creds.host, creds.rtsp_port, c.number)?;
            Some(ChannelInput {
                channel_number: c.number,
                name: if c.name.trim().is_empty() { format!("Channel {:02}", c.number) } else { c.name.clone() },
                enabled: true,
                main_stream_url: main,
                sub_stream_url: sub,
                ..Default::default()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skew_is_device_minus_pc() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        // Hikvision .227 on 16 Nov: 13:45 when the PC read about 17:32.
        assert_eq!(skew_secs(t("2026-11-16 13:45:00"), t("2026-11-16 17:32:00")), -(3 * 3600 + 47 * 60));
        assert_eq!(skew_secs(t("2026-11-16 18:16:51"), t("2026-11-16 18:14:28")), 143);
    }

    #[test]
    fn answered_with_status_tells_answers_from_unreached_and_refused() {
        let dev = |m: &str| AppError::Device(m.into());
        assert!(answered_with_status(&dev("HTTP 500 from device: boom")));
        assert!(answered_with_status(&dev("device refused the change (HTTP 500): Error")));
        assert!(answered_with_status(&dev("device refused the change (HTTP 200): Error")));
        assert!(!answered_with_status(&dev("HTTP error: connection closed before message completed")));
        assert!(!answered_with_status(&dev("could not connect to 127.0.0.1:1")));
        assert!(!answered_with_status(&AppError::DeviceAuth));
        assert!(!answered_with_status(&AppError::Timeout("device".into())));
    }

    #[test]
    fn channel_inputs_use_vendor_scheme_and_default_names() {
        let creds = DeviceCredentials {
            device_id: 1,
            driver: "dahua".into(),
            host: "192.0.2.68".into(),
            http_port: 80,
            rtsp_port: 554,
            use_https: false,
            username: String::new(),
            password: String::new(),
            rtsp_transport: "tcp".into(),
        };
        let found = vec![
            FoundChannel { number: 1, name: "  ".into() },
            FoundChannel { number: 6, name: "MB Reception".into() },
        ];
        let inputs = channel_inputs(&creds, &found);
        assert_eq!(inputs[0].name, "Channel 01");
        assert_eq!(inputs[1].name, "MB Reception");
        assert_eq!(inputs[1].main_stream_url, "rtsp://192.0.2.68:554/cam/realmonitor?channel=6&subtype=0");
        assert_eq!(inputs[1].sub_stream_url, "rtsp://192.0.2.68:554/cam/realmonitor?channel=6&subtype=1");
    }
}
