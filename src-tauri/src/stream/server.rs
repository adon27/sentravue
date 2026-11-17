//! Media plane: a WebSocket server on the loopback interface.
//!
//! Security properties:
//! - Bound to 127.0.0.1 only; never reachable from the network.
//! - Every connection must present a single-use, short-lived ticket that
//!   was issued over the control plane after a permission check. Other
//!   local processes cannot open a stream without one.
//! - The server only sends; client messages are ignored apart from close.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;

use super::manager::StreamManager;
use super::types::{encode_config, encode_state, Packet};
use crate::error::{AppError, AppResult};

const MAX_CONNECTIONS: usize = 2048;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a viewer's session is re-checked.
const SESSION_RECHECK: Duration = Duration::from_secs(2);

/// State message sent before closing a stream whose session ended.
fn session_ended() -> String {
    serde_json::json!({
        "type": "state",
        "state": "stopped",
        "message": "session ended or locked",
        "code": "session_ended"
    })
    .to_string()
}
/// A viewer that cannot accept a message for this long is disconnected.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Extracts the `ticket` query parameter from a request target such as
/// `/stream?ticket=abc`.
pub fn ticket_from_target(target: &str) -> Option<String> {
    let (path, query) = target.split_once('?')?;
    if path != "/stream" {
        return None;
    }
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == "ticket")
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty() && v.len() <= 128 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Starts the media server and returns the port it listens on.
pub async fn start(manager: Arc<StreamManager>) -> AppResult<u16> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .map_err(|e| AppError::internal(format!("cannot start media server: {e}")))?;
    let port = listener.local_addr().map_err(|e| AppError::internal(format!("media server address: {e}")))?.port();
    let limiter = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::spawn(async move {
        loop {
            let (socket, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error = %e, "media server accept failed");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if !peer.ip().is_loopback() {
                continue;
            }
            let Ok(permit) = limiter.clone().try_acquire_owned() else {
                tracing::warn!("media server connection limit reached");
                continue;
            };
            let manager = manager.clone();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(e) = serve(socket, manager).await {
                    tracing::debug!(error = %e, "media connection ended");
                }
            });
        }
    });
    Ok(port)
}

// The handshake callback's signature (including its large error type) is
// fixed by the WebSocket library.
#[allow(clippy::result_large_err)]
async fn serve(socket: TcpStream, manager: Arc<StreamManager>) -> Result<(), String> {
    socket.set_nodelay(true).ok();
    let mut granted = None;
    let callback = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let target = req.uri().path_and_query().map(|pq| pq.as_str()).unwrap_or("");
        match ticket_from_target(target).and_then(|t| manager.redeem_ticket_with_owner(&t)) {
            Some(grant) => {
                granted = Some(grant);
                Ok(resp)
            }
            None => {
                let mut deny = ErrorResponse::new(Some("invalid or expired ticket".into()));
                *deny.status_mut() = StatusCode::FORBIDDEN;
                Err(deny)
            }
        }
    };
    let ws = tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::accept_hdr_async(socket, callback))
        .await
        .map_err(|_| "handshake timed out".to_string())?
        .map_err(|e| format!("handshake failed: {e}"))?;
    let (key, owner) = granted.ok_or_else(|| "no ticket".to_string())?;

    let (mut tx, mut rx) = ws.split();
    if !manager.viewer_allowed(owner.as_deref()) {
        let _ = tx.send(Message::Text(session_ended().into())).await;
        let _ = tx.close().await;
        return Ok(());
    }
    let mut lease = match manager.open_viewer(key) {
        Ok(l) => l,
        Err(e) => {
            let msg = serde_json::json!({ "type": "state", "state": "error", "message": e.to_string() });
            let _ = tx.send(Message::Text(msg.to_string().into())).await;
            let _ = tx.close().await;
            return Ok(());
        }
    };

    // The session behind the viewer is re-checked regularly: logging out,
    // locking (also by idle time), deactivation and role changes end the
    // stream even if the window does not close it.
    let mut recheck = tokio::time::interval(SESSION_RECHECK);
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = recheck.tick() => {
                if !manager.viewer_allowed(owner.as_deref()) {
                    let _ = tx.send(Message::Text(session_ended().into())).await;
                    break;
                }
            }
            packet = lease.subscription.next() => {
                let Some(packet) = packet else { break };
                let message = match packet {
                    Packet::Frame(f) => Message::Binary(f.wire()),
                    Packet::Config(c) => Message::Binary(encode_config(&c).into()),
                    Packet::State(s) => Message::Text(encode_state(&s).into()),
                };
                match tokio::time::timeout(SEND_TIMEOUT, tx.send(message)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(format!("send failed: {e}")),
                    Err(_) => return Err("viewer stopped reading".into()),
                }
            }
            incoming = rx.next() => {
                match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    Some(Ok(_)) => {} // pings are answered by the library
                }
            }
        }
    }
    let _ = tx.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::manager::EngineConfig;
    use crate::stream::types::{StreamKey, StreamProfile};

    #[test]
    fn ticket_parsing() {
        assert_eq!(ticket_from_target("/stream?ticket=abc123").as_deref(), Some("abc123"));
        assert_eq!(ticket_from_target("/stream?x=1&ticket=ff00").as_deref(), Some("ff00"));
        assert!(ticket_from_target("/stream").is_none());
        assert!(ticket_from_target("/other?ticket=abc123").is_none());
        assert!(ticket_from_target("/stream?ticket=").is_none());
        assert!(ticket_from_target("/stream?ticket=../../etc").is_none());
        assert!(ticket_from_target(&format!("/stream?ticket={}", "a".repeat(500))).is_none());
    }

    fn manager() -> Arc<StreamManager> {
        StreamManager::new(
            EngineConfig::default(),
            Arc::new(|_| Box::pin(async { Err(AppError::not_found("channel")) })),
        )
    }

    #[tokio::test]
    async fn connection_without_valid_ticket_is_refused() {
        let m = manager();
        let port = start(m.clone()).await.unwrap();
        for target in ["/stream", "/stream?ticket=deadbeef", "/"] {
            let url = format!("ws://127.0.0.1:{port}{target}");
            let res = tokio_tungstenite::connect_async(url).await;
            assert!(res.is_err(), "{target} must be refused");
        }
        assert_eq!(m.viewer_count(), 0);
        assert_eq!(m.session_count(), 0);
    }

    #[tokio::test]
    async fn valid_ticket_opens_stream_once_and_reports_state() {
        let m = manager();
        let port = start(m.clone()).await.unwrap();
        let key = StreamKey { channel_id: 9, profile: StreamProfile::Main, playback: 0 };
        let ticket = m.issue_ticket(key);
        let url = format!("ws://127.0.0.1:{port}/stream?ticket={ticket}");
        let (mut ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
        // The first message is the session state as JSON text.
        let first = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
        assert!(first.is_text());
        assert!(first.to_text().unwrap().contains(r#""type":"state""#));
        assert_eq!(m.viewer_count(), 1);
        // Replay of the same ticket fails.
        assert!(tokio_tungstenite::connect_async(url).await.is_err());
        // Closing the socket releases the viewer slot.
        ws.close(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while m.viewer_count() != 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("viewer slot must be released");
    }
}
