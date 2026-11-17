// Clip export from recorders (NVR / DVR) and the list of export jobs, in
// the style of SmartPSS's download centre. Data: export_device_clip,
// list_device_exports, cancel_device_export. Exports run in the background
// at about real time; jobs are kept by the backend until the app restarts
// (the files stay).

import { Download, X } from "lucide-react";
import { useState } from "react";
import { api, errorMessage, type DeviceExportJob, type StreamProfile } from "../../services/api";
import { formatBytes, formatDuration } from "../../services/format";
import { useApp } from "../../services/store";
import { Button, EmptyState, Field, Modal, Notice, SegmentedControl, Status } from "../../components/ui";
import { fromLocalInput, toLocalInput } from "./search";

/** "MB_Reception_20261116_175800-180300.mp4", as the backend names clips. */
export function suggestedClipName(camera: string, start: number, end: number): string {
  const safe = camera.replace(/[^A-Za-z0-9._-]+/g, "_").replace(/^[._]+|[._]+$/g, "") || "Camera";
  const d = (t: number) => toLocalInput(t).replace(/[-:]/g, "").replace("T", "_");
  return `${safe}_${d(start)}-${d(end).slice(9)}.mp4`;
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

export function ExportClipDialog({ channelId, camera, initial, onQueued, onClose }: { channelId: number; camera: string; initial: { start: number; end: number }; onQueued: (job: DeviceExportJob) => void; onClose: () => void }) {
  const [start, setStart] = useState(toLocalInput(initial.start));
  const [end, setEnd] = useState(toLocalInput(initial.end));
  const [profile, setProfile] = useState<StreamProfile>("main");
  const [speed, setSpeed] = useState(1);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const s = fromLocalInput(start);
  const e = fromLocalInput(end);
  const invalid = validateClip(s, e);

  const submit = async () => {
    if (invalid) return;
    setBusy(true);
    setError(null);
    try {
      const path = await askWhereToSave(suggestedClipName(camera, s, e));
      if (path === null) return; // cancelled in the dialog
      const target = path && !/\.mp4$/i.test(path) ? `${path}.mp4` : path;
      const job = await api.exportDeviceClip(channelId, toLocalInput(s), toLocalInput(e), profile, speed, target ?? undefined);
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
          Camera <b className="font-medium text-fg">{camera}</b>. The clip is copied from the recorder into this computer's exports folder, with a report (SHA-256, camera,
          recorder, period, clock offset, user) beside it.
        </p>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Start" required>
            <input type="datetime-local" step={1} value={start} onChange={(ev) => setStart(ev.target.value)} className={inputClass} />
          </Field>
          <Field label="End" required error={invalid ?? undefined}>
            <input type="datetime-local" step={1} value={end} onChange={(ev) => setEnd(ev.target.value)} className={inputClass} />
          </Field>
        </div>
        <div>
          <div className="mb-1.5 text-xs font-medium text-muted">Stream</div>
          <SegmentedControl
            label="Stream"
            value={profile}
            onChange={setProfile}
            options={[
              { id: "main", label: "Main (full quality)" },
              { id: "sub", label: "Sub (smaller file)" },
            ]}
          />
        </div>
        <div>
          <div className="mb-1.5 text-xs font-medium text-muted">Copy speed</div>
          <SegmentedControl
            label="Copy speed"
            size="sm"
            value={String(speed)}
            onChange={(v) => setSpeed(Number(v))}
            options={["1", "2", "4", "8"].map((v) => ({ id: v, label: `${v}×` }))}
          />
        </div>
        {!invalid && (
          <Notice tone="neutral">
            At {speed}× this {formatDuration((e - s) / 1000)} clip takes about {formatDuration((e - s) / 1000 / speed)} to copy
            {speed > 1 ? ", if the recorder supports faster copying; otherwise it runs at real time" : ""}. It continues in the background; follow it under Exports.
          </Notice>
        )}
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

/** Seconds left for a running job, from its period length and progress. */
export function remaining(job: Pick<DeviceExportJob, "start" | "end" | "progress" | "state">): number | null {
  if (job.state !== "running" && job.state !== "queued") return null;
  const len = (fromLocalInput(job.end) - fromLocalInput(job.start)) / 1000;
  if (!Number.isFinite(len)) return null;
  return Math.max(0, Math.round(len * (1 - Math.min(1, Math.max(0, job.progress)))));
}

export function ExportsPanel({ jobs, error, onCancel, onClose }: { jobs: DeviceExportJob[] | null; error: string | null; onCancel: (id: number) => void; onClose: () => void }) {
  return (
    <Modal title="Exports" icon={<Download size={20} className="text-accent" aria-hidden />} onClose={onClose} width={760}>
      <div className="grid gap-2">
        {error && <Notice tone="crit">{error}</Notice>}
        {jobs && jobs.length === 0 && <EmptyState title="No exports">Clips you export from the recorders appear here while CUL VMS is running. Exported files stay in the exports folder.</EmptyState>}
        <ul className="grid gap-2" aria-live="polite">
          {(jobs ?? []).map((j) => {
            const st = STATE[j.state];
            const left = remaining(j);
            const pct = Math.round(Math.min(1, Math.max(0, j.progress)) * 100);
            return (
              <li key={j.id} className="rounded-[12px] border border-line bg-c-lowest p-3">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate text-[13px] font-medium">
                    {j.camera} <span className="font-normal text-faint">· {j.device}</span>
                  </span>
                  <Status status={st.status} label={st.label} />
                  {(j.state === "queued" || j.state === "running") && (
                    <Button size="sm" variant="text" icon={<X size={13} />} onClick={() => onCancel(j.id)}>
                      Cancel
                    </Button>
                  )}
                </div>
                <div className="tabular mt-0.5 text-[11.5px] text-muted">
                  {j.start.replace("T", " ")} to {j.end.slice(11)}
                  {j.bytes > 0 && ` · ${formatBytes(j.bytes)}`}
                  {left !== null && j.state === "running" && ` · about ${formatDuration(left)} left`}
                  {j.requested_by && ` · by ${j.requested_by}`}
                </div>
                {(j.state === "running" || j.state === "queued") && (
                  <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-c-highest" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100} aria-label={`Export of ${j.camera}`}>
                    <div className="h-full rounded-full bg-accent transition-[width]" style={{ width: `${pct}%` }} />
                  </div>
                )}
                {j.file && j.state === "done" && (
                  <div data-selectable className="mt-1.5 truncate font-mono text-[11px] text-faint" title={j.file}>
                    {j.file}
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
  useApp.getState().toast("success", `Export of ${job.camera} started (${job.start.slice(11)} to ${job.end.slice(11)}).`, { label: "Show exports", run: show });
}
