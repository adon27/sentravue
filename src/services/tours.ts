// Camera tours (SmartPSS "Tour & Task"). A tour is a grid in which every
// window cycles through its own list of cameras, each shown for its own
// stay time. A tour can run by hand from Live View, or on a schedule (every
// day or on chosen weekdays, between two times; overnight spans are allowed).
//
// Tours are stored per user in the Live View preference document (key
// "tours"), so no database change is needed and they follow the user.

import { loadLivePrefs, patchLivePrefs } from "./livePrefs";

/** SmartPSS limits: stay time 5 s to 12 h, at most 50 tours. */
export const MIN_STAY = 5;
export const MAX_STAY = 12 * 60 * 60;
export const MAX_TOURS = 50;
export const DEFAULT_STAY = 10;

export interface TourEntry {
  channel: number;
  /** Seconds this camera stays in its window. */
  stay: number;
}

export interface TourWindow {
  entries: TourEntry[];
}

export interface TourSchedule {
  enabled: boolean;
  /** Weekdays it runs on, 0 = Sunday ... 6 = Saturday. Empty: every day. */
  days: number[];
  /** "HH:MM", local time. */
  start: string;
  end: string;
}

export interface Tour {
  id: string;
  name: string;
  /** n x n grid: 1, 2, 3 or 4. */
  size: number;
  windows: TourWindow[];
  schedule: TourSchedule;
}

export const DEFAULT_SCHEDULE: TourSchedule = { enabled: false, days: [], start: "20:00", end: "06:00" };

export function newTour(name: string, size = 2): Tour {
  return {
    id: `t${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`,
    name,
    size,
    windows: Array.from({ length: size * size }, () => ({ entries: [] })),
    schedule: { ...DEFAULT_SCHEDULE },
  };
}

export function clampStay(s: number): number {
  if (!Number.isFinite(s)) return DEFAULT_STAY;
  return Math.min(MAX_STAY, Math.max(MIN_STAY, Math.round(s)));
}

/** Changes the grid size, keeping the windows that still fit. */
export function resizeTour(t: Tour, size: number): Tour {
  const n = size * size;
  const windows = t.windows.slice(0, n);
  while (windows.length < n) windows.push({ entries: [] });
  return { ...t, size, windows };
}

/** The camera a window shows `elapsed` seconds after the tour started, or null. */
export function windowChannelAt(w: TourWindow, elapsed: number): number | null {
  const entries = w.entries.filter((e) => e.stay > 0);
  if (entries.length === 0) return null;
  const cycle = entries.reduce((a, e) => a + e.stay, 0);
  let t = ((elapsed % cycle) + cycle) % cycle;
  for (const e of entries) {
    if (t < e.stay) return e.channel;
    t -= e.stay;
  }
  return entries[entries.length - 1].channel;
}

/** All tiles of the tour at `elapsed` seconds. */
export function tourTilesAt(t: Tour, elapsed: number): Array<number | null> {
  return t.windows.map((w) => windowChannelAt(w, elapsed));
}

/** True if the tour has at least one camera. */
export function tourHasCameras(t: Tour): boolean {
  return t.windows.some((w) => w.entries.length > 0);
}

function minutes(hhmm: string): number | null {
  const m = /^(\d{1,2}):(\d{2})$/.exec(hhmm.trim());
  if (!m) return null;
  const h = Number(m[1]);
  const mm = Number(m[2]);
  if (h > 23 || mm > 59) return null;
  return h * 60 + mm;
}

/** Whether a schedule is active at `now`. A span ending before it starts runs overnight. */
export function scheduleActive(s: TourSchedule, now: Date): boolean {
  if (!s.enabled) return false;
  const start = minutes(s.start);
  const end = minutes(s.end);
  if (start === null || end === null || start === end) return false;
  const cur = now.getHours() * 60 + now.getMinutes();
  const today = now.getDay();
  const yesterday = (today + 6) % 7;
  const onDay = (d: number) => s.days.length === 0 || s.days.includes(d);
  if (start < end) return onDay(today) && cur >= start && cur < end;
  // Overnight: the evening part belongs to today, the morning part to yesterday's run.
  if (cur >= start) return onDay(today);
  if (cur < end) return onDay(yesterday);
  return false;
}

/**
 * The scheduled tour that should be running at `now`, skipping tours the
 * operator stopped by hand during their current run.
 */
export function dueTour(tours: Tour[], now: Date, stoppedByHand: ReadonlySet<string>): Tour | undefined {
  return tours.find((t) => tourHasCameras(t) && !stoppedByHand.has(t.id) && scheduleActive(t.schedule, now));
}

/**
 * Forgets "stopped by hand" for tours whose scheduled run has ended (or that
 * were deleted), so the schedule starts them again next time. Mutates `stoppedByHand`.
 */
export function releaseStopped(tours: Tour[], now: Date, stoppedByHand: Set<string>): void {
  for (const id of [...stoppedByHand]) {
    const t = tours.find((x) => x.id === id);
    if (!t || !scheduleActive(t.schedule, now)) stoppedByHand.delete(id);
  }
}

/** Validates a stored tour list; anything malformed is dropped. */
export function parseTours(raw: unknown): Tour[] {
  if (!Array.isArray(raw)) return [];
  const out: Tour[] = [];
  for (const r of raw) {
    if (!r || typeof r !== "object") continue;
    const t = r as Partial<Tour>;
    if (typeof t.id !== "string" || typeof t.name !== "string") continue;
    const size = [1, 2, 3, 4].includes(Number(t.size)) ? Number(t.size) : 2;
    const windows: TourWindow[] = Array.isArray(t.windows)
      ? t.windows.map((w) => ({
          entries: Array.isArray(w?.entries)
            ? w.entries.filter((e) => e && typeof e.channel === "number").map((e) => ({ channel: e.channel, stay: clampStay(Number(e.stay)) }))
            : [],
        }))
      : [];
    const s = (t.schedule ?? {}) as Partial<TourSchedule>;
    const schedule: TourSchedule = {
      enabled: s.enabled === true,
      days: Array.isArray(s.days) ? s.days.filter((d) => Number.isInteger(d) && d >= 0 && d <= 6) : [],
      start: typeof s.start === "string" && minutes(s.start) !== null ? s.start : DEFAULT_SCHEDULE.start,
      end: typeof s.end === "string" && minutes(s.end) !== null ? s.end : DEFAULT_SCHEDULE.end,
    };
    out.push(resizeTour({ id: t.id, name: t.name, size, windows, schedule }, size));
  }
  return out.slice(0, MAX_TOURS);
}

export async function loadTours(): Promise<Tour[]> {
  const doc = await loadLivePrefs();
  return parseTours(doc.tours);
}

export function saveTours(tours: Tour[]): Promise<void> {
  return patchLivePrefs({ tours: tours.slice(0, MAX_TOURS) });
}
