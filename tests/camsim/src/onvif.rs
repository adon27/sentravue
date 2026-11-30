//! Simulated ONVIF device: Device, Media and PTZ services over SOAP/HTTP
//! with WS-Security UsernameToken (digest) authentication.
//!
//! Requests are recognised by operation name; this is a test double, not a
//! general SOAP implementation.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
pub struct OnvifConfig {
    pub channels: u32,
    pub rtsp_port: u16,
    pub username: String,
    pub password: String,
    /// Channels (1-based) that report PTZ support.
    pub ptz_channels: Vec<u32>,
    /// Host name the device reports in its service addresses. Real devices
    /// behind NAT report an internal address; tests use this to check that
    /// the client does not follow it.
    pub advertised_host: String,
    /// Seconds added to the device clock (cameras often have wrong clocks).
    pub clock_skew_secs: i64,
}

#[derive(Default)]
pub struct OnvifState {
    /// PTZ commands received, in order, e.g. `move ch1_main 0.500 0.000 0.000`.
    pub ptz_log: Mutex<Vec<String>>,
    pub presets: Mutex<Vec<(String, String)>>,
    next_preset: AtomicU32,
    pub requests: AtomicU32,
}

pub struct OnvifServer {
    pub port: u16,
    pub state: Arc<OnvifState>,
}

pub async fn start(bind: &str, port: u16, config: OnvifConfig) -> std::io::Result<OnvifServer> {
    let listener = TcpListener::bind((bind, port)).await?;
    let port = listener.local_addr()?.port();
    let state = Arc::new(OnvifState::default());
    state.presets.lock().unwrap().push(("1".into(), "Home".into()));
    state.next_preset.store(2, Ordering::SeqCst);
    let st = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else { continue };
            let (st, config) = (st.clone(), config.clone());
            tokio::spawn(async move {
                let _ = serve(socket, port, &st, &config).await;
            });
        }
    });
    Ok(OnvifServer { port, state })
}

/// Text content of the first element whose local name is `name`.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = xml[from..].find(name) {
        let at = from + i;
        let before = xml[..at].chars().next_back();
        let after = xml[at + name.len()..].chars().next();
        from = at + name.len();
        if !matches!(before, Some('<') | Some(':')) || !matches!(after, Some('>') | Some(' ')) {
            continue;
        }
        // Must be an opening tag.
        let tag_start = xml[..at].rfind('<')?;
        if xml[tag_start..].starts_with("</") {
            continue;
        }
        let open_end = xml[at..].find('>')? + at;
        let close = xml[open_end..].find("</")? + open_end;
        return Some(xml[open_end + 1..close].trim());
    }
    None
}

fn attribute<'a>(xml: &'a str, tag: &str, attr: &str) -> Option<&'a str> {
    let at = xml.find(tag)?;
    let end = xml[at..].find('>')? + at;
    let key = format!("{attr}=\"");
    let start = xml[at..end].find(&key)? + at + key.len();
    let stop = xml[start..end].find('"')? + start;
    Some(&xml[start..stop])
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn authenticated(body: &str, config: &OnvifConfig) -> bool {
    let (Some(user), Some(digest), Some(nonce), Some(created)) =
        (element(body, "Username"), element(body, "Password"), element(body, "Nonce"), element(body, "Created"))
    else {
        return false;
    };
    if unescape(user) != config.username {
        return false;
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let Ok(nonce) = b64.decode(nonce) else { return false };
    // Like real devices, reject tokens whose timestamp is far from the
    // device clock.
    let Ok(created_at) = chrono::DateTime::parse_from_rfc3339(created) else { return false };
    let device_now = chrono::Utc::now() + chrono::Duration::seconds(config.clock_skew_secs);
    if (device_now - created_at.with_timezone(&chrono::Utc)).num_seconds().abs() > 30 {
        return false;
    }
    let mut h = Sha1::new();
    h.update(&nonce);
    h.update(created.as_bytes());
    h.update(config.password.as_bytes());
    b64.encode(h.finalize()) == digest
}

fn envelope(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><SOAP-ENV:Envelope xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:ter="http://www.onvif.org/ver10/error"><SOAP-ENV:Body>{body}</SOAP-ENV:Body></SOAP-ENV:Envelope>"#
    )
}

fn fault(subcode: &str, reason: &str) -> String {
    envelope(&format!(
        "<SOAP-ENV:Fault><SOAP-ENV:Code><SOAP-ENV:Value>SOAP-ENV:Sender</SOAP-ENV:Value><SOAP-ENV:Subcode>\
         <SOAP-ENV:Value>{subcode}</SOAP-ENV:Value></SOAP-ENV:Subcode></SOAP-ENV:Code><SOAP-ENV:Reason>\
         <SOAP-ENV:Text xml:lang=\"en\">{reason}</SOAP-ENV:Text></SOAP-ENV:Reason></SOAP-ENV:Fault>"
    ))
}

fn profiles(config: &OnvifConfig) -> String {
    let mut out = String::from("<trt:GetProfilesResponse>");
    for n in 1..=config.channels {
        for (kind, (w, h)) in [("main", crate::rtsp::MAIN), ("sub", crate::rtsp::SUB)] {
            let ptz = if kind == "main" && config.ptz_channels.contains(&n) {
                format!("<tt:PTZConfiguration token=\"ptz{n}\"><tt:Name>PTZ</tt:Name><tt:NodeToken>node{n}</tt:NodeToken></tt:PTZConfiguration>")
            } else {
                String::new()
            };
            out.push_str(&format!(
                "<trt:Profiles token=\"ch{n}_{kind}\" fixed=\"true\"><tt:Name>Channel {n} {kind}</tt:Name>\
                 <tt:VideoSourceConfiguration token=\"vsc{n}\"><tt:Name>Source {n}</tt:Name><tt:SourceToken>vs{n}</tt:SourceToken></tt:VideoSourceConfiguration>\
                 <tt:VideoEncoderConfiguration token=\"vec{n}_{kind}\"><tt:Name>Encoder</tt:Name><tt:Encoding>H264</tt:Encoding>\
                 <tt:Resolution><tt:Width>{w}</tt:Width><tt:Height>{h}</tt:Height></tt:Resolution></tt:VideoEncoderConfiguration>{ptz}</trt:Profiles>"
            ));
        }
    }
    out.push_str("</trt:GetProfilesResponse>");
    out
}

fn handle(body: &str, own_port: u16, state: &OnvifState, config: &OnvifConfig) -> (u16, String) {
    state.requests.fetch_add(1, Ordering::SeqCst);
    let has = |op: &str| body.contains(&format!(":{op}")) || body.contains(&format!("<{op}"));

    if has("GetSystemDateAndTime") {
        use chrono::{Datelike, Timelike};
        let t = chrono::Utc::now() + chrono::Duration::seconds(config.clock_skew_secs);
        return (
            200,
            envelope(&format!(
                "<tds:GetSystemDateAndTimeResponse><tds:SystemDateAndTime><tt:DateTimeType>NTP</tt:DateTimeType>\
                 <tt:UTCDateTime><tt:Time><tt:Hour>{}</tt:Hour><tt:Minute>{}</tt:Minute><tt:Second>{}</tt:Second></tt:Time>\
                 <tt:Date><tt:Year>{}</tt:Year><tt:Month>{}</tt:Month><tt:Day>{}</tt:Day></tt:Date></tt:UTCDateTime>\
                 </tds:SystemDateAndTime></tds:GetSystemDateAndTimeResponse>",
                t.hour(),
                t.minute(),
                t.second(),
                t.year(),
                t.month(),
                t.day()
            )),
        );
    }
    if !authenticated(body, config) {
        return (400, fault("ter:NotAuthorized", "Sender not Authorized"));
    }
    let profile = element(body, "ProfileToken").map(unescape).unwrap_or_default();
    let base = format!("http://{}:{own_port}/onvif", config.advertised_host);

    let response = if has("GetCapabilities") {
        format!(
            "<tds:GetCapabilitiesResponse><tds:Capabilities>\
             <tt:Device><tt:XAddr>{base}/device_service</tt:XAddr></tt:Device>\
             <tt:Events><tt:XAddr>{base}/event_service</tt:XAddr></tt:Events>\
             <tt:Media><tt:XAddr>{base}/media_service</tt:XAddr></tt:Media>{}\
             </tds:Capabilities></tds:GetCapabilitiesResponse>",
            if config.ptz_channels.is_empty() {
                String::new()
            } else {
                format!("<tt:PTZ><tt:XAddr>{base}/ptz_service</tt:XAddr></tt:PTZ>")
            }
        )
    } else if has("GetDeviceInformation") {
        "<tds:GetDeviceInformationResponse><tds:Manufacturer>Sentravue Simulator</tds:Manufacturer>\
         <tds:Model>SIM-NVR &amp; Test</tds:Model><tds:FirmwareVersion>1.0.0</tds:FirmwareVersion>\
         <tds:SerialNumber>SIM0001</tds:SerialNumber><tds:HardwareId>sim</tds:HardwareId></tds:GetDeviceInformationResponse>"
            .to_string()
    } else if has("GetProfiles") {
        profiles(config)
    } else if has("GetStreamUri") {
        let Some((channel, kind)) = profile.strip_prefix("ch").and_then(|p| p.split_once('_')) else {
            return (400, fault("ter:NoProfile", "Unknown profile"));
        };
        // Real devices often embed credentials or internal addresses here.
        format!(
            "<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://{}:{}/ch{channel}/{kind}</tt:Uri>\
             <tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot>\
             <tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetStreamUriResponse>",
            config.advertised_host, config.rtsp_port
        )
    } else if has("ContinuousMove") {
        let x = attribute(body, "PanTilt", "x").unwrap_or("0");
        let y = attribute(body, "PanTilt", "y").unwrap_or("0");
        let z = attribute(body, "Zoom", "x").unwrap_or("0");
        state.ptz_log.lock().unwrap().push(format!("move {profile} {x} {y} {z}"));
        "<tptz:ContinuousMoveResponse/>".to_string()
    } else if has("GotoPreset") {
        let token = element(body, "PresetToken").map(unescape).unwrap_or_default();
        if !state.presets.lock().unwrap().iter().any(|(t, _)| *t == token) {
            return (400, fault("ter:NoToken", "Preset does not exist"));
        }
        state.ptz_log.lock().unwrap().push(format!("goto {profile} {token}"));
        "<tptz:GotoPresetResponse/>".to_string()
    } else if has("RemovePreset") {
        let token = element(body, "PresetToken").map(unescape).unwrap_or_default();
        state.presets.lock().unwrap().retain(|(t, _)| *t != token);
        state.ptz_log.lock().unwrap().push(format!("remove {profile} {token}"));
        "<tptz:RemovePresetResponse/>".to_string()
    } else if has("SetPreset") {
        let name = element(body, "PresetName").map(unescape).unwrap_or_default();
        let token = state.next_preset.fetch_add(1, Ordering::SeqCst).to_string();
        state.presets.lock().unwrap().push((token.clone(), name));
        format!("<tptz:SetPresetResponse><tptz:PresetToken>{token}</tptz:PresetToken></tptz:SetPresetResponse>")
    } else if has("GetPresets") {
        let list: String = state
            .presets
            .lock()
            .unwrap()
            .iter()
            .map(|(t, n)| {
                format!(
                    "<tptz:Preset token=\"{t}\"><tt:Name>{}</tt:Name></tptz:Preset>",
                    n.replace('&', "&amp;").replace('<', "&lt;")
                )
            })
            .collect();
        format!("<tptz:GetPresetsResponse>{list}</tptz:GetPresetsResponse>")
    } else if has("Stop") {
        state.ptz_log.lock().unwrap().push(format!("stop {profile}"));
        "<tptz:StopResponse/>".to_string()
    } else {
        return (400, fault("ter:ActionNotSupported", "Optional Action Not Implemented"));
    };
    (200, envelope(&response))
}

async fn serve(socket: TcpStream, own_port: u16, state: &OnvifState, config: &OnvifConfig) -> std::io::Result<()> {
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let mut length = 0usize;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).await? == 0 {
                return Ok(());
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((k, v)) = header.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; length.min(1 << 20)];
        reader.read_exact(&mut body).await?;
        let body = String::from_utf8_lossy(&body);
        let (status, response) =
            if line.starts_with("POST") { handle(&body, own_port, state, config) } else { (405, String::new()) };
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            _ => "Method Not Allowed",
        };
        let head = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            response.len()
        );
        write.write_all(head.as_bytes()).await?;
        write.write_all(response.as_bytes()).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_and_attribute_extraction() {
        let xml = r#"<s:Body><tptz:ContinuousMove><tptz:ProfileToken>ch1_main</tptz:ProfileToken><tptz:Velocity><tt:PanTilt x="0.500" y="-1.000"/><tt:Zoom x="0.250"/></tptz:Velocity></tptz:ContinuousMove></s:Body>"#;
        assert_eq!(element(xml, "ProfileToken"), Some("ch1_main"));
        assert_eq!(attribute(xml, "PanTilt", "x"), Some("0.500"));
        assert_eq!(attribute(xml, "PanTilt", "y"), Some("-1.000"));
        assert_eq!(attribute(xml, "Zoom", "x"), Some("0.250"));
        assert_eq!(element(xml, "Missing"), None);
    }
}
