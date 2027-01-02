//! The control-pipe wire protocol, shared by the service (the server, in
//! [`super::control`]) and a remote client ([`super::client`]).
//!
//! Framing is a little-endian `u32` body length followed by that many bytes.
//! A **request** body is compact JSON `{ id, method, args }` with no kind byte.
//! A **response** body begins with one `kind` byte:
//!
//! - [`KIND_JSON`] (`0`) — the rest is a [`Response`] `{ id, ok?, err? }`.
//! - [`KIND_BYTES`] (`1`) — a little-endian `u64` request id, then raw bytes
//!   (used by `read_recording`; the webview receives an `ArrayBuffer`).
//! - [`KIND_PUSH`] (`2`) — an unsolicited JSON `{ topic, payload }` (id is not
//!   used), carrying `vms://event` / `vms://status` notifications.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Largest body accepted in either direction (8 MiB). Requests over this are
/// refused; responses over [`super::control::MAX_RESPONSE`] become an error.
pub const MAX_FRAME: u32 = 8 * 1024 * 1024;

/// The control-pipe protocol version. The client sends it in a mandatory
/// [`HELLO_METHOD`] frame as the very first thing on every connection, and the
/// service rejects a mismatch before reading any command (see
/// [`super::control`] and [`super::client`]).
///
/// **Bump this on any incompatible change** to the wire framing *or* to the
/// shape of a command's `args`/reply. The service and a per-user client are one
/// binary that picks its mode at launch, so an update that replaces one but not
/// the other (e.g. the machine-wide service is updated while an old client is
/// still running) would otherwise let a skewed pair silently misread a frame.
/// The handshake turns that into a loud "relaunch the client" error instead.
pub const PROTOCOL_VERSION: u32 = 1;

/// The method name of the handshake request. It is **not** a dispatched
/// command: the service answers it directly in the connection handler, before
/// any other frame, and never routes it to the engine.
pub const HELLO_METHOD: &str = "hello";

/// The error `code` a hello mismatch (or a missing/garbled hello) carries back,
/// so the client can tell a version skew apart from an ordinary failure.
pub const VERSION_ERROR: &str = "version";

/// A JSON response body.
pub const KIND_JSON: u8 = 0;
/// A binary response body: `u64` id then raw bytes.
pub const KIND_BYTES: u8 = 1;
/// A push body: JSON `{ topic, payload }`, unsolicited.
pub const KIND_PUSH: u8 = 2;

/// A command request from a client. `args` mirrors the payload the webview
/// passes to Tauri `invoke`: camelCase keys, with `token` among them for
/// authenticated commands.
#[derive(Debug, Serialize, Deserialize)]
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
pub fn present<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// Writes one length-prefixed frame body (the body already carries any kind
/// byte).
pub async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, body: &[u8]) -> std::io::Result<()> {
    writer.write_u32_le(body.len() as u32).await?;
    writer.write_all(body).await?;
    writer.flush().await
}

/// Reads one length-prefixed frame body, rejecting anything longer than `max`
/// (so a bad length cannot make the reader allocate without bound).
pub async fn read_frame<R: AsyncReadExt + Unpin>(reader: &mut R, max: u32) -> std::io::Result<Vec<u8>> {
    let len = reader.read_u32_le().await?;
    if len > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut body = vec![0u8; len as usize];
    reader.read_exact(&mut body).await?;
    Ok(body)
}

/// A JSON response frame body: [`KIND_JSON`] then the serialized [`Response`].
pub fn json_frame(resp: &Response) -> Vec<u8> {
    let mut body = vec![KIND_JSON];
    match serde_json::to_vec(resp) {
        Ok(mut json) => body.append(&mut json),
        Err(_) => body.extend_from_slice(br#"{"id":0,"err":{"code":"internal","message":"serialize failed"}}"#),
    }
    body
}

/// A binary response frame body: [`KIND_BYTES`], the `u64` id, then the payload.
pub fn bytes_frame(id: u64, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(1 + 8 + data.len());
    body.push(KIND_BYTES);
    body.extend_from_slice(&id.to_le_bytes());
    body.extend_from_slice(data);
    body
}

/// A push frame body: [`KIND_PUSH`] then JSON `{ topic, payload }`.
pub fn push_frame(topic: &str, payload: &Value) -> Vec<u8> {
    let mut body = vec![KIND_PUSH];
    match serde_json::to_vec(&json!({ "topic": topic, "payload": payload })) {
        Ok(mut json) => body.append(&mut json),
        Err(_) => return vec![KIND_PUSH],
    }
    body
}

/// A JSON error frame body, for failures that are not a command's own error.
pub fn error_frame(id: u64, code: &str, message: &str) -> Vec<u8> {
    json_frame(&Response { id, ok: None, err: Some(json!({ "code": code, "message": message })) })
}

/// The client's handshake request body: a normal [`Request`] with method
/// [`HELLO_METHOD`] and `{ protocol }` naming [`PROTOCOL_VERSION`].
pub fn hello_request(id: u64) -> Vec<u8> {
    serde_json::to_vec(&Request {
        id,
        method: HELLO_METHOD.to_string(),
        args: json!({ "protocol": PROTOCOL_VERSION }),
    })
    .unwrap_or_default()
}

/// The protocol version named in a hello request's `args`, if it is present and
/// a number.
pub fn hello_protocol(args: &Value) -> Option<u32> {
    args.get("protocol").and_then(Value::as_u64).map(|v| v as u32)
}

/// The service's hello acknowledgement: `ok { protocol }` echoing its own
/// [`PROTOCOL_VERSION`], so the client can confirm the match from its side too.
pub fn hello_ack(id: u64) -> Response {
    Response { id, ok: Some(json!({ "protocol": PROTOCOL_VERSION })), err: None }
}

#[cfg(test)]
mod tests {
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
    fn push_frame_is_kind_two_with_topic_and_payload() {
        let body = push_frame("vms://event", &json!({ "id": 3 }));
        assert_eq!(body[0], KIND_PUSH);
        let v: Value = serde_json::from_slice(&body[1..]).unwrap();
        assert_eq!(v["topic"], "vms://event");
        assert_eq!(v["payload"]["id"], 3);
    }

    #[test]
    fn hello_round_trips_and_ack_carries_the_version() {
        // The client's hello parses back as a request naming our version.
        let body = hello_request(5);
        let req: Request = serde_json::from_slice(&body).unwrap();
        assert_eq!(req.id, 5);
        assert_eq!(req.method, HELLO_METHOD);
        assert_eq!(hello_protocol(&req.args), Some(PROTOCOL_VERSION));
        // A hello with no protocol field yields None (treated as a bad hello).
        assert_eq!(hello_protocol(&json!({})), None);
        // The service's ack echoes its own version on a matching id.
        let ack = json_frame(&hello_ack(5));
        assert_eq!(ack[0], KIND_JSON);
        let resp: Response = serde_json::from_slice(&ack[1..]).unwrap();
        assert_eq!(resp.id, 5);
        assert_eq!(resp.ok.unwrap()["protocol"], PROTOCOL_VERSION);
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
