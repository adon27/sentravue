//! RTSP connection for one stream: DESCRIBE / SETUP / PLAY and RTP
//! depacketisation into complete access units.
//!
//! This is the only module that knows about the RTSP library.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt;
use retina::client::{
    Credentials, InitialTimestampPolicy, PlayOptions, Session, SessionGroup, SessionOptions, SetupOptions, Transport,
};
use retina::codec::{CodecItem, FrameFormat, ParametersRef, VideoParameters};

use super::types::{Codec, Frame, RtspTransport, StreamSource, VideoConfig};

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtspError {
    /// The device rejected the credentials (RTSP 401 after authentication).
    Auth,
    /// The stream exists but cannot be handled (no video, unknown codec).
    Unsupported(String),
    /// The address is malformed.
    BadAddress(String),
    /// No data arrived within the allowed time.
    Timeout(String),
    /// Any other connection or protocol failure.
    Connection(String),
}

impl std::fmt::Display for RtspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RtspError::Auth => write!(f, "the device rejected the credentials"),
            RtspError::Unsupported(m) => write!(f, "unsupported stream: {m}"),
            RtspError::BadAddress(m) => write!(f, "invalid stream address: {m}"),
            RtspError::Timeout(m) => write!(f, "timed out {m}"),
            RtspError::Connection(m) => write!(f, "{m}"),
        }
    }
}

/// Receives what the connection produces. Implemented by the stream
/// session; a test implementation collects frames.
pub trait Sink: Send {
    fn on_config(&mut self, config: Arc<VideoConfig>);
    fn on_frame(&mut self, frame: Frame, lost_packets: u16);
}

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A live stream that delivers nothing for this long is considered lost.
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(10);

/// What an RTSP failure means, from the response status when there is one.
/// The error text is only consulted for words, never digits: it contains
/// the connection's addresses, ports and a timestamp, where "401" or "404"
/// turn up by chance (a 404 was reported as rejected credentials when the
/// local port or the time's fraction of a second contained "401").
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Auth,
    NotFound,
    Other,
}

fn classify(status: Option<u16>, text: &str) -> Failure {
    match status {
        Some(401) => Failure::Auth,
        Some(404) => Failure::NotFound,
        Some(_) => Failure::Other,
        None => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("unauthorized") {
                Failure::Auth
            } else if lower.contains("not found") {
                Failure::NotFound
            } else {
                Failure::Other
            }
        }
    }
}

fn map_error(e: retina::Error) -> RtspError {
    // The library's messages include connection context but never the
    // password (its Credentials type redacts it).
    let text = e.to_string();
    match classify(e.status_code(), &text) {
        Failure::Auth => RtspError::Auth,
        Failure::NotFound => RtspError::Connection("no video from this camera: on a recorder, the camera is disconnected from it or this stream is turned off (404)".into()),
        Failure::Other => {
            // Keep the first line only; details go to the debug log.
            tracing::debug!(error = %text, "rtsp error detail");
            RtspError::Connection(text.lines().next().unwrap_or("connection failed").to_string())
        }
    }
}

pub(super) fn video_config(params: &VideoParameters, encoding: &str) -> Result<VideoConfig, RtspError> {
    let codec = match encoding {
        "h264" => Codec::H264,
        "h265" => Codec::H265,
        "jpeg" => Codec::Jpeg,
        other => return Err(RtspError::Unsupported(format!("video codec '{other}'"))),
    };
    let (width, height) = params.pixel_dimensions();
    let sample_entry = match codec {
        Codec::Jpeg => Bytes::new(),
        _ => params.mp4_sample_entry().build().map(Bytes::from).unwrap_or_default(),
    };
    Ok(VideoConfig {
        codec,
        codec_string: params.rfc6381_codec().to_string(),
        width,
        height,
        extra_data: Bytes::copy_from_slice(params.extra_data()),
        sample_entry,
    })
}

async fn with_timeout<T>(
    what: &str,
    fut: impl std::future::Future<Output = Result<T, retina::Error>>,
) -> Result<T, RtspError> {
    match tokio::time::timeout(CONNECT_TIMEOUT, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(map_error(e)),
        Err(_) => Err(RtspError::Timeout(format!("while {what}"))),
    }
}

/// Connects and forwards frames to `sink` until the stream ends or fails.
/// `pts_base` anchors timestamps so that they keep increasing across
/// reconnections. For a recorder playback, `media_offset` (the footage
/// already played) is used instead, so a resumed playback's timestamps carry
/// on in media time. `on_playing` is called once the first frame arrives.
pub async fn run(
    source: &StreamSource,
    group: Arc<SessionGroup>,
    pts_base: Instant,
    media_offset: Option<Duration>,
    sink: &mut dyn Sink,
    mut on_playing: impl FnMut() + Send,
) -> Result<(), RtspError> {
    let url = url::Url::parse(&source.url).map_err(|_| RtspError::BadAddress("not a valid URL".into()))?;
    if !matches!(url.scheme(), "rtsp" | "rtsps") {
        return Err(RtspError::BadAddress("only rtsp:// addresses are supported".into()));
    }
    if url.scheme() == "rtsps" {
        return Err(RtspError::Unsupported("RTSP over TLS (rtsps) is not supported yet".into()));
    }
    let creds = if source.username.is_empty() {
        None
    } else {
        Some(Credentials { username: source.username.clone(), password: source.password.clone() })
    };
    let options = SessionOptions::default()
        .creds(creds)
        .user_agent(concat!("Sentravue/", env!("CARGO_PKG_VERSION")).to_string())
        .session_group(group)
        .allow_basic_auth(source.basic_auth);

    let mut session = with_timeout("connecting", Session::describe(url, options)).await?;

    let (index, encoding) = session
        .streams()
        .iter()
        .enumerate()
        .find_map(|(i, s)| {
            let enc = s.encoding_name().to_ascii_lowercase();
            (s.media() == "video" && matches!(enc.as_str(), "h264" | "h265" | "jpeg")).then_some((i, enc))
        })
        .ok_or_else(|| {
            let offered: Vec<String> =
                session.streams().iter().map(|s| format!("{}/{}", s.media(), s.encoding_name())).collect();
            RtspError::Unsupported(format!(
                "no H.264, H.265 or MJPEG video (device offers: {})",
                if offered.is_empty() { "nothing".to_string() } else { offered.join(", ") }
            ))
        })?;

    let transport = match source.transport {
        RtspTransport::Tcp => Transport::Tcp(Default::default()),
        RtspTransport::Udp => Transport::Udp(Default::default()),
    };
    let setup = SetupOptions::default().transport(transport).frame_format(FrameFormat::MP4);
    with_timeout("setting up the stream", session.setup(index, setup)).await?;

    let mut play = PlayOptions::default()
        .initial_timestamp(InitialTimestampPolicy::Permissive)
        .enforce_timestamps_with_max_jump_secs(NonZeroU32::new(10).expect("non-zero"));
    if let Some(scale) = source.scale {
        play = play.scale(scale);
    }
    if source.no_rate_control {
        play = play.no_rate_control();
    }
    let playing = with_timeout("starting playback", session.play(play)).await?;
    let mut demuxed = playing.demuxed().map_err(map_error)?;

    let base_us = media_offset.unwrap_or_else(|| pts_base.elapsed()).as_micros() as i64;
    let mut have_config = false;
    let mut announced = false;

    loop {
        let item = match tokio::time::timeout(FRAME_TIMEOUT, demuxed.next()).await {
            Err(_) => return Err(RtspError::Timeout("waiting for video (video loss)".into())),
            Ok(None) => return Ok(()),
            Ok(Some(Err(e))) => return Err(map_error(e)),
            Ok(Some(Ok(item))) => item,
        };
        let CodecItem::VideoFrame(frame) = item else { continue };
        if frame.stream_id() != index {
            continue;
        }
        if !have_config || frame.has_new_parameters() {
            match demuxed.streams()[index].parameters() {
                Some(ParametersRef::Video(params)) => {
                    sink.on_config(Arc::new(video_config(params, &encoding)?));
                    have_config = true;
                }
                // Parameters arrive in-band on some devices; frames cannot
                // be decoded before them.
                _ => continue,
            }
        }
        if !announced {
            announced = true;
            on_playing();
        }
        let ts = frame.timestamp();
        let clock = ts.clock_rate().get() as i64;
        let pts_us = base_us + ts.elapsed().saturating_mul(1_000_000) / clock;
        let key = frame.is_random_access_point();
        let lost = frame.loss();
        sink.on_frame(Frame::new(frame.data(), pts_us, key), lost);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Discard;
    impl Sink for Discard {
        fn on_config(&mut self, _: Arc<VideoConfig>) {}
        fn on_frame(&mut self, _: Frame, _: u16) {}
    }

    /// Seen on 17 Nov: 404s on NVR .52 reported as rejected credentials
    /// because "401" appeared in the connection context of the error text.
    #[test]
    fn digits_in_addresses_and_times_do_not_decide_the_failure() {
        let ctx = "404 response to DESCRIBE CSeq=2: Not Found\n\nconn: 192.0.2.9:54012(me)->192.0.2.52:554@2026-11-17T09:11:53.401";
        assert_eq!(classify(Some(404), ctx), Failure::NotFound);
        assert_eq!(classify(Some(401), "401 response: Unauthorized"), Failure::Auth);
        assert_eq!(classify(Some(500), "500 response, conn 10.0.0.1:40123(me)"), Failure::Other);
        assert_eq!(
            classify(None, "Unable to connect: 10.0.0.1:54013(me)->10.0.0.2:554 at 12:04:04.401"),
            Failure::Other
        );
        assert_eq!(classify(None, "server said Unauthorized"), Failure::Auth);
        assert_eq!(classify(None, "stream Not Found"), Failure::NotFound);
    }

    // Audit lead stream:rtsp-basic-auth-accepted-plaintext-password: a host
    // answering at a camera's address that asks for Basic must not receive
    // the password (vendored retina builds http-auth Digest-only).
    #[tokio::test]
    async fn basic_challenge_gets_no_password() {
        let seen = basic_only_server_sees(false).await;
        assert!(seen.contains("DESCRIBE"), "{seen}");
        assert!(!seen.to_ascii_lowercase().contains("authorization:"), "no credentials sent:\n{seen}");
    }

    /// .63 on site offers only Basic, on HTTP and RTSP alike. A device seen
    /// offering nothing else (StreamSource::basic_auth) gets the Basic
    /// sign-in, so its recordings can be played.
    #[tokio::test]
    async fn basic_only_device_gets_basic_when_allowed() {
        let seen = basic_only_server_sees(true).await;
        assert!(seen.to_ascii_lowercase().contains("authorization: basic "), "Basic sign-in sent:\n{seen}");
    }

    /// Requests a server that answers every request with a Basic challenge
    /// receives, with Basic allowed or not.
    async fn basic_only_server_sees(basic_auth: bool) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut seen = String::new();
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                for _ in 0..3 {
                    let n = match tokio::time::timeout(Duration::from_secs(3), sock.read(&mut buf)).await {
                        Ok(Ok(n)) if n > 0 => n,
                        _ => break,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let cseq = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("cseq:"))
                        .map(|l| l[5..].trim().to_string())
                        .unwrap_or_else(|| "1".into());
                    seen.push_str(&req);
                    let reply = format!(
                        "RTSP/1.0 401 Unauthorized\r\nCSeq: {cseq}\r\nWWW-Authenticate: Basic realm=\"cam\"\r\nContent-Length: 0\r\n\r\n"
                    );
                    if sock.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
            seen
        });
        let source = StreamSource {
            url: format!("rtsp://127.0.0.1:{port}/live"),
            username: "admin".into(),
            password: "dummy-pw".into(),
            transport: RtspTransport::Tcp,
            scale: None,
            no_rate_control: false,
            dvrip: None,
            dvrip_playback: None,
            basic_auth,
        };
        let r = run(&source, Arc::new(SessionGroup::default()), Instant::now(), None, &mut Discard, || {}).await;
        assert!(r.is_err(), "the test server never lets anyone in");
        server.await.unwrap()
    }
}
