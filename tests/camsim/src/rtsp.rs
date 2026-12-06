//! Simulated camera/recorder RTSP server (RTP over interleaved TCP).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use md5::{Digest, Md5};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};

use crate::h264;

pub const MAIN: (u32, u32) = (640, 480);
pub const SUB: (u32, u32) = (320, 240);
const PICTURES_PER_CYCLE: u32 = 8;
const MAX_RTP_PAYLOAD: usize = 1400;

#[derive(Clone, Debug)]
pub struct RtspConfig {
    /// Channels are served at `/ch{n}/main` and `/ch{n}/sub`, n = 1..=channels.
    pub channels: u32,
    pub fps: u32,
    /// Frames per group of pictures (one IDR followed by P frames). 1..=16.
    pub gop: u32,
    /// Photos shown instead of the colour bars (for documentation pictures).
    pub photos: Arc<Vec<h264::Photo>>,
}

impl Default for RtspConfig {
    fn default() -> Self {
        RtspConfig { channels: 4, fps: 10, gop: 10, photos: Arc::default() }
    }
}

/// Run-time controls used by tests to inject failures.
#[derive(Default)]
pub struct Controls {
    /// When set, clients must authenticate with HTTP Digest.
    pub credentials: Mutex<Option<(String, String)>>,
    /// Connections end when this changes.
    generation: AtomicU64,
    /// When true, connected clients stop receiving frames (video loss
    /// without a disconnect).
    pub stalled: AtomicBool,
    /// When false, new connections are closed immediately.
    refuse: AtomicBool,
    pub connections: AtomicUsize,
    pub total_sessions: AtomicU64,
    /// Every recorder-playback address requested (DESCRIBE), in order.
    pub playback_requests: Mutex<Vec<String>>,
    /// The Scale header of each PLAY (None when absent), in order.
    pub play_scales: Mutex<Vec<Option<String>>>,
}

impl Controls {
    pub fn set_credentials(&self, creds: Option<(&str, &str)>) {
        *self.credentials.lock().unwrap() = creds.map(|(u, p)| (u.to_string(), p.to_string()));
    }

    /// Drops every current connection, like a camera reboot.
    pub fn drop_connections(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn set_refusing(&self, refuse: bool) {
        self.refuse.store(refuse, Ordering::SeqCst);
    }
}

struct Media {
    width: u32,
    height: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    idr: Vec<Vec<u8>>,
}

/// Encoded pictures are generated once per (resolution, variant) and shared
/// by every connection.
#[derive(Default)]
struct MediaCache {
    photos: Arc<Vec<h264::Photo>>,
    entries: Mutex<HashMap<(u32, u32, u32), Arc<Media>>>,
}

impl MediaCache {
    fn get(&self, width: u32, height: u32, variant: u32) -> Arc<Media> {
        let key = (width, height, variant % 8);
        if let Some(m) = self.entries.lock().unwrap().get(&key) {
            return m.clone();
        }
        let media = Arc::new(Media {
            width,
            height,
            sps: h264::sps(width, height),
            pps: h264::pps(),
            idr: (0..PICTURES_PER_CYCLE)
                .map(|step| {
                    let picture = match self.photos.get(key.2 as usize % self.photos.len().max(1)) {
                        Some(photo) => h264::photo_picture(photo, width, height, step),
                        None => h264::test_picture(width, height, key.2, step),
                    };
                    h264::idr(&picture, step % 2)
                })
                .collect(),
        });
        self.entries.lock().unwrap().entry(key).or_insert(media).clone()
    }
}

pub struct RtspServer {
    pub port: u16,
    pub controls: Arc<Controls>,
}

/// Starts the server on `bind:port` (port 0 picks a free port).
pub async fn start(bind: &str, port: u16, config: RtspConfig) -> std::io::Result<RtspServer> {
    assert!((1..=16).contains(&config.gop) && config.fps >= 1);
    let listener = TcpListener::bind((bind, port)).await?;
    let port = listener.local_addr()?.port();
    let controls = Arc::new(Controls::default());
    let cache = Arc::new(MediaCache { photos: config.photos.clone(), ..MediaCache::default() });
    let ctl = controls.clone();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else { continue };
            if ctl.refuse.load(Ordering::SeqCst) {
                continue;
            }
            let (ctl, cache, config) = (ctl.clone(), cache.clone(), config.clone());
            tokio::spawn(async move {
                ctl.connections.fetch_add(1, Ordering::SeqCst);
                let _ = connection(socket, &ctl, &cache, &config).await;
                ctl.connections.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(RtspServer { port, controls })
}

struct Request {
    method: String,
    url: String,
    headers: HashMap<String, String>,
}

/// Reads one RTSP request, skipping interleaved binary frames (RTCP) that
/// clients send on the same connection.
async fn read_request<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> std::io::Result<Option<Request>> {
    loop {
        let first = match reader.fill_buf().await? {
            [] => return Ok(None),
            buf => buf[0],
        };
        if first == b'$' {
            let mut header = [0u8; 4];
            reader.read_exact(&mut header).await?;
            let len = u16::from_be_bytes([header[2], header[3]]) as usize;
            let mut skip = vec![0u8; len];
            reader.read_exact(&mut skip).await?;
            continue;
        }
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(method), Some(url)) = (parts.next(), parts.next()) else { return Ok(None) };
        let mut req = Request { method: method.to_string(), url: url.to_string(), headers: HashMap::new() };
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).await? == 0 {
                return Ok(None);
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                req.headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        if let Some(len) = req.headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) {
            let mut body = vec![0u8; len.min(65536)];
            reader.read_exact(&mut body).await?;
        }
        return Ok(Some(req));
    }
}

fn md5_hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

fn digest_param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let start = header.find(&format!("{key}=\""))? + key.len() + 2;
    let end = header[start..].find('"')? + start;
    Some(&header[start..end])
}

fn authorised(req: &Request, creds: &(String, String), nonce: &str) -> bool {
    let Some(auth) = req.headers.get("authorization") else { return false };
    if !auth.starts_with("Digest ") {
        return false;
    }
    let (Some(user), Some(realm), Some(got_nonce), Some(uri), Some(response)) = (
        digest_param(auth, "username"),
        digest_param(auth, "realm"),
        digest_param(auth, "nonce"),
        digest_param(auth, "uri"),
        digest_param(auth, "response"),
    ) else {
        return false;
    };
    if user != creds.0 || got_nonce != nonce {
        return false;
    }
    let ha1 = md5_hex(&format!("{user}:{realm}:{}", creds.1));
    let ha2 = md5_hex(&format!("{}:{uri}", req.method));
    response == md5_hex(&format!("{ha1}:{nonce}:{ha2}"))
}

enum Target {
    Video {
        channel: u32,
        main: bool,
    },
    /// Dahua-style recorder playback; plays `secs` seconds, then the
    /// server closes the connection, as a recorder does at the end.
    Playback {
        channel: u32,
        main: bool,
        secs: u32,
    },
    AudioOnly,
}

fn resolve(url: &str, channels: u32) -> Option<Target> {
    // rtsp://host:port/ch3/main[/trackID=0]
    let path = url.split("://").nth(1)?.split_once('/')?.1;
    let path = path.split('?').next()?;
    if path == "cam/playback" {
        return playback_target(url, channels);
    }
    let mut parts = path.split('/');
    let first = parts.next()?;
    if first == "audio-only" {
        return Some(Target::AudioOnly);
    }
    let channel: u32 = first.strip_prefix("ch")?.parse().ok()?;
    let main = match parts.next()? {
        "main" => true,
        "sub" => false,
        _ => return None,
    };
    (1..=channels).contains(&channel).then_some(Target::Video { channel, main })
}

/// `/cam/playback?channel=N&subtype=S&starttime=Y_M_D_h_m_s&endtime=...`
fn playback_target(url: &str, channels: u32) -> Option<Target> {
    let query = url.split_once('?')?.1;
    let get = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(k).and_then(|v| v.strip_prefix('=')));
    let channel: u32 = get("channel")?.parse().ok()?;
    let main = get("subtype").unwrap_or("0") == "0";
    let t = |k: &str| chrono::NaiveDateTime::parse_from_str(get(k)?, "%Y_%m_%d_%H_%M_%S").ok();
    let (start, end) = (t("starttime")?, t("endtime")?);
    let secs = u32::try_from((end - start).num_seconds()).ok().filter(|s| *s > 0)?;
    (1..=channels).contains(&channel).then_some(Target::Playback { channel, main, secs })
}

fn sdp(media: Option<&Media>) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut s =
        String::from("v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=Sentravue camera simulator\r\nt=0 0\r\na=control:*\r\n");
    match media {
        Some(m) => s.push_str(&format!(
            "m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
             a=fmtp:96 packetization-mode=1;profile-level-id={:02X}{:02X}{:02X};sprop-parameter-sets={},{}\r\n\
             a=control:trackID=0\r\n",
            h264::PROFILE_IDC,
            h264::CONSTRAINTS,
            h264::LEVEL_IDC,
            b64.encode(&m.sps),
            b64.encode(&m.pps)
        )),
        None => s.push_str("m=audio 0 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=control:trackID=1\r\n"),
    }
    s
}

/// Splits one NAL unit into RTP packets (single NAL or FU-A) and appends
/// them, interleaved-framed, to `out`.
fn packetize(out: &mut Vec<u8>, nal: &[u8], seq: &mut u16, timestamp: u32, ssrc: u32, last_of_frame: bool) {
    let mut push = |payload: &[&[u8]], marker: bool, out: &mut Vec<u8>| {
        let len: usize = 12 + payload.iter().map(|p| p.len()).sum::<usize>();
        out.extend_from_slice(&[b'$', 0]);
        out.extend_from_slice(&(len as u16).to_be_bytes());
        out.push(0x80);
        out.push(96 | if marker { 0x80 } else { 0 });
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&timestamp.to_be_bytes());
        out.extend_from_slice(&ssrc.to_be_bytes());
        for p in payload {
            out.extend_from_slice(p);
        }
        *seq = seq.wrapping_add(1);
    };
    if nal.len() <= MAX_RTP_PAYLOAD {
        push(&[nal], last_of_frame, out);
        return;
    }
    let indicator = (nal[0] & 0xE0) | 28;
    let kind = nal[0] & 0x1F;
    let body = &nal[1..];
    let chunks: Vec<&[u8]> = body.chunks(MAX_RTP_PAYLOAD - 2).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let start = i == 0;
        let end = i == chunks.len() - 1;
        let header = [indicator, kind | if start { 0x80 } else { 0 } | if end { 0x40 } else { 0 }];
        push(&[&header, chunk], end && last_of_frame, out);
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream(
    writer: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    media: Arc<Media>,
    controls: Arc<Controls>,
    config: RtspConfig,
    generation: u64,
    mut seq: u16,
    limit: Option<u32>,
    speed: f32,
) {
    let ssrc = 0x4355_4C56;
    // A recorder honouring Scale sends faster (or slower) in wall time;
    // RTP timestamps stay in media time.
    let mut tick = tokio::time::interval(Duration::from_secs_f64(1.0 / (config.fps as f64 * speed as f64)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let ticks_per_frame = 90_000 / config.fps;
    let mut frame: u32 = 0;
    let mut buf = Vec::with_capacity(512 * 1024);
    loop {
        tick.tick().await;
        if limit.is_some_and(|l| frame >= l) {
            // End of the recording: the recorder closes the connection.
            let _ = writer.lock().await.shutdown().await;
            return;
        }
        if controls.generation.load(Ordering::SeqCst) != generation {
            let _ = writer.lock().await.shutdown().await;
            return;
        }
        if controls.stalled.load(Ordering::SeqCst) {
            continue;
        }
        let timestamp = frame.wrapping_mul(ticks_per_frame);
        buf.clear();
        let in_gop = frame % config.gop;
        if in_gop == 0 {
            let picture = &media.idr[((frame / config.gop) % PICTURES_PER_CYCLE) as usize];
            packetize(&mut buf, &media.sps, &mut seq, timestamp, ssrc, false);
            packetize(&mut buf, &media.pps, &mut seq, timestamp, ssrc, false);
            packetize(&mut buf, picture, &mut seq, timestamp, ssrc, true);
        } else {
            let p = h264::p_skip(media.width, media.height, in_gop);
            packetize(&mut buf, &p, &mut seq, timestamp, ssrc, true);
        }
        frame = frame.wrapping_add(1);
        if writer.lock().await.write_all(&buf).await.is_err() {
            return;
        }
    }
}

async fn connection(
    socket: TcpStream,
    controls: &Arc<Controls>,
    cache: &Arc<MediaCache>,
    config: &RtspConfig,
) -> std::io::Result<()> {
    socket.set_nodelay(true).ok();
    let (read, write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let writer = Arc::new(tokio::sync::Mutex::new(write));
    let generation = controls.generation.load(Ordering::SeqCst);
    let mut nonce_bytes = [0u8; 16];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut nonce_bytes);
    let nonce = hex::encode(nonce_bytes);
    let mut media: Option<Arc<Media>> = None;
    let mut streaming: Option<tokio::task::JoinHandle<()>> = None;
    // Frames to send before closing (recorder playback); None for live.
    let mut limit: Option<u32> = None;

    let result = async {
        loop {
            let req = tokio::select! {
                r = read_request(&mut reader) => r?,
                _ = async {
                    while controls.generation.load(Ordering::SeqCst) == generation {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                } => None,
            };
            let Some(req) = req else { return Ok::<(), std::io::Error>(()) };
            let cseq = req.headers.get("cseq").cloned().unwrap_or_else(|| "0".into());
            let reply = |status: &str, extra: String, body: String| {
                let mut r = format!("RTSP/1.0 {status}\r\nCSeq: {cseq}\r\nServer: camsim\r\n{extra}");
                if !body.is_empty() {
                    r.push_str(&format!("Content-Length: {}\r\n", body.len()));
                }
                r.push_str("\r\n");
                r.push_str(&body);
                r
            };

            let creds = controls.credentials.lock().unwrap().clone();
            let needs_auth = req.method != "OPTIONS";
            let response = if let (true, Some(c)) = (needs_auth, &creds) {
                if authorised(&req, c, &nonce) {
                    None
                } else {
                    Some(reply(
                        "401 Unauthorized",
                        format!("WWW-Authenticate: Digest realm=\"camsim\", nonce=\"{nonce}\"\r\n"),
                        String::new(),
                    ))
                }
            } else {
                None
            };

            let response = match response {
                Some(r) => r,
                None => match req.method.as_str() {
                    "OPTIONS" => reply(
                        "200 OK",
                        "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER\r\n".into(),
                        String::new(),
                    ),
                    "DESCRIBE" => match resolve(&req.url, config.channels) {
                        Some(Target::Playback { channel, main, secs }) => {
                            controls.playback_requests.lock().unwrap().push(req.url.clone());
                            limit = Some(secs * config.fps);
                            let (w, h) = if main { MAIN } else { SUB };
                            let m = cache.get(w, h, channel - 1);
                            let body = sdp(Some(&m));
                            media = Some(m);
                            reply(
                                "200 OK",
                                format!(
                                    "Content-Base: {}/\r\nContent-Type: application/sdp\r\n",
                                    req.url.trim_end_matches('/')
                                ),
                                body,
                            )
                        }
                        Some(Target::Video { channel, main }) => {
                            let (w, h) = if main { MAIN } else { SUB };
                            let m = cache.get(w, h, channel - 1);
                            let body = sdp(Some(&m));
                            media = Some(m);
                            reply(
                                "200 OK",
                                format!("Content-Base: {}/\r\nContent-Type: application/sdp\r\n", req.url.trim_end_matches('/')),
                                body,
                            )
                        }
                        Some(Target::AudioOnly) => reply(
                            "200 OK",
                            format!("Content-Base: {}/\r\nContent-Type: application/sdp\r\n", req.url.trim_end_matches('/')),
                            sdp(None),
                        ),
                        None => reply("404 Not Found", String::new(), String::new()),
                    },
                    "SETUP" => {
                        let transport = req.headers.get("transport").cloned().unwrap_or_default();
                        if transport.contains("RTP/AVP/TCP") && transport.contains("interleaved") {
                            reply(
                                "200 OK",
                                "Transport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=43554C56\r\nSession: 4355564D;timeout=60\r\n".into(),
                                String::new(),
                            )
                        } else {
                            reply("461 Unsupported Transport", String::new(), String::new())
                        }
                    }
                    "PLAY" => match &media {
                        Some(m) => {
                            let seq: u16 = 1000;
                            let scale = req.headers.get("scale").cloned();
                            controls.play_scales.lock().unwrap().push(scale.clone());
                            // Scale applies to recorder playback only, as on real devices.
                            let speed = match (&scale, limit) {
                                (Some(v), Some(_)) => v.trim().parse::<f32>().ok().filter(|v| *v > 0.0).unwrap_or(1.0),
                                _ => 1.0,
                            };
                            let scale_echo = scale.map(|v| format!("Scale: {v}\r\n")).unwrap_or_default();
                            let r = reply(
                                "200 OK",
                                format!(
                                    "Session: 4355564D\r\nRange: npt=0.000-\r\n{scale_echo}RTP-Info: url={}/trackID=0;seq={seq};rtptime=0\r\n",
                                    req.url.trim_end_matches('/')
                                ),
                                String::new(),
                            );
                            writer.lock().await.write_all(r.as_bytes()).await?;
                            controls.total_sessions.fetch_add(1, Ordering::SeqCst);
                            if let Some(old) = streaming.take() {
                                old.abort();
                            }
                            streaming = Some(tokio::spawn(stream(
                                writer.clone(),
                                m.clone(),
                                controls.clone(),
                                config.clone(),
                                generation,
                                seq,
                                limit,
                                speed,
                            )));
                            continue;
                        }
                        None => reply("455 Method Not Valid in This State", String::new(), String::new()),
                    },
                    "TEARDOWN" => {
                        let r = reply("200 OK", String::new(), String::new());
                        writer.lock().await.write_all(r.as_bytes()).await?;
                        return Ok(());
                    }
                    "GET_PARAMETER" | "SET_PARAMETER" => reply("200 OK", "Session: 4355564D\r\n".into(), String::new()),
                    _ => reply("405 Method Not Allowed", String::new(), String::new()),
                },
            };
            writer.lock().await.write_all(response.as_bytes()).await?;
        }
    }
    .await;
    if let Some(task) = streaming {
        task.abort();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_resolution() {
        assert!(matches!(resolve("rtsp://127.0.0.1:8554/ch2/main", 4), Some(Target::Video { channel: 2, main: true })));
        assert!(matches!(resolve("rtsp://h/ch4/sub/trackID=0", 4), Some(Target::Video { channel: 4, main: false })));
        assert!(matches!(resolve("rtsp://h/audio-only", 4), Some(Target::AudioOnly)));
        assert!(resolve("rtsp://h/ch5/main", 4).is_none());
        assert!(resolve("rtsp://h/ch0/main", 4).is_none());
        assert!(resolve("rtsp://h/nosuch", 4).is_none());
        assert!(resolve("rtsp://h/ch1/other", 4).is_none());
    }

    #[test]
    fn fragmentation_units() {
        let nal: Vec<u8> = std::iter::once(0x65).chain((0..4000).map(|i| i as u8)).collect();
        let mut out = Vec::new();
        let mut seq = 10;
        packetize(&mut out, &nal, &mut seq, 9000, 1, true);
        assert_eq!(seq, 13, "4000 bytes need three fragments");
        // First packet: interleaved header, RTP header, FU indicator/header.
        assert_eq!(out[0], b'$');
        let len = u16::from_be_bytes([out[2], out[3]]) as usize;
        assert_eq!(len, 12 + 2 + (MAX_RTP_PAYLOAD - 2));
        assert_eq!(out[4 + 12], (0x65 & 0xE0) | 28);
        assert_eq!(out[4 + 13], 0x80 | 5, "start bit and NAL type");
        assert_eq!(out[5] & 0x80, 0, "marker only on the last fragment");
        // Reassemble and compare.
        let mut rebuilt = vec![0x65];
        let mut pos = 0;
        let mut last_marker = false;
        while pos < out.len() {
            let l = u16::from_be_bytes([out[pos + 2], out[pos + 3]]) as usize;
            last_marker = out[pos + 5] & 0x80 != 0;
            rebuilt.extend_from_slice(&out[pos + 4 + 14..pos + 4 + l]);
            pos += 4 + l;
        }
        assert_eq!(rebuilt, nal);
        assert!(last_marker);
    }

    #[test]
    fn small_nal_is_sent_whole() {
        let mut out = Vec::new();
        let mut seq = 0;
        packetize(&mut out, &[0x41, 1, 2, 3], &mut seq, 0, 1, true);
        assert_eq!(seq, 1);
        assert_eq!(&out[16..], &[0x41, 1, 2, 3]);
        assert_eq!(out[5], 96 | 0x80);
    }
}
