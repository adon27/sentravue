//! Tauri command layer. Each command forwards to the permission-checked
//! function in `api`; no logic lives here.

use tauri::State;

use crate::api::{admin, auth, devices, events, live, ptz, recording, system};
use crate::backend::Backend;
use crate::devices::model::{Channel, ChannelInput, Device, DeviceGroup, DeviceInput, GroupInput};
use crate::devices::onvif::Preset;
use crate::devices::repo::{ImportResult, SyncResult};
use crate::error::AppResult;
use crate::events::{Event, EventCounts, EventFilter};
use crate::security::audit::{AuditRecord, ChainStatus};
use crate::security::permissions::PermissionInfo;
use crate::security::session::SessionInfo;
use crate::security::users::{Role, RoleInput, User, UserInput};
use crate::stream::types::StreamProfile;

type Ctx<'a> = State<'a, Backend>;

// ---- authentication ----------------------------------------------------------

/// The user confirmed closing the window (see `close_guard`). No session is
/// needed: anyone at the desk can close the window with X anyway.
#[tauri::command]
fn confirm_close(app: tauri::AppHandle) {
    crate::close_guard::confirm();
    tracing::info!("closing Sentravue (confirmed by the user)");
    app.exit(0);
}

#[tauri::command]
async fn app_status(core: Ctx<'_>) -> AppResult<auth::AppStatus> {
    auth::app_status(&core).await
}

/// Applies a pending auto-update: download, finish recordings, then hand off to
/// the signed installer (which replaces the binary and restarts the app). Needs
/// `settings.manage`. No-op unless the build is configured with update
/// endpoints + a signing public key. Refused in the thin multi-user client (the
/// privileged service binary is updated by its own installer — a later phase).
#[tauri::command]
async fn update_apply(core: Ctx<'_>, app: tauri::AppHandle, token: String) -> AppResult<()> {
    crate::api::update::apply(&core, &app, &token).await
}

#[tauri::command]
async fn setup_admin(
    core: Ctx<'_>,
    username: String,
    display_name: String,
    password: String,
) -> AppResult<SessionInfo> {
    auth::setup_admin(&core, &username, &display_name, &password).await
}

#[tauri::command]
async fn login(core: Ctx<'_>, username: String, password: String, remember: bool) -> AppResult<SessionInfo> {
    auth::login_with(&core, &username, &password, remember).await
}

#[tauri::command]
async fn request_password_reset(core: Ctx<'_>, username: String) -> AppResult<()> {
    auth::request_password_reset(&core, &username).await
}

#[tauri::command]
async fn auto_login(core: Ctx<'_>) -> AppResult<Option<SessionInfo>> {
    auth::auto_login(&core).await
}

#[tauri::command]
async fn logout(core: Ctx<'_>, token: String) -> AppResult<()> {
    auth::logout(&core, &token).await
}

#[tauri::command]
async fn session_info(core: Ctx<'_>, token: String) -> AppResult<SessionInfo> {
    auth::session_info(&core, &token)
}

#[tauri::command]
async fn lock_session(core: Ctx<'_>, token: String) -> AppResult<()> {
    auth::lock(&core, &token).await
}

#[tauri::command]
async fn unlock_session(core: Ctx<'_>, token: String, password: String) -> AppResult<SessionInfo> {
    auth::unlock(&core, &token, &password).await
}

#[tauri::command]
async fn change_password(core: Ctx<'_>, token: String, current: String, new: String) -> AppResult<()> {
    auth::change_password(&core, &token, &current, &new).await
}

// ---- administration ----------------------------------------------------------

#[tauri::command]
async fn list_users(core: Ctx<'_>, token: String) -> AppResult<Vec<User>> {
    admin::list_users(&core, &token).await
}

#[tauri::command]
async fn create_user(core: Ctx<'_>, token: String, input: UserInput) -> AppResult<User> {
    admin::create_user(&core, &token, input).await
}

#[tauri::command]
async fn update_user(core: Ctx<'_>, token: String, id: i64, input: UserInput) -> AppResult<User> {
    admin::update_user(&core, &token, id, input).await
}

#[tauri::command]
async fn delete_user(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    admin::delete_user(&core, &token, id).await
}

#[tauri::command]
async fn list_roles(core: Ctx<'_>, token: String) -> AppResult<Vec<Role>> {
    admin::list_roles(&core, &token).await
}

#[tauri::command]
async fn list_permissions(core: Ctx<'_>, token: String) -> AppResult<&'static [PermissionInfo]> {
    admin::list_permissions(&core, &token)
}

#[tauri::command]
async fn create_role(core: Ctx<'_>, token: String, input: RoleInput) -> AppResult<i64> {
    admin::create_role(&core, &token, input).await
}

#[tauri::command]
async fn update_role(core: Ctx<'_>, token: String, id: i64, input: RoleInput) -> AppResult<()> {
    admin::update_role(&core, &token, id, input).await
}

#[tauri::command]
async fn delete_role(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    admin::delete_role(&core, &token, id).await
}

#[tauri::command]
async fn get_settings(core: Ctx<'_>, token: String) -> AppResult<admin::SettingsView> {
    admin::get_settings(&core, &token).await
}

#[tauri::command]
async fn set_setting(core: Ctx<'_>, token: String, key: String, value: String) -> AppResult<String> {
    admin::set_setting(&core, &token, &key, &value).await
}

#[tauri::command]
async fn file_folders(core: Ctx<'_>, token: String) -> AppResult<crate::api::files::Folders> {
    crate::api::files::folders(&core, &token).await
}

#[tauri::command]
async fn save_snapshot(core: Ctx<'_>, token: String, name: String, data: String) -> AppResult<String> {
    crate::api::files::save_snapshot(&core, &token, &name, &data).await
}

#[tauri::command]
async fn open_folder(core: Ctx<'_>, token: String, which: String) -> AppResult<()> {
    crate::api::files::open_folder(&core, &token, &which).await
}

#[tauri::command]
async fn list_audit(core: Ctx<'_>, token: String, query: admin::AuditQuery) -> AppResult<Vec<AuditRecord>> {
    admin::list_audit(&core, &token, query).await
}

#[tauri::command]
async fn verify_audit(core: Ctx<'_>, token: String) -> AppResult<ChainStatus> {
    admin::verify_audit(&core, &token).await
}

#[tauri::command]
async fn list_backups(core: Ctx<'_>, token: String) -> AppResult<Vec<admin::BackupFile>> {
    admin::list_backups(&core, &token).await
}

#[tauri::command]
async fn create_backup(core: Ctx<'_>, token: String) -> AppResult<admin::BackupFile> {
    admin::create_backup(&core, &token).await
}

#[tauri::command]
async fn stage_restore(core: Ctx<'_>, token: String, name: String, password: String) -> AppResult<()> {
    admin::stage_restore(&core, &token, &name, &password).await
}

#[tauri::command]
async fn cancel_restore(core: Ctx<'_>, token: String) -> AppResult<bool> {
    admin::cancel_restore(&core, &token).await
}

#[tauri::command]
async fn delete_backup(core: Ctx<'_>, token: String, name: String) -> AppResult<()> {
    admin::delete_backup(&core, &token, &name).await
}

#[tauri::command]
async fn list_networks(core: Ctx<'_>, token: String) -> AppResult<Vec<admin::AuthorizedNetwork>> {
    admin::list_networks(&core, &token).await
}

#[tauri::command]
async fn add_network(core: Ctx<'_>, token: String, cidr: String, label: String) -> AppResult<admin::AuthorizedNetwork> {
    admin::add_network(&core, &token, &cidr, &label).await
}

#[tauri::command]
async fn remove_network(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    admin::remove_network(&core, &token, id).await
}

// ---- devices -----------------------------------------------------------------

#[tauri::command]
async fn list_devices(core: Ctx<'_>, token: String) -> AppResult<Vec<Device>> {
    devices::list_devices(&core, &token).await
}

#[tauri::command]
async fn create_device(core: Ctx<'_>, token: String, input: DeviceInput) -> AppResult<Device> {
    devices::create_device(&core, &token, input).await
}

#[tauri::command]
async fn update_device(core: Ctx<'_>, token: String, id: i64, input: DeviceInput) -> AppResult<Device> {
    devices::update_device(&core, &token, id, input).await
}

#[tauri::command]
async fn delete_devices(core: Ctx<'_>, token: String, ids: Vec<i64>) -> AppResult<u64> {
    devices::delete_devices(&core, &token, ids).await
}

#[tauri::command]
async fn set_devices_enabled(core: Ctx<'_>, token: String, ids: Vec<i64>, enabled: bool) -> AppResult<u64> {
    devices::set_devices_enabled(&core, &token, ids, enabled).await
}

#[tauri::command]
async fn move_devices(core: Ctx<'_>, token: String, ids: Vec<i64>, group_id: Option<i64>) -> AppResult<u64> {
    devices::move_devices(&core, &token, ids, group_id).await
}

#[tauri::command]
async fn move_channels(core: Ctx<'_>, token: String, ids: Vec<i64>, group_id: Option<i64>) -> AppResult<u64> {
    devices::move_channels(&core, &token, ids, group_id).await
}

#[tauri::command]
async fn list_channels(core: Ctx<'_>, token: String, device_id: Option<i64>) -> AppResult<Vec<Channel>> {
    devices::list_channels(&core, &token, device_id).await
}

#[tauri::command]
async fn create_channel(core: Ctx<'_>, token: String, device_id: i64, input: ChannelInput) -> AppResult<Channel> {
    devices::create_channel(&core, &token, device_id, input).await
}

#[tauri::command]
async fn rename_channel(core: Ctx<'_>, token: String, id: i64, name: String) -> AppResult<devices::RenameResult> {
    devices::rename_channel(&core, &token, id, &name).await
}

#[tauri::command]
async fn update_channel(core: Ctx<'_>, token: String, id: i64, input: ChannelInput) -> AppResult<Channel> {
    devices::update_channel(&core, &token, id, input).await
}

#[tauri::command]
async fn set_channel_ptz(core: Ctx<'_>, token: String, channel_id: i64, value: Option<bool>) -> AppResult<Channel> {
    devices::set_channel_ptz(&core, &token, channel_id, value).await
}

#[tauri::command]
async fn delete_channel(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    devices::delete_channel(&core, &token, id).await
}

#[tauri::command]
async fn generate_channels(
    core: Ctx<'_>,
    token: String,
    device_id: i64,
    first: i64,
    count: i64,
) -> AppResult<SyncResult> {
    devices::generate_channels(&core, &token, device_id, first, count).await
}

#[tauri::command]
async fn list_groups(core: Ctx<'_>, token: String) -> AppResult<Vec<DeviceGroup>> {
    devices::list_groups(&core, &token).await
}

#[tauri::command]
async fn create_group(core: Ctx<'_>, token: String, input: GroupInput) -> AppResult<DeviceGroup> {
    devices::create_group(&core, &token, input).await
}

#[tauri::command]
async fn update_group(core: Ctx<'_>, token: String, id: i64, input: GroupInput) -> AppResult<DeviceGroup> {
    devices::update_group(&core, &token, id, input).await
}

#[tauri::command]
async fn delete_group(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    devices::delete_group(&core, &token, id).await
}

#[tauri::command]
async fn test_connection(
    core: Ctx<'_>,
    token: String,
    request: devices::TestRequest,
) -> AppResult<devices::TestResult> {
    devices::test_connection(&core, &token, request).await
}

#[tauri::command]
async fn probe_device(core: Ctx<'_>, token: String, device_id: i64) -> AppResult<SyncResult> {
    devices::probe_device(&core, &token, device_id).await
}

#[tauri::command]
async fn discover_devices(core: Ctx<'_>, token: String) -> AppResult<devices::DiscoveryResult> {
    devices::discover(&core, &token).await
}

#[tauri::command]
async fn scan_network(core: Ctx<'_>, token: String, cidr: String) -> AppResult<devices::DiscoveryResult> {
    devices::scan_network(&core, &token, &cidr).await
}

#[tauri::command]
async fn export_inventory(core: Ctx<'_>, token: String) -> AppResult<String> {
    devices::export_inventory(&core, &token).await
}

#[tauri::command]
async fn import_inventory(core: Ctx<'_>, token: String, text: String) -> AppResult<ImportResult> {
    devices::import_inventory(&core, &token, &text).await
}

#[tauri::command]
async fn decoder_capability(core: Ctx<'_>, token: String) -> AppResult<Option<crate::codec_check::DecoderCapability>> {
    crate::api::system::decoder_capability(&core, &token).await
}

#[tauri::command]
async fn search_device_recordings(
    core: Ctx<'_>,
    token: String,
    channel_id: i64,
    from: String,
    to: String,
    background: Option<bool>,
) -> AppResult<crate::api::device_playback::DeviceRecordings> {
    crate::api::device_playback::search_device_recordings(
        &core,
        &token,
        channel_id,
        &from,
        &to,
        background.unwrap_or(false),
    )
    .await
}

#[tauri::command]
async fn recording_health(core: Ctx<'_>, token: String) -> AppResult<crate::recording_health::HealthReport> {
    crate::api::recording_health::recording_health(&core, &token).await
}

#[tauri::command]
async fn open_device_playback(
    core: Ctx<'_>,
    token: String,
    request: crate::api::device_playback::PlaybackRequest,
) -> AppResult<crate::api::device_playback::PlaybackTicket> {
    crate::api::device_playback::open_device_playback(&core, &token, request).await
}

#[tauri::command]
async fn export_device_clip(
    core: Ctx<'_>,
    token: String,
    request: crate::api::device_export::ExportRequest,
) -> AppResult<crate::api::device_export::ExportJob> {
    crate::api::device_export::export_device_clip(&core, &token, request).await
}

#[tauri::command]
async fn list_device_exports(core: Ctx<'_>, token: String) -> AppResult<Vec<crate::api::device_export::ExportJob>> {
    crate::api::device_export::list_device_exports(&core, &token).await
}

#[tauri::command]
async fn reveal_device_export(core: Ctx<'_>, token: String, id: u32) -> AppResult<()> {
    crate::api::device_export::reveal_device_export(&core, &token, id).await
}

#[tauri::command]
async fn cancel_device_export(core: Ctx<'_>, token: String, id: u32) -> AppResult<()> {
    crate::api::device_export::cancel_device_export(&core, &token, id).await
}

#[tauri::command]
async fn sync_device_time(core: Ctx<'_>, token: String, ids: Vec<i64>) -> AppResult<crate::api::timesync::SyncReport> {
    crate::api::timesync::sync_device_time(&core, &token, ids).await
}

#[tauri::command]
async fn enable_device_ntp(
    core: Ctx<'_>,
    token: String,
    request: crate::api::timesync::NtpRequest,
) -> AppResult<Vec<crate::api::timesync::NtpOutcome>> {
    crate::api::timesync::enable_device_ntp(&core, &token, request).await
}

#[tauri::command]
async fn import_vendor_devices(
    core: Ctx<'_>,
    token: String,
    request: devices::VendorImportRequest,
) -> AppResult<devices::VendorImportResult> {
    devices::import_vendor_devices(&core, &token, request).await
}

// ---- live view -----------------------------------------------------------------

#[tauri::command]
async fn camera_tree(core: Ctx<'_>, token: String) -> AppResult<live::CameraTree> {
    live::camera_tree(&core, &token).await
}

#[tauri::command]
async fn open_stream(
    core: Ctx<'_>,
    token: String,
    channel_id: i64,
    profile: StreamProfile,
) -> AppResult<live::StreamTicket> {
    live::open_stream(&core, &token, channel_id, profile).await
}

#[tauri::command]
async fn retry_stream(core: Ctx<'_>, token: String, channel_id: i64) -> AppResult<()> {
    live::retry_stream(&core, &token, channel_id).await
}

#[tauri::command]
async fn stream_stats(core: Ctx<'_>, token: String) -> AppResult<live::EngineStats> {
    live::stream_stats(&core, &token).await
}

#[tauri::command]
async fn list_layouts(core: Ctx<'_>, token: String) -> AppResult<Vec<live::Layout>> {
    live::list_layouts(&core, &token).await
}

#[tauri::command]
async fn save_layout(core: Ctx<'_>, token: String, id: Option<i64>, input: live::LayoutInput) -> AppResult<i64> {
    live::save_layout(&core, &token, id, input).await
}

#[tauri::command]
async fn delete_layout(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    live::delete_layout(&core, &token, id).await
}

#[tauri::command]
async fn reorder_layouts(core: Ctx<'_>, token: String, ids: Vec<i64>) -> AppResult<()> {
    live::reorder_layouts(&core, &token, ids).await
}

#[tauri::command]
async fn get_preference(core: Ctx<'_>, token: String, key: String) -> AppResult<Option<String>> {
    live::get_preference(&core, &token, &key).await
}

#[tauri::command]
async fn set_preference(core: Ctx<'_>, token: String, key: String, value: String) -> AppResult<()> {
    live::set_preference(&core, &token, &key, &value).await
}

// ---- PTZ -----------------------------------------------------------------------

#[tauri::command]
async fn ptz_capabilities(core: Ctx<'_>, token: String, channel_id: i64) -> AppResult<ptz::PtzCapabilities> {
    ptz::capabilities(&core, &token, channel_id).await
}

#[tauri::command]
async fn ptz_move(core: Ctx<'_>, token: String, channel_id: i64, pan: f32, tilt: f32, zoom: f32) -> AppResult<()> {
    ptz::move_continuous(&core, &token, channel_id, pan, tilt, zoom).await
}

#[tauri::command]
async fn ptz_stop(core: Ctx<'_>, token: String, channel_id: i64) -> AppResult<()> {
    ptz::stop(&core, &token, channel_id).await
}

#[tauri::command]
async fn ptz_presets(core: Ctx<'_>, token: String, channel_id: i64) -> AppResult<Vec<Preset>> {
    ptz::presets(&core, &token, channel_id).await
}

#[tauri::command]
async fn ptz_goto_preset(core: Ctx<'_>, token: String, channel_id: i64, preset_token: String) -> AppResult<()> {
    ptz::goto_preset(&core, &token, channel_id, &preset_token).await
}

#[tauri::command]
async fn ptz_set_preset(core: Ctx<'_>, token: String, channel_id: i64, name: String) -> AppResult<String> {
    ptz::set_preset(&core, &token, channel_id, &name).await
}

#[tauri::command]
async fn ptz_remove_preset(core: Ctx<'_>, token: String, channel_id: i64, preset_token: String) -> AppResult<()> {
    ptz::remove_preset(&core, &token, channel_id, &preset_token).await
}

#[tauri::command]
async fn ptz_position(core: Ctx<'_>, token: String, channel_id: i64) -> AppResult<Option<[f64; 3]>> {
    ptz::position(&core, &token, channel_id).await
}

#[tauri::command]
async fn ptz_move_absolute(
    core: Ctx<'_>,
    token: String,
    channel_id: i64,
    pan: f64,
    tilt: f64,
    zoom: f64,
) -> AppResult<()> {
    ptz::move_absolute(&core, &token, channel_id, pan, tilt, zoom).await
}

// ---- events --------------------------------------------------------------------

#[tauri::command]
async fn list_events(core: Ctx<'_>, token: String, filter: EventFilter) -> AppResult<Vec<Event>> {
    events::list_events(&core, &token, filter).await
}

#[tauri::command]
async fn event_counts(core: Ctx<'_>, token: String) -> AppResult<EventCounts> {
    events::event_counts(&core, &token).await
}

#[tauri::command]
async fn acknowledge_event(core: Ctx<'_>, token: String, id: i64) -> AppResult<Event> {
    events::acknowledge(&core, &token, id).await
}

#[tauri::command]
async fn acknowledge_all_events(
    core: Ctx<'_>,
    token: String,
    up_to_id: i64,
    filter: Option<EventFilter>,
) -> AppResult<u64> {
    events::acknowledge_matching(&core, &token, up_to_id, filter).await
}

// ---- system --------------------------------------------------------------------

#[tauri::command]
async fn dashboard(core: Ctx<'_>, token: String) -> AppResult<system::Dashboard> {
    system::dashboard(&core, &token).await
}

#[tauri::command]
async fn diagnostics(core: Ctx<'_>, token: String) -> AppResult<system::Diagnostics> {
    system::diagnostics(&core, &token).await
}

/// The complete command table registered with the window.
// ---- recording, storage and playback -----------------------------------------

#[tauri::command]
async fn list_storage_locations(core: Ctx<'_>, token: String) -> AppResult<Vec<recording::StorageLocation>> {
    recording::list_locations(&core, &token).await
}

#[tauri::command]
async fn add_storage_location(core: Ctx<'_>, token: String, input: recording::LocationInput) -> AppResult<i64> {
    recording::add_location(&core, &token, input).await
}

#[tauri::command]
async fn update_storage_location(
    core: Ctx<'_>,
    token: String,
    id: i64,
    input: recording::LocationInput,
) -> AppResult<()> {
    recording::update_location(&core, &token, id, input).await
}

#[tauri::command]
async fn remove_storage_location(core: Ctx<'_>, token: String, id: i64) -> AppResult<()> {
    recording::remove_location(&core, &token, id).await
}

#[tauri::command]
async fn run_retention(core: Ctx<'_>, token: String) -> AppResult<u64> {
    recording::run_retention(&core, &token).await
}

#[tauri::command]
async fn recording_channels(core: Ctx<'_>, token: String) -> AppResult<Vec<recording::RecordableChannel>> {
    recording::recording_channels(&core, &token).await
}

#[tauri::command]
async fn recording_status(core: Ctx<'_>, token: String) -> AppResult<recording::RecordingStatus> {
    recording::recording_status(&core, &token).await
}

#[tauri::command]
async fn start_recording(core: Ctx<'_>, token: String, channel_id: i64, profile: StreamProfile) -> AppResult<()> {
    recording::start_recording(&core, &token, channel_id, profile).await
}

#[tauri::command]
async fn stop_recording(core: Ctx<'_>, token: String, channel_id: i64) -> AppResult<bool> {
    recording::stop_recording(&core, &token, channel_id).await
}

#[tauri::command]
async fn set_recording_schedule(
    core: Ctx<'_>,
    token: String,
    channel_id: i64,
    input: recording::ScheduleInput,
) -> AppResult<()> {
    recording::set_schedule(&core, &token, channel_id, input).await
}

#[tauri::command]
async fn search_recordings(
    core: Ctx<'_>,
    token: String,
    query: recording::RecordingQuery,
) -> AppResult<Vec<recording::Recording>> {
    recording::search_recordings(&core, &token, query).await
}

#[tauri::command]
async fn recording_index(core: Ctx<'_>, token: String, id: i64) -> AppResult<crate::recording::mp4::Index> {
    recording::recording_index(&core, &token, id).await
}

/// Returns raw bytes (an `ArrayBuffer` in the UI), not a JSON number array.
#[tauri::command]
async fn read_recording(
    core: Ctx<'_>,
    token: String,
    id: i64,
    offset: u64,
    length: u64,
) -> AppResult<tauri::ipc::Response> {
    recording::read_recording(&core, &token, id, offset, length).await.map(tauri::ipc::Response::new)
}

#[tauri::command]
async fn export_recording(core: Ctx<'_>, token: String, id: i64) -> AppResult<recording::ExportResult> {
    recording::export_recording(&core, &token, id).await
}

#[tauri::command]
async fn verify_recording(core: Ctx<'_>, token: String, id: i64) -> AppResult<recording::VerifyResult> {
    recording::verify_recording(&core, &token, id).await
}

#[tauri::command]
async fn delete_recordings(core: Ctx<'_>, token: String, ids: Vec<i64>) -> AppResult<u64> {
    recording::delete_recordings(&core, &token, ids).await
}

pub fn handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        confirm_close,
        app_status,
        update_apply,
        setup_admin,
        login,
        request_password_reset,
        auto_login,
        logout,
        session_info,
        lock_session,
        unlock_session,
        change_password,
        list_users,
        create_user,
        update_user,
        delete_user,
        list_roles,
        list_permissions,
        create_role,
        update_role,
        delete_role,
        get_settings,
        set_setting,
        file_folders,
        save_snapshot,
        open_folder,
        list_audit,
        verify_audit,
        list_backups,
        create_backup,
        stage_restore,
        cancel_restore,
        delete_backup,
        list_networks,
        add_network,
        remove_network,
        list_devices,
        create_device,
        update_device,
        delete_devices,
        set_devices_enabled,
        move_devices,
        move_channels,
        list_channels,
        create_channel,
        update_channel,
        set_channel_ptz,
        rename_channel,
        delete_channel,
        generate_channels,
        list_groups,
        create_group,
        update_group,
        delete_group,
        test_connection,
        probe_device,
        discover_devices,
        scan_network,
        export_inventory,
        import_inventory,
        import_vendor_devices,
        sync_device_time,
        search_device_recordings,
        recording_health,
        decoder_capability,
        open_device_playback,
        export_device_clip,
        list_device_exports,
        cancel_device_export,
        reveal_device_export,
        enable_device_ntp,
        camera_tree,
        open_stream,
        retry_stream,
        stream_stats,
        list_layouts,
        save_layout,
        delete_layout,
        reorder_layouts,
        get_preference,
        set_preference,
        ptz_capabilities,
        ptz_move,
        ptz_stop,
        ptz_presets,
        ptz_goto_preset,
        ptz_set_preset,
        ptz_remove_preset,
        ptz_position,
        ptz_move_absolute,
        list_events,
        event_counts,
        acknowledge_event,
        acknowledge_all_events,
        dashboard,
        diagnostics,
        list_storage_locations,
        add_storage_location,
        update_storage_location,
        remove_storage_location,
        run_retention,
        recording_channels,
        recording_status,
        start_recording,
        stop_recording,
        set_recording_schedule,
        search_recordings,
        recording_index,
        read_recording,
        export_recording,
        verify_recording,
        delete_recordings,
    ]
}
