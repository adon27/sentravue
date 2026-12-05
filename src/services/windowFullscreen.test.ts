import { beforeEach, describe, expect, it, vi } from "vitest";

const win = { full: true };
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    isFullscreen: () => Promise.resolve(win.full),
    setFullscreen: (on: boolean) => {
      win.full = on;
      return Promise.resolve();
    },
  }),
}));

import { toggleWindowFullscreen, windowFullscreen } from "./windowFullscreen";

describe("window full screen", () => {
  beforeEach(() => {
    win.full = true;
  });

  it("stays full screen after leaving a video view, and F11 changes what it returns to", async () => {
    await windowFullscreen(true);
    await windowFullscreen(false);
    expect(win.full).toBe(true);

    await toggleWindowFullscreen();
    expect(win.full).toBe(false);
    await windowFullscreen(true);
    await windowFullscreen(false);
    expect(win.full).toBe(false);

    await toggleWindowFullscreen();
    expect(win.full).toBe(true);
  });
});
