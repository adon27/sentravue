// @vitest-environment jsdom
// Regression tests for the video-engine findings of the audit
// (docs/audit/DEFECT-REGISTER.md): FE-06, VID-04, VID-07, VID-10, VID-11.

import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createRef } from "react";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));

// A stand-in decoder pool for the page-level tests (VID-04, VID-07).
const fakePool = { handlers: [] as Array<(m: unknown) => void>, closed: [] as number[] };
vi.mock("./modules/video/pool", async (orig) => {
  const real = await orig<typeof import("./modules/video/pool")>();
  return {
    ...real,
    playerPool: {
      open: (_u: string, _c: unknown, _h: string, handler: (m: unknown) => void) => {
        fakePool.handlers.push(handler);
        return fakePool.handlers.length;
      },
      close: (id: number) => fakePool.closed.push(id),
      resize: () => undefined,
      snapshot: () => Promise.resolve(null),
    },
  };
});

import { PlayerPool, SILENT_LIMIT_MS } from "./modules/video/pool";
import { Player } from "./modules/video/player.worker";
import { RecorderPlayer, type RecorderPlayerHandle } from "./pages/playback/RecorderPlayer";
import { LiveViewPage } from "./pages/LiveView";
import { useApp } from "./services/store";
import { resetLivePrefsCache } from "./services/livePrefs";

const pending = () => new Promise(() => undefined);

beforeEach(() => {
  fakePool.handlers = [];
  fakePool.closed = [];
  resetLivePrefsCache();
  invoke.mockReset();
  invoke.mockImplementation(() => pending());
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
  vi.unstubAllGlobals();
});

// ---- FE-06: worker crash detection ------------------------------------------

class FakeWorker {
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onerror: ((ev: ErrorEvent) => void) | null = null;
  onmessageerror: (() => void) | null = null;
  sent: unknown[] = [];
  terminated = false;
  postMessage(m: unknown) {
    this.sent.push(m);
  }
  terminate() {
    this.terminated = true;
  }
}

describe("FE-06 a crashed video worker is replaced and its tiles reconnect", () => {
  it("tells each stream on a worker that throws that it closed, and starts a new worker", () => {
    const made: FakeWorker[] = [];
    const pool = new PlayerPool(() => {
      const w = new FakeWorker();
      made.push(w);
      return w as unknown as Worker;
    });
    const got: unknown[] = [];
    const id = pool.open("ws://x", {} as OffscreenCanvas, "prefer-hardware", (m) => got.push(m));
    const index = made.findIndex((w) => w.sent.some((m) => (m as { type: string }).type === "open"));
    const before = made.length;
    made[index].onerror!({ preventDefault: () => undefined } as unknown as ErrorEvent);
    expect(made[index].terminated).toBe(true);
    expect(made.length).toBe(before + 1);
    expect(got).toEqual([{ type: "closed", id, reason: "The video decoder stopped unexpectedly; reconnecting." }]);
    expect(pool.activeStreams()).toBe(0);
    pool.dispose();
  });

  it("replaces a busy worker that stops answering pings", () => {
    const made: FakeWorker[] = [];
    const pool = new PlayerPool(() => {
      const w = new FakeWorker();
      made.push(w);
      return w as unknown as Worker;
    });
    const got: unknown[] = [];
    pool.open("ws://x", {} as OffscreenCanvas, "prefer-hardware", (m) => got.push(m));
    const busy = made.find((w) => w.sent.length > 0)!;
    pool.checkHealth(Date.now() + 1000);
    expect(busy.sent.some((m) => (m as { type: string }).type === "ping")).toBe(true);
    pool.checkHealth(Date.now() + SILENT_LIMIT_MS + 1000);
    expect(busy.terminated).toBe(true);
    expect(got).toHaveLength(1);
    pool.dispose();
  });
});

// ---- worker player: VID-04, VID-10, VID-11 -----------------------------------

class FakeSocket {
  static last: FakeSocket;
  binaryType = "";
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { reason: string; code: number }) => void) | null = null;
  onerror: (() => void) | null = null;
  constructor() {
    FakeSocket.last = this;
  }
  close() {}
}

function makePlayer() {
  vi.stubGlobal("WebSocket", FakeSocket);
  const posted: Array<Record<string, unknown>> = [];
  vi.spyOn(self, "postMessage").mockImplementation(((m: Record<string, unknown>) => posted.push(m)) as typeof self.postMessage);
  const drawn: number[][] = [];
  const canvas = { width: 0, height: 0, getContext: () => ({ drawImage: (_i: unknown, x: number, y: number, w: number, h: number) => drawn.push([x, y, w, h]) }) };
  const player = new Player(1, "ws://x", canvas as unknown as OffscreenCanvas, "prefer-hardware");
  return { player, posted, canvas, drawn };
}

const frame = (w: number, h: number, pts: number) => ({ displayWidth: w, displayHeight: h, timestamp: pts, close: () => undefined });

describe("worker player", () => {
  // Decoded pictures are drawn when due (the pacer), on the next screen tick.
  const show = (player: ReturnType<typeof makePlayer>["player"], f: unknown) => {
    (player as unknown as { render: (f: unknown) => void }).render(f);
    player.tick(performance.now() + 10_000);
  };

  it("VID-11: draws at the tile's size, never above the picture's own size", () => {
    const { player, canvas, drawn } = makePlayer();
    show(player, frame(1920, 1080, 0));
    expect([canvas.width, canvas.height]).toEqual([1920, 1080]); // tile size not known yet
    player.setTarget(640, 480);
    show(player, frame(1920, 1080, 40_000));
    expect([canvas.width, canvas.height]).toEqual([640, 360]);
    expect(drawn.at(-1)).toEqual([0, 0, 640, 360]);
    player.setTarget(4000, 3000);
    show(player, frame(1920, 1080, 80_000));
    expect([canvas.width, canvas.height]).toEqual([1920, 1080]);
    player.close();
  });

  it("VID-04: reports the frame time of the picture shown, at most four times a second", () => {
    const { player, posted } = makePlayer();
    const r = (f: unknown) => show(player, f);
    r(frame(640, 480, 1_000_000));
    r(frame(640, 480, 1_040_000)); // within 250 ms: not reported
    const frames = posted.filter((m) => m.type === "frame");
    expect(frames).toEqual([{ type: "frame", id: 1, pts: 1_000_000 }]);
    player.close();
  });

  it("VID-10: keeps the server's reason (viewer limit) when the connection then closes", () => {
    const { player, posted } = makePlayer();
    // As the media server sends it (stream/server.rs): a state message, then a close with no reason.
    FakeSocket.last.onmessage!({ data: JSON.stringify({ type: "state", state: "error", message: "The viewer limit (64) has been reached." }) });
    FakeSocket.last.onclose!({ reason: "", code: 1006 });
    expect(posted.filter((m) => m.type === "closed")).toEqual([{ type: "closed", id: 1, reason: "The viewer limit (64) has been reached." }]);
    player.close();
  });
});

// ---- VID-04 in the recorder player -------------------------------------------

describe("VID-04 recorder playback position follows frame times", () => {
  it("moves the position by the frames' media time, not by the clock", async () => {
    invoke.mockImplementation((cmd: string) =>
      cmd === "open_device_playback" ? Promise.resolve({ url: "ws://x", channel_id: 1, profile: "main", playback_id: 1, start: "", end: "", clock_skew_secs: 0 }) : pending(),
    );
    const ref = createRef<RecorderPlayerHandle>();
    const positions: Array<number | null> = [];
    render(<RecorderPlayer ref={ref} channelId={1} profile="main" onState={() => undefined} onPosition={(p) => positions.push(p)} />);
    const start = new Date(2026, 10, 16, 9, 0, 0).getTime();
    await act(async () => {
      ref.current!.play(start, 4);
    });
    await waitFor(() => expect(fakePool.handlers.length).toBe(1));
    const h = fakePool.handlers[0];
    act(() => {
      h({ type: "state", id: 1, state: "live", message: "" });
      h({ type: "frame", id: 1, pts: 5_000_000 });
      h({ type: "frame", id: 1, pts: 25_000_000 }); // 20 s of recording later
    });
    expect(positions.at(-1)).toBe(start + 20_000);
  });
});

// ---- D-30: a recorder that refuses a camera's playback (404) ------------------

describe("D-30 a refused playback says so instead of opening forever", () => {
  it("shows the refusal on a 404 while opening, and the reason on other retries", async () => {
    invoke.mockImplementation((cmd: string) =>
      cmd === "open_device_playback" ? Promise.resolve({ url: "ws://x", channel_id: 1, profile: "main", playback_id: 1, start: "", end: "", clock_skew_secs: 0 }) : pending(),
    );
    const ref = createRef<RecorderPlayerHandle>();
    const states: string[] = [];
    render(<RecorderPlayer ref={ref} channelId={1} profile="main" onState={(s) => states.push(s)} onPosition={() => undefined} />);
    await act(async () => {
      ref.current!.play(new Date(2026, 10, 20, 2, 58, 54).getTime());
    });
    await waitFor(() => expect(fakePool.handlers.length).toBe(1));
    const h = fakePool.handlers[0];
    act(() => h({ type: "state", id: 1, state: "reconnecting", message: "timed out while connecting" }));
    expect(screen.getByText(/Still trying: timed out while connecting/)).toBeTruthy();
    act(() => h({ type: "state", id: 1, state: "reconnecting", message: "no video from this camera: on a recorder, the camera is disconnected from it or this stream is turned off (404)" }));
    expect(states.at(-1)).toBe("error");
    expect(screen.queryByText(/Opening the recorder's playback/)).toBeNull();
    expect(screen.getByText(/refuses to stream this camera's recordings/)).toBeTruthy();
    expect(fakePool.closed.length).toBe(1);
  });
});

// ---- D-04: a new camera starts stopped -----------------------------------------

describe("D-04 switching camera does not keep the previous camera's playing state", () => {
  it("reports idle and no position when it appears and when the camera changes", async () => {
    invoke.mockImplementation(() => pending());
    const states: string[] = [];
    const positions: Array<number | null> = [];
    const { rerender } = render(<RecorderPlayer channelId={1} profile="main" onState={(s) => states.push(s)} onPosition={(p) => positions.push(p)} />);
    expect(states.at(-1)).toBe("idle");
    expect(positions.at(-1)).toBeNull();
    states.length = 0;
    positions.length = 0;
    rerender(<RecorderPlayer channelId={2} profile="main" onState={(s) => states.push(s)} onPosition={(p) => positions.push(p)} />);
    expect(states.at(-1)).toBe("idle");
    expect(positions.at(-1)).toBeNull();
  });
});

// ---- VID-07: fall back to the sub stream -------------------------------------

describe("VID-07 an undecodable main stream falls back to the sub stream", () => {
  it("reopens the tile on the sub stream and says so", async () => {
    const tree = {
      groups: [],
      devices: [{ id: 1, name: "NVR", kind: "nvr", group_id: null, status: "online", enabled: true }],
      channels: [{ id: 100, device_id: 1, channel_number: 1, name: "Gate", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null }],
    };
    const opened: string[] = [];
    invoke.mockImplementation((cmd: string, args: { profile?: string }) => {
      if (cmd === "get_preference") return Promise.resolve(JSON.stringify({ rows: 1, cols: 1, tiles: [100], layoutId: null }));
      if (cmd === "camera_tree") return Promise.resolve(tree);
      if (cmd === "list_layouts") return Promise.resolve([]);
      if (cmd === "open_stream") {
        opened.push(String(args.profile));
        return Promise.resolve({ url: "ws://x", channel_id: 100, profile: args.profile });
      }
      return pending();
    });
    await act(async () => {
      render(<LiveViewPage paused={false} />);
    });
    await waitFor(() => expect(opened).toEqual(["main"]));
    await waitFor(() => expect(fakePool.handlers.length).toBe(1));
    act(() => fakePool.handlers[0]({ type: "state", id: 1, state: "unsupported", message: "H.265 cannot be decoded on this computer." }));
    await waitFor(() => expect(opened).toEqual(["main", "sub"]));
    expect(useApp.getState().toasts.some((t) => /sub stream is shown/.test(t.text))).toBe(true);
  });
});
