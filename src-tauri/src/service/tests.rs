//! End-to-end tests for the control pipe: a real client speaks the length-
//! prefixed JSON protocol to a real engine over a uniquely named pipe.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

use super::control::{self, Response};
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
async fn connect(name: &str) -> NamedPipeClient {
    for _ in 0..100 {
        match ClientOptions::new().open(name) {
            Ok(client) => return client,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    panic!("could not connect to {name}");
}

/// Sends one request and reads its response.
async fn rpc(client: &mut NamedPipeClient, id: u64, method: &str, args: Value) -> Response {
    let body = serde_json::to_vec(&json!({ "id": id, "method": method, "args": args })).unwrap();
    client.write_u32_le(body.len() as u32).await.unwrap();
    client.write_all(&body).await.unwrap();
    client.flush().await.unwrap();
    read_response(client).await
}

async fn read_response(client: &mut NamedPipeClient) -> Response {
    let len = client.read_u32_le().await.unwrap();
    let mut buf = vec![0u8; len as usize];
    client.read_exact(&mut buf).await.unwrap();
    serde_json::from_slice(&buf).unwrap()
}

fn token_of(r: &Response) -> String {
    r.ok.as_ref().expect("ok response").get("token").and_then(Value::as_str).expect("token in response").to_string()
}

fn err_code(r: &Response) -> String {
    r.err.as_ref().expect("err response").get("code").and_then(Value::as_str).unwrap_or_default().to_string()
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
