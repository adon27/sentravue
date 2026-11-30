//! ONVIF client: device, media and PTZ services.
//!
//! Only operations Sentravue uses are implemented. Devices are never assumed
//! to support a service: every optional capability is discovered and
//! reported.

pub mod digest;
pub mod discovery;
pub mod soap;
pub mod xml;

use std::time::Duration;

use serde::Serialize;

use self::soap::SoapAuth;
use self::xml::{escape, Element};
use crate::devices::model::{url_host, ChannelInput};
use crate::devices::repo::DeviceCredentials;
use crate::error::{AppError, AppResult};

const DEVICE_WSDL: &str = "http://www.onvif.org/ver10/device/wsdl";
const MEDIA_WSDL: &str = "http://www.onvif.org/ver10/media/wsdl";
const PTZ_WSDL: &str = "http://www.onvif.org/ver20/ptz/wsdl";

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeviceInfo {
    pub manufacturer: String,
    pub model: String,
    pub firmware: String,
    pub serial_number: String,
    pub hardware_id: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Services {
    pub media: Option<String>,
    pub ptz: Option<String>,
    pub events: Option<String>,
    pub search: Option<String>,
    pub replay: Option<String>,
    pub recording: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Profile {
    pub token: String,
    pub name: String,
    pub source_token: String,
    pub encoding: String,
    pub width: i64,
    pub height: i64,
    pub has_ptz: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub token: String,
    pub name: String,
}

pub struct OnvifClient {
    http: reqwest::Client,
    creds: DeviceCredentials,
    device_url: String,
    clock_offset_secs: i64,
    pub services: Services,
}

fn base_url(creds: &DeviceCredentials) -> String {
    let scheme = if creds.use_https { "https" } else { "http" };
    format!("{scheme}://{}:{}", url_host(&creds.host), creds.http_port)
}

/// Rewrites a service address reported by the device so that it always
/// points at the configured device host. Devices behind NAT report internal
/// addresses, and a hostile or misconfigured device must not be able to
/// direct requests (which carry credentials) to another host.
pub fn normalise_xaddr(creds: &DeviceCredentials, xaddr: &str) -> Option<String> {
    let parsed = url::Url::parse(xaddr.split_whitespace().next()?).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let same_host =
        parsed.host_str().map(|h| h.trim_matches(['[', ']']).eq_ignore_ascii_case(&creds.host)).unwrap_or(false);
    let port = if same_host { parsed.port().unwrap_or(creds.http_port) } else { creds.http_port };
    let scheme = if creds.use_https { "https" } else { "http" };
    let mut out = format!("{scheme}://{}:{port}{}", url_host(&creds.host), parsed.path());
    if let Some(q) = parsed.query() {
        out.push('?');
        out.push_str(q);
    }
    Some(out)
}

/// Normalises a stream URI: removes embedded credentials and pins the host
/// to the configured device host.
pub fn normalise_stream_uri(creds: &DeviceCredentials, uri: &str) -> Option<String> {
    let parsed = url::Url::parse(uri.trim()).ok()?;
    if !matches!(parsed.scheme(), "rtsp" | "rtsps") {
        return None;
    }
    let same_host =
        parsed.host_str().map(|h| h.trim_matches(['[', ']']).eq_ignore_ascii_case(&creds.host)).unwrap_or(false);
    let port = if same_host { parsed.port().unwrap_or(creds.rtsp_port) } else { creds.rtsp_port };
    let mut out = format!("{}://{}:{port}{}", parsed.scheme(), url_host(&creds.host), parsed.path());
    if let Some(q) = parsed.query() {
        out.push('?');
        out.push_str(q);
    }
    Some(out)
}

fn parse_utc(el: &Element) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    let utc = el.find("UTCDateTime")?;
    let n = |parent: &str, name: &str| -> Option<u32> { utc.child(parent)?.child_text(name).parse().ok() };
    let year: i32 = utc.child("Date")?.child_text("Year").parse().ok()?;
    chrono::Utc
        .with_ymd_and_hms(
            year,
            n("Date", "Month")?,
            n("Date", "Day")?,
            n("Time", "Hour")?,
            n("Time", "Minute")?,
            n("Time", "Second")?,
        )
        .single()
}

impl OnvifClient {
    /// Connects to the device service, synchronises the clock offset used
    /// for WS-Security and discovers service addresses.
    pub async fn connect(creds: DeviceCredentials, timeout: Duration) -> AppResult<OnvifClient> {
        let http = soap::http_client(creds.use_https, timeout)?;
        let device_url = format!("{}/onvif/device_service", base_url(&creds));
        let mut client = OnvifClient { http, creds, device_url, clock_offset_secs: 0, services: Services::default() };

        // Devices reject UsernameToken digests whose timestamp is far from
        // their own clock, and camera clocks are frequently wrong.
        let body = client
            .call_anonymous(&client.device_url, DEVICE_WSDL, "GetSystemDateAndTime", "<tds:GetSystemDateAndTime/>")
            .await?;
        if let Some(device_time) = parse_utc(&body) {
            client.clock_offset_secs = (device_time - chrono::Utc::now()).num_seconds();
        }

        client.services = client.discover_services().await?;
        Ok(client)
    }

    fn auth(&self) -> SoapAuth<'_> {
        SoapAuth {
            username: &self.creds.username,
            password: &self.creds.password,
            clock_offset_secs: self.clock_offset_secs,
        }
    }

    async fn call_anonymous(&self, url: &str, wsdl: &str, op: &str, body: &str) -> AppResult<Element> {
        soap::call(&self.http, url, &format!("{wsdl}/{op}"), body, None, "").await
    }

    async fn call(&self, url: &str, wsdl: &str, op: &str, body: &str) -> AppResult<Element> {
        let auth = self.auth();
        soap::call(&self.http, url, &format!("{wsdl}/{op}"), body, Some(&auth), "").await
    }

    async fn discover_services(&self) -> AppResult<Services> {
        let mut services = Services::default();
        let body = r#"<tds:GetCapabilities><tds:Category>All</tds:Category></tds:GetCapabilities>"#;
        match self.call(&self.device_url, DEVICE_WSDL, "GetCapabilities", body).await {
            Ok(resp) => {
                let xaddr = |section: &str| {
                    resp.find(section)
                        .and_then(|s| s.child("XAddr"))
                        .and_then(|x| normalise_xaddr(&self.creds, &x.text))
                };
                services.media = xaddr("Media");
                services.ptz = xaddr("PTZ");
                services.events = xaddr("Events");
                // Profile G services are advertised under Extension.
                services.search = xaddr("Search");
                services.replay = xaddr("Replay");
                services.recording = xaddr("Recording");
            }
            Err(AppError::DeviceAuth) => return Err(AppError::DeviceAuth),
            Err(e) => tracing::debug!(error = %e, "GetCapabilities failed; trying GetServices"),
        }
        if services.media.is_none() {
            let body = r#"<tds:GetServices><tds:IncludeCapability>false</tds:IncludeCapability></tds:GetServices>"#;
            let resp = self.call(&self.device_url, DEVICE_WSDL, "GetServices", body).await?;
            let mut list = Vec::new();
            resp.find_all("Service", &mut list);
            for svc in list {
                let ns = svc.child_text("Namespace");
                let addr = normalise_xaddr(&self.creds, &svc.child_text("XAddr"));
                match ns.as_str() {
                    "http://www.onvif.org/ver10/media/wsdl" => services.media = addr,
                    "http://www.onvif.org/ver20/ptz/wsdl" => services.ptz = addr,
                    "http://www.onvif.org/ver10/events/wsdl" => services.events = addr,
                    "http://www.onvif.org/ver10/search/wsdl" => services.search = addr,
                    "http://www.onvif.org/ver10/replay/wsdl" => services.replay = addr,
                    "http://www.onvif.org/ver10/recording/wsdl" => services.recording = addr,
                    _ => {}
                }
            }
        }
        Ok(services)
    }

    pub async fn device_information(&self) -> AppResult<DeviceInfo> {
        let resp =
            self.call(&self.device_url, DEVICE_WSDL, "GetDeviceInformation", "<tds:GetDeviceInformation/>").await?;
        Ok(DeviceInfo {
            manufacturer: resp.text_of("Manufacturer"),
            model: resp.text_of("Model"),
            firmware: resp.text_of("FirmwareVersion"),
            serial_number: resp.text_of("SerialNumber"),
            hardware_id: resp.text_of("HardwareId"),
        })
    }

    fn media_url(&self) -> AppResult<&str> {
        self.services
            .media
            .as_deref()
            .ok_or_else(|| AppError::Unsupported("device does not expose an ONVIF media service".into()))
    }

    fn ptz_url(&self) -> AppResult<&str> {
        self.services
            .ptz
            .as_deref()
            .ok_or_else(|| AppError::Unsupported("device does not expose an ONVIF PTZ service".into()))
    }

    pub async fn profiles(&self) -> AppResult<Vec<Profile>> {
        let resp = self.call(self.media_url()?, MEDIA_WSDL, "GetProfiles", "<trt:GetProfiles/>").await?;
        let mut list = Vec::new();
        resp.find_all("Profiles", &mut list);
        Ok(list
            .into_iter()
            .filter_map(|p| {
                let token = p.attr("token")?.to_string();
                let encoder = p.child("VideoEncoderConfiguration");
                let resolution = encoder.and_then(|e| e.child("Resolution"));
                let dim = |name: &str| resolution.map(|r| r.child_text(name).parse().unwrap_or(0)).unwrap_or(0);
                Some(Profile {
                    token,
                    name: p.child_text("Name"),
                    source_token: p
                        .child("VideoSourceConfiguration")
                        .map(|v| v.child_text("SourceToken"))
                        .unwrap_or_default(),
                    encoding: encoder.map(|e| e.child_text("Encoding")).unwrap_or_default(),
                    width: dim("Width"),
                    height: dim("Height"),
                    has_ptz: p.child("PTZConfiguration").is_some(),
                })
            })
            .collect())
    }

    pub async fn stream_uri(&self, profile_token: &str, udp: bool) -> AppResult<String> {
        let transport = if udp { "UDP" } else { "RTSP" };
        let body = format!(
            "<trt:GetStreamUri><trt:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream>\
             <tt:Transport><tt:Protocol>{transport}</tt:Protocol></tt:Transport></trt:StreamSetup>\
             <trt:ProfileToken>{}</trt:ProfileToken></trt:GetStreamUri>",
            escape(profile_token)
        );
        let resp = self.call(self.media_url()?, MEDIA_WSDL, "GetStreamUri", &body).await?;
        let uri = resp.text_of("Uri");
        normalise_stream_uri(&self.creds, &uri)
            .ok_or_else(|| AppError::Device("device returned an unusable stream address".into()))
    }

    pub async fn snapshot_uri(&self, profile_token: &str) -> AppResult<String> {
        let body = format!(
            "<trt:GetSnapshotUri><trt:ProfileToken>{}</trt:ProfileToken></trt:GetSnapshotUri>",
            escape(profile_token)
        );
        let resp = self.call(self.media_url()?, MEDIA_WSDL, "GetSnapshotUri", &body).await?;
        normalise_xaddr(&self.creds, &resp.text_of("Uri"))
            .ok_or_else(|| AppError::Unsupported("device did not return a snapshot address".into()))
    }

    /// Builds the channel list: one channel per video source, with the
    /// highest-resolution profile as main stream and the lowest as sub.
    pub async fn channels(&self) -> AppResult<Vec<ChannelInput>> {
        let profiles = self.profiles().await?;
        let grouped = group_profiles(&profiles);
        let udp = self.creds.rtsp_transport == "udp";
        let mut out = Vec::with_capacity(grouped.len());
        for (index, group) in grouped.iter().enumerate() {
            let main = group.main;
            let main_url = self.stream_uri(&main.token, udp).await?;
            let (sub_token, sub_url) = match group.sub {
                Some(sub) => match self.stream_uri(&sub.token, udp).await {
                    Ok(u) => (sub.token.clone(), u),
                    Err(e) => {
                        tracing::warn!(error = %e, "sub stream address unavailable");
                        (String::new(), String::new())
                    }
                },
                None => (String::new(), String::new()),
            };
            let number = index as i64 + 1;
            out.push(ChannelInput {
                channel_number: number,
                name: if grouped.len() == 1 && !main.name.is_empty() {
                    main.name.clone()
                } else {
                    format!("Channel {number:02}")
                },
                enabled: true,
                main_stream_url: main_url,
                sub_stream_url: sub_url,
                onvif_main_token: main.token.clone(),
                onvif_sub_token: sub_token,
                ptz_capable: self.services.ptz.is_some() && group.has_ptz,
                // ONVIF reports PTZ itself, so this is a real check result.
                ptz_detected: Some(self.services.ptz.is_some() && group.has_ptz),
                codec: main.encoding.clone(),
                width: main.width,
                height: main.height,
                // A probe never decides where a camera is placed.
                group_id: None,
            });
        }
        Ok(out)
    }

    // ---- PTZ ---------------------------------------------------------------

    /// Starts a continuous move. Velocities are in the range -1.0..=1.0.
    pub async fn ptz_move(&self, profile_token: &str, pan: f32, tilt: f32, zoom: f32) -> AppResult<()> {
        let c = |v: f32| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
        let body = format!(
            "<tptz:ContinuousMove><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:Velocity>\
             <tt:PanTilt x=\"{:.3}\" y=\"{:.3}\"/><tt:Zoom x=\"{:.3}\"/></tptz:Velocity></tptz:ContinuousMove>",
            escape(profile_token),
            c(pan),
            c(tilt),
            c(zoom)
        );
        self.call(self.ptz_url()?, PTZ_WSDL, "ContinuousMove", &body).await.map(|_| ())
    }

    pub async fn ptz_stop(&self, profile_token: &str) -> AppResult<()> {
        let body = format!(
            "<tptz:Stop><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PanTilt>true</tptz:PanTilt>\
             <tptz:Zoom>true</tptz:Zoom></tptz:Stop>",
            escape(profile_token)
        );
        self.call(self.ptz_url()?, PTZ_WSDL, "Stop", &body).await.map(|_| ())
    }

    pub async fn ptz_presets(&self, profile_token: &str) -> AppResult<Vec<Preset>> {
        let body = format!(
            "<tptz:GetPresets><tptz:ProfileToken>{}</tptz:ProfileToken></tptz:GetPresets>",
            escape(profile_token)
        );
        let resp = self.call(self.ptz_url()?, PTZ_WSDL, "GetPresets", &body).await?;
        let mut list = Vec::new();
        resp.find_all("Preset", &mut list);
        Ok(list
            .into_iter()
            .filter_map(|p| {
                let token = p.attr("token")?.to_string();
                let name = p.child_text("Name");
                Some(Preset { name: if name.is_empty() { format!("Preset {token}") } else { name }, token })
            })
            .collect())
    }

    pub async fn ptz_goto_preset(&self, profile_token: &str, preset_token: &str) -> AppResult<()> {
        let body = format!(
            "<tptz:GotoPreset><tptz:ProfileToken>{}</tptz:ProfileToken>\
             <tptz:PresetToken>{}</tptz:PresetToken></tptz:GotoPreset>",
            escape(profile_token),
            escape(preset_token)
        );
        self.call(self.ptz_url()?, PTZ_WSDL, "GotoPreset", &body).await.map(|_| ())
    }

    /// Stores the current position as a preset and returns its token.
    pub async fn ptz_set_preset(&self, profile_token: &str, name: &str) -> AppResult<String> {
        let body = format!(
            "<tptz:SetPreset><tptz:ProfileToken>{}</tptz:ProfileToken>\
             <tptz:PresetName>{}</tptz:PresetName></tptz:SetPreset>",
            escape(profile_token),
            escape(name)
        );
        let resp = self.call(self.ptz_url()?, PTZ_WSDL, "SetPreset", &body).await?;
        Ok(resp.text_of("PresetToken"))
    }

    pub async fn ptz_remove_preset(&self, profile_token: &str, preset_token: &str) -> AppResult<()> {
        let body = format!(
            "<tptz:RemovePreset><tptz:ProfileToken>{}</tptz:ProfileToken>\
             <tptz:PresetToken>{}</tptz:PresetToken></tptz:RemovePreset>",
            escape(profile_token),
            escape(preset_token)
        );
        self.call(self.ptz_url()?, PTZ_WSDL, "RemovePreset", &body).await.map(|_| ())
    }
}

pub struct ProfileGroup<'a> {
    pub main: &'a Profile,
    pub sub: Option<&'a Profile>,
    pub has_ptz: bool,
}

/// Groups media profiles by video source, preserving the order in which
/// sources first appear.
pub fn group_profiles(profiles: &[Profile]) -> Vec<ProfileGroup<'_>> {
    let mut order: Vec<&str> = Vec::new();
    for p in profiles {
        if !order.contains(&p.source_token.as_str()) {
            order.push(&p.source_token);
        }
    }
    order
        .into_iter()
        .filter_map(|source| {
            let members: Vec<&Profile> = profiles.iter().filter(|p| p.source_token == source).collect();
            let area = |p: &&Profile| p.width * p.height;
            // First profile wins ties, which matches vendor ordering
            // (main stream first).
            let main = members.iter().copied().rev().max_by_key(area)?;
            let sub = members.iter().copied().filter(|p| p.token != main.token).min_by_key(area);
            Some(ProfileGroup { main, sub, has_ptz: members.iter().any(|p| p.has_ptz) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> DeviceCredentials {
        DeviceCredentials {
            device_id: 1,
            driver: "onvif".into(),
            host: "192.0.2.10".into(),
            http_port: 8080,
            rtsp_port: 554,
            use_https: false,
            username: "admin".into(),
            password: "pw".into(),
            rtsp_transport: "tcp".into(),
        }
    }

    #[test]
    fn xaddr_is_pinned_to_configured_host() {
        let c = creds();
        assert_eq!(
            normalise_xaddr(&c, "http://192.0.2.10:8899/onvif/media").as_deref(),
            Some("http://192.0.2.10:8899/onvif/media")
        );
        // NAT: internal address reported; host and port come from config.
        assert_eq!(
            normalise_xaddr(&c, "http://10.0.0.5/onvif/media_service").as_deref(),
            Some("http://192.0.2.10:8080/onvif/media_service")
        );
        // A device cannot redirect credentialed requests elsewhere.
        assert_eq!(
            normalise_xaddr(&c, "http://attacker.example/steal").as_deref(),
            Some("http://192.0.2.10:8080/steal")
        );
        assert!(normalise_xaddr(&c, "file:///etc/passwd").is_none());
        assert!(normalise_xaddr(&c, "").is_none());
    }

    #[test]
    fn stream_uri_is_sanitised() {
        let c = creds();
        assert_eq!(
            normalise_stream_uri(&c, "rtsp://admin:secret@10.0.0.5:8554/Streaming/Channels/101?transportmode=unicast")
                .as_deref(),
            Some("rtsp://192.0.2.10:554/Streaming/Channels/101?transportmode=unicast")
        );
        assert_eq!(
            normalise_stream_uri(&c, "rtsp://192.0.2.10:8554/live").as_deref(),
            Some("rtsp://192.0.2.10:8554/live")
        );
        assert!(normalise_stream_uri(&c, "http://192.0.2.10/video").is_none());
    }

    fn profile(token: &str, source: &str, w: i64, h: i64, ptz: bool) -> Profile {
        Profile {
            token: token.into(),
            name: token.into(),
            source_token: source.into(),
            encoding: "H264".into(),
            width: w,
            height: h,
            has_ptz: ptz,
        }
    }

    #[test]
    fn profiles_group_into_channels() {
        let profiles = vec![
            profile("a-main", "src1", 1920, 1080, false),
            profile("a-sub", "src1", 640, 360, false),
            profile("a-third", "src1", 1280, 720, false),
            profile("b-main", "src2", 2560, 1440, true),
            profile("b-sub", "src2", 704, 576, false),
            profile("c-only", "src3", 1280, 720, false),
        ];
        let groups = group_profiles(&profiles);
        assert_eq!(groups.len(), 3);
        assert_eq!((groups[0].main.token.as_str(), groups[0].sub.unwrap().token.as_str()), ("a-main", "a-sub"));
        assert_eq!((groups[1].main.token.as_str(), groups[1].sub.unwrap().token.as_str()), ("b-main", "b-sub"));
        assert!(groups[1].has_ptz && !groups[0].has_ptz);
        assert_eq!(groups[2].main.token, "c-only");
        assert!(groups[2].sub.is_none());
    }

    #[test]
    fn equal_resolution_profiles_prefer_the_first_as_main() {
        let profiles = vec![profile("first", "s", 1920, 1080, false), profile("second", "s", 1920, 1080, false)];
        let groups = group_profiles(&profiles);
        assert_eq!(groups[0].main.token, "first");
        assert_eq!(groups[0].sub.unwrap().token, "second");
    }

    #[test]
    fn device_clock_is_parsed() {
        let xml = r#"<Body><GetSystemDateAndTimeResponse><SystemDateAndTime><UTCDateTime>
            <Time><Hour>7</Hour><Minute>50</Minute><Second>45</Second></Time>
            <Date><Year>2010</Year><Month>9</Month><Day>16</Day></Date>
            </UTCDateTime></SystemDateAndTime></GetSystemDateAndTimeResponse></Body>"#;
        let t = parse_utc(&xml::parse(xml).unwrap()).unwrap();
        assert_eq!(t.to_rfc3339(), "2010-09-16T07:50:45+00:00");
    }
}
