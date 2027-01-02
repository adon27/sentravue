//! The control plane server: accepts client connections on the named pipe and
//! dispatches each request to the engine. The framing and the request/response
//! types are in [`super::wire`].
//!
//! A request over [`wire::MAX_FRAME`] is refused without being read, so no
//! single request makes the service allocate without bound, and at most
//! [`MAX_IN_FLIGHT`] commands run at once per connection, so a client cannot
//! make the service spawn work without bound either. A response over
//! [`MAX_RESPONSE`] is replaced by an error rather than framed.
//!
//! A client may send one `subscribe { token }` request per connection to start
//! receiving push frames ([`wire::KIND_PUSH`]) carrying `vms://event` and
//! `vms://status`. Push is filtered by the subscriber's permissions and channel
//! scope — the pipe is reachable by other Windows accounts, so it must not leak
//! events or camera status a user is not allowed to see — and it ends when the
//! session ends.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, Semaphore};

use super::dispatch::{self, Reply};
use super::wire::{self, Request, Response, MAX_FRAME};
use crate::api;
use crate::app::Core;
use crate::error::{AppError, AppResult};
use crate::security::permissions as perm;

/// The machine-wide control pipe. One instance is created per connected client.
pub const PIPE_NAME: &str = r"\\.\pipe\sentravue";

/// Largest response body emitted (16 MiB). Comfortably above a `read_recording`
/// chunk and any JSON result; a larger one becomes an error instead.
pub const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// How long the server waits for a client's opening hello before dropping the
/// connection, so a peer that connects and then says nothing cannot hold a pipe
/// instance (and its task) open forever.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Commands running at once per connection. At the cap the connection stops
/// reading new requests until one finishes, so a slow scan cannot delay every
/// later request without limit. A client must read responses while it sends
/// (it cannot send more than this many and only then start reading), or the
/// two directions can deadlock.
const MAX_IN_FLIGHT: usize = 64;

/// Creates the first instance of the control pipe. Call once, then pass the
/// result to [`serve`], which creates each later instance as clients connect.
pub fn bind(name: &str) -> std::io::Result<NamedPipeServer> {
    ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create(name)
}

/// Accepts client connections forever, handing each to its own task. Only ever
/// returns on an accept error.
pub async fn serve(mut server: NamedPipeServer, core: Arc<Core>, name: String) -> std::io::Result<()> {
    loop {
        server.connect().await?;
        // Create the next instance before handing off the connected one, so a
        // client never finds the pipe with no instance waiting.
        let connected = server;
        server = ServerOptions::new().reject_remote_clients(true).create(&name)?;
        let core = core.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_connection(connected, core).await {
                tracing::debug!(error = %e, "control connection closed");
            }
        });
    }
}

/// The outcome of reading a client's opening hello.
enum Hello {
    /// A well-formed hello whose protocol matches ours; carries its request id
    /// so the ack echoes it.
    Match(u64),
    /// A well-formed hello naming a different protocol version.
    Mismatch { id: u64, client: u32 },
    /// No hello: the frame was missing, too large, unreadable, not the `hello`
    /// method, or carried no protocol — all handled the same (reject and close).
    Bad,
}

/// Reads the client's mandatory first frame and classifies it. Bounded by
/// [`HELLO_TIMEOUT`] and [`wire::MAX_FRAME`], so a silent or abusive peer cannot
/// tie up the connection before it has proven itself.
async fn read_hello<R: AsyncReadExt + Unpin>(reader: &mut R) -> Hello {
    let read = async {
        let len = reader.read_u32_le().await.ok()?;
        if len > MAX_FRAME {
            return None;
        }
        let mut body = vec![0u8; len as usize];
        reader.read_exact(&mut body).await.ok()?;
        serde_json::from_slice::<Request>(&body).ok()
    };
    let req = match tokio::time::timeout(HELLO_TIMEOUT, read).await {
        Ok(Some(req)) => req,
        _ => return Hello::Bad,
    };
    if req.method != wire::HELLO_METHOD {
        return Hello::Bad;
    }
    match wire::hello_protocol(&req.args) {
        Some(v) if v == wire::PROTOCOL_VERSION => Hello::Match(req.id),
        Some(v) => Hello::Mismatch { id: req.id, client: v },
        None => Hello::Bad,
    }
}

/// Reads requests from one client, dispatches each on its own task, and writes
/// their responses back through a single writer. Returns when the client
/// disconnects or sends a frame that cannot be read. The opening hello has
/// already been read and acknowledged.
async fn handle_connection(pipe: NamedPipeServer, core: Arc<Core>) -> std::io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(pipe);

    // The first frame must be the protocol hello. Answering it here — before the
    // writer task owns the write half and before a single command is read —
    // makes a version skew (an update replaced the service or the client but not
    // its peer) fail loudly with a clear message, rather than letting a changed
    // frame layout be misread downstream.
    match read_hello(&mut reader).await {
        Hello::Match(id) => {
            wire::write_frame(&mut writer, &wire::json_frame(&wire::hello_ack(id))).await?;
        }
        Hello::Mismatch { id, client } => {
            let message = format!(
                "Sentravue version mismatch: the background service speaks protocol v{}, this client v{}. \
                 Update or relaunch the client so both match.",
                wire::PROTOCOL_VERSION,
                client,
            );
            let _ = wire::write_frame(&mut writer, &wire::error_frame(id, wire::VERSION_ERROR, &message)).await;
            return Ok(());
        }
        Hello::Bad => {
            let _ = wire::write_frame(
                &mut writer,
                &wire::error_frame(0, "invalid", "expected a protocol hello as the first frame"),
            )
            .await;
            return Ok(());
        }
    }

    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(32);
    let limiter = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    // At most one push subscription per connection; a re-subscribe replaces it.
    let mut push_task: Option<tokio::task::JoinHandle<()>> = None;

    // One writer owns the write half; responses may complete out of order.
    let writer_task = tokio::spawn(async move {
        while let Some(body) = rx.recv().await {
            if wire::write_frame(&mut writer, &body).await.is_err() {
                break;
            }
        }
    });

    // Take an in-flight permit before reading the next request, so a saturated
    // connection stops pulling frames until one completes. The permit moves
    // into the task below and is released when its response is queued.
    while let Ok(permit) = limiter.clone().acquire_owned().await {
        // Ends when the client disconnects (the length read then fails).
        let Ok(len) = reader.read_u32_le().await else { break };
        if len > MAX_FRAME {
            // The body length is untrusted and cannot be safely skipped, so
            // report and close this connection; the server keeps accepting.
            let _ = tx.send(wire::error_frame(0, "invalid", "request too large")).await;
            break;
        }
        let mut body = vec![0u8; len as usize];
        if reader.read_exact(&mut body).await.is_err() {
            break;
        }

        let req: Request = match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => {
                let _ = tx.send(wire::error_frame(0, "invalid", &format!("malformed request: {e}"))).await;
                drop(permit);
                continue;
            }
        };

        // `subscribe` is answered on this task (it needs the connection's
        // writer for the push task), not on a dispatch task.
        if req.method == "subscribe" {
            let token = req.args.get("token").and_then(Value::as_str).unwrap_or_default().to_string();
            match build_filter(&core, &token).await {
                Ok(filter) => {
                    if let Some(old) = push_task.take() {
                        old.abort();
                    }
                    // Subscribe to the feeds before replying, so a change that
                    // happens right after the client learns it is subscribed
                    // cannot slip through before the task starts listening.
                    let _ = filter; // validated the token; the task re-resolves per message
                    let events = core.events.subscribe();
                    let status = core.status_updates.subscribe();
                    push_task = Some(tokio::spawn(push_loop(core.clone(), token, events, status, tx.clone())));
                    let _ = tx.send(wire::json_frame(&Response { id: req.id, ok: Some(Value::Null), err: None })).await;
                }
                Err(e) => {
                    let err =
                        serde_json::to_value(&e).unwrap_or_else(|_| json!({ "code": "internal", "message": "error" }));
                    let _ = tx.send(wire::json_frame(&Response { id: req.id, ok: None, err: Some(err) })).await;
                }
            }
            drop(permit);
            continue;
        }

        let core = core.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let frame = process(&core, req).await;
            let _ = tx.send(frame).await;
            drop(permit);
        });
    }

    // End the push task before the writer: otherwise its `tx` clone keeps the
    // writer task (and so the connection) alive after the client has gone.
    if let Some(task) = push_task {
        task.abort();
    }
    drop(tx);
    let _ = writer_task.await;
    Ok(())
}

/// Runs one already-parsed request and returns its response frame body (kind
/// byte included, length prefix not).
async fn process(core: &Arc<Core>, req: Request) -> Vec<u8> {
    let body = match dispatch::dispatch(core, &req.method, &req.args).await {
        Ok(Reply::Json(value)) => wire::json_frame(&Response { id: req.id, ok: Some(value), err: None }),
        Ok(Reply::Bytes(bytes)) => wire::bytes_frame(req.id, &bytes),
        // Serialize the error itself, so its message redaction is applied.
        Err(e) => {
            let err = serde_json::to_value(&e).unwrap_or_else(|_| json!({ "code": "internal", "message": "error" }));
            wire::json_frame(&Response { id: req.id, ok: None, err: Some(err) })
        }
    };
    if body.len() > MAX_RESPONSE {
        return wire::error_frame(req.id, "internal", "response too large to send");
    }
    body
}

/// What a subscriber is allowed to receive, resolved from its session afresh
/// for each message (see [`current_filter`]).
struct PushFilter {
    /// Channels the subscriber may see; `None` means every channel.
    scope: Option<HashSet<i64>>,
    events: bool,
    live: bool,
    devices: bool,
}

impl PushFilter {
    fn allows_event(&self, event: &crate::events::Event) -> bool {
        if !self.events {
            return false;
        }
        match &self.scope {
            None => true,
            Some(set) => event.channel_id.map(|c| set.contains(&c)).unwrap_or(false),
        }
    }

    fn allows_status(&self, update: &crate::app::StatusUpdate) -> bool {
        match update.kind {
            // A camera status: allowed for a live viewer, filtered by scope.
            "channel" => {
                self.live
                    && match &self.scope {
                        None => true,
                        Some(set) => set.contains(&update.id),
                    }
            }
            // A device status carries no channel, so a channel-scoped user is
            // not given device-level status at all (it would leak which
            // devices exist); an unrestricted viewer with devices.view gets it.
            "device" => self.devices && self.scope.is_none(),
            _ => false,
        }
    }
}

/// Resolves a subscriber's filter from its token. Fails only when the token is
/// not a live session; lacking a view permission just narrows what is sent.
async fn build_filter(core: &Arc<Core>, token: &str) -> AppResult<PushFilter> {
    let s = api::session_passive(core, token)?;
    let scope = api::channel_scope(core, &s).await?;
    Ok(PushFilter {
        scope,
        events: s.has(perm::EVENTS_VIEW),
        live: s.has(perm::LIVE_VIEW),
        devices: s.has(perm::DEVICES_VIEW),
    })
}

/// Forwards allowed events and status changes to one subscriber until the
/// connection's writer closes or the session ends. The feed receivers are
/// created by the caller before the subscribe reply, so nothing is missed.
///
/// The filter is re-resolved for every message (not captured once), so a role
/// change — a channel added to or removed from the subscriber's scope — takes
/// effect at once, matching how `list_events` reads scope on each call.
async fn push_loop(
    core: Arc<Core>,
    token: String,
    mut events: tokio::sync::broadcast::Receiver<crate::events::Event>,
    mut status: tokio::sync::broadcast::Receiver<crate::app::StatusUpdate>,
    tx: mpsc::Sender<Vec<u8>>,
) {
    loop {
        let frame = tokio::select! {
            recv = events.recv() => match recv {
                Ok(event) => match current_filter(&core, &token).await {
                    Ok(Some(filter)) => filter
                        .allows_event(&event)
                        .then(|| wire::push_frame("vms://event", &serde_json::to_value(&event).unwrap_or(Value::Null))),
                    Ok(None) => None,
                    Err(()) => break,
                },
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => break,
            },
            recv = status.recv() => match recv {
                Ok(update) => match current_filter(&core, &token).await {
                    Ok(Some(filter)) => filter
                        .allows_status(&update)
                        .then(|| wire::push_frame("vms://status", &serde_json::to_value(&update).unwrap_or(Value::Null))),
                    Ok(None) => None,
                    Err(()) => break,
                },
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => break,
            },
        };
        if let Some(frame) = frame {
            if tx.send(frame).await.is_err() {
                break;
            }
        }
    }
}

/// The subscriber's current filter, or whether to stop. `Ok(Some)` carries a
/// freshly resolved filter; `Ok(None)` withholds this one message but keeps the
/// task alive — a session that is merely locked (idle) or must change its
/// password resumes push on unlock without needing a re-subscribe. `Err(())`
/// means the session is gone (logged out), so push ends.
///
/// The resolve is passive, so it never postpones the idle lock.
async fn current_filter(core: &Arc<Core>, token: &str) -> Result<Option<PushFilter>, ()> {
    match build_filter(core, token).await {
        Ok(filter) => Ok(Some(filter)),
        Err(AppError::Unauthenticated) => Err(()),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(scope: Option<&[i64]>, events: bool, live: bool, devices: bool) -> PushFilter {
        PushFilter { scope: scope.map(|s| s.iter().copied().collect()), events, live, devices }
    }

    fn event(channel_id: Option<i64>) -> crate::events::Event {
        crate::events::Event {
            id: 1,
            occurred_at: String::new(),
            kind: "motion".into(),
            severity: "info".into(),
            source: "system".into(),
            device_id: Some(3),
            channel_id,
            message: String::new(),
            details: "{}".into(),
            acknowledged_by: None,
            acknowledged_at: None,
            device_name: None,
            channel_name: None,
            acknowledged_by_name: None,
        }
    }

    fn status(kind: &'static str, id: i64) -> crate::app::StatusUpdate {
        crate::app::StatusUpdate {
            kind,
            id,
            device_id: 3,
            status: "offline".into(),
            detail: String::new(),
            at: String::new(),
        }
    }

    #[test]
    fn events_need_the_view_permission() {
        assert!(!filter(None, false, true, true).allows_event(&event(Some(5))));
        assert!(filter(None, true, false, false).allows_event(&event(Some(5))));
    }

    #[test]
    fn events_are_limited_to_the_subscribers_channels() {
        let f = filter(Some(&[5, 6]), true, false, false);
        assert!(f.allows_event(&event(Some(5))), "in-scope channel delivered");
        assert!(!f.allows_event(&event(Some(9))), "out-of-scope channel withheld");
        assert!(!f.allows_event(&event(None)), "a scoped user does not get channel-less events");
        // An unrestricted subscriber gets channel-less (system) events too.
        assert!(filter(None, true, false, false).allows_event(&event(None)));
    }

    #[test]
    fn channel_status_needs_live_view_and_respects_scope() {
        assert!(
            !filter(None, true, false, true).allows_status(&status("channel", 5)),
            "no live.view, no camera status"
        );
        assert!(filter(None, false, true, false).allows_status(&status("channel", 5)), "unscoped live viewer");
        let scoped = filter(Some(&[5]), false, true, false);
        assert!(scoped.allows_status(&status("channel", 5)));
        assert!(!scoped.allows_status(&status("channel", 6)));
    }

    #[test]
    fn device_status_is_withheld_from_scoped_users() {
        assert!(filter(None, false, false, true).allows_status(&status("device", 3)), "unscoped devices.view viewer");
        assert!(!filter(Some(&[5]), true, true, true).allows_status(&status("device", 3)), "scoped user gets none");
        assert!(
            !filter(None, true, true, false).allows_status(&status("device", 3)),
            "no devices.view, no device status"
        );
    }
}
