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

export const RECORD_TYPES = [
  { id: "", label: "All types" },
  { id: "continuous", label: "Continuous" },
  { id: "scheduled", label: "Scheduled" },
  { id: "manual", label: "Manual" },
  { id: "event", label: "Event" },
] as const;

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
