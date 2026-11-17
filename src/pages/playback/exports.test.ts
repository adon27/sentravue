import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { clipPeriod, hasGaps, remaining, suggestedClipName } from "./Exports";

describe("export helpers", () => {
  it("names a clip with camera and recorder, as the backend does", () => {
    const s = new Date(2026, 10, 16, 17, 58).getTime();
    const e = new Date(2026, 10, 16, 18, 3).getTime();
    expect(suggestedClipName("MB Reception", "Library NVR", s, e)).toBe("MB_Reception_Library_NVR_20261116_175800-180300.mp4");
    expect(suggestedClipName("???", "", s, e)).toBe("Camera_20261116_175800-180300.mp4");
    expect(suggestedClipName("Cam  :  1", "NVR-2 (Main)", s, e)).toBe("Cam_1_NVR-2_Main_20261116_175800-180300.mp4");
  });

  it("estimates time left from progress over elapsed time, not real time", () => {
    const first = { t: 0, p: 0.1 };
    // 0.2 done in 10 s: 0.7 left takes 35 s, whatever the clip's length.
    expect(remaining({ state: "running", progress: 0.3 }, first, 10_000)).toBe(35);
    expect(remaining({ state: "running", progress: 0.3 }, first, 1_000)).toBeNull();
    expect(remaining({ state: "running", progress: 0.1 }, first, 10_000)).toBeNull();
    expect(remaining({ state: "queued", progress: 0 }, first, 10_000)).toBeNull();
  });

  it("shows the end date when a clip crosses midnight", () => {
    const same = clipPeriod("2026-11-17T10:00:00", "2026-11-17T10:05:00");
    const cross = clipPeriod("2026-11-17T23:58:00", "2026-11-18T00:03:00");
    expect(same.split(" to ")[1]).not.toMatch(/18|17/);
    expect(cross.split(" to ")[1]).toMatch(/18/);
  });

  it("flags a finished clip with gaps", () => {
    expect(hasGaps({ state: "done", message: "2 gap(s) in the video, 3.0 s missing in total" })).toBe(true);
    expect(hasGaps({ state: "done", message: "" })).toBe(false);
    expect(hasGaps({ state: "failed", message: "1 gap(s)" })).toBe(false);
  });
});
