// @vitest-environment jsdom
// Live status (vms://status), session-ended media stop, and the backend's
// password_change_required lock.

import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const handlers = new Map<string, (e: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, cb: (e: { payload: unknown }) => void) => {
    // Every listener of an event gets it, as in Tauri.
    const prev = handlers.get(name);
    handlers.set(name, prev ? (e) => (prev(e), cb(e)) : cb);
    return Promise.resolve(() => undefined);
  }),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));

const pool = { handlers: [] as Array<(m: unknown) => void>, closed: [] as number[] };
vi.mock("./modules/video/pool", () => ({
  playerPool: {
    open: (_u: string, _c: unknown, _h: string, handler: (m: unknown) => void) => {
      pool.handlers.push(handler);
      return pool.handlers.length;
    },
    close: (id: number) => pool.closed.push(id),
    resize: () => undefined,
    snapshot: () => Promise.resolve(null),
  },
}));

import { applyDeviceStatus, statusChangeText, type StatusChange } from "./services/liveStatus";
import { eventKindLabel, RECORDER_ALARM_KINDS } from "./services/format";
import type { Device } from "./services/api";
import { api } from "./services/api";
import { attempt, useApp } from "./services/store";
import { VideoTile } from "./modules/video/VideoTile";
import { DashboardPage } from "./pages/Dashboard";
import { Shell } from "./components/Shell";
import { RecorderPlayer, type RecorderPlayerHandle } from "./pages/playback/RecorderPlayer";
import { createRef } from "react";

const pending = () => new Promise(() => undefined);

beforeEach(() => {
  handlers.clear();
  pool.handlers = [];
  pool.closed = [];
  invoke.mockReset();
  invoke.mockImplementation(() => pending());
  useApp.setState({
    phase: "ready",
    page: "dashboard",
    toasts: [],
    focusChannel: null,
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Administrator", is_admin: true, permissions: [], must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
  (HTMLCanvasElement.prototype as unknown as { transferControlToOffscreen: () => unknown }).transferControlToOffscreen = () => ({});
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const change = (over: Partial<StatusChange>): StatusChange => ({ kind: "device", id: 1, device_id: 1, status: "offline", detail: "No answer on port 37777", at: "2026-11-16T10:42:00Z", ...over });
const device = (id: number, status: string): Device => ({ id, name: `NVR ${id}`, status, status_detail: "", last_seen_at: null, enabled: true }) as unknown as Device;

describe("live status", () => {
  it("patches only the device the change is about", () => {
    const out = applyDeviceStatus([device(1, "online"), device(2, "online")], change({}));
    expect(out[0]).toMatchObject({ status: "offline", status_detail: "No answer on port 37777" });
    expect(out[1].status).toBe("online");
    expect(applyDeviceStatus(out, change({ kind: "channel" }))).toBe(out);
    expect(applyDeviceStatus(out, change({ status: "online", detail: "" }))[0]).toMatchObject({ status: "online", last_seen_at: "2026-11-16T10:42:00Z" });
  });

  it("words the last change with the reason", () => {
    expect(statusChangeText(change({}), "Block A NVR")).toMatch(/^Last change: Block A NVR is offline at .+ — No answer on port 37777\.$/);
    expect(statusChangeText(change({ status: "online", detail: "" }), "Block A NVR")).toMatch(/^Last change: Block A NVR came online at /);
  });

  // A backend whose recorder and camera states the test changes alongside the pushes.
  function homeBackend() {
    const state = { devices: [{ ...device(1, "online"), name: "Block A NVR" }], channels: [{ id: 100, device_id: 1, channel_number: 1, name: "Gate", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null }], dashboardCalls: 0 };
    const summary = {
      devices: { total: 1, online: 1, offline: 0, other: 0 },
      recorders: { total: 1, online: 1, offline: 0, other: 0 },
      channels: { total: 1, online: 1, offline: 0, other: 0 },
      active_streams: 0, live_streams: 0, viewers: 0, max_viewers: 64, total_bitrate_kbps: 0, recordings_active: 0,
      storage: [],
      events: { unacknowledged: 0, unacknowledged_critical: 0, last_24h: 0 },
      recent_events: [],
      health: { uptime_secs: 60, database_ok: true, cpu_percent: 1, logical_cpus: 8, memory_total_bytes: 16e9, memory_available_bytes: 9e9, process_memory_bytes: 60e6, signed_in_users: 1, version: "0.1.0" },
    };
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "dashboard") {
        state.dashboardCalls++;
        return Promise.resolve(summary);
      }
      if (cmd === "list_devices") return Promise.resolve(state.devices.map((d) => ({ ...d })));
      if (cmd === "camera_tree") return Promise.resolve({ groups: [], devices: [], channels: state.channels.map((c) => ({ ...c })) });
      return pending();
    });
    return state;
  }
  const push = (c: Partial<StatusChange>) => handlers.get("vms://status")!({ payload: change(c) });
  const renderHome = async () => {
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    await waitFor(() => expect(handlers.has("vms://status")).toBe(true));
  };

  it("Home lists what goes offline and clears it when it comes back", async () => {
    const be = homeBackend();
    await renderHome();
    await waitFor(() => expect(screen.getByText("All online")).toBeTruthy());
    const before = be.dashboardCalls;
    be.devices[0].status = "offline";
    act(() => push({}));
    await waitFor(() => expect(screen.getByText("1 offline")).toBeTruthy());
    expect(screen.getByRole("list", { name: "Offline recorders and cameras" }).textContent).toMatch(/Block A NVR.*No answer on port 37777/);
    expect(be.dashboardCalls).toBe(before + 1); // counts refreshed at once
    be.devices[0].status = "online";
    act(() => push({ status: "online", detail: "", at: "2026-11-16T10:45:00Z" }));
    await waitFor(() => expect(screen.getByText("All online")).toBeTruthy());
    expect(screen.getByText(/Last change: Block A NVR came online/)).toBeTruthy();
  });

  it("keeps every change of a burst that arrives before one render", async () => {
    homeBackend();
    await renderHome();
    await waitFor(() => expect(screen.getByText("All online")).toBeTruthy());
    act(() => {
      push({});
      push({ kind: "channel", id: 100, detail: "No video" });
    });
    await waitFor(() => expect(screen.getByText("2 offline")).toBeTruthy());
    expect(screen.getByRole("list", { name: "Offline recorders and cameras" }).textContent).toMatch(/Block A NVR.*Gate.*No video/);
  });

  it("starts from the backend's state, cameras included (after navigating back)", async () => {
    const be = homeBackend();
    be.channels[0].status = "offline";
    await renderHome();
    await waitFor(() => expect(screen.getByText("1 offline")).toBeTruthy());
    expect(screen.getByRole("list", { name: "Offline recorders and cameras" }).textContent).toMatch(/Gate/);
  });

  it("ignores ids outside the user's lists", async () => {
    homeBackend();
    await renderHome();
    await waitFor(() => expect(screen.getByText("All online")).toBeTruthy());
    act(() => {
      push({ id: 99 });
      push({ kind: "channel", id: 999 });
    });
    expect(screen.getByText("All online")).toBeTruthy();
    expect(screen.queryByText(/Last change/)).toBeNull();
  });

  it("ignores pushes while the app is locked", async () => {
    homeBackend();
    await renderHome();
    await waitFor(() => expect(screen.getByText("All online")).toBeTruthy());
    act(() => useApp.setState({ phase: "locked" }));
    act(() => push({}));
    expect(screen.getByText("All online")).toBeTruthy();
  });

  it("does not show the panel to users without devices.view", async () => {
    homeBackend();
    useApp.setState((s) => ({ session: { ...s.session!, is_admin: false, permissions: ["live.view"] } }));
    await renderHome();
    await screen.findByText("Welcome to");
    expect(screen.queryByText("Offline now")).toBeNull();
  });
});

describe("media stopped because the session ended", () => {
  it("pauses the tile and does not reconnect", async () => {
    vi.useFakeTimers();
    let opens = 0;
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "open_stream") {
        opens++;
        return Promise.resolve({ url: "ws://x", channel_id: 1, profile: "main" });
      }
      return pending();
    });
    render(<VideoTile channelId={1} profile="main" name="Gate" active showInfo={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(pool.handlers).toHaveLength(1);
    act(() => {
      pool.handlers[0]({ type: "state", id: 1, state: "stopped", message: "session ended or locked", code: "session_ended" });
      pool.handlers[0]({ type: "closed", id: 1, reason: "session ended or locked" });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(opens).toBe(1);
  });

  it("still reconnects after an ordinary close", async () => {
    vi.useFakeTimers();
    let opens = 0;
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "open_stream") {
        opens++;
        return Promise.resolve({ url: "ws://x", channel_id: 1, profile: "main" });
      }
      return pending();
    });
    render(<VideoTile channelId={1} profile="main" name="Gate" active showInfo={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    act(() => pool.handlers[0]({ type: "closed", id: 1, reason: "channel stopped" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(opens).toBeGreaterThan(1);
  });

  const openCounting = () => {
    const counter = { opens: 0 };
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "open_stream") {
        counter.opens++;
        return Promise.resolve({ url: "ws://x", channel_id: 1, profile: "main" });
      }
      return pending();
    });
    return counter;
  };

  it("tries a stream the decoder gave up on again after a while", async () => {
    vi.useFakeTimers();
    const c = openCounting();
    render(<VideoTile channelId={1} profile="main" name="Gate" active showInfo={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    act(() => pool.handlers[0]({ type: "state", id: 1, state: "unsupported", message: "The video decoder is not producing pictures." }));
    expect(screen.getByRole("button", { name: "Retry now" })).toBeTruthy();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(31_000);
    });
    expect(c.opens).toBe(2);
  });

  it("does not reopen a stream whose pictures came back", async () => {
    vi.useFakeTimers();
    const c = openCounting();
    render(<VideoTile channelId={1} profile="main" name="Gate" active showInfo={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    act(() => {
      pool.handlers[0]({ type: "state", id: 1, state: "unsupported", message: "The video decoder is not producing pictures." });
      pool.handlers[0]({ type: "state", id: 1, state: "live", message: "" });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(c.opens).toBe(1);
  });

  it("keeps one pending retry when a close follows a decoder stall", async () => {
    vi.useFakeTimers();
    const c = openCounting();
    render(<VideoTile channelId={1} profile="main" name="Gate" active showInfo={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    act(() => {
      pool.handlers[0]({ type: "state", id: 1, state: "unsupported", message: "The video decoder is not producing pictures." });
      pool.handlers[0]({ type: "closed", id: 1, reason: "channel stopped" });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_000);
    });
    expect(c.opens).toBe(2);
    act(() => pool.handlers[1]({ type: "state", id: 2, state: "live", message: "" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(c.opens).toBe(2);
    expect(pool.closed).not.toContain(2);
  });
});

describe("backend requires a password change", () => {
  it("turns on the forced dialog, makes the rest inert, and shows no error toast", async () => {
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "list_devices") return Promise.reject({ code: "password_change_required", message: "Change your password first." });
      return pending();
    });
    render(<Shell locked={false} />);
    await act(async () => {
      await attempt(() => api.listDevices());
    });
    expect(useApp.getState().session?.must_change_password).toBe(true);
    expect(useApp.getState().toasts.filter((t) => t.kind === "error")).toHaveLength(0);
    const dialog = await screen.findByRole("dialog", { name: "Change password" });
    expect(dialog.closest("[inert]")).toBeNull();
    const app = document.querySelector("[inert]");
    expect(app).not.toBeNull();
    expect(app!.contains(screen.getByRole("navigation", { hidden: true }))).toBe(true);
  });
});

describe("recorder playback stopped because the session ended", () => {
  it("says so instead of 'end of the requested period'", async () => {
    invoke.mockImplementation((cmd: string) =>
      cmd === "open_device_playback" ? Promise.resolve({ url: "ws://x", channel_id: 1, profile: "main", playback_id: 1, start: "", end: "", clock_skew_secs: 0 }) : pending(),
    );
    const ref = createRef<RecorderPlayerHandle>();
    const states: Array<[string, string | undefined]> = [];
    render(<RecorderPlayer ref={ref} channelId={1} profile="main" onState={(st, msg) => states.push([st, msg])} onPosition={() => undefined} />);
    await act(async () => {
      ref.current!.play(Date.now() - 60_000, 1);
    });
    await waitFor(() => expect(pool.handlers.length).toBe(1));
    act(() => pool.handlers[0]({ type: "state", id: 1, state: "stopped", message: "session ended or locked", code: "session_ended" }));
    expect(states.at(-1)).toEqual(["ended", "Playback stopped: session locked or ended."]);
  });
});

describe("account locked out while changing the password", () => {
  it("goes to the sign-in screen, not the lock screen", async () => {
    invoke.mockImplementation((cmd: string) => (cmd === "change_password" ? Promise.reject({ code: "locked", message: "Too many attempts." }) : pending()));
    await expect(api.changePassword("old", "new")).rejects.toBeTruthy();
    expect(useApp.getState().phase).toBe("login");
    expect(useApp.getState().session).toBeNull();
  });

  it("other commands refused with 'locked' still show the lock screen", async () => {
    invoke.mockImplementation(() => Promise.reject({ code: "locked", message: "Session locked." }));
    await expect(api.listDevices()).rejects.toBeTruthy();
    expect(useApp.getState().phase).toBe("locked");
  });
});

describe("recorder alarms", () => {
  it("every alarm kind has a readable label", () => {
    for (const k of RECORDER_ALARM_KINDS) expect(eventKindLabel(k)).not.toBe(k);
    expect(eventKindLabel("disk_error")).toBe("Disk error");
    expect(eventKindLabel("alarm_subscription_refused")).toBe("Alarms refused by recorder");
  });

  it("a critical recorder alarm toast leads with what happened", async () => {
    render(<Shell locked={false} />);
    await waitFor(() => expect(handlers.has("vms://event")).toBe(true));
    act(() =>
      handlers.get("vms://event")!({
        payload: { id: 7, occurred_at: "", kind: "disk_error", severity: "critical", source: "device", device_id: 3, channel_id: null, message: "Recorder disk error on XVR .68", details: "{}", acknowledged_by: null, acknowledged_at: null, device_name: "XVR .68", channel_name: null },
      }),
    );
    expect(useApp.getState().toasts.some((t) => t.text === "Disk error: Recorder disk error on XVR .68")).toBe(true);
  });
});
