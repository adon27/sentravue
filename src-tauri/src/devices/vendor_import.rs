//! Reads device lists exported by the vendor clients this site uses:
//!
//! - SmartPSS / KVMS Pro: Device Manager → Export, `<DeviceManager
//!   version="2.0">` with one `<Device name domain port username password
//!   protocol connect/>` per recorder.
//! - iVMS-4200: the batch-import CSV, columns `Device Type, Name, IP
//!   Address, Port No., Serial No., User Name, Password, TLS`.
//!
//! Passwords are never taken from these files. SmartPSS encrypts them with
//! Dahua's key and iVMS leaves them blank, so the operator enters one
//! password for the batch (with per-device overrides). The local SmartPSS
//! software recorder (PC-NVR, 127.0.0.1) is skipped.

use crate::devices::onvif::xml;
use crate::error::{AppError, AppResult};

/// Largest export accepted, far above a 64-device SmartPSS list.
pub const MAX_IMPORT_BYTES: usize = 1024 * 1024;
pub const MAX_IMPORT_DEVICES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorDevice {
    pub name: String,
    pub host: String,
    pub driver: &'static str,
    pub kind: &'static str,
    pub username: String,
    pub serial_number: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub devices: Vec<VendorDevice>,
    /// Entries left out, with the reason, for the import report.
    pub skipped: Vec<String>,
}

fn is_local(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.starts_with("127.") || h == "::1"
}

/// Rejects hosts that are not a plain address or name, so a crafted file
/// cannot smuggle a path, credentials or a scheme into device URLs.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

pub fn parse_smartpss_xml(text: &str) -> AppResult<Parsed> {
    if text.len() > MAX_IMPORT_BYTES {
        return Err(AppError::invalid("the file is too large for a device list"));
    }
    let root = xml::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|_| AppError::invalid("this is not a SmartPSS device export (XML could not be read)"))?;
    if root.name != "DeviceManager" {
        return Err(AppError::invalid("this is not a SmartPSS device export (no DeviceManager element)"));
    }
    let mut out = Parsed::default();
    for el in root.children_named("Device") {
        let host = el.attr("domain").unwrap_or_default().trim().to_string();
        let name = el.attr("name").unwrap_or_default().trim().to_string();
        let label = if name.is_empty() { host.clone() } else { name.clone() };
        if is_local(&host) {
            out.skipped.push(format!("{label}: SmartPSS's own PC-NVR on this computer"));
            continue;
        }
        if !valid_host(&host) {
            out.skipped.push(format!("{label}: address '{host}' is not valid"));
            continue;
        }
        // protocol="1" is Dahua's private protocol; other values are ONVIF
        // or third-party adaptors, added here as ONVIF devices.
        let dahua = el.attr("protocol").map(str::trim).unwrap_or("1") == "1";
        out.devices.push(VendorDevice {
            name: if name.is_empty() { host.clone() } else { name },
            host,
            driver: if dahua { "dahua" } else { "onvif" },
            kind: "nvr",
            username: el.attr("username").unwrap_or_default().trim().to_string(),
            serial_number: String::new(),
        });
    }
    finish(out)
}

/// Splits one CSV line, honouring double quotes.
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

pub fn parse_ivms_csv(text: &str) -> AppResult<Parsed> {
    if text.len() > MAX_IMPORT_BYTES {
        return Err(AppError::invalid("the file is too large for a device list"));
    }
    let mut lines = text.trim_start_matches('\u{feff}').lines().filter(|l| !l.trim().is_empty());
    let header = csv_fields(lines.next().unwrap_or_default());
    let col = |prefix: &str| header.iter().position(|h| h.to_ascii_lowercase().starts_with(prefix));
    let (Some(c_name), Some(c_ip)) = (col("name"), col("ip address")) else {
        return Err(AppError::invalid("this is not an iVMS-4200 device list (Name and IP Address columns missing)"));
    };
    let (c_serial, c_user) = (col("serial"), col("user name"));
    let mut out = Parsed::default();
    for (i, line) in lines.enumerate() {
        let f = csv_fields(line);
        let get = |c: Option<usize>| c.and_then(|c| f.get(c)).cloned().unwrap_or_default();
        let host = get(Some(c_ip));
        let name = get(Some(c_name));
        let label = if name.is_empty() { format!("row {}", i + 2) } else { name.clone() };
        if !valid_host(&host) || is_local(&host) {
            out.skipped.push(format!("{label}: address '{host}' is not valid"));
            continue;
        }
        out.devices.push(VendorDevice {
            name: if name.is_empty() { host.clone() } else { name },
            host,
            driver: "hikvision",
            // "Encoding Device" covers DVRs and NVRs; the probe refines it.
            kind: "dvr",
            username: get(c_user),
            serial_number: get(c_serial),
        });
    }
    finish(out)
}

/// Detects the format from the content.
pub fn parse_any(text: &str) -> AppResult<Parsed> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with('<') {
        parse_smartpss_xml(text)
    } else {
        parse_ivms_csv(text)
    }
}

fn finish(mut p: Parsed) -> AppResult<Parsed> {
    // Same address twice in one file: keep the first.
    let mut seen = std::collections::HashSet::new();
    p.devices.retain(|d| {
        let fresh = seen.insert(d.host.to_ascii_lowercase());
        if !fresh {
            p.skipped.push(format!("{}: listed more than once", d.host));
        }
        fresh
    });
    if p.devices.len() > MAX_IMPORT_DEVICES {
        return Err(AppError::invalid(format!("at most {MAX_IMPORT_DEVICES} devices can be imported at once")));
    }
    Ok(p)
}

/// Device kind from a Dahua model name (`magicBox getDeviceType`), for when
/// the device class is missing or unknown. "DH-XVR5108HS" and "DH-XVR4B16"
/// are hybrid DVRs; "DHI-NVR4216-4KS2/L" and "NVR4X-4KS2" are NVRs.
pub fn dahua_kind_from_model(model: &str) -> Option<&'static str> {
    let m = model.trim().to_ascii_uppercase();
    if m.is_empty() {
        None
    } else if m.contains("XVR") || m.contains("HCVR") {
        Some("hybrid_dvr")
    } else if m.contains("NVR") && !m.contains("PC-NVR") && !m.contains("PCNVR") {
        Some("nvr")
    } else if m.starts_with("DH-IPC") || m.starts_with("IPC") || m.starts_with("DH-SD") || m.starts_with("SD") {
        Some("ip_camera")
    } else if m.contains("DVR") {
        Some("dvr")
    } else {
        None
    }
}

/// Device kind from a Dahua device class (`magicBox getDeviceClass`).
pub fn dahua_kind(class: &str) -> Option<&'static str> {
    let c = class.trim().to_ascii_uppercase();
    if c.is_empty() {
        None
    } else if c.contains("NVR") && !c.contains("PCNVR") {
        Some("nvr")
    } else if c.starts_with("IPC") || c == "SD" {
        Some("ip_camera")
    } else if c.contains("HCVR") || c.contains("XVR") {
        Some("hybrid_dvr")
    } else if c.contains("DVR") {
        Some("dvr")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shape of the site's SmartPSS export; passwords replaced.
    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<DeviceManager version="2.0">
	<Device name="192.0.2.230" domain="192.0.2.230" port="37777" username="admin" password="AAAA" protocol="1" connect="0" />
	<Device name="Entrance NVR" domain="192.0.2.68" port="37777" username="viewer" password="BBBB" protocol="1" connect="0" />
	<Device name="PC-NVR" domain="127.0.0.1" port="37777" username="admin" password="CCCC" protocol="1" connect="0" />
	<Device name="dup" domain="192.0.2.68" port="37777" username="admin" password="DDDD" protocol="1" connect="0" />
	<Device name="bad" domain="evil/../x" port="37777" username="admin" password="" protocol="1" connect="0" />
</DeviceManager>"#;

    const CSV: &str = "\u{feff}Device Type,Name,IP Address,Port No.,Serial No.,User Name (Fill in if Needed),Password (Fill in if Needed),TLS\r\n\
        Encoding Device,192.0.2.228,192.0.2.228,8000,DS-7A08HQHI-K10820240101AAAAA00000001WCVU,,,0\r\n\
        Encoding Device,\"Hostel, Block A\",192.0.2.227,8000,DS-7A08HQHI-K10820240101AAAAA00000002WCVU,viewer,,0\r\n";

    #[test]
    fn smartpss_export_is_read_without_passwords() {
        let p = parse_smartpss_xml(XML).unwrap();
        let hosts: Vec<&str> = p.devices.iter().map(|d| d.host.as_str()).collect();
        assert_eq!(hosts, ["192.0.2.230", "192.0.2.68"]);
        assert_eq!(p.devices[1].name, "Entrance NVR");
        assert_eq!((p.devices[1].driver, p.devices[1].username.as_str()), ("dahua", "viewer"));
        assert_eq!(p.skipped.len(), 3, "{:?}", p.skipped);
        assert!(p.skipped.iter().any(|s| s.contains("PC-NVR")));
        // Nothing from the password attributes is kept.
        assert!(!format!("{p:?}").contains("AAAA") && !format!("{p:?}").contains("BBBB"));
    }

    #[test]
    fn ivms_csv_is_read_with_quotes_and_bom() {
        let p = parse_ivms_csv(CSV).unwrap();
        assert_eq!(p.devices.len(), 2);
        assert_eq!(p.devices[0].serial_number, "DS-7A08HQHI-K10820240101AAAAA00000001WCVU");
        assert_eq!(p.devices[1].name, "Hostel, Block A");
        assert_eq!((p.devices[1].driver, p.devices[1].username.as_str()), ("hikvision", "viewer"));
    }

    #[test]
    fn format_is_detected_and_junk_rejected() {
        assert_eq!(parse_any(XML).unwrap().devices.len(), 2);
        assert_eq!(parse_any(CSV).unwrap().devices.len(), 2);
        assert!(parse_any("<html><body>hi</body></html>").is_err());
        assert!(parse_any("a,b,c\n1,2,3").is_err());
    }

    #[test]
    fn dahua_classes_map_to_kinds() {
        assert_eq!(dahua_kind("NVR"), Some("nvr"));
        assert_eq!(dahua_kind("HCVR"), Some("hybrid_dvr"));
        assert_eq!(dahua_kind("XVR"), Some("hybrid_dvr"));
        assert_eq!(dahua_kind("DVR"), Some("dvr"));
        assert_eq!(dahua_kind("IPC"), Some("ip_camera"));
        assert_eq!(dahua_kind(""), None);
        // Models seen on site, 17 Nov 2026.
        assert_eq!(dahua_kind_from_model("DH-XVR5108HS"), Some("hybrid_dvr"));
        assert_eq!(dahua_kind_from_model("DH-XVR4B16"), Some("hybrid_dvr"));
        assert_eq!(dahua_kind_from_model("XVR"), Some("hybrid_dvr"));
        assert_eq!(dahua_kind_from_model("HCVR"), Some("hybrid_dvr"));
        assert_eq!(dahua_kind_from_model("DHI-NVR4216-4KS2/L"), Some("nvr"));
        assert_eq!(dahua_kind_from_model("NVR4X-4KS2"), Some("nvr"));
        assert_eq!(dahua_kind_from_model("PC-NVR-V3.0"), None);
        assert_eq!(dahua_kind_from_model("DH-IPC-HFW2431S"), Some("ip_camera"));
        assert_eq!(dahua_kind_from_model(""), None);
    }

    /// Reads the real exports in AD-ASSETS when present (they are not in
    /// the repository). Only counts are checked; nothing is printed.
    #[test]
    fn site_exports_parse_when_available() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../AD-ASSETS");
        if let Ok(text) = std::fs::read_to_string(dir.join("device_smartpss_list.xml")) {
            let p = parse_smartpss_xml(&text).unwrap();
            assert_eq!(p.devices.len(), 25, "25 Dahua recorders; the PC-NVR is skipped");
            assert!(p.devices.iter().all(|d| d.driver == "dahua"));
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("ivms_devicelist.csv")) {
            let p = parse_ivms_csv(&text).unwrap();
            assert_eq!(p.devices.len(), 2);
        }
    }
}
