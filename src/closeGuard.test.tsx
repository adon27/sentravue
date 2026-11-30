// @vitest-environment jsdom
// The window's X asks before closing (live view, alarms and recordings stop).

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const handlers = new Map<string, (e: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, cb: (e: { payload: unknown }) => void) => {
    handlers.set(name, cb);
    return Promise.resolve(() => undefined);
  }),
}));

import { App } from "./App";

beforeEach(() => {
  handlers.clear();
  invoke.mockReset();
  invoke.mockImplementation(() => new Promise(() => undefined));
});
afterEach(cleanup);

describe("closing the window", () => {
  it("asks first, and Cancel keeps Sentravue open", () => {
    render(<App />);
    act(() => handlers.get("vms://close-requested")!({ payload: null }));
    expect(screen.getByText("Close Sentravue?")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText("Close Sentravue?")).toBeNull();
    expect(invoke).not.toHaveBeenCalledWith("confirm_close", undefined);
  });

  it("closes once confirmed", () => {
    render(<App />);
    act(() => handlers.get("vms://close-requested")!({ payload: null }));
    fireEvent.click(screen.getByRole("button", { name: "Close Sentravue" }));
    expect(invoke).toHaveBeenCalledWith("confirm_close", undefined);
  });
});
