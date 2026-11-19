import { describe, expect, it } from "vitest";
import { addMonths, chunks, dayKey, daysWith, isPastChunk, monthGrid, monthStart } from "./calendar";

const t = (y: number, m: number, d: number, h = 0, min = 0) => new Date(y, m - 1, d, h, min).getTime();

describe("playback calendar", () => {
  it("lays out six Sunday-first weeks around the month", () => {
    const g = monthGrid(t(2026, 11, 1));
    expect(g).toHaveLength(42);
    expect(dayKey(g[0])).toBe("2026-11-01"); // 1 Nov 2026 is a Sunday
    expect(dayKey(g[41])).toBe("2026-12-12");
    expect(new Date(monthGrid(t(2026, 12, 1))[0]).getDay()).toBe(0);
  });

  it("moves between months", () => {
    expect(dayKey(monthStart(t(2026, 11, 16, 9)))).toBe("2026-11-01");
    expect(dayKey(addMonths(t(2026, 12, 1), 1))).toBe("2027-01-01");
  });

  it("marks every day a recording touches, inside the month only", () => {
    const from = t(2026, 11, 1);
    const to = t(2026, 12, 1);
    const days = daysWith(
      [
        { start: t(2026, 11, 9, 22), end: t(2026, 11, 10, 2) }, // over midnight
        { start: t(2026, 11, 16, 6, 40), end: t(2026, 11, 16, 11, 58) },
        { start: t(2026, 11, 30, 23), end: t(2026, 12, 1, 3) }, // runs into December
        { start: t(2026, 10, 31, 10), end: t(2026, 10, 31, 11) }, // October only
      ],
      from,
      to,
    );
    expect([...days].sort()).toEqual(["2026-11-09", "2026-11-10", "2026-11-16", "2026-11-30"]);
  });

  it("does not mark the next day for a recording ending exactly at midnight", () => {
    expect([...daysWith([{ start: t(2026, 11, 5, 20), end: t(2026, 11, 6) }], t(2026, 11, 1), t(2026, 12, 1))]).toEqual(["2026-11-05"]);
  });

  it("splits a month into pieces of at most 7 days for the recorder", () => {
    const c = chunks(t(2026, 11, 1), t(2026, 12, 1));
    expect(c).toHaveLength(5);
    expect(c.every((x) => x.to - x.from <= 7 * 86_400_000 + 3_600_000)).toBe(true);
    expect(c[0].from).toBe(t(2026, 11, 1));
    expect(c[c.length - 1].to).toBe(t(2026, 12, 1));
  });
});


describe("remembered calendar weeks", () => {
  const now = new Date(2026, 10, 19, 12, 0).getTime();
  it("treats a week that ended before today as past", () => {
    expect(isPastChunk(new Date(2026, 10, 19, 0, 0).getTime(), now)).toBe(true);
    expect(isPastChunk(new Date(2026, 10, 12).getTime(), now)).toBe(true);
  });
  it("never remembers the current week", () => {
    expect(isPastChunk(new Date(2026, 10, 19, 0, 1).getTime(), now)).toBe(false);
    expect(isPastChunk(new Date(2026, 10, 26).getTime(), now)).toBe(false);
  });
});
