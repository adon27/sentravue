// Home: welcome banner, modules, today at a glance, system overview,
// resources and recent events (layout: docs/design/home-reference.webp).
// Every figure is read from the backend (dashboard); nothing is estimated
// or hard-coded. Items in the reference with no data behind them (build
// test progress, people count, peak activity, uptime percentage, campus
// photograph) are left out.

import {
  Bell,
  BellRing,
  CalendarClock,
  Check,
  ChevronRight,
  CirclePlay,
  Cctv,
  CircleDot,
  Cpu,
  FileBarChart,
  HardDrive,
  LayoutGrid,
  MapPin,
  MemoryStick,
  Move,
  RefreshCw,
  Route,
  ScrollText,
  Server,
  Timer,
  TriangleAlert,
  UserCog,
  UsersRound,
} from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, type Device, type RecordingHealthReport } from "../services/api";
import { eventKindLabel, formatDateTime, formatBytes, formatDuration, formatRelative, percent } from "../services/format";
import { useApp, type PageId } from "../services/store";
import { usePolling } from "../hooks";
import { statusChangeText, useStatusChanges, type StatusChange } from "../services/liveStatus";
import { Logo } from "../components/Logo";
import { cx, EmptyState, IconButton, Modal, Notice, Spinner, StatusDot, statusLabel, statusTone, Table, Td, Th, UnavailableBadge } from "../components/ui";

interface Module {
  label: string;
  text: string;
  icon: ReactNode;
  page?: PageId;
  permissions?: string[];
  unavailable?: boolean;
}

const MODULES: Module[] = [
  { label: "Live View", text: "Real-time monitoring of all cameras", icon: <Cctv size={21} />, page: "live", permissions: ["live.view"] },
  { label: "Playback", text: "Search, review and export recordings", icon: <CirclePlay size={21} />, page: "playback", permissions: ["playback.view"] },
  { label: "Events & Alerts", text: "Alarms and event acknowledgement", icon: <BellRing size={21} />, page: "events", permissions: ["events.view"] },
  { label: "Devices", text: "Add and manage cameras, NVRs and DVRs", icon: <Server size={21} />, page: "devices", permissions: ["devices.view"] },
  { label: "PTZ", text: "Pan, tilt, zoom and presets", icon: <Move size={21} />, page: "ptz", permissions: ["ptz.control"] },
  { label: "Recordings", text: "Schedules and recorded files", icon: <CalendarClock size={21} />, page: "recordings", permissions: ["recording.manage"] },
  { label: "Users", text: "Users, roles and camera access", icon: <UserCog size={21} />, page: "users", permissions: ["users.manage"] },
  { label: "Logs", text: "Tamper-evident audit log", icon: <ScrollText size={21} />, page: "logs", permissions: ["audit.view"] },
  { label: "Tour & Task", text: "Camera tours, by hand or on a schedule", icon: <Route size={21} />, page: "tour", permissions: ["layouts.shared"] },
  { label: "Video Wall", text: "Views on other screens", icon: <LayoutGrid size={21} />, unavailable: true },
  { label: "People Counting", text: "Needs camera analytics support", icon: <UsersRound size={21} />, unavailable: true },
  { label: "Heat Map", text: "Needs camera analytics support", icon: <MapPin size={21} />, unavailable: true },
  { label: "Reports", text: "Not available yet", icon: <FileBarChart size={21} />, unavailable: true },
];

function Kpi({ icon, label, value, sub, tone }: { icon: ReactNode; label: string; value: ReactNode; sub?: ReactNode; tone?: "crit" | "warn" }) {
  return (
    <div className="rounded-[14px] border border-line bg-surface px-4 py-3.5">
      <span aria-hidden className="text-accent">
        {icon}
      </span>
      {/* Label and value are adjacent text so "Active streams 16" reads as one. */}
      <div className="mt-2 text-[12.5px] text-muted">{label}</div>
      <div className={cx("tabular text-[28px] leading-tight font-semibold", tone === "crit" ? "text-crit" : tone === "warn" ? "text-warn" : "text-fg")}>{value}</div>
      {sub && <div className="text-[11.5px] text-faint">{sub}</div>}
    </div>
  );
}

function Bar({ icon, label, used, total, text }: { icon: ReactNode; label: string; used: number; total: number; text?: string }) {
  const p = percent(used, total);
  const tone = p >= 95 ? "bg-crit" : p >= 85 ? "bg-warn" : "bg-accent";
  return (
    <div className="grid grid-cols-[20px_72px_1fr_44px] items-center gap-2 py-1.5 text-[13px]">
      <span aria-hidden className="text-muted">
        {icon}
      </span>
      <span>{label}</span>
      <div className="h-2 overflow-hidden rounded-full bg-c-highest" role="meter" aria-valuenow={p} aria-valuemin={0} aria-valuemax={100} aria-label={`${label}${text ? ` (${text})` : ""}`} title={text}>
        <div className={cx("h-full rounded-full", tone)} style={{ width: `${p}%` }} />
      </div>
      <span className="tabular text-right font-medium">{p}%</span>
    </div>
  );
}

interface Item {
  name: string;
  status: string;
  detail: string;
  /** When it went down (from a push) or when it was last seen (from the snapshot). */
  since: string | null;
  sinceKind: "changed" | "seen";
  enabled: boolean;
}
export interface Snapshot {
  devices: Map<number, Item>;
  channels: Map<number, Item>;
}

// An empty recorder slot ("no_camera") is not a camera that went down.
/** Exported for tests. */
export const isDown = (i: Item) => i.enabled && i.status !== "online" && i.status !== "unknown" && i.status !== "no_camera";

/**
 * One pushed change applied to the snapshot. Only ids already in the user's
 * (scope-filtered) lists are updated; unknown ids are ignored, never added.
 * Exported for tests.
 */
export function applyChange(s: Snapshot, c: StatusChange): Snapshot {
  const map = c.kind === "device" ? s.devices : s.channels;
  const cur = map.get(c.id);
  if (!cur) return s;
  const next = new Map(map);
  next.set(c.id, { ...cur, status: c.status, detail: c.detail, since: c.at, sinceKind: "changed" });
  return c.kind === "device" ? { ...s, devices: next } : { ...s, channels: next };
}

/** A fresh backend snapshot, keeping the reason and time a push gave for items whose status is unchanged. */
function mergeSnapshot(fresh: Snapshot, prev: Snapshot): Snapshot {
  const keep = (f: Map<number, Item>, p: Map<number, Item>) => {
    const out = new Map(f);
    for (const [id, item] of f) {
      const old = p.get(id);
      if (old && old.status === item.status && old.sinceKind === "changed") out.set(id, { ...item, detail: old.detail || item.detail, since: old.since, sinceKind: "changed" });
    }
    return out;
  };
  return { devices: keep(fresh.devices, prev.devices), channels: keep(fresh.channels, prev.channels) };
}

const EMPTY: Snapshot = { devices: new Map(), channels: new Map() };

/**
 * What is offline right now, with the reason. Rebuilt from the backend on
 * every Home refresh (`refreshKey`); vms://status pushes are applied on top
 * in between, one functional update per push so a burst is never lost.
 */
function OfflineNow({ refreshKey }: { refreshKey: unknown }) {
  const [snap, setSnap] = useState<Snapshot>(EMPTY);
  const [lastChange, setLastChange] = useState<StatusChange | null>(null);
  const snapRef = useRef(snap);
  snapRef.current = snap;
  // Pushes that arrive while a snapshot is being fetched are applied again on top of it.
  const pending = useRef<StatusChange[]>([]);
  const generation = useRef(0);

  useEffect(() => {
    const mine = ++generation.current;
    pending.current = [];
    void Promise.all([api.listDevices().catch(() => null), api.cameraTree().catch(() => null)]).then(([devices, tree]) => {
      if (mine !== generation.current) return;
      const fresh: Snapshot = { devices: new Map(), channels: new Map() };
      for (const d of devices ?? []) fresh.devices.set(d.id, { name: d.name, status: d.status, detail: d.status_detail, since: d.last_seen_at, sinceKind: "seen", enabled: d.enabled });
      for (const c of tree?.channels ?? []) fresh.channels.set(c.id, { name: c.name, status: c.status, detail: "", since: null, sinceKind: "seen", enabled: c.enabled });
      const changes = pending.current;
      pending.current = [];
      setSnap((prev) => changes.reduce(applyChange, mergeSnapshot(fresh, prev)));
    });
  }, [refreshKey]);

  useStatusChanges((c) => {
    pending.current.push(c);
    setSnap((prev) => applyChange(prev, c));
    const known = (c.kind === "device" ? snapRef.current.devices : snapRef.current.channels).has(c.id);
    if (known) setLastChange(c);
  });

  const list = [
    ...[...snap.devices].filter(([, i]) => isDown(i)).map(([id, i]) => ({ key: `device:${id}`, kind: "device" as const, ...i })),
    ...[...snap.channels].filter(([, i]) => isDown(i)).map(([id, i]) => ({ key: `channel:${id}`, kind: "channel" as const, ...i })),
  ];
  const lastName = lastChange ? (lastChange.kind === "device" ? snap.devices : snap.channels).get(lastChange.id)?.name : undefined;

  return (
    <div className="mt-3 border-t border-line pt-3">
      <div className="mb-1.5 flex items-center gap-2">
        <h3 className="flex-1 text-[13px] font-semibold">Offline now</h3>
        <span className={cx("tabular text-[11.5px]", list.length > 0 ? "text-crit" : "text-ok")}>{list.length > 0 ? `${list.length} offline` : "All online"}</span>
      </div>
      {list.length > 0 && (
        <ul className="grid max-h-48 gap-1 overflow-auto" aria-label="Offline recorders and cameras">
          {list.map((d) => (
            <li key={d.key} className="flex items-start gap-2 rounded-lg bg-c-low px-2.5 py-1.5">
              <StatusDot tone={statusTone(d.status)} className="mt-1.5 shrink-0" />
              <div className="min-w-0 flex-1">
                <div className="truncate text-[12.5px] font-medium">
                  {d.name} <span className="font-normal text-faint">· {d.kind === "device" ? "NVR / DVR" : "Camera"}</span>
                </div>
                <div className="truncate text-[11px] text-muted" title={d.detail}>
                  {d.detail || statusLabel(d.status)}
                  {d.since && ` · ${d.sinceKind === "changed" ? "since" : "last seen"} ${formatRelative(d.since)}`}
                </div>
              </div>
            </li>
          ))}
        </ul>
      )}
      <p role="status" className="mt-1.5 text-[11px] text-faint">
        {lastChange ? statusChangeText(lastChange, lastName) : ""}
      </p>
    </div>
  );
}

// ---- recording health ----------------------------------------------------------

const DISK_WORDS: Record<string, string> = {
  ok: "OK",
  full_overwriting: "Full, overwriting oldest",
  full: "Full, not overwriting",
  no_disk: "No disk",
  error: "Disk error",
  unformatted: "Not formatted",
  unknown: "Not read",
};
const diskHealthy = (s: string) => s === "ok" || s === "full_overwriting";

interface Problem {
  key: string;
  what: string;
  recorder: string;
  reason: string;
  lastEnd: string | null;
}

/**
 * The "Recording to NVR / DVR" figure. Right after a start the check goes
 * through the recorders one by one; until each has had its turn the card says
 * "Checking…" rather than showing a low count. Exported for tests.
 */
export function recordingKpi(r: RecordingHealthReport | null): { value: string; sub: string; tone?: "crit"; checking: boolean } {
  if (!r) return { value: "–", sub: "Checking…", checking: true };
  if (!r.enabled) return { value: "–", sub: "Recording check is off (Settings)", checking: false };
  const s = r.summary;
  const total = s.channels_ok + s.channels_missing + s.channels_unknown;
  // Cameras of recorders not reached yet in this run (not: recorder did not answer).
  const pending = r.devices.filter((d) => d.state === "pending").reduce((n, d) => n + d.channels.length, 0);
  const missing = s.channels_missing > 0 ? `${s.channels_missing} not recording` : "";
  if (pending > 0 && s.channels_missing === 0)
    return {
      value: "Checking…",
      // Nothing checked yet: say so, rather than "0 checked, all recording".
      sub: total - pending === 0 ? `starting the check of ${total} cameras` : `${total - pending} of ${total} cameras checked so far, all recording`,
      checking: true,
    };
  const unknown = s.channels_unknown - pending;
  const parts = [missing, unknown > 0 ? `${unknown} could not be checked` : "", pending > 0 ? `${pending} still to check` : ""].filter(Boolean);
  return {
    value: `${s.channels_ok} / ${total}`,
    sub: parts.length ? parts.join(", ") : "all recording",
    tone: s.channels_missing > 0 ? "crit" : undefined,
    checking: pending > 0,
  };
}

/** Problems worth an operator's attention, cameras first. Exported for tests. */
export function recordingProblems(r: RecordingHealthReport): Problem[] {
  const out: Problem[] = [];
  for (const d of r.devices) {
    for (const c of d.channels) {
      if (c.recording === "missing") out.push({ key: `c${c.channel_id}`, what: c.name, recorder: d.device_name, reason: c.reason, lastEnd: c.last_recording_end });
    }
  }
  for (const d of r.devices) {
    if (d.disk && d.disk.status !== "unknown" && !diskHealthy(d.disk.status)) out.push({ key: `d${d.device_id}`, what: DISK_WORDS[d.disk.status] ?? d.disk.status, recorder: d.device_name, reason: d.disk.detail, lastEnd: null });
    else if (d.state === "problem" && !d.channels.some((c) => c.recording === "missing")) out.push({ key: `p${d.device_id}`, what: "Recorder", recorder: d.device_name, reason: d.detail, lastEnd: null });
  }
  return out;
}

/**
 * Which cameras are recording on their recorders (owner: "if any device not
 * recording, need to report"). The backend checks every few minutes; this
 * card reads its last result every 3 minutes and at once on a recording event.
 */
function RecordingCard({ eventTick }: { eventTick: number }) {
  const openSettings = useApp((s) => s.openSettings);
  const can = useApp((s) => s.can);
  const health = usePolling(() => api.recordingHealth(), 180_000);
  const reload = health.reload;
  useEffect(() => {
    if (eventTick > 0) void reload();
  }, [eventTick, reload]);

  const r = health.data;
  let body: ReactNode;
  if (!r) body = health.error ? <p className="text-xs text-crit">{health.error}</p> : <p className="text-xs text-muted">Loading…</p>;
  else if (!r.enabled)
    body = (
      <p className="text-xs text-muted">
        The recording check is turned off.{" "}
        {can("settings.manage") && (
          <button type="button" className="min-h-6 font-medium text-accent underline underline-offset-2 hover:no-underline" onClick={() => openSettings("general")}>
            Turn it on in Settings
          </button>
        )}
      </p>
    );
  else if (r.devices.length === 0) body = <p className="text-xs text-muted">No recorder that CUL VMS can check (Dahua or Hikvision) is added.</p>;
  else {
    const s = r.summary;
    const problems = recordingProblems(r);
    body = (
      <>
        <div className="grid grid-cols-[repeat(3,minmax(0,1fr))] gap-2">
          <div className="rounded-xl bg-c-low p-2.5">
            <div className="tabular text-xl font-semibold text-ok">{s.channels_ok}</div>
            <div className="text-[11.5px] text-muted">Recording</div>
          </div>
          <div className="rounded-xl bg-c-low p-2.5">
            <div className={cx("tabular text-xl font-semibold", s.channels_missing > 0 && "text-crit")}>{s.channels_missing}</div>
            <div className="text-[11.5px] text-muted">Not recording</div>
          </div>
          <div className="rounded-xl bg-c-low p-2.5">
            <div className={cx("text-[15px] font-semibold leading-7", s.disk_problems > 0 ? "text-crit" : "text-ok")}>{s.disk_problems > 0 ? `${s.disk_problems} problem${s.disk_problems > 1 ? "s" : ""}` : "OK"}</div>
            <div className="text-[11.5px] text-muted">Recorder disks</div>
          </div>
        </div>
        {s.channels_unknown > 0 && <p className="mt-1.5 text-[11.5px] text-faint">{s.channels_unknown} not checked (recorder did not answer).</p>}
        {problems.length > 0 && (
          <ul className="mt-2 grid max-h-56 gap-1 overflow-auto" aria-label="Recording problems">
            {problems.map((p) => (
              <li key={p.key} className="flex items-start gap-2 rounded-lg bg-c-low px-2.5 py-1.5">
                <StatusDot tone="crit" className="mt-1.5 shrink-0" />
                <div className="min-w-0 flex-1">
                  <div className="truncate text-[12.5px] font-medium">
                    {p.what} <span className="font-normal text-faint">· {p.recorder}</span>
                  </div>
                  <div className="truncate text-[11px] text-muted" title={p.reason}>
                    {p.reason || "Not recording"}
                    {p.lastEnd && ` · last recording ended ${formatDateTime(p.lastEnd)}`}
                  </div>
                </div>
              </li>
            ))}
          </ul>
        )}
      </>
    );
  }
  return (
    <section className="rounded-xl border border-line bg-surface p-4" aria-label="Recording">
      <h2 className="mb-3 text-[17px] font-semibold">Recording</h2>
      {body}
    </section>
  );
}

/**
 * "System healthy" or "Needs attention", with the reasons. Offline
 * recorders and cameras not recording count, not only the database and
 * storage. Exported for tests.
 */
export function systemHealth(i: { databaseOk: boolean; unreachableStorage: number; recordersOffline: number; recording: RecordingHealthReport | null }): { healthy: boolean; reasons: string[] } {
  const reasons: string[] = [];
  if (!i.databaseOk) reasons.push("Database not responding");
  if (i.recordersOffline > 0) reasons.push(`${i.recordersOffline} recorder${i.recordersOffline === 1 ? "" : "s"} offline`);
  const r = i.recording?.enabled ? i.recording.summary : null;
  if (r && r.channels_missing > 0) reasons.push(`${r.channels_missing} camera${r.channels_missing === 1 ? "" : "s"} not recording`);
  if (r && r.disk_problems > 0) reasons.push(`${r.disk_problems} recorder disk problem${r.disk_problems === 1 ? "" : "s"}`);
  if (i.unreachableStorage > 0) reasons.push(`${i.unreachableStorage} storage location${i.unreachableStorage === 1 ? "" : "s"} not reachable`);
  return { healthy: reasons.length === 0, reasons };
}

const RECORDER_KINDS = new Set(["nvr", "dvr", "hybrid_dvr"]);

/** Every NVR / DVR: reachable, cameras recording, disk. Opened from "System healthy". */
function RecorderHealthModal({ onClose }: { onClose: () => void }) {
  const report = usePolling(() => api.recordingHealth(), 60_000);
  const devices = usePolling(() => api.listDevices(), 60_000);
  const health = new Map((report.data?.devices ?? []).map((d) => [d.device_id, d]));
  const recorders: Device[] = (devices.data ?? []).filter((d) => RECORDER_KINDS.has(d.kind)).sort((a, b) => a.host.localeCompare(b.host, undefined, { numeric: true }));
  const loading = !devices.data && !devices.error;
  return (
    <Modal title="NVR / DVR health" onClose={onClose} width={900}>
      {loading ? (
        <Spinner label="Loading" />
      ) : devices.error ? (
        <Notice tone="crit">{devices.error}</Notice>
      ) : recorders.length === 0 ? (
        <EmptyState title="No NVR or DVR added" />
      ) : (
        <div className="max-h-[65vh] overflow-auto">
          <Table>
            <thead>
              <tr>
                <Th>Recorder</Th>
                <Th>Status</Th>
                <Th className="text-right">Cameras</Th>
                <Th>Recording</Th>
                <Th>Disk</Th>
                <Th>Checked</Th>
              </tr>
            </thead>
            <tbody>
              {recorders.map((d) => {
                const h = health.get(d.id);
                const ok = h?.channels.filter((c) => c.recording === "ok").length ?? 0;
                const missing = h?.channels.filter((c) => c.recording === "missing").length ?? 0;
                const disk = h?.disk;
                const diskBad = disk && disk.status !== "unknown" && !diskHealthy(disk.status);
                return (
                  <tr key={d.id}>
                    <Td>
                      <div className="font-medium">{d.name}</div>
                      <div className="tabular text-[11.5px] text-muted">{d.host}</div>
                    </Td>
                    <Td>
                      <span className="flex items-center gap-1.5">
                        <StatusDot tone={statusTone(d.enabled ? d.status : "disabled")} />
                        <span className={d.status === "online" || !d.enabled ? "" : "text-crit"}>{statusLabel(d.enabled ? d.status : "disabled")}</span>
                      </span>
                    </Td>
                    <Td className="tabular text-right">{d.channel_count}</Td>
                    <Td className={cx("tabular", missing > 0 ? "text-crit" : ok > 0 ? "text-ok" : "text-muted")}>
                      {!h || h.state === "not_checked" ? "Not checked" : h.state === "pending" ? "Checking…" : missing > 0 ? `${missing} not recording · ${ok} OK` : ok > 0 ? `All ${ok} recording` : "Unknown"}
                    </Td>
                    <Td className={cx(diskBad ? "text-crit" : "text-muted")}>
                      {!disk || disk.status === "unknown" ? "–" : `${DISK_WORDS[disk.status] ?? disk.status}${disk.free_percent !== null ? ` · ${Math.round(disk.free_percent)}% free` : ""}`}
                    </Td>
                    <Td className="whitespace-nowrap text-[11.5px] text-muted">{h?.checked_at ? formatRelative(h.checked_at) : "–"}</Td>
                  </tr>
                );
              })}
            </tbody>
          </Table>
        </div>
      )}
    </Modal>
  );
}

export function DashboardPage({ eventTick }: { eventTick: number }) {
  const go = useApp((s) => s.go);
  const can = useApp((s) => s.can);
  const status = useApp((s) => s.status);
  const { data, error, loading, reload } = usePolling(() => api.dashboard(), 5000);
  const [showRecorders, setShowRecorders] = useState(false);
  // Cameras recording on their NVR / DVR (from the regular recording check).
  const canRec = can("live.view") || can("playback.view");
  // Every 30 s while the check is still going through the recorders after a start, then every 3 min.
  const [recPending, setRecPending] = useState(true);
  const recHealth = usePolling(() => (canRec ? api.recordingHealth().catch(() => null) : Promise.resolve(null)), recPending ? 30_000 : 180_000, [canRec, recPending]);
  useEffect(() => {
    if (recHealth.data) setRecPending(recordingKpi(recHealth.data).checking);
  }, [recHealth.data]);

  // Online / offline changes are pushed by the backend: refresh the counts at once.
  useStatusChanges(() => void reload());

  useEffect(() => {
    if (eventTick > 0) void reload();
  }, [eventTick, reload]);

  if (loading && !data) return <Spinner label="Loading" />;
  if (!data)
    return (
      <div className="p-5">
        <Notice tone="crit">{error ?? "Home could not be loaded."}</Notice>
      </div>
    );

  const h = data.health;
  const memUsed = h.memory_total_bytes !== null && h.memory_available_bytes !== null ? h.memory_total_bytes - h.memory_available_bytes : null;
  const disks = data.storage.filter((s) => s.available && s.total_bytes !== null && s.free_bytes !== null);
  const diskTotal = disks.reduce((n, s) => n + (s.total_bytes ?? 0), 0);
  const diskFree = disks.reduce((n, s) => n + (s.free_bytes ?? 0), 0);
  const unreachable = data.storage.filter((s) => !s.available);
  const { healthy, reasons } = systemHealth({ databaseOk: h.database_ok, unreachableStorage: unreachable.length, recordersOffline: data.recorders.offline, recording: recHealth.data ?? null });
  const scoped = data.devices.total === 0 && data.storage.length === 0 && !can("devices.view");
  // Modules that are not built yet ("Soon") are not shown on Home.
  const modules = MODULES.filter((m) => !m.unavailable && (!m.permissions || m.permissions.some(can)));
  const ev = data.events;

  return (
    <div className="flex-1 overflow-y-auto overflow-x-hidden p-5 [&>*]:mx-auto [&>*]:max-w-[2400px]">
      {error && (
        <div className="mb-3">
          <Notice tone="warn">Showing the last values received. Refresh failed: {error}</Notice>
        </div>
      )}
      <div className="grid grid-cols-[minmax(0,1fr)] gap-4 xl:grid-cols-[minmax(0,1fr)_340px]">
        <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] content-start gap-4">
          {/* welcome */}
          <section
            className="relative overflow-hidden rounded-xl border border-[#2a4c8f] px-8 py-6"
            style={{ background: "radial-gradient(120% 140% at 85% 20%, #2b6fe6 0%, #173b78 38%, #0e1a33 75%)" }}
            aria-label="Welcome"
          >
            <div aria-hidden className="absolute -right-8 -top-10 h-80 w-80 rounded-full border-[40px] border-white/5" />
            <div aria-hidden className="absolute right-32 top-14 h-44 w-44 rounded-full border-[24px] border-white/[0.04]" />
            <div className="relative flex items-center gap-5">
              <Logo size={64} />
              <div className="min-w-0">
                <div className="text-lg font-medium text-[#b9cdf7]">Welcome to</div>
                <h1 className="text-[40px] leading-tight font-bold tracking-[-0.5px] text-white">CUL VMS</h1>
                <p className="text-[15px] text-[#dce7ff]">Centralised video management for CCTV recorders</p>
              </div>
            </div>
            <div className="relative mt-4 flex flex-wrap gap-2 text-[12px] text-[#dce7ff]">
              <span className="rounded-md bg-white/10 px-2 py-0.5">Version {h.version}</span>
              <span className="rounded-md bg-white/10 px-2 py-0.5">Running for {formatDuration(h.uptime_secs)}</span>
              {status && <span className="rounded-md bg-white/10 px-2 py-0.5">{status.full_name || status.product}</span>}
            </div>
          </section>

          {/* modules */}
          <div className="flex items-center justify-between">
            <h2 className="text-[19px] font-semibold">Modules</h2>
            <IconButton label="Refresh" size="md" onClick={() => void reload()}>
              <RefreshCw size={16} />
            </IconButton>
          </div>
          <div className="grid grid-cols-2 gap-2.5 lg:grid-cols-3 2xl:grid-cols-4">
            {modules.map((m, i) => {
              const badge = m.page === "events" && ev && ev.unacknowledged > 0 ? ev.unacknowledged : 0;
              const primary = i === 0 && !m.unavailable;
              return (
                <button
                  key={m.label}
                  type="button"
                  disabled={m.unavailable}
                  title={m.unavailable ? `${m.label}: not available yet` : undefined}
                  onClick={() => m.page && go(m.page)}
                  className={cx(
                    "flex min-h-[84px] items-start gap-3 rounded-[14px] border p-3.5 text-left transition-colors",
                    primary ? "border-[#4a8cff] bg-gradient-to-br from-[#2b6fe6] to-[#1d4fb8]" : m.unavailable ? "cursor-default border-line bg-surface" : "border-line bg-surface hover:border-line-strong hover:bg-c-low",
                  )}
                >
                  <span
                    aria-hidden
                    className={cx("flex h-10 w-10 shrink-0 items-center justify-center rounded-xl", primary ? "bg-white/20 text-white" : m.unavailable ? "bg-c text-disabled" : "bg-pc text-[var(--primary-text)]")}
                  >
                    {m.icon}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className={cx("flex items-center gap-1.5 text-[14.5px] font-medium", m.unavailable ? "text-muted" : primary ? "text-white" : "text-fg")}>
                      {m.label}
                      {m.unavailable && <UnavailableBadge />}
                      {badge > 0 && (
                        <span className={cx("tabular ml-auto flex h-5 min-w-5 items-center justify-center rounded-full px-1.5 text-[11px] font-semibold", ev && ev.unacknowledged_critical > 0 ? "bg-crit text-[#2b0609]" : "bg-warn text-[#2b1c03]")}>
                          {badge}
                        </span>
                      )}
                    </span>
                    <span className={cx("mt-0.5 block text-[12px] leading-snug", primary ? "text-[#dce7ff]" : m.unavailable ? "text-faint" : "text-muted")}>{m.text}</span>
                  </span>
                </button>
              );
            })}
          </div>

          {/* today */}
          <h2 className="text-[19px] font-semibold">Today at a glance</h2>
          <div className="grid grid-cols-2 gap-2.5 2xl:grid-cols-4">
            <Kpi
              icon={<Bell size={22} />}
              label="Events, last 24 hours"
              value={ev ? ev.last_24h : "–"}
              sub={ev ? `${ev.unacknowledged} unacknowledged, ${ev.unacknowledged_critical} critical` : "You cannot view events"}
              tone={ev && ev.unacknowledged_critical > 0 ? "crit" : undefined}
            />
            <Kpi
              icon={<Cctv size={22} />}
              label="Cameras online"
              value={`${data.channels.online} / ${data.channels.total}`}
              sub={data.channels.offline > 0 ? `${data.channels.offline} offline` : "all online"}
              tone={data.channels.offline > 0 ? "warn" : undefined}
            />
            <Kpi icon={<CircleDot size={22} />} label="Recording to NVR / DVR" {...recordingKpi(recHealth.data ?? null)} />
            <Kpi icon={<Timer size={22} />} label="Running for" value={formatDuration(h.uptime_secs)} sub="since CUL VMS last started" />
          </div>
        </div>

        <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] content-start gap-4">
          {/* overview */}
          <section className="rounded-xl border border-line bg-surface p-4" aria-label="System overview">
            <h2 className="mb-3 text-[17px] font-semibold">System overview</h2>
            <button
              type="button"
              disabled={!can("devices.view")}
              onClick={() => setShowRecorders(true)}
              title="Show every NVR / DVR"
              className="flex w-full items-center gap-3 rounded-xl bg-c-low p-3 text-left enabled:hover:bg-c"
            >
              <span aria-hidden className={cx("flex h-10 w-10 shrink-0 items-center justify-center rounded-full", healthy ? "bg-ok text-[#05271a]" : "bg-crit text-[#2b0609]")}>
                {healthy ? <Check size={20} /> : <TriangleAlert size={20} />}
              </span>
              <div className="min-w-0">
                <div className="text-[15px] font-medium">{healthy ? "System healthy" : "Needs attention"}</div>
                <div className={cx("truncate text-xs", healthy ? "text-muted" : "text-crit")} title={reasons.join(" · ") || undefined}>
                  {healthy ? "Database OK" : reasons.join(" · ")}
                </div>
              </div>
              {can("devices.view") && (
                <span className="ml-auto flex shrink-0 items-center gap-0.5 text-[12px] text-muted">
                  NVR / DVR
                  <ChevronRight size={18} aria-hidden />
                </span>
              )}
            </button>
            {showRecorders && <RecorderHealthModal onClose={() => setShowRecorders(false)} />}
            <div className="mt-2.5 grid grid-cols-[repeat(3,minmax(0,1fr))] gap-2">
              <div className="rounded-xl bg-c-low p-2.5">
                <div className="tabular text-xl font-semibold">{data.channels.total}</div>
                <div className="text-[11.5px] text-muted">Camera channels</div>
                <div className={cx("tabular text-[11px]", data.channels.offline > 0 ? "text-crit" : "text-ok")}>
                  {data.channels.online} online{data.channels.offline > 0 ? ` · ${data.channels.offline} offline` : ""}
                </div>
              </div>
              {!scoped && (
                <div className="rounded-xl bg-c-low p-2.5">
                  <div className="tabular text-xl font-semibold">{data.recorders.total}</div>
                  <div className="text-[11.5px] text-muted">NVR / DVR</div>
                  <div className={cx("tabular text-[11px]", data.recorders.offline > 0 ? "text-crit" : "text-ok")}>
                    {data.recorders.online} online{data.recorders.offline > 0 ? ` · ${data.recorders.offline} offline` : ""}
                  </div>
                </div>
              )}
              <div className="rounded-xl bg-c-low p-2.5">
                <div className="tabular text-xl font-semibold">{disks.length > 0 ? formatBytes(diskFree) : "–"}</div>
                <div className="text-[11.5px] text-muted">Storage free</div>
                <div className="tabular text-[11px] text-muted">{disks.length > 0 ? `of ${formatBytes(diskTotal)}` : "No location"}</div>
              </div>
            </div>
            {!scoped && (
              <div className="mt-2 text-[11.5px] text-faint">
                {data.devices.total} device(s): {data.devices.online} online, {data.devices.offline} offline{data.devices.other > 0 ? `, ${data.devices.other} not checked` : ""}
              </div>
            )}
            {can("devices.view") && <OfflineNow refreshKey={data} />}
          </section>

          {(can("live.view") || can("playback.view")) && <RecordingCard eventTick={eventTick} />}

          {/* resources */}
          <section className="rounded-xl border border-line bg-surface p-4" aria-label="System resources">
            <h2 className="mb-2 text-[17px] font-semibold">System resources</h2>
            {h.cpu_percent !== null ? <Bar icon={<Cpu size={16} />} label="CPU" used={h.cpu_percent} total={100} text={`${h.logical_cpus} logical processors`} /> : <div className="py-1.5 text-xs text-muted">CPU: measuring…</div>}
            {memUsed !== null && h.memory_total_bytes !== null && <Bar icon={<MemoryStick size={16} />} label="Memory" used={memUsed} total={h.memory_total_bytes} text={`${formatBytes(memUsed)} of ${formatBytes(h.memory_total_bytes)}`} />}
            {disks.length > 0 && <Bar icon={<HardDrive size={16} />} label="Storage" used={diskTotal - diskFree} total={diskTotal} text={`${formatBytes(diskFree)} free of ${formatBytes(diskTotal)}`} />}
            <div className="mt-1 flex justify-between border-t border-line pt-2 text-xs text-muted">
              <span>CUL VMS memory</span>
              <span className="tabular text-fg">{formatBytes(h.process_memory_bytes)}</span>
            </div>
          </section>

          {/* events */}
          <section className="rounded-xl border border-line bg-surface p-4" aria-label="Recent events">
            <div className="mb-1.5 flex items-center">
              <h2 className="flex-1 text-[17px] font-semibold">Recent events</h2>
              {can("events.view") && (
                <button type="button" className="min-h-6 px-1 text-[12.5px] font-medium text-accent hover:underline" onClick={() => go("events")}>
                  View all
                </button>
              )}
            </div>
            {data.recent_events.length === 0 ? (
              <EmptyState title="No events">{can("events.view") ? "Nothing has been recorded yet." : "You do not have permission to view events."}</EmptyState>
            ) : (
              <ul>
                {data.recent_events.slice(0, 8).map((e) => (
                  <li key={e.id} className="grid grid-cols-[12px_1fr_auto] items-center gap-2.5 border-b border-line py-2 last:border-0">
                    <StatusDot tone={statusTone(e.severity)} />
                    <span className="min-w-0">
                      <span className="block truncate text-[13px]">
                        {eventKindLabel(e.kind)}
                        {!e.acknowledged_at && <span className="ml-1.5 text-[10px] font-medium text-warn">OPEN</span>}
                      </span>
                      <span className="block truncate text-[11.5px] text-faint" title={e.message}>
                        {[e.channel_name ?? e.device_name, e.message].filter(Boolean).join(": ")}
                      </span>
                    </span>
                    <span className="tabular text-[11px] text-faint">{formatRelative(e.occurred_at)}</span>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
