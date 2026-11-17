// @vitest-environment jsdom
// Regression tests for the front-end findings of the audit
// (docs/audit/DEFECT-REGISTER.md): FE-01 to FE-05, FE-07 to FE-10.
// Backend responses are mocked fixtures.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
let eventHandler: ((e: { payload: unknown }) => void) | null = null;
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((_name: string, cb: (e: { payload: unknown }) => void) => {
    eventHandler = cb;
    return Promise.resolve(() => undefined);
  }),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));

// FE-01: a page that throws while rendering.
const boom = { on: false };
vi.mock("./pages/Dashboard", () => ({
  DashboardPage: () => {
    if (boom.on) throw new Error("unexpected null in dashboard data");
    return <div>Home page</div>;
  },
}));

// FE-04: a stand-in for the MSE recording player (jsdom has no MediaSource).
vi.mock("./modules/playback/player", () => {
  class PlaybackError extends Error {}
  class RecordingPlayer {
    rec: unknown = null;
    constructor() {}
    get recording() {
      return this.rec;
    }
    async load(rec: unknown) {
      this.rec = rec;
      return { fps: 25 };
    }
    async seek() {}
    destroy() {}
  }
  return { RecordingPlayer, PlaybackError };
});

// FE-07: a stand-in decoder pool that records open / close.
const pool = { opened: [] as Array<(m: unknown) => void>, closed: [] as number[] };
vi.mock("./modules/video/pool", () => ({
  playerPool: {
    open: (_url: string, _canvas: unknown, _hw: string, handler: (m: unknown) => void) => {
      pool.opened.push(handler);
      return pool.opened.length;
    },
    close: (id: number) => pool.closed.push(id),
    resize: () => undefined,
    snapshot: () => Promise.resolve(null),
  },
}));

import { useApp } from "./services/store";
import { loadLivePrefs, patchLivePrefs, resetLivePrefsCache } from "./services/livePrefs";
import { hotkeyBlocked } from "./hooks";
import { Shell } from "./components/Shell";
import { PtzPage } from "./pages/Ptz";
import { PlaybackPage } from "./pages/Playback";
import { ChangePasswordDialog } from "./pages/Auth";
import { LiveViewPage } from "./pages/LiveView";
import { RecorderPlayer, type RecorderPlayerHandle } from "./pages/playback/RecorderPlayer";
import { createRef } from "react";

function signIn(permissions: string[] = [], is_admin = true) {
  useApp.setState({
    phase: "ready",
    page: "dashboard",
    toasts: [],
    focusChannel: null,
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Administrator", is_admin, permissions, must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
}

const pending = () => new Promise(() => undefined);

beforeEach(() => {
  boom.on = false;
  pool.opened = [];
  pool.closed = [];
  eventHandler = null;
  resetLivePrefsCache();
  invoke.mockReset();
  invoke.mockImplementation(() => pending());
  signIn();
  (HTMLCanvasElement.prototype as unknown as { transferControlToOffscreen: () => unknown }).transferControlToOffscreen = () => ({});
  // jsdom's play() returns undefined; a real WebView returns a promise.
  HTMLMediaElement.prototype.play = () => Promise.resolve();
  HTMLMediaElement.prototype.pause = () => undefined;
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("FE-01 error boundary", () => {
  it("keeps the sidebar and offers Reload page when a page throws, and other pages still render", () => {
    boom.on = true;
    const err = vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(<Shell locked={false} />);
    expect(screen.getByRole("navigation", { name: "Main" })).toBeTruthy();
    expect(screen.getByText("This page failed to display")).toBeTruthy();
    expect(screen.getByText("unexpected null in dashboard data")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reload page" })).toBeTruthy();
    // Another page renders normally.
    fireEvent.click(within(screen.getByRole("navigation", { name: "Main" })).getByRole("button", { name: "Logs" }));
    expect(screen.queryByText("This page failed to display")).toBeNull();
    // Reload page recovers once the cause is gone.
    fireEvent.click(within(screen.getByRole("navigation", { name: "Main" })).getByRole("button", { name: "Home" }));
    boom.on = false;
    fireEvent.click(screen.getByRole("button", { name: "Reload page" }));
    expect(screen.getByText("Home page")).toBeTruthy();
    err.mockRestore();
  }, 20_000);
});

describe("FE-02 live preferences", () => {
  it("does not cache a failed load and refuses to save over unread preferences", async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((cmd: string) => (cmd === "get_preference" ? Promise.reject({ code: "io", message: "database busy" }) : Promise.resolve(null)));
    await expect(loadLivePrefs()).rejects.toMatchObject({ message: "database busy" });
    await expect(patchLivePrefs({ rows: 2 })).rejects.toThrow(/not been loaded/);
    await vi.advanceTimersByTimeAsync(1000);
    expect(invoke.mock.calls.some((c) => c[0] === "set_preference")).toBe(false);
    // The failure was not cached: a later load succeeds.
    invoke.mockImplementation((cmd: string) => (cmd === "get_preference" ? Promise.resolve(JSON.stringify({ rows: 3, cols: 3, tiles: [] })) : Promise.resolve(null)));
    await expect(loadLivePrefs()).resolves.toMatchObject({ rows: 3 });
  });

  it("Live View never saves the default grid when the stored layout could not be read", async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((cmd: string) => (cmd === "get_preference" ? Promise.reject({ code: "io", message: "database busy" }) : pending()));
    await act(async () => {
      render(<LiveViewPage paused={false} />);
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(800);
    });
    expect(invoke.mock.calls.some((c) => c[0] === "set_preference")).toBe(false);
    expect(screen.getByText(/could not be loaded, so changes here are not being saved/)).toBeTruthy();
  });

  it("reports a failed save instead of 'saved'", async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((cmd: string) => (cmd === "get_preference" ? Promise.resolve(null) : cmd === "set_preference" ? Promise.reject({ code: "io", message: "disk full" }) : pending()));
    await loadLivePrefs();
    const saved = patchLivePrefs({ cameraList: { mode: "place", label: "both" } });
    const outcome = saved.then(
      () => "saved",
      (e: { message: string }) => e.message,
    );
    await vi.advanceTimersByTimeAsync(600);
    expect(await outcome).toBe("disk full");
  });
});

describe("FE-03 PTZ", () => {
  const tree = {
    groups: [],
    devices: [{ id: 1, name: "NVR", kind: "nvr", group_id: null, status: "online", enabled: true }],
    channels: [{ id: 7, device_id: 1, channel_number: 1, name: "Gate PTZ", status: "online", enabled: true, ptz_capable: true, has_sub_stream: true, group_id: null }],
  };

  it("sends Stop only after the Move has been answered", async () => {
    const order: string[] = [];
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "camera_tree") return Promise.resolve(tree);
      if (cmd === "ptz_capabilities") return Promise.resolve({ pan_tilt: true, zoom: true, presets: false, focus: false });
      if (cmd === "ptz_move") return new Promise((r) => setTimeout(() => (order.push("move done"), r(null)), 200));
      if (cmd === "ptz_stop") return order.push("stop sent"), Promise.resolve(null);
      return pending();
    });
    useApp.setState({ focusChannel: 7 });
    await act(async () => {
      render(<PtzPage paused={false} />);
    });
    const up = await screen.findByRole("button", { name: "Up" });
    fireEvent.mouseDown(up);
    fireEvent.mouseUp(window);
    await waitFor(() => expect(order).toEqual(["move done", "stop sent"]), { timeout: 2000 });
  });

  it("FE-08: shows the real error instead of 'No PTZ cameras'", async () => {
    invoke.mockImplementation((cmd: string) => (cmd === "camera_tree" ? Promise.reject({ code: "forbidden", message: "live view permission required" }) : pending()));
    await act(async () => {
      render(<PtzPage paused={false} />);
    });
    expect(await screen.findByText(/live view permission required/)).toBeTruthy();
    expect(screen.queryByText("No PTZ cameras available")).toBeNull();
  });
});

describe("FE-04 playback reselects a reloaded recording", () => {
  it("shows the position after replaying the same recording following a new search", async () => {
    const day = new Date();
    const start = new Date(day.getFullYear(), day.getMonth(), day.getDate(), 1).toISOString();
    const end = new Date(day.getFullYear(), day.getMonth(), day.getDate(), 2).toISOString();
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "recording_channels") return Promise.resolve([{ id: 100, name: "Gate", device_name: "NVR", enabled: true, has_sub_stream: true }]);
      if (cmd === "camera_tree") return Promise.resolve(null);
      if (cmd === "get_preference") return Promise.resolve(null);
      if (cmd === "search_recordings") return Promise.resolve([{ id: 5, channel_id: 100, channel_name: "Gate", started_at: start, ended_at: end, trigger: "manual", codec: "h264", size_bytes: 1, frame_count: 1, status: "complete" }]);
      if (cmd === "list_device_exports") return Promise.resolve([]);
      return pending();
    });
    signIn(["playback.view"], false);
    await act(async () => {
      useApp.setState({ focusChannel: 100 });
      render(<PlaybackPage />);
    });
    fireEvent.change(screen.getByLabelText("Source"), { target: { value: "local" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    await screen.findByText("1 recording(s) on this day");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Play (Space)" }));
    });
    // A new search resets the selection; play the same recording again.
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    await screen.findByText("1 recording(s) on this day");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Play (Space)" }));
    });
    expect(screen.queryByText("--:--:--")).toBeNull();
  }, 20_000);
});

describe("FE-05 page shortcuts", () => {
  const key = (target: Element, k: string, init: KeyboardEventInit = {}) => {
    const e = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...init });
    Object.defineProperty(e, "target", { value: target });
    return e;
  };
  it("leave Enter and Space to a focused button but keep letter shortcuts", () => {
    const b = document.createElement("button");
    document.body.appendChild(b);
    expect(hotkeyBlocked(key(b, "Enter"))).toBe(true);
    expect(hotkeyBlocked(key(b, " "))).toBe(true);
    expect(hotkeyBlocked(key(b, "f"))).toBe(false);
    b.remove();
  });
  it("leave arrow keys to lists and tabs, and ignore keys already handled", () => {
    const item = document.createElement("div");
    item.setAttribute("role", "treeitem");
    document.body.appendChild(item);
    expect(hotkeyBlocked(key(item, "ArrowDown"))).toBe(true);
    const handled = key(document.body, "Delete");
    handled.preventDefault();
    expect(hotkeyBlocked(handled)).toBe(true);
    item.remove();
  });
  it("do nothing behind the lock screen", () => {
    useApp.setState({ phase: "locked" });
    expect(hotkeyBlocked(key(document.body, "Delete"))).toBe(true);
    useApp.setState({ phase: "ready" });
    expect(hotkeyBlocked(key(document.body, "Delete"))).toBe(false);
  });
});

describe("FE-07 recorder playback releases the decoder", () => {
  it("closes the stream when the connection ends", async () => {
    invoke.mockImplementation((cmd: string) =>
      cmd === "open_device_playback" ? Promise.resolve({ url: "ws://127.0.0.1:1/x", channel_id: 1, profile: "main", playback_id: 1, start: "", end: "", clock_skew_secs: 0 }) : pending(),
    );
    const ref = createRef<RecorderPlayerHandle>();
    const states: string[] = [];
    render(<RecorderPlayer ref={ref} channelId={1} profile="main" onState={(s) => states.push(s)} onPosition={() => undefined} />);
    await act(async () => {
      ref.current!.play(Date.now());
    });
    await waitFor(() => expect(pool.opened.length).toBe(1));
    act(() => pool.opened[0]({ type: "closed", reason: "session locked" }));
    expect(pool.closed).toEqual([1]);
    expect(states).toContain("ended");
    expect(screen.getByText("session locked")).toBeTruthy();
  });
});

describe("FE-09 forced password change", () => {
  it("has no dead Close button and offers Sign out", () => {
    const onClose = vi.fn();
    render(<ChangePasswordDialog forced onClose={onClose} />);
    expect(screen.queryByRole("button", { name: "Close" })).toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.getByRole("dialog", { name: "Change password" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
  });
});

describe("FE-10 critical alerts stay", () => {
  it("keeps a critical-event snackbar until it is dismissed", async () => {
    vi.useFakeTimers();
    render(<Shell locked={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(eventHandler).not.toBeNull();
    act(() => eventHandler!({ payload: { id: 1, occurred_at: "", kind: "device_offline", severity: "critical", source: "", device_id: 1, channel_id: null, message: "Gate XVR is offline", details: "", acknowledged_by: null, acknowledged_at: null, device_name: "Gate XVR", channel_name: null } }));
    act(() => useApp.getState().toast("success", "Something routine"));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(screen.getByText("Gate XVR: Gate XVR is offline")).toBeTruthy();
    expect(screen.queryByText("Something routine")).toBeNull();
    fireEvent.click(screen.getAllByRole("button", { name: "Dismiss" })[0]);
    expect(screen.queryByText("Gate XVR: Gate XVR is offline")).toBeNull();
  });
});
