// Timeline zoom (as in SmartPSS): the visible window of the searched range.
// Pure functions, so the behaviour is tested without a browser.

import type { Range } from "./search";

/** Narrowest window: one minute. */
export const MIN_SPAN = 60_000;

/** Zoom levels offered as buttons (ms); null = the whole searched range. */
export const ZOOM_LEVELS: Array<{ label: string; span: number | null }> = [
  { label: "All", span: null },
  { label: "2 h", span: 2 * 3_600_000 },
  { label: "1 h", span: 3_600_000 },
  { label: "30 min", span: 1_800_000 },
  { label: "10 min", span: 600_000 },
];

/** A window of `span` ms around `center`, kept inside `range`. */
export function windowAt(range: Range, span: number | null, center: number): Range {
  const len = range.to - range.from;
  if (span === null || span >= len) return { ...range };
  const s = Math.max(MIN_SPAN, span);
  const from = Math.min(Math.max(range.from, center - s / 2), range.to - s);
  return { from, to: from + s };
}

/** Zooms by `factor` (<1 in, >1 out) keeping the time under the pointer (`anchor`) where it is. */
export function zoomAt(range: Range, view: Range, factor: number, anchor: number): Range {
  const len = range.to - range.from;
  const span = view.to - view.from;
  const next = Math.min(len, Math.max(MIN_SPAN, span * factor));
  if (next >= len) return { ...range };
  const ratio = span > 0 ? (anchor - view.from) / span : 0.5;
  const from = Math.min(Math.max(range.from, anchor - ratio * next), range.to - next);
  return { from, to: from + next };
}

/** Moves the window by `delta` ms, kept inside `range`. */
export function panBy(range: Range, view: Range, delta: number): Range {
  const span = view.to - view.from;
  const from = Math.min(Math.max(range.from, view.from + delta), range.to - span);
  return { from, to: from + span };
}

/**
 * While playing, keeps the playhead in sight: when it leaves the window, the
 * window moves so the playhead is near its left edge (like turning a page).
 */
export function follow(range: Range, view: Range, playhead: number): Range {
  if (playhead >= view.from && playhead < view.to) return view;
  const span = view.to - view.from;
  return panBy(range, view, playhead - span * 0.1 - view.from);
}
