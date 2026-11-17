// A scheduled tour stopped by hand stays stopped until its run ends.

import { describe, expect, it } from "vitest";
import { dueTour, newTour, releaseStopped, type Tour } from "./tours";

function scheduled(name: string, start: string, end: string): Tour {
  const t = newTour(name, 1);
  t.windows[0].entries = [{ channel: 1, stay: 10 }];
  t.schedule = { enabled: true, days: [], start, end };
  return t;
}

describe("scheduled tours stopped by hand", () => {
  const night = scheduled("Night", "20:00", "06:00");
  const day = scheduled("Day", "08:00", "18:00");
  const tours = [night, day];
  const at = (h: number, m = 0) => new Date(2026, 10, 17, h, m);

  it("starts the tour whose time it is", () => {
    expect(dueTour(tours, at(21), new Set())?.id).toBe(night.id);
    expect(dueTour(tours, at(9), new Set())?.id).toBe(day.id);
    expect(dueTour(tours, at(19), new Set())).toBeUndefined();
  });

  it("skips a tour stopped by hand while its run lasts", () => {
    const stopped = new Set([night.id]);
    releaseStopped(tours, at(23), stopped);
    expect(stopped.has(night.id)).toBe(true);
    expect(dueTour(tours, at(23), stopped)).toBeUndefined();
    // Still the same overnight run after midnight.
    releaseStopped(tours, new Date(2026, 10, 18, 3), stopped);
    expect(dueTour(tours, new Date(2026, 10, 18, 3), stopped)).toBeUndefined();
  });

  it("runs it again at its next scheduled time", () => {
    const stopped = new Set([night.id]);
    releaseStopped(tours, new Date(2026, 10, 18, 7), stopped); // run over
    expect(stopped.size).toBe(0);
    expect(dueTour(tours, new Date(2026, 10, 18, 21), stopped)?.id).toBe(night.id);
  });

  it("forgets deleted tours and ignores tours without cameras", () => {
    const stopped = new Set(["gone"]);
    releaseStopped(tours, at(21), stopped);
    expect(stopped.size).toBe(0);
    const empty = scheduled("Empty", "20:00", "06:00");
    empty.windows[0].entries = [];
    expect(dueTour([empty], at(21), new Set())).toBeUndefined();
  });
});
