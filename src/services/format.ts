// Display formatting helpers.

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined) return "Not available";
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value >= 100 || unit === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[unit]}`;
}

export function formatBitrate(kbps: number): string {
  if (kbps >= 1000) return `${(kbps / 1000).toFixed(1)} Mbps`;
  return `${kbps} kbps`;
}

export function formatDuration(seconds: number): string {
  const d = Math.floor(seconds / 86400);
  const h = Math.floor((seconds % 86400) / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m`;
  return `${Math.floor(seconds)}s`;
}

const DATE_TIME = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

export function formatDateTime(iso: string | null | undefined): string {
  if (!iso) return "Never";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : DATE_TIME.format(d);
}

export function formatRelative(iso: string | null | undefined, now = Date.now()): string {
  if (!iso) return "Never";
  const t = new Date(iso).getTime();
  if (Number.isNaN(t)) return iso;
  const seconds = Math.max(0, Math.round((now - t) / 1000));
  if (seconds < 60) return "Just now";
  if (seconds < 3600) return `${Math.floor(seconds / 60)} min ago`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)} h ago`;
  return `${Math.floor(seconds / 86400)} d ago`;
}

export function percent(part: number, total: number): number {
  return total > 0 ? Math.round((part / total) * 100) : 0;
}

const EVENT_KIND: Record<string, string> = {
  device_offline: "Device offline",
  device_online: "Device online",
  device_auth_failed: "Login rejected",
  video_loss: "Video loss",
  video_restored: "Video restored",
  stream_error: "Stream error",
  storage_warning: "Storage warning",
  storage_critical: "Storage critical",
  recording_error: "Recording error",
  motion: "Motion",
  device_event: "Device event",
  clock_skew: "Device clock offset",
  decoder_support: "H.265 decoding",
  app_recovered: "Display recovered",
  // Recording health (checked on the recorders).
  recording_missing: "Not recording",
  recording_restored: "Recording again",
  recorder_disk_error: "Recorder disk error",
  recorder_disk_full: "Recorder disk full",
  recorder_no_disk: "Recorder has no disk",
  recorder_disk_ok: "Recorder disk OK",
  // Alarms reported by the recorders themselves (source "device").
  device_video_loss: "Video loss (recorder)",
  tamper: "Tampering",
  alarm_input: "Alarm input",
  disk_full: "Disk full",
  disk_error: "Disk error",
  illegal_access: "Illegal access",
  ip_conflict: "IP conflict",
  network_down: "Network down",
  record_failure: "Recording failed",
  line_cross: "Line crossing",
  intrusion: "Intrusion",
  face: "Face",
  alarm_subscription_refused: "Alarms refused by recorder",
};

/** Event kinds that recorders report as alarms, in the order the Events filter lists them. */
export const RECORDER_ALARM_KINDS = ["motion", "device_video_loss", "tamper", "alarm_input", "line_cross", "intrusion", "face", "disk_full", "disk_error", "record_failure", "illegal_access", "ip_conflict", "network_down", "alarm_subscription_refused"];

/** Conditions that last (offline, no video, not recording, disk problem). */
const LASTING_KINDS = new Set(["device_offline", "device_auth_failed", "video_loss", "stream_error", "device_video_loss", "recording_missing", "recorder_disk_error", "recorder_disk_full", "recorder_no_disk"]);

/** Conditions the backend keeps checking, so an open one is really still going on. */
const WATCHED_KINDS = new Set(["device_offline", "device_auth_failed", "recording_missing", "recorder_disk_error", "recorder_disk_full", "recorder_no_disk"]);

/** "45 s", "43 min", "2 h 5 min", "3 d 4 h". */
export function humanDuration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 86400) {
    const m = Math.floor((s % 3600) / 60);
    return `${Math.floor(s / 3600)} h${m ? ` ${m} min` : ""}`;
  }
  const h = Math.floor((s % 86400) / 3600);
  return `${Math.floor(s / 86400)} d${h ? ` ${h} h` : ""}`;
}

/**
 * The period of a lasting condition, from its event or from the event that
 * ended it: "10:02 → 10:45 (43 min)", or "since 10:02 (still)" while it lasts.
 * Null for one-off events.
 */
export function eventPeriod(e: { kind: string; occurred_at: string; details: string }): string | null {
  let d: { started_at?: string; ended_at?: string } = {};
  try {
    d = JSON.parse(e.details || "{}");
  } catch {
    // Older events may carry no JSON.
  }
  const span = (from: string, to: string) => `${formatDateTime(from)} → ${formatDateTime(to)} (${humanDuration(Date.parse(to) - Date.parse(from))})`;
  if (d.started_at) return span(d.started_at, e.occurred_at);
  if (!LASTING_KINDS.has(e.kind)) return null;
  if (d.ended_at) return span(e.occurred_at, d.ended_at);
  // "Still" only where Sentravue keeps checking; a camera's video loss is seen
  // only while it is shown, so its end may simply not have been watched.
  if (!WATCHED_KINDS.has(e.kind)) return `from ${formatDateTime(e.occurred_at)}`;
  return `since ${formatDateTime(e.occurred_at)} (still ${humanDuration(Date.now() - Date.parse(e.occurred_at))})`;
}

export function eventKindLabel(kind: string): string {
  return EVENT_KIND[kind] ?? kind;
}

const DEVICE_KIND: Record<string, string> = {
  ip_camera: "IP camera",
  nvr: "NVR",
  dvr: "DVR",
  hybrid_dvr: "Hybrid DVR",
};

export function deviceKindLabel(kind: string): string {
  return DEVICE_KIND[kind] ?? kind;
}

const DRIVER: Record<string, string> = {
  auto: "Automatic",
  onvif: "ONVIF",
  rtsp: "Generic RTSP",
  dahua: "Dahua (RTSP + ONVIF)",
  hikvision: "Hikvision (RTSP + ONVIF)",
};

export function driverLabel(driver: string): string {
  return DRIVER[driver] ?? driver;
}

/** Triggers a browser download of text content. */
export function downloadText(filename: string, text: string, mime = "application/json") {
  const url = URL.createObjectURL(new Blob([text], { type: mime }));
  downloadUrl(filename, url);
  window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

export function downloadBlob(filename: string, blob: Blob) {
  const url = URL.createObjectURL(blob);
  downloadUrl(filename, url);
  window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

function downloadUrl(filename: string, url: string) {
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
}

/** Makes a string safe to use as a file name on Windows. */
export function safeFileName(name: string): string {
  const cleaned = name.replace(/[<>:"/\\|?*\x00-\x1f]/g, "_").replace(/[. ]+$/, "").trim();
  return cleaned.length > 0 ? cleaned.slice(0, 120) : "file";
}
