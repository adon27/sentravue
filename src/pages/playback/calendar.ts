// Month calendar helpers for Playback: the grid of days and which days have
// recordings. All times are this computer's local time.

const pad = (n: number) => String(n).padStart(2, "0");

/** "YYYY-MM-DD" for a local time. */
export function dayKey(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

export function monthStart(ms: number): number {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth(), 1).getTime();
}

export function addMonths(first: number, n: number): number {
  const d = new Date(first);
  return new Date(d.getFullYear(), d.getMonth() + n, 1).getTime();
}

/** Six weeks of days (Sunday first) covering the month that starts at `first`. */
export function monthGrid(first: number): number[] {
  const d = new Date(first);
  const start = new Date(d.getFullYear(), d.getMonth(), 1 - d.getDay()).getTime();
  const sd = new Date(start);
  return Array.from({ length: 42 }, (_, i) => new Date(sd.getFullYear(), sd.getMonth(), sd.getDate() + i).getTime());
}

/** Local days touched by any of the spans (start inclusive, end exclusive). */
export function daysWith(spans: Array<{ start: number; end: number }>, from: number, to: number): Set<string> {
  const out = new Set<string>();
  for (const s of spans) {
    const a = Math.max(s.start, from);
    const b = Math.min(s.end, to);
    if (!(b > a)) continue;
    const d = new Date(a);
    let day = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    for (let guard = 0; day < b && guard < 400; guard++) {
      out.add(dayKey(day));
      const dd = new Date(day);
      day = new Date(dd.getFullYear(), dd.getMonth(), dd.getDate() + 1).getTime();
    }
  }
  return out;
}

/**
 * Days with recordings for camera and week, for weeks that are over (they
 * cannot change), so the calendar does not ask the recorder again.
 * Key: `${channelId}|${from}|${to}`. Lives for this session.
 */
export const pastDayMarks = new Map<string, string[]>();

/** Forgets every remembered week (tests, and a recorder that was changed). */
export function clearPastDayMarks() {
  pastDayMarks.clear();
}

/** True when a search piece ends before today began (its answer cannot change). */
export function isPastChunk(chunkTo: number, now = Date.now()): boolean {
  const d = new Date(now);
  return chunkTo <= new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** Splits [from, to) into pieces of at most `days` days (recorders search 7 days at a time). */
export function chunks(from: number, to: number, days = 7): Array<{ from: number; to: number }> {
  const out: Array<{ from: number; to: number }> = [];
  let a = from;
  while (a < to) {
    const d = new Date(a);
    const b = Math.min(to, new Date(d.getFullYear(), d.getMonth(), d.getDate() + days).getTime());
    out.push({ from: a, to: b });
    a = b;
  }
  return out;
}
