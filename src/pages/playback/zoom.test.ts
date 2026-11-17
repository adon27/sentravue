import { describe, expect, it } from "vitest";
import { follow, panBy, windowAt, zoomAt } from "./zoom";

const H = 3_600_000;
const day = { from: 0, to: 24 * H };

describe("timeline zoom", () => {
  it("opens a window around a time, inside the day", () => {
    expect(windowAt(day, H, 12 * H)).toEqual({ from: 11.5 * H, to: 12.5 * H });
    expect(windowAt(day, H, 0)).toEqual({ from: 0, to: H });
    expect(windowAt(day, H, 24 * H)).toEqual({ from: 23 * H, to: 24 * H });
    expect(windowAt(day, null, 5 * H)).toEqual(day);
  });

  it("zooms around the pointer and never past the day or under a minute", () => {
    const v = zoomAt(day, day, 0.5, 6 * H);
    expect(v.to - v.from).toBe(12 * H);
    // The time under the pointer stays at the same place (a quarter in).
    expect((6 * H - v.from) / (v.to - v.from)).toBeCloseTo(0.25);
    expect(zoomAt(day, v, 4, 6 * H)).toEqual(day);
    const tiny = zoomAt(day, { from: 0, to: 90_000 }, 0.1, 30_000);
    expect(tiny.to - tiny.from).toBe(60_000);
  });

  it("pans and follows the playhead within the day", () => {
    const v = { from: 10 * H, to: 11 * H };
    expect(panBy(day, v, 20 * H)).toEqual({ from: 23 * H, to: 24 * H });
    expect(panBy(day, v, -20 * H)).toEqual({ from: 0, to: H });
    expect(follow(day, v, 10.5 * H)).toBe(v);
    const next = follow(day, v, 11 * H);
    expect(next.from).toBeCloseTo(11 * H - 0.1 * H);
  });
});
