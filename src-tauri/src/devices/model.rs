//! Device inventory types and input validation.

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

pub const KINDS: &[&str] = &["ip_camera", "nvr", "dvr", "hybrid_dvr"];
pub const DRIVERS: &[&str] = &["onvif", "rtsp", "dahua", "hikvision"];
pub const GROUP_KINDS: &[&str] = &["site", "building", "floor", "department", "custom"];

/// A device as shown to the UI. Never contains the password.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub driver: String,
    pub manufacturer: String,
    pub model: String,
    pub firmware: String,
    pub serial_number: String,
    pub host: String,
    pub http_port: i64,
    pub rtsp_port: i64,
    pub use_https: bool,
    pub username: String,
    pub has_password: bool,
    pub rtsp_transport: String,
    pub group_id: Option<i64>,
    pub enabled: bool,
    pub status: String,
    pub status_detail: String,
    pub last_seen_at: Option<String>,
    pub notes: String,
    pub channel_count: i64,
    /// Device clock minus this computer's, in seconds, at `clock_checked_at`.
    pub clock_skew_secs: Option<i64>,
    pub clock_checked_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceInput {
    pub name: String,
    pub kind: String,
    pub driver: String,
    pub host: String,
    #[serde(default = "default_http_port")]
    pub http_port: i64,
    #[serde(default = "default_rtsp_port")]
    pub rtsp_port: i64,
    #[serde(default)]
    pub use_https: bool,
    #[serde(default)]
    pub username: String,
    /// `None` keeps the stored password on update; `Some("")` clears it.
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "default_transport")]
    pub rtsp_transport: String,
    #[serde(default)]
    pub group_id: Option<i64>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub manufacturer: String,
    #[serde(default)]
    pub model: String,
}

fn default_http_port() -> i64 {
    80
}
fn default_rtsp_port() -> i64 {
    554
}
fn default_transport() -> String {
    "tcp".into()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Channel {
    pub id: i64,
    pub device_id: i64,
    pub channel_number: i64,
    pub name: String,
    pub enabled: bool,
    pub main_stream_url: String,
    pub sub_stream_url: String,
    pub onvif_main_token: String,
    pub onvif_sub_token: String,
    pub ptz_capable: bool,
    /// The user's own PTZ mark: `Some` overrides what detection finds,
    /// `None` leaves the mark to detection.
    pub ptz_manual: Option<bool>,
    pub codec: String,
    pub width: i64,
    pub height: i64,
    pub status: String,
    /// The camera's own place, independent of its recorder's group.
    pub group_id: Option<i64>,
    /// The recorder reports no camera behind this channel (an empty slot
    /// that keeps its title). Set by imports and the health pass only.
    pub no_camera: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChannelInput {
    pub channel_number: i64,
    pub name: String,
    #[serde(default = "default_true")]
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
    /// What a PTZ check found. `None`: not checked, so a sync keeps the
    /// stored `ptz_capable` mark.
    #[serde(default)]
    pub ptz_detected: Option<bool>,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub width: i64,
    #[serde(default)]
    pub height: i64,
    /// Place of the camera. Absent: keep the stored place (so callers that
    /// do not know about places never clear it); `null`: not placed.
    #[serde(default, deserialize_with = "present")]
    pub group_id: Option<Option<i64>>,
}

/// Distinguishes an absent field (outer `None`) from `null` (`Some(None)`).
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<i64>>, D::Error> {
    <Option<i64> as serde::Deserialize>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct DeviceGroup {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub kind: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GroupInput {
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<i64>,
    #[serde(default = "default_group_kind")]
    pub kind: String,
    #[serde(default)]
    pub sort_order: i64,
}

fn default_group_kind() -> String {
    "custom".into()
}

fn check_len(field: &str, value: &str, max: usize) -> AppResult<()> {
    if value.chars().count() > max {
        return Err(AppError::invalid(format!("{field} is too long (max {max} characters)")));
    }
    Ok(())
}

fn check_port(field: &str, port: i64) -> AppResult<()> {
    if !(1..=65535).contains(&port) {
        return Err(AppError::invalid(format!("{field} must be between 1 and 65535")));
    }
    Ok(())
}

/// Accepts an IPv4/IPv6 literal or a DNS host name. Rejects anything that
/// could change the meaning of a URL built from it (scheme, path, userinfo,
/// port, whitespace).
pub fn validate_host(host: &str) -> AppResult<String> {
    let host = host.trim();
    if host.is_empty() {
        return Err(AppError::invalid("host is required"));
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(host.to_string());
    }
    let valid_label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if host.len() > 253 || !host.split('.').all(valid_label) {
        return Err(AppError::invalid("host must be an IP address or host name, without scheme, port or path"));
    }
    Ok(host.to_ascii_lowercase())
}

/// Formats a host for use inside a URL (brackets around IPv6 literals).
pub fn url_host(host: &str) -> String {
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(_)) => format!("[{host}]"),
        _ => host.to_string(),
    }
}

/// Validates a stream URL. Credentials are stored on the device (protected
/// by DPAPI) and must not be embedded in URLs, which are stored in plain
/// text and shown in the UI and logs.
pub fn validate_stream_url(field: &str, raw: &str) -> AppResult<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    check_len(field, raw, 2048)?;
    let url = url::Url::parse(raw).map_err(|_| AppError::invalid(format!("{field} is not a valid URL")))?;
    if !matches!(url.scheme(), "rtsp" | "rtsps") {
        return Err(AppError::invalid(format!("{field} must use rtsp:// or rtsps://")));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::invalid(format!(
            "{field} must not contain a username or password; set them on the device instead"
        )));
    }
    if url.host_str().is_none() {
        return Err(AppError::invalid(format!("{field} has no host")));
    }
    Ok(url.to_string())
}

/// True when `a` and `b` name the same host (case-insensitive names; IP
/// addresses compared as addresses, so `::1` and `[0:0::1]` match). A stored
/// device password is only ever sent to the device's own host (audit lead
/// devices:stored-credential-not-bound-to-destination-host).
pub fn same_host(a: &str, b: &str) -> bool {
    let norm = |h: &str| h.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    let (a, b) = (norm(a), norm(b));
    match (a.parse::<std::net::IpAddr>(), b.parse::<std::net::IpAddr>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => !a.is_empty() && a == b,
    }
}

/// True when the URL's host is `host` (see [`same_host`]).
pub fn url_host_is(url: &str, host: &str) -> bool {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| same_host(h, host))).unwrap_or(false)
}

impl DeviceInput {
    pub fn validate(&mut self) -> AppResult<()> {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            return Err(AppError::invalid("device name is required"));
        }
        check_len("name", &self.name, 128)?;
        if !KINDS.contains(&self.kind.as_str()) {
            return Err(AppError::invalid("unknown device kind"));
        }
        if !DRIVERS.contains(&self.driver.as_str()) {
            return Err(AppError::invalid("unknown device driver"));
        }
        self.host = validate_host(&self.host)?;
        check_port("HTTP port", self.http_port)?;
        check_port("RTSP port", self.rtsp_port)?;
        if !matches!(self.rtsp_transport.as_str(), "tcp" | "udp") {
            return Err(AppError::invalid("RTSP transport must be tcp or udp"));
        }
        self.username = self.username.trim().to_string();
        check_len("username", &self.username, 128)?;
        if let Some(p) = &self.password {
            check_len("password", p, 256)?;
        }
        check_len("notes", &self.notes, 2000)?;
        check_len("manufacturer", &self.manufacturer, 128)?;
        check_len("model", &self.model, 128)?;
        Ok(())
    }
}

impl ChannelInput {
    pub fn validate(&mut self) -> AppResult<()> {
        if !(1..=100_000).contains(&self.channel_number) {
            return Err(AppError::invalid("channel number must be a positive integer"));
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            self.name = format!("Channel {:02}", self.channel_number);
        }
        check_len("channel name", &self.name, 128)?;
        self.main_stream_url = validate_stream_url("main stream URL", &self.main_stream_url)?;
        self.sub_stream_url = validate_stream_url("sub stream URL", &self.sub_stream_url)?;
        check_len("ONVIF token", &self.onvif_main_token, 256)?;
        check_len("ONVIF token", &self.onvif_sub_token, 256)?;
        check_len("codec", &self.codec, 32)?;
        Ok(())
    }
}

impl GroupInput {
    pub fn validate(&mut self) -> AppResult<()> {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            return Err(AppError::invalid("group name is required"));
        }
        check_len("group name", &self.name, 128)?;
        if !GROUP_KINDS.contains(&self.kind.as_str()) {
            return Err(AppError::invalid("unknown group kind"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_validation() {
        assert_eq!(validate_host(" 192.168.1.10 ").unwrap(), "192.168.1.10");
        assert_eq!(validate_host("NVR-01.Campus.local").unwrap(), "nvr-01.campus.local");
        assert!(validate_host("fe80::1").is_ok());
        for bad in [
            "",
            "http://192.168.1.10",
            "192.168.1.10:554",
            "192.168.1.10/path",
            "user@host",
            "host name",
            "host;rm -rf",
            "-bad.example",
            "a..b",
        ] {
            assert!(validate_host(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn stream_url_validation() {
        assert_eq!(validate_stream_url("u", "").unwrap(), "");
        assert!(validate_stream_url("u", "rtsp://192.0.2.1:554/stream1").is_ok());
        assert!(validate_stream_url("u", "rtsp://admin:pw@192.0.2.1/stream1").is_err());
        assert!(validate_stream_url("u", "rtsp://admin@192.0.2.1/stream1").is_err());
        assert!(validate_stream_url("u", "http://192.0.2.1/stream1").is_err());
        assert!(validate_stream_url("u", "file:///c:/windows/system32").is_err());
        assert!(validate_stream_url("u", "not a url").is_err());
    }

    #[test]
    fn ipv6_url_host_is_bracketed() {
        assert_eq!(url_host("fe80::1"), "[fe80::1]");
        assert_eq!(url_host("192.0.2.1"), "192.0.2.1");
        assert_eq!(url_host("cam.local"), "cam.local");
    }
}
