// Local recording: per-camera schedules, manual recording, recorded files.

import { CalendarClock, Circle, Copy, Pencil, Plus, RefreshCw, ShieldCheck, Square, Trash2, X } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import {
  api,
  type ActiveRecording,
  type RecordableChannel,
  type Recording,
  type RecordingSchedule,
  type ScheduleInput,
  type ScheduleMode,
  type StreamProfile,
} from "../services/api";
import { formatBytes, formatDateTime, formatDuration } from "../services/format";
import { attempt, useApp } from "../services/store";
import { usePolling } from "../hooks";
import { localDay, dayBounds, recordingSeconds } from "../modules/playback/plan";
import {
  Badge,
  Button,
  Confirm,
  cx,
  EmptyState,
  Field,
  IconButton,
  Input,
  Modal,
  Notice,
  PageHeader,
  Select,
  Spinner,
  Status,
  Table,
  Tabs,
  Td,
  Th,
} from "../components/ui";

const DAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
type Range = [number, number];
type Week = Range[][];

const emptyWeek = (): Week => DAYS.map(() => []);

function parseWeek(json: string): Week {
  try {
    const v = JSON.parse(json) as unknown;
    if (Array.isArray(v) && v.length === 7) return v.map((d) => (Array.isArray(d) ? (d as Range[]).map(([s, e]) => [s, e] as Range) : []));
  } catch {
    // fall through
  }
  return emptyWeek();
}

const toHhmm = (m: number) => `${String(Math.floor(m / 60) % 24).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
function fromHhmm(v: string, isEnd: boolean): number {
  const [h, m] = v.split(":").map(Number);
  const minutes = (h || 0) * 60 + (m || 0);
  // An end time of 00:00 means midnight at the end of the day.
  return isEnd && minutes === 0 ? 1440 : minutes;
}

function weekSummary(week: Week): string {
  const active = week.map((d, i) => (d.length ? DAYS[i].slice(0, 3) : null)).filter(Boolean);
  if (active.length === 0) return "No ranges";
  const hours = week.flat().reduce((t, [s, e]) => t + (e - s), 0) / 60;
  return `${active.join(", ")} · ${hours.toFixed(hours % 1 ? 1 : 0)} h/week`;
}

function DayBar({ ranges }: { ranges: Range[] }) {
  return (
    <div className="relative h-2 w-full rounded bg-surface-3" aria-hidden>
      {ranges.map(([s, e], i) => (
        <div key={i} className="absolute inset-y-0 rounded bg-accent" style={{ left: `${(s / 1440) * 100}%`, width: `${((e - s) / 1440) * 100}%` }} />
      ))}
    </div>
  );
}

// ---- schedule editor -----------------------------------------------------------

function ScheduleEditor({
  channel,
  current,
  onClose,
  onSaved,
}: {
  channel: RecordableChannel;
  current: RecordingSchedule | undefined;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [mode, setMode] = useState<ScheduleMode>(current?.mode ?? "none");
  const [profile, setProfile] = useState<StreamProfile>(current?.profile ?? "main");
  const [week, setWeek] = useState<Week>(() => (current?.mode === "scheduled" ? parseWeek(current.weekly) : DAYS.map((_, i) => (i < 5 ? [[480, 1080] as Range] : []))));
  const [busy, setBusy] = useState(false);

  const problem = useMemo(() => {
    if (mode !== "scheduled") return null;
    if (week.every((d) => d.length === 0)) return "Add at least one time range.";
    for (const [i, day] of week.entries()) {
      for (const [s, e] of day) if (s >= e) return `${DAYS[i]}: each range must start before it ends.`;
      const sorted = [...day].sort((a, b) => a[0] - b[0]);
      for (let j = 1; j < sorted.length; j++) if (sorted[j][0] < sorted[j - 1][1]) return `${DAYS[i]}: two ranges overlap.`;
    }
    return null;
  }, [mode, week]);

  const update = (day: number, idx: number, which: 0 | 1, value: string) =>
    setWeek((w) => w.map((d, i) => (i !== day ? d : d.map((r, j) => (j !== idx ? r : ((which === 0 ? [fromHhmm(value, false), r[1]] : [r[0], fromHhmm(value, true)]) as Range))))));
  const addRange = (day: number) => setWeek((w) => w.map((d, i) => (i === day ? [...d, [0, 1440] as Range] : d)));
  const removeRange = (day: number, idx: number) => setWeek((w) => w.map((d, i) => (i === day ? d.filter((_, j) => j !== idx) : d)));
  const copyMonday = (days: number[]) => setWeek((w) => w.map((d, i) => (days.includes(i) ? w[0].map((r) => [...r] as Range) : d)));

  const save = async () => {
    setBusy(true);
    const input: ScheduleInput = { mode, profile, weekly: mode === "scheduled" ? week : [] };
    const ok = await attempt(async () => {
      await api.setRecordingSchedule(channel.id, input);
      return true;
    }, "Recording schedule saved.");
    setBusy(false);
    if (ok !== undefined) onSaved();
  };

  return (
    <Modal
      title={`Recording schedule · ${channel.name}`}
      onClose={onClose}
      width={640}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" busy={busy} disabled={!!problem} onClick={() => void save()}>
            Save
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <div role="radiogroup" aria-label="Recording mode" className="grid grid-cols-3 gap-2">
          {(
            [
              ["none", "Off", "Only manual recording"],
              ["continuous", "Continuous", "Record all the time"],
              ["scheduled", "Weekly schedule", "Record during set hours"],
            ] as const
          ).map(([id, label, hint]) => (
            <button
              key={id}
              type="button"
              role="radio"
              aria-checked={mode === id}
              onClick={() => setMode(id)}
              className={cx("rounded-md border px-3 py-2 text-left", mode === id ? "border-accent bg-accent/10" : "border-line hover:bg-surface-2")}
            >
              <div className="text-[13px] font-medium">{label}</div>
              <div className="text-xs text-muted">{hint}</div>
            </button>
          ))}
        </div>
        {mode !== "none" && (
          <Field label="Stream to record" hint={channel.has_sub_stream ? "The sub stream uses far less disk space but has lower resolution." : "This camera has no sub stream configured."}>
            <Select value={profile} onChange={(e) => setProfile(e.target.value as StreamProfile)}>
              <option value="main">Main stream (full quality)</option>
              {channel.has_sub_stream && <option value="sub">Sub stream (smaller files)</option>}
            </Select>
          </Field>
        )}
        {mode === "scheduled" && (
          <div>
            <div className="mb-2 flex items-center justify-between">
              <span className="text-xs font-medium text-muted">Weekly time ranges (computer's local time)</span>
              <span className="flex gap-1">
                <Button size="sm" icon={<Copy size={12} />} onClick={() => copyMonday([1, 2, 3, 4])}>
                  Monday to weekdays
                </Button>
                <Button size="sm" icon={<Copy size={12} />} onClick={() => copyMonday([1, 2, 3, 4, 5, 6])}>
                  Monday to all days
                </Button>
              </span>
            </div>
            <div className="space-y-2">
              {week.map((ranges, day) => (
                <div key={day} className="grid grid-cols-[84px_1fr] items-start gap-2">
                  <span className="pt-1.5 text-[13px]">{DAYS[day]}</span>
                  <div className="space-y-1.5">
                    <DayBar ranges={ranges} />
                    <div className="flex flex-wrap items-center gap-2">
                      {ranges.map(([s, e], idx) => (
                        <span key={idx} className="inline-flex items-center gap-1 rounded border border-line bg-surface-2 px-1.5 py-0.5">
                          <Input type="time" aria-label={`${DAYS[day]} range ${idx + 1} start`} value={toHhmm(s)} onChange={(ev) => update(day, idx, 0, ev.target.value)} className="!h-6 !w-[88px] text-xs" />
                          <span className="text-xs text-muted">to</span>
                          <Input type="time" aria-label={`${DAYS[day]} range ${idx + 1} end`} value={toHhmm(e)} onChange={(ev) => update(day, idx, 1, ev.target.value)} className="!h-6 !w-[88px] text-xs" />
                          <button type="button" aria-label="Remove range" className="text-muted hover:text-crit" onClick={() => removeRange(day, idx)}>
                            <X size={13} />
                          </button>
                        </span>
                      ))}
                      {ranges.length < 48 && (
                        <Button size="sm" variant="ghost" icon={<Plus size={12} />} onClick={() => addRange(day)}>
                          Range
                        </Button>
                      )}
                    </div>
                  </div>
                </div>
              ))}
            </div>
            <p className="mt-2 text-xs text-faint">An end time of 00:00 means midnight at the end of that day.</p>
          </div>
        )}
        {problem && <Notice tone="warn">{problem}</Notice>}
      </div>
    </Modal>
  );
}

// ---- schedules tab -------------------------------------------------------------

function activeLabel(a: ActiveRecording): { status: string; text: string } {
  if (a.state === "recording") return { status: "recording", text: `Recording · ${formatDuration(a.started_secs_ago)}` };
  if (a.state === "waiting") return { status: "waiting", text: "Waiting for video" };
  return { status: "error", text: a.state };
}

export function SchedulesTab() {
  const channels = usePolling(() => api.recordingChannels(), 60_000);
  const status = usePolling(() => api.recordingStatus(), 5_000);
  const [editing, setEditing] = useState<RecordableChannel | null>(null);
  const [busyId, setBusyId] = useState<number | null>(null);

  const schedules = new Map((status.data?.schedules ?? []).map((s) => [s.channel_id, s]));
  const active = new Map((status.data?.active ?? []).map((a) => [a.channel_id, a]));
  const rows = channels.data ?? [];

  const toggle = async (c: RecordableChannel, a: ActiveRecording | undefined) => {
    setBusyId(c.id);
    if (a) await attempt(() => api.stopRecording(c.id), "Recording stopped.");
    else await attempt(() => api.startRecording(c.id, schedules.get(c.id)?.profile ?? "main"), "Recording started.");
    setBusyId(null);
    void status.reload();
  };

  if ((channels.loading && !channels.data) || (status.loading && !status.data)) return <Spinner label="Loading recording status" />;
  const error = channels.error ?? status.error;
  if (error && (!channels.data || !status.data)) return <div className="p-4"><Notice tone="crit">{error}</Notice></div>;

  return (
    <>
      {status.data && !status.data.storage_ready && (
        <div className="border-b border-line p-3">
          <Notice tone="warn">
            Recording is not possible: {status.data.storage_message || "no usable storage location"}. An administrator can add one in Settings › Storage.
          </Notice>
        </div>
      )}
      {rows.length === 0 ? (
        <EmptyState icon={<CalendarClock size={30} />} title="No cameras">Add devices and cameras first. Only cameras you have access to are listed.</EmptyState>
      ) : (
        <Table className="flex-1">
          <thead>
            <tr>
              <Th>Camera</Th>
              <Th>Device</Th>
              <Th>Schedule</Th>
              <Th>Stream</Th>
              <Th>Now</Th>
              <Th />
            </tr>
          </thead>
          <tbody>
            {rows.map((c) => {
              const sch = schedules.get(c.id);
              const a = active.get(c.id);
              const label = a && activeLabel(a);
              const scheduleDriven = a && a.trigger !== "manual";
              return (
                <tr key={c.id} className={cx(!c.enabled && "opacity-60")}>
                  <Td className="font-medium">{c.name}</Td>
                  <Td className="text-muted">{c.device_name}</Td>
                  <Td>
                    {!sch ? (
                      <span className="text-muted">Off</span>
                    ) : sch.mode === "continuous" ? (
                      "Continuous"
                    ) : (
                      <span title={weekSummary(parseWeek(sch.weekly))}>Weekly · {weekSummary(parseWeek(sch.weekly))}</span>
                    )}
                  </Td>
                  <Td className="text-muted">{sch ? (sch.profile === "sub" ? "Sub" : "Main") : a ? (a.profile === "sub" ? "Sub" : "Main") : "–"}</Td>
                  <Td>
                    {!c.enabled ? (
                      <Badge>Disabled</Badge>
                    ) : label ? (
                      <span className="flex items-center gap-2">
                        <Status status={label.status} />
                        <span className="text-xs text-muted" title={label.text}>
                          {label.status === "recording" ? formatDuration(a.started_secs_ago) : label.status === "error" ? label.text : ""}
                        </span>
                        {a.trigger === "manual" && <Badge tone="info">Manual</Badge>}
                      </span>
                    ) : (
                      <span className="text-muted">Idle</span>
                    )}
                  </Td>
                  <Td className="whitespace-nowrap text-right">
                    <Button
                      size="sm"
                      variant={a ? "danger" : "secondary"}
                      icon={a ? <Square size={12} /> : <Circle size={12} className="fill-crit text-crit" />}
                      busy={busyId === c.id}
                      disabled={!c.enabled || !!scheduleDriven || (!a && !status.data?.storage_ready)}
                      title={scheduleDriven ? "Controlled by the schedule. Change the schedule to stop it." : undefined}
                      onClick={() => void toggle(c, a)}
                    >
                      {a ? "Stop" : "Record now"}
                    </Button>
                    <IconButton label="Edit schedule" onClick={() => setEditing(c)} className="ml-1">
                      <Pencil size={14} />
                    </IconButton>
                  </Td>
                </tr>
              );
            })}
          </tbody>
        </Table>
      )}
      {editing && (
        <ScheduleEditor
          channel={editing}
          current={schedules.get(editing.id)}
          onClose={() => setEditing(null)}
          onSaved={() => {
            setEditing(null);
            void status.reload();
          }}
        />
      )}
    </>
  );
}

// ---- files tab -----------------------------------------------------------------

/** Recordings named in the delete confirmation; more are counted. */
const MAX_LISTED = 12;

export function FilesTab() {
  const channels = usePolling(() => api.recordingChannels(), 60_000);
  const [channel, setChannel] = useState("");
  const [day, setDay] = useState(localDay());
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const files = usePolling(
    () => api.searchRecordings({ ...dayBounds(day), channel_ids: channel ? [Number(channel)] : [], limit: 5000 }),
    30_000,
    [channel, day],
  );
  const rows = files.data ?? [];
  const finished = rows.filter((r) => r.status !== "recording");
  // A ticked file belongs to the camera and day shown: changing either clears
  // the ticks, and only rows on screen can be deleted (never hidden ones).
  useEffect(() => setSelected(new Set()), [channel, day]);
  const chosen = finished.filter((r) => selected.has(r.id));
  const recorderOf = new Map((channels.data ?? []).map((c) => [c.id, c.device_name]));

  const verify = async (r: Recording) => {
    const v = await attempt(() => api.verifyRecording(r.id));
    if (v) {
      useApp.getState().toast(v.intact ? "success" : "warning", `${formatDateTime(r.started_at)}: ${v.detail}.`);
      void files.reload();
    }
  };

  const remove = async () => {
    setBusy(true);
    const n = await attempt(() => api.deleteRecordings(chosen.map((r) => r.id)));
    setBusy(false);
    setConfirm(false);
    if (n !== undefined) {
      useApp.getState().toast("success", `${n} recording(s) deleted.`);
      setSelected(new Set());
      void files.reload();
    }
  };

  const toggle = (id: number) =>
    setSelected((s) => {
      const next = new Set(s);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  return (
    <>
      <div className="flex flex-wrap items-center gap-2 border-b border-line bg-surface px-3 py-2">
        <Select aria-label="Camera" className="!h-7 !w-56 text-xs" value={channel} onChange={(e) => setChannel(e.target.value)}>
          <option value="">All cameras</option>
          {(channels.data ?? []).map((c) => (
            <option key={c.id} value={c.id}>
              {c.name} · {c.device_name}
            </option>
          ))}
        </Select>
        <label className="flex items-center gap-1.5 text-xs text-muted">
          Day
          <Input type="date" value={day} onChange={(e) => e.target.value && setDay(e.target.value)} className="!h-7 !w-40 text-xs" />
        </label>
        <span className="flex-1" />
        <span className="text-xs text-muted tabular">
          {rows.length} file(s) · {formatBytes(rows.reduce((t, r) => t + r.size_bytes, 0))}
        </span>
        <Button size="sm" variant="danger" icon={<Trash2 size={12} />} disabled={chosen.length === 0} onClick={() => setConfirm(true)}>
          Delete {chosen.length > 0 ? chosen.length : ""}
        </Button>
        <IconButton label="Refresh" onClick={() => void files.reload()}>
          <RefreshCw size={15} />
        </IconButton>
      </div>
      {files.loading && !files.data ? (
        <Spinner label="Loading recordings" />
      ) : files.error && !files.data ? (
        <div className="p-4"><Notice tone="crit">{files.error}</Notice></div>
      ) : rows.length === 0 ? (
        <EmptyState title="No recordings">Nothing was recorded on this day for the selected cameras.</EmptyState>
      ) : (
        <Table className="flex-1">
          <thead>
            <tr>
              <Th>
                <input
                  type="checkbox"
                  aria-label="Select all finished recordings"
                  className="h-4 w-4 accent-[var(--accent)]"
                  checked={finished.length > 0 && finished.every((r) => selected.has(r.id))}
                  onChange={(e) => setSelected(e.target.checked ? new Set(finished.map((r) => r.id)) : new Set())}
                />
              </Th>
              <Th>Start</Th>
              <Th>Camera</Th>
              <Th>Length</Th>
              <Th>Size</Th>
              <Th>Trigger</Th>
              <Th>Status</Th>
              <Th />
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id}>
                <Td>
                  <input
                    type="checkbox"
                    aria-label={`Select recording from ${formatDateTime(r.started_at)}`}
                    className="h-4 w-4 accent-[var(--accent)]"
                    disabled={r.status === "recording"}
                    checked={selected.has(r.id)}
                    onChange={() => toggle(r.id)}
                  />
                </Td>
                <Td className="tabular whitespace-nowrap">{formatDateTime(r.started_at)}</Td>
                <Td>
                  <div className="max-w-48 truncate">{r.channel_name ?? <span className="text-muted">Deleted camera</span>}</div>
                </Td>
                <Td className="tabular">{formatDuration(recordingSeconds(r))}</Td>
                <Td className="tabular">{formatBytes(r.size_bytes)}</Td>
                <Td className="capitalize text-muted">{r.trigger}</Td>
                <Td>
                  <Status status={r.status} />
                </Td>
                <Td className="text-right">
                  {r.status !== "recording" && (
                    <IconButton label="Verify integrity" onClick={() => void verify(r)}>
                      <ShieldCheck size={14} />
                    </IconButton>
                  )}
                </Td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
      {confirm && chosen.length > 0 && (
        <Confirm
          title="Delete recordings"
          danger
          busy={busy}
          confirmLabel="Delete permanently"
          onCancel={() => setConfirm(false)}
          onConfirm={() => void remove()}
          message={
            <>
              <p>
                Permanently delete {chosen.length} recording(s)? The video files are removed from storage and cannot be recovered. The deletion is recorded in the audit log.
              </p>
              <ul aria-label="Recordings to delete" className="mt-2 max-h-40 overflow-auto text-[12.5px]">
                {chosen.slice(0, MAX_LISTED).map((r) => (
                  <li key={r.id} className="tabular">
                    {formatDateTime(r.started_at)} · {r.channel_name ?? "Deleted camera"}
                    {r.channel_id !== null && recorderOf.get(r.channel_id) ? ` · ${recorderOf.get(r.channel_id)}` : ""}
                  </li>
                ))}
                {chosen.length > MAX_LISTED && <li className="text-muted">and {chosen.length - MAX_LISTED} more</li>}
              </ul>
            </>
          }
        />
      )}
    </>
  );
}

export function RecordingsPage() {
  const can = useApp((s) => s.can);
  const [tab, setTab] = useState<"schedules" | "files">("schedules");
  return (
    <>
      <PageHeader title="Recordings" />
      <Tabs
        tabs={[
          { id: "schedules", label: "Schedules" },
          { id: "files", label: "Recorded files" },
        ]}
        value={tab}
        onChange={setTab}
      />
      {tab === "schedules" ? (
        <SchedulesTab />
      ) : can("playback.view") ? (
        <FilesTab />
      ) : (
        <div className="p-4">
          <Notice tone="info">Listing recorded files needs the "Search and play back recordings" permission.</Notice>
        </div>
      )}
    </>
  );
}
