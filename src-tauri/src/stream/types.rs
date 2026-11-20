//! Stream engine data types and the media-plane wire format.

use std::sync::Arc;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamProfile {
    Main,
    Sub,
}

impl StreamProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamProfile::Main => "main",
            StreamProfile::Sub => "sub",
        }
    }
}

/// Identifies one camera stream. Exactly one connection exists per key no
/// matter how many viewers or recorders consume it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamKey {
    pub channel_id: i64,
    pub profile: StreamProfile,
    /// 0 for live video. Otherwise the id of a recorder playback in the
    /// [`PlaybackRegistry`]: each playback is its own connection, never
    /// shared, because it has its own position in time.
    #[serde(default)]
    pub playback: u32,
}

impl StreamKey {
    pub fn is_playback(&self) -> bool {
        self.playback != 0
    }
}

/// A requested playback from a recorder's own storage, in the recorder's
/// clock (already corrected for its skew against this computer).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackEntry {
    pub channel_id: i64,
    pub device_start: chrono::NaiveDateTime,
    pub device_end: chrono::NaiveDateTime,
    /// Media time already delivered; a reconnection resumes from
    /// `device_start + played`.
    pub played: std::time::Duration,
    /// Playback speed (1.0 normal), sent as RTSP `Scale`.
    pub scale: f32,
    /// A download (export): Dahua recorders are asked to send every frame
    /// as fast as the connection allows (`Rate-Control: no`).
    pub download: bool,
}

/// Open recorder playbacks, by id.
#[derive(Default)]
pub struct PlaybackRegistry {
    entries: std::sync::Mutex<std::collections::HashMap<u32, PlaybackEntry>>,
    /// When each entry was added, so the reaper can drop entries whose
    /// ticket was never used (expired, refused, viewer limit reached).
    born: std::sync::Mutex<std::collections::HashMap<u32, std::time::Instant>>,
    next: std::sync::atomic::AtomicU32,
}

impl PlaybackRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u32, PlaybackEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn born(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u32, std::time::Instant>> {
        self.born.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn insert(&self, entry: PlaybackEntry) -> u32 {
        // Ids start at 1 (0 means live) and wrap far beyond any session count.
        let id = loop {
            let n = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1);
            if n != 0 && !self.lock().contains_key(&n) {
                break n;
            }
        };
        self.lock().insert(id, entry);
        self.born().insert(id, std::time::Instant::now());
        id
    }

    /// Removes entries older than `grace` that `in_use` does not claim.
    pub fn retain_in_use(&self, grace: std::time::Duration, in_use: impl Fn(u32) -> bool) {
        let stale: Vec<u32> =
            self.born().iter().filter(|(id, at)| at.elapsed() >= grace && !in_use(**id)).map(|(id, _)| *id).collect();
        for id in stale {
            self.remove(id);
        }
    }

    pub fn get(&self, id: u32) -> Option<PlaybackEntry> {
        self.lock().get(&id).cloned()
    }

    /// Records media time delivered before a connection ended.
    pub fn advance(&self, id: u32, by: std::time::Duration) {
        if let Some(e) = self.lock().get_mut(&id) {
            e.played += by;
        }
    }

    /// Range left to play, or `None` when the playback is closed.
    pub fn remaining(&self, id: u32) -> Option<std::time::Duration> {
        let e = self.get(id)?;
        let total = (e.device_end - e.device_start).to_std().unwrap_or_default();
        Some(total.saturating_sub(e.played))
    }

    pub fn remove(&self, id: u32) {
        self.lock().remove(&id);
        self.born().remove(&id);
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtspTransport {
    Tcp,
    Udp,
}

/// Where and how to connect. `Debug` never prints the password.
#[derive(Clone)]
pub struct StreamSource {
    pub url: String,
    pub username: String,
    pub password: String,
    pub transport: RtspTransport,
    /// Recorder playback speed sent as RTSP `Scale`; `None` for live video
    /// and normal-speed playback.
    pub scale: Option<f32>,
    /// Ask for no real-time pacing (`Rate-Control: no`, Dahua downloads).
    pub no_rate_control: bool,
    /// Live video of a Dahua-driver device: where the same channel can be
    /// reached over the private protocol (TCP 37777) when RTSP refuses it.
    pub dvrip: Option<super::dvrip::DvripTarget>,
    /// Recorder playback of a Dahua-driver device: the same range over the
    /// private protocol, used when RTSP refuses it (some recorders serve
    /// only part of their channels over RTSP; .52 on site).
    pub dvrip_playback: Option<super::dvrip::PlaybackSource>,
    /// Answer an RTSP `Basic` challenge. Only for a device seen offering
    /// nothing but Basic login (very old Dahua firmware, .63 on site);
    /// every other device gets Digest only.
    pub basic_auth: bool,
}

impl std::fmt::Debug for StreamSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamSource")
            .field("url", &crate::util::redact_url(&self.url))
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("transport", &self.transport)
            .field("scale", &self.scale)
            .field("no_rate_control", &self.no_rate_control)
            .field("dvrip", &self.dvrip)
            .field("dvrip_playback", &self.dvrip_playback)
            .field("basic_auth", &self.basic_auth)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    H265,
    Jpeg,
}

impl Codec {
    pub fn wire_id(self) -> u8 {
        match self {
            Codec::H264 => 1,
            Codec::H265 => 2,
            Codec::Jpeg => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::H265 => "H.265",
            Codec::Jpeg => "MJPEG",
        }
    }
}

/// Decoder configuration for a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoConfig {
    pub codec: Codec,
    /// RFC 6381 codec string, e.g. `avc1.4D401F` or `hvc1.1.6.L120.B0`.
    pub codec_string: String,
    pub width: u32,
    pub height: u32,
    /// AVCDecoderConfigurationRecord / HEVCDecoderConfigurationRecord.
    /// Empty for MJPEG.
    pub extra_data: Bytes,
    /// ISO BMFF sample entry (`avc1`/`hvc1` box) used by the recorder.
    /// Empty when the codec cannot be written to MP4.
    pub sample_entry: Bytes,
}

/// One complete encoded picture. For H.264/H.265 the payload is a sequence
/// of NAL units, each prefixed with a 4-byte big-endian length.
///
/// The frame is stored already serialised in wire format (header followed by
/// payload), so that every viewer connection shares one buffer and no
/// per-viewer copy is made.
#[derive(Debug, Clone)]
pub struct Frame {
    wire: Bytes,
    /// Presentation time in microseconds, monotonic across reconnects.
    pub pts_us: i64,
    pub key: bool,
}

pub const FRAME_HEADER_LEN: usize = 16;

impl Frame {
    /// Builds a frame from an encoded payload (one copy).
    ///
    /// Wire layout:
    ///
    /// ```text
    /// u8  type = 2
    /// u8  flags (bit 0 = key frame)
    /// u16 reserved
    /// u32 reserved
    /// i64 presentation time, microseconds (LE)
    /// ... payload
    /// ```
    pub fn new(payload: &[u8], pts_us: i64, key: bool) -> Frame {
        let mut wire = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
        wire.push(MSG_FRAME);
        wire.push(if key { FRAME_FLAG_KEY } else { 0 });
        wire.extend_from_slice(&[0u8; 6]);
        wire.extend_from_slice(&pts_us.to_le_bytes());
        wire.extend_from_slice(payload);
        Frame { wire: Bytes::from(wire), pts_us, key }
    }

    /// The complete wire message (cheap reference-counted clone).
    pub fn wire(&self) -> Bytes {
        self.wire.clone()
    }

    /// The encoded payload without the header.
    pub fn data(&self) -> &[u8] {
        &self.wire[FRAME_HEADER_LEN..]
    }

    pub fn len(&self) -> usize {
        self.wire.len() - FRAME_HEADER_LEN
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "message", rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Connecting,
    Live,
    /// The connection was lost; a retry is scheduled.
    Reconnecting(String),
    /// The device rejected the credentials. Retries are slow on purpose so
    /// that the device does not lock the account.
    AuthFailed,
    /// The stream cannot be shown (unsupported codec, bad address...).
    Error(String),
    Stopped,
}

impl SessionState {
    pub fn name(&self) -> &'static str {
        match self {
            SessionState::Idle => "idle",
            SessionState::Connecting => "connecting",
            SessionState::Live => "live",
            SessionState::Reconnecting(_) => "reconnecting",
            SessionState::AuthFailed => "auth_failed",
            SessionState::Error(_) => "error",
            SessionState::Stopped => "stopped",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            SessionState::Reconnecting(m) | SessionState::Error(m) => m,
            SessionState::AuthFailed => "the device rejected the credentials",
            _ => "",
        }
    }
}

/// What a subscriber receives.
#[derive(Debug, Clone)]
pub enum Packet {
    Config(Arc<VideoConfig>),
    Frame(Arc<Frame>),
    State(SessionState),
}

pub const MSG_CONFIG: u8 = 1;
pub const MSG_FRAME: u8 = 2;
pub const FRAME_FLAG_KEY: u8 = 1;

/// Encodes a decoder configuration message.
///
/// ```text
/// u8  type = 1
/// u8  codec (1 = H.264, 2 = H.265, 3 = MJPEG)
/// u16 codec string length (LE)
/// u32 width (LE)
/// u32 height (LE)
/// u32 extra data length (LE)
/// ... codec string (UTF-8)
/// ... extra data
/// ```
pub fn encode_config(cfg: &VideoConfig) -> Vec<u8> {
    let codec = cfg.codec_string.as_bytes();
    let mut out = Vec::with_capacity(16 + codec.len() + cfg.extra_data.len());
    out.push(MSG_CONFIG);
    out.push(cfg.codec.wire_id());
    out.extend_from_slice(&(codec.len() as u16).to_le_bytes());
    out.extend_from_slice(&cfg.width.to_le_bytes());
    out.extend_from_slice(&cfg.height.to_le_bytes());
    out.extend_from_slice(&(cfg.extra_data.len() as u32).to_le_bytes());
    out.extend_from_slice(codec);
    out.extend_from_slice(&cfg.extra_data);
    out
}

/// Status messages are sent as JSON text frames.
pub fn encode_state(state: &SessionState) -> String {
    serde_json::json!({ "type": "state", "state": state.name(), "message": state.message() }).to_string()
}

/// Point-in-time statistics for one stream session.
#[derive(Debug, Clone, Serialize)]
pub struct StreamStats {
    pub channel_id: i64,
    pub profile: StreamProfile,
    pub state: String,
    pub message: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub bitrate_kbps: u32,
    pub frames: u64,
    pub bytes: u64,
    pub lost_packets: u64,
    pub dropped_for_viewers: u64,
    pub reconnects: u64,
    pub subscribers: usize,
    pub uptime_secs: u64,
    pub last_frame_age_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_layout() {
        let cfg = VideoConfig {
            codec: Codec::H264,
            codec_string: "avc1.4D401F".into(),
            width: 1920,
            height: 1080,
            extra_data: Bytes::from_static(&[1, 2, 3]),
            sample_entry: Bytes::new(),
        };
        let m = encode_config(&cfg);
        assert_eq!(m[0], MSG_CONFIG);
        assert_eq!(m[1], 1);
        assert_eq!(u16::from_le_bytes([m[2], m[3]]), 11);
        assert_eq!(u32::from_le_bytes(m[4..8].try_into().unwrap()), 1920);
        assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), 1080);
        assert_eq!(u32::from_le_bytes(m[12..16].try_into().unwrap()), 3);
        assert_eq!(&m[16..27], b"avc1.4D401F");
        assert_eq!(&m[27..], &[1, 2, 3]);
    }

    #[test]
    fn frame_layout() {
        let f = Frame::new(&[9, 8, 7], 1_234_567, true);
        let m = f.wire();
        assert_eq!(m.len(), 19);
        assert_eq!(f.data(), &[9, 8, 7]);
        assert_eq!(f.len(), 3);
        assert_eq!((m[0], m[1]), (MSG_FRAME, FRAME_FLAG_KEY));
        assert_eq!(i64::from_le_bytes(m[8..16].try_into().unwrap()), 1_234_567);
        assert_eq!(&m[16..], &[9, 8, 7]);
    }

    #[test]
    fn source_debug_hides_secrets() {
        let s = StreamSource {
            url: "rtsp://u:topsecret@192.0.2.1/x".into(),
            username: "u".into(),
            password: "topsecret".into(),
            transport: RtspTransport::Tcp,
            scale: None,
            no_rate_control: false,
            dvrip: None,
            dvrip_playback: None,
            basic_auth: false,
        };
        assert!(!format!("{s:?}").contains("topsecret"));
    }

    #[test]
    fn state_json() {
        let j = encode_state(&SessionState::Reconnecting("timeout".into()));
        assert!(j.contains(r#""state":"reconnecting""#) && j.contains("timeout"));
    }
}
