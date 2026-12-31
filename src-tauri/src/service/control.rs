//! The control plane: a Windows named pipe carrying length-prefixed JSON
//! command requests and responses between client processes and the engine.
//!
//! Framing is a little-endian `u32` byte length followed by that many bytes of
//! compact JSON. A request over [`MAX_FRAME`] is refused without being read, so
//! no single request makes the service allocate without bound. (A cap on the
//! number of in-flight requests per connection comes with Phase 4 hardening.)

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::mpsc;

use crate::app::Core;

use super::dispatch;

/// The machine-wide control pipe. One instance is created per connected client.
pub const PIPE_NAME: &str = r"\\.\pipe\sentravue";

/// Largest request body accepted (8 MiB). Responses are not bound by this.
const MAX_FRAME: u32 = 8 * 1024 * 1024;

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

/// A command result, correlated to its request by `id`. Exactly one of `ok`
/// and `err` is present; `err` is an [`crate::error::AppError`] as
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

    // One writer owns the write half; responses may complete out of order.
    let writer_task = tokio::spawn(async move {
        while let Some(body) = rx.recv().await {
            if write_frame(&mut writer, &body).await.is_err() {
                break;
            }
        }
    });

    // Ends when the client disconnects (the length read then fails).
    while let Ok(len) = reader.read_u32_le().await {
        if len > MAX_FRAME {
            // The body length is untrusted and cannot be safely skipped, so
            // report and close this connection; the server keeps accepting.
            let _ = tx
                .send(encode(&Response {
                    id: 0,
                    ok: None,
                    err: Some(json!({ "code": "invalid", "message": "request too large" })),
                }))
                .await;
            break;
        }
        let mut body = vec![0u8; len as usize];
        if reader.read_exact(&mut body).await.is_err() {
            break;
        }
        let core = core.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let resp = process(&core, &body).await;
            let _ = tx.send(encode(&resp)).await;
        });
    }

    drop(tx);
    let _ = writer_task.await;
    Ok(())
}

/// Parses one request frame and runs it, turning any error into a `Response`.
async fn process(core: &Arc<Core>, frame: &[u8]) -> Response {
    let req: Request = match serde_json::from_slice(frame) {
        Ok(req) => req,
        Err(e) => {
            return Response {
                id: 0,
                ok: None,
                err: Some(json!({ "code": "invalid", "message": format!("malformed request: {e}") })),
            }
        }
    };
    match dispatch::dispatch(core, &req.method, &req.args).await {
        Ok(value) => Response { id: req.id, ok: Some(value), err: None },
        // Serialize the error itself, so its message redaction is applied.
        Err(e) => Response {
            id: req.id,
            ok: None,
            err: Some(serde_json::to_value(&e).unwrap_or_else(|_| json!({ "code": "internal", "message": "error" }))),
        },
    }
}

/// Serializes a response to a frame body (without the length prefix).
fn encode(resp: &Response) -> Vec<u8> {
    serde_json::to_vec(resp)
        .unwrap_or_else(|_| br#"{"id":0,"err":{"code":"internal","message":"serialize failed"}}"#.to_vec())
}

async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, body: &[u8]) -> std::io::Result<()> {
    writer.write_u32_le(body.len() as u32).await?;
    writer.write_all(body).await?;
    writer.flush().await
}
