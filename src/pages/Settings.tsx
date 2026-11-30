// System administration: settings, authorised networks, backup, audit
// log, diagnostics and the About page.

import { Activity, CalendarClock, DatabaseBackup, Files, FolderOpen, HardDrive, Info, Monitor, Network, Plus, RefreshCw, ScrollText, Settings as SettingsIcon, ShieldCheck, SlidersHorizontal, Trash2 } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { api, errorMessage, type AuditQuery, type BackupFile, type BackupStatus, type SettingDefinition } from "../services/api";
import { formatBitrate, formatBytes, formatDateTime, formatDuration } from "../services/format";
import { attempt, useApp, type SettingsSection } from "../services/store";
import { cameraListPrefs, loadLivePrefs, patchLivePrefs, type CameraListPrefs } from "../services/livePrefs";
import { effectiveSize, INTERFACE_SIZES, loadInterfaceSize, saveInterfaceSize, type InterfaceSize } from "../services/uiZoom";
import { FilesTab, SchedulesTab } from "./Recordings";
import { StoragePage } from "./Storage";
import { usePolling } from "../hooks";
import { Logo } from "../components/Logo";
import { Badge, Button, Card, Checkbox, Confirm, cx, EmptyState, Field, IconButton, Input, Modal, Notice, PageHeader, SegmentedControl, Select, Spinner, Status, Table, Td, Th } from "../components/ui";


// ---- general -------------------------------------------------------------------

/** Clearer labels than the backend's for a few settings. */
const LABEL: Record<string, string> = {
  "stream.main_stream_max_tiles": "High-quality stream up to this many tiles",
};

/** Settings that take effect only after Sentravue restarts. */
const RESTART_ONLY = new Set(["stream.max_connecting"]);

/** Switches that ask before turning off, with what stops. */
const CONFIRM_OFF: Record<string, string> = {
  "events.device_alarms": "Recorder alarms stop: no alerts for recorder disks, tampering, alarm inputs or motion.",
  "recording.health_check": "Sentravue stops checking that recorders are recording. You are not told when a camera stops recording.",
};

/** Words for choice values. Exported for tests. */
export function optionLabel(o: string): string {
  const words: Record<string, string> = {
    "prefer-hardware": "Prefer hardware (GPU)",
    "prefer-software": "Prefer software (CPU)",
    "no-preference": "No preference",
    stretch: "Stretch to fill (as SmartPSS)",
    original: "Original shape",
    crop: "Crop to fill",
    off: "Off",
    dark: "Dark",
    light: "Light",
  };
  return words[o] ?? o.replace(/-/g, " ");
}

function SettingRow({ def, value, editable, onSaved }: { def: SettingDefinition; value: string; editable: boolean; onSaved: () => void }) {
  const [draft, setDraft] = useState(value);
  const [busy, setBusy] = useState(false);
  const [askOff, setAskOff] = useState(false);
  const label = LABEL[def.key] ?? def.label;
  const save = async (v: string) => {
    setBusy(true);
    const stored = await attempt(() => api.setSetting(def.key, v), RESTART_ONLY.has(def.key) ? `${label} saved. It applies after Sentravue restarts.` : `${label} updated.`);
    setBusy(false);
    if (stored !== undefined) {
      setDraft(stored);
      onSaved();
    } else {
      setDraft(value);
    }
  };
  return (
    <div className={cx("grid items-center gap-4 border-b border-line/60 px-4 py-2.5 last:border-0", def.kind.type === "folder" ? "grid-cols-[200px_1fr]" : "grid-cols-[1fr_220px]")}>
      <div>
        <div className="text-[13px] font-medium">{label}</div>
        {def.help && <div className="mt-0.5 text-xs text-muted">{def.help}</div>}
        {RESTART_ONLY.has(def.key) && <div className="mt-0.5 text-xs text-warn">Applies after restart</div>}
      </div>
      <div>
        {def.kind.type === "bool" ? (
          <Checkbox
            label={draft === "true" ? "On" : "Off"}
            aria-label={label}
            checked={draft === "true"}
            disabled={!editable || busy}
            onChange={(e) => (!e.target.checked && CONFIRM_OFF[def.key] ? setAskOff(true) : void save(e.target.checked ? "true" : "false"))}
          />
        ) : def.kind.type === "folder" ? (
          <FolderInput def={def} draft={draft} value={value} setDraft={setDraft} editable={editable} busy={busy} save={save} />
        ) : def.kind.type === "choice" ? (
          // Saved only with Save (or Enter), so arrow keys in the list do not change it.
          <div className="flex gap-1.5">
            <Select value={draft} disabled={!editable || busy} onChange={(e) => setDraft(e.target.value)} onKeyDown={(e) => e.key === "Enter" && draft !== value && void save(draft)} aria-label={label}>
              {def.kind.options.map((o) => (
                <option key={o} value={o}>
                  {optionLabel(o)}
                </option>
              ))}
            </Select>
            {draft !== value && (
              <Button variant="primary" busy={busy} onClick={() => void save(draft)}>
                Save
              </Button>
            )}
          </div>
        ) : (
          <div className="flex gap-1.5">
            <Input
              type="number"
              aria-label={label}
              min={def.kind.min}
              max={def.kind.max}
              value={draft}
              disabled={!editable || busy}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && draft !== value && void save(draft)}
            />
            {draft !== value && (
              <Button variant="primary" busy={busy} onClick={() => void save(draft)}>
                Save
              </Button>
            )}
          </div>
        )}
      </div>
      {askOff && (
        <Confirm
          title={`Turn off "${label}"?`}
          message={CONFIRM_OFF[def.key]}
          confirmLabel="Turn off"
          danger
          onCancel={() => setAskOff(false)}
          onConfirm={() => {
            setAskOff(false);
            void save("false");
          }}
        />
      )}
    </div>
  );
}

/** Folder path with Save and Open; empty uses the default folder. */
function FolderInput({ def, draft, value, setDraft, editable, busy, save }: { def: SettingDefinition; draft: string; value: string; setDraft: (v: string) => void; editable: boolean; busy: boolean; save: (v: string) => Promise<void> }) {
  const folders = usePolling(() => api.fileFolders(), 0, [value]);
  const which = def.key === "files.snapshot_dir" ? "snapshots" : "clips";
  const fallback = which === "snapshots" ? folders.data?.default_snapshots : folders.data?.default_clips;
  return (
    <div className="flex gap-1.5">
      <Input aria-label={def.label} value={draft} placeholder={fallback ?? "Default folder"} disabled={!editable || busy} spellCheck={false} onChange={(e) => setDraft(e.target.value)} onKeyDown={(e) => e.key === "Enter" && draft !== value && void save(draft.trim())} />
      {draft !== value && (
        <Button variant="primary" busy={busy} onClick={() => void save(draft.trim())}>
          Save
        </Button>
      )}
      {draft === value && value !== "" && editable && <Button onClick={() => void save("")}>Default</Button>}
      <Button icon={<FolderOpen size={14} />} onClick={() => void attempt(() => api.openFolder(which))}>
        Open
      </Button>
    </div>
  );
}

function GeneralTab() {
  const can = useApp((s) => s.can);
  const loadSettings = useApp((s) => s.loadSettings);
  const view = usePolling(() => api.getSettings(), 0);
  if (!view.data) return view.error ? <div className="p-4"><Notice tone="crit">{view.error}</Notice></div> : <Spinner />;
  const editable = can("settings.manage");
  // Technical settings last, folded away.
  const categories = Array.from(new Set(view.data.definitions.map((d) => d.category))).sort((a, b) => Number(a === "Advanced") - Number(b === "Advanced"));
  const rows = (c: string) =>
    view.data!.definitions
      .filter((d) => d.category === c)
      .map((d) => (
        <SettingRow
          key={`${d.key}:${view.data!.values[d.key]}`}
          def={d}
          value={view.data!.values[d.key]}
          editable={editable}
          onSaved={() => {
            void view.reload();
            void loadSettings();
          }}
        />
      ));
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5">
      {!editable && <Notice>View only: you cannot change these settings.</Notice>}
      {categories.map((c) =>
        c === "Advanced" ? (
          <details key={c} className="rounded-lg border border-line bg-surface">
            <summary className="cursor-pointer px-4 py-3 text-[13px] font-medium text-muted">Advanced</summary>
            {rows(c)}
          </details>
        ) : (
          <Card key={c} title={c === "Alerts" ? "Alerts: tick what you want to be told about" : c}>
            {rows(c)}
          </Card>
        ),
      )}
    </div>
  );
}

// ---- network -------------------------------------------------------------------

function NetworkTab() {
  const can = useApp((s) => s.can);
  const networks = usePolling(() => api.listNetworks(), 0);
  const [cidr, setCidr] = useState("");
  const [label, setLabel] = useState("");
  const editable = can("settings.manage");
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5">
      <Card title="Networks authorised for discovery scans">
        <div className="space-y-3 p-4">
          {editable && (
            <div className="flex items-end gap-2">
              <div className="w-48">
                <Field label="Network (e.g. 192.0.2.0/24)">
                  <Input value={cidr} onChange={(e) => setCidr(e.target.value)} placeholder="192.0.2.0/24" spellCheck={false} />
                </Field>
              </div>
              <div className="w-64">
                <Field label="Label">
                  <Input value={label} onChange={(e) => setLabel(e.target.value)} placeholder="Block A cameras" maxLength={128} />
                </Field>
              </div>
              <Button
                variant="primary"
                icon={<Plus size={14} />}
                disabled={cidr.trim() === ""}
                onClick={async () => {
                  const ok = await attempt(() => api.addNetwork(cidr, label), "Network authorised.");
                  if (ok) {
                    setCidr("");
                    setLabel("");
                    void networks.reload();
                  }
                }}
              >
                Authorise
              </Button>
            </div>
          )}
          {networks.error && <Notice tone="crit">{networks.error}</Notice>}
          {(networks.data ?? []).length === 0 ? (
            <p className="text-xs text-faint">None</p>
          ) : (
            <Table className="rounded-md border border-line">
              <thead>
                <tr>
                  <Th>Network</Th>
                  <Th>Label</Th>
                  <Th>Authorised</Th>
                  <Th />
                </tr>
              </thead>
              <tbody>
                {(networks.data ?? []).map((n) => (
                  <tr key={n.id}>
                    <Td className="tabular font-medium">{n.cidr}</Td>
                    <Td className="text-muted">{n.label || "–"}</Td>
                    <Td className="text-muted">{formatDateTime(n.created_at)}</Td>
                    <Td className="text-right">
                      {editable && (
                        <IconButton
                          label={`Remove ${n.cidr}`}
                          onClick={async () => {
                            await attempt(() => api.removeNetwork(n.id), "Network removed.");
                            void networks.reload();
                          }}
                        >
                          <Trash2 size={14} />
                        </IconButton>
                      )}
                    </Td>
                  </tr>
                ))}
              </tbody>
            </Table>
          )}
        </div>
      </Card>
    </div>
  );
}

// ---- backup --------------------------------------------------------------------

/**
 * The restore scheduled in this run of Sentravue. A staged restore is applied
 * when Sentravue next starts, so it can only be pending within this run;
 * there is no backend call to ask, so this is kept here.
 */
let pendingRestore: string | null = null;

function BackupTab() {
  const backups = usePolling(() => api.listBackups(), 0);
  const [busy, setBusy] = useState(false);
  const [restore, setRestore] = useState<BackupFile | null>(null);
  const [remove, setRemove] = useState<BackupFile | null>(null);
  const [password, setPassword] = useState("");
  const [pending, setPending] = useState<string | null>(pendingRestore);
  const setPendingRestore = (name: string | null) => {
    pendingRestore = name;
    setPending(name);
  };
  const cancelRestore = async () => {
    const cancelled = await attempt(() => api.cancelRestore());
    if (cancelled === undefined) return;
    setPendingRestore(null);
    useApp.getState().toast("info", cancelled ? "Restore cancelled." : "No restore was scheduled.");
  };
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5">
      {pending && (
        <Notice tone="warn">
          <span className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <span className="flex-1">
              Restore of <span className="tabular">{pending}</span> scheduled – restart Sentravue to apply.
            </span>
            <Button size="sm" variant="tonal" onClick={() => void cancelRestore()}>
              Cancel restore
            </Button>
          </span>
        </Notice>
      )}
      <Card
        title="Database backups"
        actions={
          <Button
            size="sm"
            variant="primary"
            busy={busy}
            onClick={async () => {
              setBusy(true);
              await attempt(() => api.createBackup(), "Backup created.");
              setBusy(false);
              void backups.reload();
            }}
          >
            Back up now
          </Button>
        }
      >
        <p className="px-4 pt-3 text-xs text-muted">Video is not included. Device passwords work only on this Windows account.</p>
        {backups.error && <div className="p-4"><Notice tone="crit">{backups.error}</Notice></div>}
        {!backups.data ? (
          <Spinner />
        ) : backups.data.length === 0 ? (
          <EmptyState title="No backups yet" />
        ) : (
          <Table className="mt-3">
            <thead>
              <tr>
                <Th>File</Th>
                <Th>Created</Th>
                <Th className="text-right">Size</Th>
                <Th />
              </tr>
            </thead>
            <tbody>
              {backups.data.map((b) => (
                <tr key={b.name}>
                  <Td className="tabular">{b.name}</Td>
                  <Td className="text-muted">{formatDateTime(b.modified_at)}</Td>
                  <Td className="tabular text-right text-muted">{formatBytes(b.size_bytes)}</Td>
                  <Td className="text-right">
                    <Button size="sm" onClick={() => setRestore(b)}>
                      Restore
                    </Button>
                    <IconButton label={`Delete ${b.name}`} className="ml-1 align-middle" onClick={() => setRemove(b)}>
                      <Trash2 size={14} />
                    </IconButton>
                  </Td>
                </tr>
              ))}
            </tbody>
          </Table>
        )}
      </Card>
      {!pending && (
        // A restore scheduled before Sentravue was last opened is not known here.
        <Button variant="ghost" onClick={() => void cancelRestore()}>
          Cancel a scheduled restore, if any
        </Button>
      )}

      {restore && (
        <Modal
          title="Restore database"
          onClose={() => setRestore(null)}
          width={460}
          footer={
            <>
              <Button onClick={() => setRestore(null)}>Cancel</Button>
              <Button
                variant="danger"
                disabled={password === ""}
                onClick={async () => {
                  const ok = await attempt(async () => {
                    await api.stageRestore(restore.name, password);
                    return true;
                  });
                  if (ok) {
                    setPendingRestore(restore.name);
                    setRestore(null);
                    setPassword("");
                    useApp.getState().toast("warning", "Restore scheduled. Close and reopen Sentravue to apply it. The current database will be kept beside the restored one.");
                  }
                }}
              >
                Schedule restore
              </Button>
            </>
          }
        >
          <div className="space-y-3">
            <Notice tone="warn">
              Restoring <span className="tabular">{restore.name}</span> replaces all current devices, users, permissions, events and audit records with the
              contents of the backup. It takes effect the next time Sentravue starts.
            </Notice>
            <Field label="Confirm with your password">
              <Input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" />
            </Field>
          </div>
        </Modal>
      )}
      {remove && (
        <Confirm
          title="Delete backup"
          message={`Permanently delete the backup file ${remove.name}?`}
          confirmLabel="Delete backup"
          danger
          onCancel={() => setRemove(null)}
          onConfirm={async () => {
            await attempt(() => api.deleteBackup(remove.name), "Backup deleted.");
            setRemove(null);
            void backups.reload();
          }}
        />
      )}
    </div>
  );
}

// ---- audit ---------------------------------------------------------------------

const AUDIT_AREAS = [
  ["", "All actions"],
  ["auth.", "Sign-in and locking"],
  ["access.denied", "Refused actions"],
  ["user.", "Users"],
  ["permission.", "Roles and permissions"],
  ["device.", "Devices"],
  ["config.", "Configuration"],
  ["discovery.", "Discovery"],
  ["backup.", "Backup and restore"],
  ["event.", "Event handling"],
  ["ptz.", "PTZ presets"],
  ["audit.", "Audit log"],
] as const;

const AUDIT_LIMIT = 500;

const ACTION_LABEL: Record<string, string> = {
  "access.denied": "Refused (no permission)",
  "audit.verify": "Audit log checked",
  "auth.login": "Signed in",
  "auth.logout": "Signed out",
  "auth.lock": "Locked",
  "auth.unlock": "Unlocked",
  "auth.auto_login_enabled": "Automatic sign-in turned on",
  "setup.first_admin": "First administrator created",
  "backup.create": "Backup created",
  "backup.delete": "Backup deleted",
  "backup.restore_staged": "Restore scheduled",
  "backup.restore_cancelled": "Restore cancelled",
  "channel.bulk_move": "Cameras moved to a place",
  "config.export": "Device list exported",
  "config.import": "Device list imported",
  "config.network_authorised": "Network allowed for search",
  "config.network_removed": "Network removed from search",
  "config.setting": "Setting changed",
  "config.shared_layout_saved": "Shared layout saved",
  "config.shared_layout_deleted": "Shared layout deleted",
  "device.create": "Device added",
  "device.update": "Device changed",
  "device.delete": "Device deleted",
  "device.bulk_enable": "Devices enabled or disabled",
  "device.bulk_move": "Devices moved",
  "device.probe": "Device read",
  "device.time_sync": "Device time set",
  "device.ntp_enable": "Device NTP set",
  "device.import_vendor_list": "Devices imported",
  "device.channel_create": "Camera added",
  "device.channel_update": "Camera changed",
  "device.channel_rename": "Camera renamed",
  "device.channel_ptz": "Camera PTZ setting changed",
  "device.channel_delete": "Camera deleted",
  "device.channels_generated": "Cameras created",
  "device.group_create": "Place created",
  "device.group_update": "Place changed",
  "device.group_delete": "Place deleted",
  "discovery.onvif": "Auto Search",
  "discovery.scan": "Range scan",
  "event.acknowledge": "Event acknowledged",
  "event.acknowledge_all": "Events acknowledged (all)",
  "export.snapshot": "Snapshot saved",
  "export.recording": "Recording exported",
  "export.device_clip": "Clip downloaded",
  "export.device_clip_started": "Clip download started",
  "permission.role_create": "Role created",
  "permission.role_update": "Role changed",
  "permission.role_delete": "Role deleted",
  "permission.user_role_changed": "User's role changed",
  "playback.device_open": "Recorder playback opened",
  "ptz.preset_set": "PTZ preset saved",
  "ptz.preset_removed": "PTZ preset removed",
  "recording.start": "Recording started",
  "recording.stop": "Recording stopped",
  "recording.verify": "Recording checked",
  "storage.location_added": "Storage location added",
  "storage.location_updated": "Storage location changed",
  "storage.location_removed": "Storage location removed",
  "storage.retention_run": "Old recordings removed",
  "user.create": "User created",
  "user.update": "User changed",
  "user.delete": "User deleted",
  "user.change_password": "Password changed",
};

/** Readable name of an audit action; unknown codes are shown in words. Exported for tests. */
export function auditActionLabel(action: string): string {
  if (ACTION_LABEL[action]) return ACTION_LABEL[action];
  const words = action.replace(/[._]/g, " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

function toIso(local: string): string | undefined {
  if (!local) return undefined;
  const d = new Date(local);
  return Number.isNaN(d.getTime()) ? undefined : d.toISOString();
}

export function AuditTab() {
  const [prefix, setPrefix] = useState("");
  const [username, setUsername] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const query: AuditQuery = { action_prefix: prefix || undefined, username: username.trim() || undefined, from: toIso(from), to: toIso(to), limit: AUDIT_LIMIT };
  const records = usePolling(() => api.listAudit(query), 0, [prefix, username, from, to]);
  const [verifying, setVerifying] = useState(false);
  return (
    <>
      <div className="flex flex-wrap items-center gap-2 border-b border-line bg-surface px-3 py-2">
        <Select aria-label="Action area" className="!h-7 w-52 text-xs" value={prefix} onChange={(e) => setPrefix(e.target.value)}>
          {AUDIT_AREAS.map(([v, l]) => (
            <option key={v} value={v}>
              {l}
            </option>
          ))}
        </Select>
        <Input className="!h-7 w-44" value={username} onChange={(e) => setUsername(e.target.value)} placeholder="User name (exact)" aria-label="User name" />
        <label className="flex items-center gap-1.5 text-xs text-muted">
          From
          <Input type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} className="!h-7 w-44 text-xs" />
        </label>
        <label className="flex items-center gap-1.5 text-xs text-muted">
          To
          <Input type="datetime-local" value={to} onChange={(e) => setTo(e.target.value)} className="!h-7 w-44 text-xs" />
        </label>
        <IconButton label="Refresh" onClick={() => void records.reload()}>
          <RefreshCw size={15} />
        </IconButton>
        <Button
          size="sm"
          className="ml-auto"
          busy={verifying}
          icon={<ShieldCheck size={14} />}
          onClick={async () => {
            setVerifying(true);
            const s = await attempt(() => api.verifyAudit());
            setVerifying(false);
            if (s) {
              useApp
                .getState()
                .toast(s.intact ? "success" : "error", s.intact ? `Audit log intact: ${s.records} record(s) verified.` : `Audit log has been altered at or before record ${s.first_bad_id}.`);
              void records.reload();
            }
          }}
        >
          Verify integrity
        </Button>
      </div>
      {!records.data ? (
        records.error ? <div className="p-4"><Notice tone="crit">{records.error}</Notice></div> : <Spinner />
      ) : records.data.length === 0 ? (
        <EmptyState title="No audit records match" />
      ) : (
        <>
        <p role="status" className="border-b border-line bg-surface px-3 py-1 text-xs text-muted">
          {records.data.length >= AUDIT_LIMIT ? `Showing latest ${AUDIT_LIMIT}. Use the dates to see older records.` : `${records.data.length} record(s)`}
        </p>
        <Table className="flex-1">
          <thead>
            <tr>
              <Th>Time</Th>
              <Th>User</Th>
              <Th>Action</Th>
              <Th>Target</Th>
              <Th>Outcome</Th>
              <Th>Details</Th>
            </tr>
          </thead>
          <tbody>
            {records.data.map((r) => (
              <tr key={r.id} className="hover:bg-surface-2">
                <Td className="tabular whitespace-nowrap text-muted">{formatDateTime(r.occurred_at)}</Td>
                <Td>{r.username || "–"}</Td>
                <Td className="whitespace-nowrap" title={r.action}>
                  {auditActionLabel(r.action)}
                </Td>
                <Td className="text-muted">{r.target || "–"}</Td>
                <Td>
                  <Status status={r.outcome} />
                </Td>
                <Td className="font-mono text-xs text-muted" title={r.details}>
                  <div className="max-w-md truncate">{r.details === "{}" ? "" : r.details}</div>
                </Td>
              </tr>
            ))}
          </tbody>
        </Table>
        </>
      )}
    </>
  );
}

// ---- diagnostics ---------------------------------------------------------------

function DiagnosticsTab() {
  const diag = usePolling(() => api.diagnostics(), 3000);
  // Camera names for the stream list (falls back to the number if not allowed to list cameras).
  const cams = usePolling(() => api.listChannels(null).catch(() => api.cameraTree().then((t) => t.channels).catch(() => [])), 0);
  const camName = new Map((cams.data ?? []).map((c) => [c.id, c.name] as const));
  if (!diag.data) return diag.error ? <div className="p-4"><Notice tone="crit">{diag.error}</Notice></div> : <Spinner />;
  const d = diag.data;
  const h = d.health;
  const rows: Array<[string, string]> = [
    ["Version", h.version],
    ["Uptime", formatDuration(h.uptime_secs)],
    ["CPU load (whole computer)", h.cpu_percent === null ? "Measuring" : `${h.cpu_percent.toFixed(0)}% of ${h.logical_cpus} logical processors`],
    ["Memory available", h.memory_available_bytes === null ? "Not available" : `${formatBytes(h.memory_available_bytes)} of ${formatBytes(h.memory_total_bytes)}`],
    ["Sentravue engine memory", formatBytes(h.process_memory_bytes)],
    ["Database", `${h.database_ok ? "Healthy" : "Not responding"} · ${formatBytes(d.database_size_bytes)}`],
    ["Audit log", `${d.audit_chain_intact ? "Intact" : "ALTERED"} · ${d.audit_records} record(s)`],
    ["Signed-in sessions", String(h.signed_in_users)],
    ["Data folder", d.data_dir],
    ["Log folder", d.log_dir],
    ["Media port (loopback only)", String(d.media_port)],
  ];
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5">
      <Card title="System">
        <dl className="grid grid-cols-[230px_1fr] gap-x-4 gap-y-1.5 p-4 text-[13px]">
          {rows.map(([k, v]) => (
            <div key={k} className="contents">
              <dt className="text-muted">{k}</dt>
              <dd data-selectable className="tabular break-all">
                {v}
              </dd>
            </div>
          ))}
        </dl>
      </Card>
      {d.backup && <BackupStatusCard b={d.backup} />}
      <Card title={`Streams (${d.engine.sessions} connected · ${d.engine.viewers}/${d.engine.max_viewers} viewers · ${formatBitrate(d.engine.total_bitrate_kbps)})`}>
        {d.engine.streams.length === 0 ? (
          <EmptyState title="No stream is open">Open cameras in Live View to see measured frame rate, bitrate and loss here.</EmptyState>
        ) : (
          <Table>
            <thead>
              <tr>
                <Th>Camera</Th>
                <Th>Stream</Th>
                <Th>State</Th>
                <Th>Video</Th>
                <Th className="text-right">Frame rate</Th>
                <Th className="text-right">Bitrate</Th>
                <Th className="text-right">Lost packets</Th>
                <Th className="text-right">Skipped for slow viewers</Th>
                <Th className="text-right">Reconnects</Th>
                <Th className="text-right">Consumers</Th>
              </tr>
            </thead>
            <tbody>
              {d.engine.streams.map((s) => (
                <tr key={`${s.channel_id}-${s.profile}`}>
                  <Td title={`Camera #${s.channel_id}`}>{camName.get(s.channel_id) ?? `#${s.channel_id}`}</Td>
                  <Td>{s.profile}</Td>
                  <Td title={s.message}>
                    <Status status={s.state} />
                  </Td>
                  <Td className="tabular text-muted">{s.codec ? `${s.codec} ${s.width}x${s.height}` : "–"}</Td>
                  <Td className="tabular text-right">{s.fps.toFixed(1)}</Td>
                  <Td className="tabular text-right">{formatBitrate(s.bitrate_kbps)}</Td>
                  <Td className="tabular text-right">{s.lost_packets}</Td>
                  <Td className="tabular text-right">{s.dropped_for_viewers}</Td>
                  <Td className="tabular text-right">{s.reconnects}</Td>
                  <Td className="tabular text-right">{s.subscribers}</Td>
                </tr>
              ))}
            </tbody>
          </Table>
        )}
      </Card>
    </div>
  );
}

function BackupStatusCard({ b }: { b: BackupStatus }) {
  const rows: Array<[string, ReactNode]> = [
    ["Last backup", b.last_backup_at ? `${formatDateTime(b.last_backup_at)}${b.last_backup_name ? ` (${b.last_backup_name})` : ""}` : "None yet"],
    ["Last automatic backup", b.last_automatic_backup_at ? formatDateTime(b.last_automatic_backup_at) : "None yet"],
    ["Automatic backup", b.daily_at === "off" ? "Off" : `Daily at ${b.daily_at}, keeping ${b.keep}`],
    ["Backup files", String(b.backup_count)],
  ];
  if (b.last_error) rows.push(["Last automatic backup failed", <span className="text-crit">{`${formatDateTime(b.last_error.at)}: ${b.last_error.error}`}</span>]);
  const o = b.orphan_recordings;
  if (o && (o.files > 0 || o.missing_files > 0))
    rows.push([
      "After the last restore",
      <span className="text-warn">
        {o.files > 0 && `${o.files} recording file(s) (${formatBytes(o.bytes)}) on disk are not in the database: playback does not show them and retention does not delete them. `}
        {o.missing_files > 0 && `${o.missing_files} recording(s) in the database have no file. `}
        {`Checked ${formatDateTime(o.scanned_at)}.`}
      </span>,
    ]);
  return (
    <Card title="Backup">
      <dl className="grid grid-cols-[230px_1fr] gap-x-4 gap-y-1.5 p-4 text-[13px]">
        {rows.map(([k, v]) => (
          <div key={k} className="contents">
            <dt className="text-muted">{k}</dt>
            <dd data-selectable className="tabular break-words">
              {v}
            </dd>
          </div>
        ))}
      </dl>
      {o && o.examples.length > 0 && (
        <details className="px-4 pb-3 text-xs text-muted">
          <summary className="cursor-pointer">Examples of files not in the database</summary>
          <ul data-selectable className="mt-1 list-disc pl-5 break-all">
            {o.examples.map((e) => (
              <li key={e}>{e}</li>
            ))}
          </ul>
        </details>
      )}
    </Card>
  );
}

// ---- about ---------------------------------------------------------------------

function AboutTab() {
  const status = useApp((s) => s.status);
  return (
    <div className="flex-1 overflow-auto p-5">
      <Card className="mx-auto max-w-xl">
        <div className="flex flex-col items-center gap-2 px-6 py-8 text-center">
          <Logo size={64} />
          <h2 className="mt-2 text-xl font-semibold">Sentravue</h2>
          <p className="text-sm text-muted">Open-source video management for Dahua and Hikvision recorders</p>
          <div className="mt-2 flex gap-2">
            <Badge tone="info">Version {status?.version ?? "unknown"}</Badge>
            <Badge>Apache License 2.0</Badge>
          </div>
          <p className="mt-4 text-[13px]">
            Developed by <span className="font-semibold">ADON DOMINIC</span>
          </p>
          <p className="text-xs text-muted">Creator, Lead Developer &amp; Maintainer</p>
          <p className="mt-4 text-xs text-faint">Open source, Apache License 2.0. Provided "as is", without warranty.</p>
        </div>
      </Card>
    </div>
  );
}

// ---- display (per user) ------------------------------------------------------------

/** Interface size for this computer's screen (1080p to 4K). */
function InterfaceSizeCard() {
  const [size, setSize] = useState<InterfaceSize>(() => loadInterfaceSize());
  const auto = Math.round(effectiveSize("auto") * 100);
  return (
    <Card title="Interface size">
      <div className="grid gap-2 p-4">
        <label className="text-[13px] font-medium" htmlFor="interface-size">
          Size of text, buttons and panels on this computer
        </label>
        <Select
          id="interface-size"
          className="max-w-xs"
          value={String(size)}
          onChange={(e) => {
            const v = e.target.value === "auto" ? "auto" : (Number(e.target.value) as InterfaceSize);
            setSize(v);
            saveInterfaceSize(v);
          }}
        >
          {INTERFACE_SIZES.map((s) => (
            <option key={String(s)} value={String(s)}>
              {s === "auto" ? `Automatic for this screen (${auto}%)` : `${Math.round(s * 100)}%`}
            </option>
          ))}
        </Select>
      </div>
    </Card>
  );
}

function DisplaySection() {
  const [prefs, setPrefs] = useState<CameraListPrefs | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [attemptNo, setAttemptNo] = useState(0);
  useEffect(() => {
    let alive = true;
    setLoadError(null);
    loadLivePrefs()
      .then((d) => alive && setPrefs(cameraListPrefs(d)))
      .catch((e: unknown) => alive && setLoadError(errorMessage(e)));
    return () => {
      alive = false;
    };
  }, [attemptNo]);
  if (loadError)
    return (
      <div className="flex-1 space-y-3 p-5 pt-2">
        <Notice tone="crit">Your display preferences could not be loaded: {loadError}</Notice>
        <Button variant="tonal" onClick={() => setAttemptNo((n) => n + 1)}>
          Retry
        </Button>
      </div>
    );
  if (!prefs) return <Spinner />;
  const update = (p: Partial<CameraListPrefs>) => {
    const next = { ...prefs, ...p };
    setPrefs(next);
    // "Saved" only after the backend confirms (FE-02).
    patchLivePrefs({ cameraList: next }).then(
      () => useApp.getState().toast("success", "Display preference saved for your account."),
      (e: unknown) => useApp.getState().toast("error", `Display preference not saved: ${errorMessage(e)}`),
    );
  };
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5 pt-2">
      <InterfaceSizeCard />
      <Card title="Camera list">
        <div className="grid gap-4 p-4">
          <div>
            <div className="mb-1.5 text-[13px] font-medium">List cameras</div>
            <SegmentedControl
              label="List cameras"
              value={prefs.mode}
              onChange={(mode) => update({ mode })}
              options={[
                { id: "place", label: "By place" },
                { id: "recorder", label: "By recorder" },
              ]}
            />
          </div>
          <div>
            <div className="mb-1.5 text-[13px] font-medium">Show recorders as</div>
            <SegmentedControl
              label="Show recorders as"
              value={prefs.label}
              onChange={(label) => update({ label })}
              options={[
                { id: "both", label: "Name and IP" },
                { id: "name", label: "Name only" },
                { id: "ip", label: "IP only (as SmartPSS)" },
              ]}
            />
          </div>
        </div>
      </Card>
    </div>
  );
}

// ---- page ------------------------------------------------------------------------

interface SectionDef {
  id: SettingsSection;
  label: string;
  icon: ReactNode;
  group: "Settings" | "Recording" | "System";
  description?: string;
  show: (can: (p: string) => boolean) => boolean;
}

/** Sections of Settings, grouped as in SmartPSS's configuration. Exported for tests. */
export const SECTIONS: SectionDef[] = [
  { id: "general", label: "General", icon: <SlidersHorizontal size={16} />, group: "Settings", show: () => true },
  { id: "display", label: "Display", icon: <Monitor size={16} />, group: "Settings", show: (can) => can("live.view") || can("playback.view") },
  { id: "schedule", label: "Record schedule", icon: <CalendarClock size={16} />, group: "Recording", show: (can) => can("recording.manage") },
  { id: "files", label: "Recorded files", icon: <Files size={16} />, group: "Recording", show: (can) => can("recording.manage") && can("playback.view") },
  { id: "storage", label: "Storage", icon: <HardDrive size={16} />, group: "Recording", show: (can) => can("storage.manage") },
  { id: "network", label: "Network", icon: <Network size={16} />, group: "System", show: (can) => can("settings.manage") || can("discovery.run") },
  { id: "backup", label: "Backup & Restore", icon: <DatabaseBackup size={16} />, group: "System", show: (can) => can("backup.manage") },
  { id: "audit", label: "Audit Log", icon: <ScrollText size={16} />, group: "System", show: (can) => can("audit.view") },
  { id: "diagnostics", label: "Diagnostics", icon: <Activity size={16} />, group: "System", show: (can) => can("settings.manage") },
  { id: "about", label: "About", icon: <Info size={16} />, group: "System", show: () => true },
];

export function SettingsPage() {
  const can = useApp((s) => s.can);
  const requested = useApp((s) => s.settingsSection);
  const sections = SECTIONS.filter((s) => s.show(can));
  const [section, setSection] = useState<SettingsSection>(requested && sections.some((s) => s.id === requested) ? requested : "general");

  // Another page asked for a section (e.g. "Storage" from Home).
  useEffect(() => {
    if (requested && sections.some((s) => s.id === requested)) setSection(requested);
    if (requested) useApp.setState({ settingsSection: null });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [requested]);

  const current = sections.find((s) => s.id === section) ?? sections[0];
  const groups = ["Settings", "Recording", "System"] as const;

  return (
    <>
      <PageHeader icon={<SettingsIcon size={22} />} title="Settings" />
      <div className="flex min-h-0 flex-1 gap-0 px-5 pb-5">
        <div className="flex min-h-0 flex-1 overflow-hidden rounded-lg border border-line bg-surface">
          <nav aria-label="Settings sections" className="w-56 shrink-0 overflow-auto border-r border-line p-2">
            {groups.map((g) => {
              const items = sections.filter((s) => s.group === g);
              if (items.length === 0) return null;
              return (
                <div key={g} className="mb-1">
                  {g !== "Settings" && <h3 className="mx-3 mb-1 mt-3 text-[11px] font-medium tracking-[0.6px] text-faint uppercase">{g}</h3>}
                  {items.map((s) => (
                    <button
                      key={s.id}
                      type="button"
                      aria-current={current.id === s.id ? "page" : undefined}
                      onClick={() => setSection(s.id)}
                      className={cx("flex h-9 w-full items-center gap-2.5 rounded-full px-3 text-left text-[13px]", current.id === s.id ? "bg-pc font-medium text-on-pc" : "text-muted hover:bg-c hover:text-fg")}
                    >
                      <span aria-hidden>{s.icon}</span>
                      {s.label}
                    </button>
                  ))}
                </div>
              );
            })}
          </nav>
          <section aria-label={current.label} className="flex min-w-0 flex-1 flex-col overflow-hidden">
            {current.id !== "storage" && <PageHeader size="section" title={current.label} description={current.description} />}
            <div className="flex min-h-0 flex-1 flex-col overflow-auto">
              {current.id === "general" && <GeneralTab />}
              {current.id === "display" && <DisplaySection />}
              {current.id === "schedule" && <SchedulesTab />}
              {current.id === "files" && <FilesTab />}
              {current.id === "storage" && <StoragePage embedded />}
              {current.id === "network" && <NetworkTab />}
              {current.id === "backup" && <BackupTab />}
              {current.id === "audit" && <AuditTab />}
              {current.id === "diagnostics" && <DiagnosticsTab />}
              {current.id === "about" && <AboutTab />}
            </div>
          </section>
        </div>
      </div>
    </>
  );
}
