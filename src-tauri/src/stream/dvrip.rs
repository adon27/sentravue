//! Live video over the Dahua private protocol ("DVRIP", TCP 37777), the
//! protocol SmartPSS uses. A fallback for recorder channels that the
//! recorder refuses to serve over RTSP (404, or no answer) although it
//! records them and SmartPSS shows them.
//!
//! One connection = one login session for one channel:
//!
//! 1. Main connection: realm request, then one login (`user&&H1H2`, see
//!    [`login_body`]). A refused login is never repeated here; the caller
//!    waits [`super::session::AUTH_RETRY`] and [`DvripState`] holds every
//!    other channel of that recorder back for the same time.
//! 2. Media connection bound to the session: either the binary
//!    sub-connection (`0xf1`) plus a monitor request (`0x11`) on the main
//!    connection, or, on recorders with protocol version > 5, the text
//!    commands (`0xf4`, `AddObject Passive` / `AckSubChannel` /
//!    `Monitor.General`).
//! 3. The media connection carries `0xbc` packets whose bodies are a DHAV
//!    stream; DHAV frames hold Annex B H.264/H.265, converted here to the
//!    length-prefixed frames and decoder configuration that the RTSP source
//!    produces, so viewers and the decoder pool see no difference.
//! 4. On stop: monitor off and logout, best effort; closing the main
//!    connection ends the session in any case.
//!
//! Sources: see `docs/dvrip-fallback.md`. The password is used only for
//! the login hash; it is never logged, stored or sent in clear.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use md5::{Digest as _, Md5};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use super::rtsp::{RtspError, Sink, CONNECT_TIMEOUT, FRAME_TIMEOUT};
use super::types::{Codec, Frame, VideoConfig};

/// The recorder port SmartPSS uses.
pub const DEFAULT_PORT: u16 = 37777;

const HEADER_LEN: usize = 32;
/// Largest packet body accepted (a 4K key frame is well below this).
const MAX_BODY: usize = 8 * 1024 * 1024;
/// How long one request on the main connection may take.
const REPLY_TIMEOUT: Duration = Duration::from_secs(8);
/// Keep-alive interval on the main connection.
const HEARTBEAT: Duration = Duration::from_secs(20);

const CMD_LOGIN: u8 = 0xa0;
const CMD_LOGIN_REPLY: u8 = 0xb0;
const CMD_HEARTBEAT: u8 = 0xa1;
const CMD_MONITOR: u8 = 0x11;
const CMD_SUBCONN: u8 = 0xf1;
const CMD_TEXT: u8 = 0xf4;
const CMD_RPC: u8 = 0xf6;
const CMD_LIVE_DATA: u8 = 0xbc;
/// Playback of one recording file from a time (binary flavour).
const CMD_PLAYBACK: u8 = 0xc2;
const CMD_PLAYBACK_STOP: u8 = 0xc9;
/// Playback media; an empty one marks the end of the requested range.
const CMD_PLAYBACK_DATA: u8 = 0xbb;
/// Sub-connection kinds (`0xf1` header byte 12).
const SUBCONN_LIVE: u8 = 1;
const SUBCONN_PLAYBACK: u8 = 2;

const LOGIN_OK: u16 = 0x0008;

/// Where to reach one channel over the private protocol. Set by the
/// resolver for live video of Dahua-driver devices only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DvripTarget {
    pub host: String,
    pub port: u16,
    /// Channel number as the recorder counts it (1-based).
    pub channel: u32,
    pub sub: bool,
}

/// What the engine remembers about the private protocol, shared by every
/// stream session.
#[derive(Default)]
pub struct DvripState {
    /// Channels whose video came over the private protocol: they use it
    /// first from then on.
    works: Mutex<HashSet<i64>>,
    /// Recorders that refused a login, with when.
    refused: Mutex<HashMap<String, Instant>>,
    /// One login at a time per recorder, so that a refused login stops the
    /// others before they are sent.
    login_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Channels for which the private protocol gave no video (an empty
    /// recorder channel answers the request but sends nothing), with when.
    no_video: Mutex<HashMap<i64, Instant>>,
    /// Where [`DvripState::works`] is kept across restarts; without it a
    /// channel would wait for two RTSP time-outs again after every start.
    file: Option<std::path::PathBuf>,
    save_lock: Mutex<()>,
}

/// How long a channel that gave no video over the private protocol is not
/// tried over it again. Each try is a login; an empty channel would
/// otherwise cost one at every RTSP retry (seconds apart after time-outs).
pub const NO_VIDEO_RETRY: Duration = Duration::from_secs(600);

impl DvripState {
    pub fn works(&self, channel_id: i64) -> bool {
        self.works.lock().unwrap_or_else(|e| e.into_inner()).contains(&channel_id)
    }

    /// State that keeps the channels using the private protocol in `file`
    /// (a JSON list of channel ids), read now and written on each change.
    pub fn persistent(file: std::path::PathBuf) -> DvripState {
        let works: HashSet<i64> = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<i64>>(&t).ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        if !works.is_empty() {
            tracing::info!(channels = works.len(), "channels that use the private protocol first, from the last run");
        }
        DvripState { works: Mutex::new(works), file: Some(file), ..Default::default() }
    }

    /// Writes the current list. Called without `works` held, so stream
    /// workers checking it never wait on the disk; `save_lock` keeps two
    /// writes from interleaving, and each writes the list as it is then.
    fn save(&self) {
        let Some(file) = &self.file else { return };
        let _one_writer = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<i64> = self.works.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
        ids.sort_unstable();
        let tmp = file.with_extension("json.tmp");
        let written = serde_json::to_string(&ids)
            .map_err(std::io::Error::other)
            .and_then(|text| std::fs::write(&tmp, text))
            .and_then(|_| std::fs::rename(&tmp, file));
        if let Err(e) = written {
            tracing::warn!(error = %e, file = %file.display(), "could not save the private-protocol channel list");
        }
    }

    pub fn remember(&self, channel_id: i64) {
        let added = self.works.lock().unwrap_or_else(|e| e.into_inner()).insert(channel_id);
        if added {
            self.save();
        }
        self.no_video.lock().unwrap_or_else(|e| e.into_inner()).remove(&channel_id);
    }

    pub fn forget(&self, channel_id: i64) {
        let removed = self.works.lock().unwrap_or_else(|e| e.into_inner()).remove(&channel_id);
        if removed {
            self.save();
        }
    }

    /// Records that the private protocol gave no video for `channel_id`.
    pub fn note_no_video(&self, channel_id: i64) {
        self.forget(channel_id);
        self.no_video.lock().unwrap_or_else(|e| e.into_inner()).insert(channel_id, Instant::now());
    }

    /// True while a no-video result for `channel_id` is more recent than
    /// [`NO_VIDEO_RETRY`].
    pub fn recently_empty(&self, channel_id: i64) -> bool {
        self.recently_empty_within(channel_id, NO_VIDEO_RETRY)
    }

    fn recently_empty_within(&self, channel_id: i64, window: Duration) -> bool {
        let map = self.no_video.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&channel_id).is_some_and(|t| t.elapsed() < window)
    }

    /// True while a login refused by `host` is more recent than
    /// [`super::session::AUTH_RETRY`].
    pub fn blocked(&self, host: &str) -> bool {
        let refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        refused.get(host).is_some_and(|t| t.elapsed() < super::session::AUTH_RETRY)
    }

    fn note_refused(&self, host: &str) {
        self.refused.lock().unwrap_or_else(|e| e.into_inner()).insert(host.to_string(), Instant::now());
    }

    fn clear_refused(&self, host: &str) {
        self.refused.lock().unwrap_or_else(|e| e.into_inner()).remove(host);
    }

    fn login_lock(&self, host: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.login_locks.lock().unwrap_or_else(|e| e.into_inner()).entry(host.to_string()).or_default().clone()
    }
}

// ---------------------------------------------------------------- packets

struct Packet {
    header: [u8; HEADER_LEN],
    body: Vec<u8>,
}

impl Packet {
    fn cmd(&self) -> u8 {
        self.header[0]
    }
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn header(cmd: u8, body_len: usize) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[0] = cmd;
    h[4..8].copy_from_slice(&(body_len as u32).to_le_bytes());
    h
}

async fn read_packet<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Packet> {
    let mut header = [0u8; HEADER_LEN];
    r.read_exact(&mut header).await?;
    let len = le32(&header, 4) as usize;
    if len > MAX_BODY {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "packet too large"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(Packet { header, body })
}

async fn write_packet<W: AsyncWrite + Unpin>(w: &mut W, header: &[u8; HEADER_LEN], body: &[u8]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(HEADER_LEN + body.len());
    buf.extend_from_slice(header);
    buf.extend_from_slice(body);
    w.write_all(&buf).await?;
    w.flush().await
}

/// Two header layouts for the login exchange are published: the one
/// DahuaConsole and BetterNVR send, and the one captured from NetSDK by
/// dvripkit. The realm request carries no credentials, so the second is
/// tried only when the recorder ignores the first; the login then uses the
/// same layout as the realm request that was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Classic,
    NetSdk,
}

fn realm_request(layout: Layout) -> [u8; HEADER_LEN] {
    let mut h = header(CMD_LOGIN, 0);
    match layout {
        Layout::Classic => {
            h[1] = 0x01;
            h[24..32].copy_from_slice(&[0x05, 0x02, 0x01, 0x01, 0x00, 0x00, 0xa1, 0xaa]);
        }
        Layout::NetSdk => {
            h[0..4].copy_from_slice(&[0xa0, 0x05, 0x00, 0x60]);
            crate::util::fill_random(&mut h[8..24]);
            h[24..32].copy_from_slice(&[0x04, 0x02, 0x00, 0x01, 0x00, 0x00, 0xa1, 0xaa]);
        }
    }
    h
}

fn login_header(layout: Layout, body_len: usize) -> [u8; HEADER_LEN] {
    let mut h = header(CMD_LOGIN, body_len);
    match layout {
        Layout::Classic => {
            h[1] = 0x05;
            h[24..32].copy_from_slice(&[0x05, 0x02, 0x00, 0x08, 0x00, 0x00, 0xa1, 0xaa]);
        }
        Layout::NetSdk => {
            h[0..4].copy_from_slice(&[0xa0, 0x05, 0x00, 0x60]);
            h[24..32].copy_from_slice(&[0x04, 0x02, 0x00, 0x08, 0x00, 0x00, 0xa1, 0xaa]);
        }
    }
    h
}

fn md5_upper(s: &str) -> String {
    hex::encode_upper(Md5::digest(s.as_bytes()))
}

/// Dahua's legacy 8-character password digest.
fn gen1_hash(password: &str) -> String {
    let d = Md5::digest(password.as_bytes());
    (0..8)
        .map(|i| {
            let v = (d[2 * i] as u32 + d[2 * i + 1] as u32) % 62;
            (match v {
                0..=9 => v + 48,
                10..=35 => v + 55,
                _ => v + 61,
            }) as u8 as char
        })
        .collect()
}

/// Login body `user&&H1H2`, as NetSDK sends it:
/// `HA1 = MD5(user:realm:password)`, `H1 = MD5(user:random:HA1)`,
/// `H2 = MD5(user:random:gen1(password))`, all upper-case hex; `realm` is
/// the challenge text including its `Login to ` prefix.
fn login_body(user: &str, password: &str, realm: &str, random: &str) -> String {
    let ha1 = md5_upper(&format!("{user}:{realm}:{password}"));
    let h1 = md5_upper(&format!("{user}:{random}:{ha1}"));
    let h2 = md5_upper(&format!("{user}:{random}:{}", gen1_hash(password)));
    format!("{user}&&{h1}{h2}")
}

fn parse_kv(text: &str) -> HashMap<String, String> {
    text.split('\n')
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let (k, v) = line.split_once(':')?;
            (!k.trim().is_empty()).then(|| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

/// Realm and random from a challenge reply (`Realm:Login to X\r\nRandom:N`).
fn parse_challenge(body: &[u8]) -> Option<(String, String)> {
    let kv = parse_kv(&String::from_utf8_lossy(body));
    let realm = kv.get("Realm").filter(|r| !r.is_empty())?.clone();
    let random = kv.get("Random").filter(|r| !r.is_empty())?.clone();
    Some((realm, random))
}

fn subconn_request(session: u32, channel: u32, kind: u8) -> [u8; HEADER_LEN] {
    let mut h = header(CMD_SUBCONN, 0);
    h[2] = (channel >> 8) as u8;
    h[8..12].copy_from_slice(&session.to_le_bytes());
    h[12] = kind;
    h[13] = channel as u8;
    h
}

/// Monitor request: header bytes 8.. flag the channels to send, body bytes
/// give each one's stream (0 main, 1 sub). `None` turns monitoring off.
fn monitor_request(on: Option<(u32, bool)>, channel_count: u16) -> ([u8; HEADER_LEN], Vec<u8>) {
    let len = (channel_count as usize).max(16);
    let mut h = header(CMD_MONITOR, len);
    h[3] = 1;
    let mut body = vec![0u8; len];
    if let Some((channel, sub)) = on {
        let i = channel as usize - 1;
        h[8 + i] = 1;
        body[i] = sub as u8;
    }
    (h, body)
}

fn io_error(what: &str, e: std::io::Error) -> RtspError {
    match e.kind() {
        std::io::ErrorKind::ConnectionRefused => {
            RtspError::Connection("the recorder does not accept private-protocol (37777) connections".into())
        }
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset => {
            RtspError::Connection(format!("private protocol: the recorder closed the connection while {what}"))
        }
        _ => RtspError::Connection(format!("private protocol: {e} while {what}")),
    }
}

async fn timed<T>(
    what: &str,
    limit: Duration,
    fut: impl std::future::Future<Output = std::io::Result<T>>,
) -> Result<T, RtspError> {
    match tokio::time::timeout(limit, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(io_error(what, e)),
        Err(_) => Err(RtspError::Timeout(format!("{what} (private protocol)"))),
    }
}

async fn connect(target: &DvripTarget) -> Result<TcpStream, RtspError> {
    let s = timed("connecting", CONNECT_TIMEOUT, TcpStream::connect((target.host.as_str(), target.port))).await?;
    let _ = s.set_nodelay(true);
    Ok(s)
}

/// A logged-in session.
struct Login {
    session: u32,
    channel_count: u16,
    version: u8,
    layout: Layout,
}

/// Asks for the challenge. `Ok(None)`: the recorder ignored this layout.
async fn challenge(main: &mut TcpStream, layout: Layout) -> Result<Option<(String, String)>, RtspError> {
    timed("asking for the login challenge", REPLY_TIMEOUT, write_packet(main, &realm_request(layout), &[])).await?;
    match tokio::time::timeout(Duration::from_secs(5), read_packet(main)).await {
        Err(_) => Ok(None),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Ok(Err(e)) => Err(io_error("reading the login challenge", e)),
        Ok(Ok(p)) if p.cmd() == CMD_LOGIN_REPLY => Ok(parse_challenge(&p.body)),
        Ok(Ok(_)) => Ok(None),
    }
}

/// Realm request (credential-free) and exactly one login.
async fn login(
    target: &DvripTarget,
    username: &str,
    password: &str,
    state: &DvripState,
) -> Result<(TcpStream, Login), RtspError> {
    if state.blocked(&target.host) {
        return Err(RtspError::Auth);
    }
    let mut main = connect(target).await?;
    let mut layout = Layout::Classic;
    let mut got = challenge(&mut main, layout).await?;
    if got.is_none() {
        layout = Layout::NetSdk;
        main = connect(target).await?;
        got = challenge(&mut main, layout).await?;
    }
    let (realm, random) = got.ok_or_else(|| {
        RtspError::Unsupported("the recorder did not answer the private-protocol login challenge".into())
    })?;

    // One login per recorder at a time; after a refusal the others wait.
    let lock = state.login_lock(&target.host);
    let _guard = lock.lock().await;
    if state.blocked(&target.host) {
        return Err(RtspError::Auth);
    }
    let body = login_body(username, password, &realm, &random);
    let h = login_header(layout, body.len());
    timed("logging in", REPLY_TIMEOUT, write_packet(&mut main, &h, body.as_bytes())).await?;
    drop(body);
    let reply = loop {
        let p = timed("waiting for the login answer", REPLY_TIMEOUT, read_packet(&mut main)).await?;
        if p.cmd() == CMD_LOGIN_REPLY {
            break p;
        }
    };
    let code = u16::from_be_bytes([reply.header[8], reply.header[9]]);
    if code != LOGIN_OK {
        state.note_refused(&target.host);
        tracing::warn!(
            host = %target.host,
            code = format!("0x{code:04x}"),
            meaning = refusal_meaning(code),
            "recorder refused the private-protocol login; not retried for 5 minutes"
        );
        return Err(RtspError::Auth);
    }
    state.clear_refused(&target.host);
    let info = Login {
        session: le32(&reply.header, 16),
        channel_count: reply.header[10] as u16 | (reply.header[2] as u16) << 8,
        version: reply.header[3] >> 4,
        layout,
    };
    Ok((main, info))
}

fn refusal_meaning(code: u16) -> &'static str {
    match code {
        0x0100 => "wrong password",
        0x0101 => "unknown user",
        0x0104 => "account locked",
        0x0105 => "address blocked",
        0x010a => "too many connections",
        0x010d => "address not permitted",
        0x0111 | 0x0112 => "device not initialised",
        0x0303 => "user already logged in",
        _ => "unknown",
    }
}

/// Sends a text command on the main connection and waits for its answer.
async fn text_request(main: &mut TcpStream, tid: u32, body: &str) -> Result<HashMap<String, String>, RtspError> {
    let full = format!("TransactionID:{tid}\r\n{body}");
    timed("sending a command", REPLY_TIMEOUT, write_packet(main, &header(CMD_TEXT, full.len()), full.as_bytes()))
        .await?;
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let p = timed("waiting for an answer", left, read_packet(main)).await?;
        if p.cmd() != CMD_TEXT {
            continue;
        }
        let kv = parse_kv(&String::from_utf8_lossy(&p.body));
        if kv.get("TransactionID").and_then(|t| t.parse::<u32>().ok()) == Some(tid) {
            return Ok(kv);
        }
    }
}

fn fault(kv: &HashMap<String, String>) -> Option<String> {
    match kv.get("FaultCode").map(String::as_str) {
        Some("OK") => None,
        Some("ChannelNotAdd") => Some("no camera is connected to this recorder channel".into()),
        Some(other) => Some(other.to_string()),
        None => Some("no result".into()),
    }
}

/// How the media connection was opened, for stopping it.
enum Media {
    /// Not opened: only log out.
    Nothing,
    Binary,
    Text {
        connection: String,
    },
}

async fn open_media(
    main: &mut TcpStream,
    target: &DvripTarget,
    login: &Login,
) -> Result<(TcpStream, Media), RtspError> {
    open_connection(main, target, login, false).await
}

/// Opens the media connection bound to the login session. Live video is
/// asked for at once; a playback connection is only opened, and each file
/// is then asked for with [`playback_request`] or `PlayBack.General`.
async fn open_connection(
    main: &mut TcpStream,
    target: &DvripTarget,
    login: &Login,
    playback: bool,
) -> Result<(TcpStream, Media), RtspError> {
    let stream = target.sub as u8;
    if login.version <= 5 {
        if target.channel as usize > 24 || target.channel as usize > (login.channel_count as usize).max(16) {
            return Err(RtspError::Unsupported(format!("channel {} over the private protocol", target.channel)));
        }
        let mut media = connect(target).await?;
        timed(
            "opening the video connection",
            REPLY_TIMEOUT,
            write_packet(
                &mut media,
                &subconn_request(login.session, target.channel, if playback { SUBCONN_PLAYBACK } else { SUBCONN_LIVE }),
                &[],
            ),
        )
        .await?;
        let reply = timed("opening the video connection", REPLY_TIMEOUT, read_packet(&mut media)).await?;
        if reply.cmd() != CMD_SUBCONN {
            return Err(RtspError::Connection(format!(
                "private protocol: unexpected answer 0x{:02x} to the video connection",
                reply.cmd()
            )));
        }
        if playback {
            return Ok((media, Media::Binary));
        }
        let (h, b) = monitor_request(Some((target.channel, target.sub)), login.channel_count);
        timed("asking for video", REPLY_TIMEOUT, write_packet(main, &h, &b)).await?;
        return Ok((media, Media::Binary));
    }

    let kv = text_request(
        main,
        1,
        "Method:AddObject\r\nParameterName:Dahua.Device.Network.ControlConnection.Passive\r\nConnectProtocol:0\r\n\r\n",
    )
    .await?;
    let cid = kv.get("ConnectionID").filter(|c| c.parse::<u32>().is_ok()).cloned().ok_or_else(|| {
        RtspError::Connection("private protocol: the recorder did not open a video connection".into())
    })?;
    let mut media = connect(target).await?;
    let ack = format!(
        "TransactionID:0\r\nMethod:GetParameterNames\r\nParameterName:Dahua.Device.Network.ControlConnection.AckSubChannel\r\n\
         SessionID:{}\r\nConnectionID:{cid}\r\nEncrypt:0\r\n\r\n",
        login.session
    );
    timed(
        "opening the video connection",
        REPLY_TIMEOUT,
        write_packet(&mut media, &header(CMD_TEXT, ack.len()), ack.as_bytes()),
    )
    .await?;
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let p = timed("opening the video connection", left, read_packet(&mut media)).await?;
        if p.cmd() != CMD_TEXT {
            continue;
        }
        let kv = parse_kv(&String::from_utf8_lossy(&p.body));
        if !kv.get("ParameterName").is_some_and(|n| n.ends_with("AckSubChannel")) {
            continue;
        }
        if let Some(f) = fault(&kv) {
            return Err(RtspError::Connection(format!("private protocol: video connection refused ({f})")));
        }
        break;
    }
    if playback {
        return Ok((media, Media::Text { connection: cid }));
    }
    let kv = text_request(
        main,
        2,
        &format!(
            "Method:GetParameterNames\r\nParameterName:Dahua.Device.Network.Monitor.General\r\nchannel:{}\r\n\
             state:1\r\nConnectionID:{cid}\r\nstream:{stream}\r\n\r\n",
            target.channel - 1
        ),
    )
    .await?;
    tracing::debug!(channel = target.channel, answer = ?kv, "private-protocol monitor answer");
    if let Some(f) = fault(&kv) {
        return Err(RtspError::Connection(format!("private protocol: video refused ({f})")));
    }
    Ok((media, Media::Text { connection: cid }))
}

/// Monitor off and logout, best effort.
async fn stop<W: AsyncWrite + Unpin>(main: &mut W, target: &DvripTarget, login: &Login, media: &Media) {
    let mut out: Vec<([u8; HEADER_LEN], Vec<u8>)> = Vec::new();
    match media {
        Media::Nothing => {}
        Media::Binary => out.push(monitor_request(None, login.channel_count)),
        Media::Text { connection } => {
            for (tid, body) in [
                (
                    3,
                    format!(
                        "Method:GetParameterNames\r\nParameterName:Dahua.Device.Network.Monitor.General\r\nchannel:{}\r\n\
                         state:0\r\nConnectionID:{connection}\r\nstream:{}\r\nspecifictype:0\r\n\r\n",
                        target.channel - 1,
                        target.sub as u8
                    ),
                ),
                (
                    4,
                    format!(
                        "Method:DeleteObject\r\nParameterName:Dahua.Device.Network.ControlConnection.Passive\r\n\
                         ConnectionID:{connection}\r\n\r\n"
                    ),
                ),
            ] {
                let full = format!("TransactionID:{tid}\r\n{body}");
                out.push((header(CMD_TEXT, full.len()), full.into_bytes()));
            }
        }
    }
    let logout = serde_json::json!({ "method": "global.logout", "params": null, "id": 5, "session": login.session })
        .to_string()
        .into_bytes();
    let mut h = header(CMD_RPC, logout.len());
    h[8..12].copy_from_slice(&5u32.to_le_bytes());
    h[16..20].copy_from_slice(&(logout.len() as u32).to_le_bytes());
    h[24..28].copy_from_slice(&login.session.to_le_bytes());
    out.push((h, logout));
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        for (h, b) in &out {
            if write_packet(main, h, b).await.is_err() {
                break;
            }
        }
    })
    .await;
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Logs in, opens `target`'s live video and forwards frames to `sink`
/// until the stream ends or fails; the same contract as
/// [`super::rtsp::run`]. A refused login returns [`RtspError::Auth`] and is
/// not repeated.
pub async fn run(
    target: &DvripTarget,
    username: &str,
    password: &str,
    state: &DvripState,
    pts_base: Instant,
    sink: &mut dyn Sink,
    mut on_playing: impl FnMut() + Send,
) -> Result<(), RtspError> {
    if target.channel == 0 {
        return Err(RtspError::BadAddress("channel 0 does not exist on the recorder".into()));
    }
    let (mut main, login) = login(target, username, password, state).await?;
    tracing::info!(
        host = %target.host,
        channel = target.channel,
        version = login.version,
        layout = ?login.layout,
        "private-protocol login accepted"
    );
    let (mut media, kind) = match open_media(&mut main, target, &login).await {
        Ok(m) => m,
        Err(e) => {
            stop(&mut main, target, &login, &Media::Nothing).await;
            return Err(e);
        }
    };

    // Main connection: heartbeat out, answers drained; its end ends the stream.
    let (mut main_rx, main_tx) = main.into_split();
    let main_tx = Arc::new(tokio::sync::Mutex::new(main_tx));
    let (closed_tx, mut closed_rx) = tokio::sync::oneshot::channel::<()>();
    let _drain = AbortOnDrop(tokio::spawn(async move {
        while read_packet(&mut main_rx).await.is_ok() {}
        let _ = closed_tx.send(());
    }));
    let _heartbeat = {
        let tx = main_tx.clone();
        AbortOnDrop(tokio::spawn(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                if write_packet(&mut *tx.lock().await, &header(CMD_HEARTBEAT, 0), &[]).await.is_err() {
                    return;
                }
            }
        }))
    };

    let base_us = pts_base.elapsed().as_micros() as i64;
    let mut parser = DhavParser::default();
    let mut video = Assembler::default();
    let mut frames = Vec::new();
    let mut packets = 0u32;
    let mut announced = false;
    let result = loop {
        let packet = tokio::select! {
            r = tokio::time::timeout(FRAME_TIMEOUT, read_packet(&mut media)) => r,
            _ = &mut closed_rx => break Err(RtspError::Connection("private protocol: the recorder ended the session".into())),
        };
        let p = match packet {
            Err(_) => break Err(RtspError::Timeout("waiting for video (video loss, private protocol)".into())),
            Ok(Err(e)) => break Err(io_error("receiving video", e)),
            Ok(Ok(p)) => p,
        };
        if packets < 8 {
            packets += 1;
            tracing::debug!(
                cmd = format!("0x{:02x}", p.cmd()),
                len = p.body.len(),
                head = %hex::encode(&p.body[..p.body.len().min(16)]),
                "private-protocol media packet"
            );
        }
        if p.cmd() != CMD_LIVE_DATA || p.body.is_empty() {
            continue;
        }
        parser.feed(&p.body, &mut frames);
        let mut failed = None;
        for f in frames.drain(..) {
            match video.push(f) {
                Err(e) => {
                    failed = Some(e);
                    break;
                }
                Ok(out) => {
                    for o in out {
                        match o {
                            Out::Config(c) => sink.on_config(c),
                            Out::Frame { payload, key, media_us } => {
                                if !announced {
                                    announced = true;
                                    on_playing();
                                }
                                sink.on_frame(Frame::new(&payload, base_us + media_us, key), 0);
                            }
                        }
                    }
                }
            }
        }
        if let Some(e) = failed {
            break Err(e);
        }
    };
    stop(&mut *main_tx.lock().await, target, &login, &kind).await;
    result
}

// ---------------------------------------------------------------- DHAV

/// One DHAV video frame.
struct DhavFrame {
    key: bool,
    /// Free-running millisecond counter.
    ms: u16,
    /// Codec byte of the 0x81 extension, if present.
    codec: Option<u8>,
    payload: Vec<u8>,
}

// ---------------------------------------------------------------- playback

type RecordFile = crate::devices::drivers::dahua::RecordFile;

/// Date and time packed into 32 bits, as DVRIP and DHAV carry them:
/// seconds in bits 0-5, minutes 6-11, hours 12-16, day 17-21, month 22-25,
/// year - 2000 in 26-31.
fn packed_time(t: chrono::NaiveDateTime) -> u32 {
    use chrono::{Datelike, Timelike};
    ((t.year().rem_euclid(100) as u32) << 26)
        | (t.month() << 22)
        | (t.day() << 17)
        | (t.hour() << 12)
        | (t.minute() << 6)
        | t.second()
}

/// Binary playback request (`0xc2`, on the main connection): one recording
/// file, from `from` (which may lie inside the file) to `to`. Layout and
/// test vector from BetterNVR's `Dvrip.playback` (see
/// `docs/dvrip-fallback.md`); the recorder sends no answer.
fn playback_request(
    channel: u32,
    file: &RecordFile,
    from: chrono::NaiveDateTime,
    to: chrono::NaiveDateTime,
) -> [u8; HEADER_LEN] {
    use chrono::{Datelike, Timelike};
    let mut h = header(CMD_PLAYBACK, 0);
    h[2] = (channel >> 8) as u8;
    h[8] = channel as u8;
    h[9..11].copy_from_slice(&(from.year() as u16).to_le_bytes());
    h[11] = from.month() as u8;
    h[12] = from.day() as u8;
    h[13] = from.hour() as u8;
    h[14] = from.minute() as u8;
    h[15] = from.second() as u8;
    h[16] = file.disk as u8;
    h[17..21].copy_from_slice(&file.cluster.to_le_bytes());
    h[26] = (file.disk >> 8) as u8;
    h[27] = 1; // the start may lie inside the file
    h[28..32].copy_from_slice(&packed_time(to).to_le_bytes());
    h
}

fn playback_stop_request(channel: u32) -> [u8; HEADER_LEN] {
    let mut h = header(CMD_PLAYBACK_STOP, 0);
    h[2] = (channel >> 8) as u8;
    h[8] = channel as u8;
    h
}

/// `Y&M&D&h&m&s`, not zero-padded: how the text commands take times.
fn text_time(t: chrono::NaiveDateTime) -> String {
    t.format("%Y&%-m&%-d&%-H&%-M&%-S").to_string()
}

/// Text playback request (protocol version > 5). `channel` is 1-based here
/// (live `Monitor.General` counts from 0).
fn playback_text(
    channel: u32,
    connection: &str,
    file: &RecordFile,
    from: chrono::NaiveDateTime,
    to: chrono::NaiveDateTime,
) -> String {
    format!(
        "Method:GetParameterNames\r\nParameterName:Dahua.Device.Network.PlayBack.General\r\nchannel:{channel}\r\n\
         ConnectionID:{connection}\r\nStartTime:{}\r\nEndTime:{}\r\nDriveNo:{}\r\nClusterNo:{}\r\nHint:{}\r\n\
         Type:0\r\nIFrames:0\r\nIsTime:1\r\nOffLength:0\r\nDirection:0\r\nRecordStream:0\r\n\r\n",
        text_time(from),
        text_time(to),
        file.disk,
        file.cluster,
        if file.partition == 0 { 1 } else { file.partition },
    )
}

/// Stops one file's playback and releases its media connection, best effort.
async fn stop_file(main: &mut TcpStream, channel: u32, media: &Media, tid: &mut u32) {
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        match media {
            Media::Binary => {
                let _ = write_packet(main, &playback_stop_request(channel), &[]).await;
            }
            Media::Text { connection } => {
                for body in [
                    format!(
                        "Method:GetParameterNames\r\nParameterName:Dahua.Device.Network.PlayBack.Stop\r\n\
                         channel:{channel}\r\nConnectionID:{connection}\r\n\r\n"
                    ),
                    format!(
                        "Method:DeleteObject\r\nParameterName:Dahua.Device.Network.ControlConnection.Passive\r\n\
                         ConnectionID:{connection}\r\n\r\n"
                    ),
                ] {
                    *tid += 1;
                    let full = format!("TransactionID:{}\r\n{body}", *tid);
                    if write_packet(main, &header(CMD_TEXT, full.len()), full.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
            Media::Nothing => {}
        }
    })
    .await;
}

/// A recorder playback over the private protocol: the recording files that
/// cover the range (from the recorder's own search) and the range, in the
/// recorder's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackPlan {
    pub files: Vec<RecordFile>,
    pub from: chrono::NaiveDateTime,
    pub to: chrono::NaiveDateTime,
}

/// Where and what to play over the private protocol when RTSP refuses a
/// recorder playback: the channel, the range (recorder's clock) and the
/// device, whose own search finds the files to play.
#[derive(Clone)]
pub struct PlaybackSource {
    pub target: DvripTarget,
    pub from: chrono::NaiveDateTime,
    pub to: chrono::NaiveDateTime,
    pub device: crate::devices::repo::DeviceCredentials,
    /// Speed to deliver at (1 = real time); `None`: as fast as the recorder
    /// sends (clip export).
    pub speed: Option<f32>,
}

/// How far ahead of real time (at the playback speed) pictures may be
/// delivered; the player's own short buffer absorbs the rest.
const PACE_LEAD: Duration = Duration::from_millis(500);

/// Holds delivery to the playback speed. Over 37777 a recorder sends a
/// playback as fast as it can (.52: 110 pictures a second of 25 fps
/// footage, 4.4x); waiting here stops reading the connection, so the
/// recorder waits too.
struct Pace {
    speed: f64,
    start: Option<(Instant, i64)>,
}

impl Pace {
    fn new(speed: f32) -> Self {
        Pace { speed: f64::from(speed).clamp(0.1, 16.0), start: None }
    }

    /// How long to wait before delivering the picture at `media_us`.
    fn wait_for(&mut self, media_us: i64, now: Instant) -> Option<Duration> {
        let (t0, m0) = *self.start.get_or_insert((now, media_us));
        let due = t0 + Duration::from_micros(((media_us - m0).max(0) as f64 / self.speed) as u64);
        due.checked_duration_since(now + PACE_LEAD).filter(|d| !d.is_zero())
    }
}

impl std::fmt::Debug for PlaybackSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackSource")
            .field("target", &self.target)
            .field("from", &self.from)
            .field("to", &self.to)
            .finish()
    }
}

impl PlaybackSource {
    /// The recording files covering the range, from the recorder's search.
    pub async fn plan(&self) -> Result<PlaybackPlan, RtspError> {
        use crate::error::AppError;
        let failed = |e: AppError| match e {
            AppError::DeviceAuth => RtspError::Auth,
            e => RtspError::Connection(format!("finding the recording files: {e}")),
        };
        let http =
            crate::devices::drivers::http::DeviceHttp::new(&self.device, Duration::from_secs(20)).map_err(failed)?;
        let files = crate::devices::drivers::dahua::find_files(&http, self.target.channel as i64, self.from, self.to)
            .await
            .map_err(failed)?;
        Ok(PlaybackPlan { files, from: self.from, to: self.to })
    }
}

/// The part of each file to play, in order.
fn playback_pieces(plan: &PlaybackPlan) -> Vec<(RecordFile, chrono::NaiveDateTime, chrono::NaiveDateTime)> {
    let mut files = plan.files.clone();
    files.sort_by_key(|f| f.start);
    files
        .into_iter()
        .filter(|f| f.end > plan.from && f.start < plan.to)
        .map(|f| {
            let (a, b) = (f.start.max(plan.from), f.end.min(plan.to));
            (f, a, b)
        })
        .filter(|(_, a, b)| b > a)
        .collect()
}

/// Logs in and plays `plan` file after file, forwarding frames to `sink`;
/// the same contract as [`super::rtsp::run`] for a playback: `Ok(())` once
/// the range has been played. Timestamps carry on from `media_offset` (the
/// footage already played). The recorder starts each file at the key frame
/// at or just before the time asked (up to a few seconds earlier).
#[allow(clippy::too_many_arguments)]
pub async fn run_playback(
    target: &DvripTarget,
    plan: &PlaybackPlan,
    username: &str,
    password: &str,
    state: &DvripState,
    media_offset: Duration,
    speed: Option<f32>,
    sink: &mut dyn Sink,
    mut on_playing: impl FnMut() + Send,
) -> Result<(), RtspError> {
    if target.channel == 0 {
        return Err(RtspError::BadAddress("channel 0 does not exist on the recorder".into()));
    }
    let mut pace = speed.map(Pace::new);
    let pieces = playback_pieces(plan);
    if pieces.is_empty() {
        return Err(RtspError::Connection("private protocol: no recording file covers this time".into()));
    }
    let (mut main, login) = login(target, username, password, state).await?;
    tracing::info!(
        host = %target.host,
        channel = target.channel,
        version = login.version,
        files = pieces.len(),
        "private-protocol playback login accepted"
    );
    let base_us = media_offset.as_micros() as i64;
    let mut parser = DhavParser::default();
    let mut video = Assembler::default();
    let mut frames = Vec::new();
    let mut announced = false;
    let mut tid = 10u32;
    let mut last_heartbeat = Instant::now();
    let mut result = Ok(());
    for (file, from, to) in pieces {
        video.next_file();
        let (mut media, kind) = match open_connection(&mut main, target, &login, true).await {
            Ok(m) => m,
            Err(e) => {
                result = Err(e);
                break;
            }
        };
        let asked = match &kind {
            Media::Text { connection } => {
                tid += 1;
                match text_request(&mut main, tid, &playback_text(target.channel, connection, &file, from, to)).await {
                    Ok(kv) => match fault(&kv) {
                        None => Ok(()),
                        Some(f) => Err(RtspError::Connection(format!("private protocol: playback refused ({f})"))),
                    },
                    Err(e) => Err(e),
                }
            }
            _ => {
                let request = playback_request(target.channel, &file, from, to);
                timed("asking for the recording", REPLY_TIMEOUT, write_packet(&mut main, &request, &[])).await
            }
        };
        if let Err(e) = asked {
            stop_file(&mut main, target.channel, &kind, &mut tid).await;
            result = Err(e);
            break;
        }
        // While a file plays the main connection is only written to
        // (heartbeats); whatever it receives waits there unread.
        let played: Result<(), RtspError> = loop {
            let p = match tokio::time::timeout(FRAME_TIMEOUT, read_packet(&mut media)).await {
                Err(_) => break Err(RtspError::Timeout("waiting for video (video loss, private protocol)".into())),
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break Ok(()),
                Ok(Err(e)) => break Err(io_error("receiving video", e)),
                Ok(Ok(p)) => p,
            };
            if last_heartbeat.elapsed() >= HEARTBEAT {
                last_heartbeat = Instant::now();
                if let Err(e) = write_packet(&mut main, &header(CMD_HEARTBEAT, 0), &[]).await {
                    break Err(io_error("keeping the session", e));
                }
            }
            if p.cmd() != CMD_PLAYBACK_DATA && p.cmd() != CMD_LIVE_DATA {
                continue;
            }
            // An empty media packet: this file's part has been played.
            if p.body.is_empty() {
                break Ok(());
            }
            parser.feed(&p.body, &mut frames);
            let mut failed = None;
            'frames: for f in frames.drain(..) {
                match video.push(f) {
                    Err(e) => {
                        failed = Some(e);
                        break 'frames;
                    }
                    Ok(out) => {
                        for o in out {
                            match o {
                                Out::Config(c) => sink.on_config(c),
                                Out::Frame { payload, key, media_us } => {
                                    if let Some(wait) = pace.as_mut().and_then(|p| p.wait_for(media_us, Instant::now()))
                                    {
                                        tokio::time::sleep(wait).await;
                                    }
                                    if !announced {
                                        announced = true;
                                        on_playing();
                                    }
                                    sink.on_frame(Frame::new(&payload, base_us + media_us, key), 0);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(e) = failed {
                break Err(e);
            }
        };
        stop_file(&mut main, target.channel, &kind, &mut tid).await;
        drop(media);
        if let Err(e) = played {
            result = Err(e);
            break;
        }
    }
    stop(&mut main, target, &login, &Media::Nothing).await;
    result
}

const DHAV_I: u8 = 0xfd;
const DHAV_P: u8 = 0xfc;
const DHAV_B: u8 = 0xfb;

/// Incremental DHAV demuxer: `DHAV` header (24 bytes + extensions),
/// payload, `dhav` + total length trailer. Damaged frames are skipped.
#[derive(Default)]
struct DhavParser {
    buf: Vec<u8>,
    corrupt: u64,
}

impl DhavParser {
    fn feed(&mut self, data: &[u8], out: &mut Vec<DhavFrame>) {
        self.buf.extend_from_slice(data);
        let mut start = 0;
        while self.buf.len() - start >= 24 {
            if &self.buf[start..start + 4] != b"DHAV" {
                match self.buf[start + 1..].windows(4).position(|w| w == b"DHAV") {
                    Some(p) => start += 1 + p,
                    None => {
                        start = self.buf.len() - 3;
                        break;
                    }
                }
                continue;
            }
            let total = le32(&self.buf, start + 12) as usize;
            if !(32..=MAX_BODY).contains(&total) {
                self.corrupt += 1;
                start += 4;
                continue;
            }
            if self.buf.len() - start < total {
                break;
            }
            let t = start + total - 8;
            if &self.buf[t..t + 4] != b"dhav" || le32(&self.buf, t + 4) as usize != total {
                self.corrupt += 1;
                start += 4;
                continue;
            }
            if let Some(f) = decode_dhav(&self.buf[start..start + total]) {
                out.push(f);
            }
            start += total;
        }
        self.buf.drain(..start);
    }
}

fn decode_dhav(f: &[u8]) -> Option<DhavFrame> {
    let kind = f[4];
    if !matches!(kind, DHAV_I | DHAV_P | DHAV_B) {
        return None; // audio and auxiliary data
    }
    let ext_end = 24 + f[22] as usize;
    let pay_end = f.len() - 8;
    if ext_end > pay_end {
        return None;
    }
    let mut codec = None;
    let mut e = 24;
    while e < ext_end {
        let step = match f[e] {
            0x81 => {
                if e + 2 < ext_end {
                    codec = Some(f[e + 2]);
                }
                4
            }
            0x82 | 0x88 | 0x8c | 0x91 | 0x92 | 0x93 | 0x95 | 0x9a | 0x9b | 0xb3 => 8,
            0x80 | 0x83 | 0x84 | 0x85 | 0x8b | 0x94 | 0x96 | 0xa0 | 0xb2 | 0xb4 => 4,
            _ => break,
        };
        e += step;
    }
    Some(DhavFrame { key: kind == DHAV_I, ms: le16(f, 20), codec, payload: f[ext_end..pay_end].to_vec() })
}

/// NAL units of an Annex B byte stream, without start codes or trailing
/// zero bytes.
fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map(|&next| next - 3).unwrap_or(data.len());
        let mut nal = &data[s..end];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        if !nal.is_empty() {
            out.push(nal);
        }
    }
    out
}

/// VPS (H.265 only), SPS, PPS.
type ParamSets = (Option<Vec<u8>>, Vec<u8>, Vec<u8>);

enum Out {
    Config(Arc<VideoConfig>),
    Frame { payload: Vec<u8>, key: bool, media_us: i64 },
}

/// Turns DHAV video frames into what the RTSP source emits: a decoder
/// configuration when the parameter sets change, then length-prefixed
/// frames, starting at a key frame.
#[derive(Default)]
struct Assembler {
    codec: Option<Codec>,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    /// Parameter sets of the configuration last sent.
    configured: Option<ParamSets>,
    last_ms: Option<u16>,
    media_ms: i64,
}

impl Assembler {
    /// The next recording file follows on: its millisecond counter starts
    /// afresh, so the timeline carries on one frame (40 ms) later.
    fn next_file(&mut self) {
        if self.last_ms.take().is_some() {
            self.media_ms += 40;
        }
    }

    fn push(&mut self, f: DhavFrame) -> Result<Vec<Out>, RtspError> {
        if let Some(c) = f.codec {
            self.codec = Some(match c {
                0x02 | 0x04 | 0x08 => Codec::H264,
                0x0c => Codec::H265,
                other => {
                    return Err(RtspError::Unsupported(format!(
                        "video codec 0x{other:02x} over the private protocol (H.264 and H.265 are supported)"
                    )))
                }
            });
        }
        let nals = annexb_nals(&f.payload);
        if self.codec.is_none() {
            self.codec = sniff_codec(&nals);
        }
        let Some(codec) = self.codec else { return Ok(Vec::new()) };

        // Timeline from the 16-bit millisecond counter.
        if let Some(last) = self.last_ms {
            let delta = f.ms.wrapping_sub(last) as i64;
            if delta <= 5_000 {
                self.media_ms += delta;
            }
        }
        self.last_ms = Some(f.ms);

        for nal in &nals {
            match (codec, nal_type(codec, nal)) {
                (Codec::H264, 7) | (Codec::H265, 33) => self.sps = Some(nal.to_vec()),
                (Codec::H264, 8) | (Codec::H265, 34) => self.pps = Some(nal.to_vec()),
                (Codec::H265, 32) => self.vps = Some(nal.to_vec()),
                _ => {}
            }
        }
        let mut out = Vec::new();
        if f.key {
            if let (Some(sps), Some(pps)) = (&self.sps, &self.pps) {
                let vps = if codec == Codec::H265 { self.vps.clone() } else { None };
                let current = (vps, sps.clone(), pps.clone());
                if self.configured.as_ref() != Some(&current) && (codec == Codec::H264 || current.0.is_some()) {
                    let framing = retina::codec::h26x::Framing::FourByteLength;
                    let params = match codec {
                        Codec::H264 => retina::codec::h264::parameters_from_sps_and_pps(sps, pps, framing),
                        _ => retina::codec::h265::parameters_from_vps_sps_pps(
                            current.0.as_deref().unwrap_or_default(),
                            sps,
                            pps,
                            framing,
                        ),
                    }
                    .map_err(|e| RtspError::Unsupported(format!("unreadable video parameters: {e}")))?;
                    let name = if codec == Codec::H264 { "h264" } else { "h265" };
                    out.push(Out::Config(Arc::new(super::rtsp::video_config(&params, name)?)));
                    self.configured = Some(current);
                }
            }
        }
        if self.configured.is_none() {
            return Ok(out); // nothing decodable before the first key frame
        }
        let mut payload = Vec::with_capacity(f.payload.len() + 4 * nals.len());
        for nal in &nals {
            payload.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            payload.extend_from_slice(nal);
        }
        if !payload.is_empty() {
            out.push(Out::Frame { payload, key: f.key, media_us: self.media_ms * 1000 });
        }
        Ok(out)
    }
}

fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match codec {
        Codec::H265 => (nal[0] >> 1) & 0x3f,
        _ => nal[0] & 0x1f,
    }
}

fn sniff_codec(nals: &[&[u8]]) -> Option<Codec> {
    for nal in nals {
        if (32..=34).contains(&((nal[0] >> 1) & 0x3f)) && nal[0] & 0x81 == 0 {
            return Some(Codec::H265);
        }
        if matches!(nal[0] & 0x1f, 5 | 7 | 8) {
            return Some(Codec::H264);
        }
    }
    None
}

#[cfg(test)]
mod tests;
