// @vitest-environment jsdom
// Live View page behaviour from the usability audit: stopping a scheduled
// tour, taking the grid over from a tour, shrinking the grid with Undo, and
// asking before a saved view is replaced. Backend replies are test fixtures.

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));
vi.mock("../../modules/video/pool", () => ({
  playerPool: { open: () => 1, close: () => undefined, resize: () => undefined, snapshot: () => Promise.resolve(null) },
}));

import { LiveViewPage } from "../LiveView";
import { useApp } from "../../services/store";
import { resetLivePrefsCache } from "../../services/livePrefs";

const pending = () => new Promise(() => undefined);
const tree = {
  groups: [],
  devices: [{ id: 1, name: "NVR", kind: "nvr", group_id: null, status: "online", enabled: true }],
  channels: [1, 2, 3, 4].map((n) => ({ id: n, device_id: 1, channel_number: n, name: `Cam ${n}`, status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null })),
};
const nightTour = {
  id: "t1",
  name: "Night",
  size: 1,
  windows: [{ entries: [{ channel: 3, stay: 10 }] }],
  schedule: { enabled: true, days: [], start: "20:00", end: "06:00" },
};
const savedView = { id: 9, name: "Gate", rows: 2, cols: 2, tiles: [1, 2, 3, 4].map((c, i) => ({ index: i, channel_id: c })), is_shared: false, is_favorite: false, sort_order: 0 };

function backend(prefs: object, layouts: unknown[] = []) {
  invoke.mockImplementation((cmd: string) => {
    if (cmd === "get_preference") return Promise.resolve(JSON.stringify(prefs));
    if (cmd === "set_preference") return Promise.resolve(null);
    if (cmd === "camera_tree") return Promise.resolve(tree);
    if (cmd === "list_layouts") return Promise.resolve(layouts);
    if (cmd === "save_layout") return Promise.resolve(9);
    return pending();
  });
}

async function flush(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

const press = (key: string) => fireEvent.keyDown(document.body, { key });
const toasts = () => useApp.getState().toasts;

beforeEach(() => {
  vi.useFakeTimers();
  resetLivePrefsCache();
  invoke.mockReset();
  useApp.setState({
    phase: "ready",
    toasts: [],
    focusChannel: null,
    settings: {},
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Administrator", is_admin: true, permissions: [], must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
  (HTMLCanvasElement.prototype as unknown as { transferControlToOffscreen: () => unknown }).transferControlToOffscreen = () => ({});
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("scheduled tour", () => {
  it("stays stopped after Stop, and runs again at its next scheduled time", async () => {
    vi.setSystemTime(new Date(2026, 10, 17, 21, 0));
    backend({ rows: 2, cols: 2, tiles: [1, 2, null, null], layoutId: null, tours: [nightTour] });
    render(<LiveViewPage paused={false} />);
    await flush(100);
    expect(screen.getByRole("button", { name: "Stop scheduled tour" })).toBeTruthy();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Stop scheduled tour" }));
    });
    await flush(16_000);
    await flush(16_000);
    expect(screen.queryByRole("button", { name: "Stop scheduled tour" })).toBeNull();
    // The screen from before the tour is back.
    expect(screen.getByRole("group", { name: /^Tile 1: Cam 1/ })).toBeTruthy();

    // Its run ends at 06:00 ...
    vi.setSystemTime(new Date(2026, 10, 18, 7, 0));
    await flush(16_000);
    expect(screen.queryByRole("button", { name: "Stop scheduled tour" })).toBeNull();
    // ... and it starts again that evening.
    vi.setSystemTime(new Date(2026, 10, 18, 20, 30));
    await flush(16_000);
    expect(screen.getByRole("button", { name: "Stop scheduled tour" })).toBeTruthy();
  });

  it("stops when the operator changes the grid, and does not come back", async () => {
    vi.setSystemTime(new Date(2026, 10, 17, 21, 0));
    backend({ rows: 2, cols: 2, tiles: [1, 2, null, null], layoutId: null, tours: [nightTour] });
    render(<LiveViewPage paused={false} />);
    await flush(100);
    expect(screen.getByRole("button", { name: "Stop scheduled tour" })).toBeTruthy();

    await act(async () => {
      press("2"); // 2x2 grid
    });
    expect(toasts().some((t) => t.text === "Tour stopped")).toBe(true);
    await flush(16_000);
    await flush(16_000);
    expect(screen.queryByRole("button", { name: "Stop scheduled tour" })).toBeNull();
    // The grid the operator chose stays: the tour's camera, now in a 2x2 grid.
    expect(screen.getAllByRole("group", { name: /^Tile \d+:/ })).toHaveLength(4);
    expect(screen.getByRole("group", { name: /^Tile 1: Cam 3/ })).toBeTruthy();
  });
});

describe("grid size", () => {
  it("keeps cameras hidden by a smaller grid, brings them back, and offers Undo", async () => {
    backend({ rows: 2, cols: 2, tiles: [1, 2, 3, 4], layoutId: null });
    render(<LiveViewPage paused={false} />);
    await flush(100);
    await act(async () => {
      press("1"); // 1x1
    });
    expect(screen.getAllByRole("group", { name: /^Tile \d+:/ })).toHaveLength(1);
    const hidden = toasts().find((t) => /3 cameras hidden/.test(t.text));
    expect(hidden?.action?.label).toBe("Undo");

    await act(async () => {
      press("2"); // back to 2x2
    });
    for (const n of [1, 2, 3, 4]) expect(screen.getByRole("group", { name: new RegExp(`^Tile ${n}: Cam ${n}`) })).toBeTruthy();

    // Undo goes back to the grid before the shrink.
    await act(async () => {
      press("1");
    });
    await act(async () => {
      toasts().filter((t) => t.action?.label === "Undo").at(-1)!.action!.run();
    });
    expect(screen.getAllByRole("group", { name: /^Tile \d+:/ })).toHaveLength(4);
  });
});

describe("saved views", () => {
  it("marks unsaved changes and asks before replacing the saved view", async () => {
    backend({ rows: 2, cols: 2, tiles: [1, 2, 3, 4], layoutId: 9 }, [savedView]);
    render(<LiveViewPage paused={false} />);
    await flush(100);
    expect(screen.getByRole("option", { name: "Gate" })).toBeTruthy();

    await act(async () => {
      fireEvent.click(screen.getByRole("group", { name: /^Tile 4:/ }));
    });
    await act(async () => {
      press("Delete");
    });
    expect(screen.getByRole("option", { name: "Gate •" })).toBeTruthy();
    expect(toasts().some((t) => /Cam 4 removed/.test(t.text) && t.action?.label === "Undo")).toBe(true);

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /Save view "Gate"/ }));
    });
    expect(screen.getByText(/Replace saved view "Gate"/)).toBeTruthy();
    expect(invoke.mock.calls.some((c) => c[0] === "save_layout")).toBe(false);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Replace" }));
    });
    expect(invoke.mock.calls.some((c) => c[0] === "save_layout")).toBe(true);
  });
});
