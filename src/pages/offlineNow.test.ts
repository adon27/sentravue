import { describe, expect, it } from "vitest";
import { isDown } from "./Dashboard";

const item = (status: string, enabled = true) => ({ name: "c", status, detail: "", since: null, sinceKind: "seen" as const, enabled });

describe("Home: Offline now", () => {
  it("lists cameras that are down, not empty recorder slots", () => {
    expect(isDown(item("offline"))).toBe(true);
    expect(isDown(item("auth_failed"))).toBe(true);
    // .52 channels 13-16: no camera behind the slot.
    expect(isDown(item("no_camera"))).toBe(false);
    expect(isDown(item("online"))).toBe(false);
    expect(isDown(item("unknown"))).toBe(false);
    expect(isDown(item("offline", false))).toBe(false);
  });
});
