//! The control plane: a Windows named pipe carrying length-prefixed requests
//! and responses between client processes and the engine.
//!
//! Framing is a little-endian `u32` byte length followed by that many body
//! bytes. A request body is compact JSON: `{ id, method, args }`. A response
//! body begins with one `kind` byte:
//!
//! - `0` — JSON: the remaining bytes are `{ id, ok?, err? }` (see [`Response`]).
//! - `1` — binary: a little-endian `u64` request id, then the raw payload (used
//!   by `read_recording`, which the webview receives as an `ArrayBuffer`).
//!
//! A request over [`MAX_FRAME`] is refused without being read, so no single
//! request makes the service allocate without bound, and at most
//! [`MAX_IN_FLIGHT`] commands run at once per connection, so a client cannot
//! make the service spawn work without bound either. A response over
//! [`MAX_RESPONSE`] is replaced by an error rather than framed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::{mpsc, Semaphore};

use crate::app::Core;

use super::dispatch::{self, Reply};

/// The machine-wide control pipe. One instance is created per connected client.
pub const PIPE_NAME: &str = r"\\.\pipe\sentravue";

/// Largest request body accepted (8 MiB).
const MAX_FRAME: u32 = 8 * 1024 * 1024;

/// Largest response body emitted (16 MiB). Comfortably above a `read_recording`
/// chunk and any JSON result; a larger one becomes an error instead.
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// Commands running at once per connection. At the cap the connection stops
/// reading new requests until one finishes, so a slow scan cannot delay every
/// later request without limit. A client must read responses while it sends
/// (it cannot send more than this many and only then start reading), or the
/// two directions can deadlock.
const MAX_IN_FLIGHT: usize = 64;

/// A JSON response body (kind `0`).
const KIND_JSON: u8 = 0;
/// A binary response body (kind `1`): `u64` id then raw bytes.
const KIND_BYTES: u8 = 1;

/// A command request from a client. `args` mirrors the payload the webview
/// passes to Tauri `invoke`: camelCase keys, with `token` among them for
/// authenticated commands.
#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub args: Value,
}

/// A JSON command result, correlated to its request by `id`. Exactly one of
/// `ok` and `err` is present; `err` is an [`crate::error::AppError`] as
/// `{ code, message }`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub ok: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub err: Option<Value>,
}

/// Deserializes a present `ok` field — JSON `null` included — as `Some`, so a
/// command that returns `()`/`None` (serialized as `null`) stays distinct from
/// an error, where `ok` is absent entirely.
fn present<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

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

/// Reads requests from one client, dispatches each on its own task, and writes
/// their responses back through a single writer. Returns when the client
/// disconnects or sends a frame that cannot be read.
async fn handle_connection(pipe: NamedPipeServer, core: Arc<Core>) -> std::io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(32);
    let limiter = Arc::new(Semaphore::new(MAX_IN_FLIGHT));

    // One writer owns the write half; responses may complete out of order.
    let writer_task = tokio::spawn(async move {
        while let Some(body) = rx.recv().await {
            if write_frame(&mut writer, &body).await.is_err() {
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
            let _ = tx.send(error_frame(0, "invalid", "request too large")).await;
            break;
        }
        let mut body = vec![0u8; len as usize];
        if reader.read_exact(&mut body).await.is_err() {
            break;
        }
        let core = core.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let frame = process(&core, &body).await;
            let _ = tx.send(frame).await;
            drop(permit);
        });
    }

    drop(tx);
    let _ = writer_task.await;
    Ok(())
}

/// Parses one request frame, runs it, and returns the response frame body
/// (kind byte included, length prefix not).
async fn process(core: &Arc<Core>, frame: &[u8]) -> Vec<u8> {
    let req: Request = match serde_json::from_slice(frame) {
        Ok(req) => req,
        Err(e) => return error_frame(0, "invalid", &format!("malformed request: {e}")),
    };
    let body = match dispatch::dispatch(core, &req.method, &req.args).await {
        Ok(Reply::Json(value)) => json_frame(&Response { id: req.id, ok: Some(value), err: None }),
        Ok(Reply::Bytes(bytes)) => bytes_frame(req.id, &bytes),
        // Serialize the error itself, so its message redaction is applied.
        Err(e) => {
            let err = serde_json::to_value(&e).unwrap_or_else(|_| json!({ "code": "internal", "message": "error" }));
            json_frame(&Response { id: req.id, ok: None, err: Some(err) })
        }
    };
    if body.len() > MAX_RESPONSE {
        return error_frame(req.id, "internal", "response too large to send");
    }
    body
}

/// A JSON response frame body: `KIND_JSON` then the serialized [`Response`].
fn json_frame(resp: &Response) -> Vec<u8> {
    let mut body = vec![KIND_JSON];
    match serde_json::to_vec(resp) {
        Ok(mut json) => body.append(&mut json),
        Err(_) => body.extend_from_slice(br#"{"id":0,"err":{"code":"internal","message":"serialize failed"}}"#),
    }
    body
}

/// A binary response frame body: `KIND_BYTES`, the `u64` id, then the payload.
fn bytes_frame(id: u64, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(1 + 8 + data.len());
    body.push(KIND_BYTES);
    body.extend_from_slice(&id.to_le_bytes());
    body.extend_from_slice(data);
    body
}

/// A JSON error frame body, for failures that are not a command's own error.
fn error_frame(id: u64, code: &str, message: &str) -> Vec<u8> {
    json_frame(&Response { id, ok: None, err: Some(json!({ "code": code, "message": message })) })
}

async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, body: &[u8]) -> std::io::Result<()> {
    writer.write_u32_le(body.len() as u32).await?;
    writer.write_all(body).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn json_frame_is_kind_zero_and_parses_back() {
        let body = json_frame(&Response { id: 7, ok: Some(json!({ "a": 1 })), err: None });
        assert_eq!(body[0], KIND_JSON);
        let resp: Response = serde_json::from_slice(&body[1..]).unwrap();
        assert_eq!(resp.id, 7);
        assert_eq!(resp.ok, Some(json!({ "a": 1 })));
        assert!(resp.err.is_none());
    }

    #[test]
    fn bytes_frame_carries_kind_then_id_then_payload() {
        let body = bytes_frame(9, b"ftypisom");
        assert_eq!(body[0], KIND_BYTES);
        assert_eq!(u64::from_le_bytes(body[1..9].try_into().unwrap()), 9);
        assert_eq!(&body[9..], b"ftypisom");
    }

    #[test]
    fn error_frame_is_json_with_the_code() {
        let body = error_frame(3, "invalid", "nope");
        assert_eq!(body[0], KIND_JSON);
        let resp: Response = serde_json::from_slice(&body[1..]).unwrap();
        assert_eq!(resp.id, 3);
        assert!(resp.ok.is_none());
        assert_eq!(resp.err.unwrap()["code"], "invalid");
    }
}
