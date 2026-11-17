//! End-to-end tests: a local streaming server plays a recorder's alarm
//! stream and the alarms must land in the event table with the right
//! device and channel.

use std::sync::atomic::Ordering::SeqCst;

use super::*;
use crate::devices::drivers::http::testserver::{self, Script};
use crate::devices::model::{ChannelInput, DeviceInput};
use crate::events::Event;

async fn core() -> (Arc<Core>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::open_in_memory().await.unwrap();
    // These tests cover every alarm type, including those off by default.
    for (key, _) in crate::events::ALERT_GROUPS {
        crate::settings::set(&db, key, "true").await.unwrap();
    }
    let core = Core::start_with_db(db, crate::app::AppPaths::new(dir.path())).await.unwrap();
    core.device_events.set_timing(fast());
    (core, dir)
}

fn fast() -> Timing {
    Timing {
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_millis(200),
        pause_poll: Duration::from_millis(50),
        ..Timing::default()
    }
}

fn device(driver: &str, port: u16) -> DeviceInput {
    DeviceInput {
        name: format!("{driver} recorder"),
        kind: "hybrid_dvr".into(),
        driver: driver.into(),
        host: "127.0.0.1".into(),
        http_port: port as i64,
        rtsp_port: 554,
        use_https: false,
        username: "viewer".into(),
        password: Some("pw-1".into()),
        rtsp_transport: "tcp".into(),
        group_id: None,
        enabled: true,
        notes: String::new(),
        manufacturer: String::new(),
        model: String::new(),
    }
}

async fn add_channel(core: &Core, device_id: i64, number: i64, name: &str) -> i64 {
    repo::create_channel(
        &core.db,
        device_id,
        ChannelInput {
            channel_number: number,
            name: name.into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:554/cam/realmonitor?channel={number}&subtype=0"),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

/// Alarm events (not the supervisor's status events) recorded so far.
async fn alarms(core: &Core) -> Vec<Event> {
    let mut all = core.events.list(&Default::default(), None).await.unwrap();
    all.retain(|e| e.source == "device");
    all.reverse();
    all
}

async fn wait_for(core: &Core, n: usize) -> Vec<Event> {
    for _ in 0..100 {
        let got = alarms(core).await;
        if got.len() >= n {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    alarms(core).await
}

fn dahua_part(body: &str) -> Vec<u8> {
    format!("--myboundary\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}\r\n\r\n", body.len())
        .into_bytes()
}

fn hik_part(event_type: &str, state: &str, channel: &str) -> Vec<u8> {
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<EventNotificationAlert version=\"2.0\" \
         xmlns=\"http://www.hikvision.com/ver20/XMLSchema\">\r\n<ipAddress>192.0.2.27</ipAddress>\r\n\
         {channel}\r\n<dateTime>2026-11-16T13:45:00+05:30</dateTime>\r\n<eventType>{event_type}</eventType>\r\n\
         <eventState>{state}</eventState>\r\n<eventDescription>{event_type} alarm</eventDescription>\r\n\
         </EventNotificationAlert>\r\n"
    );
    format!(
        "--boundary\r\nContent-Type: application/xml; charset=\"UTF-8\"\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    )
    .into_bytes()
}

/// Splits a byte string at awkward places, to exercise reassembly.
fn ragged(data: Vec<u8>) -> Vec<(u64, Vec<u8>)> {
    data.chunks(17).map(|c| (1, c.to_vec())).collect()
}

#[tokio::test]
async fn dahua_alarms_land_on_the_right_channels() {
    let (core, _dir) = core().await;
    let mut stream = Vec::new();
    stream.extend(dahua_part("Heartbeat"));
    stream.extend(dahua_part("Code=VideoMotion;action=Start;index=0"));
    stream.extend(dahua_part("Code=VideoMotion;action=Start;index=0"));
    stream.extend(dahua_part("Code=NewFile;action=Pulse;index=0"));
    stream.extend(dahua_part("Code=CrossLineDetection;action=Start;index=3;data={\n   \"Name\" : \"Gate line\"\n}"));
    stream.extend(dahua_part("Code=StorageFailure;action=Start;index=0"));
    stream.extend(dahua_part("Code=VideoMotion;action=Stop;index=0"));
    stream.extend(dahua_part("Code=VideoLoss;action=Start;index=7"));
    let script = Script {
        content_type: "multipart/x-mixed-replace; boundary=myboundary",
        chunks: ragged(stream),
        hold_open: true,
    };
    let (port, hits) = testserver::start_streaming(DAHUA_PATH, Some("Login to X"), script).await;
    let d = repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    let gate = add_channel(&core, d.id, 1, "Gate").await;
    let parking = add_channel(&core, d.id, 4, "Parking").await;

    assert_eq!(core.device_events.sync(&core).await.unwrap(), 1);
    let got = wait_for(&core, 4).await;
    let summary: Vec<(&str, Option<i64>)> = got.iter().map(|e| (e.kind.as_str(), e.channel_id)).collect();
    assert_eq!(
        summary,
        [
            (kind::MOTION, Some(gate)),
            (kind::LINE_CROSS, Some(parking)),
            (kind::DISK_ERROR, None),
            (kind::DEVICE_VIDEO_LOSS, None),
        ],
        "repeat folded, housekeeping code dropped, disk error belongs to the recorder"
    );
    assert!(got.iter().all(|e| e.device_id == Some(d.id)));
    assert_eq!(got[0].message, "Motion detected on Gate (dahua recorder)");
    assert_eq!(got[2].severity, "critical");
    assert_eq!(got[3].message, "Video loss reported by the recorder on channel 8 of dahua recorder");
    let details: serde_json::Value = serde_json::from_str(&got[1].details).unwrap();
    assert_eq!(details["code"], "CrossLineDetection");
    assert_eq!(details["channel_number"], 4);

    let status = core.device_events.status_of(d.id).unwrap();
    assert_eq!(status.state, "connected");
    assert_eq!(status.events, 4);
    assert_eq!(hits.load(SeqCst), 2, "one challenge and one authenticated subscription");
}

#[tokio::test]
async fn hikvision_alarms_land_on_the_right_channels() {
    let (core, _dir) = core().await;
    let mut stream = Vec::new();
    stream.extend(hik_part("videoloss", "inactive", "<channelID>1</channelID>"));
    stream.extend(hik_part("VMD", "active", "<channelID>2</channelID>"));
    stream.extend(hik_part("VMD", "active", "<channelID>2</channelID>"));
    stream.extend(hik_part("videoloss", "inactive", "<channelID>1</channelID>"));
    stream.extend(hik_part("shelteralarm", "active", "<channelID>1</channelID>"));
    stream.extend(hik_part("diskfull", "active", ""));
    stream.extend(hik_part("VMD", "active", "<channelID>34</channelID><dynChannelID>2</dynChannelID>"));
    let script = Script { content_type: "multipart/mixed; boundary=boundary", chunks: ragged(stream), hold_open: true };
    let (port, _) = testserver::start_streaming(HIKVISION_PATH, Some("DS-7208"), script).await;
    let d = repo::create_device(&core.db, device("hikvision", port)).await.unwrap();
    let lobby = add_channel(&core, d.id, 1, "Lobby").await;
    let stairs = add_channel(&core, d.id, 2, "Stairs").await;
    let ip_cam = add_channel(&core, d.id, 34, "IP camera 2").await;

    core.device_events.sync(&core).await.unwrap();
    let got = wait_for(&core, 4).await;
    let summary: Vec<(&str, Option<i64>)> = got.iter().map(|e| (e.kind.as_str(), e.channel_id)).collect();
    assert_eq!(
        summary,
        [
            (kind::MOTION, Some(stairs)),
            (kind::TAMPER, Some(lobby)),
            (kind::DISK_FULL, None),
            (kind::MOTION, Some(ip_cam)),
        ],
        "heartbeats ignored, repeat folded"
    );
}

#[tokio::test]
async fn no_connection_while_the_device_password_is_rejected() {
    let (core, _dir) = core().await;
    let script = Script { content_type: "multipart/mixed; boundary=boundary", chunks: vec![], hold_open: true };
    let (port, hits) = testserver::start_streaming(HIKVISION_PATH, Some("X"), script).await;
    let d = repo::create_device(&core.db, device("hikvision", port)).await.unwrap();
    repo::set_device_status(&core.db, d.id, "auth_failed", "rejected").await.unwrap();
    core.device_events.sync(&core).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(hits.load(SeqCst), 0, "no login attempt reached the device");
    assert_eq!(core.device_events.status_of(d.id).unwrap().state, "paused");

    // Once the supervisor sees the device accept the login again, the
    // subscription connects.
    repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
    for _ in 0..40 {
        if hits.load(SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hits.load(SeqCst) > 0);
}

#[tokio::test]
async fn refused_subscription_stops_until_the_settings_change() {
    let (core, _dir) = core().await;
    let script = Script { content_type: "text/plain", chunks: vec![], hold_open: false };
    let (port, hits) = testserver::start_streaming(DAHUA_PATH, Some("reject"), script).await;
    let d = repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    core.device_events.sync(&core).await.unwrap();
    let got = wait_for(&core, 1).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].kind, kind::ALARM_SUBSCRIPTION_REFUSED);
    // Backoff in this test is 50 ms: a retrying task would have tried again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    core.device_events.sync(&core).await.unwrap();
    assert_eq!(hits.load(SeqCst), 2, "one refused login, then no more");
    assert_eq!(core.device_events.status_of(d.id).unwrap().state, "paused");

    // A new password restarts the subscription.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut input = device("dahua", port);
    input.password = Some("pw-2".into());
    repo::update_device(&core.db, d.id, input).await.unwrap();
    core.device_events.sync(&core).await.unwrap();
    for _ in 0..40 {
        if hits.load(SeqCst) > 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hits.load(SeqCst) > 2);
}

#[tokio::test]
async fn dropped_stream_reconnects_and_repeats_are_folded() {
    let (core, _dir) = core().await;
    // Each connection sends the same alarm and hangs up.
    let script = Script {
        content_type: "multipart/x-mixed-replace; boundary=myboundary",
        chunks: vec![(0, dahua_part("Code=VideoBlind;action=Start;index=1"))],
        hold_open: false,
    };
    let (port, hits) = testserver::start_streaming(DAHUA_PATH, None, script).await;
    let d = repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    let ch = add_channel(&core, d.id, 2, "Corridor").await;
    core.device_events.sync(&core).await.unwrap();
    for _ in 0..60 {
        if hits.load(SeqCst) >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hits.load(SeqCst) >= 3, "reconnected after the stream dropped");
    let got = alarms(&core).await;
    assert_eq!(got.len(), 1, "the same alarm again within seconds is one event");
    assert_eq!((got[0].kind.as_str(), got[0].channel_id), (kind::TAMPER, Some(ch)));
}

/// Older Dahua firmware sends no heartbeat: its quiet stream is kept open
/// instead of being dropped (and logged in to again) every 30 s.
#[tokio::test]
async fn quiet_dahua_stream_without_heartbeats_is_kept_open() {
    let (core, _dir) = core().await;
    core.device_events.set_timing(Timing {
        idle_dahua: Duration::from_millis(100),
        idle_quiet: Duration::from_secs(60),
        ..fast()
    });
    let script =
        Script { content_type: "multipart/x-mixed-replace; boundary=myboundary", chunks: vec![], hold_open: true };
    let (port, hits) = testserver::start_streaming(DAHUA_PATH, None, script).await;
    let d = repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    core.device_events.sync(&core).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(hits.load(SeqCst), 1, "one login, not one per heartbeat timeout");
    assert_eq!(core.device_events.status_of(d.id).unwrap().state, "connected");
}

/// A recorder that answers the full request with 400 is asked without the
/// heartbeat parameter next, and its alarms arrive; the log says what the
/// recorder replied.
#[tokio::test]
async fn dahua_recorder_refusing_the_heartbeat_form_is_asked_plainly() {
    let (core, _dir) = core().await;
    let script = Script {
        content_type: "multipart/x-mixed-replace; boundary=myboundary",
        chunks: vec![(0, dahua_part("Code=VideoBlind;action=Start;index=0"))],
        hold_open: true,
    };
    let (port, _) = testserver::start_streaming(DAHUA_PATH_PLAIN, None, script).await;
    let d = repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    let ch = add_channel(&core, d.id, 1, "Gate").await;
    core.device_events.sync(&core).await.unwrap();
    let got = wait_for(&core, 1).await;
    assert_eq!(got.len(), 1, "alarms arrive over the plain form");
    assert_eq!((got[0].kind.as_str(), got[0].channel_id), (kind::TAMPER, Some(ch)));
}

#[tokio::test]
async fn refused_alarm_request_reports_what_the_recorder_said() {
    let script = Script { content_type: "text/plain", chunks: vec![], hold_open: false };
    let (port, _) = testserver::start_streaming("/elsewhere", None, script).await;
    let (core, _dir) = core().await;
    let d = repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    core.device_events.sync(&core).await.unwrap();
    let mut detail = String::new();
    for _ in 0..60 {
        if let Some(s) = core.device_events.status_of(d.id).filter(|s| s.state == "waiting") {
            detail = s.detail;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(detail.contains("HTTP 400") && detail.contains("Bad Request!"), "{detail}");
}

/// Once a stream has sent a heartbeat, silence still means it is dead.
#[tokio::test]
async fn dahua_stream_that_stops_its_heartbeats_is_reopened() {
    let (core, _dir) = core().await;
    core.device_events.set_timing(Timing {
        idle_dahua: Duration::from_millis(100),
        idle_quiet: Duration::from_secs(60),
        ..fast()
    });
    let script = Script {
        content_type: "multipart/x-mixed-replace; boundary=myboundary",
        chunks: vec![(0, dahua_part("Heartbeat"))],
        hold_open: true,
    };
    let (port, hits) = testserver::start_streaming(DAHUA_PATH, None, script).await;
    repo::create_device(&core.db, device("dahua", port)).await.unwrap();
    core.device_events.sync(&core).await.unwrap();
    for _ in 0..60 {
        if hits.load(SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hits.load(SeqCst) >= 2, "reopened after the heartbeats stopped");
}

#[test]
fn basic_only_recorders_are_reopened_at_most_every_floor() {
    let t = Timing::default();
    for failures in [1, 3, 20] {
        assert!(reconnect_delay(&t, failures, true) >= t.basic_only_floor);
        assert!(reconnect_delay(&t, failures, false) <= t.backoff_max.mul_f64(1.2));
    }
    assert!(reconnect_delay(&t, 1, false) < Duration::from_secs(10));
}

#[tokio::test]
async fn subscriptions_follow_the_device_list_and_the_setting() {
    let (core, _dir) = core().await;
    let script = Script { content_type: "multipart/mixed; boundary=boundary", chunks: vec![], hold_open: true };
    let (port, _) = testserver::start_streaming(HIKVISION_PATH, None, script).await;
    let a = repo::create_device(&core.db, device("hikvision", port)).await.unwrap();
    let mut onvif = device("onvif", port);
    onvif.name = "ONVIF camera".into();
    repo::create_device(&core.db, onvif).await.unwrap();
    assert_eq!(core.device_events.sync(&core).await.unwrap(), 1, "only vendor-driver devices subscribe");

    settings::set(&core.db, settings::DEVICE_ALARMS, "false").await.unwrap();
    assert_eq!(core.device_events.sync(&core).await.unwrap(), 0);
    assert!(core.device_events.statuses().is_empty());

    settings::set(&core.db, settings::DEVICE_ALARMS, "true").await.unwrap();
    assert_eq!(core.device_events.sync(&core).await.unwrap(), 1);
    let mut input = device("hikvision", port);
    input.enabled = false;
    repo::update_device(&core.db, a.id, input).await.unwrap();
    assert_eq!(core.device_events.sync(&core).await.unwrap(), 0, "disabled device stops");

    core.device_events.stop_all();
    assert_eq!(core.device_events.sync(&core).await.unwrap(), 0, "nothing starts after shutdown");
}

#[test]
fn dedup_folds_repeats_within_the_window() {
    let mut d = Dedup::new(Duration::from_secs(10));
    let t0 = Instant::now();
    let key = (Some(1), kind::MOTION);
    assert!(d.admit(key, t0));
    assert!(!d.admit(key, t0 + Duration::from_secs(3)));
    assert!(d.admit((Some(2), kind::MOTION), t0 + Duration::from_secs(3)), "another channel");
    assert!(d.admit((Some(1), kind::TAMPER), t0 + Duration::from_secs(3)), "another kind");
    // Continuous repeats keep it folded; an end also counts as seen.
    d.touch(key, t0 + Duration::from_secs(12));
    assert!(!d.admit(key, t0 + Duration::from_secs(20)));
    assert!(d.admit(key, t0 + Duration::from_secs(31)));
}

#[test]
fn backoff_grows_and_is_capped() {
    let t = Timing::default();
    let within = |d: Duration, base: u64| {
        let s = d.as_secs_f64();
        s >= base as f64 * 0.79 && s <= base as f64 * 1.21
    };
    assert!(within(backoff(&t, 1), 5));
    assert!(within(backoff(&t, 2), 10));
    assert!(within(backoff(&t, 30), 300));
}
