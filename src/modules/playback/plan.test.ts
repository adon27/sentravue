import { describe, expect, it } from "vitest";
import type { FragmentEntry, Recording } from "../../services/api";
import { chunkRanges, fragmentAt, locate, planBatch, spans } from "./plan";

const frags: FragmentEntry[] = [0, 1, 2, 3].map((i) => ({ offset: 1000 + i * 100, size: 100, start: i, end: i + 1 }));

describe("fragmentAt", () => {
  it("finds the fragment covering a time", () => {
    expect(fragmentAt(frags, 0)).toBe(0);
    expect(fragmentAt(frags, 2.5)).toBe(2);
    expect(fragmentAt(frags, 3)).toBe(3);
    expect(fragmentAt(frags, 99)).toBe(3);
    expect(fragmentAt(frags, -1)).toBe(0);
    expect(fragmentAt([], 1)).toBe(-1);
  });
});

describe("planBatch", () => {
  it("groups contiguous fragments up to the byte limit", () => {
    expect(planBatch(frags, 1, 250)).toEqual({ from: 1, to: 3, offset: 1100, length: 200 });
    expect(planBatch(frags, 0, 10_000)).toEqual({ from: 0, to: 4, offset: 1000, length: 400 });
    expect(planBatch(frags, 4, 10_000)).toBeNull();
  });
  it("returns an oversized fragment on its own", () => {
    expect(planBatch(frags, 2, 50)).toEqual({ from: 2, to: 3, offset: 1200, length: 100 });
  });
  it("does not bridge gaps", () => {
    const gap = [frags[0], { ...frags[1], offset: 5000 }];
    expect(planBatch(gap, 0, 10_000)).toEqual({ from: 0, to: 1, offset: 1000, length: 100 });
  });
});

describe("chunkRanges", () => {
  it("splits a range into bounded reads", () => {
    expect(chunkRanges(10, 25, 10)).toEqual([
      [10, 10],
      [20, 10],
      [30, 5],
    ]);
    expect(chunkRanges(0, 0, 10)).toEqual([]);
  });
});

describe("locate", () => {
  const rec = (id: number, start: string, end: string | null): Recording => ({
    id,
    channel_id: 1,
    channel_name: "Cam",
    started_at: start,
    ended_at: end,
    trigger: "manual",
    codec: "avc1.42001e",
    size_bytes: 1,
    frame_count: 1,
    status: end ? "complete" : "recording",
  });
  const list = spans(
    [rec(2, "2026-11-16T10:10:00Z", null), rec(1, "2026-11-16T10:00:00Z", "2026-11-16T10:05:00Z")],
    Date.parse("2026-11-16T10:20:00Z"),
  );

  it("orders spans and closes running ones at now", () => {
    expect(list.map((s) => s.rec.id)).toEqual([1, 2]);
    expect(list[1].end).toBe(Date.parse("2026-11-16T10:20:00Z"));
  });
  it("finds the covering recording and offset", () => {
    expect(locate(list, Date.parse("2026-11-16T10:01:30Z"))).toMatchObject({ span: { rec: { id: 1 } }, offset: 90 });
  });
  it("jumps over a gap to the next recording", () => {
    expect(locate(list, Date.parse("2026-11-16T10:07:00Z"))).toMatchObject({ span: { rec: { id: 2 } }, offset: 0 });
  });
  it("returns null after the last recording", () => {
    expect(locate(list, Date.parse("2026-11-16T11:00:00Z"))).toBeNull();
  });
});
