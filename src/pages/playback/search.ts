// Playback search helpers without React: time ranges, quick presets,
// grouping results by camera, and timeline ticks.

import type { Recording } from "../../services/api";
import { spans, type Span } from "../../modules/playback/plan";

const pad = (n: number) => String(n).padStart(2, "0");

/** Local "YYYY-MM-DDTHH:MM:SS" for <input type="datetime-local" step="1">. */
export function toLocalInput(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** Parses a datetime-local value as local time; NaN when invalid. */
export function fromLocalInput(v: string): number {
  const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2}))?$/.exec(v);
  if (!m) return NaN;
  return new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6] ?? 0)).getTime();
}

export interface Range {
  from: number;
  to: number;
}

export type Preset = "hour" | "today" | "yesterday" | "week";

export function presetRange(p: Preset, now = Date.now()): Range {
  const d = new Date(now);
  const midnight = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  switch (p) {
    case "hour":
      return { from: now - 3_600_000, to: now };
    case "today":
      return { from: midnight, to: new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1).getTime() };
    case "yesterday":
      return { from: new Date(d.getFullYear(), d.getMonth(), d.getDate() - 1).getTime(), to: midnight };
    case "week":
      return { from: new Date(d.getFullYear(), d.getMonth(), d.getDate() - 6).getTime(), to: new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1).getTime() };
  }
}

/** True when the range is exactly one local calendar day. */
export function isSingleDay(r: Range): boolean {
  const a = new Date(r.from);
  const next = new Date(a.getFullYear(), a.getMonth(), a.getDate() + 1).getTime();
  return a.getHours() === 0 && a.getMinutes() === 0 && a.getSeconds() === 0 && r.to === next;
}

export function validRange(r: Range): string | null {
  if (!Number.isFinite(r.from) || !Number.isFinite(r.to)) return "Enter a start and an end date and time.";
  if (r.to <= r.from) return "The end must be after the start.";
  if (r.to - r.from > 31 * 86_400_000) return "Search at most 31 days at a time.";
  return null;
}

/** The search period from the Start and End fields (NaN when a field is empty or invalid). */
export function rangeFromText(fromText: string, toText: string): Range {
  return { from: fromText ? fromLocalInput(fromText) : NaN, to: toText ? fromLocalInput(toText) : NaN };
}

/** "17/11 00:00 – 18/11 00:00", local time. */
export function periodLabel(r: Range): string {
  const f = (ms: number) => {
    const d = new Date(ms);
    return `${pad(d.getDate())}/${pad(d.getMonth() + 1)} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  };
  return `${f(r.from)} – ${f(r.to)}`;
}

/** "HH:MM" or "HH:MM:SS" on the day of `day` (local); NaN when not a time. */
export function timeOnDay(day: number, hhmmss: string): number {
  const m = /^(\d{1,2}):(\d{2})(?::(\d{2}))?$/.exec(hhmmss.trim());
  if (!m || Number(m[1]) > 23 || Number(m[2]) > 59 || Number(m[3] ?? 0) > 59) return NaN;
  const d = new Date(day);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate(), Number(m[1]), Number(m[2]), Number(m[3] ?? 0)).getTime();
}

export const RECORD_TYPES = [
  { id: "", label: "All types" },
  { id: "continuous", label: "Continuous" },
  { id: "scheduled", label: "Scheduled" },
  { id: "manual", label: "Manual" },
  { id: "event", label: "Event" },
] as const;

/** Types each source can tell apart. Recorders: timed, manual, event (motion, alarm…). This computer: continuous, scheduled, manual. */
export function recordTypesFor(source: "nvr" | "local") {
  return RECORD_TYPES.filter((t) => (source === "nvr" ? t.id !== "scheduled" : t.id !== "event"));
}

export function recordTypeLabel(type: string): string {
  return RECORD_TYPES.find((t) => t.id === type)?.label ?? type;
}

/** The record type of a recorder span kind ("timing", "motion", "alarm", "manual"…). */
export function recorderKindType(kind: string): "continuous" | "manual" | "event" {
  const k = kind.trim().toLowerCase();
  if (k === "" || k === "timing" || k === "regular" || k === "general" || k === "continuous" || k === "schedule" || k === "scheduled") return "continuous";
  if (k === "manual") return "manual";
  return "event";
}

/** Whether a recorder span of `kind` matches the type filter ("" = all). */
export function recorderKindWanted(kind: string, type: string): boolean {
  if (!type) return true;
  // "Scheduled" and "Continuous" are both the recorder's timed recording.
  return recorderKindType(kind) === (type === "scheduled" ? "continuous" : type);
}

export interface CameraResult {
  channelId: number;
  name: string;
  spans: Span[];
}

/** Groups recordings by camera, keeping only those of `type` (all if ""). */
export function groupByCamera(recordings: Recording[], type: string, names: Map<number, string>, now = Date.now()): CameraResult[] {
  const by = new Map<number, Recording[]>();
  for (const r of recordings) {
    if (r.channel_id === null) continue;
    if (type && r.trigger !== type) continue;
    if (!by.has(r.channel_id)) by.set(r.channel_id, []);
    by.get(r.channel_id)!.push(r);
  }
  return [...by.entries()]
    .map(([channelId, list]) => ({ channelId, name: names.get(channelId) ?? list[0].channel_name ?? `Camera ${channelId}`, spans: spans(list, now) }))
    .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }));
}

/** Narrowest gap between two time labels on the timeline, in pixels. */
export const MIN_TICK_SPACING = 72;

/**
 * How many time labels a timeline `width` pixels wide has room for: one per
 * {@link MIN_TICK_SPACING}, between 2 and 12. While the width is not known
 * yet (0), 9, as before.
 */
export function tickTarget(width: number): number {
  if (!(width > 0)) return 9;
  return Math.min(12, Math.max(2, Math.floor(width / MIN_TICK_SPACING)));
}

/** Evenly spaced tick times for a timeline over `r`, about `target` of them. */
export function ticks(r: Range, target = 12): number[] {
  const steps = [60_000, 300_000, 600_000, 1_800_000, 3_600_000, 7_200_000, 10_800_000, 21_600_000, 43_200_000, 86_400_000];
  const span = r.to - r.from;
  const step = steps.find((s) => span / s <= target) ?? 86_400_000;
  const first = new Date(r.from);
  // Align to local step boundaries (local midnight based).
  const base = new Date(first.getFullYear(), first.getMonth(), first.getDate()).getTime();
  const out: number[] = [];
  for (let t = base + Math.ceil((r.from - base) / step) * step; t <= r.to; t += step) out.push(t);
  return out;
}
