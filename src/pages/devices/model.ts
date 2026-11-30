// Device Manager logic without React: status buckets, counts, filtering,
// sorting, paging and form validation. Every value comes from the device
// list returned by the backend (list_devices).

import type { Device, DeviceGroup, DeviceInput } from "../../services/api";

/** Status bucket used by the header counts and the status filter. */
export type Bucket = "online" | "offline" | "unknown" | "disabled";

/**
 * Online: the device answered (for Dahua / Hikvision: accepted Sentravue's
 * login). Offline: offline, login rejected or error, each with its reason
 * in status_detail. Not checked: never reached yet. Disabled: switched off
 * by an operator.
 */
export function bucketOf(d: Pick<Device, "enabled" | "status">): Bucket {
  if (!d.enabled) return "disabled";
  if (d.status === "online") return "online";
  if (d.status === "offline" || d.status === "auth_failed" || d.status === "error") return "offline";
  return "unknown";
}

export interface Counts {
  all: number;
  online: number;
  offline: number;
  unknown: number;
  disabled: number;
}

export function countDevices(devices: Array<Pick<Device, "enabled" | "status">>): Counts {
  const c: Counts = { all: devices.length, online: 0, offline: 0, unknown: 0, disabled: 0 };
  for (const d of devices) c[bucketOf(d)]++;
  return c;
}

/** Status shown in the table: disabled devices say so instead of their last state. */
export function displayStatus(d: Pick<Device, "enabled" | "status">): string {
  return d.enabled ? d.status : "disabled";
}

export type SortKey = "name" | "host" | "kind" | "model" | "port" | "channels" | "status" | "location" | "serial";

const STATUS_ORDER: Record<Bucket, number> = { offline: 0, unknown: 1, online: 2, disabled: 3 };

/** Sorts IPv4 addresses numerically, host names alphabetically after them. */
export function hostKey(host: string): string {
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host.trim());
  if (!m) return `1${host.toLowerCase()}`;
  return `0${m
    .slice(1)
    .map((n) => n.padStart(3, "0"))
    .join(".")}`;
}

export function groupPath(groups: DeviceGroup[], id: number | null): string {
  if (id === null) return "";
  const byId = new Map(groups.map((g) => [g.id, g]));
  const parts: string[] = [];
  let g = byId.get(id);
  for (let guard = 0; g && guard < 32; guard++) {
    parts.unshift(g.name);
    g = g.parent_id === null ? undefined : byId.get(g.parent_id);
  }
  return parts.join(" › ");
}

export interface Query {
  text: string;
  bucket: Bucket | "all";
  kind: string; // "" = all
  groupIds: Set<number> | null; // null = all locations; empty set = ungrouped only
  sort: { key: SortKey; dir: "asc" | "desc" };
}

export function filterDevices(devices: Device[], groups: DeviceGroup[], q: Query): Device[] {
  const text = q.text.trim().toLowerCase();
  const out = devices.filter((d) => {
    if (q.bucket !== "all" && bucketOf(d) !== q.bucket) return false;
    if (q.kind && d.kind !== q.kind) return false;
    if (q.groupIds !== null) {
      if (q.groupIds.size === 0 ? d.group_id !== null : d.group_id === null || !q.groupIds.has(d.group_id)) return false;
    }
    if (text === "") return true;
    return [d.name, d.host, d.manufacturer, d.model, d.serial_number, d.notes, d.status_detail, groupPath(groups, d.group_id)].some((v) => v.toLowerCase().includes(text));
  });
  const dir = q.sort.dir === "asc" ? 1 : -1;
  const key = (d: Device): string | number => {
    switch (q.sort.key) {
      case "name":
        return d.name.toLowerCase();
      case "host":
        return hostKey(d.host);
      case "kind":
        return d.kind;
      case "model":
        return `${d.manufacturer} ${d.model}`.toLowerCase();
      case "port":
        return d.http_port * 100000 + d.rtsp_port;
      case "channels":
        return d.channel_count;
      case "status":
        return STATUS_ORDER[bucketOf(d)];
      case "location":
        return groupPath(groups, d.group_id).toLowerCase() || "￿";
      case "serial":
        return d.serial_number.toLowerCase();
    }
  };
  return out.sort((a, b) => {
    const ka = key(a);
    const kb = key(b);
    if (ka < kb) return -dir;
    if (ka > kb) return dir;
    return hostKey(a.host) < hostKey(b.host) ? -1 : 1;
  });
}

export function paginate<T>(items: T[], page: number, size: number): { rows: T[]; page: number; pages: number } {
  const pages = Math.max(1, Math.ceil(items.length / size));
  const p = Math.min(Math.max(1, page), pages);
  return { rows: items.slice((p - 1) * size, p * size), page: p, pages };
}

/** All ids of `id` and the groups below it. */
export function descendantIds(groups: DeviceGroup[], id: number): Set<number> {
  const set = new Set([id]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const g of groups) {
      if (g.parent_id !== null && set.has(g.parent_id) && !set.has(g.id)) {
        set.add(g.id);
        grew = true;
      }
    }
  }
  return set;
}

// ---- validation -------------------------------------------------------------

const IPV4 = /^(25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(\.(25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)){3}$/;
const HOSTNAME = /^(?=.{1,253}$)([a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)(\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$/;

export function validHost(host: string): boolean {
  const h = host.trim();
  if (h === "") return false;
  if (/^[\d.]+$/.test(h)) return IPV4.test(h);
  if (h.includes(":")) return /^[0-9a-fA-F:]+$/.test(h) && h.split(":").length >= 3;
  return HOSTNAME.test(h);
}

export function validPort(p: number): boolean {
  return Number.isInteger(p) && p >= 1 && p <= 65535;
}

export type FormErrors = Partial<Record<"name" | "host" | "http_port" | "rtsp_port" | "username" | "password", string>>;

export function validateDevice(form: DeviceInput, opts: { isNew: boolean; passwordTouched: boolean }): FormErrors {
  const e: FormErrors = {};
  if (form.name.trim() === "") e.name = "Enter a device name.";
  else if (form.name.length > 128) e.name = "Use at most 128 characters.";
  if (form.host.trim() === "") e.host = "Enter an IP address or host name.";
  else if (!validHost(form.host)) e.host = "Enter a complete IPv4 address (e.g. 192.0.2.32) or a host name.";
  if (!validPort(form.http_port)) e.http_port = "Port must be 1 to 65535.";
  if (!validPort(form.rtsp_port)) e.rtsp_port = "Port must be 1 to 65535.";
  if (form.driver !== "rtsp" && form.username.trim() === "") e.username = "Enter the device's user name.";
  // A new device needs a password (RTSP-only cameras may have none). When
  // editing, an untouched password field keeps the stored one.
  if (opts.isNew && form.driver !== "rtsp" && (form.password ?? "") === "") e.password = "Enter the device's password.";
  if (!opts.isNew && opts.passwordTouched && form.driver !== "rtsp" && (form.password ?? "") === "") e.password = "Enter the new password, or close without saving to keep the stored one.";
  return e;
}

/** Device clock offset for display, or null if never checked. */
export function formatSkew(secs: number | null | undefined): { text: string; warn: boolean } | null {
  if (secs === null || secs === undefined) return null;
  const a = Math.abs(secs);
  const sign = secs > 0 ? "+" : secs < 0 ? "−" : "";
  const text = a < 60 ? `${sign}${a} s` : a < 3600 ? `${sign}${Math.round(a / 60)} min` : a < 86400 ? `${sign}${(a / 3600).toFixed(1)} h` : `${sign}${Math.round(a / 86400)} d`;
  return { text, warn: a >= 30 };
}
