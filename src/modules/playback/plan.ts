// Pure helpers for recorded-video playback: which fragment covers a time,
// and which bytes to read next. Kept free of DOM APIs so they are testable.

import type { FragmentEntry, Recording } from "../../services/api";

/** Index of the fragment to start from to show time `t` (seconds into the file). */
export function fragmentAt(fragments: FragmentEntry[], t: number): number {
  if (fragments.length === 0) return -1;
  let lo = 0;
  let hi = fragments.length - 1;
  // Last fragment whose start is <= t.
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (fragments[mid].start <= t) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

export interface Batch {
  /** First fragment index and one past the last. */
  from: number;
  to: number;
  offset: number;
  length: number;
}

/**
 * Contiguous fragments starting at `from`, up to `maxBytes` in total. A
 * single fragment larger than `maxBytes` is still returned on its own;
 * the caller reads it in several calls.
 */
export function planBatch(fragments: FragmentEntry[], from: number, maxBytes: number): Batch | null {
  if (from < 0 || from >= fragments.length) return null;
  const offset = fragments[from].offset;
  let to = from;
  let length = 0;
  while (to < fragments.length) {
    const f = fragments[to];
    if (f.offset !== offset + length) break; // never bridge a gap
    if (length > 0 && length + f.size > maxBytes) break;
    length += f.size;
    to++;
  }
  return { from, to, offset, length };
}

/** Byte ranges no larger than `maxChunk` that cover [offset, offset + length). */
export function chunkRanges(offset: number, length: number, maxChunk: number): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  for (let at = 0; at < length; at += maxChunk) out.push([offset + at, Math.min(maxChunk, length - at)]);
  return out;
}

export interface Span {
  rec: Recording;
  start: number; // ms since epoch
  end: number;
}

/** Recording spans in time order; still-running recordings end at `now`. */
export function spans(recordings: Recording[], now = Date.now()): Span[] {
  return recordings
    .map((rec) => ({ rec, start: new Date(rec.started_at).getTime(), end: rec.ended_at ? new Date(rec.ended_at).getTime() : now }))
    .filter((s) => Number.isFinite(s.start) && s.end > s.start)
    .sort((a, b) => a.start - b.start);
}

/**
 * The recording to play for wall-clock time `t`: the one covering it, or
 * else the next one after it. Returns the offset into that recording.
 */
export function locate(list: Span[], t: number): { span: Span; offset: number } | null {
  for (let i = list.length - 1; i >= 0; i--) {
    const s = list[i];
    if (s.start <= t && t < s.end) return { span: s, offset: (t - s.start) / 1000 };
  }
  const next = list.find((s) => s.start > t);
  return next ? { span: next, offset: 0 } : null;
}

// ---- calendar days ---------------------------------------------------------------

export function localDay(d = new Date()): string {
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

/** UTC bounds of a local calendar day. */
export function dayBounds(day: string): { from: string; to: string } {
  const [y, m, d] = day.split("-").map(Number);
  return { from: new Date(y, m - 1, d).toISOString(), to: new Date(y, m - 1, d + 1).toISOString() };
}

export function recordingSeconds(r: Recording, now = Date.now()): number {
  const end = r.ended_at ? new Date(r.ended_at).getTime() : now;
  return Math.max(0, (end - new Date(r.started_at).getTime()) / 1000);
}
