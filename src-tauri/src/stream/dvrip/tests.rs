//! Tests with a fake recorder speaking the private protocol on a local port.

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::*;

// ------------------------------------------------------------ hashing

#[test]
fn gen1_matches_published_vector() {
    assert_eq!(gen1_hash("admin123"), "Ny2SRZzv");
}

/// Login bodies captured from NetSDK (including on a real recorder), as
/// published with dvripkit's tests.
#[test]
fn login_body_matches_netsdk_captures() {
    for (pass, realm, random, want) in [
        (
            "admin123",
            "Login to TEST",
            "0123456789ABCDEF",
            "739D0CEED89B505B9B0996EEECDDEE35B3A15AC81A4D62B11F1EBE73260D9180",
        ),
        (
            "admin123",
            "Login to AAAABBBBCCCCDDDD",
            "0123456789a",
            "6B737D383E957CA607DB9FABC000A7FBE4692C3BBEADA75C5A5B0BF504B5E38C",
        ),
        (
            "admin123",
            "Login to AAAABBBBCCCCDDDD",
            "9999999999z",
            "48C0EBE92A4BC24F71F2CA54461BB27F18851E43C26F38FBB9FC8C0D304613BF",
        ),
        (
            "admin123",
            "Login to 107FF8439AEE329B",
            "3293389030d",
            "C9759CDC23D89732A1AB3BA1FD3A3DED4A6E938CA2802F66922F0FBA66C8A0A4",
        ),
        (
            "wrongpass",
            "Login to 107FF8439AEE329B",
            "75479003d",
            "78481368A7E0E02141D3E3C23E26364DB4F1809432F0D2045659B52144B7C154",
        ),
    ] {
        assert_eq!(login_body("admin", pass, realm, random), format!("admin&&{want}"), "{realm} {random}");
    }
}

#[test]
fn challenge_keeps_the_login_to_prefix() {
    let (realm, random) = parse_challenge(b"Realm:Login to 107FF8439AEE329B\r\nRandom:3293389030d\r\n\r\n").unwrap();
    assert_eq!(realm, "Login to 107FF8439AEE329B");
    assert_eq!(random, "3293389030d");
    assert!(parse_challenge(b"nothing here").is_none());
}

#[test]
fn request_layouts() {
    let r = realm_request(Layout::Classic);
    assert_eq!(&r[0..2], &[0xa0, 0x01]);
    assert_eq!(&r[24..], &[0x05, 0x02, 0x01, 0x01, 0x00, 0x00, 0xa1, 0xaa]);
    let l = login_header(Layout::NetSdk, 71);
    assert_eq!(&l[0..4], &[0xa0, 0x05, 0x00, 0x60]);
    assert_eq!(le32(&l, 4), 71);
    assert_eq!(&l[8..24], &[0u8; 16]);
    let s = subconn_request(0x0102_0304, 300);
    assert_eq!((s[0], s[2], s[12], s[13]), (CMD_SUBCONN, 1, 1, 44));
    assert_eq!(le32(&s, 8), 0x0102_0304);
    let (h, b) = monitor_request(Some((3, true)), 8);
    assert_eq!((h[0], h[3], le32(&h, 4)), (CMD_MONITOR, 1, 16));
    assert_eq!((h[10], b[2]), (1, 1));
    assert_eq!(h[8..32].iter().filter(|&&x| x != 0).count(), 1);
}

// ------------------------------------------------------------ DHAV

const W: u32 = 64;
const H: u32 = 48;

fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(n);
    }
    out
}

fn dhav(kind: u8, ms: u16, payload: &[u8]) -> Vec<u8> {
    let ext = [0x81u8, 0x00, 0x02, 25, 0x80, 0x00, (W / 8) as u8, (H / 8) as u8];
    let total = 24 + ext.len() + payload.len() + 8;
    let mut f = vec![0u8; 24];
    f[0..4].copy_from_slice(b"DHAV");
    f[4] = kind;
    f[12..16].copy_from_slice(&(total as u32).to_le_bytes());
    f[20..22].copy_from_slice(&ms.to_le_bytes());
    f[22] = ext.len() as u8;
    f.extend_from_slice(&ext);
    f.extend_from_slice(payload);
    f.extend_from_slice(b"dhav");
    f.extend_from_slice(&(total as u32).to_le_bytes());
    f
}

fn key_frame(ms: u16) -> Vec<u8> {
    let pic = camsim::h264::test_picture(W, H, 0, 0);
    let (sps, pps, idr) = (camsim::h264::sps(W, H), camsim::h264::pps(), camsim::h264::idr(&pic, 0));
    dhav(DHAV_I, ms, &annexb(&[&sps, &pps, &idr]))
}

fn p_frame(ms: u16, n: u32) -> Vec<u8> {
    dhav(DHAV_P, ms, &annexb(&[&camsim::h264::p_skip(W, H, n)]))
}

#[test]
fn dhav_parser_handles_splits_garbage_and_damage() {
    let mut stream = b"junk".to_vec();
    stream.extend(key_frame(0));
    let mut damaged = p_frame(40, 1);
    let n = damaged.len();
    damaged[n - 8] = b'x'; // broken trailer
    stream.extend(damaged);
    stream.extend(dhav(0xf0, 50, &[1, 2, 3])); // audio
    stream.extend(p_frame(80, 2));

    let mut parser = DhavParser::default();
    let mut out = Vec::new();
    for b in &stream {
        parser.feed(std::slice::from_ref(b), &mut out);
    }
    assert_eq!(out.len(), 2, "key frame and the intact P frame");
    assert!(out[0].key && !out[1].key);
    assert_eq!((out[0].codec, out[1].ms), (Some(0x02), 80));
    assert!(parser.corrupt >= 1);
}

#[test]
fn assembler_emits_config_then_length_prefixed_frames() {
    let mut parser = DhavParser::default();
    let mut frames = Vec::new();
    let mut stream = p_frame(0, 1); // before any key frame: dropped
    stream.extend(key_frame(1000));
    stream.extend(p_frame(1040, 1));
    parser.feed(&stream, &mut frames);
    let mut a = Assembler::default();
    let out: Vec<Out> = frames.into_iter().flat_map(|f| a.push(f).unwrap()).collect();
    assert_eq!(out.len(), 3, "config, key frame, P frame");
    let Out::Config(cfg) = &out[0] else { panic!("config first") };
    assert_eq!((cfg.codec, cfg.width, cfg.height), (Codec::H264, W, H));
    assert!(cfg.codec_string.starts_with("avc1."), "{}", cfg.codec_string);
    assert_eq!(cfg.extra_data[0], 1, "AVCDecoderConfigurationRecord");
    let Out::Frame { payload, key: true, media_us: t0 } = &out[1] else { panic!("key frame") };
    let sps = camsim::h264::sps(W, H);
    assert_eq!(u32::from_be_bytes(payload[0..4].try_into().unwrap()) as usize, sps.len());
    assert_eq!(&payload[4..4 + sps.len()], &sps[..]);
    let Out::Frame { key: false, media_us: t1, .. } = &out[2] else { panic!("P frame") };
    assert_eq!(t1 - t0, 40_000);
}

#[test]
fn unsupported_codec_is_reported() {
    let mut f = key_frame(0);
    f[26] = 0x01; // MPEG-4
    let mut parser = DhavParser::default();
    let mut frames = Vec::new();
    parser.feed(&f, &mut frames);
    let e = Assembler::default().push(frames.remove(0)).err().unwrap();
    assert!(matches!(e, RtspError::Unsupported(_)), "{e}");
}

// ------------------------------------------------------------ fake recorder

const USER: &str = "viewer";
const PASS: &str = "dvrip-test-pass";
const SESSION: u32 = 0x2a2b;

#[derive(Clone, Copy)]
struct FakeConfig {
    version: u8,
    /// Login answer code; 0x0008 accepts.
    code: u16,
    /// Closes the connection on the classic realm request.
    netsdk_only: bool,
    /// Accepts the video request but sends nothing (an empty channel).
    silent: bool,
}

impl Default for FakeConfig {
    fn default() -> Self {
        FakeConfig { version: 5, code: LOGIN_OK, netsdk_only: false, silent: false }
    }
}

#[derive(Default)]
struct Seen {
    logins: AtomicUsize,
    login_layouts: Mutex<Vec<[u8; 4]>>,
    monitors: Mutex<Vec<(Vec<u8>, Vec<u8>)>>,
    texts: Mutex<Vec<String>>,
    logouts: AtomicUsize,
    /// Every byte received, to check the password never appears.
    bytes: Mutex<Vec<u8>>,
}

struct Fake {
    port: u16,
    seen: Arc<Seen>,
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, h: [u8; HEADER_LEN], body: &[u8]) -> std::io::Result<()> {
    write_packet(w, &h, body).await
}

async fn recv(sock: &mut TcpStream, seen: &Seen) -> std::io::Result<Packet> {
    let p = read_packet(sock).await?;
    let mut b = seen.bytes.lock().unwrap();
    b.extend_from_slice(&p.header);
    b.extend_from_slice(&p.body);
    Ok(p)
}

async fn stream_video(sock: &mut TcpStream) {
    let mut ms = 0u16;
    for n in 0.. {
        let f = if n % 10 == 0 { key_frame(ms) } else { p_frame(ms, n % 10) };
        // Split each frame over two packets, as recorders do with large ones.
        let (a, b) = f.split_at(f.len() / 2);
        for part in [a, b] {
            if send(sock, header(CMD_LIVE_DATA, part.len()), part).await.is_err() {
                return;
            }
        }
        ms = ms.wrapping_add(40);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn fake_connection(mut sock: TcpStream, cfg: FakeConfig, seen: Arc<Seen>) -> std::io::Result<()> {
    let first = recv(&mut sock, &seen).await?;
    match first.cmd() {
        CMD_LOGIN => {
            if cfg.netsdk_only && first.header[1] == 0x01 {
                return Ok(()); // ignores the classic layout
            }
            let challenge = b"Realm:Login to FAKE01\r\nRandom:4242\r\n\r\n";
            send(&mut sock, header(CMD_LOGIN_REPLY, challenge.len()), challenge).await?;
            let login = recv(&mut sock, &seen).await?;
            seen.logins.fetch_add(1, Ordering::SeqCst);
            seen.login_layouts.lock().unwrap().push(login.header[0..4].try_into().unwrap());
            let ok = login.body == login_body(USER, PASS, "Login to FAKE01", "4242").as_bytes();
            let mut h = header(CMD_LOGIN_REPLY, 0);
            let code = if ok { cfg.code } else { 0x0100 };
            h[8..10].copy_from_slice(&code.to_be_bytes());
            h[10] = 16;
            h[3] = cfg.version << 4;
            h[16..20].copy_from_slice(&SESSION.to_le_bytes());
            send(&mut sock, h, &[]).await?;
            if code != LOGIN_OK {
                return Ok(());
            }
            loop {
                let p = recv(&mut sock, &seen).await?;
                match p.cmd() {
                    CMD_MONITOR => seen.monitors.lock().unwrap().push((p.header.to_vec(), p.body.clone())),
                    CMD_RPC => {
                        seen.logouts.fetch_add(1, Ordering::SeqCst);
                    }
                    CMD_TEXT => {
                        let text = String::from_utf8_lossy(&p.body).to_string();
                        let kv = parse_kv(&text);
                        seen.texts.lock().unwrap().push(text);
                        let reply = format!(
                            "TransactionID:{}\r\nFaultCode:OK\r\nConnectionID:7\r\n\r\n",
                            kv.get("TransactionID").cloned().unwrap_or_default()
                        );
                        send(&mut sock, header(CMD_TEXT, reply.len()), reply.as_bytes()).await?;
                    }
                    _ => {}
                }
            }
        }
        CMD_SUBCONN => {
            assert_eq!(le32(&first.header, 8), SESSION, "sub-connection names the session");
            send(&mut sock, header(CMD_SUBCONN, 0), &[]).await?;
            if cfg.silent {
                let _ = read_packet(&mut sock).await; // until the client closes
            } else {
                stream_video(&mut sock).await;
            }
            Ok(())
        }
        CMD_TEXT => {
            let kv = parse_kv(&String::from_utf8_lossy(&first.body));
            assert_eq!(kv.get("SessionID").map(String::as_str), Some(SESSION.to_string().as_str()));
            assert_eq!(kv.get("ConnectionID").map(String::as_str), Some("7"));
            let reply = "TransactionID:0\r\nParameterName:Dahua.Device.Network.ControlConnection.AckSubChannel\r\nFaultCode:OK\r\n\r\n";
            send(&mut sock, header(CMD_TEXT, reply.len()), reply.as_bytes()).await?;
            if cfg.silent {
                let _ = read_packet(&mut sock).await; // until the client closes
            } else {
                stream_video(&mut sock).await;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn fake_recorder(cfg: FakeConfig) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Seen::default());
    let s = seen.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(fake_connection(sock, cfg, s.clone()));
        }
    });
    Fake { port, seen }
}

enum Got {
    Config(Arc<VideoConfig>),
    Frame(Frame),
    Playing,
}

struct ChannelSink(mpsc::UnboundedSender<Got>);

impl Sink for ChannelSink {
    fn on_config(&mut self, c: Arc<VideoConfig>) {
        let _ = self.0.send(Got::Config(c));
    }
    fn on_frame(&mut self, f: Frame, _: u16) {
        let _ = self.0.send(Got::Frame(f));
    }
}

fn target(port: u16, channel: u32, sub: bool) -> DvripTarget {
    DvripTarget { host: "127.0.0.1".into(), port, channel, sub }
}

/// Runs the client in the background; returns what it delivers and its result.
fn start(
    t: DvripTarget,
    password: &'static str,
    state: Arc<DvripState>,
) -> (mpsc::UnboundedReceiver<Got>, tokio::task::JoinHandle<Result<(), RtspError>>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let mut sink = ChannelSink(tx.clone());
        run(&t, USER, password, &state, Instant::now(), &mut sink, || {
            let _ = tx.send(Got::Playing);
        })
        .await
    });
    (rx, task)
}

async fn collect(rx: &mut mpsc::UnboundedReceiver<Got>, frames: usize) -> (Vec<Arc<VideoConfig>>, Vec<Frame>, bool) {
    let (mut configs, mut got, mut playing) = (Vec::new(), Vec::new(), false);
    tokio::time::timeout(Duration::from_secs(10), async {
        while got.len() < frames {
            match rx.recv().await.expect("client ended early") {
                Got::Config(c) => configs.push(c),
                Got::Frame(f) => got.push(f),
                Got::Playing => playing = true,
            }
        }
    })
    .await
    .expect("video expected");
    (configs, got, playing)
}

#[tokio::test]
async fn binary_protocol_delivers_video() {
    let fake = fake_recorder(FakeConfig::default()).await;
    let (mut rx, task) = start(target(fake.port, 3, true), PASS, Arc::default());
    let (configs, frames, playing) = collect(&mut rx, 12).await;
    task.abort();

    assert!(playing);
    assert_eq!(configs.len(), 1, "one configuration for unchanged parameter sets");
    assert_eq!((configs[0].codec, configs[0].width, configs[0].height), (Codec::H264, W, H));
    assert!(frames[0].key, "starts at a key frame");
    assert!(frames.windows(2).all(|w| w[1].pts_us > w[0].pts_us), "increasing timestamps");
    assert_eq!(fake.seen.logins.load(Ordering::SeqCst), 1);
    let monitors = fake.seen.monitors.lock().unwrap().clone();
    let (h, b) = &monitors[0];
    assert_eq!((h[8 + 2], b[2]), (1, 1), "channel 3, sub stream");
    let bytes = fake.seen.bytes.lock().unwrap().clone();
    assert!(!bytes.windows(PASS.len()).any(|w| w == PASS.as_bytes()), "the password is never sent in clear");
}

#[tokio::test]
async fn text_protocol_delivers_video_and_stops_cleanly() {
    let fake = fake_recorder(FakeConfig { version: 6, ..Default::default() }).await;
    let state: Arc<DvripState> = Arc::default();
    let (mut rx, task) = start(target(fake.port, 2, false), PASS, state);
    let (_, frames, _) = collect(&mut rx, 5).await;
    assert!(frames[0].key);
    let texts = fake.seen.texts.lock().unwrap().clone();
    assert!(texts[0].contains("Method:AddObject"), "{texts:?}");
    assert!(texts[1].contains("Monitor.General") && texts[1].contains("channel:1\r\n") && texts[1].contains("state:1"));
    assert!(texts[1].contains("stream:0"), "main stream");
    assert!(fake.seen.monitors.lock().unwrap().is_empty(), "no binary monitor request in text mode");
    task.abort();
}

#[tokio::test]
async fn netsdk_layout_is_used_when_the_classic_one_is_ignored() {
    let fake = fake_recorder(FakeConfig { netsdk_only: true, ..Default::default() }).await;
    let (mut rx, task) = start(target(fake.port, 1, false), PASS, Arc::default());
    collect(&mut rx, 2).await;
    task.abort();
    assert_eq!(fake.seen.login_layouts.lock().unwrap().clone(), vec![[0xa0, 0x05, 0x00, 0x60]]);
}

#[tokio::test]
async fn refused_login_is_sent_once_and_blocks_the_recorder() {
    let fake = fake_recorder(FakeConfig::default()).await;
    let state: Arc<DvripState> = Arc::default();

    // Several channels of one recorder at once, with a wrong password.
    let tasks: Vec<_> = (1..=4).map(|ch| start(target(fake.port, ch, false), "wrong", state.clone()).1).collect();
    for t in tasks {
        let r = tokio::time::timeout(Duration::from_secs(10), t).await.unwrap().unwrap();
        assert_eq!(r, Err(RtspError::Auth));
    }
    assert_eq!(fake.seen.logins.load(Ordering::SeqCst), 1, "only the first login is sent");
    assert!(state.blocked("127.0.0.1"));

    // Even the right password is not tried while the recorder is blocked.
    let (_, t) = start(target(fake.port, 1, false), PASS, state.clone());
    assert_eq!(t.await.unwrap(), Err(RtspError::Auth));
    assert_eq!(fake.seen.logins.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn locked_account_counts_as_refused() {
    let fake = fake_recorder(FakeConfig { code: 0x0104, ..Default::default() }).await;
    let state: Arc<DvripState> = Arc::default();
    let (_, t) = start(target(fake.port, 1, false), PASS, state.clone());
    assert_eq!(t.await.unwrap(), Err(RtspError::Auth));
    assert!(state.blocked("127.0.0.1"));
}

#[tokio::test]
async fn closed_port_is_a_connection_error() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let (_, t) = start(target(port, 1, false), PASS, Arc::default());
    let r = t.await.unwrap();
    assert!(matches!(r, Err(RtspError::Connection(_))), "{r:?}");
}

// ------------------------------------------------------------ engine fallback

/// A Dahua channel the recorder refuses over RTSP (404) plays through the
/// private protocol, with no change visible to viewers.
#[tokio::test]
async fn engine_falls_back_from_rtsp_404_to_the_private_protocol() {
    use crate::stream::manager::{EngineConfig, StreamManager};
    use crate::stream::session::Resolver;
    use crate::stream::types::{Packet, RtspTransport, SessionState, StreamKey, StreamProfile, StreamSource};

    let rtsp = camsim::rtsp::start("127.0.0.1", 0, camsim::rtsp::RtspConfig::default()).await.unwrap();
    let fake = fake_recorder(FakeConfig::default()).await;
    let (rtsp_port, dvrip_port) = (rtsp.port, fake.port);
    let resolver: Resolver = Arc::new(move |key: StreamKey| {
        Box::pin(async move {
            Ok(StreamSource {
                // camsim serves 4 channels: channel 9 answers 404.
                url: format!("rtsp://127.0.0.1:{rtsp_port}/ch9/main"),
                username: USER.into(),
                password: PASS.into(),
                transport: RtspTransport::Tcp,
                scale: None,
                no_rate_control: false,
                dvrip: Some(target(dvrip_port, 9, key.profile == StreamProfile::Sub)),
                basic_auth: false,
            })
        })
    });
    let m = StreamManager::new(EngineConfig::default(), resolver);
    let mut sub = m.subscribe(StreamKey { channel_id: 41, profile: StreamProfile::Main, playback: 0 });
    let mut states = Vec::new();
    let mut frames = 0;
    tokio::time::timeout(Duration::from_secs(20), async {
        while frames < 5 {
            match sub.next().await {
                Some(Packet::State(s)) => states.push(s),
                Some(Packet::Frame(_)) => frames += 1,
                Some(Packet::Config(_)) => {}
                None => panic!("subscription ended"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no video through the fallback; states: {states:?}"));
    assert!(states.contains(&SessionState::Live), "{states:?}");
    assert!(
        !states.iter().any(|s| s.message().contains("404")),
        "viewers do not see the 404 when the fallback plays: {states:?}"
    );
    assert_eq!(fake.seen.logins.load(Ordering::SeqCst), 1);
}

/// .63 on site: the recorder refuses the RTSP sign-in but accepts the same
/// user name and password on 37777 (where SmartPSS plays it). The channel
/// plays over 37777 after one login there, and uses it first from then on.
#[tokio::test]
async fn engine_falls_back_when_rtsp_refuses_the_credentials() {
    use crate::stream::manager::{EngineConfig, StreamManager};
    use crate::stream::session::Resolver;
    use crate::stream::types::{Packet, RtspTransport, SessionState, StreamKey, StreamProfile, StreamSource};

    let rtsp = camsim::rtsp::start("127.0.0.1", 0, camsim::rtsp::RtspConfig::default()).await.unwrap();
    // RTSP wants a different password than the one stored.
    rtsp.controls.set_credentials(Some((USER, "rtsp-only-password")));
    let fake = fake_recorder(FakeConfig::default()).await;
    let (rtsp_port, dvrip_port) = (rtsp.port, fake.port);
    let resolver: Resolver = Arc::new(move |key: StreamKey| {
        Box::pin(async move {
            Ok(StreamSource {
                url: format!("rtsp://127.0.0.1:{rtsp_port}/ch1/main"),
                username: USER.into(),
                password: PASS.into(),
                transport: RtspTransport::Tcp,
                scale: None,
                no_rate_control: false,
                dvrip: Some(target(dvrip_port, 1, key.profile == StreamProfile::Sub)),
                basic_auth: false,
            })
        })
    });
    let dir = tempfile::tempdir().unwrap();
    let memory = dir.path().join("dvrip-channels.json");
    let m =
        StreamManager::new(EngineConfig { dvrip_memory: Some(memory.clone()), ..EngineConfig::default() }, resolver);
    let mut sub = m.subscribe(StreamKey { channel_id: 63, profile: StreamProfile::Main, playback: 0 });
    let mut states = Vec::new();
    let mut frames = 0;
    tokio::time::timeout(Duration::from_secs(20), async {
        while frames < 5 {
            match sub.next().await {
                Some(Packet::State(s)) => states.push(s),
                Some(Packet::Frame(_)) => frames += 1,
                Some(Packet::Config(_)) => {}
                None => panic!("subscription ended"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no video through the fallback; states: {states:?}"));
    assert!(states.contains(&SessionState::Live), "{states:?}");
    assert!(!states.contains(&SessionState::AuthFailed), "viewers do not see the RTSP refusal: {states:?}");
    assert_eq!(fake.seen.logins.load(Ordering::SeqCst), 1, "one login on 37777");
    // Saved while the video still plays, so a restart goes to 37777 first.
    assert_eq!(std::fs::read_to_string(&memory).unwrap(), "[63]");
}

/// An empty recorder channel accepts the request and sends nothing: that
/// is a time-out (which pauses the private protocol for the channel), not a
/// refusal.
#[tokio::test]
async fn silent_channel_times_out() {
    let fake = fake_recorder(FakeConfig { silent: true, version: 6, ..Default::default() }).await;
    let (mut rx, t) = start(target(fake.port, 13, true), PASS, Arc::default());
    let r = tokio::time::timeout(Duration::from_secs(20), t).await.unwrap().unwrap();
    assert!(matches!(r, Err(RtspError::Timeout(_))), "{r:?}");
    assert!(rx.try_recv().is_err(), "no video, no playing signal");
    assert_eq!(fake.seen.logins.load(Ordering::SeqCst), 1);
}

#[test]
fn empty_channel_is_paused_and_cleared_when_it_plays() {
    let s = DvripState::default();
    s.remember(7);
    s.note_no_video(7);
    assert!(s.recently_empty(7) && !s.works(7), "no video: paused and not used first");
    assert!(!s.recently_empty(8));
    assert!(!s.recently_empty_within(7, Duration::ZERO), "the pause ends");
    s.remember(7);
    assert!(!s.recently_empty(7) && s.works(7));
}

#[test]
fn channels_using_the_private_protocol_are_remembered_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dvrip-channels.json");
    let s = DvripState::persistent(file.clone());
    assert!(!s.works(3), "nothing remembered on the first run");
    s.remember(3);
    s.remember(5);
    s.remember(5);
    drop(s);

    let s = DvripState::persistent(file.clone());
    assert!(s.works(3) && s.works(5), "used first again after a restart");
    s.note_no_video(3);
    drop(s);
    let s = DvripState::persistent(file.clone());
    assert!(!s.works(3) && s.works(5), "a channel that stopped working is forgotten for good");

    std::fs::write(&file, "not json").unwrap();
    assert!(!DvripState::persistent(file).works(5), "a damaged file is ignored");
}
