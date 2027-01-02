//! The thin-client Tauri shell (the `Remote` backend).
//!
//! Selected by `SENTRAVUE_BACKEND=remote`. The process runs **no engine**: it
//! opens no database, takes no data-folder lock, and starts no media server.
//! Every command the window invokes is forwarded to the Sentravue background
//! service over the control pipe by [`forwarding_handler`]; the few commands
//! that act on the caller's own Windows session (see [`crate::service::
//! CLIENT_SIDE`]) are handled here instead. The push stream the service sends is
//! relayed to the window as `vms://event` / `vms://status`, exactly as the
//! embedded app emits them, so the React UI is unchanged.
//!
//! Live and playback video need no code here: `open_stream` / `open_device_
//! playback` are forwarded like any command, and the ticket the service returns
//! already carries the media-server URL (`ws://127.0.0.1:<service port>/…`),
//! which the webview connects to directly (the CSP allows `ws://127.0.0.1:*`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::ipc::{Invoke, InvokeBody};
use tauri::{Emitter, Manager, Wry};
use tokio::sync::{broadcast, watch};

use crate::service::client::{Push, RemoteClient, Reply};
use crate::service::control::PIPE_NAME;
use crate::service::CLIENT_SIDE;

/// How long the start-up probe waits for the service before giving up.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Shared between the invoke handler and the push relay: the connection to the
/// service and the latest session token seen, so the relay can (re)subscribe.
pub struct Remote {
    client: Arc<RemoteClient>,
    /// The newest token observed in a forwarded request or a sign-in reply.
    /// `None` before sign-in and after sign-out; the relay subscribes whenever
    /// it is `Some`.
    token_tx: watch::Sender<Option<String>>,
}

impl Remote {
    /// Creates the client shell. The pipe connection is opened lazily on the
    /// first command, so this never blocks.
    pub fn new() -> Arc<Remote> {
        Arc::new(Remote { client: RemoteClient::new(PIPE_NAME), token_tx: watch::channel(None).0 })
    }

    /// Records the token carried by a request or reply, if any, so the push
    /// relay subscribes for the signed-in session.
    fn remember_token(&self, value: &Value) {
        if let Some(token) = value.get("token").and_then(Value::as_str) {
            self.token_tx.send_if_modified(|current| {
                if current.as_deref() == Some(token) {
                    false
                } else {
                    *current = Some(token.to_string());
                    true
                }
            });
        }
    }
}

/// The invoke handler for the remote client: forwards engine commands to the
/// service and handles the client-side ones locally.
pub fn forwarding_handler(remote: Arc<Remote>) -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    move |invoke| {
        let command = invoke.message.command().to_string();
        if CLIENT_SIDE.contains(&command.as_str()) {
            return handle_client_side(&command, invoke);
        }
        // Engine commands carry their arguments as a JSON object, in the same
        // shape the service's dispatcher expects; forward them unchanged.
        let args = match invoke.message.payload() {
            InvokeBody::Json(value) => value.clone(),
            InvokeBody::Raw(_) => Value::Null,
        };
        remote.remember_token(&args);
        let remote = remote.clone();
        let resolver = invoke.resolver;
        tauri::async_runtime::spawn(async move {
            match remote.client.call(&command, args).await {
                Ok(Reply::Json(value)) => {
                    // A sign-in (`login`, `unlock_session`, `setup_admin`) reply
                    // carries a fresh token; pick it up for the push relay.
                    remote.remember_token(&value);
                    if command == "logout" {
                        remote.token_tx.send_replace(None);
                    }
                    resolver.resolve(value);
                }
                // `read_recording` returns raw bytes, delivered as an ArrayBuffer.
                Ok(Reply::Bytes(bytes)) => resolver.resolve(tauri::ipc::Response::new(bytes)),
                // The service's error is forwarded untouched (its `{code,message}`).
                Err(err) => resolver.reject(err),
            }
        });
        true
    }
}

/// Handles a command that must run in the client's own Windows session.
fn handle_client_side(command: &str, invoke: Invoke<Wry>) -> bool {
    match command {
        "confirm_close" => {
            crate::close_guard::confirm();
            tracing::info!("closing the Sentravue client (confirmed by the user)");
            let app = invoke.message.webview().app_handle().clone();
            invoke.resolver.resolve(());
            app.exit(0);
        }
        "auto_login" => {
            // Automatic sign-in reads a secret encrypted for this Windows
            // account and redeems it against the engine — an engine-side step a
            // later phase adds. Until then the client signs in with a password
            // like any other, so report "no stored sign-in".
            invoke.resolver.resolve(Value::Null);
        }
        "decoder_capability" => {
            // The GPU that decodes the video is this client's, not the
            // service's, so the check runs locally. It reports hardware support;
            // it is not a permission gate.
            let capability = crate::codec_check::summarise(crate::codec_check::check());
            invoke.resolver.resolve(json!(Some(capability)));
        }
        // These open Explorer on the caller's desktop or raise the Windows
        // administrator (UAC) prompt. Wiring them through the service — a path
        // lookup for `reveal_device_export`, the elevated reset helper for
        // `request_password_reset` — is a later step; fail clearly meanwhile.
        "open_folder" | "reveal_device_export" | "request_password_reset" => {
            invoke.resolver.reject(json!({
                "code": "unsupported",
                "message": format!("'{command}' is not available in the multi-user client yet"),
            }));
        }
        // Updating a multi-user install replaces the machine-wide service
        // binary under one UAC elevation — the elevated installer flow of the
        // service-install phase. A thin client never applies it directly; the
        // embedded app drives the updater for now.
        "update_apply" => {
            invoke.resolver.reject(json!({
                "code": "unsupported",
                "message": "applying updates from the multi-user client is not available yet",
            }));
        }
        other => {
            invoke.resolver.reject(json!({
                "code": "unsupported",
                "message": format!("unknown client command '{other}'"),
            }));
        }
    }
    true
}

/// Verifies the service is reachable and, if so, starts the push relay. Returns
/// an error message when the service cannot be reached, so the caller shows it
/// and exits rather than starting a client with no engine (the remote backend
/// never falls back to an in-process engine).
pub fn start(app: &tauri::App, remote: Arc<Remote>) -> Result<(), String> {
    // The client keeps its own log beside its per-user data — it writes no VMS
    // data of its own, and never runs the engine's setup, so without this a
    // failed start or an unreachable service would leave no trace. The guard
    // lives in managed state for the lifetime of the client.
    if let Ok(base) = app.path().app_local_data_dir() {
        if let Some(guard) = crate::app::init_logging(&base.join("logs")) {
            app.manage(guard);
        }
    }
    tracing::info!(pipe = PIPE_NAME, "Sentravue client starting (remote backend)");
    // Probe with a deadline. The call itself is never cancelled — a cancel
    // mid-write would leave a partial frame on the pipe — only the wait for it.
    let probe_client = remote.client.clone();
    let probe = tauri::async_runtime::spawn(async move { probe_client.call("app_status", json!({})).await });
    let reached = tauri::async_runtime::block_on(async {
        matches!(tokio::time::timeout(PROBE_TIMEOUT, probe).await, Ok(Ok(Ok(_))))
    });
    if !reached {
        return Err("The Sentravue background service is not running or could not be reached.".into());
    }
    let handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        crate::app::spawn_supervised("push relay", move || relay_push(handle.clone(), remote.clone()));
    });
    Ok(())
}

/// Relays the service's push stream to the window and keeps the subscription
/// current: it (re)subscribes whenever the session token changes or the pipe
/// connection is replaced (a fresh connection carries no subscription).
async fn relay_push(handle: tauri::AppHandle, remote: Arc<Remote>) {
    let mut token_rx = remote.token_tx.subscribe();
    let mut push_rx = remote.client.push();
    let mut conn_rx = remote.client.connection_changes();
    loop {
        let token = token_rx.borrow_and_update().clone();
        let Some(token) = token else {
            // No session yet: wait for a sign-in.
            if token_rx.changed().await.is_err() {
                return;
            }
            continue;
        };
        if remote.client.subscribe(&token).await.is_err() {
            // The service is unreachable; wait for the connection to change or
            // the token to change, then try again (bounded so it never spins).
            tokio::select! {
                changed = token_rx.changed() => if changed.is_err() { return; },
                changed = conn_rx.changed() => if changed.is_err() { return; },
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            continue;
        }
        // Mark the connection we subscribed on, so its replacement wakes us.
        conn_rx.borrow_and_update();
        loop {
            tokio::select! {
                changed = token_rx.changed() => {
                    if changed.is_err() { return; }
                    break; // token changed: resubscribe for the new session
                }
                changed = conn_rx.changed() => {
                    if changed.is_err() { return; }
                    break; // the connection was replaced: resubscribe on it
                }
                push = push_rx.recv() => match push {
                    Ok(push) => emit_push(&handle, &push),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    }
}

/// Emits one relayed push to the window under its own topic (`vms://event` or
/// `vms://status`), the same events the embedded app emits.
fn emit_push(handle: &tauri::AppHandle, push: &Push) {
    if let Err(e) = handle.emit(push.topic.as_str(), &push.payload) {
        tracing::warn!(error = %e, topic = %push.topic, "could not deliver a push to the window");
    }
}
