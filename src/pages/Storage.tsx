// Storage locations for local recording: free space, reserve, retention.

import { Eraser, FolderPlus, HardDrive, Pencil, RefreshCw, Trash2 } from "lucide-react";
import { useState } from "react";
import { api, type LocationInput, type StorageLocation } from "../services/api";
import { formatBytes, formatDateTime, percent } from "../services/format";
import { attempt, useApp } from "../services/store";
import { usePolling } from "../hooks";
import { Badge, Button, Card, Checkbox, Confirm, cx, EmptyState, Field, IconButton, Input, Modal, Notice, PageHeader, Spinner } from "../components/ui";

const BLANK: LocationInput = { name: "", path: "", min_free_gb: 10, retention_days: 30, enabled: true };

function SpaceBar({ loc }: { loc: StorageLocation }) {
  if (loc.total_bytes === null || loc.free_bytes === null) {
    return <Notice tone="crit">This folder cannot be reached. Recording to it is not possible until it is available again.</Notice>;
  }
  const used = loc.total_bytes - loc.free_bytes;
  const reserve = loc.min_free_gb * 1024 ** 3;
  const low = loc.free_bytes < reserve;
  const tight = !low && loc.free_bytes < reserve * 2;
  const reservePos = Math.min(100, percent(loc.total_bytes - reserve, loc.total_bytes));
  return (
    <div>
      <div className="relative h-2.5 overflow-hidden rounded bg-surface-3" role="meter" aria-label="Disk usage" aria-valuemin={0} aria-valuemax={loc.total_bytes} aria-valuenow={used}>
        <div className={cx("h-full", low ? "bg-crit" : tight ? "bg-warn" : "bg-accent")} style={{ width: `${percent(used, loc.total_bytes)}%` }} />
        <div className="absolute inset-y-0 w-px bg-fg/60" style={{ left: `${reservePos}%` }} title="Free-space reserve" />
      </div>
      <div className="mt-1 flex justify-between text-xs text-muted tabular">
        <span>
          {formatBytes(loc.free_bytes)} free of {formatBytes(loc.total_bytes)}
        </span>
        <span className={cx(low && "font-medium text-crit", tight && "text-warn")}>
          {low ? "Below the reserve: oldest recordings are being removed" : tight ? "Approaching the reserve" : `Reserve ${loc.min_free_gb} GB`}
        </span>
      </div>
    </div>
  );
}

/**
 * What saving a location changes that cannot be undone: fewer days kept
 * (older recordings are deleted), or no location left for recording.
 * Exported for tests.
 */
export function saveWarnings(rows: StorageLocation[], id: number | null, input: LocationInput): string[] {
  const out: string[] = [];
  const before = id === null ? undefined : rows.find((r) => r.id === id);
  if (before && input.retention_days < before.retention_days)
    out.push(`Recordings in "${before.name}" older than ${input.retention_days} days are deleted at the next cleanup (now kept ${before.retention_days} days).`);
  const othersInUse = rows.some((r) => r.id !== id && r.enabled);
  if (!input.enabled && !othersInUse && before?.enabled) out.push("No other location is in use: local recording stops.");
  return out;
}

export function StoragePage({ embedded = false }: { embedded?: boolean } = {}) {
  const can = useApp((s) => s.can);
  const manage = can("storage.manage");
  const locations = usePolling(() => api.listStorageLocations(), 30_000);
  const [editing, setEditing] = useState<{ id: number | null; input: LocationInput } | null>(null);
  const [removing, setRemoving] = useState<StorageLocation | null>(null);
  const [busy, setBusy] = useState(false);
  const [askRetention, setAskRetention] = useState(false);
  const [askSave, setAskSave] = useState<string[] | null>(null);
  const rows = locations.data ?? [];
  const warnings = editing ? saveWarnings(rows, editing.id, editing.input) : [];

  const save = async () => {
    if (!editing) return;
    setAskSave(null);
    setBusy(true);
    const { id, input } = editing;
    const ok = await attempt(
      async () => {
        if (id === null) await api.addStorageLocation(input);
        else await api.updateStorageLocation(id, input);
        return true;
      },
      id === null ? "Storage location added." : "Storage location updated.",
    );
    setBusy(false);
    if (ok !== undefined) {
      setEditing(null);
      void locations.reload();
    }
  };

  const remove = async () => {
    if (!removing) return;
    setBusy(true);
    const ok = await attempt(async () => {
      await api.removeStorageLocation(removing.id);
      return true;
    }, "Storage location removed.");
    setBusy(false);
    if (ok !== undefined) {
      setRemoving(null);
      void locations.reload();
    }
  };

  const applyRetention = async () => {
    setAskRetention(false);
    setBusy(true);
    const n = await attempt(() => api.runRetention());
    setBusy(false);
    if (n !== undefined) {
      useApp.getState().toast("success", n === 0 ? "Nothing was due for removal." : `${n} recording(s) removed by the retention rules.`);
      void locations.reload();
    }
  };

  const set = <K extends keyof LocationInput>(key: K, value: LocationInput[K]) =>
    setEditing((e) => (e ? { ...e, input: { ...e.input, [key]: value } } : e));

  return (
    <>
      <PageHeader
        size={embedded ? "section" : "page"}
        title="Storage"
        actions={
          <>
            {manage && (
              <>
                <Button icon={<Eraser size={14} />} busy={busy && !editing && !removing} disabled={rows.length === 0} onClick={() => setAskRetention(true)}>
                  Apply retention now
                </Button>
                <Button variant="primary" icon={<FolderPlus size={14} />} onClick={() => setEditing({ id: null, input: { ...BLANK } })}>
                  Add location
                </Button>
              </>
            )}
            <IconButton label="Refresh" onClick={() => void locations.reload()}>
              <RefreshCw size={15} />
            </IconButton>
          </>
        }
      />
      <div className="flex-1 overflow-auto p-4">
        {locations.loading && !locations.data ? (
          <Spinner label="Loading storage" />
        ) : locations.error && !locations.data ? (
          <Notice tone="crit">{locations.error}</Notice>
        ) : rows.length === 0 ? (
          <EmptyState
            icon={<HardDrive size={30} />}
            title="No storage location"
            action={
              manage && (
                <Button variant="primary" icon={<FolderPlus size={14} />} onClick={() => setEditing({ id: null, input: { ...BLANK } })}>
                  Add location
                </Button>
              )
            }
          >
            Local recording needs at least one folder on a local disk or a network share. Add one to start recording.
          </EmptyState>
        ) : (
          <div className="grid gap-3 xl:grid-cols-2">
            {rows.map((loc) => (
              <Card
                key={loc.id}
                title={
                  <span className="flex items-center gap-2">
                    {loc.name}
                    {!loc.enabled && <Badge>Disabled</Badge>}
                  </span>
                }
                actions={
                  manage && (
                    <>
                      <IconButton
                        label={`Edit ${loc.name}`}
                        onClick={() =>
                          setEditing({
                            id: loc.id,
                            input: { name: loc.name, path: loc.path, min_free_gb: loc.min_free_gb, retention_days: loc.retention_days, enabled: loc.enabled },
                          })
                        }
                      >
                        <Pencil size={14} />
                      </IconButton>
                      <IconButton label={`Remove ${loc.name}`} onClick={() => setRemoving(loc)}>
                        <Trash2 size={14} />
                      </IconButton>
                    </>
                  )
                }
              >
                <div data-selectable className="mb-3 truncate font-mono text-xs text-muted" title={loc.path}>
                  {loc.path}
                </div>
                <SpaceBar loc={loc} />
                <dl className="mt-3 grid grid-cols-2 gap-x-4 gap-y-1.5 text-[13px] sm:grid-cols-4">
                  <div>
                    <dt className="text-xs text-muted">Recordings</dt>
                    <dd className="tabular">{loc.recordings.toLocaleString()}</dd>
                  </div>
                  <div>
                    <dt className="text-xs text-muted">Recorded</dt>
                    <dd className="tabular">{formatBytes(loc.recorded_bytes)}</dd>
                  </div>
                  <div>
                    <dt className="text-xs text-muted">Keep for</dt>
                    <dd className="tabular">{loc.retention_days} days</dd>
                  </div>
                  <div>
                    <dt className="text-xs text-muted">Oldest</dt>
                    <dd className="tabular">{loc.oldest_recording ? formatDateTime(loc.oldest_recording) : "None"}</dd>
                  </div>
                </dl>
              </Card>
            ))}
          </div>
        )}
      </div>

      {editing && (
        <Modal
          title={editing.id === null ? "Add storage location" : "Edit storage location"}
          onClose={() => setEditing(null)}
          footer={
            <>
              <Button onClick={() => setEditing(null)}>Cancel</Button>
              <Button variant="primary" busy={busy} onClick={() => (warnings.length > 0 ? setAskSave(warnings) : void save())}>
                {editing.id === null ? "Add" : "Save"}
              </Button>
            </>
          }
        >
          <div className="space-y-3">
            <Field label="Name">
              <Input value={editing.input.name} maxLength={64} onChange={(e) => set("name", e.target.value)} placeholder="Main recording disk" />
            </Field>
            <Field
              label="Folder"
              hint={editing.id === null ? "A full path, such as D:\\CCTV or \\\\server\\share\\cctv. It is created if needed and checked for write access." : "The folder of an existing location cannot be changed. Add a new location instead."}
            >
              <Input value={editing.input.path ?? ""} disabled={editing.id !== null} onChange={(e) => set("path", e.target.value)} placeholder="D:\CCTV" className="font-mono" />
            </Field>
            <div className="grid grid-cols-2 gap-3">
              <Field label="Free-space reserve (GB)" hint="Oldest recordings are removed to keep this much free.">
                <Input type="number" min={1} max={100000} value={editing.input.min_free_gb} onChange={(e) => set("min_free_gb", Number(e.target.value))} />
              </Field>
              <Field label="Keep recordings for (days)" hint="Older recordings are removed automatically.">
                <Input type="number" min={1} max={3650} value={editing.input.retention_days} onChange={(e) => set("retention_days", Number(e.target.value))} />
              </Field>
            </div>
            <Checkbox label="Use this location for new recordings" checked={editing.input.enabled} onChange={(e) => set("enabled", e.target.checked)} />
            {warnings.map((w) => (
              <Notice key={w} tone="warn">
                {w}
              </Notice>
            ))}
          </div>
        </Modal>
      )}

      {askSave && editing && (
        <Confirm
          title="Save storage location?"
          danger
          busy={busy}
          confirmLabel="Save"
          onCancel={() => setAskSave(null)}
          onConfirm={() => void save()}
          message={
            <ul className="list-disc space-y-1 pl-5">
              {askSave.map((w) => (
                <li key={w}>{w}</li>
              ))}
            </ul>
          }
        />
      )}
      {askRetention && (
        <Confirm
          title="Apply retention now?"
          danger
          confirmLabel="Delete old recordings"
          onCancel={() => setAskRetention(false)}
          onConfirm={() => void applyRetention()}
          message={
            <>
              <p className="mb-2">These recordings are deleted now:</p>
              <ul className="list-disc space-y-1 pl-5">
                {rows.map((l) => (
                  <li key={l.id}>
                    {l.name}: older than {l.retention_days} days{l.oldest_recording ? ` (oldest is ${formatDateTime(l.oldest_recording)})` : " (none yet)"}
                    {l.free_bytes !== null && l.free_bytes < l.min_free_gb * 1024 ** 3 && ", and the oldest until " + l.min_free_gb + " GB is free"}
                  </li>
                ))}
              </ul>
              <p className="mt-2">This cannot be undone.</p>
            </>
          }
        />
      )}
      {removing && removing.recordings > 0 && (
        <Modal title="Location still in use" onClose={() => setRemoving(null)} width={420} footer={<Button onClick={() => setRemoving(null)}>Close</Button>}>
          <p className="text-[13px] text-muted">
            "{removing.name}" holds {removing.recordings} recording(s), so it cannot be removed. Delete them in Settings › Recorded files, wait for retention to remove them, or
            edit the location and untick "Use this location for new recordings" to stop writing to it.
          </p>
        </Modal>
      )}
      {removing && removing.recordings === 0 && (
        <Confirm
          title="Remove storage location"
          danger
          busy={busy}
          confirmLabel="Remove"
          onCancel={() => setRemoving(null)}
          onConfirm={() => void remove()}
          message={`Remove "${removing.name}"? The folder itself is left on disk.`}
        />
      )}
    </>
  );
}
