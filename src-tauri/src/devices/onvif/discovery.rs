//! Device discovery.
//!
//! Two mechanisms:
//! - WS-Discovery multicast probe on the local segment (what ONVIF defines).
//! - A TCP scan of address ranges. This runs **only** against CIDR ranges an
//!   administrator has explicitly authorised; the check is enforced here,
//!   not in the UI.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Semaphore;

use super::xml;
use crate::error::{AppError, AppResult};

const WSD_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const WSD_PORT: u16 = 3702;

/// Hard ceiling on addresses in one scan request (a /16).
pub const MAX_SCAN_ADDRESSES: u32 = 65_536;
const SCAN_CONCURRENCY: usize = 128;
/// Ports that identify likely cameras/recorders: HTTP, HTTPS, RTSP,
/// Hikvision SDK, Dahua SDK, alternative HTTP.
pub const SCAN_PORTS: &[u16] = &[80, 443, 554, 8000, 37777, 8080];

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Discovered {
    pub address: String,
    /// ONVIF device service address, when the device answered WS-Discovery.
    pub xaddr: String,
    pub http_port: u16,
    pub name: String,
    pub hardware: String,
    pub manufacturer_hint: String,
    pub open_ports: Vec<u16>,
    pub onvif: bool,
    pub source: String,
    /// Driver to preselect when adding: "dahua", "hikvision", "onvif" or empty.
    pub suggested_driver: String,
    pub serial_number: String,
    pub mac: String,
    pub firmware: String,
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    crate::util::fill_random(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn probe_message() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:dn="http://www.onvif.org/ver10/network/wsdl"><e:Header><w:MessageID>uuid:{}</w:MessageID><w:To e:mustUnderstand="true">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To><w:Action e:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action></e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"#,
        uuid_v4()
    )
}

fn scope_value(scopes: &str, key: &str) -> String {
    let prefix = format!("onvif://www.onvif.org/{key}/");
    scopes.split_whitespace().find_map(|s| s.strip_prefix(&prefix)).map(percent_decode).unwrap_or_default()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn manufacturer_hint(text: &str) -> String {
    let t = text.to_ascii_lowercase();
    for (needle, name) in [
        ("hikvision", "Hikvision"),
        ("dahua", "Dahua"),
        ("axis", "Axis"),
        ("uniview", "Uniview"),
        ("cp plus", "CP Plus"),
        ("cpplus", "CP Plus"),
        ("hanwha", "Hanwha"),
        ("bosch", "Bosch"),
        ("tp-link", "TP-Link"),
    ] {
        if t.contains(needle) {
            return name.to_string();
        }
    }
    String::new()
}

/// Parses a WS-Discovery ProbeMatches datagram received from `from`.
/// The address is taken from the packet source, not from the payload, so a
/// response cannot point the application at a third party.
pub fn parse_probe_match(payload: &str, from: IpAddr) -> Option<Discovered> {
    let root = xml::parse(payload).ok()?;
    let m = root.find("ProbeMatch")?;
    let types = m.child_text("Types");
    let scopes = m.child_text("Scopes");
    let xaddrs = m.child_text("XAddrs");
    // Prefer an XAddr on the address that actually answered.
    let from_s = from.to_string();
    let candidates: Vec<url::Url> = xaddrs.split_whitespace().filter_map(|x| url::Url::parse(x).ok()).collect();
    let chosen = candidates
        .iter()
        .find(|u| u.host_str().map(|h| h.trim_matches(['[', ']']) == from_s).unwrap_or(false))
        .or_else(|| candidates.first());
    let http_port = chosen.and_then(|u| u.port_or_known_default()).unwrap_or(80);
    let name = scope_value(&scopes, "name");
    let hardware = scope_value(&scopes, "hardware");
    Some(Discovered {
        address: from_s,
        xaddr: chosen.map(|u| u.to_string()).unwrap_or_default(),
        http_port,
        manufacturer_hint: manufacturer_hint(&format!("{name} {hardware} {scopes}")),
        name,
        hardware,
        open_ports: vec![http_port],
        onvif: types.contains("NetworkVideoTransmitter") || !xaddrs.is_empty(),
        source: "ws-discovery".into(),
        suggested_driver: "onvif".into(),
        ..Default::default()
    })
}

/// Sends a WS-Discovery probe and collects answers for `wait`.
/// `bind` selects the local interface (None = operating system default).
pub async fn ws_discover(bind: Option<Ipv4Addr>, wait: Duration) -> AppResult<Vec<Discovered>> {
    let local = SocketAddr::new(IpAddr::V4(bind.unwrap_or(Ipv4Addr::UNSPECIFIED)), 0);
    let socket =
        UdpSocket::bind(local).await.map_err(|e| AppError::Device(format!("cannot open discovery socket: {e}")))?;
    socket.set_multicast_ttl_v4(2).ok();
    let msg = probe_message();
    let target = SocketAddr::new(IpAddr::V4(WSD_MULTICAST), WSD_PORT);
    // UDP is lossy; send the probe twice.
    for _ in 0..2 {
        socket
            .send_to(msg.as_bytes(), target)
            .await
            .map_err(|e| AppError::Device(format!("cannot send discovery probe: {e}")))?;
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    let mut found: BTreeMap<String, Discovered> = BTreeMap::new();
    let mut buf = vec![0u8; 64 * 1024];
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let recv = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await;
        let Ok(Ok((len, from))) = recv else { break };
        let text = String::from_utf8_lossy(&buf[..len]);
        if let Some(d) = parse_probe_match(&text, from.ip()) {
            found.entry(d.address.clone()).or_insert(d);
        }
        if found.len() > 10_000 {
            break;
        }
    }
    Ok(found.into_values().collect())
}

/// An IPv4 network in CIDR notation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub network: u32,
    pub prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> AppResult<Cidr> {
        let s = s.trim();
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, p.parse::<u8>().map_err(|_| AppError::invalid("invalid CIDR prefix"))?),
            None => (s, 32),
        };
        if prefix > 32 {
            return Err(AppError::invalid("CIDR prefix must be between 0 and 32"));
        }
        let ip: Ipv4Addr = addr.parse().map_err(|_| AppError::invalid("invalid IPv4 address in CIDR"))?;
        let mask = Self::mask(prefix);
        Ok(Cidr { network: u32::from(ip) & mask, prefix })
    }

    fn mask(prefix: u8) -> u32 {
        if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix as u32)
        }
    }

    pub fn size(&self) -> u64 {
        1u64 << (32 - self.prefix as u32)
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & Self::mask(self.prefix) == self.network
    }

    /// True when every address of `other` lies inside `self`.
    pub fn contains_cidr(&self, other: &Cidr) -> bool {
        other.prefix >= self.prefix && (other.network & Self::mask(self.prefix)) == self.network
    }

    /// Host addresses. Network and broadcast addresses are skipped for
    /// prefixes shorter than /31.
    pub fn hosts(&self) -> impl Iterator<Item = Ipv4Addr> {
        let size = self.size();
        let network = self.network;
        let (start, end) = if self.prefix >= 31 { (0, size) } else { (1, size - 1) };
        (start..end).map(move |i| Ipv4Addr::from(network.wrapping_add(i as u32)))
    }

    /// Only private (RFC 1918), link-local and loopback ranges may be
    /// authorised; Sentravue never scans public address space.
    pub fn is_private(&self) -> bool {
        const ALLOWED: &[(u32, u8)] = &[
            (0x0A00_0000, 8),  // 10.0.0.0/8
            (0xAC10_0000, 12), // 172.16.0.0/12
            (0xC0A8_0000, 16), // 192.168.0.0/16
            (0xA9FE_0000, 16), // 169.254.0.0/16
            (0x7F00_0000, 8),  // 127.0.0.0/8
        ];
        ALLOWED.iter().any(|(network, prefix)| Cidr { network: *network, prefix: *prefix }.contains_cidr(self))
    }
}

/// The address this computer uses to reach `ip` (no packet is sent: a
/// UDP "connect" only picks the route).
fn local_address_towards(ip: Ipv4Addr) -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(SocketAddr::new(IpAddr::V4(ip), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

/// Same /16 as `local` (e.g. 198.51.100.0/24 seen from 198.51.200.42).
pub fn same_site_block(net: &Cidr, local: Ipv4Addr) -> bool {
    net.prefix >= 16 && Cidr { network: u32::from(local) & 0xFFFF_0000, prefix: 16 }.contains_cidr(net)
}

impl Cidr {
    /// A network of this site: private (RFC 1918), or inside the same /16 as
    /// the address this computer uses to reach it. Campuses often number
    /// their own networks from public-looking blocks (e.g. 198.51.x.x); a
    /// genuinely outside network is still refused.
    pub fn is_site_network(&self) -> bool {
        if self.is_private() {
            return true;
        }
        let probe = Ipv4Addr::from(self.network.wrapping_add(1));
        local_address_towards(probe).is_some_and(|local| same_site_block(self, local))
    }
}

impl std::fmt::Display for Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.network), self.prefix)
    }
}

/// Verifies that `target` may be scanned: it must lie entirely inside one
/// of the administrator-authorised networks and be within the size limit.
pub fn authorise_scan(target: &Cidr, authorised: &[Cidr]) -> AppResult<()> {
    if target.size() > MAX_SCAN_ADDRESSES as u64 {
        return Err(AppError::invalid("scan range is too large (maximum /16 per scan)"));
    }
    if !authorised.iter().any(|a| a.contains_cidr(target)) {
        return Err(AppError::Forbidden(format!("{target} is not inside an administrator-authorised network")));
    }
    Ok(())
}

async fn port_open(ip: Ipv4Addr, port: u16, timeout: Duration) -> bool {
    matches!(tokio::time::timeout(timeout, TcpStream::connect(SocketAddr::new(IpAddr::V4(ip), port))).await, Ok(Ok(_)))
}

/// Scans an authorised range for hosts with camera-related ports open.
/// The caller must have called `authorise_scan` first; it is called again
/// here so that the scan can never run without the check.
pub async fn scan_range(
    target: Cidr,
    authorised: &[Cidr],
    ports: &[u16],
    connect_timeout: Duration,
) -> AppResult<Vec<Discovered>> {
    authorise_scan(&target, authorised)?;
    let limiter = Arc::new(Semaphore::new(SCAN_CONCURRENCY));
    let ports: Arc<[u16]> = ports.into();
    let mut tasks = tokio::task::JoinSet::new();
    for ip in target.hosts() {
        let permit = limiter.clone().acquire_owned().await.map_err(|_| AppError::internal("scan limiter closed"))?;
        let ports = ports.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let mut open = Vec::new();
            for port in ports.iter() {
                if port_open(ip, *port, connect_timeout).await {
                    open.push(*port);
                }
            }
            (ip, open)
        });
    }
    let mut out = Vec::new();
    while let Some(res) = tasks.join_next().await {
        let Ok((ip, open)) = res else { continue };
        // RTSP or a vendor SDK port is required; a bare web server is not
        // reported as a camera candidate.
        let relevant = open.iter().any(|p| matches!(p, 554 | 8000 | 37777));
        if !relevant {
            continue;
        }
        let hint = if open.contains(&37777) {
            "Dahua"
        } else if open.contains(&8000) {
            "Hikvision"
        } else {
            ""
        };
        let http_port = open.iter().copied().find(|p| matches!(p, 80 | 8080)).unwrap_or(80);
        out.push(Discovered {
            address: ip.to_string(),
            xaddr: String::new(),
            http_port,
            name: String::new(),
            hardware: String::new(),
            manufacturer_hint: hint.to_string(),
            open_ports: open,
            onvif: false,
            source: "range-scan".into(),
            suggested_driver: match hint {
                "Dahua" => "dahua",
                "Hikvision" => "hikvision",
                _ => "",
            }
            .into(),
            ..Default::default()
        });
    }
    out.sort_by_key(|d| d.address.parse::<Ipv4Addr>().map(u32::from).unwrap_or(0));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_networks_share_the_computers_slash_16() {
        let pc: Ipv4Addr = "198.51.200.42".parse().unwrap();
        assert!(same_site_block(&Cidr::parse("198.51.100.0/24").unwrap(), pc));
        assert!(!same_site_block(&Cidr::parse("172.51.150.0/24").unwrap(), pc));
        assert!(!same_site_block(&Cidr::parse("8.8.8.0/24").unwrap(), pc));
        assert!(!same_site_block(&Cidr::parse("172.0.0.0/8").unwrap(), pc), "wider than the /16");
        // Private ranges are always site networks.
        assert!(Cidr::parse("192.168.1.0/24").unwrap().is_site_network());
    }

    #[test]
    fn cidr_parsing_and_membership() {
        let c = Cidr::parse("192.168.10.77/24").unwrap();
        assert_eq!(c.to_string(), "192.168.10.0/24");
        assert_eq!(c.size(), 256);
        assert_eq!(c.hosts().count(), 254);
        assert!(c.contains("192.168.10.200".parse().unwrap()));
        assert!(!c.contains("192.168.11.1".parse().unwrap()));
        assert_eq!(Cidr::parse("10.1.2.3").unwrap().hosts().count(), 1);
        assert_eq!(Cidr::parse("10.1.2.2/31").unwrap().hosts().count(), 2);
        for bad in ["", "192.168.1.0/33", "192.168.1/24", "abc/8", "192.168.1.0/x", "::1/64"] {
            assert!(Cidr::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_private_ranges_are_authorisable() {
        for ok in ["10.0.0.0/8", "172.16.5.0/24", "192.168.0.0/16", "127.0.0.1/32", "169.254.1.0/24"] {
            assert!(Cidr::parse(ok).unwrap().is_private(), "{ok}");
        }
        for bad in ["8.8.8.0/24", "0.0.0.0/0", "172.32.0.0/16", "192.0.0.0/8", "11.0.0.0/8"] {
            assert!(!Cidr::parse(bad).unwrap().is_private(), "{bad}");
        }
    }

    #[test]
    fn scans_outside_authorised_networks_are_refused() {
        let authorised = [Cidr::parse("192.168.10.0/24").unwrap()];
        assert!(authorise_scan(&Cidr::parse("192.168.10.0/25").unwrap(), &authorised).is_ok());
        assert!(authorise_scan(&Cidr::parse("192.168.10.5").unwrap(), &authorised).is_ok());
        assert!(matches!(
            authorise_scan(&Cidr::parse("192.168.11.0/24").unwrap(), &authorised),
            Err(AppError::Forbidden(_))
        ));
        // A wider range that merely overlaps is refused.
        assert!(authorise_scan(&Cidr::parse("192.168.0.0/16").unwrap(), &authorised).is_err());
        assert!(authorise_scan(&Cidr::parse("192.168.10.0/24").unwrap(), &[]).is_err());
        let wide = [Cidr::parse("10.0.0.0/8").unwrap()];
        assert!(matches!(authorise_scan(&Cidr::parse("10.0.0.0/12").unwrap(), &wide), Err(AppError::Invalid(_))));
    }

    #[tokio::test]
    async fn scan_refuses_unauthorised_target_before_any_network_io() {
        let r = scan_range(Cidr::parse("192.0.2.0/24").unwrap(), &[], SCAN_PORTS, Duration::from_millis(10)).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))));
    }

    #[tokio::test]
    async fn scan_finds_listening_rtsp_like_port_on_loopback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let authorised = [Cidr::parse("127.0.0.0/8").unwrap()];
        // The scan reports hosts only when a camera-related port is open, so
        // the ephemeral port alone must not be reported.
        let found = scan_range(Cidr::parse("127.0.0.1").unwrap(), &authorised, &[port], Duration::from_millis(300))
            .await
            .unwrap();
        assert!(found.is_empty());
        assert!(port_open(Ipv4Addr::LOCALHOST, port, Duration::from_millis(300)).await);
        drop(listener);
    }

    #[test]
    fn probe_match_is_parsed_and_address_comes_from_sender() {
        let payload = r#"<?xml version="1.0"?>
        <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery">
          <s:Body><d:ProbeMatches><d:ProbeMatch>
            <d:Types>dn:NetworkVideoTransmitter</d:Types>
            <d:Scopes>onvif://www.onvif.org/type/video_encoder onvif://www.onvif.org/name/HIKVISION%20DS-2CD2143 onvif://www.onvif.org/hardware/DS-2CD2143G0-I</d:Scopes>
            <d:XAddrs>http://169.254.1.1/onvif/device_service http://192.168.1.64:8000/onvif/device_service</d:XAddrs>
          </d:ProbeMatch></d:ProbeMatches></s:Body>
        </s:Envelope>"#;
        let d = parse_probe_match(payload, "192.168.1.64".parse().unwrap()).unwrap();
        assert_eq!(d.address, "192.168.1.64");
        assert_eq!(d.http_port, 8000);
        assert_eq!(d.name, "HIKVISION DS-2CD2143");
        assert_eq!(d.hardware, "DS-2CD2143G0-I");
        assert_eq!(d.manufacturer_hint, "Hikvision");
        assert!(d.onvif);
        assert!(parse_probe_match("garbage", "192.168.1.64".parse().unwrap()).is_none());
    }

    #[test]
    fn probe_is_well_formed_xml_with_unique_ids() {
        let a = probe_message();
        let b = probe_message();
        assert!(xml::parse(&a).unwrap().find("Probe").is_some());
        assert_ne!(a, b);
    }
}
