// Typed client for the Sentravue backend. Every call goes through `call`,
// which attaches the session token and normalises errors.

import { invoke } from "@tauri-apps/api/core";

export interface ApiError {
  code: string;
  message: string;
}

export function isApiError(e: unknown): e is ApiError {
  return typeof e === "object" && e !== null && "code" in e && "message" in e;
}

export function errorMessage(e: unknown): string {
  if (isApiError(e)) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}

let token = "";
let onSessionLost: ((code: "unauthenticated" | "locked" | "password_change_required") => void) | null = null;

export function setToken(t: string) {
  token = t;
}
export function getToken() {
  return token;
}
export function setSessionLostHandler(h: typeof onSessionLost) {
  onSessionLost = h;
}

async function blobToBase64(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}

async function call<T>(command: string, args: Record<string, unknown> = {}, authed = true): Promise<T> {
  try {
    return await invoke<T>(command, authed ? { token, ...args } : args);
  } catch (e) {
    if (authed && isApiError(e) && (e.code === "unauthenticated" || e.code === "locked" || e.code === "password_change_required")) {
      // From change_password, "locked" means the account is locked out and the
      // session has ended: that is a sign-in, not the lock screen.
      onSessionLost?.(command === "change_password" && e.code === "locked" ? "unauthenticated" : e.code);
    }
    throw e;
  }
}

// ---- types -------------------------------------------------------------------

export interface AppStatus {
  needs_setup: boolean;
  version: string;
  product: string;
  full_name: string;
  developer: string;
  license: string;
  allow_auto_login: boolean;
}

export interface SessionInfo {
  token: string;
  user_id: number;
  username: string;
  display_name: string;
  role_name: string;
  is_admin: boolean;
  permissions: string[];
  must_change_password: boolean;
  locked: boolean;
  idle_lock_seconds: number;
}

export interface User {
  id: number;
  username: string;
  display_name: string;
  role_id: number;
  role_name: string;
  is_active: boolean;
  must_change_password: boolean;
  locked_until: string | null;
  last_login_at: string | null;
  created_at: string;
}

export interface UserInput {
  username: string;
  display_name: string;
  role_id: number;
  password: string | null;
  is_active: boolean;
  must_change_password: boolean;
}

export interface Role {
  id: number;
  name: string;
  description: string;
  is_builtin: boolean;
  permissions: string[];
  channel_ids: number[];
  group_ids: number[];
  user_count: number;
}

export interface RoleInput {
  name: string;
  description: string;
  permissions: string[];
  channel_ids: number[];
  group_ids: number[];
}

export interface PermissionInfo {
  name: string;
  description: string;
}

export type DeviceKind = "ip_camera" | "nvr" | "dvr" | "hybrid_dvr";
/** "auto": only when adding; Sentravue asks the device what it is. */
export type DeviceDriver = "auto" | "onvif" | "rtsp" | "dahua" | "hikvision";

export interface Device {
  id: number;
  name: string;
  kind: DeviceKind;
  driver: DeviceDriver;
  manufacturer: string;
  model: string;
  firmware: string;
  serial_number: string;
  host: string;
  http_port: number;
  rtsp_port: number;
  use_https: boolean;
  username: string;
  has_password: boolean;
  rtsp_transport: "tcp" | "udp";
  group_id: number | null;
  enabled: boolean;
  status: string;
  status_detail: string;
  last_seen_at: string | null;
  notes: string;
  channel_count: number;
  /** Device clock minus this computer's, in seconds, when last checked. */
  clock_skew_secs?: number | null;
  clock_checked_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface DeviceInput {
  name: string;
  kind: DeviceKind;
  driver: DeviceDriver;
  host: string;
  http_port: number;
  rtsp_port: number;
  use_https: boolean;
  username: string;
  /** null keeps the stored password; "" clears it. */
  password: string | null;
  rtsp_transport: "tcp" | "udp";
  group_id: number | null;
  enabled: boolean;
  notes: string;
  manufacturer: string;
  model: string;
}

export interface Channel {
  id: number;
  device_id: number;
  channel_number: number;
  name: string;
  enabled: boolean;
  main_stream_url: string;
  sub_stream_url: string;
  onvif_main_token: string;
  onvif_sub_token: string;
  ptz_capable: boolean;
  /** The user's own PTZ mark; null = left to detection. */
  ptz_manual: boolean | null;
  codec: string;
  width: number;
  height: number;
  status: string;
  /** Place (group) of the camera itself; null = not placed (shown under its recorder's group). */
  group_id?: number | null;
  /** The recorder reports no camera behind this channel (an empty slot that keeps its title). */
  no_camera?: boolean;
}

export interface ChannelInput {
  channel_number: number;
  name: string;
  enabled: boolean;
  main_stream_url: string;
  sub_stream_url: string;
  onvif_main_token?: string;
  onvif_sub_token?: string;
  ptz_capable?: boolean;
  /** Omit to keep the stored place, null to unplace, a number to place. */
  group_id?: number | null;
}

export interface DeviceGroup {
  id: number;
  parent_id: number | null;
  name: string;
  kind: string;
  sort_order: number;
}

export interface GroupInput {
  name: string;
  parent_id: number | null;
  kind: string;
  sort_order: number;
}

export interface SyncResult {
  added: number;
  updated: number;
}

export interface TestRequest {
  device_id: number | null;
  driver: string;
  host: string;
  http_port: number;
  rtsp_port: number;
  use_https: boolean;
  username: string;
  password: string | null;
}

export interface TestResult {
  http_reachable: boolean;
  rtsp_reachable: boolean;
  onvif: { manufacturer: string; model: string; firmware: string; serial_number: string } | null;
  onvif_error: string | null;
  auth_failed: boolean;
  channels_found: number;
  ptz: boolean;
  summary: string;
}

export interface DiscoveredEntry {
  address: string;
  xaddr: string;
  http_port: number;
  name: string;
  hardware: string;
  manufacturer_hint: string;
  open_ports: number[];
  onvif: boolean;
  /** Comma-joined: "ws-discovery", "sadp", "dahua-search", "range-scan". */
  source: string;
  registered: boolean;
  /** "dahua" | "hikvision" | "onvif" | "" */
  suggested_driver?: string;
  serial_number?: string;
  mac?: string;
  firmware?: string;
}

export interface ImportResult {
  groups_created: number;
  devices_created: number;
  devices_skipped: number;
  channels_created: number;
  errors: string[];
}

export interface VendorImportRequest {
  /** SmartPSS / KVMS Pro XML export or iVMS-4200 CSV; detected by the backend. */
  text: string;
  /** Password 1. With `candidates`, each recorder is given the first password it accepts. */
  password: string | null;
  /** Passwords 2, 3 and 4, tried in order after `password`. */
  candidates?: Array<{ username?: string | null; password: string }>;
  /** host -> password overrides, used as given (not tried). */
  passwords: Record<string, string>;
  username: string | null;
  group_id: number | null;
}

/** Most passwords tried on one recorder (recorders lock an account after about five failed logins). */
export const MAX_PASSWORD_TRIES = 4;

export interface PasswordMatch {
  host: string;
  name: string;
  /** matched | no_match (added disabled, no password) | unverified (could not be checked) | override | imported (password decoded from the file, e.g. SmartPSS) */
  outcome: "matched" | "no_match" | "unverified" | "override" | "imported";
  /** 1-based number of the password stored, if any. */
  candidate: number | null;
  detail: string;
}

export interface VendorImportResult {
  created: Device[];
  /** One line per entry not added, with the reason. */
  skipped: string[];
  /** Per-recorder password matching (empty when one password was given). */
  matches?: PasswordMatch[];
  /** Passwords beyond MAX_PASSWORD_TRIES, not tried. */
  candidates_ignored?: number;
}

export interface TimeSyncOutcome {
  device_id: number;
  name: string;
  /** Device clock minus this computer's, in seconds; null if unknown. */
  skew_before: number | null;
  skew_after: number | null;
  /** True if the read-back agrees within 3 s, or the clock was already within 30 s and left alone. */
  synced: boolean;
  /** True when the clock was already close enough and was not changed. */
  unchanged?: boolean;
  error: string | null;
}

export interface TimeSyncReport {
  results: TimeSyncOutcome[];
  synced: number;
  failed: number;
}

export interface NtpOutcome {
  device_id: number;
  name: string;
  ok: boolean;
  error: string | null;
}

export interface DeviceSpan {
  /** Local time of this PC, "YYYY-MM-DDThh:mm:ss" (recorder drift already corrected). */
  start: string;
  end: string;
  /** e.g. "timing", "event", "motion" or "" */
  kind: string;
}

export interface DeviceRecordings {
  channel_id: number;
  clock_skew_secs: number;
  skew_known: boolean;
  spans: DeviceSpan[];
  /** The recorder's result limit was reached: later footage may be missing. */
  truncated?: boolean;
}

export interface DevicePlaybackTicket {
  url: string;
  channel_id: number;
  profile: StreamProfile;
  playback_id: number;
  start: string;
  end: string;
  clock_skew_secs: number;
}

export interface DeviceExportJob {
  id: number;
  channel_id: number;
  camera: string;
  device: string;
  /** Local "YYYY-MM-DDThh:mm:ss". */
  start: string;
  end: string;
  state: "queued" | "running" | "done" | "failed" | "cancelled";
  /** 0..1 */
  progress: number;
  bytes: number;
  /** Full path of the exported file (when done). */
  file: string;
  sha256: string;
  /** Reason for a failure, or a note on a finished job. */
  message: string;
  requested_by: string;
}

export interface AdapterHevc {
  name: string;
  vendor_id: number;
  hevc_main: boolean;
  hevc_main10: boolean;
}

/** H.265 decoding check run at start-up. */
export interface DecoderCapability {
  checked: boolean;
  hevc_hardware: boolean;
  hevc_windows_decoder: boolean | null;
  adapters: AdapterHevc[];
  /** Plain-language result and what to do. */
  summary: string;
}

export interface TreeDevice {
  id: number;
  name: string;
  kind: string;
  group_id: number | null;
  status: string;
  enabled: boolean;
}

export interface TreeChannel {
  id: number;
  device_id: number;
  channel_number: number;
  name: string;
  status: string;
  enabled: boolean;
  ptz_capable: boolean;
  has_sub_stream: boolean;
  group_id?: number | null;
  /** Empty recorder slot; `status` is then "no_camera". */
  no_camera?: boolean;
}

export interface CameraTree {
  groups: DeviceGroup[];
  devices: TreeDevice[];
  channels: TreeChannel[];
}

export type StreamProfile = "main" | "sub";

export interface StreamTicket {
  url: string;
  channel_id: number;
  profile: StreamProfile;
}

export interface StreamStats {
  channel_id: number;
  profile: StreamProfile;
  state: string;
  message: string;
  codec: string;
  width: number;
  height: number;
  fps: number;
  bitrate_kbps: number;
  frames: number;
  bytes: number;
  lost_packets: number;
  dropped_for_viewers: number;
  reconnects: number;
  subscribers: number;
  uptime_secs: number;
  last_frame_age_ms: number | null;
}

export interface EngineStats {
  viewers: number;
  max_viewers: number;
  sessions: number;
  total_bitrate_kbps: number;
  streams: StreamStats[];
}

export interface Tile {
  index: number;
  channel_id: number | null;
}

export interface Layout {
  id: number;
  name: string;
  rows: number;
  cols: number;
  tiles: Tile[];
  is_favorite: boolean;
  is_shared: boolean;
  sort_order: number;
}

export interface LayoutInput {
  name: string;
  rows: number;
  cols: number;
  tiles: Tile[];
  is_favorite: boolean;
  is_shared: boolean;
}

export interface Preset {
  token: string;
  name: string;
}

export interface PtzCapabilities {
  pan_tilt: boolean;
  zoom: boolean;
  presets: boolean;
  focus: boolean;
}

export interface VmsEvent {
  id: number;
  occurred_at: string;
  kind: string;
  severity: "info" | "warning" | "critical";
  source: string;
  device_id: number | null;
  channel_id: number | null;
  message: string;
  details: string;
  acknowledged_by: number | null;
  acknowledged_at: string | null;
  device_name: string | null;
  channel_name: string | null;
  /** Who acknowledged it (full name or user name); missing from older backends. */
  acknowledged_by_name?: string | null;
}

export interface EventFilter {
  kind?: string;
  severity?: string;
  device_id?: number;
  channel_id?: number;
  from?: string;
  to?: string;
  search?: string;
  unacknowledged_only?: boolean;
  limit?: number;
  offset?: number;
}

export interface EventCounts {
  unacknowledged: number;
  unacknowledged_critical: number;
  last_24h: number;
}

export interface Counts {
  total: number;
  online: number;
  offline: number;
  other: number;
}

export interface StorageUsage {
  name: string;
  path: string;
  total_bytes: number | null;
  free_bytes: number | null;
  available: boolean;
}

export interface Health {
  uptime_secs: number;
  database_ok: boolean;
  cpu_percent: number | null;
  logical_cpus: number;
  memory_total_bytes: number | null;
  memory_available_bytes: number | null;
  process_memory_bytes: number | null;
  signed_in_users: number;
  version: string;
}

export interface Dashboard {
  devices: Counts;
  recorders: Counts;
  channels: Counts;
  active_streams: number;
  live_streams: number;
  viewers: number;
  max_viewers: number;
  total_bitrate_kbps: number;
  recordings_active: number;
  storage: StorageUsage[];
  events: EventCounts | null;
  recent_events: VmsEvent[];
  health: Health;
}

export interface BackupStatus {
  last_backup_at: string | null;
  last_backup_name: string | null;
  last_automatic_backup_at: string | null;
  backup_count: number;
  /** "off" or a time such as "02:00". */
  daily_at: string;
  keep: number;
  last_error: { at: string; error: string } | null;
  orphan_recordings: { scanned_at: string; files: number; bytes: number; examples: string[]; missing_files: number } | null;
}

export type DiskHealth = "ok" | "full_overwriting" | "full" | "no_disk" | "error" | "unformatted" | "unknown";

export interface RecordingHealthReport {
  enabled: boolean;
  interval_minutes: number;
  window_minutes: number;
  free_warn_percent: number;
  summary: { devices: number; devices_checked: number; devices_with_problems: number; channels_ok: number; channels_missing: number; channels_unknown: number; disk_problems: number };
  devices: Array<{
    device_id: number;
    device_name: string;
    driver: string;
    device_status: string;
    state: "ok" | "problem" | "unknown" | "pending" | "not_checked";
    detail: string;
    checked_at: string | null;
    clock_skew_known: boolean;
    disk: {
      status: DiskHealth;
      detail: string;
      total_bytes: number | null;
      free_bytes: number | null;
      free_percent: number | null;
      overwrite: boolean | null;
      disks: Array<{ name: string; state: string; raw_state: string; total_bytes: number | null; free_bytes: number | null }>;
    } | null;
    channels: Array<{ channel_id: number; channel_number: number; name: string; recording: "ok" | "missing" | "unknown"; reason: string; last_recording_end: string | null; checked_at: string | null }>;
  }>;
}

export interface Diagnostics {
  health: Health;
  data_dir: string;
  log_dir: string;
  database_size_bytes: number;
  media_port: number;
  engine: EngineStats;
  storage: StorageUsage[];
  audit_chain_intact: boolean;
  audit_records: number;
  /** Automatic backups and the check after a restore (backup session). */
  backup?: BackupStatus;
}

export type SettingKind =
  | { type: "int"; min: number; max: number }
  | { type: "bool" }
  | { type: "choice"; options: string[] }
  | { type: "folder" };

export interface FileFolders {
  snapshots: string;
  clips: string;
  default_snapshots: string;
  default_clips: string;
}

export interface SettingDefinition {
  key: string;
  default: string;
  kind: SettingKind;
  label: string;
  help: string;
  category: string;
}

export interface SettingsView {
  definitions: SettingDefinition[];
  values: Record<string, string>;
}

export interface AuditRecord {
  id: number;
  occurred_at: string;
  user_id: number | null;
  username: string;
  action: string;
  target: string;
  outcome: "success" | "failure" | "denied";
  details: string;
}

export interface AuditQuery {
  action_prefix?: string;
  username?: string;
  from?: string;
  to?: string;
  limit?: number;
  offset?: number;
}

export interface ChainStatus {
  records: number;
  intact: boolean;
  first_bad_id: number | null;
}

export interface BackupFile {
  name: string;
  size_bytes: number;
  modified_at: string;
}

export interface AuthorizedNetwork {
  id: number;
  cidr: string;
  label: string;
  created_at: string;
}

// ---- calls -------------------------------------------------------------------

// ---- recording, storage and playback ----------------------------------------

export interface StorageLocation {
  id: number;
  name: string;
  path: string;
  enabled: boolean;
  min_free_gb: number;
  retention_days: number;
  total_bytes: number | null;
  free_bytes: number | null;
  recordings: number;
  recorded_bytes: number;
  oldest_recording: string | null;
}

export interface LocationInput {
  name: string;
  /** Used only when creating a location. */
  path?: string;
  min_free_gb: number;
  retention_days: number;
  enabled: boolean;
}

export interface RecordableChannel {
  id: number;
  name: string;
  device_name: string;
  enabled: boolean;
  has_sub_stream: boolean;
}

export type RecordingTrigger = "manual" | "continuous" | "scheduled";
export type ScheduleMode = "none" | "continuous" | "scheduled";

export interface ActiveRecording {
  channel_id: number;
  trigger: RecordingTrigger;
  profile: StreamProfile;
  started_secs_ago: number;
  /** "recording", "waiting" or an error description. */
  state: string;
}

export interface RecordingSchedule {
  channel_id: number;
  mode: ScheduleMode;
  profile: StreamProfile;
  /** JSON text: seven arrays (Monday first) of [startMinute, endMinute) pairs. */
  weekly: string;
}

export interface RecordingStatus {
  active: ActiveRecording[];
  schedules: RecordingSchedule[];
  storage_ready: boolean;
  storage_message: string;
}

export interface ScheduleInput {
  mode: ScheduleMode;
  profile: StreamProfile;
  weekly: [number, number][][];
}

export interface Recording {
  id: number;
  channel_id: number | null;
  channel_name: string | null;
  started_at: string;
  ended_at: string | null;
  trigger: string;
  codec: string;
  size_bytes: number;
  frame_count: number;
  status: string;
}

export interface RecordingQuery {
  channel_ids?: number[];
  from?: string;
  to?: string;
  limit?: number;
}

export interface FragmentEntry {
  offset: number;
  size: number;
  /** Seconds from the start of the file. */
  start: number;
  end: number;
}

export interface RecordingIndex {
  init_size: number;
  fragments: FragmentEntry[];
  duration: number;
  samples: number;
}

export interface ExportResult {
  path: string;
  size_bytes: number;
}

export interface VerifyResult {
  status: string;
  intact: boolean;
  detail: string;
}

/** Largest chunk `readRecording` returns in one call. */
export const MAX_RECORDING_CHUNK = 4 * 1024 * 1024;

export const api = {
  appStatus: () => call<AppStatus>("app_status", {}, false),
  setupAdmin: (username: string, displayName: string, password: string) =>
    call<SessionInfo>("setup_admin", { username, displayName, password }, false),
  login: (username: string, password: string, remember: boolean) =>
    call<SessionInfo>("login", { username, password, remember }, false),
  autoLogin: () => call<SessionInfo | null>("auto_login", {}, false),
  /** Forgotten password: resets it with Windows administrator rights (Windows asks for approval). */
  requestPasswordReset: (username: string) => call<void>("request_password_reset", { username }, false),
  logout: () => call<void>("logout"),
  sessionInfo: () => call<SessionInfo>("session_info"),
  lock: () => call<void>("lock_session"),
  unlock: (password: string) => call<SessionInfo>("unlock_session", { password }),
  changePassword: (current: string, next: string) => call<void>("change_password", { current, new: next }),

  listUsers: () => call<User[]>("list_users"),
  createUser: (input: UserInput) => call<User>("create_user", { input }),
  updateUser: (id: number, input: UserInput) => call<User>("update_user", { id, input }),
  deleteUser: (id: number) => call<void>("delete_user", { id }),
  listRoles: () => call<Role[]>("list_roles"),
  listPermissions: () => call<PermissionInfo[]>("list_permissions"),
  createRole: (input: RoleInput) => call<number>("create_role", { input }),
  updateRole: (id: number, input: RoleInput) => call<void>("update_role", { id, input }),
  deleteRole: (id: number) => call<void>("delete_role", { id }),

  getSettings: () => call<SettingsView>("get_settings"),
  setSetting: (key: string, value: string) => call<string>("set_setting", { key, value }),
  fileFolders: () => call<FileFolders>("file_folders"),
  /** Saves a JPEG in the snapshot folder; returns the saved path. */
  saveSnapshot: async (name: string, blob: Blob) => call<string>("save_snapshot", { name, data: await blobToBase64(blob) }),
  openFolder: (which: "snapshots" | "clips") => call<void>("open_folder", { which }),
  listAudit: (query: AuditQuery) => call<AuditRecord[]>("list_audit", { query }),
  verifyAudit: () => call<ChainStatus>("verify_audit"),
  listBackups: () => call<BackupFile[]>("list_backups"),
  createBackup: () => call<BackupFile>("create_backup"),
  stageRestore: (name: string, password: string) => call<void>("stage_restore", { name, password }),
  cancelRestore: () => call<boolean>("cancel_restore"),
  deleteBackup: (name: string) => call<void>("delete_backup", { name }),
  listNetworks: () => call<AuthorizedNetwork[]>("list_networks"),
  addNetwork: (cidr: string, label: string) => call<AuthorizedNetwork>("add_network", { cidr, label }),
  removeNetwork: (id: number) => call<void>("remove_network", { id }),

  listDevices: () => call<Device[]>("list_devices"),
  createDevice: (input: DeviceInput) => call<Device>("create_device", { input }),
  updateDevice: (id: number, input: DeviceInput) => call<Device>("update_device", { id, input }),
  deleteDevices: (ids: number[]) => call<number>("delete_devices", { ids }),
  setDevicesEnabled: (ids: number[], enabled: boolean) => call<number>("set_devices_enabled", { ids, enabled }),
  moveDevices: (ids: number[], groupId: number | null) => call<number>("move_devices", { ids, groupId }),
  listChannels: (deviceId: number | null) => call<Channel[]>("list_channels", { deviceId }),
  createChannel: (deviceId: number, input: ChannelInput) => call<Channel>("create_channel", { deviceId, input }),
  updateChannel: (id: number, input: ChannelInput) => call<Channel>("update_channel", { id, input }),
  /** Sets the PTZ choice by hand: true = has PTZ, false = none, null = automatic. */
  setChannelPtz: (channelId: number, value: boolean | null) => call<Channel>("set_channel_ptz", { channelId, value }),
  /** Renames a camera, on its recorder too where possible. */
  renameChannel: (id: number, name: string) => call<{ channel: Channel; on_device: boolean; device_message: string }>("rename_channel", { id, name }),
  deleteChannel: (id: number) => call<void>("delete_channel", { id }),
  generateChannels: (deviceId: number, first: number, count: number) =>
    call<SyncResult>("generate_channels", { deviceId, first, count }),
  listGroups: () => call<DeviceGroup[]>("list_groups"),
  createGroup: (input: GroupInput) => call<DeviceGroup>("create_group", { input }),
  updateGroup: (id: number, input: GroupInput) => call<DeviceGroup>("update_group", { id, input }),
  deleteGroup: (id: number) => call<void>("delete_group", { id }),
  testConnection: (request: TestRequest) => call<TestResult>("test_connection", { request }),
  probeDevice: (deviceId: number) => call<SyncResult>("probe_device", { deviceId }),
  discoverDevices: () => call<{ devices: DiscoveredEntry[] }>("discover_devices"),
  scanNetwork: (cidr: string) => call<{ devices: DiscoveredEntry[] }>("scan_network", { cidr }),
  exportInventory: () => call<string>("export_inventory"),
  importInventory: (text: string) => call<ImportResult>("import_inventory", { text }),
  importVendorDevices: (request: VendorImportRequest) => call<VendorImportResult>("import_vendor_devices", { request }),
  moveChannels: (ids: number[], groupId: number | null) => call<number>("move_channels", { ids, groupId }),
  /** Empty ids = every enabled Dahua and Hikvision device. */
  /** Recordings stored on the recorder (NVR / DVR), up to 7 days. Times are local "YYYY-MM-DDThh:mm:ss". */
  /** `background` (the calendar's day marks) lets the operator's own searches on the same recorder go first. */
  searchDeviceRecordings: (channelId: number, from: string, to: string, background = false) =>
    call<DeviceRecordings>("search_device_recordings", { channelId, from, to, background }),
  /** `speed` is asked of the recorder (RTSP Scale): 0.25, 0.5, 1, 2, 4 or 8. A recorder may ignore it. */
  openDevicePlayback: (channelId: number, profile: StreamProfile, start: string, end?: string, speed = 1) =>
    call<DevicePlaybackTicket>("open_device_playback", { request: { channel_id: channelId, profile, start, end, speed } }),
  /** Copies a clip (up to 4 h) from the recorder into the exports folder; runs in the background at about real time. */
  /** `path`: where to save (from the "Save as" dialog); omitted: the clip folder. */
  exportDeviceClip: (channelId: number, start: string, end: string, profile: StreamProfile = "main", speed = 1, path?: string) =>
    call<DeviceExportJob>("export_device_clip", { request: { channel_id: channelId, profile, start, end, speed, path } }),
  listDeviceExports: () => call<DeviceExportJob[]>("list_device_exports"),
  cancelDeviceExport: (id: number) => call<void>("cancel_device_export", { id }),
  /** Opens Explorer with the exported file selected. */
  revealDeviceExport: (id: number) => call<void>("reveal_device_export", { id }),
  syncDeviceTime: (ids: number[]) => call<TimeSyncReport>("sync_device_time", { ids }),
  enableDeviceNtp: (ids: number[], server: string, intervalMinutes?: number) =>
    call<NtpOutcome[]>("enable_device_ntp", { request: { ids, server, interval_minutes: intervalMinutes } }),

  cameraTree: () => call<CameraTree>("camera_tree"),
  openStream: (channelId: number, profile: StreamProfile) => call<StreamTicket>("open_stream", { channelId, profile }),
  retryStream: (channelId: number) => call<void>("retry_stream", { channelId }),
  streamStats: () => call<EngineStats>("stream_stats"),
  listLayouts: () => call<Layout[]>("list_layouts"),
  saveLayout: (id: number | null, input: LayoutInput) => call<number>("save_layout", { id, input }),
  deleteLayout: (id: number) => call<void>("delete_layout", { id }),
  reorderLayouts: (ids: number[]) => call<void>("reorder_layouts", { ids }),
  getPreference: (key: string) => call<string | null>("get_preference", { key }),
  setPreference: (key: string, value: string) => call<void>("set_preference", { key, value }),

  ptzCapabilities: (channelId: number) => call<PtzCapabilities>("ptz_capabilities", { channelId }),
  ptzMove: (channelId: number, pan: number, tilt: number, zoom: number) =>
    call<void>("ptz_move", { channelId, pan, tilt, zoom }),
  ptzStop: (channelId: number) => call<void>("ptz_stop", { channelId }),
  ptzPresets: (channelId: number) => call<Preset[]>("ptz_presets", { channelId }),
  ptzGotoPreset: (channelId: number, presetToken: string) => call<void>("ptz_goto_preset", { channelId, presetToken }),
  ptzSetPreset: (channelId: number, name: string) => call<string>("ptz_set_preset", { channelId, name }),
  ptzRemovePreset: (channelId: number, presetToken: string) =>
    call<void>("ptz_remove_preset", { channelId, presetToken }),
  /** Current [pan, tilt, zoom] (Dahua channels); null when not reported or over ONVIF. */
  ptzPosition: (channelId: number) => call<[number, number, number] | null>("ptz_position", { channelId }),
  /** Moves to an absolute position in the camera's own units (Dahua channels only). */
  ptzMoveAbsolute: (channelId: number, pan: number, tilt: number, zoom: number) =>
    call<void>("ptz_move_absolute", { channelId, pan, tilt, zoom }),

  listEvents: (filter: EventFilter) => call<VmsEvent[]>("list_events", { filter }),
  eventCounts: () => call<EventCounts>("event_counts"),
  acknowledgeEvent: (id: number) => call<VmsEvent>("acknowledge_event", { id }),
  acknowledgeAllEvents: (upToId: number) => call<number>("acknowledge_all_events", { upToId }),
  /** Acknowledges the open events the filter matches, up to `upToId` (needs channels.all). */
  acknowledgeMatchingEvents: (upToId: number, filter: Omit<EventFilter, "limit" | "offset" | "unacknowledged_only">) =>
    call<number>("acknowledge_all_events", { upToId, filter }),

  dashboard: () => call<Dashboard>("dashboard"),
  /** null while the start-up check is still running. */
  decoderCapability: () => call<DecoderCapability | null>("decoder_capability"),
  diagnostics: () => call<Diagnostics>("diagnostics"),
  /** Which cameras are recording on their recorders (live.view or playback.view; camera-scoped). */
  recordingHealth: () => call<RecordingHealthReport>("recording_health"),

  listStorageLocations: () => call<StorageLocation[]>("list_storage_locations"),
  addStorageLocation: (input: LocationInput) => call<number>("add_storage_location", { input }),
  updateStorageLocation: (id: number, input: LocationInput) => call<void>("update_storage_location", { id, input }),
  removeStorageLocation: (id: number) => call<void>("remove_storage_location", { id }),
  runRetention: () => call<number>("run_retention"),

  recordingChannels: () => call<RecordableChannel[]>("recording_channels"),
  recordingStatus: () => call<RecordingStatus>("recording_status"),
  startRecording: (channelId: number, profile: StreamProfile) => call<void>("start_recording", { channelId, profile }),
  stopRecording: (channelId: number) => call<boolean>("stop_recording", { channelId }),
  setRecordingSchedule: (channelId: number, input: ScheduleInput) =>
    call<void>("set_recording_schedule", { channelId, input }),

  searchRecordings: (query: RecordingQuery) => call<Recording[]>("search_recordings", { query }),
  recordingIndex: (id: number) => call<RecordingIndex>("recording_index", { id }),
  readRecording: (id: number, offset: number, length: number) =>
    call<ArrayBuffer>("read_recording", { id, offset, length }),
  exportRecording: (id: number) => call<ExportResult>("export_recording", { id }),
  verifyRecording: (id: number) => call<VerifyResult>("verify_recording", { id }),
  deleteRecordings: (ids: number[]) => call<number>("delete_recordings", { ids }),
};
