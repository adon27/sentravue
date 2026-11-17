// System administration: settings, authorised networks, backup, audit
// log, diagnostics and the About page.

import { Activity, CalendarClock, DatabaseBackup, Files, HardDrive, Info, Monitor, Network, Plus, RefreshCw, ScrollText, Settings as SettingsIcon, ShieldCheck, SlidersHorizontal, Trash2 } from "lucide-react";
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
import { Badge, Button, Card, Confirm, cx, EmptyState, Field, IconButton, Input, Modal, Notice, PageHeader, SegmentedControl, Select, Spinner, Status, Table, Td, Th } from "../components/ui";


// ---- general -------------------------------------------------------------------

function SettingRow({ def, value, editable, onSaved }: { def: SettingDefinition; value: string; editable: boolean; onSaved: () => void }) {
  const [draft, setDraft] = useState(value);
  const [busy, setBusy] = useState(false);
  const save = async (v: string) => {
    setBusy(true);
    const stored = await attempt(() => api.setSetting(def.key, v), `${def.label} updated.`);
    setBusy(false);
    if (stored !== undefined) {
      setDraft(stored);
      onSaved();
    } else {
      setDraft(value);
    }
  };
  return (
    <div className="grid grid-cols-[1fr_220px] items-start gap-4 border-b border-line/60 px-4 py-3 last:border-0">
      <div>
        <div className="text-[13px] font-medium">{def.label}</div>
        {def.help && <div className="mt-0.5 max-w-xl text-xs text-muted">{def.help}</div>}
      </div>
      <div>
        {def.kind.type === "bool" ? (
          <Select value={draft} disabled={!editable || busy} onChange={(e) => void save(e.target.value)} aria-label={def.label}>
            <option value="true">On</option>
            <option value="false">Off</option>
          </Select>
        ) : def.kind.type === "choice" ? (
          <Select value={draft} disabled={!editable || busy} onChange={(e) => void save(e.target.value)} aria-label={def.label}>
            {def.kind.options.map((o) => (
              <option key={o} value={o}>
                {o.replace(/-/g, " ")}
              </option>
            ))}
          </Select>
        ) : (
          <div className="flex gap-1.5">
            <Input
              type="number"
              aria-label={def.label}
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
    </div>
  );
}

function GeneralTab() {
  const can = useApp((s) => s.can);
  const loadSettings = useApp((s) => s.loadSettings);
  const view = usePolling(() => api.getSettings(), 0);
  if (!view.data) return view.error ? <div className="p-4"><Notice tone="crit">{view.error}</Notice></div> : <Spinner />;
  const editable = can("settings.manage");
  const categories = Array.from(new Set(view.data.definitions.map((d) => d.category)));
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5">
      {!editable && <Notice>You can view these settings. Changing them requires the "Change application and network settings" permission.</Notice>}
      {categories.map((c) => (
        <Card key={c} title={c}>
          {view.data!.definitions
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
            ))}
        </Card>
      ))}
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
          <p className="max-w-2xl text-xs text-muted">
            Range scanning only runs inside the networks listed here. Add the camera VLANs and subnets that you administer. Only private address ranges, /16 or
            smaller, can be authorised. CUL VMS never scans public addresses.
          </p>
          {editable && (
            <div className="flex items-end gap-2">
              <div className="w-48">
                <Field label="Network (CIDR)">
                  <Input value={cidr} onChange={(e) => setCidr(e.target.value)} placeholder="192.168.10.0/24" spellCheck={false} />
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
            <p className="text-xs text-faint">No network is authorised. ONVIF discovery on the local segment still works.</p>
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
      <Card title="Remote access">
        <p className="max-w-2xl p-4 text-xs text-muted">
          CUL VMS connects outward to cameras and recorders; it does not listen for connections from the network. To monitor from another site, connect that
          computer to the camera network through your organisation's VPN. Do not forward camera or recorder ports to the internet. See
          NETWORK-REQUIREMENTS.md for the ports CUL VMS uses.
        </p>
      </Card>
    </div>
  );
}

// ---- backup --------------------------------------------------------------------

function BackupTab() {
  const backups = usePolling(() => api.listBackups(), 0);
  const [busy, setBusy] = useState(false);
  const [restore, setRestore] = useState<BackupFile | null>(null);
  const [remove, setRemove] = useState<BackupFile | null>(null);
  const [password, setPassword] = useState("");
  return (
    <div className="flex-1 space-y-4 overflow-auto p-5">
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
        <p className="max-w-2xl px-4 pt-3 text-xs text-muted">
          A backup contains devices, channels, users, permissions, layouts, events and the audit log. Device passwords inside it are encrypted for this Windows
          account and cannot be read on another computer or account; re-enter them after restoring elsewhere. Video is not included.
        </p>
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
      <Button
        variant="ghost"
        onClick={async () => {
          const cancelled = await attempt(() => api.cancelRestore());
          if (cancelled !== undefined) useApp.getState().toast("info", cancelled ? "The pending restore was cancelled." : "No restore is pending.");
        }}
      >
        Cancel a pending restore
      </Button>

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
                    setRestore(null);
                    setPassword("");
                    useApp.getState().toast("warning", "Restore scheduled. Close and reopen CUL VMS to apply it. The current database will be kept beside the restored one.");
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
              contents of the backup. It takes effect the next time CUL VMS starts.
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

export function AuditTab() {
  const [prefix, setPrefix] = useState("");
  const [username, setUsername] = useState("");
  const query: AuditQuery = { action_prefix: prefix || undefined, username: username.trim() || undefined, limit: 500 };
  const records = usePolling(() => api.listAudit(query), 0, [prefix, username]);
  const [verifying, setVerifying] = useState(false);
  return (
    <>
      <div className="flex items-center gap-2 border-b border-line bg-surface px-3 py-2">
        <Select aria-label="Action area" className="!h-7 w-52 text-xs" value={prefix} onChange={(e) => setPrefix(e.target.value)}>
          {AUDIT_AREAS.map(([v, l]) => (
            <option key={v} value={v}>
              {l}
            </option>
          ))}
        </Select>
        <Input className="!h-7 w-44" value={username} onChange={(e) => setUsername(e.target.value)} placeholder="User name (exact)" aria-label="User name" />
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
                <Td className="font-mono text-xs">{r.action}</Td>
                <Td className="text-muted">{r.target || "–"}</Td>
                <Td>
                  <Status status={r.outcome} />
                </Td>
                <Td className="max-w-md truncate font-mono text-xs text-muted" title={r.details}>
                  {r.details === "{}" ? "" : r.details}
                </Td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
    </>
  );
}

// ---- diagnostics ---------------------------------------------------------------

function DiagnosticsTab() {
  const diag = usePolling(() => api.diagnostics(), 3000);
  if (!diag.data) return diag.error ? <div className="p-4"><Notice tone="crit">{diag.error}</Notice></div> : <Spinner />;
  const d = diag.data;
  const h = d.health;
  const rows: Array<[string, string]> = [
    ["Version", h.version],
    ["Uptime", formatDuration(h.uptime_secs)],
    ["CPU load (whole computer)", h.cpu_percent === null ? "Measuring" : `${h.cpu_percent.toFixed(0)}% of ${h.logical_cpus} logical processors`],
    ["Memory available", h.memory_available_bytes === null ? "Not available" : `${formatBytes(h.memory_available_bytes)} of ${formatBytes(h.memory_total_bytes)}`],
    ["CUL VMS engine memory", formatBytes(h.process_memory_bytes)],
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
                <Th>Channel</Th>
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
                  <Td className="tabular">#{s.channel_id}</Td>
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
      <p className="text-xs text-faint">
        Decoding runs in the display process and uses the GPU where the codec is supported; GPU load is shown in Windows Task Manager (Performance → GPU → Video
        Decode).
      </p>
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
          <h2 className="mt-2 text-xl font-semibold">CUL VMS</h2>
          <p className="text-sm text-muted">open-source video management system</p>
          <p className="text-xs text-faint">Intelligent Video Surveillance &amp; Management</p>
          <div className="mt-2 flex gap-2">
            <Badge tone="info">Version {status?.version ?? "unknown"}</Badge>
            <Badge>Apache License 2.0</Badge>
          </div>
          <p className="mt-4 text-[13px]">
            Developed by <span className="font-semibold">ADON DOMINIC</span>
          </p>
          <p className="text-xs text-muted">Creator, Lead Developer &amp; Maintainer</p>
          <p className="mt-4 max-w-md text-xs text-muted">
            Open-source software. You may use, modify and redistribute it under the terms of the Apache License, Version 2.0. Third-party components and their
            licences are listed in THIRD_PARTY_LICENSES.md, distributed with the source code.
          </p>
          <p className="max-w-md text-xs text-faint">
            This software is provided "as is", without warranty of any kind. Manufacturer names are used only to describe compatibility; CUL VMS is not
            affiliated with or endorsed by any camera manufacturer.
          </p>
          <p className="text-xs text-faint">Project repository: not yet published.</p>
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
        <p className="text-[12px] text-muted">
          Automatic suits normal monitors and laptops, and enlarges the interface on very wide screens such as 4K at 100% Windows scaling. Saved for this computer only.
        </p>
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
            <p className="mt-1.5 text-xs text-faint">By recorder lists each NVR / DVR with its cameras, as SmartPSS does. By place groups cameras by block, hostel, gate and so on. Both stay available in the list itself.</p>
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
          <p className="text-xs text-faint">Applies to Live View, Playback and the View editor, for your account only.</p>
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
  { id: "general", label: "General", icon: <SlidersHorizontal size={16} />, group: "Settings", description: "Application settings for this computer.", show: () => true },
  { id: "display", label: "Display", icon: <Monitor size={16} />, group: "Settings", description: "How cameras are listed, for your account.", show: (can) => can("live.view") || can("playback.view") },
  { id: "schedule", label: "Record schedule", icon: <CalendarClock size={16} />, group: "Recording", description: "Which cameras this computer records, and when (continuously, on a weekly schedule or on demand).", show: (can) => can("recording.manage") },
  { id: "files", label: "Recorded files", icon: <Files size={16} />, group: "Recording", description: "Recordings stored on this computer: verify, delete.", show: (can) => can("recording.manage") && can("playback.view") },
  { id: "storage", label: "Storage", icon: <HardDrive size={16} />, group: "Recording", show: (can) => can("storage.manage") },
  { id: "network", label: "Network", icon: <Network size={16} />, group: "System", description: "Networks CUL VMS may scan for devices.", show: (can) => can("settings.manage") || can("discovery.run") },
  { id: "backup", label: "Backup & Restore", icon: <DatabaseBackup size={16} />, group: "System", description: "Back up and restore the CUL VMS database.", show: (can) => can("backup.manage") },
  { id: "audit", label: "Audit Log", icon: <ScrollText size={16} />, group: "System", description: "Tamper-evident record of what was done. Also under Logs.", show: (can) => can("audit.view") },
  { id: "diagnostics", label: "Diagnostics", icon: <Activity size={16} />, group: "System", description: "Measured health of this computer and the video engine.", show: (can) => can("settings.manage") },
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
      <PageHeader icon={<SettingsIcon size={22} />} title="Settings" description="Recording, storage, network, backup and system options." />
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
