//! Finding Dahua and Hikvision devices without their vendor tools.
//!
//! - [`fingerprint`]: one unauthenticated HTTP request to an address the
//!   range scan found. It sends no credentials, so it can never count as
//!   a failed login or lock an account, and it works across routers.
//!   Dahua answers with a Digest realm `Login to <serial number>` (seen on
//!   .68, .32 and .230 on 16 Nov 2026); Hikvision answers its ISAPI path
//!   with 401 from its own web server (seen on .227 / .228, server "Webs").
//! - [`sadp_discover`]: Hikvision SADP, an XML probe to multicast
//!   239.255.255.250:37020.
//! - [`dhip_discover`]: Dahua device search, a "DHIP" header and JSON
//!   request to multicast 239.255.255.251:37810.
//!
//! SADP and DHIP are multicast and normally stay inside one network
//! segment. On this site the recorders (192.0.2.0/24) are reached
//! through a router from the workstation, so the range scan with
//! fingerprinting is the method that finds them there. SADP and DHIP
//! formats follow public descriptions of the protocols and have not been
//! tried against the site's devices.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;

use crate::devices::onvif::discovery::Discovered;
use crate::devices::onvif::{digest::Challenge, soap, xml};
use crate::error::{AppError, AppResult};

pub const FINGERPRINT_TIMEOUT: Duration = Duration::from_secs(2);

/// What an unauthenticated request revealed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fingerprint {
    pub vendor: &'static str,
    pub serial_number: String,
}

/// Classifies a reply to an unauthenticated request.
pub fn classify(status: u16, www_authenticate: &[String], server: &str, isapi_path: bool) -> Option<Fingerprint> {
    let realm = www_authenticate.iter().find_map(|h| Challenge::parse(h)).map(|c| c.realm).unwrap_or_default();
    if let Some(serial) = realm.strip_prefix("Login to ") {
        return Some(Fingerprint { vendor: "Dahua", serial_number: serial.trim().to_string() });
    }
    let server = server.to_ascii_lowercase();
    let hik_server = server.contains("webs") || server.contains("hikvision");
    if isapi_path && status == 401 && hik_server {
        return Some(Fingerprint { vendor: "Hikvision", serial_number: String::new() });
    }
    None
}

async fn probe_http(http: &reqwest::Client, base: &str, path: &str) -> Option<(u16, Vec<String>, String)> {
    let resp = http.get(format!("{base}{path}")).send().await.ok()?;
    let status = resp.status().as_u16();
    let auth =
        resp.headers().get_all("www-authenticate").iter().filter_map(|v| v.to_str().ok()).map(String::from).collect();
    let server = resp.headers().get("server").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    Some((status, auth, server))
}

/// Identifies the vendor at `ip:port` with unauthenticated requests.
pub async fn fingerprint(ip: Ipv4Addr, port: u16) -> Option<Fingerprint> {
    let http = soap::http_client(false, FINGERPRINT_TIMEOUT).ok()?;
    let base = format!("http://{ip}:{port}");
    if let Some((status, auth, server)) = probe_http(&http, &base, "/cgi-bin/magicBox.cgi?action=getDeviceType").await {
        if let Some(f) = classify(status, &auth, &server, false) {
            return Some(f);
        }
    }
    let (status, auth, server) = probe_http(&http, &base, "/ISAPI/System/deviceInfo").await?;
    classify(status, &auth, &server, true)
}

/// Adds vendor details to range-scan results, in parallel.
pub async fn enrich(found: Vec<Discovered>) -> Vec<Discovered> {
    let limiter = std::sync::Arc::new(tokio::sync::Semaphore::new(32));
    let mut tasks = tokio::task::JoinSet::new();
    for (i, d) in found.iter().enumerate() {
        let Ok(ip) = d.address.parse::<Ipv4Addr>() else { continue };
        let (port, limiter) = (d.http_port, limiter.clone());
        tasks.spawn(async move {
            let _permit = limiter.acquire_owned().await;
            (i, fingerprint(ip, port).await)
        });
    }
    let mut found = found;
    while let Some(joined) = tasks.join_next().await {
        let Ok((i, Some(f))) = joined else { continue };
        let d = &mut found[i];
        d.manufacturer_hint = f.vendor.to_string();
        d.suggested_driver = f.vendor.to_ascii_lowercase();
        if !f.serial_number.is_empty() {
            d.serial_number = f.serial_number;
        }
    }
    found
}

// ---- Hikvision SADP --------------------------------------------------------

const SADP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SADP_PORT: u16 = 37020;

pub fn sadp_probe() -> String {
    let mut b = [0u8; 16];
    crate::util::fill_random(&mut b);
    let h = hex::encode(b).to_ascii_uppercase();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><Probe><Uuid>{}-{}-{}-{}-{}</Uuid><Types>inquiry</Types></Probe>"#,
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

pub fn parse_sadp(payload: &str, from: IpAddr) -> Option<Discovered> {
    let root = xml::parse(payload).ok()?;
    let m = if root.name == "ProbeMatch" { &root } else { root.find("ProbeMatch")? };
    let address =
        Some(m.child_text("IPv4Address")).filter(|a| a.parse::<Ipv4Addr>().is_ok()).unwrap_or(from.to_string());
    let http_port = m.child_text("HttpPort").parse().unwrap_or(80);
    let command_port: u16 = m.child_text("CommandPort").parse().unwrap_or(8000);
    let model = m.child_text("DeviceDescription");
    Some(Discovered {
        address,
        http_port,
        name: model.clone(),
        hardware: model,
        manufacturer_hint: "Hikvision".into(),
        open_ports: vec![http_port, command_port],
        source: "sadp".into(),
        suggested_driver: "hikvision".into(),
        serial_number: m.child_text("DeviceSN"),
        mac: m.child_text("MAC"),
        firmware: m.child_text("SoftwareVersion"),
        ..Default::default()
    })
}

// ---- Dahua search (DHIP) ---------------------------------------------------

const DHIP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 251);
const DHIP_PORT: u16 = 37810;
const DHIP_HEADER: usize = 32;

/// `DHDiscover.search` request: 32-byte header (`0x20 00 00 00 "DHIP"`,
/// session, id, then the JSON length twice) followed by the JSON body.
pub fn dhip_request() -> Vec<u8> {
    let body = br#"{"method":"DHDiscover.search","params":{"mac":"","uni":1}}"#;
    let len = body.len() as u32;
    let mut out = Vec::with_capacity(DHIP_HEADER + body.len());
    out.extend_from_slice(&[0x20, 0, 0, 0]);
    out.extend_from_slice(b"DHIP");
    out.extend_from_slice(&0u32.to_le_bytes()); // session
    out.extend_from_slice(&0u32.to_le_bytes()); // id
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(body);
    out
}

pub fn parse_dhip(packet: &[u8], from: IpAddr) -> Option<Discovered> {
    if packet.len() <= DHIP_HEADER || &packet[4..8] != b"DHIP" {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&packet[DHIP_HEADER..]).ok()?;
    let info = json.pointer("/params/deviceInfo")?;
    let text = |k: &str| info.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let address = info
        .pointer("/IPv4Address/IPAddress")
        .and_then(|v| v.as_str())
        .filter(|a| a.parse::<Ipv4Addr>().is_ok())
        .map(String::from)
        .unwrap_or(from.to_string());
    let port = |k: &str, d: u16| info.get(k).and_then(|v| v.as_u64()).and_then(|v| u16::try_from(v).ok()).unwrap_or(d);
    let http_port = port("HttpPort", 80);
    let model = text("DeviceType");
    Some(Discovered {
        address,
        http_port,
        name: model.clone(),
        hardware: model,
        manufacturer_hint: "Dahua".into(),
        open_ports: vec![http_port, port("Port", 37777)],
        source: "dahua-search".into(),
        suggested_driver: "dahua".into(),
        serial_number: text("SerialNo"),
        mac: text("Mac"),
        firmware: text("Version"),
        ..Default::default()
    })
}

/// Sends `request` to a multicast group and parses answers for `wait`.
async fn multicast<F>(
    group: Ipv4Addr,
    port: u16,
    request: &[u8],
    wait: Duration,
    parse: F,
) -> AppResult<Vec<Discovered>>
where
    F: Fn(&[u8], IpAddr) -> Option<Discovered>,
{
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        .await
        .map_err(|e| AppError::Device(format!("cannot open discovery socket: {e}")))?;
    socket.set_multicast_ttl_v4(2).ok();
    for _ in 0..2 {
        socket
            .send_to(request, SocketAddr::new(IpAddr::V4(group), port))
            .await
            .map_err(|e| AppError::Device(format!("cannot send discovery request: {e}")))?;
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let mut found: BTreeMap<String, Discovered> = BTreeMap::new();
    let mut buf = vec![0u8; 64 * 1024];
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Ok((len, from))) = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await {
        if let Some(d) = parse(&buf[..len], from.ip()) {
            found.entry(d.address.clone()).or_insert(d);
        }
        if found.len() > 10_000 {
            break;
        }
    }
    Ok(found.into_values().collect())
}

pub async fn sadp_discover(wait: Duration) -> AppResult<Vec<Discovered>> {
    multicast(SADP_GROUP, SADP_PORT, sadp_probe().as_bytes(), wait, |b, ip| parse_sadp(&String::from_utf8_lossy(b), ip))
        .await
}

pub async fn dhip_discover(wait: Duration) -> AppResult<Vec<Discovered>> {
    multicast(DHIP_GROUP, DHIP_PORT, &dhip_request(), wait, parse_dhip).await
}

/// Merges results from several methods by address. Vendor protocols carry
/// more detail than ONVIF, so their fields win; ONVIF adds its address.
pub fn merge(lists: Vec<Vec<Discovered>>) -> Vec<Discovered> {
    let mut by_addr: BTreeMap<String, Discovered> = BTreeMap::new();
    for d in lists.into_iter().flatten() {
        match by_addr.get_mut(&d.address) {
            None => {
                by_addr.insert(d.address.clone(), d);
            }
            Some(existing) => {
                let vendor_new = d.source != "ws-discovery";
                let (mut base, extra) = if vendor_new { (d, existing.clone()) } else { (existing.clone(), d) };
                if base.xaddr.is_empty() {
                    base.xaddr = extra.xaddr;
                }
                base.onvif |= extra.onvif;
                for p in extra.open_ports {
                    if !base.open_ports.contains(&p) {
                        base.open_ports.push(p);
                    }
                }
                if !base.source.contains(&extra.source) {
                    base.source = format!("{}, {}", base.source, extra.source);
                }
                *existing = base;
            }
        }
    }
    let mut out: Vec<Discovered> = by_addr.into_values().collect();
    out.sort_by_key(|d| d.address.parse::<Ipv4Addr>().map(u32::from).unwrap_or(0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dahua_realm_names_vendor_and_serial() {
        let auth = vec![r#"Digest realm="Login to 9Z0000SIMA00001", qop="auth", nonce="x""#.to_string()];
        assert_eq!(
            classify(401, &auth, "", false),
            Some(Fingerprint { vendor: "Dahua", serial_number: "9Z0000SIMA00001".into() })
        );
    }

    #[test]
    fn hikvision_is_recognised_by_isapi_and_server() {
        let auth = vec![r#"Digest realm="DS-7A08HQHI-K1", qop="auth", nonce="x""#.to_string()];
        assert_eq!(classify(401, &auth, "Webs", true).unwrap().vendor, "Hikvision");
        assert_eq!(classify(401, &auth, "nginx", true), None, "a generic server is not claimed");
        assert_eq!(classify(404, &[], "Webs", true), None);
    }

    #[test]
    fn sadp_reply_is_parsed() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><ProbeMatch><Uuid>X</Uuid><Types>inquiry</Types>
<DeviceType>139</DeviceType><DeviceDescription>DS-7A08HQHI-K1</DeviceDescription>
<DeviceSN>DS-7A08HQHI-K10820240101AAAAA00000002WCVU</DeviceSN><CommandPort>8000</CommandPort><HttpPort>80</HttpPort>
<MAC>c0-56-e3-00-00-01</MAC><IPv4Address>192.0.2.227</IPv4Address><SoftwareVersion>V4.30.301build 210423</SoftwareVersion>
<Activated>true</Activated></ProbeMatch>"#;
        let d = parse_sadp(xml, "10.0.0.9".parse().unwrap()).unwrap();
        assert_eq!(d.address, "192.0.2.227");
        assert_eq!((d.suggested_driver.as_str(), d.hardware.as_str()), ("hikvision", "DS-7A08HQHI-K1"));
        assert_eq!(d.serial_number, "DS-7A08HQHI-K10820240101AAAAA00000002WCVU");
        assert_eq!(d.open_ports, vec![80, 8000]);
        assert!(sadp_probe().contains("<Types>inquiry</Types>"));
    }

    #[test]
    fn dhip_request_and_reply_round_trip() {
        let req = dhip_request();
        assert_eq!(&req[4..8], b"DHIP");
        let len = u32::from_le_bytes(req[16..20].try_into().unwrap()) as usize;
        assert_eq!(req.len(), DHIP_HEADER + len);
        let body = br#"{"mac":"x","method":"client.notifyDevInfo","params":{"deviceInfo":{"DeviceType":"DH-XVR5216AN-4KL-X","IPv4Address":{"IPAddress":"192.0.2.68","SubnetMask":"255.255.255.0"},"Mac":"3c:ef:8c:00:00:01","SerialNo":"9Z0000SIMA00001","Port":37777,"HttpPort":80,"Version":"4.000.001E002.1"}}}"#;
        let mut packet = req[..DHIP_HEADER].to_vec();
        packet.extend_from_slice(body);
        let d = parse_dhip(&packet, "10.0.0.9".parse().unwrap()).unwrap();
        assert_eq!(d.address, "192.0.2.68");
        assert_eq!((d.suggested_driver.as_str(), d.serial_number.as_str()), ("dahua", "9Z0000SIMA00001"));
        assert_eq!(d.open_ports, vec![80, 37777]);
        assert!(parse_dhip(b"not dhip at all, too short", "10.0.0.9".parse().unwrap()).is_none());
    }

    #[test]
    fn merge_prefers_vendor_details_and_keeps_onvif_address() {
        let onvif = Discovered {
            address: "192.0.2.68".into(),
            xaddr: "http://192.0.2.68/onvif/device_service".into(),
            onvif: true,
            source: "ws-discovery".into(),
            suggested_driver: "onvif".into(),
            open_ports: vec![80],
            ..Default::default()
        };
        let dahua = Discovered {
            address: "192.0.2.68".into(),
            serial_number: "9Z0000SIMA00001".into(),
            source: "dahua-search".into(),
            suggested_driver: "dahua".into(),
            open_ports: vec![80, 37777],
            ..Default::default()
        };
        let m = merge(vec![vec![onvif], vec![dahua]]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].suggested_driver, "dahua");
        assert!(m[0].onvif && !m[0].xaddr.is_empty());
        assert_eq!(m[0].source, "dahua-search, ws-discovery");
    }

    #[tokio::test]
    async fn fingerprint_reads_a_dahua_challenge_without_sending_credentials() {
        use crate::devices::drivers::http::testserver;
        let (port, hits) = testserver::start_counted(vec![], Some("Login to 8L00000PAZ0163A")).await;
        let f = fingerprint(Ipv4Addr::LOCALHOST, port).await.unwrap();
        assert_eq!(f, Fingerprint { vendor: "Dahua", serial_number: "8L00000PAZ0163A".into() });
        // One request, no answer to the challenge: nothing that could count
        // as a login attempt.
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
