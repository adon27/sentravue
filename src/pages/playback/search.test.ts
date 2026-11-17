import { describe, expect, it } from "vitest";
import { periodLabel, rangeFromText, recorderKindType, recorderKindWanted, recordTypesFor, timeOnDay } from "./search";

describe("search helpers", () => {
  it("B1: builds the search range from the Start and End fields", () => {
    const r = rangeFromText("2026-11-16T08:00:00", "2026-11-17T00:00:00");
    expect(r.from).toBe(new Date(2026, 10, 16, 8).getTime());
    expect(r.to).toBe(new Date(2026, 10, 17).getTime());
    expect(Number.isNaN(rangeFromText("", "2026-11-17T00:00:00").from)).toBe(true);
  });

  it("labels the searched period", () => {
    expect(periodLabel({ from: new Date(2026, 10, 17).getTime(), to: new Date(2026, 10, 18).getTime() })).toBe("17/11 00:00 – 18/11 00:00");
  });

  it("maps recorder kinds to record types; Event includes alarm spans", () => {
    expect(recorderKindType("timing")).toBe("continuous");
    expect(recorderKindType("")).toBe("continuous");
    expect(recorderKindType("Manual")).toBe("manual");
    for (const k of ["event", "motion", "alarm", "AllEvent", "motionOrAlarm", "smart"]) expect(recorderKindType(k)).toBe("event");
    expect(recorderKindWanted("alarm", "event")).toBe(true);
    expect(recorderKindWanted("manual", "manual")).toBe(true);
    expect(recorderKindWanted("timing", "scheduled")).toBe(true);
    expect(recorderKindWanted("timing", "event")).toBe(false);
    expect(recorderKindWanted("motion", "")).toBe(true);
  });

  it("offers only the types each source records", () => {
    expect(recordTypesFor("nvr").map((t) => t.id)).toEqual(["", "continuous", "manual", "event"]);
    expect(recordTypesFor("local").map((t) => t.id)).toEqual(["", "continuous", "scheduled", "manual"]);
  });

  it("reads a typed time on a day", () => {
    const day = new Date(2026, 10, 17, 15).getTime();
    expect(timeOnDay(day, "09:30")).toBe(new Date(2026, 10, 17, 9, 30).getTime());
    expect(timeOnDay(day, "23:05:09")).toBe(new Date(2026, 10, 17, 23, 5, 9).getTime());
    expect(Number.isNaN(timeOnDay(day, "25:00"))).toBe(true);
    expect(Number.isNaN(timeOnDay(day, "noon"))).toBe(true);
  });
});
