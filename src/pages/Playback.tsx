// Playback of local recordings, laid out like SmartPSS: search panel on the
// left (start and end date and time, cameras, record type, source), the
// player, and a timeline of the searched period. The player module
// (modules/playback) is unchanged; one camera plays at a time.

import { Camera, ChevronLeft, ChevronRight, Download, Expand, FastForward, Minimize2, Pause, Play, PlaySquare, RefreshCw, Rewind, Search as SearchIcon, Scissors, X } from "lucide-react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, errorMessage, type DeviceRecordings, type Recording } from "../services/api";
import { formatDateTime, formatDuration } from "../services/format";
import { saveSnapshot, snapshotName } from "../services/snapshot";
import { attempt, useApp } from "../services/store";
import { useHotkeys, usePolling } from "../hooks";
import { locate, type Span } from "../modules/playback/plan";
import { PlaybackError, RecordingPlayer } from "../modules/playback/player";
import { CameraList } from "../components/CameraList";
import { Badge, Button, ContextMenu, cx, EmptyState, Field, IconButton, Notice, SearchField, Select, Spinner, Status, type MenuItem } from "../components/ui";
import { ASPECT_LABELS, type AspectMode } from "../modules/video/aspect";
import { usePictureShapes } from "../modules/video/pictureShapes";
import {
  fromLocalInput,
  groupByCamera,
  isSingleDay,
  periodLabel,
  presetRange,
  rangeFromText,
  recorderKindType,
  recorderKindWanted,
  recordTypeLabel,
  recordTypesFor,
  ticks,
  tickTarget,
  timeOnDay,
  toLocalInput,
  validRange,
  type Preset,
  type Range,
} from "./playback/search";
import { RecorderPlayer, type RecorderPlayerHandle, type RecorderState } from "./playback/RecorderPlayer";
import { announceQueued, ExportClipDialog, ExportsPanel } from "./playback/Exports";
import { DateTimePicker } from "./playback/DateTimePicker";
import { follow, panBy, windowAt, ZOOM_LEVELS, zoomAt } from "./playback/zoom";
import { addMonths, chunks, daysWith, isPastChunk, monthStart, pastDayMarks } from "./playback/calendar";

const SPEEDS = [0.25, 0.5, 1, 2, 4, 8, 16];
/** Speeds a recorder can be asked for (RTSP Scale). */
const RECORDER_SPEEDS = [0.25, 0.5, 1, 2, 4, 8];
const CLOCK = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
// 24-hour labels (as SmartPSS): short enough not to collide.
const TICK = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const TICK_DAY = new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "short" });

export interface Bar {
  key: string;
  start: number;
  end: number;
  tone: "ok" | "accent" | "warn" | "crit";
  title: string;
}

const BAR_TONE: Record<Bar["tone"], string> = { ok: "bg-ok/70", accent: "bg-accent/75", warn: "bg-warn/75", crit: "bg-crit/75" };
/** Event bars are striped as well as orange, so colour is not the only sign. */
const STRIPES = { backgroundImage: "repeating-linear-gradient(135deg, rgba(0,0,0,0.38) 0 3px, transparent 3px 7px)" };
const striped = (tone: Bar["tone"]) => (tone === "warn" || tone === "crit" ? STRIPES : undefined);

function localBars(list: Span[]): Bar[] {
  return list.map((s) => ({
    key: `r${s.rec.id}`,
    start: s.start,
    end: s.end,
    tone: s.rec.status === "complete" || s.rec.status === "recording" ? "accent" : s.rec.status === "interrupted" ? "warn" : "crit",
    title: `${formatDateTime(s.rec.started_at)} · ${s.rec.trigger} · ${s.rec.status}`,
  }));
}

/** A clip being marked on the timeline (Split). `to` is null after the first click. */
export interface SplitMarks {
  from: number | null;
  to: number | null;
}

/** Puts the application window in or out of full screen; nothing outside the desktop shell. */
async function windowFullscreen(on: boolean) {
  try {
    await getCurrentWindow().setFullscreen(on);
  } catch {
    // Browser preview or tests: only the in-page full-size view applies.
  }
}

/** Windows further apart than this from the selected one are re-aligned. */
const SYNC_TOLERANCE_MS = 2500;
const SYNC_CHECK_MS = 4000;
/** About how long a recorder takes to open a playback (wall time). */
const SYNC_OPEN_LEAD_MS = 2000;
/** One window is put back at most this often. */
const SYNC_MIN_GAP_MS = 30_000;

/** Next marks after a click at `t` in Mark clip mode: first click sets the start, the second the end (in either order), a third starts again. Exported for tests. */
export function splitClick(m: SplitMarks, t: number): SplitMarks {
  if (m.from === null || m.to !== null) return { from: t, to: null };
  return t >= m.from ? { from: m.from, to: t } : { from: t, to: m.from };
}

function Timeline({
  range,
  bars,
  playhead,
  current,
  onPick,
  legend,
  split,
  onSplit,
  caption,
  onToggle,
  onJump,
}: {
  range: Range;
  bars: Bar[];
  playhead: number | null;
  current: string | null;
  onPick: (t: number) => void;
  legend: Array<[Bar["tone"], string]>;
  /** Mark clip mode: clicks and drags mark a clip instead of playing. */
  split?: SplitMarks | null;
  onSplit?: (m: SplitMarks) => void;
  /** Shown above the bar: the searched period, and whose bars these are. */
  caption?: string;
  /** Space on the focused timeline. */
  onToggle?: () => void;
  /** Shift + ← / → on the focused timeline (seconds). */
  onJump?: (seconds: number) => void;
}) {
  const [goTo, setGoTo] = useState("");
  const bar = useRef<HTMLDivElement>(null);
  // Width of the bar, so the time labels below it never run into each other
  // (9 fixed labels overlapped on 1366 px screens).
  const [barWidth, setBarWidth] = useState(0);
  useEffect(() => {
    const el = bar.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setBarWidth(el.clientWidth));
    ro.observe(el);
    setBarWidth(el.clientWidth);
    return () => ro.disconnect();
  }, []);
  const [hover, setHover] = useState<number | null>(null);
  const drag = useRef<{ x: number; t: number; moved: boolean } | null>(null);
  /** Right-button drag pans the zoomed timeline. */
  const pan = useRef<{ x: number; view: Range } | null>(null);
  const splitting = !!split && !!onSplit;
  // Zoom (as in SmartPSS): `view` is the visible part of the searched range.
  const [view, setView] = useState<Range>(range);
  useEffect(() => setView(range), [range.from, range.to]); // eslint-disable-line react-hooks/exhaustive-deps
  const zoomed = view.to - view.from < range.to - range.from;
  useEffect(() => {
    if (playhead !== null && zoomed) setView((v) => follow(range, v, playhead));
  }, [playhead]); // eslint-disable-line react-hooks/exhaustive-deps
  const viewRef = useRef(view);
  viewRef.current = view;
  // Mouse wheel zooms around the pointer; Shift + wheel pans. A native
  // listener, so the page does not scroll at the same time.
  useEffect(() => {
    const el = bar.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const v = viewRef.current;
      const r = el.getBoundingClientRect();
      if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
        const d = e.shiftKey ? e.deltaY : e.deltaX;
        setView(panBy(range, v, (d / r.width) * (v.to - v.from)));
        return;
      }
      const anchor = v.from + Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)) * (v.to - v.from);
      setView(zoomAt(range, v, e.deltaY > 0 ? 1.4 : 1 / 1.4, anchor));
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [range.from, range.to]); // eslint-disable-line react-hooks/exhaustive-deps
  const len = view.to - view.from;
  const toTime = (clientX: number) => {
    const r = bar.current!.getBoundingClientRect();
    return view.from + Math.min(1, Math.max(0, (clientX - r.left) / r.width)) * len;
  };
  const pct = (t: number) => `${((t - view.from) / len) * 100}%`;
  const marks = ticks(view, tickTarget(barWidth));
  const multiDay = range.to - range.from > 86_400_000;
  const zoomTo = (span: number | null) => {
    const center = playhead !== null && playhead >= range.from && playhead < range.to ? playhead : (view.from + view.to) / 2;
    setView(windowAt(range, span, center));
  };
  const currentLevel = ZOOM_LEVELS.find((z) => (z.span === null ? !zoomed : Math.abs(z.span - len) < 1000))?.label;
  /** Go to time: HH:MM[:SS] on the day shown (the playhead's, else the period's first day). */
  const goToTime = () => {
    const day = playhead !== null && playhead >= range.from && playhead < range.to ? playhead : range.from;
    let t = timeOnDay(day, goTo);
    // A period that crosses midnight: try the next day too.
    if (Number.isFinite(t) && t < range.from) t = timeOnDay(day + 86_400_000, goTo);
    if (!Number.isFinite(t)) return useApp.getState().toast("warning", "Type a time as HH:MM or HH:MM:SS.");
    if (t < range.from || t >= range.to) return useApp.getState().toast("info", "That time is outside the searched period.");
    onPick(t);
  };
  const lastBar = bars.reduce<Bar | null>((a, b) => (!a || b.end > a.end ? b : a), null);
  const clipText = split?.from != null ? (split.to !== null ? `. Marked clip ${CLOCK.format(new Date(split.from))} to ${CLOCK.format(new Date(split.to))}` : `. Clip start marked at ${CLOCK.format(new Date(split.from))}`) : "";
  return (
    <div className="select-none px-4 pb-3 pt-1">
      {caption && (
        <div className="mb-1 flex items-center gap-2 text-[12px]">
          <span className="tabular min-w-0 flex-1 truncate font-medium text-fg">{caption}</span>
          <form
            className="flex items-center gap-1"
            onSubmit={(e) => {
              e.preventDefault();
              goToTime();
            }}
          >
            <input
              aria-label="Go to time"
              placeholder="HH:MM:SS"
              value={goTo}
              onChange={(e) => setGoTo(e.target.value)}
              className="tabular h-7 w-[92px] rounded-[8px] border border-line bg-c-lowest px-2 text-[12px] text-fg"
            />
            <Button size="sm" variant="tonal" type="submit" disabled={!goTo.trim()}>
              Go
            </Button>
          </form>
        </div>
      )}
      {/* Wraps on narrow windows so the zoom buttons stay on screen. */}
      <div className="mb-1.5 flex flex-wrap items-center gap-x-4 gap-y-1 text-[11px] text-muted">
        {legend.map(([tone, label]) => (
          <span key={label} className="flex items-center gap-1.5">
            <i className={cx("inline-block h-2 w-3 rounded-sm", BAR_TONE[tone])} style={striped(tone)} aria-hidden />
            {label}
          </span>
        ))}
        <span className="flex items-center gap-1.5">
          <i className="inline-block h-3 w-0.5 bg-fg" aria-hidden />
          Playing now
        </span>
        <span className={cx("ml-auto truncate", splitting ? "font-medium text-accent" : "text-faint")}>
          {splitting ? "Mark clip: click the start and the end, or drag across the bar" : "Click to play · wheel to zoom · Shift + wheel or right-drag to move"}
        </span>
        <div role="group" aria-label="Timeline zoom" className="flex shrink-0 items-center rounded-[8px] border border-line bg-c-lowest p-[2px]">
          <button type="button" aria-label="Zoom out" title="Zoom out" className="h-6 w-6 rounded-[6px] text-[13px] text-muted hover:bg-c hover:text-fg" onClick={() => setView((v) => zoomAt(range, v, 2, (v.from + v.to) / 2))}>
            −
          </button>
          {ZOOM_LEVELS.map((z) => (
            <button
              key={z.label}
              type="button"
              aria-pressed={currentLevel === z.label}
              onClick={() => zoomTo(z.span)}
              className={cx("h-6 rounded-[6px] px-2 text-[11px]", currentLevel === z.label ? "bg-pc font-medium text-on-pc" : "text-muted hover:bg-c hover:text-fg")}
            >
              {z.label}
            </button>
          ))}
          <button type="button" aria-label="Zoom in" title="Zoom in" className="h-6 w-6 rounded-[6px] text-[13px] text-muted hover:bg-c hover:text-fg" onClick={() => setView((v) => zoomAt(range, v, 0.5, playhead !== null && playhead >= v.from && playhead < v.to ? playhead : (v.from + v.to) / 2))}>
            +
          </button>
        </div>
      </div>
      <div
        ref={bar}
        role="slider"
        tabIndex={0}
        aria-label="Time of day"
        aria-valuemin={0}
        aria-valuemax={Math.round(len / 60000)}
        aria-valuenow={playhead !== null ? Math.min(Math.round(len / 60000), Math.max(0, Math.round((playhead - view.from) / 60000))) : 0}
        aria-valuetext={`${playhead !== null ? `${new Date(playhead).toLocaleDateString()} ${CLOCK.format(new Date(playhead))}` : "No position"}${clipText}`}
        className={cx("relative h-9 rounded-lg border bg-c-lowest", splitting ? "cursor-crosshair border-accent" : "cursor-pointer border-line")}
        onMouseDown={(e) => {
          if (e.button === 2) {
            pan.current = { x: e.clientX, view };
            return;
          }
          if (splitting) drag.current = { x: e.clientX, t: toTime(e.clientX), moved: false };
        }}
        onContextMenu={(e) => e.preventDefault()}
        onMouseUp={(e) => {
          if (pan.current) {
            pan.current = null;
            return;
          }
          const d = drag.current;
          drag.current = null;
          if (!d || !splitting) return;
          if (d.moved) {
            const t = toTime(e.clientX);
            onSplit!({ from: Math.min(d.t, t), to: Math.max(d.t, t) });
          } else {
            onSplit!(splitClick(split!, d.t));
          }
        }}
        onClick={(e) => {
          if (!splitting) onPick(toTime(e.clientX));
        }}
        onMouseMove={(e) => {
          const pn = pan.current;
          if (pn) {
            const r = bar.current!.getBoundingClientRect();
            setView(panBy(range, pn.view, ((pn.x - e.clientX) / r.width) * (pn.view.to - pn.view.from)));
            return;
          }
          const t = toTime(e.clientX);
          setHover(t);
          const d = drag.current;
          if (d && splitting && Math.abs(e.clientX - d.x) > 4) {
            d.moved = true;
            onSplit!({ from: Math.min(d.t, t), to: Math.max(d.t, t) });
          }
        }}
        onMouseLeave={() => {
          setHover(null);
          drag.current = null;
          pan.current = null;
        }}
        onKeyDown={(e) => {
          // The page shortcuts skip a focused slider, so the timeline handles its own keys.
          let done = true;
          if (e.key === " ") onToggle?.();
          else if (e.shiftKey && (e.key === "ArrowRight" || e.key === "ArrowLeft")) onJump?.(e.key === "ArrowRight" ? 10 : -10);
          else if (e.key === "Home") onPick(range.from);
          else if (e.key === "End") {
            if (lastBar) onPick(Math.max(lastBar.start, lastBar.end - 60_000));
          } else if (playhead !== null && (e.key === "ArrowRight" || e.key === "ArrowLeft")) onPick(playhead + (e.key === "ArrowRight" ? 60_000 : -60_000));
          else if (playhead !== null && (e.key === "PageUp" || e.key === "PageDown")) onPick(playhead + (e.key === "PageUp" ? 600_000 : -600_000));
          else done = false;
          if (done) {
            e.preventDefault();
            e.stopPropagation();
          }
        }}
      >
        {bars.map((b) => {
          const start = Math.max(b.start, view.from);
          const end = Math.min(b.end, view.to);
          if (end <= start) return null;
          return (
            <div
              key={b.key}
              className={cx("absolute inset-y-1.5 min-w-[3px] rounded", BAR_TONE[b.tone], b.key === current && "ring-1 ring-fg")}
              style={{ left: pct(start), width: `calc(${pct(end)} - ${pct(start)})`, ...striped(b.tone) }}
              title={b.title}
            />
          );
        })}
        {split?.from != null && (
          <div
            aria-label="Marked clip"
            className="pointer-events-none absolute -inset-y-0.5 rounded border-x-2 border-accent bg-accent/25"
            style={{
              left: pct(Math.min(view.to, Math.max(view.from, split.from))),
              width: split.to !== null ? `calc(${pct(Math.max(view.from, Math.min(view.to, split.to)))} - ${pct(Math.min(view.to, Math.max(view.from, split.from)))})` : "2px",
            }}
          />
        )}
        {playhead !== null && playhead >= view.from && playhead < view.to && (
          // The playhead has its own colour (the text colour), apart from the orange event bars.
          <div className="pointer-events-none absolute -inset-y-1 w-0.5 bg-fg" style={{ left: pct(playhead) }}>
            <span className="absolute -top-1 left-1/2 -translate-x-1/2 border-x-[5px] border-t-[6px] border-x-transparent border-t-[var(--text)]" />
          </div>
        )}
        {hover !== null && (
          <div className="tabular pointer-events-none absolute -top-7 -translate-x-1/2 rounded-md border border-line-strong bg-c-highest px-1.5 py-0.5 text-[11px] whitespace-nowrap text-fg" style={{ left: pct(hover) }}>
            {multiDay ? `${TICK_DAY.format(new Date(hover))} ` : ""}
            {CLOCK.format(new Date(hover))}
          </div>
        )}
      </div>
      <div className="tabular relative mt-1 h-4 font-mono text-[10.5px] text-faint">
        {marks.map((t) => (
          <span
            key={t}
            className={cx("absolute whitespace-nowrap", (t - view.from) / len < 0.03 ? "" : (t - view.from) / len > 0.97 ? "-translate-x-full" : "-translate-x-1/2")}
            style={{ left: pct(t) }}
          >
            {multiDay && new Date(t).getHours() === 0 ? TICK_DAY.format(new Date(t)) : TICK.format(new Date(t))}
          </span>
        ))}
      </div>
    </div>
  );
}

/** How long a recorder's answer for a camera is reused when it is ticked again (see recSearches). */
const REUSE_ANSWER_MS = 60_000;

export function PlaybackPage() {
  const can = useApp((s) => s.can);
  const toast = useApp((s) => s.toast);
  const focusChannel = useApp((s) => s.focusChannel);
  const channels = usePolling(() => api.recordingChannels(), 60_000);
  const tree = usePolling(() => (can("live.view") ? api.cameraTree() : Promise.resolve(null)), 60_000);
  const devices = usePolling(() => (can("devices.view") ? api.listDevices() : Promise.resolve([])), 60_000);

  // Form (what the operator is editing) and query (what was last searched).
  const today = presetRange("today");
  const [fromText, setFromText] = useState(toLocalInput(today.from));
  const [toText, setToText] = useState(toLocalInput(today.to));
  const [picked, setPicked] = useState<Set<number>>(new Set());
  const [type, setType] = useState("");
  // Recorders first, as in SmartPSS; "This computer" plays Sentravue's own recordings.
  const [source, setSource] = useState<"nvr" | "local">("nvr");
  const [query, setQuery] = useState<{ range: Range; ids: number[]; type: string; source: "nvr" | "local"; fresh?: boolean } | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [fallbackFilter, setFallbackFilter] = useState("");

  const recordable = useMemo(() => new Set((channels.data ?? []).map((c) => c.id)), [channels.data]);
  const names = useMemo(() => new Map((channels.data ?? []).map((c) => [c.id, c.name])), [channels.data]);
  /** Recorder of each camera: names repeat across recorders ("Camera 01"), so labels say "Camera · Recorder". */
  const recorders = useMemo(() => new Map((channels.data ?? []).map((c) => [c.id, c.device_name])), [channels.data]);
  const labelOf = (id: number, name: string) => (recorders.get(id) ? `${name} · ${recorders.get(id)}` : name);
  const hosts = useMemo(() => new Map((devices.data ?? []).map((d) => [d.id, d.host])), [devices.data]);

  const recordings = usePolling(
    () => (query && query.source === "local" && query.ids.length > 0 ? api.searchRecordings({ channel_ids: query.ids, from: new Date(query.range.from).toISOString(), to: new Date(query.range.to).toISOString(), limit: 5000 }) : Promise.resolve([] as Recording[])),
    30_000,
    [query],
  );
  const groups = useMemo(() => groupByCamera(recordings.data ?? [], query?.type ?? "", names), [recordings.data, query, names]);

  // Recorder (NVR / DVR) search: one request per chosen camera. The camera
  // on screen is asked first, and each camera's timeline shows as soon as
  // its own answer arrives (cameras of one recorder are searched in turn).
  const [device, setDevice] = useState<{ loading: boolean; results: Map<number, DeviceRecordings | { error: string }> }>({ loading: false, results: new Map() });
  const activeRef = useRef<number | null>(null);
  /**
   * Recorder searches by camera and range, running or answered. Ticking one
   * more camera into a grid searches that camera only, and a search still
   * running is waited for, not sent again: each tick used to re-search every
   * chosen camera, one after another on the recorder (12 cameras: 78
   * searches; playback on .52 and .43 waited 5-58 s). An answer is reused
   * for REUSE_ANSWER_MS (newer recordings appear after that); Search refreshes.
   */
  const recSearches = useRef(new Map<string, { done: boolean; failed: boolean; at: number; answer: Promise<DeviceRecordings | { error: string }> }>());
  useEffect(() => {
    if (!query || query.source !== "nvr") {
      // An unfinished recorder search no longer counts (the calendar waits for it).
      setDevice((d) => (d.loading ? { ...d, loading: false } : d));
      return;
    }
    let alive = true;
    setDevice({ loading: true, results: new Map() });
    const from = toLocalInput(query.range.from);
    const to = toLocalInput(query.range.to);
    const first = activeRef.current;
    const ids = first !== null && query.ids.includes(first) ? [first, ...query.ids.filter((id) => id !== first)] : query.ids;
    let left = ids.length;
    const range = `|${from}|${to}`;
    // Only this range is kept.
    for (const k of [...recSearches.current.keys()]) if (!k.endsWith(range)) recSearches.current.delete(k);
    const answerFor = (id: number) => {
      const key = `${id}${range}`;
      const known = recSearches.current.get(key);
      if (known && (!known.done || (!query.fresh && !known.failed && Date.now() - known.at < REUSE_ANSWER_MS))) return known.answer;
      const entry = { done: false, failed: false, at: 0, answer: null as unknown as Promise<DeviceRecordings | { error: string }> };
      entry.answer = api
        .searchDeviceRecordings(id, from, to)
        .then((r): DeviceRecordings | { error: string } => r)
        .catch((e: unknown) => ({ error: errorMessage(e) }))
        .then((r) => {
          entry.done = true;
          entry.at = Date.now();
          entry.failed = "error" in r;
          return r;
        });
      recSearches.current.set(key, entry);
      return entry.answer;
    };
    const ask = (id: number) =>
      answerFor(id)
        .then((r) => {
          if (!alive) return;
          left -= 1;
          setDevice((d) => ({ loading: left > 0, results: new Map(d.results).set(id, r) }));
        });
    // The camera on screen is asked first; the others a moment later, so
    // its request is surely first in its recorder's queue.
    const [head, ...rest] = ids;
    if (head !== undefined) void ask(head);
    const later = window.setTimeout(() => rest.forEach((id) => void ask(id)), rest.length > 0 ? 150 : 0);
    return () => {
      alive = false;
      window.clearTimeout(later);
    };
  }, [query]);
  const deviceGroups = useMemo(
    () =>
      (query?.source === "nvr" ? query.ids : []).map((id) => {
        const r = device.results.get(id);
        const ok = r && !("error" in r) ? r : null;
        const spans = (ok?.spans ?? [])
          .filter((sp) => recorderKindWanted(sp.kind, query?.type ?? ""))
          .map((sp) => ({ start: fromLocalInput(sp.start), end: fromLocalInput(sp.end), kind: sp.kind }))
          .filter((sp) => Number.isFinite(sp.start) && Number.isFinite(sp.end))
          .sort((a, b) => a.start - b.start);
        const name = names.get(id) ?? `Camera ${id}`;
        return {
          channelId: id,
          name,
          recorder: recorders.get(id) ?? "",
          label: recorders.get(id) ? `${name} · ${recorders.get(id)}` : name,
          spans,
          error: r && "error" in r ? r.error : null,
          skewKnown: ok?.skew_known ?? true,
          truncated: ok?.truncated ?? false,
          skew: ok?.clock_skew_secs ?? 0,
        };
      }),
    [query, device.results, names, recorders],
  );
  const [active, setActive] = useState<number | null>(null);
  activeRef.current = active;
  const nvr = query?.source === "nvr";
  const activeGroup = groups.find((g) => g.channelId === active) ?? groups[0] ?? null;
  const activeDevice = deviceGroups.find((g) => g.channelId === active) ?? deviceGroups[0] ?? null;
  const list = nvr ? [] : (activeGroup?.spans ?? []);
  const total = nvr ? deviceGroups.reduce((n, g) => n + g.spans.length, 0) : groups.reduce((n, g) => n + g.spans.length, 0);
  const tabs = (nvr ? deviceGroups : groups).map((g) => ({ channelId: g.channelId, name: labelOf(g.channelId, g.name), count: g.spans.length }));
  const activeId = nvr ? (activeDevice?.channelId ?? null) : (activeGroup?.channelId ?? null);

  const runSearch = useCallback(
    (ids: number[], range: Range, t: string, src: "nvr" | "local", fresh = false) => {
      const err = validRange(range) ?? (src === "nvr" && range.to - range.from > 7 * 86_400_000 ? "Recorders can be searched at most 7 days at a time." : null);
      if (err) return setFormError(err);
      if (ids.length === 0) return setFormError("Choose at least one camera.");
      setFormError(null);
      setActive(ids[0]);
      setQuery({ range, ids, type: t, source: src, fresh });
    },
    [],
  );

  /** Time to start playing once the search for an Instant playback returns. */
  const pendingPlay = useRef<number | null>(null);
  // From Live View: that camera, today. Otherwise nothing is chosen for the
  // operator (as in SmartPSS): pick a camera and it is searched.
  useEffect(() => {
    if (!channels.data || channels.data.length === 0) return;
    if (focusChannel !== null && recordable.has(focusChannel)) {
      // Instant playback from Live View also says when to start.
      pendingPlay.current = useApp.getState().focusTime;
      useApp.setState({ focusChannel: null, focusTime: null });
      setPicked(new Set([focusChannel]));
      runSearch([focusChannel], presetRange("today"), "", source);
    }
  }, [channels.data, focusChannel, recordable, runSearch, source]);

  /** Removes one camera from the results (its tab's close button). */
  const closeCamera = (id: number) => {
    setPicked((prev) => {
      const next = new Set(prev);
      next.delete(id);
      return next;
    });
    if (!query) return;
    const ids = query.ids.filter((x) => x !== id);
    if (ids.length === 0) {
      setQuery(null);
      setActive(null);
    } else {
      setQuery({ ...query, ids });
      if (active === id) setActive(ids[0]);
    }
  };

  // Search and ticking a camera both use the Start and End fields as they are now.
  // The Search button asks the recorder again (new recordings since).
  const search = () => runSearch([...picked].filter((id) => recordable.has(id)), rangeFromText(fromText, toText), type, source, true);
  const typeOptions = recordTypesFor(source);
  const changeSource = (s: "nvr" | "local") => {
    setSource(s);
    // Keep the type only if this source can tell it apart.
    if (!recordTypesFor(s).some((t) => t.id === type)) setType("");
  };
  const applyPreset = (p: Preset) => {
    const r = presetRange(p);
    setFromText(toLocalInput(r.from));
    setToText(toLocalInput(r.to));
  };

  // ---- calendar: which days have recordings for the chosen cameras ----
  const [calMonth, setCalMonth] = useState(() => monthStart(Date.now()));
  const [marks, setMarks] = useState<{ loading: boolean; days: Set<string>; note?: string }>({ loading: false, days: new Set() });
  const markIds = [...picked].filter((id) => recordable.has(id)).sort((a, b) => a - b);
  const markKey = `${source}|${markIds.join(",")}|${calMonth}`;
  // The calendar asks the recorders only after the operator's own search has its answers.
  const calHold = source !== "local" && device.loading;
  useEffect(() => {
    if (query) setCalMonth(monthStart(query.range.from));
  }, [query]);
  useEffect(() => {
    if (markIds.length === 0) {
      setMarks({ loading: false, days: new Set(), note: "Choose a camera to see the days with recordings" });
      return;
    }
    if (calHold) {
      setMarks((m) => ({ ...m, loading: true }));
      return;
    }
    let alive = true;
    const from = calMonth;
    const to = addMonths(calMonth, 1);
    setMarks((m) => ({ ...m, loading: true }));
    const timer = window.setTimeout(async () => {
      try {
        if (source === "local") {
          const recs = await api.searchRecordings({ channel_ids: markIds, from: new Date(from).toISOString(), to: new Date(to).toISOString(), limit: 5000 });
          const spans = recs.map((r) => ({ start: Date.parse(r.started_at), end: r.ended_at ? Date.parse(r.ended_at) : Date.now() }));
          if (alive) setMarks({ loading: false, days: daysWith(spans, from, to) });
        } else {
          // Recorders are searched at most 7 days at a time; check up to four cameras.
          const ids = markIds.slice(0, 4);
          const pieces = chunks(from, to);
          const days = new Set<string>();
          let failed = 0;
          await Promise.all(
            ids.map(async (id) => {
              for (const c of pieces) {
                if (!alive) return;
                try {
                  // Weeks that are over do not change: asked once per session.
                  const cacheKey = `${id}|${c.from}|${c.to}`;
                  let found = pastDayMarks.get(cacheKey);
                  if (!found) {
                    const r = await api.searchDeviceRecordings(id, toLocalInput(c.from), toLocalInput(c.to), true);
                    found = [
                      ...daysWith(
                        r.spans.map((sp) => ({ start: fromLocalInput(sp.start), end: fromLocalInput(sp.end) })),
                        from,
                        to,
                      ),
                    ];
                    if (isPastChunk(c.to)) pastDayMarks.set(cacheKey, found);
                  }
                  found.forEach((d) => days.add(d));
                } catch {
                  failed++;
                }
              }
            }),
          );
          if (!alive) return;
          setMarks({
            loading: false,
            days,
            note: failed > 0 ? `The recorder did not answer for part of this month (${failed} of ${ids.length * pieces.length} checks)` : markIds.length > 4 ? "Days checked for the first 4 chosen cameras" : undefined,
          });
        }
      } catch (e) {
        if (alive) setMarks({ loading: false, days: new Set(), note: `Could not check for recordings: ${errorMessage(e)}` });
      }
    }, 300);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
    // markKey covers source, cameras and month.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [markKey, calHold]);

  // ---- player (unchanged behaviour) ----
  const video = useRef<HTMLVideoElement>(null);
  const player = useRef<RecordingPlayer | null>(null);
  const [current, setCurrent] = useState<Span | null>(null);
  const [fps, setFps] = useState(25);
  const [position, setPosition] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState(1);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const listRef = useRef(list);
  listRef.current = list;
  const recorder = useRef<RecorderPlayerHandle>(null);
  /** Export clip dialog, for the camera it was opened for. */
  const [clipDialog, setClipDialog] = useState<{ start: number; end: number; channelId: number; camera: string; recorder: string } | null>(null);
  /** Mark clip: marking a clip on the timeline, to export it without typing times. */
  const [split, setSplit] = useState<SplitMarks | null>(null);
  const [exportsOpen, setExportsOpen] = useState(false);
  const [exportsActive, setExportsActive] = useState(false);
  // Poll every 1.5 s while a job is queued or running, otherwise slowly.
  const exportJobs = usePolling(
    () => (can("export.video") ? api.listDeviceExports() : Promise.resolve([])),
    exportsActive || exportsOpen ? 1500 : 15_000,
    [exportsActive, exportsOpen],
  );
  const activeExports = (exportJobs.data ?? []).filter((j) => j.state === "queued" || j.state === "running").length;
  useEffect(() => setExportsActive(activeExports > 0), [activeExports]);
  const [recState, setRecState] = useState<RecorderState>("idle");
  const [recPos, setRecPos] = useState<number | null>(null);
  const [recSpeed, setRecSpeed] = useState(1);
  /** Playback grid, as in SmartPSS: 1 camera, or 4 / 9 / 16 played together on one timeline. */
  const [layout, setLayout] = useState<1 | 4 | 9 | 16>(1);
  /** Window scale per camera (right-click on the picture), as in Live View. */
  const { shapeOf, hasOwnShape, setShape } = usePictureShapes();
  const [menu, setMenu] = useState<{ x: number; y: number; items: MenuItem[] } | null>(null);
  const pictureMenu = (e: { preventDefault: () => void; clientX: number; clientY: number }, channelId: number) => {
    e.preventDefault();
    const shape = shapeOf(channelId);
    setMenu({
      x: e.clientX,
      y: e.clientY,
      items: [
        ...(Object.keys(ASPECT_LABELS) as AspectMode[]).map((m) => ({
          label: `Picture: ${ASPECT_LABELS[m]}`,
          checked: shape === m,
          onSelect: () => setShape(channelId, m),
        })),
        { label: "Picture: Use the Settings default", onSelect: () => setShape(channelId, null), disabled: !hasOwnShape(channelId), separatorBefore: true },
      ],
    });
  };
  const tileRefs = useRef(new Map<number, RecorderPlayerHandle>());
  const [tileStates, setTileStates] = useState<Record<number, RecorderState>>({});
  const gridGroups = nvr && layout > 1 ? deviceGroups.slice(0, layout) : [];
  const grid = gridGroups.length > 0;

  /** Plays every camera from `t` (each from its first recording after `t`; one with none there stops). */
  const playAt = (t: number, sp = recSpeed): boolean => {
    if (!grid) {
      const at = activeDevice?.spans.find((s) => t < s.end);
      if (!at) return false;
      recorder.current?.play(Math.max(t, at.start), sp);
      return true;
    }
    let any = false;
    for (const g of gridGroups) {
      const h = tileRefs.current.get(g.channelId);
      const at = g.spans.find((s) => t < s.end);
      if (at && h) {
        h.play(Math.max(t, at.start), sp);
        any = true;
      } else {
        h?.stop();
      }
    }
    return any;
  };
  const stopAll = () => {
    if (grid) tileRefs.current.forEach((h) => h.stop());
    else recorder.current?.stop();
  };
  /** Freezes every window on its current picture, at the same moment. */
  const pauseAll = () => {
    if (grid) tileRefs.current.forEach((h) => h.pause());
    else recorder.current?.pause();
  };
  const anyPlaying = grid ? Object.values(tileStates).some((s) => s === "playing" || s === "opening") : recState === "playing" || recState === "opening";
  const anyPaused = grid ? Object.values(tileStates).some((s) => s === "paused") : recState === "paused";

  // Multi-camera playback follows one timeline: the selected window's. A
  // window that drifts (recorders stream at slightly different rates, or one
  // reconnected) is put back to the same moment.
  const tilePos = useRef(new Map<number, number>());
  /** Selects a grid window: the controls, clock and timeline follow its camera. */
  const selectWindow = (id: number) => {
    setActive(id);
    setRecState(tileStates[id] ?? "idle");
    setRecPos(tilePos.current.get(id) ?? null);
  };
  // Marks belong to one camera and one search: a new camera or search clears them.
  useEffect(() => setSplit(null), [activeId, query]);
  // Latest values for the timer, which must not restart on every position
  // update (several a second) or it would never fire.
  const syncRef = useRef({ recPos, gridGroups, activeId, tileStates, recSpeed });
  syncRef.current = { recPos, gridGroups, activeId, tileStates, recSpeed };
  useEffect(() => {
    if (!grid) return;
    // When each window was last put back, so a recorder that is slow to
    // open is not reopened again and again (each time is a new connection).
    const lastSync = new Map<number, number>();
    const timer = window.setInterval(() => {
      const { recPos: at, gridGroups, activeId, tileStates, recSpeed } = syncRef.current;
      // Only while the selected window itself is playing.
      if (at === null || activeId === null || tileStates[activeId] !== "playing") return;
      const speed = Math.max(1, recSpeed);
      const now = Date.now();
      for (const g of gridGroups) {
        if (g.channelId === activeId || tileStates[g.channelId] !== "playing") continue;
        const pos = tilePos.current.get(g.channelId);
        // Footage moves faster at higher speeds, so allow more drift.
        if (pos === undefined || Math.abs(pos - at) < SYNC_TOLERANCE_MS * speed) continue;
        if (now - (lastSync.get(g.channelId) ?? 0) < SYNC_MIN_GAP_MS) continue;
        // Aim where the selected window will be once the recorder has opened
        // the new playback, or the window arrives late and is moved again.
        const target = at + SYNC_OPEN_LEAD_MS * recSpeed;
        if (!g.spans.some((sp) => target >= sp.start && target < sp.end)) continue;
        lastSync.set(g.channelId, now);
        tilePos.current.delete(g.channelId);
        tileRefs.current.get(g.channelId)?.play(target, recSpeed);
      }
    }, SYNC_CHECK_MS);
    return () => window.clearInterval(timer);
  }, [grid]);

  // Instant playback: play from the requested time as soon as the recordings are listed.
  useEffect(() => {
    const at = pendingPlay.current;
    if (at === null || !nvr || !activeDevice || activeDevice.spans.length === 0) return;
    pendingPlay.current = null;
    // Shortly after the latest recording starts if the last minute is not on the recorder yet.
    const last = activeDevice.spans[activeDevice.spans.length - 1];
    playAt(Math.min(at, Math.max(last.start, last.end - 60_000)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeDevice, nvr]);

  useEffect(() => {
    const v = video.current!;
    const p = new RecordingPlayer(v, (m) => setError(m));
    player.current = p;
    return () => p.destroy();
  }, []);

  // A new search or camera stops what is playing.
  useEffect(() => {
    setCurrent(null);
    setError(null);
    video.current?.pause();
  }, [query, activeId]);

  const open = useCallback(
    async (span: Span, offset: number, autoplay: boolean) => {
      const p = player.current;
      const v = video.current;
      if (!p || !v) return;
      setError(null);
      if (p.recording?.id === span.rec.id) {
        // Still loaded from before a new search: mark it selected again (FE-04).
        setCurrent(span);
        await p.seek(offset);
        if (autoplay) void v.play().catch(() => undefined);
        return;
      }
      setLoading(true);
      setCurrent(span);
      try {
        const info = await p.load(span.rec, offset);
        setFps(info.fps);
        v.playbackRate = speed;
        if (autoplay) await v.play().catch(() => undefined);
      } catch (e) {
        if (!(e instanceof PlaybackError && e.message === "superseded")) setError(e instanceof Error ? e.message : String(e));
      } finally {
        setLoading(false);
      }
    },
    [speed],
  );

  const pick = (t: number) => {
    if (nvr) {
      if (!grid && !activeDevice) return;
      if (!playAt(t)) toast("info", "The recorder has nothing after that time in this period.");
      return;
    }
    const hit = locate(list, t);
    if (!hit) {
      toast("info", "Nothing was recorded after that time in this period.");
      return;
    }
    void open(hit.span, hit.offset, true);
  };

  const onEnded = () => {
    if (!current) return;
    const next = listRef.current.find((s) => s.start >= current.start && s.rec.id !== current.rec.id && s.start >= current.end - 2000);
    if (next) void open(next, 0, true);
    else setPlaying(false);
  };

  const v = video.current;
  const playhead = nvr ? recPos : current ? current.start + position * 1000 : null;

  const togglePlay = () => {
    if (nvr) {
      if (anyPlaying) pauseAll();
      else if (anyPaused && recPos !== null) pick(recPos);
      else {
        const earliest = grid ? Math.min(...gridGroups.flatMap((g) => g.spans.map((s) => s.start))) : activeDevice?.spans[0]?.start;
        // A recorder file can begin before the searched period (one long
        // file across midnight, seen on .228): start at the period, not at
        // the file's start the day before.
        const first = earliest === undefined ? undefined : Math.max(earliest, range.from);
        if (first !== undefined && Number.isFinite(first)) pick(recPos ?? first);
      }
      return;
    }
    if (!v) return;
    if (!current) {
      if (list.length > 0) void open(list[0], 0, true);
      return;
    }
    if (v.paused) void v.play().catch(() => undefined);
    else v.pause();
  };
  const jump = (seconds: number) => {
    if (nvr) {
      if (recPos !== null) pick(recPos + seconds * 1000);
      return;
    }
    if (!v || playhead === null) return;
    const target = playhead + seconds * 1000;
    if (current && target >= current.start && target < current.end) void player.current?.seek(position + seconds);
    else pick(target);
  };
  const step = (dir: 1 | -1) => {
    if (nvr) {
      // First press pauses; then each press shows the next / previous picture.
      if (anyPlaying) pauseAll();
      else {
        const h = grid && activeId !== null ? tileRefs.current.get(activeId) : recorder.current;
        void h?.step(dir).then((ok) => {
          if (!ok) toast("info", "No more frames here – press Play");
        });
      }
      return;
    }
    if (!v || !current) return;
    v.pause();
    void player.current?.seek(Math.max(0, v.currentTime + dir / fps));
  };
  const changeSpeed = (s: number) => {
    setSpeed(s);
    if (v) v.playbackRate = s;
  };

  const snapshot = async () => {
    if (nvr) {
      const blob = await (grid && activeId !== null ? tileRefs.current.get(activeId) : recorder.current)?.snapshot();
      if (!blob || recPos === null) {
        toast("warning", "No picture is available to capture yet.");
        return;
      }
      await saveSnapshot(snapshotName(activeDevice?.name ?? "camera", recPos), blob);
      return;
    }
    if (!v || !current || v.videoWidth === 0) {
      toast("warning", "No picture is available to capture yet.");
      return;
    }
    const canvas = document.createElement("canvas");
    canvas.width = v.videoWidth;
    canvas.height = v.videoHeight;
    canvas.getContext("2d")!.drawImage(v, 0, 0);
    const blob = await new Promise<Blob | null>((r) => canvas.toBlob(r, "image/jpeg", 0.92));
    if (!blob) return;
    await saveSnapshot(snapshotName(current.rec.channel_name ?? "camera", playhead!), blob);
  };

  const openClipDialog = (start: number, end: number) => {
    if (!activeDevice) return;
    setClipDialog({ start, end, channelId: activeDevice.channelId, camera: activeDevice.name, recorder: activeDevice.recorder });
  };

  const exportCurrent = async () => {
    if (!current) return;
    const r = await attempt(() => api.exportRecording(current.rec.id));
    if (r) toast("success", `Exported to ${r.path}`);
  };

  // Full screen: the video, its controls and the timeline fill the screen.
  const [fullscreen, setFullscreen] = useState(false);
  const [exitShown, setExitShown] = useState(false);
  const exitTimer = useRef<number | undefined>(undefined);
  const setFull = useCallback(async (next: boolean) => {
    setFullscreen(next);
    await windowFullscreen(next);
  }, []);
  const showExit = useCallback(() => {
    setExitShown(true);
    window.clearTimeout(exitTimer.current);
    exitTimer.current = window.setTimeout(() => setExitShown(false), 2500);
  }, []);
  useEffect(() => {
    if (fullscreen) showExit();
    else setExitShown(false);
  }, [fullscreen, showExit]);
  // Leaving the page leaves full screen.
  useEffect(
    () => () => {
      void windowFullscreen(false);
      window.clearTimeout(exitTimer.current);
    },
    [],
  );

  useHotkeys((e) => {
    if (e.key === "f" || e.key === "F") {
      e.preventDefault();
      void setFull(!fullscreen);
    } else if (e.key === "Escape" && fullscreen) void setFull(false);
    else if (e.key === " ") {
      e.preventDefault();
      togglePlay();
    } else if (e.key === ",") step(-1);
    else if (e.key === ".") step(1);
    else if (e.key === "ArrowLeft" && e.shiftKey) jump(-10);
    else if (e.key === "ArrowRight" && e.shiftKey) jump(10);
  });

  const noCameras = channels.data && channels.data.length === 0;
  const range = query?.range ?? today;
  /** The record type searched, for empty states ("event "), or "". */
  const typeWord = query?.type ? `${recordTypeLabel(query.type).toLowerCase()} ` : "";
  /** The header follows the last search, not the form. */
  const shownSource = query?.source ?? source;
  const canPlay = grid ? gridGroups.some((g) => g.spans.length > 0) : !!activeDevice && activeDevice.spans.length > 0;
  const activeHasSpans = !!activeDevice && activeDevice.spans.length > 0;
  const countText = nvr
    ? device.loading
      ? "Asking the recorders…"
      : `${total} recorded period(s) on the recorder ${isSingleDay(range) ? "on this day" : "in this period"}`
    : recordings.data
      ? `${total} recording(s) ${isSingleDay(range) ? "on this day" : "in this period"}`
      : "";
  const recPlaying = anyPlaying;
  const recCanStep = anyPlaying || anyPaused;
  const fallbackList = (channels.data ?? []).filter((c) => !fallbackFilter || `${c.name} ${c.device_name}`.toLowerCase().includes(fallbackFilter.toLowerCase()));

  return (
    <div className="flex min-h-0 flex-1">
      <aside aria-label="Search recordings" className="flex w-[300px] shrink-0 flex-col overflow-y-auto overflow-x-hidden border-r border-line bg-c-lowest">
        <div className="flex h-11 shrink-0 items-center gap-2 px-3">
          <SearchIcon size={16} className="text-accent" aria-hidden />
          <h2 className="flex-1 text-[14px] font-medium">Search recordings</h2>
          <IconButton label="Refresh results" onClick={() => (query?.source === "nvr" ? setQuery({ ...query }) : void recordings.reload())} disabled={!query}>
            <RefreshCw size={15} />
          </IconButton>
        </div>
        <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-2 px-3 pb-2">
          {/* The calendar opens from each date field (owner, 17 Nov), leaving the
              panel's space to the camera list. Days with recordings are marked. */}
          <div className="grid grid-cols-2 gap-2">
            <DateTimePicker label="Start" value={fromText} onChange={setFromText} month={calMonth} onMonth={setCalMonth} marked={marks.days} loading={marks.loading} note={marks.note} />
            <DateTimePicker label="End" value={toText} onChange={setToText} month={calMonth} onMonth={setCalMonth} marked={marks.days} loading={marks.loading} note={marks.note} />
          </div>
          <div className="flex flex-wrap gap-1" role="group" aria-label="Quick periods">
            {(
              [
                ["hour", "Last hour"],
                ["today", "Today"],
                ["yesterday", "Yesterday"],
                ["week", "Last 7 days"],
              ] as Array<[Preset, string]>
            ).map(([p, label]) => (
              <button key={p} type="button" onClick={() => applyPreset(p)} className="h-6 rounded-md border border-line px-2 text-[11.5px] text-muted hover:border-line-strong hover:text-fg">
                {label}
              </button>
            ))}
          </div>
        </div>
        <div className="flex min-h-[180px] flex-1 flex-col border-t border-line pt-2">
          <div className="flex items-center gap-2 px-3 pb-1.5 text-xs font-medium text-muted">
            Cameras <Badge tone="info">{picked.size} selected</Badge>
            <span className="flex-1" />
            {picked.size > 0 && (
              <Button variant="text" size="sm" onClick={() => setPicked(new Set())}>
                Clear
              </Button>
            )}
          </div>
          {tree.data ? (
            <CameraList
              tree={tree.data}
              hosts={hosts}
              only={recordable}
              variant="check"
              checked={picked}
              dense
              onRenamed={() => void tree.reload()}
              startCollapsed
              emptyText="No cameras you may play back."
              onToggle={(ids, on) => {
                // From the recorder one camera plays at a time: ticking a single
                // camera chooses it (replacing the previous one) and searches it
                // at once, as in SmartPSS.
                if (on && ids.length === 1 && source === "nvr" && layout === 1) {
                  setPicked(new Set(ids));
                  runSearch(ids, rangeFromText(fromText, toText), type, source);
                  return;
                }
                // Playback grid: ticked cameras are added, one per window, and
                // searched together (as many as the grid has windows).
                if (source === "nvr" && layout > 1) {
                  const next = new Set(picked);
                  ids.forEach((id) => (on ? next.add(id) : next.delete(id)));
                  const chosen = [...next].filter((id) => recordable.has(id)).slice(0, layout);
                  setPicked(new Set(chosen));
                  if (chosen.length > 0) {
                    // Ticking adds a window; the selected one stays selected.
                    const selected = activeId;
                    runSearch(chosen, rangeFromText(fromText, toText), type, source);
                    if (selected !== null && chosen.includes(selected)) setActive(selected);
                  }
                  if (on && [...next].length > layout) toast("info", `The grid has ${layout} windows; choose a larger grid for more cameras.`);
                  return;
                }
                setPicked((prev) => {
                  const next = new Set(prev);
                  ids.forEach((id) => (on ? next.add(id) : next.delete(id)));
                  return next;
                });
              }}
            />
          ) : (
            <div className="flex min-h-0 flex-1 flex-col gap-2 px-3">
              <SearchField label="Search cameras" placeholder="Camera or recorder" value={fallbackFilter} onChange={setFallbackFilter} />
              <ul className="min-h-0 flex-1 overflow-auto">
                {fallbackList.map((c) => (
                  <li key={c.id}>
                    <label className="flex h-8 cursor-pointer items-center gap-2 rounded-lg px-2 text-[13px] hover:bg-c">
                      <input
                        type="checkbox"
                        className="h-4 w-4 accent-[var(--primary)]"
                        checked={picked.has(c.id)}
                        onChange={(e) =>
                          setPicked((prev) => {
                            const next = new Set(prev);
                            if (e.target.checked) next.add(c.id);
                            else next.delete(c.id);
                            return next;
                          })
                        }
                      />
                      <span className="min-w-0 flex-1 truncate">{c.name}</span>
                      <span className="truncate text-[11px] text-faint">{c.device_name}</span>
                    </label>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
        <div className="grid gap-2.5 border-t border-line p-3">
          <div className="grid grid-cols-2 gap-2">
            <Field label="Record type">
              <Select value={type} onChange={(e) => setType(e.target.value)}>
                {typeOptions.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.label}
                  </option>
                ))}
              </Select>
            </Field>
            <Field label="Source">
              <Select value={source} onChange={(e) => changeSource(e.target.value as "nvr" | "local")}>
                <option value="nvr" title="Recordings stored on the NVR / DVR">
                  Recorders
                </option>
                <option value="local" title="Recordings made by Sentravue on this computer">
                  This computer
                </option>
              </Select>
            </Field>
          </div>
          {formError && <Notice tone="crit">{formError}</Notice>}
          <Button variant="filled" className="!h-10" icon={<SearchIcon size={16} />} onClick={search}>
            Search
          </Button>
        </div>
      </aside>

      <div className={cx("flex min-w-0 flex-1 flex-col", fullscreen && "fixed inset-0 z-40 bg-video")} onMouseMove={fullscreen ? showExit : undefined}>
        {fullscreen && (
          <button
            type="button"
            onClick={() => void setFull(false)}
            onFocus={showExit}
            className={cx(
              "absolute right-3 top-3 z-50 flex items-center gap-1.5 rounded-lg bg-black/75 px-3 py-1.5 text-[12.5px] font-medium text-white transition-opacity hover:bg-black/90",
              exitShown ? "opacity-100" : "pointer-events-none opacity-0",
            )}
          >
            <Minimize2 size={14} aria-hidden />
            Exit full screen (Esc)
          </button>
        )}
        {/* @container: on a narrow pane (1366 px screens with the camera list
            open) the count shortens and Exports shows its icon only, so the
            controls on the right always stay inside the window. */}
        <div className={cx("@container flex h-11 shrink-0 items-center gap-2 border-b border-line bg-surface px-3", fullscreen && "hidden")}>
          {/* One line: the camera chips beside it scroll instead (it wrapped and was cut off). */}
          <span className="tabular min-w-0 truncate text-xs text-muted" title={countText}>
            {countText}
          </span>
          {tabs.length > 1 && (
            <div role="tablist" aria-label="Camera to play" className="ml-2 flex min-w-0 gap-1 overflow-x-auto">
              {tabs.map((g) => (
                <span key={g.channelId} className={cx("flex h-7 shrink-0 items-center rounded-full pl-3 pr-1 text-xs", activeId === g.channelId ? "bg-pc text-on-pc" : "text-muted hover:bg-c hover:text-fg")}>
                  <button role="tab" type="button" aria-selected={activeId === g.channelId} onClick={() => (grid ? selectWindow(g.channelId) : setActive(g.channelId))}>
                    {g.name} <span className="tabular text-faint">{g.count}</span>
                  </button>
                  <button type="button" aria-label={`Close ${g.name}`} title="Close" onClick={() => closeCamera(g.channelId)} className="ml-1 flex h-6 w-6 items-center justify-center rounded-full hover:bg-black/20">
                    <X size={13} />
                  </button>
                </span>
              ))}
            </div>
          )}
          {tabs.length === 1 && (
            <span className="flex items-center gap-1 text-[13px] font-medium">
              {tabs[0].name}
              <IconButton label={`Close ${tabs[0].name}`} onClick={() => closeCamera(tabs[0].channelId)}>
                <X size={14} />
              </IconButton>
            </span>
          )}
          {nvr && activeDevice && !activeDevice.error && !activeDevice.skewKnown && (
            <Badge tone="warn" title="The recorder's clock offset is not known yet, so times may be off by the recorder's drift.">
              Recorder clock not checked
            </Badge>
          )}
          {nvr && activeDevice && activeDevice.truncated && (
            <Badge tone="warn" title="The recorder returned as many files as it allows in one search, so later footage may be missing. Search a shorter period.">
              Results cut off
            </Badge>
          )}
          {nvr && activeDevice && activeDevice.skewKnown && Math.abs(activeDevice.skew) >= 30 && (
            <Badge tone="info" title="Times shown are corrected to this computer's clock.">
              {`Recorder clock ${activeDevice.skew > 0 ? "+" : "−"}${Math.abs(activeDevice.skew)} s, corrected`}
            </Badge>
          )}
          {shownSource === "nvr" ? (
            <div role="group" aria-label="Playback windows" className="ml-auto flex shrink-0 items-center gap-0.5 rounded-lg border border-line p-0.5">
              {([1, 4, 9, 16] as const).map((n) => (
                <button
                  key={n}
                  type="button"
                  aria-pressed={layout === n}
                  title={n === 1 ? "One camera" : `${n} cameras played together`}
                  onClick={() => {
                    stopAll();
                    setTileStates({});
                    setLayout(n);
                    // Fewer windows: keep as many cameras as fit, always with the selected one.
                    if (query && query.ids.length > n && activeId !== null) {
                      const others = query.ids.filter((id) => id !== activeId).slice(0, n - 1);
                      const ids = query.ids.filter((id) => id === activeId || others.includes(id));
                      setPicked(new Set(ids));
                      setQuery({ ...query, ids });
                      setActive(activeId);
                    }
                  }}
                  className={cx("tabular h-7 min-w-7 rounded-[7px] px-1 text-xs font-medium", layout === n ? "bg-accent-strong text-accent-fg" : "text-muted hover:text-fg")}
                >
                  {n}
                </button>
              ))}
            </div>
          ) : (
            <span className="ml-auto min-w-0 truncate text-[11px] text-faint @max-[40rem]:hidden">This computer · one camera at a time</span>
          )}
          {can("export.video") && (
            <Button
              size="sm"
              variant="tonal"
              icon={<Download size={13} />}
              className={cx("shrink-0", shownSource !== "nvr" && "@max-[40rem]:ml-auto")}
              title={`Exports${activeExports > 0 ? ` (${activeExports})` : ""}`}
              onClick={() => setExportsOpen(true)}
            >
              <span className="@max-[40rem]:sr-only">Exports{activeExports > 0 ? ` (${activeExports})` : ""}</span>
            </Button>
          )}
          <IconButton label="Full screen (F)" className="shrink-0" onClick={() => void setFull(true)}>
            <Expand size={15} />
          </IconButton>
        </div>

        <div className="relative flex min-h-0 flex-1 items-center justify-center bg-video">
          {nvr && activeDevice && (
            <div className="absolute inset-0">
              {grid ? (
                <div className="grid h-full w-full gap-0.5 bg-line" style={{ gridTemplateColumns: `repeat(${Math.sqrt(layout)}, minmax(0, 1fr))`, gridTemplateRows: `repeat(${Math.sqrt(layout)}, minmax(0, 1fr))` }}>
                  {Array.from({ length: layout }, (_, i) => gridGroups[i] ?? null).map((g, i) =>
                    g ? (
                      <div
                        key={g.channelId}
                        role="button"
                        tabIndex={0}
                        aria-label={`Window ${i + 1}: ${g.label}`}
                        aria-pressed={activeId === g.channelId}
                        onClick={() => selectWindow(g.channelId)}
                        onKeyDown={(e) => {
                          // Enter / Space: select this window and play.
                          if (e.key !== "Enter" && e.key !== " ") return;
                          e.preventDefault();
                          e.stopPropagation();
                          selectWindow(g.channelId);
                          if (!anyPlaying) togglePlay();
                        }}
                        onContextMenu={(e) => {
                          selectWindow(g.channelId);
                          pictureMenu(e, g.channelId);
                        }}
                        className={cx("relative min-h-0 min-w-0 bg-video", activeId === g.channelId && "outline outline-2 -outline-offset-2 outline-accent")}
                      >
                        <RecorderPlayer
                          ref={(h) => {
                            if (h) tileRefs.current.set(g.channelId, h);
                            else tileRefs.current.delete(g.channelId);
                          }}
                          channelId={g.channelId}
                          // Recorders record the main stream only (a sub-stream playback is 404 on .32).
                          profile="main"
                          aspect={shapeOf(g.channelId)}
                          onState={(st) => {
                            setTileStates((m) => ({ ...m, [g.channelId]: st }));
                            if (g.channelId === activeId) setRecState(st);
                          }}
                          onPosition={(ms) => {
                            if (ms === null) tilePos.current.delete(g.channelId);
                            else tilePos.current.set(g.channelId, ms);
                            if (g.channelId === activeId) setRecPos(ms);
                          }}
                        />
                        <span className="pointer-events-none absolute left-1.5 top-1 z-20 max-w-[calc(100%-12px)] truncate text-[11px] font-medium text-white drop-shadow">{g.label}</span>
                        {(tileStates[g.channelId] ?? "idle") === "idle" && (
                          <span className="pointer-events-none absolute inset-0 flex items-center justify-center text-[11.5px] text-muted">
                            {g.error ? "Recordings could not be listed" : g.spans.length === 0 ? `No ${typeWord}recordings in this period` : recPos !== null ? "No recording at this time" : "Choose a time"}
                          </span>
                        )}
                      </div>
                    ) : (
                      <div key={`empty${i}`} className="flex min-h-0 items-center justify-center bg-video text-[11.5px] text-faint">
                        Tick a camera to add it
                      </div>
                    ),
                  )}
                </div>
              ) : (
                <div className="h-full w-full" onContextMenu={(e) => pictureMenu(e, activeDevice.channelId)}>
                  <RecorderPlayer key={activeDevice.channelId} ref={recorder} channelId={activeDevice.channelId} profile="main" aspect={shapeOf(activeDevice.channelId)} onState={(st) => setRecState(st)} onPosition={setRecPos} />
                </div>
              )}
              {!grid && recState === "idle" && (
                <div className="absolute inset-0 flex items-center justify-center">
                  {!device.results.has(activeDevice.channelId) ? (
                    <Spinner label="Asking the recorder for its recordings" />
                  ) : activeDevice.error ? (
                    <div className="max-w-lg px-4">
                      <Notice tone="crit">The recorder's recordings could not be listed: {activeDevice.error}</Notice>
                    </div>
                  ) : activeDevice.spans.length === 0 ? (
                    <EmptyState icon={<PlaySquare size={24} />} title={`No ${typeWord}recordings on the recorder`}>
                      {query?.type ? `Nothing of type ${recordTypeLabel(query.type)} in this period. Try All types.` : "Nothing was recorded for this camera in this period."}
                    </EmptyState>
                  ) : (
                    <EmptyState icon={<PlaySquare size={24} />} title="Choose a time">
                      Click a bar on the timeline, or press Play.
                    </EmptyState>
                  )}
                </div>
              )}
              {/* One window only: in a grid it lay over tile 1's own title and badge. */}
              {!grid && recPos !== null && recState !== "idle" && (
                <div className="tabular pointer-events-none absolute left-3 top-3 z-20 rounded-md bg-black/60 px-2 py-1 font-mono text-xs text-white">
                  {activeDevice.name} · {new Date(recPos).toLocaleDateString()} {CLOCK.format(new Date(recPos))}
                </div>
              )}
            </div>
          )}
          <video
            ref={video}
            className={cx("max-h-full max-w-full", (!current || nvr) && "invisible")}
            onTimeUpdate={(e) => setPosition(e.currentTarget.currentTime)}
            onPlay={() => setPlaying(true)}
            onPause={() => setPlaying(false)}
            onEnded={onEnded}
            muted
            playsInline
          />
          {!nvr && !current && !loading && (
            <div className="absolute inset-0 flex items-center justify-center">
              {noCameras ? (
                <EmptyState icon={<PlaySquare size={24} />} title="No cameras">There are no cameras you may play back.</EmptyState>
              ) : !query ? (
                <EmptyState icon={<PlaySquare size={24} />} title="Choose a camera">Tick a camera on the left. For several at once, choose 4, 9 or 16 windows first.</EmptyState>
              ) : recordings.loading && !recordings.data ? (
                <Spinner label="Searching recordings" />
              ) : list.length === 0 ? (
                <EmptyState icon={<PlaySquare size={24} />} title={`No ${typeWord}recordings on this computer`}>
                  {query.type ? `Nothing of type ${recordTypeLabel(query.type)} in this period. Try All types.` : "Sentravue recorded nothing for this camera in this period."}
                </EmptyState>
              ) : (
                <EmptyState icon={<PlaySquare size={24} />} title="Choose a time">Click a bar on the timeline, or press Play.</EmptyState>
              )}
            </div>
          )}
          {loading && (
            <div className="absolute inset-0 flex items-center justify-center bg-black/40">
              <Spinner label="Opening recording" />
            </div>
          )}
          {error && (
            <div className="absolute inset-x-4 top-4">
              <Notice tone="crit">{error}</Notice>
            </div>
          )}
          {!nvr && current && playhead !== null && (
            <div className="tabular pointer-events-none absolute left-3 top-3 rounded-md bg-black/60 px-2 py-1 font-mono text-xs text-white">
              {current.rec.channel_name} · {new Date(playhead).toLocaleDateString()} {CLOCK.format(new Date(playhead))}
            </div>
          )}
        </div>

        <div className="border-t border-line bg-surface" data-snackbar-above>
          <div className="flex flex-wrap items-center gap-1 px-3 pt-2" role="toolbar" aria-label="Playback controls">
            <IconButton label="Previous frame (,)" size="md" disabled={nvr ? !recCanStep : !current} onClick={() => step(-1)}>
              <ChevronLeft size={18} />
            </IconButton>
            <IconButton label="Back 10 seconds (Shift+Left)" size="md" disabled={nvr ? recPos === null : !current} onClick={() => jump(-10)}>
              <Rewind size={17} />
            </IconButton>
            {nvr ? (
              <IconButton label={recPlaying ? "Pause (Space)" : "Play (Space)"} size="md" className="!h-10 !w-10 !bg-accent-strong !text-accent-fg hover:!bg-accent-hover" disabled={!canPlay} onClick={togglePlay}>
                {recPlaying ? <Pause size={18} /> : <Play size={18} />}
              </IconButton>
            ) : (
              <IconButton label={playing ? "Pause (Space)" : "Play (Space)"} size="md" className="!h-10 !w-10 !bg-accent-strong !text-accent-fg hover:!bg-accent-hover" disabled={list.length === 0} onClick={togglePlay}>
                {playing ? <Pause size={18} /> : <Play size={18} />}
              </IconButton>
            )}
            <IconButton label="Forward 10 seconds (Shift+Right)" size="md" disabled={nvr ? recPos === null : !current} onClick={() => jump(10)}>
              <FastForward size={17} />
            </IconButton>
            <IconButton label="Next frame (.)" size="md" disabled={nvr ? !recCanStep : !current} onClick={() => step(1)}>
              <ChevronRight size={18} />
            </IconButton>
            <span className="tabular mx-2 font-mono text-[13px]">{playhead !== null ? CLOCK.format(new Date(playhead)) : "--:--:--"}</span>
            {nvr ? (
              <Select
                aria-label="Playback speed"
                title="Asked of the recorder; a recorder that does not support it plays at normal speed"
                className="!h-8 !w-20 !text-xs"
                value={recSpeed}
                onChange={(e) => {
                  const v = Number(e.target.value);
                  setRecSpeed(v);
                  // Changing speed reopens playback at the current position.
                  if (recPos !== null && anyPlaying) playAt(recPos, v);
                }}
              >
                {RECORDER_SPEEDS.map((s) => (
                  <option key={s} value={s}>
                    {s}×
                  </option>
                ))}
              </Select>
            ) : (
              <Select aria-label="Playback speed" className="!h-8 !w-20 !text-xs" value={speed} onChange={(e) => changeSpeed(Number(e.target.value))}>
                {SPEEDS.map((s) => (
                  <option key={s} value={s}>
                    {s}×
                  </option>
                ))}
              </Select>
            )}
            {!nvr && current && (
              <span className="ml-2">
                <Status status={current.rec.status} />
              </span>
            )}
            {nvr && recState !== "idle" && (
              <span className="ml-2">
                <Status
                  status={recState === "playing" ? "live" : recState === "opening" ? "connecting" : recState === "paused" ? "idle" : recState === "ended" ? "stopped" : "error"}
                  label={recState === "playing" ? "Playing from recorder" : recState === "opening" ? "Opening" : recState === "paused" ? "Paused: use the frame buttons to step" : recState === "ended" ? "Ended" : "Error"}
                />
              </span>
            )}
            <span className="flex-1" />
            {can("export.video") && nvr && split && (
              <span className="tabular flex min-w-0 items-center gap-2 text-[12px]" aria-live="polite">
                {activeDevice && <span className="max-w-[220px] truncate font-medium text-accent">{activeDevice.label}:</span>}
                {split.from === null ? (
                  <span className="text-muted">Mark the start on the timeline</span>
                ) : split.to === null ? (
                  <span className="text-muted">From {CLOCK.format(new Date(split.from))} · now mark the end</span>
                ) : (
                  <span className="font-medium text-fg">
                    {CLOCK.format(new Date(split.from))} → {CLOCK.format(new Date(split.to))} ({formatDuration(Math.round((split.to - split.from) / 1000))})
                  </span>
                )}
                <Button
                  variant="filled"
                  icon={<Download size={15} />}
                  disabled={!activeDevice || split.from === null || split.to === null || split.to <= split.from}
                  onClick={() => {
                    if (!activeDevice || split.from === null || split.to === null) return;
                    // The marks stay until the export is queued, so a cancelled dialog loses nothing.
                    openClipDialog(split.from, split.to);
                  }}
                >
                  Export clip
                </Button>
                <Button variant="text" onClick={() => setSplit(null)}>
                  Cancel
                </Button>
              </span>
            )}
            {can("export.video") && !split && (
              <>
                <Button variant="tonal" icon={<Camera size={15} />} disabled={nvr ? recState !== "playing" && recState !== "paused" : !current} onClick={() => void snapshot()}>
                  Snapshot
                </Button>
                {nvr && (
                  <Button
                    variant="tonal"
                    icon={<Scissors size={15} />}
                    disabled={!activeHasSpans}
                    title={activeDevice ? `Mark a clip of ${activeDevice.label} on the timeline, then export it` : undefined}
                    onClick={() => setSplit({ from: null, to: null })}
                  >
                    Mark clip
                  </Button>
                )}
                {nvr ? (
                  <Button
                    variant="filled"
                    icon={<Download size={15} />}
                    disabled={!activeHasSpans}
                    title="Copy a clip (up to 4 hours) from the recorder to this computer"
                    onClick={() => {
                      if (!activeDevice) return;
                      // Around the playhead: 1 minute before to 4 minutes after.
                      if (recPos !== null) return openClipDialog(recPos - 60_000, recPos + 4 * 60_000);
                      const from = Math.max(activeDevice.spans[0]?.start ?? range.from, range.from);
                      const span = activeDevice.spans.find((sp) => from < sp.end);
                      openClipDialog(from, Math.min(from + 5 * 60_000, span?.end ?? from + 5 * 60_000));
                    }}
                  >
                    Export clip
                  </Button>
                ) : (
                  <Button
                    variant="filled"
                    icon={<Download size={15} />}
                    disabled={!current || current.rec.status === "recording"}
                    title={current?.rec.status === "recording" ? "This recording is still in progress" : "Copy this recording file to the exports folder"}
                    onClick={() => void exportCurrent()}
                  >
                    Export clip
                  </Button>
                )}
              </>
            )}
          </div>
          <Timeline
            range={range}
            // In the grid too, the bars are the selected window's camera: the one Mark clip and Export clip use.
            bars={
              nvr
                ? (activeDevice?.spans ?? []).map((sp, i) => ({
                    key: `d${i}`,
                    start: sp.start,
                    end: sp.end,
                    tone: recorderKindType(sp.kind) === "event" ? ("warn" as const) : ("ok" as const),
                    title: `${new Date(sp.start).toLocaleString()} to ${CLOCK.format(new Date(sp.end))}${sp.kind ? ` · ${sp.kind}` : ""}`,
                  }))
                : localBars(list)
            }
            caption={query ? `${periodLabel(query.range)}${nvr && activeDevice ? ` · ${grid ? "Bars: " : ""}${activeDevice.label}` : ""}` : undefined}
            onToggle={togglePlay}
            onJump={jump}
            legend={
              nvr
                ? [
                    ["ok", "Recorded"],
                    ["warn", "Event (motion, alarm)"],
                  ]
                : [
                    ["accent", "Recorded"],
                    ["warn", "Interrupted"],
                    ["crit", "Damaged or missing"],
                  ]
            }
            playhead={playhead}
            current={nvr ? null : current ? `r${current.rec.id}` : null}
            onPick={pick}
            split={nvr ? split : null}
            onSplit={setSplit}
          />
        </div>
      </div>
      {menu && <ContextMenu x={menu.x} y={menu.y} items={menu.items} label="Picture" onClose={() => setMenu(null)} />}
      {clipDialog && (
        <ExportClipDialog
          channelId={clipDialog.channelId}
          camera={clipDialog.camera}
          recorder={clipDialog.recorder}
          initial={clipDialog}
          onClose={() => setClipDialog(null)}
          onQueued={(job) => {
            setClipDialog(null);
            setSplit(null);
            setExportsActive(true);
            void exportJobs.reload();
            announceQueued(job, () => setExportsOpen(true));
          }}
        />
      )}
      {exportsOpen && (
        <ExportsPanel
          jobs={exportJobs.data}
          error={exportJobs.error}
          onClose={() => setExportsOpen(false)}
          onCancel={async (id) => {
            await attempt(() => api.cancelDeviceExport(id), "Export cancelled. The partial file was deleted.");
            void exportJobs.reload();
          }}
        />
      )}
    </div>
  );
}
