// Tour & Task, as in SmartPSS: a tour is a grid whose windows each cycle
// through their own cameras, each shown for its own stay time. Tours run
// from Live View (Start tour), or by themselves on a schedule.

import { ArrowDown, ArrowUp, CalendarClock, Plus, Route, Trash2 } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api, errorMessage } from "../services/api";
import { useApp } from "../services/store";
import { usePolling } from "../hooks";
import { CameraList } from "../components/CameraList";
import { Button, Checkbox, Confirm, cx, EmptyState, Field, IconButton, Input, Notice, PageHeader, Select } from "../components/ui";
import {
  clampStay,
  DEFAULT_STAY,
  loadTours,
  MAX_STAY,
  MAX_TOURS,
  MIN_STAY,
  newTour,
  resizeTour,
  saveTours,
  tourHasCameras,
  type Tour,
} from "../services/tours";

const SIZES = [1, 2, 3, 4];
const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

export function ToursPage() {
  const toast = useApp((s) => s.toast);
  const can = useApp((s) => s.can);
  const tree = usePolling(() => api.cameraTree(), 30_000);
  const devices = usePolling(() => (can("devices.view") ? api.listDevices() : Promise.resolve([])), 60_000);
  const hosts = useMemo(() => new Map((devices.data ?? []).map((d) => [d.id, d.host])), [devices.data]);
  const names = useMemo(() => new Map((tree.data?.channels ?? []).map((c) => [c.id, c.name])), [tree.data]);

  const [tours, setTours] = useState<Tour[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [win, setWin] = useState(0);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  // Leaving with unsaved edits asks first (the page change is undone on Cancel).
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  useEffect(
    () =>
      useApp.subscribe((s, prev) => {
        if (prev.page !== "tour" || s.page === "tour" || !dirtyRef.current || s.phase !== "ready") return;
        if (!globalThis.confirm("Leave without saving your tour changes?")) useApp.setState({ page: "tour" });
      }),
    [],
  );

  useEffect(() => {
    loadTours()
      .then((t) => {
        setTours(t);
        setSelectedId(t[0]?.id ?? null);
      })
      .catch((e: unknown) => setError(errorMessage(e)));
  }, []);

  const tour = tours?.find((t) => t.id === selectedId) ?? null;
  const update = (fn: (t: Tour) => Tour) => {
    if (!tour) return;
    setTours((all) => (all ?? []).map((t) => (t.id === tour.id ? fn(t) : t)));
    setDirty(true);
  };

  const save = async () => {
    if (!tours) return;
    setSaving(true);
    try {
      await saveTours(tours);
      setDirty(false);
      toast("success", "Tours saved.");
    } catch (e) {
      toast("error", `Not saved: ${errorMessage(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const add = () => {
    if (!tours || tours.length >= MAX_TOURS) return;
    const t = newTour(`Tour ${tours.length + 1}`);
    setTours([...tours, t]);
    setSelectedId(t.id);
    setWin(0);
    setDirty(true);
  };

  const remove = () => {
    if (!tour || !tours) return;
    const rest = tours.filter((t) => t.id !== tour.id);
    setTours(rest);
    setSelectedId(rest[0]?.id ?? null);
    setWin(0);
    setDirty(true);
    setConfirmDelete(false);
  };

  const window = tour?.windows[win] ?? null;
  const inWindow = useMemo(() => new Set(window?.entries.map((e) => e.channel) ?? []), [window]);
  const toggleCameras = (ids: number[], on: boolean) =>
    update((t) => ({
      ...t,
      windows: t.windows.map((w, i) => {
        if (i !== win) return w;
        if (!on) return { entries: w.entries.filter((e) => !ids.includes(e.channel)) };
        const have = new Set(w.entries.map((e) => e.channel));
        const stay = w.entries.at(-1)?.stay ?? DEFAULT_STAY;
        return { entries: [...w.entries, ...ids.filter((id) => !have.has(id)).map((channel) => ({ channel, stay }))] };
      }),
    }));
  const setEntries = (fn: (entries: Tour["windows"][number]["entries"]) => Tour["windows"][number]["entries"]) =>
    update((t) => ({ ...t, windows: t.windows.map((w, i) => (i === win ? { entries: fn(w.entries) } : w)) }));

  if (error) return <Notice tone="crit">Tours could not be loaded: {error}</Notice>;
  if (!tours) return null;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <PageHeader
        title="Tour & Task"
        actions={
          <>
            <Button icon={<Plus size={14} />} onClick={add} disabled={tours.length >= MAX_TOURS}>
              New tour
            </Button>
            <Button variant="filled" busy={saving} disabled={!dirty} onClick={() => void save()}>
              Save
            </Button>
          </>
        }
      />
      {tours.length === 0 ? (
        <EmptyState icon={<Route size={28} />} title="No tours yet" action={<Button variant="filled" icon={<Plus size={14} />} onClick={add}>New tour</Button>}>
          A tour shows cameras in turn, like SmartPSS's Tour & Task.
        </EmptyState>
      ) : (
        <div className="grid min-h-0 flex-1 grid-cols-[160px_minmax(0,1fr)_240px] gap-3 px-5 pb-5 min-[1200px]:grid-cols-[220px_minmax(0,1fr)_300px]">
          {/* Narrower side columns on small windows leave the editor room (D-20). */}
          {/* Tours */}
          <nav aria-label="Tours" className="min-h-0 overflow-auto rounded-[12px] border border-line p-1.5">
            {tours.map((t) => (
              <button
                key={t.id}
                type="button"
                aria-current={t.id === selectedId ? "true" : undefined}
                onClick={() => {
                  setSelectedId(t.id);
                  setWin(0);
                }}
                className={cx("flex h-9 w-full items-center gap-2 rounded-lg px-2.5 text-left text-[13px]", t.id === selectedId ? "bg-pc text-on-pc" : "text-muted hover:bg-c hover:text-fg")}
              >
                <Route size={14} aria-hidden />
                <span className="min-w-0 flex-1 truncate">{t.name}</span>
                {t.schedule.enabled && <CalendarClock size={13} aria-label="Scheduled" />}
              </button>
            ))}
          </nav>

          {/* Editor */}
          {tour && (
            <div className="grid min-h-0 content-start gap-3 overflow-auto">
              <div className="grid grid-cols-[1fr_140px_auto] items-end gap-2.5">
                <Field label="Tour name" required>
                  <Input value={tour.name} maxLength={64} onChange={(e) => update((t) => ({ ...t, name: e.target.value }))} />
                </Field>
                <Field label="Windows">
                  <Select
                    value={tour.size}
                    onChange={(e) => {
                      update((t) => resizeTour(t, Number(e.target.value)));
                      setWin(0);
                    }}
                  >
                    {SIZES.map((n) => (
                      <option key={n} value={n}>
                        {n * n} ({n}×{n})
                      </option>
                    ))}
                  </Select>
                </Field>
                <IconButton label={`Delete ${tour.name}`} size="md" onClick={() => setConfirmDelete(true)}>
                  <Trash2 size={16} />
                </IconButton>
              </div>

              <div>
                <h3 className="mb-1.5 text-xs font-medium text-muted">Choose a window, then tick cameras on the right</h3>
                <div className="grid aspect-video gap-1 rounded-[12px] border border-line bg-c-lowest p-1" style={{ gridTemplateColumns: `repeat(${tour.size}, minmax(0, 1fr))` }}>
                  {tour.windows.map((w, i) => (
                    <button
                      key={i}
                      type="button"
                      aria-pressed={i === win}
                      aria-label={`Window ${i + 1}: ${w.entries.length} camera(s)`}
                      onClick={() => setWin(i)}
                      className={cx("flex flex-col items-center justify-center rounded-lg border text-[13px]", i === win ? "border-accent bg-pc text-on-pc" : "border-line text-muted hover:border-line-strong")}
                    >
                      <span className="font-medium">Window {i + 1}</span>
                      <span className="text-[11px]">{w.entries.length === 0 ? "No cameras" : `${w.entries.length} camera(s)`}</span>
                    </button>
                  ))}
                </div>
              </div>

              {window && (
                <div>
                  <div className="mb-1.5 flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
                    <h3 className="text-xs font-medium text-muted">Window {win + 1}: cameras in order</h3>
                    {window.entries.length > 1 && (
                      <label className="flex items-center gap-1.5 text-xs text-muted">
                        Stay time for all
                        <Input
                          // A new window or tour starts with its own value.
                          key={`${tour.id}-${win}`}
                          aria-label="Stay time for all cameras in this window"
                          type="number"
                          className="!h-7 !w-20 shrink-0"
                          min={MIN_STAY}
                          max={MAX_STAY}
                          defaultValue={window.entries[0].stay}
                          onBlur={(e) => setEntries((es) => es.map((x) => ({ ...x, stay: clampStay(Number(e.target.value)) })))}
                        />
                        s
                      </label>
                    )}
                  </div>
                  {window.entries.length === 0 ? (
                    <p className="rounded-[10px] border border-dashed border-line px-3 py-4 text-center text-[13px] text-faint">Tick cameras in the list on the right to add them to this window.</p>
                  ) : (
                    <ol aria-label={`Cameras in window ${win + 1}`} className="rounded-[10px] border border-line text-[13px]">
                      {window.entries.map((e, i) => (
                        <li key={e.channel} className="flex items-center gap-2 border-b border-line px-3 py-1.5 last:border-0">
                          <span className="tabular w-5 text-faint">{i + 1}</span>
                          <span className="min-w-0 flex-1 truncate">{names.get(e.channel) ?? `Camera ${e.channel}`}</span>
                          <Input
                            aria-label={`Stay time of ${names.get(e.channel) ?? e.channel}`}
                            type="number"
                            className="!h-7 !w-20 shrink-0"
                            min={MIN_STAY}
                            max={MAX_STAY}
                            value={e.stay}
                            onChange={(ev) => setEntries((es) => es.map((x) => (x.channel === e.channel ? { ...x, stay: Number(ev.target.value) } : x)))}
                            onBlur={() => setEntries((es) => es.map((x) => (x.channel === e.channel ? { ...x, stay: clampStay(x.stay) } : x)))}
                          />
                          <span className="text-faint">s</span>
                          <IconButton label="Move up" disabled={i === 0} onClick={() => setEntries((es) => { const c = es.slice(); [c[i - 1], c[i]] = [c[i], c[i - 1]]; return c; })}>
                            <ArrowUp size={14} />
                          </IconButton>
                          <IconButton label="Move down" disabled={i === window.entries.length - 1} onClick={() => setEntries((es) => { const c = es.slice(); [c[i + 1], c[i]] = [c[i], c[i + 1]]; return c; })}>
                            <ArrowDown size={14} />
                          </IconButton>
                          <IconButton label={`Remove ${names.get(e.channel) ?? e.channel}`} onClick={() => setEntries((es) => es.filter((x) => x.channel !== e.channel))}>
                            <Trash2 size={14} />
                          </IconButton>
                        </li>
                      ))}
                    </ol>
                  )}
                  <p className="mt-1 text-[11px] text-faint">{MIN_STAY} s to 12 h</p>
                </div>
              )}

              <fieldset className="grid gap-2 rounded-[12px] border border-line p-3">
                <legend className="px-1 text-xs font-medium text-muted">Schedule</legend>
                <Checkbox
                  label="Run this tour by itself at set times"
                  checked={tour.schedule.enabled}
                  onChange={(e) => update((t) => ({ ...t, schedule: { ...t.schedule, enabled: e.target.checked } }))}
                />
                {tour.schedule.enabled && (
                  <>
                    <div className="grid grid-cols-2 gap-2.5">
                      <Field label="From">
                        <Input type="time" value={tour.schedule.start} onChange={(e) => update((t) => ({ ...t, schedule: { ...t.schedule, start: e.target.value } }))} />
                      </Field>
                      <Field label="To" hint="Earlier than From: runs overnight.">
                        <Input type="time" value={tour.schedule.end} onChange={(e) => update((t) => ({ ...t, schedule: { ...t.schedule, end: e.target.value } }))} />
                      </Field>
                    </div>
                    <div role="group" aria-label="Days" className="flex flex-wrap gap-1">
                      {DAYS.map((d, i) => {
                        const on = tour.schedule.days.includes(i);
                        return (
                          <button
                            key={d}
                            type="button"
                            aria-pressed={on}
                            onClick={() =>
                              update((t) => ({ ...t, schedule: { ...t.schedule, days: on ? t.schedule.days.filter((x) => x !== i) : [...t.schedule.days, i].sort() } }))
                            }
                            className={cx("h-7 rounded-[7px] px-2 text-xs font-medium", on ? "bg-accent-strong text-accent-fg" : "border border-line text-muted hover:text-fg")}
                          >
                            {d}
                          </button>
                        );
                      })}
                      <span className="self-center pl-1 text-[11px] text-faint">{tour.schedule.days.length === 0 ? "No day chosen: every day" : ""}</span>
                    </div>
                    <p className="text-[11px] text-faint">Runs while Live View is open.</p>
                  </>
                )}
              </fieldset>
              {!tourHasCameras(tour) && <Notice tone="info">Add cameras to at least one window to run this tour.</Notice>}
            </div>
          )}

          {/* Cameras */}
          <div className="flex min-h-0 flex-col overflow-hidden rounded-[12px] border border-line">
            {tree.data ? (
              <CameraList
                tree={tree.data}
                hosts={hosts}
                variant="check"
                startCollapsed
                checked={inWindow}
                onToggle={toggleCameras}
                dense
                emptyText="No cameras are available to you."
              />
            ) : (
              <p className="p-3 text-[13px] text-faint">Loading cameras…</p>
            )}
          </div>
        </div>
      )}
      {confirmDelete && tour && (
        <Confirm
          title="Delete tour"
          message={`Delete the tour "${tour.name}"? Press Save afterwards to keep the change.`}
          confirmLabel="Delete tour"
          danger
          onCancel={() => setConfirmDelete(false)}
          onConfirm={remove}
        />
      )}
    </div>
  );
}
