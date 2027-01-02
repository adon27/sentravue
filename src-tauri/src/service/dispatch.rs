//! Maps a command method name and its JSON arguments to the matching
//! permission-checked `api` function.
//!
//! The method name is the Tauri command name and the argument keys are the
//! ones the webview sends to `invoke`: camelCase at the top level (`channelId`,
//! `groupId`, `displayName`, …), with each struct argument (`input`, `request`,
//! `query`, `filter`) carried whole in the shape its own `Deserialize` expects.
//! A client can therefore forward a request without reshaping it.
//!
//! Every command registered with the window (see `commands::handler`) is
//! accounted for here: engine-side commands run against the shared engine;
//! the few that act on the caller's own Windows session are listed in
//! [`CLIENT_SIDE`] and refused, so a client knows to run them locally. A name
//! that is neither is an "unknown command".

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::api::{
    admin, auth, device_export, device_playback, devices, events, files, live, ptz, recording, recording_health,
    system, timesync,
};
use crate::app::Core;
use crate::error::{AppError, AppResult};

/// The result of one dispatched command: either a JSON value or raw bytes
/// (for `read_recording`, which the webview receives as an `ArrayBuffer`).
pub enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

/// Commands that must run in the caller's own Windows session rather than in
/// the service, because their effect depends on which account and interactive
/// desktop the process owns:
///
/// - `confirm_close` closes the client window.
/// - `auto_login` reads a secret encrypted for the caller's Windows account.
/// - `open_folder` / `reveal_device_export` open Explorer on the caller's desktop.
/// - `decoder_capability` reports the caller's own GPU decode support.
/// - `request_password_reset` shows the Windows administrator (UAC) prompt.
/// - `update_apply` replaces the running binary and restarts — a local,
///   elevated action; the headless service never applies it over the pipe.
///
/// A client forwards everything else to the service. Most of these it handles
/// on its own; `auto_login` and remember-me also need an engine-side step
/// (redeem/enable the stored secret) that a later phase adds.
pub const CLIENT_SIDE: &[&str] = &[
    "confirm_close",
    "auto_login",
    "open_folder",
    "reveal_device_export",
    "decoder_capability",
    "request_password_reset",
    "update_apply",
];

/// Runs one command and returns its result.
pub async fn dispatch(core: &Arc<Core>, method: &str, args: &Value) -> AppResult<Reply> {
    if CLIENT_SIDE.contains(&method) {
        return Err(AppError::Unsupported(format!("'{method}' runs on the client, not the service")));
    }
    match method {
        // ---- authentication --------------------------------------------------
        "app_status" => {
            // The service cannot perform the caller's per-user automatic
            // sign-in: the secret is encrypted for the client's own Windows
            // account (`auto_login` is client-side), and the service runs as a
            // different account. So never let a remote client offer it, whatever
            // the stored setting says.
            let mut status = auth::app_status(core).await?;
            status.allow_auto_login = false;
            json(status)
        }
        "setup_admin" => json(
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
            json(auth::login(core, text(args, "username")?, text(args, "password")?).await?)
        }
        "logout" => json(auth::logout(core, text(args, "token")?).await?),
        "session_info" => json(auth::session_info(core, text(args, "token")?)?),
        "lock_session" => json(auth::lock(core, text(args, "token")?).await?),
        "unlock_session" => json(auth::unlock(core, text(args, "token")?, text(args, "password")?).await?),
        "change_password" => {
            json(auth::change_password(core, text(args, "token")?, text(args, "current")?, text(args, "new")?).await?)
        }

        // ---- administration --------------------------------------------------
        "list_users" => json(admin::list_users(core, text(args, "token")?).await?),
        "create_user" => json(admin::create_user(core, text(args, "token")?, arg(args, "input")?).await?),
        "update_user" => {
            json(admin::update_user(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "delete_user" => json(admin::delete_user(core, text(args, "token")?, arg(args, "id")?).await?),
        "list_roles" => json(admin::list_roles(core, text(args, "token")?).await?),
        "list_permissions" => json(admin::list_permissions(core, text(args, "token")?)?),
        "create_role" => json(admin::create_role(core, text(args, "token")?, arg(args, "input")?).await?),
        "update_role" => {
            json(admin::update_role(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "delete_role" => json(admin::delete_role(core, text(args, "token")?, arg(args, "id")?).await?),
        "get_settings" => json(admin::get_settings(core, text(args, "token")?).await?),
        "set_setting" => {
            json(admin::set_setting(core, text(args, "token")?, text(args, "key")?, text(args, "value")?).await?)
        }
        "file_folders" => json(files::folders(core, text(args, "token")?).await?),
        "save_snapshot" => {
            json(files::save_snapshot(core, text(args, "token")?, text(args, "name")?, text(args, "data")?).await?)
        }
        "list_audit" => json(admin::list_audit(core, text(args, "token")?, arg(args, "query")?).await?),
        "verify_audit" => json(admin::verify_audit(core, text(args, "token")?).await?),
        "list_backups" => json(admin::list_backups(core, text(args, "token")?).await?),
        "create_backup" => json(admin::create_backup(core, text(args, "token")?).await?),
        "stage_restore" => {
            json(admin::stage_restore(core, text(args, "token")?, text(args, "name")?, text(args, "password")?).await?)
        }
        "cancel_restore" => json(admin::cancel_restore(core, text(args, "token")?).await?),
        "delete_backup" => json(admin::delete_backup(core, text(args, "token")?, text(args, "name")?).await?),
        "list_networks" => json(admin::list_networks(core, text(args, "token")?).await?),
        "add_network" => {
            json(admin::add_network(core, text(args, "token")?, text(args, "cidr")?, text(args, "label")?).await?)
        }
        "remove_network" => json(admin::remove_network(core, text(args, "token")?, arg(args, "id")?).await?),

        // ---- devices ---------------------------------------------------------
        "list_devices" => json(devices::list_devices(core, text(args, "token")?).await?),
        "create_device" => json(devices::create_device(core, text(args, "token")?, arg(args, "input")?).await?),
        "update_device" => {
            json(devices::update_device(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "delete_devices" => json(devices::delete_devices(core, text(args, "token")?, arg(args, "ids")?).await?),
        "set_devices_enabled" => json(
            devices::set_devices_enabled(core, text(args, "token")?, arg(args, "ids")?, arg(args, "enabled")?).await?,
        ),
        "move_devices" => {
            json(devices::move_devices(core, text(args, "token")?, arg(args, "ids")?, arg(args, "groupId")?).await?)
        }
        "move_channels" => {
            json(devices::move_channels(core, text(args, "token")?, arg(args, "ids")?, arg(args, "groupId")?).await?)
        }
        "list_channels" => json(devices::list_channels(core, text(args, "token")?, arg(args, "deviceId")?).await?),
        "create_channel" => json(
            devices::create_channel(core, text(args, "token")?, arg(args, "deviceId")?, arg(args, "input")?).await?,
        ),
        "update_channel" => {
            json(devices::update_channel(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "set_channel_ptz" => json(
            devices::set_channel_ptz(core, text(args, "token")?, arg(args, "channelId")?, arg(args, "value")?).await?,
        ),
        "rename_channel" => {
            json(devices::rename_channel(core, text(args, "token")?, arg(args, "id")?, text(args, "name")?).await?)
        }
        "delete_channel" => json(devices::delete_channel(core, text(args, "token")?, arg(args, "id")?).await?),
        "generate_channels" => json(
            devices::generate_channels(
                core,
                text(args, "token")?,
                arg(args, "deviceId")?,
                arg(args, "first")?,
                arg(args, "count")?,
            )
            .await?,
        ),
        "list_groups" => json(devices::list_groups(core, text(args, "token")?).await?),
        "create_group" => json(devices::create_group(core, text(args, "token")?, arg(args, "input")?).await?),
        "update_group" => {
            json(devices::update_group(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "delete_group" => json(devices::delete_group(core, text(args, "token")?, arg(args, "id")?).await?),
        "test_connection" => json(devices::test_connection(core, text(args, "token")?, arg(args, "request")?).await?),
        "probe_device" => json(devices::probe_device(core, text(args, "token")?, arg(args, "deviceId")?).await?),
        "discover_devices" => json(devices::discover(core, text(args, "token")?).await?),
        "scan_network" => json(devices::scan_network(core, text(args, "token")?, text(args, "cidr")?).await?),
        "export_inventory" => json(devices::export_inventory(core, text(args, "token")?).await?),
        "import_inventory" => json(devices::import_inventory(core, text(args, "token")?, text(args, "text")?).await?),
        "import_vendor_devices" => {
            json(devices::import_vendor_devices(core, text(args, "token")?, arg(args, "request")?).await?)
        }
        "search_device_recordings" => json(
            device_playback::search_device_recordings(
                core,
                text(args, "token")?,
                arg(args, "channelId")?,
                text(args, "from")?,
                text(args, "to")?,
                arg::<Option<bool>>(args, "background")?.unwrap_or(false),
            )
            .await?,
        ),
        "recording_health" => json(recording_health::recording_health(core, text(args, "token")?).await?),
        "open_device_playback" => {
            json(device_playback::open_device_playback(core, text(args, "token")?, arg(args, "request")?).await?)
        }
        "export_device_clip" => {
            json(device_export::export_device_clip(core, text(args, "token")?, arg(args, "request")?).await?)
        }
        "list_device_exports" => json(device_export::list_device_exports(core, text(args, "token")?).await?),
        "cancel_device_export" => {
            json(device_export::cancel_device_export(core, text(args, "token")?, arg(args, "id")?).await?)
        }
        "sync_device_time" => json(timesync::sync_device_time(core, text(args, "token")?, arg(args, "ids")?).await?),
        "enable_device_ntp" => {
            json(timesync::enable_device_ntp(core, text(args, "token")?, arg(args, "request")?).await?)
        }

        // ---- live view -------------------------------------------------------
        "camera_tree" => json(live::camera_tree(core, text(args, "token")?).await?),
        "open_stream" => {
            json(live::open_stream(core, text(args, "token")?, arg(args, "channelId")?, arg(args, "profile")?).await?)
        }
        "retry_stream" => json(live::retry_stream(core, text(args, "token")?, arg(args, "channelId")?).await?),
        "stream_stats" => json(live::stream_stats(core, text(args, "token")?).await?),
        "list_layouts" => json(live::list_layouts(core, text(args, "token")?).await?),
        "save_layout" => {
            json(live::save_layout(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "delete_layout" => json(live::delete_layout(core, text(args, "token")?, arg(args, "id")?).await?),
        "reorder_layouts" => json(live::reorder_layouts(core, text(args, "token")?, arg(args, "ids")?).await?),
        "get_preference" => json(live::get_preference(core, text(args, "token")?, text(args, "key")?).await?),
        "set_preference" => {
            json(live::set_preference(core, text(args, "token")?, text(args, "key")?, text(args, "value")?).await?)
        }

        // ---- PTZ -------------------------------------------------------------
        "ptz_capabilities" => json(ptz::capabilities(core, text(args, "token")?, arg(args, "channelId")?).await?),
        "ptz_move" => json(
            ptz::move_continuous(
                core,
                text(args, "token")?,
                arg(args, "channelId")?,
                arg(args, "pan")?,
                arg(args, "tilt")?,
                arg(args, "zoom")?,
            )
            .await?,
        ),
        "ptz_stop" => json(ptz::stop(core, text(args, "token")?, arg(args, "channelId")?).await?),
        "ptz_presets" => json(ptz::presets(core, text(args, "token")?, arg(args, "channelId")?).await?),
        "ptz_goto_preset" => json(
            ptz::goto_preset(core, text(args, "token")?, arg(args, "channelId")?, text(args, "presetToken")?).await?,
        ),
        "ptz_set_preset" => {
            json(ptz::set_preset(core, text(args, "token")?, arg(args, "channelId")?, text(args, "name")?).await?)
        }
        "ptz_remove_preset" => json(
            ptz::remove_preset(core, text(args, "token")?, arg(args, "channelId")?, text(args, "presetToken")?).await?,
        ),
        "ptz_position" => json(ptz::position(core, text(args, "token")?, arg(args, "channelId")?).await?),
        "ptz_move_absolute" => json(
            ptz::move_absolute(
                core,
                text(args, "token")?,
                arg(args, "channelId")?,
                arg(args, "pan")?,
                arg(args, "tilt")?,
                arg(args, "zoom")?,
            )
            .await?,
        ),

        // ---- events ----------------------------------------------------------
        "list_events" => json(events::list_events(core, text(args, "token")?, arg(args, "filter")?).await?),
        "event_counts" => json(events::event_counts(core, text(args, "token")?).await?),
        "acknowledge_event" => json(events::acknowledge(core, text(args, "token")?, arg(args, "id")?).await?),
        "acknowledge_all_events" => json(
            events::acknowledge_matching(core, text(args, "token")?, arg(args, "upToId")?, arg(args, "filter")?)
                .await?,
        ),

        // ---- system ----------------------------------------------------------
        "dashboard" => json(system::dashboard(core, text(args, "token")?).await?),
        "diagnostics" => json(system::diagnostics(core, text(args, "token")?).await?),

        // ---- recording, storage and playback ---------------------------------
        "list_storage_locations" => json(recording::list_locations(core, text(args, "token")?).await?),
        "add_storage_location" => json(recording::add_location(core, text(args, "token")?, arg(args, "input")?).await?),
        "update_storage_location" => {
            json(recording::update_location(core, text(args, "token")?, arg(args, "id")?, arg(args, "input")?).await?)
        }
        "remove_storage_location" => {
            json(recording::remove_location(core, text(args, "token")?, arg(args, "id")?).await?)
        }
        "run_retention" => json(recording::run_retention(core, text(args, "token")?).await?),
        "recording_channels" => json(recording::recording_channels(core, text(args, "token")?).await?),
        "recording_status" => json(recording::recording_status(core, text(args, "token")?).await?),
        "start_recording" => json(
            recording::start_recording(core, text(args, "token")?, arg(args, "channelId")?, arg(args, "profile")?)
                .await?,
        ),
        "stop_recording" => json(recording::stop_recording(core, text(args, "token")?, arg(args, "channelId")?).await?),
        "set_recording_schedule" => json(
            recording::set_schedule(core, text(args, "token")?, arg(args, "channelId")?, arg(args, "input")?).await?,
        ),
        "search_recordings" => {
            json(recording::search_recordings(core, text(args, "token")?, arg(args, "query")?).await?)
        }
        "recording_index" => json(recording::recording_index(core, text(args, "token")?, arg(args, "id")?).await?),
        "read_recording" => {
            let bytes = recording::read_recording(
                core,
                text(args, "token")?,
                arg(args, "id")?,
                arg(args, "offset")?,
                arg(args, "length")?,
            )
            .await?;
            Ok(Reply::Bytes(bytes))
        }
        "export_recording" => json(recording::export_recording(core, text(args, "token")?, arg(args, "id")?).await?),
        "verify_recording" => json(recording::verify_recording(core, text(args, "token")?, arg(args, "id")?).await?),
        "delete_recordings" => json(recording::delete_recordings(core, text(args, "token")?, arg(args, "ids")?).await?),

        other => Err(AppError::Unsupported(format!("unknown command '{other}'"))),
    }
}

/// Serializes a command result into a JSON reply.
fn json<T: Serialize>(v: T) -> AppResult<Reply> {
    Ok(Reply::Json(serde_json::to_value(v).map_err(|e| AppError::internal(e.to_string()))?))
}

/// A required text argument, borrowed from `args`.
fn text<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| AppError::Invalid(format!("missing text argument '{key}'")))
}

/// A typed argument deserialized from `args[key]`. A missing key is `null`, so
/// an `Option<_>` becomes `None` and any other type reports a clear error. The
/// serde message is not included, because it can echo the value (a password).
fn arg<T: DeserializeOwned>(args: &Value, key: &str) -> AppResult<T> {
    let null = Value::Null;
    T::deserialize(args.get(key).unwrap_or(&null))
        .map_err(|_| AppError::Invalid(format!("argument '{key}' is missing or has the wrong type")))
}

/// An optional boolean argument; absent or non-boolean counts as `false`.
fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}
