import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { snapshotName } from "./snapshot";

describe("snapshot names", () => {
  it("use this computer's local time, as clip names do", () => {
    const t = new Date(2026, 10, 17, 9, 30, 5).getTime();
    expect(snapshotName("Gate", t)).toBe("Gate_2026-11-17T09-30-05.jpg");
    // Late evening stays on the local day (UTC would be another day east of Greenwich).
    expect(snapshotName("Gate", new Date(2026, 10, 17, 23, 59, 0).getTime())).toBe("Gate_2026-11-17T23-59-00.jpg");
  });

  it("make the camera name safe for Windows", () => {
    expect(snapshotName("A/B:C", new Date(2026, 0, 2, 3, 4, 5).getTime())).toBe("A_B_C_2026-01-02T03-04-05.jpg");
    expect(snapshotName("", new Date(2026, 0, 2, 3, 4, 5).getTime())).toBe("camera_2026-01-02T03-04-05.jpg");
  });
});
