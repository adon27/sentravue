// The idle-lock rule (B2): a guard watching Live View or a Tour is not
// locked out for not touching the mouse.

import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(() => new Promise(() => undefined)) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { idleCounts, idleLimitSeconds } from "./Shell";

describe("idle lock", () => {
  it("does not count idle time while Live View or a Tour is on screen", () => {
    expect(idleCounts("live", true)).toBe(false);
    expect(idleCounts("tour", true)).toBe(false);
  });
  it("counts it on other pages, or when the window is hidden or minimised", () => {
    expect(idleCounts("dashboard", true)).toBe(true);
    expect(idleCounts("events", true)).toBe(true);
    expect(idleCounts("live", false)).toBe(true);
    expect(idleCounts("tour", false)).toBe(true);
  });
  it("uses the live setting when loaded, else the limit given at sign-in", () => {
    expect(idleLimitSeconds({ "session.idle_lock_minutes": "5" }, 900)).toBe(300);
    expect(idleLimitSeconds({ "session.idle_lock_minutes": "0" }, 900)).toBe(0);
    expect(idleLimitSeconds({}, 900)).toBe(900);
    expect(idleLimitSeconds({ "session.idle_lock_minutes": "" }, 900)).toBe(900);
  });
});
