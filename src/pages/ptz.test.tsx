// @vitest-environment jsdom
// PTZ page: a held button keeps the camera moving by repeating the move,
// and every way of letting go sends stop after the last move (FE-03).

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("../modules/video/VideoTile", () => ({ VideoTile: () => null }));

import { useApp } from "../services/store";
import { PtzPage } from "./Ptz";

let log: string[];
let stops: unknown[];
/** The error code every move (and, for "device_auth", every stop) fails with; "" for none. */
let failMoves: "" | "device" | "device_auth";
let slowMoves: boolean;

beforeEach(() => {
  vi.useFakeTimers();
  log = [];
  stops = [];
  failMoves = "";
  slowMoves = false;
  invoke.mockReset();
  invoke.mockImplementation((cmd: string, args: { channelId?: number }) => {
    switch (cmd) {
      case "camera_tree":
        return Promise.resolve({ groups: [], devices: [], channels: [5, 6].map((id) => ({ id, device_id: 1, channel_number: id, name: id === 5 ? "Gate" : "Hall", status: "online", enabled: true, ptz_capable: true, has_sub_stream: true, group_id: null })) });
      case "ptz_capabilities":
        return Promise.resolve({ pan_tilt: true, zoom: true, presets: false, focus: false });
      case "ptz_move":
        log.push("move");
        if (slowMoves) return new Promise<void>((r) => setTimeout(r, 3000));
        if (failMoves === "device_auth") return Promise.reject({ code: "device_auth", message: "device rejected the credentials" });
        return failMoves ? Promise.reject({ code: "device", message: "camera refused" }) : Promise.resolve();
      case "ptz_stop":
        log.push("stop");
        stops.push(args.channelId);
        if (failMoves === "device_auth") return Promise.reject({ code: "device_auth", message: "device rejected the credentials" });
        return Promise.resolve();
      default:
        return new Promise(() => undefined);
    }
  });
  useApp.setState({ focusChannel: 5, toasts: [] } as never);
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

async function open() {
  render(<PtzPage paused={false} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });
  return screen.getByRole("button", { name: "Up" });
}

// A real press fires both pointerdown and mousedown.
function press(el: HTMLElement) {
  fireEvent.pointerDown(el, { button: 0 });
  fireEvent.mouseDown(el, { button: 0 });
}

describe("PTZ hold", () => {
  it("held_button_renews_move_every_second", async () => {
    const up = await open();
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(log).toEqual(["move"]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(log).toEqual(["move", "move"]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(log).toEqual(["move", "move", "move"]);
    fireEvent.pointerUp(window);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(log).toEqual(["move", "move", "move", "stop"]);
  });

  it("release_and_blur_send_stop", async () => {
    const up = await open();
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.mouseUp(window);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(log).toEqual(["move", "stop"]);
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.blur(window);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    expect(log).toEqual(["move", "stop", "move", "stop"]);
  });

  it("a failing held move reports one error, not one per second", async () => {
    failMoves = "device";
    const up = await open();
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    fireEvent.pointerUp(window);
    // Not a password refusal: the held move keeps being tried.
    expect(log.filter((l) => l === "move").length).toBeGreaterThanOrEqual(3);
    expect(useApp.getState().toasts.filter((t) => t.kind === "error").length).toBe(1);
  });

  it("a refused password ends the press: one move, no renewals, one error", async () => {
    // Recorders lock the account after a few failed logins.
    failMoves = "device_auth";
    const up = await open();
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(log).toEqual(["move"]);
    fireEvent.pointerUp(window);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(log.filter((l) => l === "move")).toEqual(["move"]);
    expect(useApp.getState().toasts.filter((t) => t.kind === "error").length).toBe(1);
  });

  it("Stop button stops the selected camera and the last-moved one", async () => {
    const up = await open();
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.pointerUp(window);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    stops.length = 0;
    fireEvent.change(screen.getByLabelText("Camera"), { target: { value: "6" } });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(stops).toEqual([6, 5]);
  });

  it("a slow move is not queued behind by renewals; stop follows the one in flight", async () => {
    slowMoves = true;
    const up = await open();
    press(up);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(log).toEqual(["move", "move"]);
    fireEvent.pointerUp(window);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(500);
    });
    expect(log).toEqual(["move", "move"]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(700);
    });
    expect(log).toEqual(["move", "move", "stop"]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(log).toEqual(["move", "move", "stop"]);
  });
});
