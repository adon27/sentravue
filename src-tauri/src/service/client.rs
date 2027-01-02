//! A client of the control pipe, used by the thin (`Remote`) client process to
//! reach the service. It forwards each command as a [`wire`] request and
//! correlates the reply by id.
//!
//! One background **reader task** owns the read half of the pipe: it resolves
//! each pending call through a oneshot and delivers push frames to a broadcast
//! channel the client relays to the webview as `vms://event` / `vms://status`.
//! Calls may complete out of order. The write half is behind a mutex so frames
//! interleave cleanly.
//!
//! On a dropped connection the reader ends and every in-flight call fails; the
//! **next** call reconnects. A command already written is never resent — only
//! the connect is retried — so a command with side effects cannot run twice
//! because of a reconnect.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::{broadcast, oneshot, watch, Mutex as AsyncMutex};
use tokio::time::{sleep, Duration};

use super::control::MAX_RESPONSE;
use super::wire::{self, Request, Response, KIND_BYTES, KIND_JSON, KIND_PUSH, MAX_FRAME};

/// A command failure as the webview expects it: `{ code, message }`. The
/// service's own error is passed through untouched; a connection failure is
/// given the same shape with code `unavailable`.
pub type CallError = Value;

/// The result of a forwarded command.
pub type CallResult = Result<Reply, CallError>;

/// Builds the `{ code, message }` for a failure that is the client's own (the
/// service could not be reached or the connection dropped).
fn unavailable(message: &str) -> CallError {
    json!({ "code": "unavailable", "message": message })
}

/// How long to keep retrying the initial connect before giving up (the service
/// may be briefly busy creating the next pipe instance between clients).
const CONNECT_RETRY: Duration = Duration::from_millis(3000);
const CONNECT_BACKOFF: Duration = Duration::from_millis(50);

/// How long to wait for the service's hello acknowledgement before giving up on
/// a connection. `connection()` holds the connection mutex across `connect()`,
/// so this bounds how long a silent service can block every caller.
const HELLO_TIMEOUT: Duration = Duration::from_millis(3000);

/// What a client command returns: a JSON value, or the raw bytes of a binary
/// reply (`read_recording`).
#[derive(Debug)]
pub enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

/// A push notification relayed from the service.
#[derive(Debug, Clone)]
pub struct Push {
    pub topic: String,
    pub payload: Value,
}

/// What the reader task hands back to a waiting caller.
enum Delivery {
    Json(Response),
    Bytes(Vec<u8>),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Delivery>>>>;

/// One live connection: its write half, the map of in-flight calls, and a flag
/// the reader clears when it ends so the next call knows to reconnect.
struct Conn {
    writer: AsyncMutex<WriteHalf<NamedPipeClient>>,
    pending: Pending,
    alive: Arc<AtomicBool>,
}

/// A connection to the service's control pipe. Cheap to clone-share behind an
/// `Arc`; one per client process.
pub struct RemoteClient {
    name: String,
    next_id: AtomicU64,
    conn: AsyncMutex<Option<Arc<Conn>>>,
    push_tx: broadcast::Sender<Push>,
    /// Advances each time a connection opens or ends, so a push relay knows to
    /// resubscribe. An `Arc` because the reader task also advances it on exit.
    epoch: Arc<watch::Sender<u64>>,
}

impl RemoteClient {
    /// Creates a client for the given pipe name. The connection is opened lazily
    /// on the first call, so constructing one never blocks or fails.
    pub fn new(name: impl Into<String>) -> Arc<RemoteClient> {
        Arc::new(RemoteClient {
            name: name.into(),
            next_id: AtomicU64::new(1),
            conn: AsyncMutex::new(None),
            push_tx: broadcast::channel(256).0,
            epoch: Arc::new(watch::channel(0).0),
        })
    }

    /// Subscribes to push notifications. The returned receiver yields every
    /// `vms://event` / `vms://status` the service sends after a successful
    /// [`subscribe`](Self::subscribe).
    pub fn push(&self) -> broadcast::Receiver<Push> {
        self.push_tx.subscribe()
    }

    /// A counter that advances whenever the connection is replaced — a new one
    /// opens, or the reader ends because one dropped. A push relay watches it to
    /// know when to resubscribe, because a fresh connection carries no
    /// subscription and reconnect is lazy.
    pub fn connection_changes(&self) -> watch::Receiver<u64> {
        self.epoch.subscribe()
    }

    /// Forwards one command to the service and awaits its reply.
    pub async fn call(&self, method: &str, args: Value) -> CallResult {
        let req = Request { id: self.next_id.fetch_add(1, Ordering::Relaxed), method: method.to_string(), args };
        let body = serde_json::to_vec(&req).map_err(|e| unavailable(&format!("encode request: {e}")))?;
        // The server refuses an oversized frame by closing the connection, so
        // reject it here rather than lose the connection over it.
        if body.len() as u64 > MAX_FRAME as u64 {
            return Err(json!({ "code": "invalid", "message": "request too large for the service" }));
        }

        let conn = self.connection().await?;
        let (tx, rx) = oneshot::channel();
        conn.pending.lock().unwrap().insert(req.id, tx);
        // The reader marks the connection dead and then drains `pending`, so if
        // it ended between connection() and the insert above, re-checking now
        // (after the insert) is enough to catch it. A closed pipe also surfaces
        // through the write below, but a reader that stopped on a bad frame can
        // leave the pipe open, and then only this check prevents a hang.
        if !conn.alive.load(Ordering::Acquire) {
            conn.pending.lock().unwrap().remove(&req.id);
            return Err(unavailable("the service connection dropped"));
        }

        // Write under the connection's lock so frames are not interleaved.
        {
            let mut writer = conn.writer.lock().await;
            if wire::write_frame(&mut *writer, &body).await.is_err() {
                conn.alive.store(false, Ordering::Release);
                conn.pending.lock().unwrap().remove(&req.id);
                return Err(unavailable("the service connection dropped while sending"));
            }
        }

        match rx.await {
            Ok(Delivery::Json(resp)) => match resp.err {
                // The service's error is forwarded exactly as it sent it.
                Some(err) => Err(err),
                None => Ok(Reply::Json(resp.ok.unwrap_or(Value::Null))),
            },
            Ok(Delivery::Bytes(data)) => Ok(Reply::Bytes(data)),
            // The reader dropped the sender: the connection ended before a reply.
            Err(_) => Err(unavailable("the service connection dropped before replying")),
        }
    }

    /// Asks the service to start sending push notifications on this connection
    /// for the given session. Call again after a reconnect (a fresh connection
    /// carries no subscription).
    pub async fn subscribe(&self, token: &str) -> Result<(), CallError> {
        self.call("subscribe", json!({ "token": token })).await.map(|_| ())
    }

    /// Returns the live connection, opening one if there is none or the last
    /// ended. Only the connect is retried; a command is never resent.
    async fn connection(&self) -> Result<Arc<Conn>, CallError> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.as_ref() {
            if conn.alive.load(Ordering::Acquire) {
                return Ok(conn.clone());
            }
        }
        let conn = self.connect().await?;
        *guard = Some(conn.clone());
        Ok(conn)
    }

    /// Opens a new connection and spawns its reader task, retrying the open (but
    /// nothing else) for up to [`CONNECT_RETRY`].
    async fn connect(&self) -> Result<Arc<Conn>, CallError> {
        let deadline = tokio::time::Instant::now() + CONNECT_RETRY;
        let pipe = loop {
            match ClientOptions::new().open(&self.name) {
                Ok(pipe) => break pipe,
                // ERROR_PIPE_BUSY (231): every instance is momentarily in use
                // while the server creates the next one — retry briefly. Any
                // other error (the service is not running, access denied) is
                // reported at once rather than retried, so a run of queued
                // calls does not each wait out the whole deadline.
                Err(e) if e.raw_os_error() == Some(231) && tokio::time::Instant::now() < deadline => {
                    sleep(CONNECT_BACKOFF).await;
                }
                Err(e) => return Err(unavailable(&format!("cannot reach the Sentravue service: {e}"))),
            }
        };

        let (mut reader, mut writer) = tokio::io::split(pipe);

        // Announce our protocol version and require the service's before any
        // command is sent. Done on the raw halves, before the reader task starts
        // and the epoch advances, so a version mismatch returns a clear error
        // here instead of spinning the push relay or corrupting a later frame.
        // A mismatch is not retried — reconnecting would not change the answer.
        self.handshake(&mut reader, &mut writer).await?;

        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let push_tx = self.push_tx.clone();
        let reader_pending = pending.clone();
        let reader_alive = alive.clone();
        let reader_epoch = self.epoch.clone();
        tokio::spawn(async move {
            read_loop(reader, reader_pending.clone(), push_tx).await;
            // The connection ended: no more replies will arrive, so fail every
            // in-flight call and mark the connection dead.
            reader_alive.store(false, Ordering::Release);
            for (_, tx) in reader_pending.lock().unwrap().drain() {
                drop(tx);
            }
            // Wake any push relay so it resubscribes once a new connection opens.
            reader_epoch.send_modify(|e| *e = e.wrapping_add(1));
        });

        // A new connection is live: advance the epoch so a push relay
        // resubscribes, since the fresh connection carries no subscription.
        self.epoch.send_modify(|e| *e = e.wrapping_add(1));
        Ok(Arc::new(Conn { writer: AsyncMutex::new(writer), pending, alive }))
    }

    /// Performs the opening handshake on a freshly opened pipe: send our hello,
    /// then read the service's reply. A version mismatch comes back as the
    /// service's `{ code: "version", message }` error (surfaced to the caller
    /// so the UI can tell the user to relaunch); any other failure is the
    /// client's own `unavailable`.
    async fn handshake(
        &self,
        reader: &mut ReadHalf<NamedPipeClient>,
        writer: &mut WriteHalf<NamedPipeClient>,
    ) -> Result<(), CallError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        wire::write_frame(writer, &wire::hello_request(id))
            .await
            .map_err(|e| unavailable(&format!("cannot reach the Sentravue service: {e}")))?;

        let body = match tokio::time::timeout(HELLO_TIMEOUT, wire::read_frame(reader, MAX_RESPONSE as u32)).await {
            Ok(Ok(body)) => body,
            Ok(Err(e)) => return Err(unavailable(&format!("the service closed during the handshake: {e}"))),
            Err(_) => return Err(unavailable("the Sentravue service did not answer the handshake")),
        };
        if body.first().copied() != Some(KIND_JSON) {
            return Err(unavailable("the service sent an unexpected handshake reply"));
        }
        let resp: Response = serde_json::from_slice(&body[1..])
            .map_err(|_| unavailable("the service sent an unreadable handshake reply"))?;
        // A rejected version is forwarded exactly as the service worded it
        // (code "version"); a successful ack needs no further checking.
        match resp.err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

/// Reads frames until the connection closes, resolving pending calls and
/// forwarding push frames.
async fn read_loop(
    mut reader: tokio::io::ReadHalf<NamedPipeClient>,
    pending: Pending,
    push_tx: broadcast::Sender<Push>,
) {
    loop {
        let body = match wire::read_frame(&mut reader, MAX_RESPONSE as u32).await {
            Ok(body) => body,
            Err(_) => return,
        };
        match body.first().copied() {
            Some(KIND_JSON) => {
                let Ok(resp) = serde_json::from_slice::<Response>(&body[1..]) else { return };
                // An id-0 error frame is a connection-level failure (e.g. a
                // request the server refused to read); end the connection so
                // every pending call fails rather than hang.
                if resp.id == 0 {
                    return;
                }
                deliver(&pending, resp.id, Delivery::Json(resp));
            }
            Some(KIND_BYTES) => {
                if body.len() < 9 {
                    return;
                }
                let id = u64::from_le_bytes(body[1..9].try_into().unwrap());
                deliver(&pending, id, Delivery::Bytes(body[9..].to_vec()));
            }
            Some(KIND_PUSH) => {
                if let Ok(v) = serde_json::from_slice::<Value>(&body[1..]) {
                    let topic = v.get("topic").and_then(Value::as_str).unwrap_or_default().to_string();
                    let payload = v.get("payload").cloned().unwrap_or(Value::Null);
                    if !topic.is_empty() {
                        let _ = push_tx.send(Push { topic, payload });
                    }
                }
            }
            _ => return,
        }
    }
}

/// Hands a reply to the call waiting on `id`, if it is still waiting.
fn deliver(pending: &Pending, id: u64, delivery: Delivery) {
    if let Some(tx) = pending.lock().unwrap().remove(&id) {
        let _ = tx.send(delivery);
    }
}
