//! Authorisation matrix for every Tauri command.
//!
//! Each command in `src/commands.rs` forwards to one function in `src/api`.
//! For every such function this file checks, through the public API:
//!
//! 1. a signed-in user whose role has NO permissions is refused with
//!    `AppError::Forbidden(<the permission the command needs>)`;
//! 2. for camera-scoped functions (`permit_channel`, or a recording/event
//!    lookup checked against the role's channels), a user holding every
//!    permission except `channels.all` but granted no cameras gets
//!    `AppError::NotFound(_)` (existence is hidden on purpose), and
//!    list-style functions leave the camera out;
//! 3. an empty or forged token gives `AppError::Unauthenticated`.
//!
//! `every_command_is_covered` parses `generate_handler![...]` so that a new
//! command without a row here fails the build's tests.
//!
//! No call in this file reaches the network: refused calls return before
//! any I/O, the only device is a disabled RTSP device on 192.0.2.0/24
//! (TEST-NET-1), and nothing is called as administrator that would contact
//! a device.

use std::path::PathBuf;
use std::sync::Arc;

use sentravue_lib::api::recording::{LocationInput, RecordingQuery, ScheduleInput};
use sentravue_lib::api::{admin, auth, device_export, device_playback, devices, events, live, ptz, recording, system};
use sentravue_lib::app::{AppPaths, Core};
use sentravue_lib::devices::model::{ChannelInput, DeviceInput, GroupInput};
use sentravue_lib::devices::repo;
use sentravue_lib::error::{AppError, AppResult};
use sentravue_lib::events::{EventFilter, NewEvent};
use sentravue_lib::security::permissions as p;
use sentravue_lib::security::session::SessionInfo;
use sentravue_lib::security::users::{self, RoleInput, UserInput};
use sentravue_lib::stream::types::StreamProfile;

const ADMIN_PW: &str = "authz-admin-password-1";
const USER_PW: &str = "authz-user-password-1";
const FORGED: &[&str] = &["", "forged-token", "0000000000000000", "' OR 1=1 --"];

// ---- command tables -------------------------------------------------------------

/// Commands gated by a permission, with the permission named in the
/// `Forbidden` error a user without any permission receives. Where a
/// function accepts either of two permissions, the one checked last (and
/// therefore named in the refusal) is listed; the comment gives both.
const GATED: &[(&str, &str)] = &[
    // administration
    ("list_users", p::USERS_MANAGE),
    ("create_user", p::USERS_MANAGE),
    ("update_user", p::USERS_MANAGE),
    ("delete_user", p::USERS_MANAGE),
    ("list_roles", p::USERS_MANAGE),
    ("create_role", p::USERS_MANAGE),
    ("update_role", p::USERS_MANAGE),
    ("delete_role", p::USERS_MANAGE),
    ("set_setting", p::SETTINGS_MANAGE),
    ("list_audit", p::AUDIT_VIEW),
    ("verify_audit", p::AUDIT_VIEW),
    ("list_backups", p::BACKUP_MANAGE),
    ("create_backup", p::BACKUP_MANAGE),
    ("stage_restore", p::BACKUP_MANAGE),
    ("cancel_restore", p::BACKUP_MANAGE),
    ("delete_backup", p::BACKUP_MANAGE),
    ("list_networks", p::DISCOVERY_RUN), // settings.manage or discovery.run
    ("add_network", p::SETTINGS_MANAGE),
    ("remove_network", p::SETTINGS_MANAGE),
    // devices
    ("list_devices", p::DEVICES_VIEW),
    ("create_device", p::DEVICES_MANAGE),
    ("update_device", p::DEVICES_MANAGE),
    ("delete_devices", p::DEVICES_MANAGE),
    ("set_devices_enabled", p::DEVICES_MANAGE),
    ("move_devices", p::DEVICES_MANAGE),
    ("move_channels", p::DEVICES_MANAGE),
    ("list_channels", p::DEVICES_VIEW),
    ("create_channel", p::DEVICES_MANAGE),
    ("update_channel", p::DEVICES_MANAGE),
    ("set_channel_ptz", p::DEVICES_MANAGE),
    ("delete_channel", p::DEVICES_MANAGE),
    ("generate_channels", p::DEVICES_MANAGE),
    ("list_groups", p::DEVICES_VIEW), // live.view or devices.view
    ("create_group", p::DEVICES_MANAGE),
    ("update_group", p::DEVICES_MANAGE),
    ("delete_group", p::DEVICES_MANAGE),
    ("test_connection", p::DEVICES_MANAGE),
    ("probe_device", p::DEVICES_MANAGE),
    ("discover_devices", p::DISCOVERY_RUN),
    ("scan_network", p::DISCOVERY_RUN),
    ("export_inventory", p::DEVICES_MANAGE),
    ("import_inventory", p::DEVICES_MANAGE),
    ("import_vendor_devices", p::DEVICES_MANAGE),
    ("sync_device_time", p::DEVICES_MANAGE),
    ("enable_device_ntp", p::DEVICES_MANAGE),
    // recorder playback and export
    ("search_device_recordings", p::PLAYBACK_VIEW),
    ("open_device_playback", p::PLAYBACK_VIEW),
    ("export_device_clip", p::EXPORT_VIDEO),
    ("list_device_exports", p::EXPORT_VIDEO),
    ("cancel_device_export", p::EXPORT_VIDEO),
    ("reveal_device_export", p::EXPORT_VIDEO),
    ("save_snapshot", p::EXPORT_VIDEO),
    ("rename_channel", p::DEVICES_MANAGE),
    ("recording_health", p::PLAYBACK_VIEW), // live.view or playback.view
    // live view
    ("camera_tree", p::LIVE_VIEW),
    ("open_stream", p::LIVE_VIEW),
    ("retry_stream", p::LIVE_VIEW),
    ("stream_stats", p::LIVE_VIEW),
    ("list_layouts", p::LIVE_VIEW),
    ("save_layout", p::LIVE_VIEW),
    ("delete_layout", p::LIVE_VIEW),
    ("reorder_layouts", p::LIVE_VIEW),
    // PTZ
    ("ptz_capabilities", p::PTZ_CONTROL),
    ("ptz_move", p::PTZ_CONTROL),
    ("ptz_stop", p::PTZ_CONTROL),
    ("ptz_presets", p::PTZ_CONTROL),
    ("ptz_goto_preset", p::PTZ_CONTROL),
    ("ptz_set_preset", p::PTZ_CONTROL),
    ("ptz_remove_preset", p::PTZ_CONTROL),
    ("ptz_position", p::PTZ_CONTROL),
    ("ptz_move_absolute", p::PTZ_CONTROL),
    // events
    ("list_events", p::EVENTS_VIEW),
    ("event_counts", p::EVENTS_VIEW),
    ("acknowledge_event", p::EVENTS_ACK),
    ("acknowledge_all_events", p::EVENTS_ACK),
    // system
    ("diagnostics", p::SETTINGS_MANAGE),
    // recording, storage and playback
    ("list_storage_locations", p::STORAGE_MANAGE), // recording.manage or storage.manage
    ("add_storage_location", p::STORAGE_MANAGE),
    ("update_storage_location", p::STORAGE_MANAGE),
    ("remove_storage_location", p::STORAGE_MANAGE),
    ("run_retention", p::STORAGE_MANAGE),
    ("recording_channels", p::PLAYBACK_VIEW), // recording.manage or playback.view
    ("recording_status", p::RECORDING_MANAGE),
    ("start_recording", p::RECORDING_MANAGE),
    ("stop_recording", p::RECORDING_MANAGE),
    ("set_recording_schedule", p::RECORDING_MANAGE),
    ("search_recordings", p::PLAYBACK_VIEW),
    ("recording_index", p::PLAYBACK_VIEW),
    ("read_recording", p::PLAYBACK_VIEW),
    ("export_recording", p::EXPORT_VIDEO),
    ("verify_recording", p::RECORDING_MANAGE),
    ("delete_recordings", p::RECORDING_MANAGE),
];

/// Session-only by design: any signed-in user may call these (they act on
/// the caller's own session, account or preferences, or return data that
/// is safe for everyone). Checked only for `Unauthenticated` with a forged
/// token.
const SESSION_ONLY: &[(&str, &str)] = &[
    ("session_info", "own session; works while locked so the lock screen can show the user"),
    ("lock_session", "locks the caller's own session"),
    ("unlock_session", "unlocks the caller's own session with their password"),
    ("change_password", "changes the caller's own password (current password required)"),
    ("list_permissions", "static permission catalogue"),
    ("get_settings", "every signed-in user reads settings (theme, stream preferences)"),
    ("file_folders", "where snapshots and clips are saved on this computer; no camera data"),
    ("open_folder", "opens this computer's own snapshot or clip folder; never a path from the caller"),
    ("get_preference", "the caller's own UI preference"),
    ("set_preference", "the caller's own UI preference"),
    ("dashboard", "any signed-in user; content is restricted to the caller's scope"),
    ("decoder_capability", "says nothing about cameras"),
];

/// Unauthenticated by design: no token parameter at all, or a token whose
/// absence is not an error.
const UNAUTHENTICATED_BY_DESIGN: &[(&str, &str)] = &[
    ("app_status", "shown before sign-in"),
    ("setup_admin", "creates the first administrator; refused once one exists"),
    ("login", "sign-in"),
    ("auto_login", "opt-in automatic sign-in with a DPAPI-protected secret"),
    (
        "request_password_reset",
        "forgotten password: starts the reset elevated; the Windows administrator prompt is the check",
    ),
    ("logout", "idempotent: an unknown token is a successful no-op"),
    ("confirm_close", "closes the window after the user confirms; anyone at the desk can press X anyway"),
];

/// How a camera-scoped function answers a user who holds its permission
/// but not access to the camera.
#[derive(Clone, Copy, Debug)]
enum OutOfScope {
    NotFound,
    Forbidden(&'static str),
}

/// Functions that refuse an out-of-scope camera, recording or event.
const SCOPED: &[(&str, OutOfScope)] = &[
    ("open_stream", OutOfScope::NotFound),
    ("retry_stream", OutOfScope::NotFound),
    ("ptz_capabilities", OutOfScope::NotFound),
    ("ptz_move", OutOfScope::NotFound),
    ("ptz_stop", OutOfScope::NotFound),
    ("ptz_presets", OutOfScope::NotFound),
    ("ptz_goto_preset", OutOfScope::NotFound),
    ("ptz_set_preset", OutOfScope::NotFound),
    ("ptz_remove_preset", OutOfScope::NotFound),
    ("ptz_position", OutOfScope::NotFound),
    ("ptz_move_absolute", OutOfScope::NotFound),
    ("search_device_recordings", OutOfScope::NotFound),
    ("open_device_playback", OutOfScope::NotFound),
    ("export_device_clip", OutOfScope::NotFound),
    ("start_recording", OutOfScope::NotFound),
    ("stop_recording", OutOfScope::NotFound),
    ("set_recording_schedule", OutOfScope::NotFound),
    ("recording_index", OutOfScope::NotFound),
    ("read_recording", OutOfScope::NotFound),
    ("export_recording", OutOfScope::NotFound),
    ("verify_recording", OutOfScope::NotFound),
    ("delete_recordings", OutOfScope::NotFound),
    ("acknowledge_event", OutOfScope::NotFound),
    // Bulk acknowledgement covers every camera, so it needs channels.all.
    ("acknowledge_all_events", OutOfScope::Forbidden(p::CHANNELS_ALL)),
];

// ---- fixture --------------------------------------------------------------------

struct Fx {
    core: Arc<Core>,
    dir: PathBuf,
    admin: SessionInfo,
    /// Signed in; role has no permissions and no cameras.
    nobody: SessionInfo,
    nobody_role: i64,
    /// Signed in; role has every permission except `channels.all`, no cameras.
    scoped: SessionInfo,
    /// Same permissions as `scoped`, granted the fixture camera.
    granted: SessionInfo,
    device_id: i64,
    channel_id: i64,
    group_id: i64,
    recording_id: i64,
    event_id: i64,
    shared_layout_id: i64,
    _tmp: tempfile::TempDir,
}

fn every_permission_but_channels_all() -> Vec<String> {
    p::ALL.iter().map(|i| i.name).filter(|n| *n != p::CHANNELS_ALL).map(String::from).collect()
}

async fn user(core: &Core, name: &str, permissions: Vec<String>, channels: Vec<i64>) -> (SessionInfo, i64) {
    let role = users::create_role(
        &core.db,
        &RoleInput {
            name: format!("role-{name}"),
            description: String::new(),
            permissions,
            channel_ids: channels,
            group_ids: vec![],
        },
    )
    .await
    .unwrap();
    users::create_user(
        &core.db,
        &UserInput {
            username: name.into(),
            display_name: name.into(),
            role_id: role,
            password: Some(USER_PW.into()),
            is_active: true,
            must_change_password: false,
        },
    )
    .await
    .unwrap();
    (auth::login(core, name, USER_PW).await.unwrap(), role)
}

fn device_input(host: &str) -> DeviceInput {
    DeviceInput {
        name: format!("Test NVR {host}"),
        kind: "nvr".into(),
        driver: "rtsp".into(),
        host: host.into(),
        http_port: 80,
        rtsp_port: 554,
        use_https: false,
        username: "admin".into(),
        password: Some("device-secret-1".into()),
        rtsp_transport: "tcp".into(),
        group_id: None,
        // Disabled, so background supervision leaves it alone.
        enabled: false,
        notes: String::new(),
        manufacturer: String::new(),
        model: String::new(),
    }
}

fn channel_input(n: i64) -> ChannelInput {
    ChannelInput {
        channel_number: n,
        name: format!("Camera {n}"),
        enabled: true,
        main_stream_url: format!("rtsp://192.0.2.10:554/ch{n}"),
        ..Default::default()
    }
}

fn group_input(name: &str) -> GroupInput {
    GroupInput { name: name.into(), parent_id: None, kind: "building".into(), sort_order: 0 }
}

fn layout_input(shared: bool, channel: Option<i64>) -> live::LayoutInput {
    live::LayoutInput {
        name: if shared { "Wall".into() } else { "Mine".into() },
        rows: 2,
        cols: 2,
        tiles: vec![live::Tile { index: 0, channel_id: channel }],
        is_favorite: false,
        is_shared: shared,
    }
}

async fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let db = sentravue_lib::db::open_in_memory().await.unwrap();
    let core = Core::start_with_db(db, AppPaths::new(&dir)).await.unwrap();
    let admin = auth::setup_admin(&core, "admin", "Admin", ADMIN_PW).await.unwrap();

    let group_id = repo::create_group(&core.db, group_input("Block A")).await.unwrap().id;
    let device_id = repo::create_device(&core.db, device_input("192.0.2.10")).await.unwrap().id;
    let channel_id = repo::create_channel(&core.db, device_id, channel_input(1)).await.unwrap().id;

    // A finished recording of the camera (the file need not exist: every
    // refusal happens before the file is opened).
    let recording_id = sqlx::query(
        "INSERT INTO recordings (channel_id, file_path, started_at, ended_at, trigger, codec, size_bytes, frame_count, sha256, status) \
         VALUES (?, ?, '2026-11-16T10:00:00.000Z', '2026-11-16T10:02:00.000Z', 'manual', 'avc1.42C01F', 10, 1, '00', 'complete')",
    )
    .bind(channel_id)
    .bind(dir.join("rec-authz.mp4").to_string_lossy().to_string())
    .execute(&core.db)
    .await
    .unwrap()
    .last_insert_rowid();

    // An unacknowledged event of the camera.
    let event_id = core
        .events
        .record(NewEvent {
            // Motion is off by default (Settings > Alerts) and hidden from lists;
            // a device event is always kept.
            kind: sentravue_lib::events::kind::DEVICE_EVENT,
            severity: "critical",
            source: "system",
            device_id: Some(device_id),
            channel_id: Some(channel_id),
            message: "motion on Camera 1".into(),
            details: serde_json::json!({}),
        })
        .await
        .unwrap()
        .id;

    // A shared layout showing the camera.
    let shared_layout_id =
        live::save_layout(&core, &admin.token, None, layout_input(true, Some(channel_id))).await.unwrap();

    let (nobody, nobody_role) = user(&core, "nobody", vec![], vec![]).await;
    let (scoped, _) = user(&core, "scoped", every_permission_but_channels_all(), vec![]).await;
    let (granted, _) = user(&core, "granted", every_permission_but_channels_all(), vec![channel_id]).await;

    Fx {
        core,
        dir,
        admin,
        nobody,
        nobody_role,
        scoped,
        granted,
        device_id,
        channel_id,
        group_id,
        recording_id,
        event_id,
        shared_layout_id,
        _tmp: tmp,
    }
}

fn ok<T>(r: AppResult<T>) -> AppResult<()> {
    r.map(|_| ())
}

/// Calls the API function behind command `cmd` with plausible arguments
/// that point at the fixture's camera, recording, event and so on.
async fn call(fx: &Fx, cmd: &str, t: &str) -> AppResult<()> {
    let c: &Core = &fx.core;
    let (dev, ch, rec, ev) = (fx.device_id, fx.channel_id, fx.recording_id, fx.event_id);
    let new_user = || UserInput {
        username: "intruder".into(),
        display_name: String::new(),
        role_id: fx.nobody_role,
        password: Some("intruder-password-1".into()),
        is_active: true,
        must_change_password: false,
    };
    let new_role = || RoleInput {
        name: "intruders".into(),
        description: String::new(),
        permissions: vec![p::USERS_MANAGE.into()],
        channel_ids: vec![],
        group_ids: vec![],
    };
    let location = || LocationInput {
        name: "Disk".into(),
        path: fx.dir.join("cctv").display().to_string(),
        min_free_gb: 1,
        retention_days: 30,
        enabled: true,
    };
    match cmd {
        // ---- authentication (session-only) ----
        "session_info" => ok(auth::session_info(c, t)),
        "lock_session" => ok(auth::lock(c, t).await),
        "unlock_session" => ok(auth::unlock(c, t, USER_PW).await),
        "change_password" => ok(auth::change_password(c, t, USER_PW, "changed-password-2").await),
        // ---- administration ----
        "list_users" => ok(admin::list_users(c, t).await),
        "create_user" => ok(admin::create_user(c, t, new_user()).await),
        "update_user" => ok(admin::update_user(c, t, fx.nobody.user_id, new_user()).await),
        "delete_user" => ok(admin::delete_user(c, t, fx.nobody.user_id).await),
        "list_roles" => ok(admin::list_roles(c, t).await),
        "list_permissions" => ok(admin::list_permissions(c, t)),
        "create_role" => ok(admin::create_role(c, t, new_role()).await),
        "update_role" => ok(admin::update_role(c, t, fx.nobody_role, new_role()).await),
        "delete_role" => ok(admin::delete_role(c, t, fx.nobody_role).await),
        "get_settings" => ok(admin::get_settings(c, t).await),
        "set_setting" => ok(admin::set_setting(c, t, sentravue_lib::settings::MAX_VIEWERS, "8").await),
        "list_audit" => ok(admin::list_audit(c, t, admin::AuditQuery::default()).await),
        "verify_audit" => ok(admin::verify_audit(c, t).await),
        "list_backups" => ok(admin::list_backups(c, t).await),
        "create_backup" => ok(admin::create_backup(c, t).await),
        "stage_restore" => ok(admin::stage_restore(c, t, "sentravue-20260101-000000.db", USER_PW).await),
        "cancel_restore" => ok(admin::cancel_restore(c, t).await),
        "delete_backup" => ok(admin::delete_backup(c, t, "sentravue-20260101-000000.db").await),
        "list_networks" => ok(admin::list_networks(c, t).await),
        "add_network" => ok(admin::add_network(c, t, "192.168.50.0/24", "lab").await),
        "remove_network" => ok(admin::remove_network(c, t, 1).await),
        // ---- devices ----
        "list_devices" => ok(devices::list_devices(c, t).await),
        "create_device" => ok(devices::create_device(c, t, device_input("192.0.2.11")).await),
        "update_device" => ok(devices::update_device(c, t, dev, device_input("192.0.2.10")).await),
        "delete_devices" => ok(devices::delete_devices(c, t, vec![dev]).await),
        "set_devices_enabled" => ok(devices::set_devices_enabled(c, t, vec![dev], true).await),
        "move_devices" => ok(devices::move_devices(c, t, vec![dev], Some(fx.group_id)).await),
        "move_channels" => ok(devices::move_channels(c, t, vec![ch], Some(fx.group_id)).await),
        "list_channels" => ok(devices::list_channels(c, t, None).await),
        "create_channel" => ok(devices::create_channel(c, t, dev, channel_input(9)).await),
        "update_channel" => ok(devices::update_channel(c, t, ch, channel_input(1)).await),
        "set_channel_ptz" => ok(devices::set_channel_ptz(c, t, ch, Some(true)).await),
        "delete_channel" => ok(devices::delete_channel(c, t, ch).await),
        "generate_channels" => ok(devices::generate_channels(c, t, dev, 1, 4).await),
        "list_groups" => ok(devices::list_groups(c, t).await),
        "create_group" => ok(devices::create_group(c, t, group_input("Hostel")).await),
        "update_group" => ok(devices::update_group(c, t, fx.group_id, group_input("Block B")).await),
        "delete_group" => ok(devices::delete_group(c, t, fx.group_id).await),
        "test_connection" => ok(devices::test_connection(
            c,
            t,
            devices::TestRequest {
                device_id: Some(dev),
                driver: "rtsp".into(),
                host: "192.0.2.10".into(),
                http_port: 80,
                rtsp_port: 554,
                use_https: false,
                username: "admin".into(),
                password: None,
            },
        )
        .await),
        "probe_device" => ok(devices::probe_device(c, t, dev).await),
        "discover_devices" => ok(devices::discover(c, t).await),
        "scan_network" => ok(devices::scan_network(c, t, "192.168.50.0/24").await),
        "export_inventory" => ok(devices::export_inventory(c, t).await),
        "import_inventory" => ok(devices::import_inventory(c, t, "{}").await),
        "import_vendor_devices" => ok(devices::import_vendor_devices(
            c,
            t,
            devices::VendorImportRequest {
                text: String::new(),
                password: None,
                candidates: vec![],
                passwords: Default::default(),
                username: None,
                group_id: None,
            },
        )
        .await),
        "sync_device_time" => ok(sentravue_lib::api::timesync::sync_device_time(c, t, vec![dev]).await),
        "enable_device_ntp" => ok(sentravue_lib::api::timesync::enable_device_ntp(
            c,
            t,
            sentravue_lib::api::timesync::NtpRequest {
                ids: vec![dev],
                server: "192.0.2.1".into(),
                interval_minutes: None,
            },
        )
        .await),
        // ---- recorder playback and export ----
        "search_device_recordings" => {
            ok(device_playback::search_device_recordings(c, t, ch, "2026-11-16T08:00:00", "2026-11-16T09:00:00", false)
                .await)
        }
        "open_device_playback" => ok(device_playback::open_device_playback(
            c,
            t,
            device_playback::PlaybackRequest {
                channel_id: ch,
                profile: StreamProfile::Main,
                start: "2026-11-16T08:00:00".into(),
                end: None,
                speed: None,
            },
        )
        .await),
        "export_device_clip" => ok(device_export::export_device_clip(
            c,
            t,
            device_export::ExportRequest {
                channel_id: ch,
                profile: StreamProfile::Main,
                start: "2026-11-16T08:00:00".into(),
                end: "2026-11-16T08:05:00".into(),
                speed: None,
                path: None,
            },
        )
        .await),
        "list_device_exports" => ok(device_export::list_device_exports(c, t).await),
        "cancel_device_export" => ok(device_export::cancel_device_export(c, t, 1).await),
        // No job 1 exists: past the permission check this is "not found", so no Explorer window opens.
        "reveal_device_export" => ok(device_export::reveal_device_export(c, t, 1).await),
        "save_snapshot" => ok(sentravue_lib::api::files::save_snapshot(c, t, "test.jpg", "/9j/2w==").await),
        "file_folders" => ok(sentravue_lib::api::files::folders(c, t).await),
        // An unknown folder name: past the session check this is refused, so no Explorer window opens.
        "open_folder" => ok(sentravue_lib::api::files::open_folder(c, t, "neither").await),
        // Same name as before; the fixture's RTSP device is renamed in Sentravue only (no network).
        "rename_channel" => ok(devices::rename_channel(c, t, ch, "Camera 1").await),
        "recording_health" => ok(sentravue_lib::api::recording_health::recording_health(c, t).await),
        "decoder_capability" => ok(system::decoder_capability(c, t).await),
        // ---- live view ----
        "camera_tree" => ok(live::camera_tree(c, t).await),
        "open_stream" => ok(live::open_stream(c, t, ch, StreamProfile::Sub).await),
        "retry_stream" => ok(live::retry_stream(c, t, ch).await),
        "stream_stats" => ok(live::stream_stats(c, t).await),
        "list_layouts" => ok(live::list_layouts(c, t).await),
        "save_layout" => ok(live::save_layout(c, t, None, layout_input(false, Some(ch))).await),
        "delete_layout" => ok(live::delete_layout(c, t, fx.shared_layout_id).await),
        "reorder_layouts" => ok(live::reorder_layouts(c, t, vec![fx.shared_layout_id]).await),
        "get_preference" => ok(live::get_preference(c, t, "live.working_layout").await),
        "set_preference" => ok(live::set_preference(c, t, "live.working_layout", "{}").await),
        // ---- PTZ ----
        "ptz_capabilities" => ok(ptz::capabilities(c, t, ch).await),
        "ptz_move" => ok(ptz::move_continuous(c, t, ch, 0.5, 0.0, 0.0).await),
        "ptz_stop" => ok(ptz::stop(c, t, ch).await),
        "ptz_presets" => ok(ptz::presets(c, t, ch).await),
        "ptz_goto_preset" => ok(ptz::goto_preset(c, t, ch, "1").await),
        "ptz_set_preset" => ok(ptz::set_preset(c, t, ch, "Gate").await),
        "ptz_remove_preset" => ok(ptz::remove_preset(c, t, ch, "1").await),
        "ptz_position" => ok(ptz::position(c, t, ch).await),
        "ptz_move_absolute" => ok(ptz::move_absolute(c, t, ch, 1.0, 2.0, 3.0).await),
        // ---- events ----
        "list_events" => ok(events::list_events(c, t, EventFilter::default()).await),
        "event_counts" => ok(events::event_counts(c, t).await),
        "acknowledge_event" => ok(events::acknowledge(c, t, ev).await),
        "acknowledge_all_events" => ok(events::acknowledge_all(c, t, ev).await),
        // ---- system ----
        "dashboard" => ok(system::dashboard(c, t).await),
        "diagnostics" => ok(system::diagnostics(c, t).await),
        // ---- recording, storage and playback ----
        "list_storage_locations" => ok(recording::list_locations(c, t).await),
        "add_storage_location" => ok(recording::add_location(c, t, location()).await),
        "update_storage_location" => ok(recording::update_location(c, t, 1, location()).await),
        "remove_storage_location" => ok(recording::remove_location(c, t, 1).await),
        "run_retention" => ok(recording::run_retention(c, t).await),
        "recording_channels" => ok(recording::recording_channels(c, t).await),
        "recording_status" => ok(recording::recording_status(c, t).await),
        "start_recording" => ok(recording::start_recording(c, t, ch, StreamProfile::Main).await),
        "stop_recording" => ok(recording::stop_recording(c, t, ch).await),
        "set_recording_schedule" => ok(recording::set_schedule(
            c,
            t,
            ch,
            ScheduleInput { mode: "none".into(), profile: StreamProfile::Main, weekly: vec![] },
        )
        .await),
        "search_recordings" => ok(recording::search_recordings(c, t, RecordingQuery::default()).await),
        "recording_index" => ok(recording::recording_index(c, t, rec).await),
        "read_recording" => ok(recording::read_recording(c, t, rec, 0, 16).await),
        "export_recording" => ok(recording::export_recording(c, t, rec).await),
        "verify_recording" => ok(recording::verify_recording(c, t, rec).await),
        "delete_recordings" => ok(recording::delete_recordings(c, t, vec![rec]).await),
        other => panic!("no dispatcher row for command {other:?}; add one to tests/authorization.rs"),
    }
}

fn describe(r: &AppResult<()>) -> String {
    match r {
        Ok(()) => "Ok(())".into(),
        Err(e) => format!("Err({e:?})"),
    }
}

// ---- structure ------------------------------------------------------------------

/// Command names registered in `generate_handler![...]`.
fn registered_commands() -> Vec<String> {
    let src = include_str!("../src/commands.rs");
    let start =
        src.find("generate_handler![").expect("commands.rs has a generate_handler! list") + "generate_handler![".len();
    let end = start + src[start..].find(']').expect("generate_handler! list is closed");
    src[start..end].split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

#[test]
fn every_command_is_covered() {
    let registered = registered_commands();
    assert!(registered.len() > 50, "parsed only {} commands; is the parser out of date?", registered.len());
    let mut documented: Vec<&str> = GATED
        .iter()
        .map(|(c, _)| *c)
        .chain(SESSION_ONLY.iter().map(|(c, _)| *c))
        .chain(UNAUTHENTICATED_BY_DESIGN.iter().map(|(c, _)| *c))
        .collect();
    let missing: Vec<&String> = registered.iter().filter(|c| !documented.contains(&c.as_str())).collect();
    assert!(
        missing.is_empty(),
        "commands without an authorisation row in tests/authorization.rs (add them to GATED, SESSION_ONLY \
         or UNAUTHENTICATED_BY_DESIGN, and to the dispatcher): {missing:?}"
    );
    let stale: Vec<&&str> = documented.iter().filter(|c| !registered.iter().any(|r| r == **c)).collect();
    assert!(stale.is_empty(), "rows for commands that are no longer registered: {stale:?}");
    let before = documented.len();
    documented.sort_unstable();
    documented.dedup();
    assert_eq!(before, documented.len(), "a command is listed twice");
    for (cmd, _) in SCOPED {
        assert!(GATED.iter().any(|(g, _)| g == cmd), "{cmd} is scoped but not in GATED");
    }
}

// ---- refusals -------------------------------------------------------------------

#[tokio::test]
async fn user_without_permission_is_refused_by_every_gated_function() {
    let fx = fixture().await;
    let mut failures = Vec::new();
    for (cmd, permission) in GATED {
        let r = call(&fx, cmd, &fx.nobody.token).await;
        match &r {
            Err(AppError::Forbidden(named)) if named == permission => {}
            _ => failures.push(format!("{cmd}: expected Forbidden({permission}), got {}", describe(&r))),
        }
    }
    assert!(failures.is_empty(), "functions not refusing a user without permission:\n{}", failures.join("\n"));
    // Each refusal is written to the audit log.
    let denied = admin::list_audit(
        &fx.core,
        &fx.admin.token,
        admin::AuditQuery { action_prefix: Some("access.denied".into()), limit: Some(1000), ..Default::default() },
    )
    .await
    .unwrap();
    assert!(denied.iter().filter(|r| r.username == "nobody").count() >= GATED.len(), "refusals are audited");
}

#[tokio::test]
async fn out_of_scope_camera_is_refused_as_if_missing() {
    let fx = fixture().await;
    let mut failures = Vec::new();
    for (cmd, expected) in SCOPED {
        let r = call(&fx, cmd, &fx.scoped.token).await;
        let good = match (expected, &r) {
            (OutOfScope::NotFound, Err(AppError::NotFound(_))) => true,
            (OutOfScope::Forbidden(perm), Err(AppError::Forbidden(named))) => named == perm,
            _ => false,
        };
        if !good {
            failures.push(format!("{cmd}: expected {expected:?}, got {}", describe(&r)));
        }
    }
    assert!(failures.is_empty(), "camera-scoped functions not hiding an out-of-scope camera:\n{}", failures.join("\n"));
}

/// Control for the test above: the same permissions with the camera
/// granted get past the scope check (calls chosen so that nothing contacts
/// a device).
#[tokio::test]
async fn granted_camera_passes_the_scope_check() {
    let fx = fixture().await;
    let t = &fx.granted.token;
    let c = &*fx.core;
    assert!(live::open_stream(c, t, fx.channel_id, StreamProfile::Sub).await.is_ok(), "ticket only, no connection");
    // Past the scope check, the missing file is reported.
    assert!(matches!(recording::recording_index(c, t, fx.recording_id).await, Err(AppError::Storage(_))));
    assert!(matches!(recording::read_recording(c, t, fx.recording_id, 0, 16).await, Err(AppError::Storage(_))));
    // An RTSP channel has no PTZ: past the scope check, capabilities are all off.
    let caps = ptz::capabilities(c, t, fx.channel_id).await.unwrap();
    assert!(!caps.pan_tilt && !caps.zoom && !caps.presets);
    assert!(events::acknowledge(c, t, fx.event_id).await.is_ok());
}

#[tokio::test]
async fn list_functions_leave_out_the_out_of_scope_camera() {
    let fx = fixture().await;
    let c = &*fx.core;
    let (ch, dev) = (fx.channel_id, fx.device_id);
    sqlx::query(
        "INSERT INTO recording_schedules (channel_id, mode, profile, weekly, enabled, created_at) \
         VALUES (?, 'scheduled', 'main', '[]', 1, '2026-11-16T00:00:00.000Z')",
    )
    .bind(ch)
    .execute(&c.db)
    .await
    .unwrap();

    for (who, t, sees) in
        [("admin", &fx.admin.token, true), ("granted", &fx.granted.token, true), ("scoped", &fx.scoped.token, false)]
    {
        let tree = live::camera_tree(c, t).await.unwrap();
        assert_eq!(tree.channels.iter().any(|x| x.id == ch), sees, "camera_tree channels for {who}");
        assert_eq!(tree.devices.iter().any(|x| x.id == dev), sees, "camera_tree devices for {who}");

        let chans = recording::recording_channels(c, t).await.unwrap();
        assert_eq!(chans.iter().any(|x| x.id == ch), sees, "recording_channels for {who}");

        let all = recording::search_recordings(c, t, RecordingQuery::default()).await.unwrap();
        assert_eq!(all.iter().any(|r| r.id == fx.recording_id), sees, "search_recordings for {who}");
        let named = recording::search_recordings(c, t, RecordingQuery { channel_ids: vec![ch], ..Default::default() })
            .await
            .unwrap();
        assert_eq!(!named.is_empty(), sees, "search_recordings naming the camera for {who}");

        let evs = events::list_events(c, t, EventFilter::default()).await.unwrap();
        assert_eq!(evs.iter().any(|e| e.id == fx.event_id), sees, "list_events for {who}");

        let layouts = live::list_layouts(c, t).await.unwrap();
        let wall = layouts.iter().find(|l| l.id == fx.shared_layout_id).expect("shared layout is listed");
        assert_eq!(wall.tiles[0].channel_id == Some(ch), sees, "list_layouts tile for {who}");

        let status = recording::recording_status(c, t).await.unwrap();
        assert_eq!(status.schedules.iter().any(|s| s.channel_id == ch), sees, "recording_status for {who}");

        let stats = live::stream_stats(c, t).await.unwrap();
        if !sees {
            assert!(stats.streams.iter().all(|s| s.channel_id != ch), "stream_stats for {who}");
        }

        let dash = system::dashboard(c, t).await.unwrap();
        assert_eq!(dash.recent_events.iter().any(|e| e.id == fx.event_id), sees, "dashboard events for {who}");
        if !sees {
            assert_eq!(dash.channels.total, 0, "dashboard channel count for {who}");
            assert!(dash.events.is_none() && dash.storage.is_empty(), "dashboard global sections for {who}");
        }
    }
}

/// `recording_health` reports only enabled Dahua/Hikvision recorders, so
/// this test registers one. It stays enabled only for the few milliseconds
/// the assertions take (the device supervisor's first pass starts 3 s after
/// start-up and the health check's after 60 s), and its address is in
/// TEST-NET-1, so nothing is contacted.
#[tokio::test]
async fn recording_health_leaves_out_the_out_of_scope_camera() {
    let fx = fixture().await;
    let c = &*fx.core;
    let mut input = device_input("192.0.2.20");
    input.driver = "hikvision".into();
    input.enabled = true;
    let hik = repo::create_device(&c.db, input).await.unwrap();
    let cam = repo::create_channel(&c.db, hik.id, channel_input(1)).await.unwrap().id;
    let (hik_viewer, _) = user(c, "hik-viewer", vec![p::LIVE_VIEW.into()], vec![cam]).await;

    let health =
        |t: String| async move { sentravue_lib::api::recording_health::recording_health(c, &t).await.unwrap() };
    let sees = |r: &sentravue_lib::recording_health::HealthReport| {
        r.devices.iter().any(|d| d.device_id == hik.id && d.channels.iter().any(|ch| ch.channel_id == cam))
    };
    let admin = health(fx.admin.token.clone()).await;
    let viewer = health(hik_viewer.token.clone()).await;
    let scoped = health(fx.scoped.token.clone()).await;
    repo::set_devices_enabled(&c.db, &[hik.id], false).await.unwrap();

    assert!(sees(&admin), "administrator sees the recorder's camera");
    assert!(sees(&viewer), "a user granted the camera sees it");
    assert!(!sees(&scoped), "a user granted no cameras does not see it");
    assert!(scoped.devices.iter().all(|d| d.device_id != hik.id), "nor the recorder itself");
}

#[tokio::test]
async fn forged_or_empty_token_is_unauthenticated_everywhere() {
    let fx = fixture().await;
    let mut failures = Vec::new();
    let commands = GATED.iter().map(|(c, _)| *c).chain(SESSION_ONLY.iter().map(|(c, _)| *c));
    for cmd in commands {
        for token in FORGED {
            let r = call(&fx, cmd, token).await;
            if !matches!(r, Err(AppError::Unauthenticated)) {
                failures.push(format!("{cmd} with token {token:?}: expected Unauthenticated, got {}", describe(&r)));
            }
        }
    }
    assert!(failures.is_empty(), "functions accepting a forged token:\n{}", failures.join("\n"));
}

/// The commands without a token behave as documented in
/// `UNAUTHENTICATED_BY_DESIGN`.
#[tokio::test]
async fn unauthenticated_commands_behave_as_documented() {
    let fx = fixture().await;
    let c = &*fx.core;
    assert!(!auth::app_status(c).await.unwrap().needs_setup);
    assert!(auth::setup_admin(c, "second-admin", "", "second-admin-password-1").await.is_err(), "setup runs once");
    assert!(matches!(auth::login(c, "admin", "wrong-password").await, Err(AppError::BadCredentials)));
    assert!(auth::auto_login(c).await.unwrap().is_none(), "no automatic sign-in was enabled");
    // An invalid user name is refused before any Windows prompt.
    assert!(matches!(auth::request_password_reset(c, "x").await, Err(AppError::Invalid(_))));
    for token in FORGED {
        assert!(auth::logout(c, token).await.is_ok(), "logout of an unknown token is a no-op");
    }
    assert!(auth::session_info(c, &fx.admin.token).is_ok(), "a forged logout ends no real session");
}

// ---- findings (kept failing on purpose; see the ignore reason) --------------------

#[tokio::test]

async fn finding_authz_01_delete_devices_with_no_ids_skips_all_checks() {
    let fx = fixture().await;
    let forged = devices::delete_devices(&fx.core, "forged-token", vec![]).await;
    assert!(matches!(forged, Err(AppError::Unauthenticated)), "forged token: {forged:?}");
    let nobody = devices::delete_devices(&fx.core, &fx.nobody.token, vec![]).await;
    assert!(matches!(nobody, Err(AppError::Forbidden(_))), "no permission: {nobody:?}");
}

#[tokio::test]

async fn finding_authz_02_delete_recordings_with_no_ids_skips_the_permission_check() {
    let fx = fixture().await;
    let r = recording::delete_recordings(&fx.core, &fx.nobody.token, vec![]).await;
    assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
}

#[tokio::test]

async fn finding_authz_03_event_counts_ignore_channel_scope() {
    let fx = fixture().await;
    let all = events::event_counts(&fx.core, &fx.admin.token).await.unwrap();
    assert!(all.unacknowledged >= 1, "fixture has an unacknowledged event");
    let scoped = events::event_counts(&fx.core, &fx.scoped.token).await.unwrap();
    assert_eq!(scoped.unacknowledged, 0, "a user granted no cameras must not count their events");
}
