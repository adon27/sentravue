//! End-to-end tests for the control pipe: a real client speaks the length-
//! prefixed protocol to a real engine over a uniquely named pipe.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};

use super::client::{RemoteClient, Reply};
use super::control;
use super::wire::{self, Response};
use crate::app::{AppPaths, Core};

const ADMIN_PW: &str = "admin-password-1";

/// A fresh in-memory engine, like the API test fixtures but without a window.
async fn engine() -> (Arc<Core>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::open_in_memory().await.unwrap();
    let core = Core::start_with_db(db, AppPaths::new(dir.path())).await.unwrap();
    (core, dir)
}

/// Serves `core` on a unique pipe and returns the pipe name.
async fn start(core: Arc<Core>) -> String {
    let name = format!(r"\\.\pipe\sentravue-test-{}", crate::util::random_hex(8));
    let server = control::bind(&name).unwrap();
    let serve_name = name.clone();
    tokio::spawn(async move {
        let _ = control::serve(server, core, serve_name).await;
    });
    name
}

/// Opens a client, retrying briefly while the server creates the next instance.
/// Does **not** perform the protocol handshake — for tests that drive the raw
/// frames themselves (e.g. sending a deliberately wrong hello).
async fn connect_raw(name: &str) -> NamedPipeClient {
    for _ in 0..100 {
        match ClientOptions::new().open(name) {
            Ok(client) => return client,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    panic!("could not connect to {name}");
}

/// Opens a client and completes the mandatory protocol handshake, as the real
/// [`RemoteClient`] does, so the returned pipe is ready for commands.
async fn connect(name: &str) -> NamedPipeClient {
    let mut client = connect_raw(name).await;
    let r = rpc(&mut client, u64::MAX, wire::HELLO_METHOD, json!({ "protocol": wire::PROTOCOL_VERSION })).await;
    assert!(r.err.is_none(), "handshake accepted: {r:?}");
    client
}

/// Reads the client's opening hello and replies with the ack, so a hand-rolled
/// fake server speaks the same handshake the real service now requires.
async fn server_handshake<R, W>(r: &mut R, w: &mut W)
where
    R: AsyncReadExt + Unpin,
    W: AsyncWriteExt + Unpin,
{
    let len = r.read_u32_le().await.expect("hello length");
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await.expect("hello body");
    let req: wire::Request = serde_json::from_slice(&body).expect("hello parses");
    assert_eq!(req.method, wire::HELLO_METHOD, "first frame is the hello");
    wire::write_frame(w, &wire::json_frame(&wire::hello_ack(req.id))).await.expect("hello ack");
}

/// Writes one length-prefixed request frame.
async fn send_request(client: &mut NamedPipeClient, id: u64, method: &str, args: Value) {
    let body = serde_json::to_vec(&json!({ "id": id, "method": method, "args": args })).unwrap();
    client.write_u32_le(body.len() as u32).await.unwrap();
    client.write_all(&body).await.unwrap();
    client.flush().await.unwrap();
}

/// Reads one response frame body (kind byte included, length prefix stripped).
async fn read_frame(client: &mut NamedPipeClient) -> Vec<u8> {
    let len = client.read_u32_le().await.unwrap();
    let mut buf = vec![0u8; len as usize];
    client.read_exact(&mut buf).await.unwrap();
    buf
}

/// Sends one request and reads its JSON response. The leading frame-kind byte
/// is `0` for JSON (every response but `read_recording`'s) and `1` for binary.
async fn rpc(client: &mut NamedPipeClient, id: u64, method: &str, args: Value) -> Response {
    send_request(client, id, method, args).await;
    read_response(client).await
}

async fn read_response(client: &mut NamedPipeClient) -> Response {
    let buf = read_frame(client).await;
    assert_eq!(buf[0], 0, "a JSON response frame");
    serde_json::from_slice(&buf[1..]).unwrap()
}

fn token_of(r: &Response) -> String {
    r.ok.as_ref().expect("ok response").get("token").and_then(Value::as_str).expect("token in response").to_string()
}

fn err_code(r: &Response) -> String {
    r.err.as_ref().expect("err response").get("code").and_then(Value::as_str).unwrap_or_default().to_string()
}

fn err_message(r: &Response) -> String {
    r.err.as_ref().and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Signs in as a fresh admin on `client` and returns the session token.
async fn sign_in(client: &mut NamedPipeClient) -> String {
    let r = rpc(
        client,
        1,
        "setup_admin",
        json!({ "username": "admin", "displayName": "Administrator", "password": ADMIN_PW }),
    )
    .await;
    token_of(&r)
}

/// A complete, network-free device payload: disabled, so adding it never
/// reaches the host, and a concrete driver, so nothing is auto-probed.
fn device_input() -> Value {
    json!({
        "name": "Cam", "kind": "ip_camera", "driver": "rtsp",
        "host": "192.0.2.10", "http_port": 80, "rtsp_port": 554,
        "use_https": false, "username": "admin", "password": null,
        "rtsp_transport": "tcp", "group_id": null, "enabled": false,
        "notes": "", "manufacturer": "", "model": ""
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signs_in_reads_logs_out_and_back_in() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect(&name).await;

    let r = rpc(&mut c, 1, "app_status", json!({})).await;
    assert_eq!(r.ok.expect("app_status ok")["needs_setup"], json!(true));

    let r = rpc(
        &mut c,
        2,
        "setup_admin",
        json!({ "username": "admin", "displayName": "Administrator", "password": ADMIN_PW }),
    )
    .await;
    let token = token_of(&r);

    let r = rpc(&mut c, 3, "list_devices", json!({ "token": token })).await;
    assert!(r.ok.expect("list_devices ok").as_array().unwrap().is_empty());

    let r = rpc(&mut c, 4, "logout", json!({ "token": token })).await;
    assert!(r.ok.is_some(), "logout ok");

    // The old token is gone; signing in again mints a fresh one.
    let r = rpc(&mut c, 5, "list_devices", json!({ "token": token })).await;
    assert!(r.err.is_some(), "the logged-out token no longer works");

    let r = rpc(&mut c, 6, "login", json!({ "username": "admin", "password": ADMIN_PW, "remember": false })).await;
    let token2 = token_of(&r);

    let r = rpc(&mut c, 7, "camera_tree", json!({ "token": token2 })).await;
    assert!(r.ok.is_some(), "camera_tree ok with the new session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_clients_share_one_engine() {
    let (core, _dir) = engine().await;
    let name = start(core).await;

    // Client A creates the admin and gets its own session.
    let mut a = connect(&name).await;
    let r = rpc(&mut a, 1, "setup_admin", json!({ "username": "admin", "displayName": "Admin", "password": ADMIN_PW }))
        .await;
    let token_a = token_of(&r);
    assert!(rpc(&mut a, 2, "list_devices", json!({ "token": token_a })).await.ok.is_some(), "client A works");

    // A second client process connects and signs in on its own: a distinct
    // session over a distinct connection, both against the one engine.
    let mut b = connect(&name).await;
    let r = rpc(&mut b, 1, "login", json!({ "username": "admin", "password": ADMIN_PW, "remember": false })).await;
    let token_b = token_of(&r);
    assert_ne!(token_a, token_b, "each sign-in is its own session");

    // A signs out; B keeps working.
    assert!(rpc(&mut a, 3, "logout", json!({ "token": token_a })).await.ok.is_some(), "client A signs out");
    assert!(rpc(&mut b, 2, "dashboard", json!({ "token": token_b })).await.ok.is_some(), "client B still works");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_bad_requests() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect(&name).await;

    // An invalid session token is refused (not served).
    let r = rpc(&mut c, 1, "list_devices", json!({ "token": "not-a-real-token" })).await;
    assert!(r.err.is_some(), "bad token rejected");

    // Unknown method.
    let r = rpc(&mut c, 2, "frobnicate", json!({})).await;
    assert_eq!(err_code(&r), "unsupported");

    // Remember-me is not offered over the service.
    let r = rpc(&mut c, 3, "login", json!({ "username": "x", "password": "y", "remember": true })).await;
    assert_eq!(err_code(&r), "unsupported");

    // Missing required argument.
    let r = rpc(&mut c, 4, "setup_admin", json!({ "username": "admin" })).await;
    assert_eq!(err_code(&r), "invalid");
}

/// A client announcing a different protocol version is rejected at the
/// handshake with the distinct `version` code and the connection is closed, so
/// a skewed pair (after an update replaced one side) fails loudly here rather
/// than exchanging frames a changed layout would misread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handshake_rejects_a_version_mismatch() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect_raw(&name).await;

    let r = rpc(&mut c, 1, wire::HELLO_METHOD, json!({ "protocol": wire::PROTOCOL_VERSION + 1 })).await;
    assert_eq!(err_code(&r), "version", "a version mismatch is rejected distinctly");
    assert!(err_message(&r).contains("mismatch"), "the message explains the skew: {}", err_message(&r));
    // The service closes the connection after rejecting the hello.
    assert!(c.read_u32_le().await.is_err(), "the connection is closed after a rejected hello");
}

/// The first frame must be the hello. A client that sends a command straight
/// away is refused and disconnected, never served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handshake_rejects_a_missing_hello() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect_raw(&name).await;

    // `app_status` would normally succeed, but not before the handshake.
    let r = rpc(&mut c, 1, "app_status", json!({})).await;
    assert_eq!(err_code(&r), "invalid", "a command before the hello is refused");
    assert!(err_message(&r).contains("hello"), "the message names the missing hello: {}", err_message(&r));
    assert!(c.read_u32_le().await.is_err(), "the connection is closed when the hello is missing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_side_commands_are_refused_without_being_run() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect(&name).await;

    // Every client-side command (e.g. `confirm_close`, which would otherwise
    // exit the process) is a plain error over the pipe, refused with the
    // distinct "runs on the client" message and without acting.
    for method in super::dispatch::CLIENT_SIDE {
        let r = rpc(&mut c, 1, method, json!({ "token": "x" })).await;
        assert_eq!(err_code(&r), "unsupported", "{method} is refused");
        assert!(err_message(&r).contains("runs on the client"), "{method} names itself client-side");
    }
}

/// Every command the window registers must be dispatched (engine-side or
/// refused as client-side), never fall through to "unknown command". Parsed
/// from the real `generate_handler!` list so a new command cannot be forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_registered_command_is_accounted_for() {
    let src = include_str!("../commands.rs");
    let start_at = src.find("generate_handler![").expect("handler macro") + "generate_handler![".len();
    let list = &src[start_at..start_at + src[start_at..].find(']').expect("handler list end")];
    let names: Vec<&str> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .collect();
    assert!(names.len() > 100, "parsed the whole handler list, got {}", names.len());

    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect(&name).await;

    // Positive control: an unregistered name really does report "unknown
    // command", so the assertion in the loop is not vacuous.
    let bogus = rpc(&mut c, 0, "definitely_not_a_command", json!({})).await;
    assert!(err_message(&bogus).contains("unknown command"), "a bogus name is an unknown command");

    for (i, method) in names.iter().enumerate() {
        let r = rpc(&mut c, i as u64 + 1, method, json!({})).await;
        // With no arguments a command fails (no token, missing field) or is
        // refused as client-side — but it must be recognised.
        assert!(!err_message(&r).contains("unknown command"), "command '{method}' is registered but not dispatched");
    }
}

/// More requests in flight at once than the per-connection cap, answered while
/// the client keeps sending. The cap must not deadlock against a client that
/// reads and writes concurrently.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_concurrent_requests_are_all_answered() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let c = connect(&name).await;
    let (mut reader, mut writer) = tokio::io::split(c);

    const N: u64 = 200; // well above MAX_IN_FLIGHT

    let send = tokio::spawn(async move {
        for id in 1..=N {
            let body = serde_json::to_vec(&json!({ "id": id, "method": "app_status", "args": {} })).unwrap();
            writer.write_u32_le(body.len() as u32).await.unwrap();
            writer.write_all(&body).await.unwrap();
        }
        writer.flush().await.unwrap();
    });

    let recv = tokio::spawn(async move {
        let mut seen = HashSet::new();
        for _ in 0..N {
            let len = reader.read_u32_le().await.unwrap();
            let mut buf = vec![0u8; len as usize];
            reader.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf[0], 0, "JSON reply");
            let resp: Response = serde_json::from_slice(&buf[1..]).unwrap();
            assert!(resp.ok.is_some(), "app_status always succeeds");
            seen.insert(resp.id);
        }
        seen
    });

    send.await.unwrap();
    let seen = recv.await.unwrap();
    assert_eq!(seen.len(), N as usize, "every request answered exactly once");
}

/// `move_devices` takes its group in the camelCase `groupId` argument. A
/// mistyped key would silently read `null` and ungroup instead, so assert the
/// device really lands in the group.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn move_devices_places_the_device_in_the_named_group() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect(&name).await;
    let token = sign_in(&mut c).await;

    let g = rpc(
        &mut c,
        2,
        "create_group",
        json!({ "token": token, "input": { "name": "Lobby", "parent_id": null, "kind": "building", "sort_order": 0 } }),
    )
    .await;
    let group_id = g.ok.expect("group ok")["id"].as_i64().expect("group id");

    let d = rpc(&mut c, 3, "create_device", json!({ "token": token, "input": device_input() })).await;
    let device_id = d.ok.expect("device ok")["id"].as_i64().expect("device id");

    let moved =
        rpc(&mut c, 4, "move_devices", json!({ "token": token, "ids": [device_id], "groupId": group_id })).await;
    assert_eq!(moved.ok.expect("move ok").as_u64(), Some(1), "one device moved");

    let list = rpc(&mut c, 5, "list_devices", json!({ "token": token })).await;
    let devices = list.ok.expect("list ok");
    let found =
        devices.as_array().unwrap().iter().find(|d| d["id"].as_i64() == Some(device_id)).expect("device in list");
    assert_eq!(found["group_id"].as_i64(), Some(group_id), "the groupId argument placed the device in the group");
}

/// `save_layout` with an `id` updates that layout rather than creating another.
/// A mistyped `id` key would read `null` and insert a second layout instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_layout_with_an_id_updates_in_place() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let mut c = connect(&name).await;
    let token = sign_in(&mut c).await;

    let base = json!({ "rows": 2, "cols": 2, "tiles": [], "is_favorite": false, "is_shared": false });

    let mut first = base.clone();
    first["name"] = json!("Wall A");
    let r = rpc(&mut c, 2, "save_layout", json!({ "token": token, "id": null, "input": first })).await;
    let id = r.ok.expect("save ok").as_i64().expect("new layout id");

    let mut second = base.clone();
    second["name"] = json!("Wall B");
    let r = rpc(&mut c, 3, "save_layout", json!({ "token": token, "id": id, "input": second })).await;
    assert_eq!(r.ok.expect("update ok").as_i64(), Some(id), "updating returns the same id");

    let list = rpc(&mut c, 4, "list_layouts", json!({ "token": token })).await;
    let layouts = list.ok.expect("layouts ok");
    let rows = layouts.as_array().unwrap();
    assert_eq!(rows.len(), 1, "still one layout after an in-place update");
    assert_eq!(rows[0]["name"].as_str(), Some("Wall B"), "the layout was renamed, not duplicated");
}

/// `read_recording` is the one command that returns raw bytes: the service
/// frames it as a binary (kind `1`) response carrying the request id and the
/// bytes, while a failure stays a normal JSON error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_recording_returns_a_binary_frame() {
    let (core, dir) = engine().await;
    let name = start(core.clone()).await;
    let mut c = connect(&name).await;
    let token = sign_in(&mut c).await;

    // A device and a channel for the recording to belong to.
    let d = rpc(&mut c, 2, "create_device", json!({ "token": token, "input": device_input() })).await;
    let device_id = d.ok.expect("device ok")["id"].as_i64().expect("device id");
    let ch = rpc(
        &mut c,
        3,
        "create_channel",
        json!({
            "token": token,
            "deviceId": device_id,
            "input": { "channel_number": 1, "name": "Cam 1", "enabled": true, "main_stream_url": "rtsp://x/main", "sub_stream_url": "" }
        }),
    )
    .await;
    let channel_id = ch.ok.expect("channel ok")["id"].as_i64().expect("channel id");

    // One finished recording whose file has "ftyp" at offset 4. read_recording
    // reads raw bytes by offset, so the file need not be a valid MP4.
    let file = dir.path().join("clip.mp4");
    let bytes: &[u8] = b"AAAAftypisomBBBB";
    std::fs::write(&file, bytes).unwrap();
    let id = sqlx::query(
        "INSERT INTO recordings (channel_id, file_path, started_at, ended_at, trigger, codec, size_bytes, frame_count, sha256, status) \
         VALUES (?, ?, '2026-11-16T10:00:00.000Z', '2026-11-16T10:02:00.000Z', 'manual', 'avc1.42C01F', ?, 1, '00', 'complete')",
    )
    .bind(channel_id)
    .bind(file.to_string_lossy().as_ref())
    .bind(bytes.len() as i64)
    .execute(&core.db)
    .await
    .unwrap()
    .last_insert_rowid();

    send_request(&mut c, 99, "read_recording", json!({ "token": token, "id": id, "offset": 4, "length": 4 })).await;
    let frame = read_frame(&mut c).await;
    assert_eq!(frame[0], 1, "a binary response frame");
    assert_eq!(u64::from_le_bytes(frame[1..9].try_into().unwrap()), 99, "carries the request id");
    assert_eq!(&frame[9..], b"ftyp", "the four bytes at offset 4");

    // A missing recording id is an ordinary JSON error, not a binary frame.
    let missing =
        rpc(&mut c, 100, "read_recording", json!({ "token": token, "id": id + 9999, "offset": 0, "length": 4 })).await;
    assert!(missing.err.is_some(), "an unknown recording id errors");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_frame_does_not_stop_the_server() {
    let (core, _dir) = engine().await;
    let name = start(core).await;

    {
        let mut c = connect(&name).await;
        // Announce a body far larger than the cap, then send nothing.
        c.write_u32_le(9 * 1024 * 1024).await.unwrap();
        c.flush().await.unwrap();
        let r = read_response(&mut c).await;
        assert_eq!(err_code(&r), "invalid", "oversized request refused");
    }

    // The server kept accepting; a fresh client still works.
    let mut c2 = connect(&name).await;
    let r = rpc(&mut c2, 1, "app_status", json!({})).await;
    assert!(r.ok.is_some(), "server still serving after an oversized frame");
}

// ---- RemoteClient (the thin client's end of the pipe) ----

fn reply_json(reply: Reply) -> Value {
    match reply {
        Reply::Json(v) => v,
        Reply::Bytes(_) => panic!("expected a JSON reply"),
    }
}

fn reply_bytes(reply: Reply) -> Vec<u8> {
    match reply {
        Reply::Bytes(b) => b,
        Reply::Json(_) => panic!("expected a binary reply"),
    }
}

/// Creates the admin over a RemoteClient and returns the session token.
async fn client_admin(client: &RemoteClient) -> String {
    let r = client
        .call("setup_admin", json!({ "username": "admin", "displayName": "Administrator", "password": ADMIN_PW }))
        .await
        .expect("setup_admin ok");
    reply_json(r)["token"].as_str().expect("token").to_string()
}

/// A unique test pipe name.
fn pipe_name() -> String {
    format!(r"\\.\pipe\sentravue-test-{}", crate::util::random_hex(8))
}

/// Serves exactly one request on `pipe`, then returns — dropping the pipe so the
/// client sees the connection close. Used to drive reconnect behaviour.
async fn serve_one(core: &Arc<Core>, pipe: NamedPipeServer) {
    let (mut r, mut w) = tokio::io::split(pipe);
    server_handshake(&mut r, &mut w).await;
    let Ok(len) = r.read_u32_le().await else { return };
    let mut body = vec![0u8; len as usize];
    if r.read_exact(&mut body).await.is_err() {
        return;
    }
    let Ok(req) = serde_json::from_slice::<super::wire::Request>(&body) else { return };
    let frame = match super::dispatch::dispatch(core, &req.method, &req.args).await {
        Ok(super::dispatch::Reply::Json(v)) => wire::json_frame(&Response { id: req.id, ok: Some(v), err: None }),
        Ok(super::dispatch::Reply::Bytes(b)) => wire::bytes_frame(req.id, &b),
        Err(e) => {
            let err = serde_json::to_value(&e).unwrap();
            wire::json_frame(&Response { id: req.id, ok: None, err: Some(err) })
        }
    };
    let _ = wire::write_frame(&mut w, &frame).await;
}

/// A server that drops the connection after every single request, so each
/// client call needs a fresh connection — exercising reconnect. The caller
/// binds the first instance (so the pipe exists before the client connects,
/// which the fail-fast client requires) and passes it in.
async fn serve_dropping_each(core: Arc<Core>, name: String, mut server: NamedPipeServer) {
    loop {
        if server.connect().await.is_err() {
            return;
        }
        let connected = server;
        server = match ServerOptions::new().create(&name) {
            Ok(s) => s,
            Err(_) => return,
        };
        serve_one(&core, connected).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_round_trips_json_binary_and_errors() {
    let (core, dir) = engine().await;
    let name = start(core.clone()).await;
    let client = RemoteClient::new(&name);

    let token = client_admin(&client).await;

    // A plain JSON command.
    let devices = reply_json(client.call("list_devices", json!({ "token": token })).await.expect("list ok"));
    assert!(devices.as_array().unwrap().is_empty(), "no devices yet");

    // A forwarded error keeps the service's { code, message } shape.
    let err = client.call("list_devices", json!({ "token": "nope" })).await.unwrap_err();
    assert!(err["code"].is_string() && err["message"].is_string(), "error passed through untouched: {err}");

    // The binary command returns raw bytes, not JSON.
    let device_id =
        reply_json(client.call("create_device", json!({ "token": token, "input": device_input() })).await.unwrap())
            ["id"]
            .as_i64()
            .unwrap();
    let channel_id = reply_json(
        client
            .call(
                "create_channel",
                json!({ "token": token, "deviceId": device_id,
                        "input": { "channel_number": 1, "name": "Cam 1", "enabled": true, "main_stream_url": "rtsp://x/main", "sub_stream_url": "" } }),
            )
            .await
            .unwrap(),
    )["id"]
        .as_i64()
        .unwrap();

    let file = dir.path().join("clip.mp4");
    let bytes: &[u8] = b"AAAAftypisomBBBB";
    std::fs::write(&file, bytes).unwrap();
    let rec_id = sqlx::query(
        "INSERT INTO recordings (channel_id, file_path, started_at, ended_at, trigger, codec, size_bytes, frame_count, sha256, status) \
         VALUES (?, ?, '2026-11-16T10:00:00.000Z', '2026-11-16T10:02:00.000Z', 'manual', 'avc1.42C01F', ?, 1, '00', 'complete')",
    )
    .bind(channel_id)
    .bind(file.to_string_lossy().as_ref())
    .bind(bytes.len() as i64)
    .execute(&core.db)
    .await
    .unwrap()
    .last_insert_rowid();

    let clip = reply_bytes(
        client
            .call("read_recording", json!({ "token": token, "id": rec_id, "offset": 4, "length": 4 }))
            .await
            .expect("read ok"),
    );
    assert_eq!(clip, b"ftyp", "the four bytes at offset 4 come back as bytes");
}

/// Many calls in flight at once through one RemoteClient: the reader/writer
/// split and the per-connection in-flight cap must not deadlock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_client_answers_many_concurrent_calls() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let client = RemoteClient::new(&name);

    const N: usize = 200; // well above MAX_IN_FLIGHT
    let mut handles = Vec::new();
    for _ in 0..N {
        let c = client.clone();
        handles.push(tokio::spawn(async move { c.call("app_status", json!({})).await.is_ok() }));
    }
    let mut ok = 0;
    for h in handles {
        if h.await.unwrap() {
            ok += 1;
        }
    }
    assert_eq!(ok, N, "every concurrent call was answered");
}

/// When the service drops the connection before replying, the in-flight call
/// fails (it is never left hanging) with the `unavailable` shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_reports_a_dropped_connection() {
    let name = pipe_name();
    let server = control::bind(&name).unwrap();
    tokio::spawn(async move {
        server.connect().await.unwrap();
        let (mut r, mut w) = tokio::io::split(server);
        server_handshake(&mut r, &mut w).await;
        // Read the request length, then drop without replying.
        let _ = r.read_u32_le().await;
    });

    let client = RemoteClient::new(&name);
    let err = client.call("app_status", json!({})).await.unwrap_err();
    assert_eq!(err["code"].as_str(), Some("unavailable"), "a dropped connection is surfaced, not hung");
}

/// A fresh call reconnects after the previous connection was dropped. One call
/// may race onto the just-dropped connection and fail (a command is never
/// resent), so the one after it must reconnect and succeed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_reconnects_after_a_drop() {
    let (core, _dir) = engine().await;
    let name = pipe_name();
    let server = control::bind(&name).unwrap();
    tokio::spawn(serve_dropping_each(core, name.clone(), server));

    let client = RemoteClient::new(&name);
    for round in 0..4 {
        let mut reconnected = false;
        for _ in 0..3 {
            if client.call("app_status", json!({})).await.is_ok() {
                reconnected = true;
                break;
            }
        }
        assert!(reconnected, "reconnected for round {round}");
    }
}

/// A `RemoteClient` whose handshake is rejected surfaces the service's `version`
/// error (so the UI can tell the user to relaunch), and the rejection is not
/// cached: a later call reconnects and, once the peer matches, succeeds. This
/// models an update that briefly left the client and service on different
/// protocol versions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_surfaces_a_version_mismatch_and_still_reconnects() {
    let (core, _dir) = engine().await;
    let name = pipe_name();
    let server = control::bind(&name).unwrap();
    let n2 = name.clone();
    tokio::spawn(async move {
        // First connection: reject the hello with a version error, then drop.
        server.connect().await.unwrap();
        let next = ServerOptions::new().create(&n2).unwrap();
        {
            let (mut r, mut w) = tokio::io::split(server);
            let len = r.read_u32_le().await.unwrap();
            let mut body = vec![0u8; len as usize];
            r.read_exact(&mut body).await.unwrap();
            let req: wire::Request = serde_json::from_slice(&body).unwrap();
            let msg = "service v2, client v1";
            let _ = wire::write_frame(&mut w, &wire::error_frame(req.id, wire::VERSION_ERROR, msg)).await;
        }
        // Second connection: a normal handshake and one served command.
        if next.connect().await.is_ok() {
            serve_one(&core, next).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    });

    let client = RemoteClient::new(&name);
    let err = client.call("app_status", json!({})).await.unwrap_err();
    assert_eq!(err["code"].as_str(), Some("version"), "a handshake mismatch is surfaced as a version error");

    let mut reconnected = false;
    for _ in 0..3 {
        if client.call("app_status", json!({})).await.is_ok() {
            reconnected = true;
            break;
        }
    }
    assert!(reconnected, "a later call reconnects once the service protocol matches again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_is_refused_without_a_live_session() {
    let (core, _dir) = engine().await;
    let name = start(core).await;
    let client = RemoteClient::new(&name);

    let err = client.subscribe("not-a-token").await.unwrap_err();
    assert!(err["code"].is_string(), "subscribe refused without a session: {err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_delivers_status_to_a_subscriber() {
    let (core, _dir) = engine().await;
    let name = start(core.clone()).await;
    let client = RemoteClient::new(&name);
    let token = client_admin(&client).await;

    let mut pushes = client.push();
    client.subscribe(&token).await.expect("subscribe ok");

    // The admin is unrestricted and has live.view, so a camera status reaches it.
    core.publish_status("channel", 7, 3, "offline", "unreachable");

    let got = tokio::time::timeout(Duration::from_secs(2), pushes.recv())
        .await
        .expect("a push arrived in time")
        .expect("push channel open");
    assert_eq!(got.topic, "vms://status");
    assert_eq!(got.payload["id"], json!(7));
    assert_eq!(got.payload["status"], json!("offline"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_stops_after_logout() {
    let (core, _dir) = engine().await;
    let name = start(core.clone()).await;
    let client = RemoteClient::new(&name);
    let token = client_admin(&client).await;

    let mut pushes = client.push();
    client.subscribe(&token).await.expect("subscribe ok");
    client.call("logout", json!({ "token": token })).await.expect("logout ok");

    // A status change after logout must not be delivered: the session is gone.
    core.publish_status("channel", 7, 3, "offline", "unreachable");
    let res = tokio::time::timeout(Duration::from_millis(500), pushes.recv()).await;
    assert!(res.is_err(), "no push is delivered once the session has ended");
}

/// An idle-locked session only pauses push — it must not end it, or live alarms
/// would stay silent after the user unlocks without a re-subscribe.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_pauses_while_locked_and_resumes_on_unlock() {
    let (core, _dir) = engine().await;
    let name = start(core.clone()).await;
    let client = RemoteClient::new(&name);
    let token = client_admin(&client).await;

    let mut pushes = client.push();
    client.subscribe(&token).await.expect("subscribe ok");

    // Locked: a status change is withheld, but the task stays alive.
    core.sessions.lock(&token).unwrap();
    core.publish_status("channel", 7, 3, "offline", "x");
    assert!(
        tokio::time::timeout(Duration::from_millis(400), pushes.recv()).await.is_err(),
        "nothing is pushed while the session is locked",
    );

    // Unlock with the password (same token): delivery resumes, proving the task
    // was paused, not stopped.
    client.call("unlock_session", json!({ "token": token, "password": ADMIN_PW })).await.expect("unlock ok");
    core.publish_status("channel", 8, 3, "online", "");
    let got = tokio::time::timeout(Duration::from_secs(2), pushes.recv())
        .await
        .expect("a push after unlock")
        .expect("push channel open");
    assert_eq!(got.payload["id"], json!(8), "delivery resumes after unlock");
}

/// A connection-level (id 0) error ends the connection even though the pipe
/// stays open. The in-flight call must fail rather than hang, and a later call
/// must reconnect — driven by the dead flag, not by the pipe closing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_reconnects_after_an_id_zero_frame() {
    let (core, _dir) = engine().await;
    let name = pipe_name();
    let server = control::bind(&name).unwrap();
    let core2 = core.clone();
    let n2 = name.clone();
    tokio::spawn(async move {
        server.connect().await.unwrap();
        let next = ServerOptions::new().create(&n2).unwrap();
        let (mut r, mut w) = tokio::io::split(server);
        server_handshake(&mut r, &mut w).await;
        if let Ok(len) = r.read_u32_le().await {
            let mut body = vec![0u8; len as usize];
            let _ = r.read_exact(&mut body).await;
        }
        // Reply with a connection-level error (id 0), then keep the pipe open.
        let _ = wire::write_frame(&mut w, &wire::error_frame(0, "invalid", "boom")).await;
        // A second connection serves the reconnecting call. Wait for the client
        // to connect to this instance before reading it — reading a server pipe
        // that has not accepted a client never completes.
        if next.connect().await.is_ok() {
            serve_one(&core2, next).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    });

    let client = RemoteClient::new(&name);
    let err = client.call("app_status", json!({})).await.unwrap_err();
    assert_eq!(err["code"].as_str(), Some("unavailable"), "an id-0 frame fails the pending call, not hangs it");

    let mut reconnected = false;
    for _ in 0..3 {
        if client.call("app_status", json!({})).await.is_ok() {
            reconnected = true;
            break;
        }
    }
    assert!(reconnected, "a later call reconnects after an id-0 frame while the first pipe is still open");
}

/// The service never offers automatic sign-in to a remote client: the stored
/// secret is encrypted for the client's own Windows account, which the service
/// is not. The embedded app may offer it, but the dispatched `app_status` must
/// always report it off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_status_over_the_service_never_offers_auto_login() {
    let (core, _dir) = engine().await;
    // The in-process app offers automatic sign-in by default...
    assert!(
        crate::api::auth::app_status(&core).await.unwrap().allow_auto_login,
        "the embedded app offers automatic sign-in"
    );
    // ...but the same status dispatched over the service must not.
    let reply = super::dispatch::dispatch(&core, "app_status", &json!({})).await.unwrap();
    let value = match reply {
        super::dispatch::Reply::Json(v) => v,
        super::dispatch::Reply::Bytes(_) => panic!("app_status is JSON"),
    };
    assert_eq!(value["allow_auto_login"], json!(false), "the service never offers automatic sign-in");
}
