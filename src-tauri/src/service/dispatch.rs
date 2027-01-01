//! Maps a command method name and its JSON arguments to the matching
//! permission-checked `api` function.
//!
//! The method name is the Tauri command name and the argument keys are the
//! ones the webview sends to `invoke` (camelCase), so a client can forward a
//! request without reshaping it. Phase 2a covers a first slice of auth and
//! read commands; the rest are added once every command is classified as
//! engine-side or client-side.

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use crate::api::{auth, devices, live, system};
use crate::app::Core;
use crate::error::{AppError, AppResult};

/// Runs one command and returns its result as JSON.
pub async fn dispatch(core: &Arc<Core>, method: &str, args: &Value) -> AppResult<Value> {
    match method {
        "app_status" => value(auth::app_status(core).await?),
        "setup_admin" => value(
            auth::setup_admin(core, text(args, "username")?, text(args, "displayName")?, text(args, "password")?)
                .await?,
        ),
        "login" => {
            // "Remember me" stores a secret in the signed-in Windows account's
            // own profile, which the service is not. Until that stays on the
            // client, the service refuses it rather than remembering silently.
            if flag(args, "remember") {
                return Err(AppError::Unsupported("remembering a sign-in is not available over the service".into()));
            }
            value(auth::login(core, text(args, "username")?, text(args, "password")?).await?)
        }
        "logout" => value(auth::logout(core, text(args, "token")?).await?),
        "list_devices" => value(devices::list_devices(core, text(args, "token")?).await?),
        "camera_tree" => value(live::camera_tree(core, text(args, "token")?).await?),
        "dashboard" => value(system::dashboard(core, text(args, "token")?).await?),
        other => Err(AppError::Unsupported(format!("unknown command '{other}'"))),
    }
}

/// Serializes a command result into JSON.
fn value<T: Serialize>(v: T) -> AppResult<Value> {
    serde_json::to_value(v).map_err(|e| AppError::internal(e.to_string()))
}

/// A required text argument.
fn text<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| AppError::Invalid(format!("missing text argument '{key}'")))
}

/// An optional boolean argument; absent or non-boolean counts as `false`.
fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}
