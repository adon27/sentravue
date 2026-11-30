// Clip export from recorders (NVR / DVR) and the list of export jobs, in
// the style of SmartPSS's download centre. Data: export_device_clip,
// list_device_exports, cancel_device_export. Exports run in the background;
// jobs are kept by the backend until the app restarts (the files stay).

import { Download, FolderOpen, X } from "lucide-react";
import { useState } from "react";
import { api, errorMessage, type DeviceExportJob } from "../../services/api";
import { formatBytes, formatDateTime, formatDuration } from "../../services/format";
import { attempt, useApp } from "../../services/store";
import { Button, EmptyState, Field, Modal, Notice, Status } from "../../components/ui";
import { fromLocalInput, toLocalInput } from "./search";

/** As the backend's safe_part: letters, digits and "-", other runs as one "_". */
const safePart = (s: string, max: number) =>
  s
    .replace(/[^A-Za-z0-9-]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, max)
    .replace(/_+$/, "");

/** "MB_Reception_Library_NVR_20261116_175800-180300.mp4", as the backend names clips. */
export function suggestedClipName(camera: string, recorder: string, start: number, end: number): string {
  const cam = safePart(camera, 60) || "Camera";
  const rec = safePart(recorder, 40);
  const d = (t: number) => toLocalInput(t).replace(/[-:]/g, "").replace("T", "_");
  return `${cam}${rec ? `_${rec}` : ""}_${d(start)}-${d(end).slice(9)}.mp4`;
}

/** Asks where to save (Windows "Save as"); null when cancelled. Outside the app (tests): the clip folder. */
async function askWhereToSave(name: string): Promise<string | null | undefined> {
  try {
    const { save } = await import("@tauri-apps/plugin-dialog");
    // The clip folder as the starting place; never wait long for it.
    const folders = await Promise.race([api.fileFolders().catch(() => null), new Promise<null>((r) => setTimeout(() => r(null), 1500))]);
    const defaultPath = folders ? `${folders.clips}\\${name}` : name;
    return await save({ title: "Save the clip as", defaultPath, filters: [{ name: "MP4 video", extensions: ["mp4"] }] });
  } catch {
    return undefined;
  }
}

export const MAX_CLIP_MS = 4 * 3_600_000;

export function validateClip(start: number, end: number): string | null {
  if (!Number.isFinite(start) || !Number.isFinite(end)) return "Enter a start and an end.";
  if (end <= start) return "The end must be after the start.";
  if (end - start > MAX_CLIP_MS) return "A clip can be at most 4 hours long.";
  return null;
}

const inputClass = "h-9 w-full rounded-[10px] border border-line-strong bg-c-lowest px-3 text-[13px] text-fg [color-scheme:dark]";

export function ExportClipDialog({
  channelId,
  camera,
  recorder,
  initial,
  onQueued,
  onClose,
}: {
  channelId: number;
  camera: string;
  recorder: string;
  initial: { start: number; end: number };
  onQueued: (job: DeviceExportJob) => void;
  onClose: () => void;
}) {
  const [start, setStart] = useState(toLocalInput(initial.start));
  const [end, setEnd] = useState(toLocalInput(initial.end));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const s =fromLocalInput(start);
  const e = fromLocalInput(end);
  const invalid = validateClip(s, e);

  const submit = async () => {
    if (invalid) return;
    setBusy(true);
    setError(null);
    try {
      const path = await askWhereToSave(suggestedClipName(camera, recorder, s, e));
      if (path === null) return; // cancelled in the dialog
      const target = path && !/\.mp4$/i.test(path) ? `${path}.mp4` : path;
      // Recorders record the main stream only, so clips are always main.
      const job = await api.exportDeviceClip(channelId, toLocalInput(s), toLocalInput(e), "main", 1, target ?? undefined);
      onQueued(job);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title="Export clip from the recorder"
      icon={<Download size={20} className="text-accent" aria-hidden />}
      onClose={onClose}
      width={520}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" busy={busy} disabled={!!invalid} onClick={() => void submit()}>
            Export…
          </Button>
        </>
      }
    >
      <div className="grid gap-3">
        <p className="text-[13px] text-muted">
          <b className="font-medium text-fg">{camera}</b>
          {recorder && ` · ${recorder}`}
          {!invalid && ` · ${formatDuration((e - s) / 1000)}`}
        </p>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Start" required>
            <input type="datetime-local" step={1} value={start} onChange={(ev) => setStart(ev.target.value)} className={inputClass} />
          </Field>
          <Field label="End" required error={invalid ?? undefined}>
            <input type="datetime-local" step={1} value={end} onChange={(ev) => setEnd(ev.target.value)} className={inputClass} />
          </Field>
        </div>
        {error && <Notice tone="crit">Not started: {error}</Notice>}
      </div>
    </Modal>
  );
}

const STATE: Record<DeviceExportJob["state"], { status: string; label: string }> = {
  queued: { status: "waiting", label: "Queued" },
  running: { status: "recording", label: "Copying" },
  done: { status: "complete", label: "Done" },
  failed: { status: "error", label: "Failed" },
  cancelled: { status: "idle", label: "Cancelled" },
};

/** True when a finished job's report notes gaps, unmatched joints or reconnections. */
export function hasGaps(job: Pick<DeviceExportJob, "state" | "message">): boolean {
  return job.state === "done" && /gap\(s\)|joint\(s\)|re-established/.test(job.message);
}

const TIME = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" });

/** "17 Nov 2026, 23:58:00 to 00:03:00", with the end date when the clip crosses midnight. */
export function clipPeriod(start: string, end: string): string {
  const s = fromLocalInput(start);
  const e = fromLocalInput(end);
  if (!Number.isFinite(s) || !Number.isFinite(e)) return `${start} to ${end}`;
  const sameDay = start.slice(0, 10) === end.slice(0, 10);
  return `${formatDateTime(start)} to ${sameDay ? TIME.format(new Date(e)) : formatDateTime(end)}`;
}

/** First sighting of each running job: time and progress, for the time-left estimate. */
const seen = new Map<number, { t: number; p: number }>();

/** Seconds left for a running job, from its progress since it was first seen (null until it can be told). */
export function remaining(job: Pick<DeviceExportJob, "progress" | "state">, first: { t: number; p: number } | undefined, now: number): number | null {
  if (job.state !== "running" || !first) return null;
  const p = Math.min(1, Math.max(0, job.progress));
  const elapsed = now - first.t;
  const done = p - first.p;
  if (elapsed < 3000 || done <= 0.005) return null;
  return Math.max(0, Math.round(((elapsed / done) * (1 - p)) / 1000));
}

export function ExportsPanel({ jobs, error, onCancel, onClose }: { jobs: DeviceExportJob[] | null; error: string | null; onCancel: (id: number) => void; onClose: () => void }) {
  /** The job whose Stop waits for confirmation, asked in its row (a dialog over this one would close both on Escape). */
  const [stopping, setStopping] = useState<number | null>(null);
  const now = Date.now();
  for (const j of jobs ?? []) if (j.state === "running" && !seen.has(j.id)) seen.set(j.id, { t: now, p: j.progress });
  return (
    <Modal title="Exports" icon={<Download size={20} className="text-accent" aria-hidden />} onClose={onClose} width={760}>
      <div className="grid gap-2">
        {error && <Notice tone="crit">{error}</Notice>}
        {jobs && jobs.length === 0 && <EmptyState title="No exports">Clips you export are listed here until Sentravue is closed.</EmptyState>}
        <ul className="grid gap-2" aria-live="polite">
          {(jobs ?? []).map((j) => {
            const gaps = hasGaps(j);
            const st = gaps ? { status: "interrupted", label: "Done – gaps" } : STATE[j.state];
            const left = remaining(j, seen.get(j.id), now);
            const pct = Math.round(Math.min(1, Math.max(0, j.progress)) * 100);
            return (
              <li key={j.id} className="rounded-[12px] border border-line bg-c-lowest p-3">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate text-[13px] font-medium">
                    {j.camera} <span className="font-normal text-faint">· {j.device}</span>
                  </span>
                  <Status status={st.status} label={st.label} />
                  {(j.state === "queued" || j.state === "running") && (
                    <Button size="sm" variant="text" icon={<X size={13} />} aria-label={`Stop export of ${j.camera}`} onClick={() => setStopping(j.id)}>
                      Stop
                    </Button>
                  )}
                </div>
                <div className="tabular mt-0.5 text-[11.5px] text-muted">
                  {clipPeriod(j.start, j.end)}
                  {j.bytes > 0 && ` · ${formatBytes(j.bytes)}`}
                  {left !== null && ` · about ${formatDuration(left)} left`}
                  {j.requested_by && ` · by ${j.requested_by}`}
                </div>
                {stopping === j.id && (j.state === "queued" || j.state === "running") && (
                  <div role="alertdialog" aria-label={`Stop export of ${j.camera}?`} className="mt-2 flex flex-wrap items-center gap-2 rounded-[10px] border border-crit/50 px-3 py-2 text-[12.5px]">
                    <span className="flex-1">Stop export of {j.camera}? The partial file is deleted.</span>
                    <Button size="sm" variant="tonal" onClick={() => setStopping(null)}>
                      Keep going
                    </Button>
                    <Button
                      size="sm"
                      variant="filled"
                      className="!bg-crit !text-[#2b0609] hover:!bg-crit/90"
                      onClick={() => {
                        setStopping(null);
                        onCancel(j.id);
                      }}
                    >
                      Stop export
                    </Button>
                  </div>
                )}
                {(j.state === "running" || j.state === "queued") && (
                  <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-c-highest" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100} aria-label={`Export of ${j.camera}`}>
                    <div className="h-full rounded-full bg-accent transition-[width]" style={{ width: `${pct}%` }} />
                  </div>
                )}
                {j.file && j.state === "done" && (
                  <div className="mt-1.5 flex items-center gap-2">
                    <span data-selectable className="min-w-0 flex-1 truncate font-mono text-[11px] text-faint" title={j.file}>
                      {j.file}
                    </span>
                    <Button size="sm" variant="tonal" icon={<FolderOpen size={13} />} onClick={() => void attempt(() => api.revealDeviceExport(j.id))}>
                      Open folder
                    </Button>
                  </div>
                )}
                {j.message && <div className={j.state === "failed" ? "mt-1 text-xs text-crit" : "mt-1 text-xs text-warn"}>{j.message}</div>}
              </li>
            );
          })}
        </ul>
      </div>
    </Modal>
  );
}

/** Snackbar for a queued export, with a shortcut to the list. */
export function announceQueued(job: DeviceExportJob, show: () => void) {
  useApp.getState().toast("success", `Export of ${job.camera} started (${clipPeriod(job.start, job.end)}).`, { label: "Show exports", run: show });
}
