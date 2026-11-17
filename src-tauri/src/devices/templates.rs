//! Manufacturer RTSP address schemes.
//!
//! These are the publicly documented live-stream URL formats. They allow
//! channels of a recorder to be registered without a proprietary SDK. The
//! formats can differ between firmware generations; when a device supports
//! ONVIF, probing it gives authoritative addresses.

use crate::devices::model::url_host;

/// Returns `(main, sub)` stream addresses for channel `n` (1-based), or
/// `None` when no scheme is known for the driver.
pub fn stream_urls(driver: &str, host: &str, rtsp_port: u16, n: i64) -> Option<(String, String)> {
    let base = format!("rtsp://{}:{rtsp_port}", url_host(host));
    match driver {
        // Dahua: subtype 0 = main stream, 1 = sub stream.
        "dahua" => Some((
            format!("{base}/cam/realmonitor?channel={n}&subtype=0"),
            format!("{base}/cam/realmonitor?channel={n}&subtype=1"),
        )),
        // Hikvision: <channel><stream>, where stream 01 = main, 02 = sub.
        "hikvision" => Some((format!("{base}/Streaming/Channels/{n}01"), format!("{base}/Streaming/Channels/{n}02"))),
        _ => None,
    }
}

/// RTSP address that plays channel `n` from the recorder's own storage,
/// from `start` to `end` in the recorder's clock. `sub` selects the sub
/// stream where the recorder recorded one.
///
/// - Dahua: `/cam/playback?channel=N&subtype=S&starttime=Y_M_D_h_m_s&endtime=...`
/// - Hikvision: `/Streaming/tracks/N01?starttime=YYYYMMDDThhmmssZ&endtime=...`.
///   The trailing `Z` is part of the format; the time is the recorder's
///   local time (verified on .227: search results use the same form).
///
/// Both forms are from the vendors' documents; the Hikvision path was
/// confirmed to exist on .227/.228 (401, not 404), the Dahua one is untested.
pub fn playback_url(
    driver: &str,
    host: &str,
    rtsp_port: u16,
    n: i64,
    sub: bool,
    start: chrono::NaiveDateTime,
    end: chrono::NaiveDateTime,
) -> Option<String> {
    let base = format!("rtsp://{}:{rtsp_port}", url_host(host));
    match driver {
        "dahua" => {
            let f = |t: chrono::NaiveDateTime| t.format("%Y_%m_%d_%H_%M_%S").to_string();
            Some(format!(
                "{base}/cam/playback?channel={n}&subtype={}&starttime={}&endtime={}",
                u8::from(sub),
                f(start),
                f(end)
            ))
        }
        "hikvision" => {
            let f = |t: chrono::NaiveDateTime| t.format("%Y%m%dT%H%M%SZ").to_string();
            Some(format!(
                "{base}/Streaming/tracks/{n}{:02}?starttime={}&endtime={}",
                if sub { 2 } else { 1 },
                f(start),
                f(end)
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_schemes() {
        let t = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        let (a, b) = (t("2026-11-16 08:00:00"), t("2026-11-16 09:30:15"));
        assert_eq!(
            playback_url("dahua", "192.0.2.68", 554, 6, false, a, b).unwrap(),
            "rtsp://192.0.2.68:554/cam/playback?channel=6&subtype=0&starttime=2026_11_16_08_00_00&endtime=2026_11_16_09_30_15"
        );
        assert_eq!(
            playback_url("hikvision", "192.0.2.227", 554, 1, true, a, b).unwrap(),
            "rtsp://192.0.2.227:554/Streaming/tracks/102?starttime=20261116T080000Z&endtime=20261116T093015Z"
        );
        assert!(playback_url("onvif", "h", 554, 1, false, a, b).is_none());
        let u = playback_url("dahua", "fe80::1", 554, 1, false, a, b).unwrap();
        assert!(crate::devices::model::validate_stream_url("u", &u).is_ok(), "{u}");
    }

    #[test]
    fn known_schemes() {
        let (m, s) = stream_urls("dahua", "192.0.2.5", 554, 3).unwrap();
        assert_eq!(m, "rtsp://192.0.2.5:554/cam/realmonitor?channel=3&subtype=0");
        assert_eq!(s, "rtsp://192.0.2.5:554/cam/realmonitor?channel=3&subtype=1");
        let (m, s) = stream_urls("hikvision", "nvr.local", 8554, 12).unwrap();
        assert_eq!(m, "rtsp://nvr.local:8554/Streaming/Channels/1201");
        assert_eq!(s, "rtsp://nvr.local:8554/Streaming/Channels/1202");
        assert!(stream_urls("rtsp", "h", 554, 1).is_none());
        assert!(stream_urls("onvif", "h", 554, 1).is_none());
    }

    #[test]
    fn generated_addresses_pass_stream_url_validation() {
        for driver in ["dahua", "hikvision"] {
            let (m, s) = stream_urls(driver, "fe80::1", 554, 1).unwrap();
            for u in [m, s] {
                assert!(crate::devices::model::validate_stream_url("u", &u).is_ok(), "{u}");
            }
        }
    }
}
