//! Hikvision driver: ISAPI over HTTP with Digest authentication.
//!
//! Requests used (tested read-only on DS-7A08HQHI-K1 .227, firmware
//! V4.30.301 build 210423, 16 Nov 2026):
//!
//! - `GET /ISAPI/System/deviceInfo`: identity.
//! - `GET /ISAPI/System/Video/inputs/channels`: analog channels.
//! - `GET /ISAPI/ContentMgmt/InputProxy/channels`: IP cameras behind an
//!   NVR or hybrid DVR (empty or missing on pure analog DVRs).
//! - `GET /ISAPI/System/time`: device local time.
//!
//! The `deviceType` field is unreliable on these DVRs (.227 reports "IPC"),
//! so it is recorded but never used to decide behaviour.

use chrono::NaiveDateTime;

use super::http::DeviceHttp;
use super::{DeviceIdentity, FoundChannel};
use crate::devices::onvif::xml::{self, Element};
use crate::error::{AppError, AppResult};

/// Offset of IP channels in the RTSP numbering of recorders that also have
/// analog inputs (`/Streaming/Channels/3301` is IP camera 1). Hikvision
/// documents this for older DVRs; newer firmware may number them directly.
/// Not verified on real hardware yet: the Hikvision DVRs tested had no IP cameras.
pub const IP_CHANNEL_OFFSET: i64 = 32;

async fn isapi(http: &DeviceHttp, path: &str) -> AppResult<Option<Element>> {
    let r = http.get(path).await?;
    match r.status {
        200..=299 => Ok(Some(xml::parse(&r.body)?)),
        // Feature not present on this model or firmware.
        403 | 404 | 501 => Ok(None),
        s => Err(AppError::Device(format!("HTTP {s} from device for {path}"))),
    }
}

pub fn parse_identity(doc: &Element) -> DeviceIdentity {
    // `parse` returns the document element itself.
    let info = if doc.name == "DeviceInfo" { doc } else { doc.find("DeviceInfo").unwrap_or(doc) };
    DeviceIdentity {
        manufacturer: "Hikvision".into(),
        model: info.child_text("model"),
        firmware: {
            let v = info.child_text("firmwareVersion");
            let b = info.child_text("firmwareReleasedDate");
            if b.is_empty() {
                v
            } else {
                format!("{v} {b}")
            }
        },
        serial_number: info.child_text("serialNumber"),
        device_class: info.child_text("deviceType"),
    }
}

pub async fn identity(http: &DeviceHttp) -> AppResult<DeviceIdentity> {
    let doc = isapi(http, "/ISAPI/System/deviceInfo")
        .await?
        .ok_or_else(|| AppError::Unsupported("ISAPI is not available on this device".into()))?;
    if doc.name != "DeviceInfo" && doc.find("DeviceInfo").is_none() {
        return Err(AppError::Device("the device did not return ISAPI device information".into()));
    }
    Ok(parse_identity(&doc))
}

fn id_of(el: &Element) -> Option<i64> {
    el.child_text("id").trim().parse::<i64>().ok().filter(|n| (1..4096).contains(n))
}

/// Merges analog and IP channel lists into RTSP-numbered channels.
pub fn merge_channels(analog: Option<&Element>, proxy: Option<&Element>) -> Vec<FoundChannel> {
    let mut out = Vec::new();
    let mut analog_count = 0;
    if let Some(doc) = analog {
        let mut items = Vec::new();
        doc.find_all("VideoInputChannel", &mut items);
        for el in items {
            let Some(id) = id_of(el) else { continue };
            analog_count += 1;
            out.push(FoundChannel { number: id, name: el.child_text("name") });
        }
    }
    if let Some(doc) = proxy {
        let mut items = Vec::new();
        doc.find_all("InputProxyChannel", &mut items);
        for el in items {
            let Some(id) = id_of(el) else { continue };
            let number = if analog_count > 0 { IP_CHANNEL_OFFSET + id } else { id };
            out.push(FoundChannel { number, name: el.child_text("name") });
        }
    }
    out.sort_by_key(|c| c.number);
    out.dedup_by_key(|c| c.number);
    out
}

pub async fn channels(http: &DeviceHttp) -> AppResult<Vec<FoundChannel>> {
    let analog = isapi(http, "/ISAPI/System/Video/inputs/channels").await?;
    let proxy = isapi(http, "/ISAPI/ContentMgmt/InputProxy/channels").await?;
    Ok(merge_channels(analog.as_ref(), proxy.as_ref()))
}

/// Reads `localTime`, e.g. `2026-11-16T13:45:12+05:30` or without offset.
/// The wall-clock part is what the device stamps on its recordings.
pub fn parse_time(doc: &Element) -> AppResult<NaiveDateTime> {
    let raw = doc.find("localTime").map(|e| e.text.trim().to_string()).unwrap_or_default();
    raw.get(..19)
        .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok())
        .ok_or_else(|| AppError::Device(format!("unrecognised device time '{raw}'")))
}

pub async fn clock(http: &DeviceHttp) -> AppResult<NaiveDateTime> {
    let doc = isapi(http, "/ISAPI/System/time")
        .await?
        .ok_or_else(|| AppError::Unsupported("device time is not available".into()))?;
    parse_time(&doc)
}

const NS: &str = "http://www.hikvision.com/ver20/XMLSchema";

const SEARCH_PAGE: usize = 100;
const SEARCH_MAX_PAGES: usize = 50;

fn guid() -> String {
    let mut b = [0u8; 16];
    crate::util::fill_random(&mut b);
    let h = hex::encode(b).to_ascii_uppercase();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// `CMSearchDescription` for one page. On firmware V4.30 the search fails
/// with HTTP 400 unless `searchID` is a GUID and `trackList` is present
/// (found on .227). Times end in `Z` but are the recorder's local time.
pub fn search_body(search_id: &str, n: i64, from: NaiveDateTime, to: NaiveDateTime, position: usize) -> String {
    let f = |t: NaiveDateTime| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><CMSearchDescription version="2.0" xmlns="{NS}"><searchID>{search_id}</searchID><trackList><trackID>{n}01</trackID></trackList><timeSpanList><timeSpan><startTime>{}</startTime><endTime>{}</endTime></timeSpan></timeSpanList><maxResults>{SEARCH_PAGE}</maxResults><searchResultPostion>{position}</searchResultPostion><metadataList><metadataDescriptor>//recordType.meta.std-cgi.com</metadataDescriptor></metadataList></CMSearchDescription>"#,
        f(from),
        f(to)
    )
}

/// Parses a `CMSearchResult`: spans, and whether more results follow.
pub fn parse_search(doc: &Element) -> (Vec<super::RecordSpan>, bool) {
    let parse = |s: &str| s.get(..19).and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok());
    let mut items = Vec::new();
    doc.find_all("searchMatchItem", &mut items);
    let spans = items
        .into_iter()
        .filter_map(|item| {
            let span = item.find("timeSpan")?;
            let start = parse(span.child_text("startTime").trim())?;
            let end = parse(span.child_text("endTime").trim())?;
            // e.g. "recordType.meta.hikvision.com/timing" → "timing".
            let kind = item
                .find("metadataDescriptor")
                .map(|m| m.text.rsplit('/').next().unwrap_or_default().to_ascii_lowercase())
                .unwrap_or_default();
            (end > start).then_some(super::RecordSpan { start, end, kind })
        })
        .collect();
    let more = doc.find("responseStatusStrg").map(|e| e.text.trim().eq_ignore_ascii_case("MORE")).unwrap_or(false);
    (spans, more)
}

/// Lists recordings of channel `n` between `from` and `to` (recorder clock).
pub async fn search(
    http: &DeviceHttp,
    n: i64,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> AppResult<Vec<super::RecordSpan>> {
    let id = guid();
    let mut spans = Vec::new();
    // Pages continue from what was received, not from page × SEARCH_PAGE:
    // a recorder may send fewer per page than asked (50 on some models), and
    // a fixed step would skip the rest of every page. Stops at the same total
    // as before (SEARCH_PAGE × SEARCH_MAX_PAGES), which callers treat as the
    // "results cut off" limit.
    let limit = SEARCH_PAGE * SEARCH_MAX_PAGES;
    for _ in 0..SEARCH_MAX_PAGES * 2 {
        if spans.len() >= limit {
            break;
        }
        let r = http.post_xml("/ISAPI/ContentMgmt/search", &search_body(&id, n, from, to, spans.len())).await?;
        if !r.ok() {
            return Err(match r.status {
                403 | 404 | 501 => AppError::Unsupported("recording search is not available on this device".into()),
                s => AppError::Device(format!("recording search failed (HTTP {s})")),
            });
        }
        let (found, more) = parse_search(&xml::parse(&r.body)?);
        let got = found.len();
        spans.extend(found);
        if !more || got == 0 {
            break;
        }
    }
    Ok(spans)
}

/// Body for `PUT /ISAPI/System/time`. The device's own `timeZone` is sent
/// back unchanged; `localTime` is its wall-clock time.
pub fn time_body(mode: &str, local: Option<NaiveDateTime>, time_zone: &str) -> String {
    let local = local.map(|t| format!("<localTime>{}</localTime>", t.format("%Y-%m-%dT%H:%M:%S"))).unwrap_or_default();
    let zone =
        if time_zone.is_empty() { String::new() } else { format!("<timeZone>{}</timeZone>", xml::escape(time_zone)) };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Time version="2.0" xmlns="{NS}"><timeMode>{mode}</timeMode>{local}{zone}</Time>"#
    )
}

/// Body for `PUT /ISAPI/System/time/ntpServers/1`.
pub fn ntp_body(server: &str, interval_minutes: u32) -> String {
    let is_ip = server.parse::<std::net::IpAddr>().is_ok();
    let (format, address) = if is_ip {
        ("ipaddress", format!("<ipAddress>{}</ipAddress>", xml::escape(server)))
    } else {
        ("hostname", format!("<hostName>{}</hostName>", xml::escape(server)))
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><NTPServer version="2.0" xmlns="{NS}"><id>1</id><addressingFormatType>{format}</addressingFormatType>{address}<portNo>123</portNo><synchronizeInterval>{interval_minutes}</synchronizeInterval></NTPServer>"#
    )
}

/// Requires a 2xx reply and, when present, ISAPI status 1 (OK) or 7
/// (OK, reboot required).
async fn isapi_put(http: &DeviceHttp, path: &str, body: &str) -> AppResult<()> {
    let r = http.put_xml(path, body).await?;
    let status = xml::parse(&r.body).ok().map(|d| (d.child_text("statusCode"), d.child_text("statusString")));
    match (r.status, status) {
        (200..=299, None) => Ok(()),
        (200..=299, Some((code, _))) if code.is_empty() || code == "1" || code == "7" => Ok(()),
        (403 | 404 | 501, _) => Err(AppError::Unsupported("the device does not offer this setting".into())),
        (s, Some((code, text))) => {
            Err(AppError::Device(format!("device refused the change (HTTP {s}, status {code}: {text})")))
        }
        (s, None) => Err(AppError::Device(format!("device refused the change (HTTP {s})"))),
    }
}

async fn time_zone(http: &DeviceHttp) -> AppResult<String> {
    let doc = isapi(http, "/ISAPI/System/time")
        .await?
        .ok_or_else(|| AppError::Unsupported("device time is not available".into()))?;
    Ok(doc.find("timeZone").map(|e| e.text.trim().to_string()).unwrap_or_default())
}

/// Replaces the text of the first `<name>` element (the channel name).
pub fn replace_name(xml: &str, name: &str) -> Option<String> {
    let start = xml.find("<name>")? + "<name>".len();
    let end = start + xml[start..].find("</name>")?;
    let escaped = name.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    Some(format!("{}{}{}", &xml[..start], escaped, &xml[end..]))
}

/// Renames an analog channel on the device (`/ISAPI/System/Video/inputs/channels/<n>`:
/// read, change the name, write back). IP channels behind an NVR are not
/// renamed there: writing their settings back can disturb the NVR's link to
/// the camera, so they are renamed in Sentravue only.
pub async fn rename_channel(http: &DeviceHttp, number: i64, name: &str) -> AppResult<()> {
    if !(1..=IP_CHANNEL_OFFSET).contains(&number) {
        return Err(AppError::Unsupported(
            "IP cameras behind a Hikvision NVR are renamed in Sentravue only; rename them on the NVR to change it there"
                .into(),
        ));
    }
    let path = format!("/ISAPI/System/Video/inputs/channels/{number}");
    let r = http.get(&path).await?;
    if !(200..=299).contains(&r.status) {
        return Err(AppError::Unsupported("the device does not offer renaming this channel".into()));
    }
    let body = replace_name(&r.body, name)
        .ok_or_else(|| AppError::Device("the device's channel settings have no name".into()))?;
    isapi_put(http, &path, &body).await
}

/// Sets the device clock in manual mode, keeping its time zone.
pub async fn set_time(http: &DeviceHttp, t: NaiveDateTime) -> AppResult<()> {
    let zone = time_zone(http).await?;
    isapi_put(http, "/ISAPI/System/time", &time_body("manual", Some(t), &zone)).await
}

/// Points the device at an NTP server and switches it to NTP mode.
/// From Hikvision's ISAPI documentation; not yet run against real recorders.
pub async fn set_ntp(http: &DeviceHttp, server: &str, interval_minutes: u32) -> AppResult<()> {
    let zone = time_zone(http).await?;
    isapi_put(http, "/ISAPI/System/time/ntpServers/1", &ntp_body(server, interval_minutes)).await?;
    isapi_put(http, "/ISAPI/System/time", &time_body("NTP", None, &zone)).await
}

// ---- storage (recording health check) ----------------------------------------
//
// `GET /ISAPI/ContentMgmt/Storage` answers (Hikvision ISAPI documentation;
// NOT yet seen from real DVRs):
//
//   <storage><hddList><hdd><id>1</id><hddName>hdd1</hddName>
//     <status>ok</status><capacity>953869</capacity><freeSpace>0</freeSpace>
//   </hdd></hddList><nasList/></storage>
//
// `capacity` and `freeSpace` are in MB. Every field is optional here.

/// Maps an ISAPI `hdd/status` to a state.
fn hik_disk_state(status: &str) -> super::DiskState {
    use super::DiskState as S;
    match status.trim().to_ascii_lowercase().as_str() {
        "ok" | "normal" | "idle" | "sleeping" | "sleep" => S::Ok,
        "error" | "smartfailed" | "mismatch" | "offline" | "notexist" | "abnormal" | "exception" => S::Error,
        "unformatted" | "unrecordhostformatted" => S::Unformatted,
        "formating" | "formatting" | "reparing" | "repairing" => S::Busy,
        _ => S::Unknown,
    }
}

fn mb(el: &Element, name: &str) -> Option<u64> {
    el.child_text(name).trim().parse::<u64>().ok().map(|v| v.saturating_mul(1024 * 1024))
}

/// Parses a storage document. `hddList` (or `nasList`) present but empty
/// means no disk; neither present means the reply is not recognised.
pub fn parse_storage(doc: &Element) -> super::StorageStatus {
    let has_list =
        doc.name.eq_ignore_ascii_case("hddList") || doc.find("hddList").is_some() || doc.find("nasList").is_some();
    let mut disks = Vec::new();
    for (tag, label) in [("hdd", "Disk"), ("nas", "Network storage")] {
        let mut items = Vec::new();
        doc.find_all(tag, &mut items);
        for el in items {
            let id = el.child_text("id");
            let own = el.child_text(if tag == "hdd" { "hddName" } else { "ipAddress" });
            let name = if own.trim().is_empty() { format!("{label} {}", id.trim()) } else { own };
            let raw = el.child_text("status");
            disks.push(super::DiskInfo {
                name: name.trim().to_string(),
                state: hik_disk_state(&raw),
                raw_state: raw.trim().to_string(),
                total_bytes: mb(el, "capacity"),
                free_bytes: mb(el, "freeSpace"),
            });
        }
    }
    // Some firmware report the overwrite policy in the same document.
    let mut flags = Vec::new();
    for n in ["overwrite", "overWrite", "isOverwrite", "diskOverwrite"] {
        doc.find_all(n, &mut flags);
    }
    let overwrite = flags.iter().find_map(|e| match e.text.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    });
    super::StorageStatus { recognised: has_list || !disks.is_empty(), disks, overwrite }
}

pub async fn storage(http: &DeviceHttp) -> AppResult<super::StorageStatus> {
    let doc = isapi(http, "/ISAPI/ContentMgmt/Storage")
        .await?
        .ok_or_else(|| AppError::Unsupported("disk status is not available on this device".into()))?;
    Ok(parse_storage(&doc))
}

#[cfg(test)]
mod tests {
    use super::super::http::testserver;
    use super::*;

    #[test]
    fn rename_changes_only_the_channel_name() {
        let xml =
            "<VideoInputChannel><id>2</id><name>Camera 02</name><videoFormat>PAL</videoFormat></VideoInputChannel>";
        assert_eq!(
            replace_name(xml, "Gate <A>").unwrap(),
            "<VideoInputChannel><id>2</id><name>Gate &lt;A&gt;</name><videoFormat>PAL</videoFormat></VideoInputChannel>"
        );
        assert!(replace_name("<x/>", "y").is_none());
    }
    use crate::devices::repo::DeviceCredentials;

    const STORAGE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<storage version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<hddList size="8">
<hdd version="2.0"><id>1</id><hddName>hdd1</hddName><hddPath></hddPath><hddType>SATA</hddType>
<status>ok</status><capacity>953869</capacity><freeSpace>0</freeSpace><property>RW</property></hdd>
<hdd version="2.0"><id>2</id><hddName>hdd2</hddName><status>smartFailed</status></hdd>
<hdd version="2.0"><id>3</id><status>unformatted</status><capacity>abc</capacity></hdd>
</hddList><nasList size="8"></nasList><workMode>group</workMode></storage>"#;

    #[test]
    fn storage_document_is_parsed_tolerantly() {
        use super::super::DiskState as S;
        let s = parse_storage(&xml::parse(STORAGE).unwrap());
        assert!(s.recognised);
        assert_eq!(s.overwrite, None);
        let got: Vec<(&str, S)> = s.disks.iter().map(|d| (d.name.as_str(), d.state)).collect();
        assert_eq!(got, vec![("hdd1", S::Ok), ("hdd2", S::Error), ("Disk 3", S::Unformatted)]);
        assert_eq!(s.disks[0].total_bytes, Some(953_869 * 1024 * 1024));
        assert_eq!(s.disks[0].free_bytes, Some(0));
        assert_eq!(s.disks[2].total_bytes, None, "unparsable capacity stays unknown");

        let none = parse_storage(&xml::parse(r#"<storage><hddList></hddList></storage>"#).unwrap());
        assert!(none.recognised && none.disks.is_empty(), "an empty disk list is 'no disk'");
        let other =
            parse_storage(&xml::parse(r#"<ResponseStatus><statusCode>4</statusCode></ResponseStatus>"#).unwrap());
        assert!(!other.recognised, "an unrelated reply is not read as 'no disk'");
        let ow = parse_storage(
            &xml::parse(r#"<storage><hddList><hdd><id>1</id><status>idle</status></hdd></hddList><overwrite>true</overwrite></storage>"#)
                .unwrap(),
        );
        assert_eq!((ow.disks[0].state, ow.overwrite), (S::Ok, Some(true)));
    }

    #[tokio::test]
    async fn storage_is_read_after_a_digest_challenge() {
        let port = testserver::start(vec![("/ISAPI/ContentMgmt/Storage", 200, STORAGE)], Some("DS-7A08HQHI-K1")).await;
        let creds = DeviceCredentials {
            device_id: 2,
            driver: "hikvision".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        };
        assert_eq!(super::super::storage_status(&creds).await.unwrap().disks.len(), 3);
        let missing = testserver::start(vec![], Some("X")).await;
        let creds = DeviceCredentials { http_port: missing, ..creds };
        assert!(matches!(super::super::storage_status(&creds).await, Err(AppError::Unsupported(_))));
    }

    const INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<DeviceInfo version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<deviceName>Embedded Net DVR</deviceName><model>DS-7A08HQHI-K1</model>
<serialNumber>DS-7A08HQHI-K10820240101AAAAA00000002WCVU</serialNumber>
<firmwareVersion>V4.30.301</firmwareVersion><firmwareReleasedDate>build 210423</firmwareReleasedDate>
<deviceType>IPC</deviceType></DeviceInfo>"#;

    const INPUTS: &str = r#"<VideoInputChannelList version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<VideoInputChannel><id>1</id><inputPort>1</inputPort><videoInputEnabled>true</videoInputEnabled><name>Camera 01</name></VideoInputChannel>
<VideoInputChannel><id>2</id><inputPort>2</inputPort><videoInputEnabled>true</videoInputEnabled><name>Camera 02</name></VideoInputChannel>
</VideoInputChannelList>"#;

    const PROXY: &str = r#"<InputProxyChannelList version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<InputProxyChannel><id>1</id><name>Gate IPC</name></InputProxyChannel></InputProxyChannelList>"#;

    const TIME: &str = r#"<Time version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<timeMode>manual</timeMode><localTime>2026-11-16T13:45:12+05:30</localTime><timeZone>CST-5:30:00</timeZone></Time>"#;

    #[test]
    fn identity_and_time_are_parsed() {
        let id = parse_identity(&xml::parse(INFO).unwrap());
        assert_eq!(id.model, "DS-7A08HQHI-K1");
        assert_eq!(id.serial_number, "DS-7A08HQHI-K10820240101AAAAA00000002WCVU");
        assert_eq!(id.firmware, "V4.30.301 build 210423");
        assert_eq!(parse_time(&xml::parse(TIME).unwrap()).unwrap().to_string(), "2026-11-16 13:45:12");
    }

    #[tokio::test]
    async fn set_time_keeps_the_device_time_zone() {
        let (port, _, log) = testserver::start_recorded(
            vec![(
                "/ISAPI/System/time",
                200,
                r#"<Time xmlns="http://www.hikvision.com/ver20/XMLSchema"><timeMode>manual</timeMode><localTime>2026-11-16T13:45:12+05:30</localTime><timeZone>CST-5:30:00</timeZone></Time>"#,
            )],
            Some("DS-7A08HQHI-K1"),
        )
        .await;
        let creds = DeviceCredentials {
            device_id: 2,
            driver: "hikvision".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        };
        let http = DeviceHttp::new(&creds, std::time::Duration::from_secs(3)).unwrap();
        let t = NaiveDateTime::parse_from_str("2026-11-16 17:32:00", "%Y-%m-%d %H:%M:%S").unwrap();
        set_time(&http, t).await.unwrap();
        let log = log.lock().unwrap();
        let put = log.iter().find(|r| r.starts_with("PUT /ISAPI/System/time\n")).expect("a PUT was sent");
        assert!(put.contains("<timeMode>manual</timeMode>"));
        assert!(put.contains("<localTime>2026-11-16T17:32:00</localTime>"));
        assert!(put.contains("<timeZone>CST-5:30:00</timeZone>"), "the device's zone is kept: {put}");
    }

    #[test]
    fn search_request_and_result() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        let body = search_body(&guid(), 1, t("2026-11-15 20:00:00"), t("2026-11-16 12:00:00"), 0);
        assert!(body.contains("<trackID>101</trackID>"));
        assert!(body.contains("<startTime>2026-11-15T20:00:00Z</startTime>"));
        let id = xml::parse(&body).unwrap().child_text("searchID");
        assert_eq!(id.len(), 36);
        assert_eq!(id.matches('-').count(), 4, "GUID format");

        let result = r#"<CMSearchResult version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<searchID>X</searchID><responseStatus>true</responseStatus><responseStatusStrg>OK</responseStatusStrg><numOfMatches>2</numOfMatches>
<matchList>
<searchMatchItem><sourceID>{0000}</sourceID><trackID>101</trackID>
<timeSpan><startTime>2026-11-15T20:49:44Z</startTime><endTime>2026-11-16T11:07:44Z</endTime></timeSpan>
<mediaSegmentDescriptor><contentType>video</contentType><codecType>H.265</codecType>
<playbackURI>rtsp://192.0.2.227/Streaming/tracks/101/?starttime=20261115T204944Z&amp;endtime=20261116T110744Z&amp;name=00000000025000000&amp;size=1</playbackURI></mediaSegmentDescriptor>
<metadataMatches><metadataDescriptor>recordType.meta.hikvision.com/timing</metadataDescriptor></metadataMatches></searchMatchItem>
<searchMatchItem><trackID>101</trackID><timeSpan><startTime>2026-11-16T11:07:45Z</startTime><endTime>2026-11-16T12:00:00Z</endTime></timeSpan></searchMatchItem>
</matchList></CMSearchResult>"#;
        let (spans, more) = parse_search(&xml::parse(result).unwrap());
        assert!(!more);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].start.to_string(), "2026-11-15 20:49:44");
        assert_eq!(spans[0].kind, "timing");
        assert_eq!(spans[1].kind, "");
    }

    #[test]
    fn ntp_body_uses_ip_or_host_name() {
        assert!(ntp_body("203.0.113.10", 60)
            .contains("<addressingFormatType>ipaddress</addressingFormatType><ipAddress>203.0.113.10</ipAddress>"));
        let b = ntp_body("time.windows.com", 1440);
        assert!(
            b.contains("<hostName>time.windows.com</hostName>")
                && b.contains("<synchronizeInterval>1440</synchronizeInterval>")
        );
        assert!(ntp_body("a<b", 60).contains("a&lt;b"), "escaped");
    }

    #[test]
    fn ip_channels_are_offset_only_beside_analog_inputs() {
        let analog = xml::parse(INPUTS).unwrap();
        let proxy = xml::parse(PROXY).unwrap();
        let hybrid = merge_channels(Some(&analog), Some(&proxy));
        let got: Vec<(i64, &str)> = hybrid.iter().map(|c| (c.number, c.name.as_str())).collect();
        assert_eq!(got, vec![(1, "Camera 01"), (2, "Camera 02"), (33, "Gate IPC")]);
        let nvr = merge_channels(None, Some(&proxy));
        assert_eq!(nvr[0].number, 1);
        assert!(merge_channels(None, None).is_empty());
    }

    #[tokio::test]
    async fn probe_of_analog_dvr_without_input_proxy() {
        let port = testserver::start(
            vec![
                ("/ISAPI/System/deviceInfo", 200, INFO),
                ("/ISAPI/System/Video/inputs/channels", 200, INPUTS),
                ("/ISAPI/System/time", 200, TIME),
                // InputProxy missing: 404, as on pure analog DVRs.
            ],
            Some("DS-7A08HQHI-K1"),
        )
        .await;
        let creds = DeviceCredentials {
            device_id: 2,
            driver: "hikvision".into(),
            host: "127.0.0.1".into(),
            http_port: port,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        };
        let r = super::super::probe(&creds).await.unwrap();
        assert_eq!(r.identity.manufacturer, "Hikvision");
        assert_eq!(r.channels.len(), 2);
        assert!(r.clock_skew_secs.is_some());
        let inputs = super::super::channel_inputs(&creds, &r.channels);
        assert_eq!(inputs[1].main_stream_url, "rtsp://127.0.0.1:554/Streaming/Channels/201");
        assert_eq!(inputs[1].sub_stream_url, "rtsp://127.0.0.1:554/Streaming/Channels/202");
    }
}
