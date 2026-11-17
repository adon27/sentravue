import { describe, expect, it } from "vitest";
import { clampStay, MAX_STAY, MIN_STAY, newTour, parseTours, resizeTour, scheduleActive, tourTilesAt, windowChannelAt } from "./tours";

describe("tours", () => {
  it("cycles each window through its cameras by their own stay times", () => {
    const w = { entries: [{ channel: 1, stay: 10 }, { channel: 2, stay: 5 }, { channel: 3, stay: 20 }] };
    expect(windowChannelAt(w, 0)).toBe(1);
    expect(windowChannelAt(w, 9)).toBe(1);
    expect(windowChannelAt(w, 10)).toBe(2);
    expect(windowChannelAt(w, 15)).toBe(3);
    expect(windowChannelAt(w, 34)).toBe(3);
    expect(windowChannelAt(w, 35)).toBe(1); // starts over after a full cycle
    expect(windowChannelAt({ entries: [] }, 3)).toBeNull();
  });

  it("windows run independently, as in SmartPSS's task editor", () => {
    const t = { ...newTour("Night", 2) };
    t.windows[0].entries = [{ channel: 10, stay: 10 }, { channel: 11, stay: 10 }];
    t.windows[3].entries = [{ channel: 20, stay: 30 }];
    expect(tourTilesAt(t, 12)).toEqual([11, null, null, 20]);
  });

  it("keeps stay times within SmartPSS's 5 s to 12 h", () => {
    expect(clampStay(1)).toBe(MIN_STAY);
    expect(clampStay(99999)).toBe(MAX_STAY);
    expect(clampStay(Number.NaN)).toBe(10);
  });

  it("resizing keeps the windows that still fit", () => {
    const t = newTour("A", 3);
    t.windows[0].entries = [{ channel: 1, stay: 10 }];
    const r = resizeTour(t, 1);
    expect(r.windows).toHaveLength(1);
    expect(r.windows[0].entries[0].channel).toBe(1);
    expect(resizeTour(r, 2).windows).toHaveLength(4);
  });

  it("runs a daytime schedule only on the chosen days and hours", () => {
    const s = { enabled: true, days: [1, 2, 3, 4, 5], start: "09:00", end: "17:00" };
    expect(scheduleActive(s, new Date(2026, 10, 17, 9, 0))).toBe(true); // Tuesday
    expect(scheduleActive(s, new Date(2026, 10, 17, 17, 0))).toBe(false);
    expect(scheduleActive(s, new Date(2026, 10, 15, 12, 0))).toBe(false); // Sunday
    expect(scheduleActive({ ...s, enabled: false }, new Date(2026, 10, 17, 12, 0))).toBe(false);
  });

  it("runs an overnight schedule across midnight", () => {
    const s = { enabled: true, days: [5], start: "20:00", end: "06:00" }; // Friday night
    expect(scheduleActive(s, new Date(2026, 10, 20, 21, 0))).toBe(true); // Friday 21:00
    expect(scheduleActive(s, new Date(2026, 10, 21, 5, 59))).toBe(true); // Saturday 05:59
    expect(scheduleActive(s, new Date(2026, 10, 21, 6, 0))).toBe(false);
    expect(scheduleActive(s, new Date(2026, 10, 21, 21, 0))).toBe(false); // Saturday night: not chosen
  });

  it("drops malformed stored tours and repairs the rest", () => {
    const parsed = parseTours([
      null,
      { id: "x" },
      { id: "a", name: "Gate", size: 9, windows: [{ entries: [{ channel: 3, stay: 1 }, { nope: 1 }] }], schedule: { enabled: true, start: "25:00" } },
    ]);
    expect(parsed).toHaveLength(1);
    expect(parsed[0].size).toBe(2);
    expect(parsed[0].windows).toHaveLength(4);
    expect(parsed[0].windows[0].entries).toEqual([{ channel: 3, stay: MIN_STAY }]);
    expect(parsed[0].schedule.start).toBe("20:00");
    expect(parseTours("nonsense")).toEqual([]);
  });
});
