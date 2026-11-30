//! End-to-end tests of the backend against the camera simulator
//! (`tests/camsim`): real RTSP/RTP/H.264 and real ONVIF SOAP exchanges over
//! loopback, through the same API functions the desktop UI calls.
//!
//! These validate protocol handling and application behaviour. They are not
//! a substitute for testing with real cameras and recorders.

use std::sync::Arc;
use std::time::Duration;

use camsim::{SimConfig, Simulator};
use sentravue_lib::api::recording::{self, LocationInput, RecordingQuery};
use sentravue_lib::api::{auth, devices, live, ptz};
use sentravue_lib::app::{AppPaths, Core};
use sentravue_lib::devices::model::{ChannelInput, DeviceInput};
use sentravue_lib::devices::repo;
use sentravue_lib::error::AppError;
use sentravue_lib::events::EventFilter;
use sentravue_lib::recording::mp4;
use sentravue_lib::stream::types::StreamProfile;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::Message;

const ADMIN_PW: &str = "integration-admin-1";
const WAIT: Duration = Duration::from_secs(25);

struct Env {
    core: Arc<Core>,
    token: String,
    sim: Simulator,
    _dir: tempfile::TempDir,
}

async fn env(config: SimConfig) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = sentravue_lib::db::open_in_memory().await.unwrap();
    let core = Core::start_with_db(db, AppPaths::new(dir.path())).await.unwrap();
    let session = auth::setup_admin(&core, "admin", "Admin", ADMIN_PW).await.unwrap();
    let sim = camsim::start(config).await.unwrap();
    Env { core, token: session.token, sim, _dir: dir }
}

fn device_input(e: &Env, driver: &str, password: &str) -> DeviceInput {
    DeviceInput {
        name: format!("Simulated {driver}"),
        kind: "nvr".into(),
        driver: driver.into(),
        host: "127.0.0.1".into(),
        http_port: e.sim.onvif_port as i64,
        rtsp_port: e.sim.rtsp_port as i64,
        use_https: false,
        username: "admin".into(),
        password: Some(password.into()),
        rtsp_transport: "tcp".into(),
        group_id: None,
        enabled: true,
        notes: String::new(),
        manufacturer: String::new(),
        model: String::new(),
    }
}

/// Registers an RTSP device with one channel pointing at simulator paths.
async fn rtsp_channel(e: &Env, password: &str, main_path: &str, sub_path: &str) -> (i64, i64) {
    let d = devices::create_device(&e.core, &e.token, device_input(e, "rtsp", password)).await.unwrap();
    let url = |p: &str| if p.is_empty() { String::new() } else { format!("rtsp://127.0.0.1:{}/{p}", e.sim.rtsp_port) };
    let c = devices::create_channel(
        &e.core,
        &e.token,
        d.id,
        ChannelInput {
            channel_number: 1,
            name: "Sim camera".into(),
            enabled: true,
            main_stream_url: url(main_path),
            sub_stream_url: url(sub_path),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (d.id, c.id)
}

#[derive(Debug)]
enum Msg {
    State(String, String),
    Config { codec: u8, width: u32, height: u32, codec_string: String, extra_len: usize },
    Frame { key: bool, pts: i64, payload: Vec<u8> },
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn open(e: &Env, channel_id: i64, profile: StreamProfile) -> Ws {
    let ticket = live::open_stream(&e.core, &e.token, channel_id, profile).await.unwrap();
    tokio_tungstenite::connect_async(ticket.url).await.unwrap().0
}

async fn next(ws: &mut Ws) -> Msg {
    loop {
        let m =
            tokio::time::timeout(WAIT, ws.next()).await.expect("timed out waiting for media").expect("closed").unwrap();
        match m {
            Message::Text(t) => {
                let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
                return Msg::State(v["state"].as_str().unwrap().into(), v["message"].as_str().unwrap_or("").into());
            }
            Message::Binary(b) if b[0] == 1 => {
                let codec_len = u16::from_le_bytes([b[2], b[3]]) as usize;
                return Msg::Config {
                    codec: b[1],
                    width: u32::from_le_bytes(b[4..8].try_into().unwrap()),
                    height: u32::from_le_bytes(b[8..12].try_into().unwrap()),
                    codec_string: String::from_utf8(b[16..16 + codec_len].to_vec()).unwrap(),
                    extra_len: u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize,
                };
            }
            Message::Binary(b) if b[0] == 2 => {
                return Msg::Frame {
                    key: b[1] & 1 == 1,
                    pts: i64::from_le_bytes(b[8..16].try_into().unwrap()),
                    payload: b[16..].to_vec(),
                };
            }
            _ => continue,
        }
    }
}

/// Reads until a state with the given name arrives; returns its message.
async fn until_state(ws: &mut Ws, wanted: &str) -> String {
    loop {
        if let Msg::State(s, m) = next(ws).await {
            if s == wanted {
                return m;
            }
        }
    }
}

/// NAL unit types in a length-prefixed (AVCC) access unit.
fn nal_types(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 4 <= payload.len() {
        let len = u32::from_be_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        assert!(len > 0 && pos + 4 + len <= payload.len(), "bad NAL length prefix");
        out.push(payload[pos + 4] & 0x1F);
        pos += 4 + len;
    }
    assert_eq!(pos, payload.len(), "trailing bytes after last NAL");
    out
}

async fn events_of(e: &Env, kind: &str) -> usize {
    let filter = EventFilter { kind: Some(kind.into()), ..Default::default() };
    e.core.events.list(&filter, None).await.unwrap().len()
}

async fn wait_for<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_h264_stream_reaches_the_media_plane() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "ch1/sub").await;
    let mut ws = open(&e, ch, StreamProfile::Main).await;

    let mut config = None;
    let (mut keys, mut deltas, mut last_pts) = (0, 0, i64::MIN);
    while keys < 2 || deltas < 5 {
        match next(&mut ws).await {
            Msg::Config { codec, width, height, codec_string, extra_len } => {
                assert_eq!(codec, 1, "H.264");
                assert_eq!((width, height), (640, 480));
                assert!(codec_string.starts_with("avc1.42"), "{codec_string}");
                assert!(extra_len > 8, "AVC decoder configuration record expected");
                config = Some(codec_string);
            }
            Msg::Frame { key, pts, payload } => {
                assert!(config.is_some(), "frames must not precede the decoder configuration");
                assert!(pts > last_pts, "timestamps must increase");
                last_pts = pts;
                let types = nal_types(&payload);
                if key {
                    assert!(types.contains(&5), "key frame must contain an IDR slice: {types:?}");
                    assert!(payload.len() > 400_000, "I_PCM 640x480 picture expected, got {}", payload.len());
                    keys += 1;
                } else {
                    assert_eq!(types, vec![1], "delta frame is a single non-IDR slice");
                    assert!(keys > 0, "a viewer must start on a key frame");
                    deltas += 1;
                }
            }
            Msg::State(..) => {}
        }
    }

    wait_for("measured statistics", || async {
        let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
        stats.streams.len() == 1
            && stats.streams[0].state == "live"
            && stats.streams[0].fps > 5.0
            && stats.streams[0].bitrate_kbps > 1000
    })
    .await;
    let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
    assert_eq!((stats.viewers, stats.sessions), (1, 1));
    assert_eq!(stats.streams[0].codec, "H.264");
    assert_eq!(stats.streams[0].lost_packets, 0);
    assert_eq!(repo::get_channel(&e.core.db, ch).await.unwrap().status, "online");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sub_stream_is_selected_and_falls_back_to_main() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch2/main", "ch2/sub").await;
    let mut ws = open(&e, ch, StreamProfile::Sub).await;
    loop {
        if let Msg::Config { width, height, .. } = next(&mut ws).await {
            assert_eq!((width, height), (320, 240));
            break;
        }
    }
    // A channel without a sub stream serves its main stream instead.
    let d2 = {
        let mut input = device_input(&e, "rtsp", "simulator-pass-1");
        input.http_port = 81; // distinct identity from the first device
        devices::create_device(&e.core, &e.token, input).await.unwrap()
    };
    let only_main = devices::create_channel(
        &e.core,
        &e.token,
        d2.id,
        ChannelInput {
            channel_number: 1,
            name: "Main only".into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:{}/ch3/main", e.sim.rtsp_port),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut ws = open(&e, only_main.id, StreamProfile::Sub).await;
    loop {
        if let Msg::Config { width, height, .. } = next(&mut ws).await {
            assert_eq!((width, height), (640, 480));
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_camera_connection_serves_several_viewers() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "ch1/sub").await;
    let mut a = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut a, "live").await;
    let mut b = open(&e, ch, StreamProfile::Main).await;
    // The late viewer starts immediately from the cached key frame.
    let first_frame = loop {
        if let Msg::Frame { key, .. } = next(&mut b).await {
            break key;
        }
    };
    assert!(first_frame, "late viewer must receive a key frame first");
    let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
    assert_eq!((stats.viewers, stats.sessions), (2, 1));
    assert_eq!(
        e.sim.rtsp.total_sessions.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only one RTSP session to the camera"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_camera_password_is_reported_and_not_retried_quickly() {
    let e = env(SimConfig::default()).await;
    let (device_id, ch) = rtsp_channel(&e, "definitely-wrong", "ch1/main", "").await;
    let mut ws = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut ws, "auth_failed").await;
    wait_for("auth failure event", || async { events_of(&e, "device_auth_failed").await == 1 }).await;
    assert_eq!(repo::get_channel(&e.core.db, ch).await.unwrap().status, "auth_failed");

    // The engine must not hammer the device with bad credentials (that
    // locks accounts on real recorders).
    let before = e.sim.rtsp.connections.load(std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
    assert_eq!(stats.streams[0].reconnects, 1, "no rapid retries after an authentication failure");
    assert!(e.sim.rtsp.connections.load(std::sync::atomic::Ordering::SeqCst) <= before);

    // Correcting the password reconnects immediately, without waiting for
    // the slow retry timer.
    let mut fixed = device_input(&e, "rtsp", "simulator-pass-1");
    fixed.password = Some("simulator-pass-1".into());
    devices::update_device(&e.core, &e.token, device_id, fixed).await.unwrap();
    until_state(&mut ws, "live").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_recovers_after_the_camera_drops_the_connection() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "").await;
    let mut ws = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut ws, "live").await;
    while !matches!(next(&mut ws).await, Msg::Frame { .. }) {}

    e.sim.rtsp.drop_connections(); // camera reboot / network interruption
    let reason = until_state(&mut ws, "reconnecting").await;
    assert!(!reason.is_empty(), "the reason for the interruption must be reported");
    until_state(&mut ws, "live").await;
    // After recovery the first frame delivered is a key frame.
    let key = loop {
        if let Msg::Frame { key, .. } = next(&mut ws).await {
            break key;
        }
    };
    assert!(key, "decoding must resume on a key frame after a reconnect");

    wait_for("loss and recovery events", || async {
        events_of(&e, "video_loss").await == 1 && events_of(&e, "video_restored").await == 1
    })
    .await;
    let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
    assert!(stats.streams[0].reconnects >= 1);
    assert_eq!(repo::get_channel(&e.core.db, ch).await.unwrap().status, "online");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_video_is_detected_as_video_loss() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "").await;
    let mut ws = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut ws, "live").await;
    // The camera stays connected but stops sending pictures.
    e.sim.rtsp.stalled.store(true, std::sync::atomic::Ordering::SeqCst);
    let reason = until_state(&mut ws, "reconnecting").await;
    assert!(reason.contains("video"), "{reason}");
    e.sim.rtsp.stalled.store(false, std::sync::atomic::Ordering::SeqCst);
    until_state(&mut ws, "live").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unusable_streams_are_explained() {
    let e = env(SimConfig::default()).await;
    let (_, audio) = rtsp_channel(&e, "simulator-pass-1", "audio-only", "").await;
    let mut ws = open(&e, audio, StreamProfile::Main).await;
    let reason = until_state(&mut ws, "error").await;
    assert!(reason.contains("no H.264, H.265 or MJPEG video"), "{reason}");
    assert!(reason.contains("audio"), "the offered media should be named: {reason}");

    let mut input = device_input(&e, "rtsp", "simulator-pass-1");
    input.http_port = 82;
    let d = devices::create_device(&e.core, &e.token, input).await.unwrap();
    let missing = devices::create_channel(
        &e.core,
        &e.token,
        d.id,
        ChannelInput {
            channel_number: 1,
            name: "Missing".into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:{}/ch99/main", e.sim.rtsp_port),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut ws = open(&e, missing.id, StreamProfile::Main).await;
    let reason = until_state(&mut ws, "reconnecting").await;
    assert!(reason.contains("404"), "{reason}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_camera_reports_and_keeps_retrying_with_backoff() {
    let e = env(SimConfig::default()).await;
    // Nothing listens on this port.
    let free = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut input = device_input(&e, "rtsp", "x");
    input.rtsp_port = free as i64;
    let d = devices::create_device(&e.core, &e.token, input).await.unwrap();
    let c = devices::create_channel(
        &e.core,
        &e.token,
        d.id,
        ChannelInput {
            channel_number: 1,
            name: "Dead".into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:{free}/ch1/main"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut ws = open(&e, c.id, StreamProfile::Main).await;
    until_state(&mut ws, "reconnecting").await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
    let attempts = stats.streams[0].reconnects;
    // Backoff 1s, 2s, 4s...: a few attempts in five seconds, not hundreds.
    assert!((2..=5).contains(&attempts), "unexpected number of attempts: {attempts}");
    assert_eq!(events_of(&e, "video_loss").await, 1, "one event per outage, not one per attempt");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn onvif_probe_registers_channels_and_ptz_works() {
    let e = env(SimConfig { channels: 4, ptz_channels: vec![1], ..SimConfig::default() }).await;
    let t = &e.token;

    let test = devices::test_connection(
        &e.core,
        t,
        serde_json::from_value(serde_json::json!({
            "driver": "onvif", "host": "127.0.0.1", "http_port": e.sim.onvif_port, "rtsp_port": e.sim.rtsp_port,
            "username": "admin", "password": "simulator-pass-1"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    assert!(test.http_reachable && test.rtsp_reachable && !test.auth_failed);
    assert_eq!(test.onvif.as_ref().unwrap().model, "SIM-NVR & Test", "XML entities must be decoded");
    assert_eq!(test.channels_found, 4);
    assert!(test.ptz);

    let d = devices::create_device(&e.core, t, device_input(&e, "onvif", "simulator-pass-1")).await.unwrap();
    // Adding the device already imports its channels in the background;
    // the probe either adds them or refreshes what that import added.
    let r = devices::probe_device(&e.core, t, d.id).await.unwrap();
    assert_eq!(r.added + r.updated, 4);
    let again = devices::probe_device(&e.core, t, d.id).await.unwrap();
    assert_eq!((again.added, again.updated), (0, 4), "probing twice must not duplicate channels");

    let device = repo::get_device(&e.core.db, d.id).await.unwrap();
    assert_eq!((device.manufacturer.as_str(), device.serial_number.as_str()), ("Sentravue Simulator", "SIM0001"));
    let channels = devices::list_channels(&e.core, t, Some(d.id)).await.unwrap();
    assert_eq!(channels.len(), 4);
    assert_eq!(channels[0].main_stream_url, format!("rtsp://127.0.0.1:{}/ch1/main", e.sim.rtsp_port));
    assert_eq!(channels[0].sub_stream_url, format!("rtsp://127.0.0.1:{}/ch1/sub", e.sim.rtsp_port));
    assert_eq!((channels[0].width, channels[0].height, channels[0].codec.as_str()), (640, 480, "H264"));
    assert!(channels[0].ptz_capable && !channels[1].ptz_capable);

    // The discovered channel plays.
    let mut ws = open(&e, channels[2].id, StreamProfile::Sub).await;
    until_state(&mut ws, "live").await;

    // PTZ: only the capable channel accepts commands.
    let ptz_ch = channels[0].id;
    assert!(ptz::capabilities(&e.core, t, ptz_ch).await.unwrap().pan_tilt);
    assert!(!ptz::capabilities(&e.core, t, channels[1].id).await.unwrap().pan_tilt);
    assert!(matches!(
        ptz::move_continuous(&e.core, t, channels[1].id, 1.0, 0.0, 0.0).await,
        Err(AppError::Unsupported(_))
    ));

    ptz::move_continuous(&e.core, t, ptz_ch, 0.5, -9.0, f32::NAN).await.unwrap();
    ptz::stop(&e.core, t, ptz_ch).await.unwrap();
    let presets = ptz::presets(&e.core, t, ptz_ch).await.unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].name, "Home");
    let token = ptz::set_preset(&e.core, t, ptz_ch, "Gate <A> & B").await.unwrap();
    ptz::goto_preset(&e.core, t, ptz_ch, &token).await.unwrap();
    let names: Vec<String> = ptz::presets(&e.core, t, ptz_ch).await.unwrap().into_iter().map(|p| p.name).collect();
    assert_eq!(names, vec!["Home", "Gate <A> & B"], "names must survive XML escaping both ways");
    ptz::remove_preset(&e.core, t, ptz_ch, &token).await.unwrap();
    assert!(ptz::goto_preset(&e.core, t, ptz_ch, &token).await.is_err());

    let log = e.sim.onvif.ptz_log.lock().unwrap().clone();
    assert_eq!(
        log,
        vec![
            // Out-of-range and non-finite velocities are clamped.
            "move ch1_main 0.500 -1.000 0.000".to_string(),
            "stop ch1_main".to_string(),
            format!("goto ch1_main {token}"),
            format!("remove ch1_main {token}"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn onvif_wrong_password_is_reported_as_authentication_failure() {
    let e = env(SimConfig::default()).await;
    let d = devices::create_device(&e.core, &e.token, device_input(&e, "onvif", "wrong-password")).await.unwrap();
    assert!(matches!(devices::probe_device(&e.core, &e.token, d.id).await, Err(AppError::DeviceAuth)));
    assert_eq!(repo::get_device(&e.core.db, d.id).await.unwrap().status, "auth_failed");
    let test = devices::test_connection(
        &e.core,
        &e.token,
        serde_json::from_value(serde_json::json!({
            "device_id": d.id, "driver": "onvif", "host": "127.0.0.1",
            "http_port": e.sim.onvif_port, "rtsp_port": e.sim.rtsp_port, "username": "admin"
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    assert!(test.auth_failed, "the stored (wrong) password is used when none is supplied");
    assert!(test.summary.contains("rejected"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn onvif_handles_wrong_device_clock_and_nat_addresses() {
    // The device clock is an hour off and it advertises an internal
    // address that is not reachable from here.
    let e =
        env(SimConfig { clock_skew_secs: 3600, advertised_host: "10.255.255.1".into(), ..SimConfig::default() }).await;
    let d = devices::create_device(&e.core, &e.token, device_input(&e, "onvif", "simulator-pass-1")).await.unwrap();
    let r = devices::probe_device(&e.core, &e.token, d.id).await.unwrap();
    assert_eq!(r.added + r.updated, 4);
    let channels = devices::list_channels(&e.core, &e.token, Some(d.id)).await.unwrap();
    // Addresses are pinned to the configured host, not the advertised one.
    assert_eq!(channels[0].main_stream_url, format!("rtsp://127.0.0.1:{}/ch1/main", e.sim.rtsp_port));
    let mut ws = open(&e, channels[0].id, StreamProfile::Main).await;
    until_state(&mut ws, "live").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_device_stops_its_streams() {
    let e = env(SimConfig::default()).await;
    let (device_id, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "").await;
    let mut ws = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut ws, "live").await;
    devices::delete_device(&e.core, &e.token, device_id).await.unwrap();
    until_state(&mut ws, "stopped").await;
    wait_for("camera connection to close", || async {
        e.sim.rtsp.connections.load(std::sync::atomic::Ordering::SeqCst) == 0 && e.core.streams.session_count() == 0
    })
    .await;
    assert!(live::open_stream(&e.core, &e.token, ch, StreamProfile::Main).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unused_streams_are_released() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "").await;
    let mut ws = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut ws, "live").await;
    drop(ws);
    // An unused live stream is kept a while, for a quick return to Live
    // View ...
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(e.core.streams.session_count(), 1, "kept for a quick return");
    // ... and the camera connection is closed once that time is over.
    e.core.streams.set_live_linger(Duration::from_secs(1));
    wait_for("idle stream release", || async {
        e.core.streams.session_count() == 0 && e.sim.rtsp.connections.load(std::sync::atomic::Ordering::SeqCst) == 0
    })
    .await;
    assert_eq!(e.core.streams.viewer_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thirty_two_channels_stream_simultaneously() {
    let e = env(SimConfig { channels: 32, ..SimConfig::default() }).await;
    let d = devices::create_device(&e.core, &e.token, device_input(&e, "onvif", "simulator-pass-1")).await.unwrap();
    let r = devices::probe_device(&e.core, &e.token, d.id).await.unwrap();
    assert_eq!(r.added + r.updated, 32);
    let channels = devices::list_channels(&e.core, &e.token, Some(d.id)).await.unwrap();
    let mut sockets = Vec::new();
    for c in &channels {
        sockets.push(open(&e, c.id, StreamProfile::Sub).await);
    }
    wait_for("all 32 streams live", || async {
        let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
        stats.streams.len() == 32 && stats.streams.iter().all(|s| s.state == "live" && s.frames > 20)
    })
    .await;
    let stats = live::stream_stats(&e.core, &e.token).await.unwrap();
    assert_eq!((stats.viewers, stats.sessions), (32, 32));
    assert_eq!(stats.streams.iter().map(|s| s.lost_packets).sum::<u64>(), 0);
    assert_eq!(stats.streams.iter().map(|s| s.reconnects).sum::<u64>(), 0);
    // Every viewer actually receives pictures.
    for ws in &mut sockets {
        while !matches!(next(ws).await, Msg::Frame { key: true, .. }) {}
    }
}

// ---- local recording -------------------------------------------------------------

async fn recordings_of(e: &Env, channel_id: i64) -> Vec<recording::Recording> {
    let query = RecordingQuery { channel_ids: vec![channel_id], ..Default::default() };
    recording::search_recordings(&e.core, &e.token, query).await.unwrap()
}

async fn file_and_hash(e: &Env, id: i64) -> (String, Option<String>) {
    sqlx::query_as("SELECT file_path, sha256 FROM recordings WHERE id = ?")
        .bind(id)
        .fetch_one(&e.core.db)
        .await
        .unwrap()
}

async fn status_of(e: &Env, id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM recordings WHERE id = ?").bind(id).fetch_one(&e.core.db).await.unwrap()
}

fn utc(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_recording_rotates_verifies_recovers_and_expires() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "ch1/sub").await;

    // Without a storage location nothing can be recorded.
    assert!(recording::start_recording(&e.core, &e.token, ch, StreamProfile::Main).await.is_err());

    let store = e._dir.path().join("cctv");
    let location = recording::add_location(
        &e.core,
        &e.token,
        LocationInput {
            name: "Test store".into(),
            path: store.display().to_string(),
            min_free_gb: 1,
            retention_days: 30,
            enabled: true,
        },
    )
    .await
    .unwrap();
    e.core.recorder.set_segment_secs(10);

    // ---- record across at least two segment rotations
    recording::start_recording(&e.core, &e.token, ch, StreamProfile::Main).await.unwrap();
    wait_for("the recorder to receive video", || async {
        let st = recording::recording_status(&e.core, &e.token).await.unwrap();
        st.active.iter().any(|a| a.channel_id == ch && a.state == "recording")
    })
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let done = recordings_of(&e, ch).await.iter().filter(|r| r.status == "complete").count();
        if done >= 2 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "segments did not rotate (complete: {done})");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(recording::stop_recording(&e.core, &e.token, ch).await.unwrap());
    assert!(!recording::stop_recording(&e.core, &e.token, ch).await.unwrap(), "second stop is a no-op");

    let recs = recordings_of(&e, ch).await;
    assert!(recs.len() >= 3, "two rotations give at least three files, got {}", recs.len());
    for (i, r) in recs.iter().enumerate() {
        assert_eq!(r.status, "complete", "recording {} after stop", r.id);
        assert_eq!(r.trigger, "manual");
        assert!(r.codec.starts_with("avc1."), "{}", r.codec);
        assert!(r.ended_at.is_some());
        let (path, sha) = file_and_hash(&e, r.id).await;
        assert!(std::path::Path::new(&path).starts_with(&store), "segment must be inside the location: {path}");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len() as i64, r.size_bytes);
        assert_eq!(sha.as_deref(), Some(hex::encode(Sha256::digest(&bytes)).as_str()), "stored SHA-256");

        let layout = mp4::inspect(&bytes).expect("valid fragmented MP4");
        let names: Vec<&str> = layout.boxes.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(&names[..2], &["ftyp", "moov"], "{names:?}");
        assert!(layout.fragments > 0 && layout.key_samples > 0);
        assert_eq!(layout.samples as i64, r.frame_count);
        let index = recording::recording_index(&e.core, &e.token, r.id).await.unwrap();
        assert_eq!(index.fragments.len() as u32, layout.fragments);
        assert_eq!(index.samples, layout.samples as u64);
        assert_eq!(index.fragments.last().map(|f| f.offset + f.size), Some(bytes.len() as u64));
        assert!((index.duration - layout.duration as f64 / mp4::TIMESCALE as f64).abs() < 1e-6);
        let secs = layout.duration as f64 / mp4::TIMESCALE as f64;
        if i + 1 < recs.len() {
            // Rotation happens at the first key frame after the segment
            // length; the simulator sends one key frame per second.
            // Under heavy CPU load the simulator can deliver a little less
            // video than wall-clock time; early rotation would be far shorter.
            assert!((7.0..13.0).contains(&secs), "segment {} lasts {secs:.2} s", r.id);
        }

        // Chunked reads through the API return exactly the file.
        let mut read = Vec::new();
        loop {
            let chunk = recording::read_recording(&e.core, &e.token, r.id, read.len() as u64, 1 << 20).await.unwrap();
            if chunk.is_empty() {
                break;
            }
            read.extend_from_slice(&chunk);
        }
        assert!(read == bytes, "read_recording must return the file unchanged");

        let v = recording::verify_recording(&e.core, &e.token, r.id).await.unwrap();
        assert!(v.intact && v.status == "complete", "{v:?}");
    }
    // Consecutive segments do not overlap.
    for w in recs.windows(2) {
        assert!(w[0].ended_at.as_deref().unwrap() <= w[1].started_at.as_str());
    }

    // ---- export copies the file into the exports folder
    let exported = recording::export_recording(&e.core, &e.token, recs[0].id).await.unwrap();
    assert!(std::path::Path::new(&exported.path).starts_with(&e.core.paths.export_dir));
    let original = std::fs::read(file_and_hash(&e, recs[0].id).await.0).unwrap();
    assert!(std::fs::read(&exported.path).unwrap() == original);

    // ---- a file altered after recording is reported as corrupt
    let (victim_path, _) = file_and_hash(&e, recs[1].id).await;
    let mut altered = std::fs::read(&victim_path).unwrap();
    let last = altered.len() - 1;
    altered[last] ^= 0xFF;
    std::fs::write(&victim_path, &altered).unwrap();
    let v = recording::verify_recording(&e.core, &e.token, recs[1].id).await.unwrap();
    assert_eq!((v.status.as_str(), v.intact), ("corrupt", false), "{v:?}");

    // ---- crash recovery: rows left in "recording" by an unclean shutdown
    let cut_path = store.join("crash-cut.mp4");
    std::fs::write(&cut_path, &original[..original.len() * 2 / 3]).unwrap();
    let gone_path = store.join("crash-gone.mp4");
    let mut crashed = Vec::new();
    for path in [&cut_path, &gone_path] {
        let id = sqlx::query(
            "INSERT INTO recordings (channel_id, location_id, file_path, started_at, trigger, codec, status) \
             VALUES (?, ?, ?, ?, 'manual', 'avc1.42001e', 'recording')",
        )
        .bind(ch)
        .bind(location)
        .bind(path.display().to_string())
        .bind(utc(chrono::Utc::now()))
        .execute(&e.core.db)
        .await
        .unwrap()
        .last_insert_rowid();
        crashed.push(id);
    }
    assert_eq!(e.core.recorder.recover().await.unwrap(), 2);
    assert_eq!(status_of(&e, crashed[0]).await, "interrupted");
    assert_eq!(status_of(&e, crashed[1]).await, "missing");
    // A cut-short file can still be read for playback.
    let partial = recording::read_recording(&e.core, &e.token, crashed[0], 0, 1 << 22).await.unwrap();
    assert!(partial.starts_with(&original[..64]));
    let v = recording::verify_recording(&e.core, &e.token, crashed[0]).await.unwrap();
    assert_eq!(v.status, "interrupted");
    let v = recording::verify_recording(&e.core, &e.token, crashed[1]).await.unwrap();
    assert_eq!(v.status, "missing");
    assert_eq!(recording::delete_recordings(&e.core, &e.token, crashed.clone()).await.unwrap(), 2);
    assert!(!cut_path.exists());

    // ---- retention by age removes only recordings older than the limit
    let old = recs[0].id;
    let (old_path, _) = file_and_hash(&e, old).await;
    let long_ago = utc(chrono::Utc::now() - chrono::Duration::days(40));
    sqlx::query("UPDATE recordings SET started_at = ?, ended_at = ? WHERE id = ?")
        .bind(&long_ago)
        .bind(&long_ago)
        .bind(old)
        .execute(&e.core.db)
        .await
        .unwrap();
    assert_eq!(recording::run_retention(&e.core, &e.token).await.unwrap(), 1);
    assert!(!std::path::Path::new(&old_path).exists(), "expired file must be deleted");
    let left: Vec<i64> = recordings_of(&e, ch).await.iter().map(|r| r.id).collect();
    assert!(!left.contains(&old));
    assert_eq!(left.len(), recs.len() - 1);
}

/// Recorder playback end to end: the playback address reaches the
/// "recorder", video arrives on the media plane like live video, and when
/// the recorder closes the stream at the end of the range the session
/// stops instead of reconnecting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recorder_playback_plays_the_range_and_stops_at_its_end() {
    use sentravue_lib::api::device_playback::{self, PlaybackRequest};
    let e = env(SimConfig::default()).await;
    let d = repo::create_device(&e.core.db, device_input(&e, "dahua", "simulator-pass-1")).await.unwrap();
    let ch = repo::create_channel(
        &e.core.db,
        d.id,
        ChannelInput {
            channel_number: 2,
            name: "MB Reception".into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:{}/ch2/main", e.sim.rtsp_port),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let ticket = device_playback::open_device_playback(
        &e.core,
        &e.token,
        PlaybackRequest {
            channel_id: ch.id,
            profile: StreamProfile::Main,
            start: "2026-11-16T15:58:19".into(),
            end: Some("2026-11-16T15:58:22".into()),
            speed: None,
        },
    )
    .await
    .unwrap();
    let mut ws = tokio_tungstenite::connect_async(ticket.url).await.unwrap().0;
    until_state(&mut ws, "live").await;
    let mut frames = 0;
    loop {
        match next(&mut ws).await {
            Msg::Frame { .. } => frames += 1,
            Msg::State(s, _) if s == "stopped" => break,
            Msg::State(s, m) => assert!(matches!(s.as_str(), "live" | "connecting"), "unexpected state {s}: {m}"),
            _ => {}
        }
    }
    assert!(frames >= 10, "about three seconds of video arrived ({frames} frames)");
    let requests = e.sim.rtsp.playback_requests.lock().unwrap().clone();
    assert_eq!(
        requests[0],
        format!(
            "rtsp://127.0.0.1:{}/cam/playback?channel=2&subtype=0&starttime=2026_11_16_15_58_19&endtime=2026_11_16_15_58_22",
            e.sim.rtsp_port
        )
    );
    // Normal speed sends no Scale header, exactly as before the patch.
    assert_eq!(e.sim.rtsp.play_scales.lock().unwrap().clone(), vec![None]);
    // Playback never touches the camera's live status.
    assert_eq!(repo::get_channel(&e.core.db, ch.id).await.unwrap().status, "unknown");
}

async fn dahua_recorder_channel(e: &Env) -> i64 {
    let d = repo::create_device(&e.core.db, device_input(e, "dahua", "simulator-pass-1")).await.unwrap();
    repo::create_channel(
        &e.core.db,
        d.id,
        ChannelInput {
            channel_number: 2,
            name: "MB Reception".into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:{}/ch2/main", e.sim.rtsp_port),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

async fn wait_job(e: &Env, id: u32) -> sentravue_lib::api::device_export::ExportJob {
    use sentravue_lib::api::device_export::{self, JobState};
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let job = device_export::list_device_exports(&e.core, &e.token)
            .await
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .expect("job listed");
        if !matches!(job.state, JobState::Queued | JobState::Running) {
            return job;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for the export");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Export from a recorder: the clip is written as MP4 without re-encoding,
/// with a matching SHA-256 and a JSON report beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recorder_clip_is_exported_to_mp4_with_checksum_and_report() {
    use sentravue_lib::api::device_export::{self, ExportRequest, JobState};
    let e = env(SimConfig::default()).await;
    let ch = dahua_recorder_channel(&e).await;
    let job = device_export::export_device_clip(
        &e.core,
        &e.token,
        ExportRequest {
            channel_id: ch,
            profile: StreamProfile::Main,
            start: "2026-11-16T17:58:00".into(),
            end: "2026-11-16T17:58:03".into(),
            speed: None,
            path: None,
        },
    )
    .await
    .unwrap();
    let job = wait_job(&e, job.id).await;
    assert_eq!(job.state, JobState::Done, "{}", job.message);
    // Camera and recorder in the name, so cameras with the same name on two recorders differ.
    let name = std::path::Path::new(&job.file).file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with("MB_Reception_") && name.ends_with("_20261116_175800-175803.mp4"), "{name}");

    let data = std::fs::read(&job.file).unwrap();
    assert_eq!(hex::encode(Sha256::digest(&data)), job.sha256, "checksum matches the file");
    assert_eq!(data.len() as u64, job.bytes);
    let layout = mp4::inspect(&data).expect("a valid fragmented MP4");
    assert!(layout.key_samples >= 1 && layout.samples >= 20, "{layout:?}");

    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(std::path::Path::new(&job.file).with_extension("json")).unwrap())
            .unwrap();
    assert_eq!(report["sha256"], job.sha256);
    assert_eq!(report["camera"], "MB Reception");
    assert_eq!(report["exported_by"], "admin");
    assert_eq!(report["start_local"], "2026-11-16T17:58:00");

    // Start and finish are both audited (the filter matches by prefix).
    let audit = e.core.audit.list(Some("export.device_clip"), None, None, None, 10, 0).await.unwrap();
    let actions: Vec<&str> = audit.iter().map(|r| r.action.as_str()).collect();
    assert!(actions.contains(&"export.device_clip_started") && actions.contains(&"export.device_clip"), "{actions:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_recorder_export_leaves_no_partial_file() {
    use sentravue_lib::api::device_export::{self, ExportRequest, JobState};
    let e = env(SimConfig::default()).await;
    let ch = dahua_recorder_channel(&e).await;
    let job = device_export::export_device_clip(
        &e.core,
        &e.token,
        ExportRequest {
            channel_id: ch,
            profile: StreamProfile::Main,
            start: "2026-11-16T08:00:00".into(),
            end: "2026-11-16T08:10:00".into(),
            speed: None,
            path: None,
        },
    )
    .await
    .unwrap();
    wait_for("export to start writing", || async {
        device_export::list_device_exports(&e.core, &e.token).await.unwrap()[0].bytes > 0
    })
    .await;
    let file = device_export::list_device_exports(&e.core, &e.token).await.unwrap()[0].file.clone();
    device_export::cancel_device_export(&e.core, &e.token, job.id).await.unwrap();
    let job = wait_job(&e, job.id).await;
    assert_eq!(job.state, JobState::Cancelled);
    assert!(!std::path::Path::new(&file).exists(), "the partial file is removed");
}

/// Fast export: the RTSP Scale header (patched retina) reaches the
/// recorder, the clip arrives faster than real time, and it is complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recorder_export_at_four_times_speed_uses_rtsp_scale() {
    use sentravue_lib::api::device_export::{self, ExportRequest, JobState};
    let e = env(SimConfig::default()).await;
    let ch = dahua_recorder_channel(&e).await;
    let started = std::time::Instant::now();
    let job = device_export::export_device_clip(
        &e.core,
        &e.token,
        ExportRequest {
            channel_id: ch,
            profile: StreamProfile::Main,
            start: "2026-11-16T09:00:00".into(),
            end: "2026-11-16T09:00:08".into(),
            speed: Some(4.0),
            path: None,
        },
    )
    .await
    .unwrap();
    let job = wait_job(&e, job.id).await;
    let took = started.elapsed();
    assert_eq!(job.state, JobState::Done, "{}", job.message);
    assert_eq!(e.sim.rtsp.play_scales.lock().unwrap().clone(), vec![Some("4.000".to_string())]);
    // Faster than real time (8 s of video), with room for a loaded machine.
    assert!(took < Duration::from_millis(7500), "8 s of video took {took:?}; it should arrive faster than real time");
    let data = std::fs::read(&job.file).unwrap();
    let layout = mp4::inspect(&data).unwrap();
    let secs = layout.duration as f64 / 90_000.0;
    assert!((7.0..=8.5).contains(&secs), "the clip keeps its real length: {secs} s");
    // The simulated recorder's clock was never checked, which the job notes; nothing else.
    assert!(
        job.message.is_empty() || job.message == "the recorder clock was not checked; times may be off by its drift",
        "complete clip, no other note: {}",
        job.message
    );

    // Speeds outside the offered set, and slow exports, are refused.
    for bad in [3.0, 0.5] {
        let r = device_export::export_device_clip(
            &e.core,
            &e.token,
            ExportRequest {
                channel_id: ch,
                profile: StreamProfile::Main,
                start: "2026-11-16T09:00:00".into(),
                end: "2026-11-16T09:00:08".into(),
                speed: Some(bad),
                path: None,
            },
        )
        .await;
        assert!(r.is_err(), "speed {bad} must be refused");
    }
}

/// BE-02 / SEC-04 / QA-02: a stream ends when its session ends or locks,
/// even if the window never closes the socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_end_when_the_session_logs_out_or_locks() {
    let e = env(SimConfig::default()).await;
    let (_, ch) = rtsp_channel(&e, "simulator-pass-1", "ch1/main", "").await;

    // Logout.
    let mut ws = open(&e, ch, StreamProfile::Main).await;
    until_state(&mut ws, "live").await;
    auth::logout(&e.core, &e.token).await.unwrap();
    let msg = until_state(&mut ws, "stopped").await;
    assert_eq!(msg, "session ended or locked");

    // Lock (a fresh session).
    let s = auth::login(&e.core, "admin", ADMIN_PW).await.unwrap();
    let ticket = live::open_stream(&e.core, &s.token, ch, StreamProfile::Main).await.unwrap();
    let mut ws = tokio_tungstenite::connect_async(ticket.url).await.unwrap().0;
    until_state(&mut ws, "live").await;
    auth::lock(&e.core, &s.token).await.unwrap();
    until_state(&mut ws, "stopped").await;

    // A ticket issued before logout cannot be used afterwards.
    let s = auth::login(&e.core, "admin", ADMIN_PW).await.unwrap();
    let ticket = live::open_stream(&e.core, &s.token, ch, StreamProfile::Main).await.unwrap();
    auth::logout(&e.core, &s.token).await.unwrap();
    let mut ws = tokio_tungstenite::connect_async(ticket.url).await.unwrap().0;
    until_state(&mut ws, "stopped").await;
}
