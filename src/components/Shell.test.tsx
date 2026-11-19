// @vitest-environment jsdom
// Regression tests for the application shell: navigation, unavailable
// modules, permissions, global search and shortcuts.

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// The backend is not reachable in unit tests: every command stays pending,
// so pages show their loading state and nothing is invented.
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(() => new Promise(() => undefined)) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));

import { useApp } from "../services/store";
import type { SessionInfo } from "../services/api";
import { allowedPages, NAV_SECTIONS, Shell } from "./Shell";
import { rankItems, type PaletteItem } from "./CommandPalette";
import { shouldWarn } from "./DecoderBanner";

function session(permissions: string[], is_admin = false): SessionInfo {
  return {
    token: "t",
    user_id: 1,
    username: "operator",
    display_name: "Desk Operator",
    role_name: is_admin ? "Administrator" : "Viewer",
    is_admin,
    permissions,
    must_change_password: false,
    locked: false,
    idle_lock_seconds: 0,
  };
}

beforeEach(() => {
  try {
    window.localStorage.clear();
  } catch {
    // ignore
  }
  useApp.setState({ phase: "ready", page: "dashboard", toasts: [], settings: {}, session: session([], true) });
});
afterEach(cleanup);

describe("navigation model", () => {
  it("lists the workspace and administration modules in the agreed order", () => {
    const labels = NAV_SECTIONS.flatMap((s) => s.items.map((i) => i.label));
    expect(labels.slice(0, 11)).toEqual([
      "Home",
      "Live View",
      "Playback",
      "PTZ",
      "Video Wall",
      "Events & Alerts",
      "Devices",
      "People Counting",
      "Heat Map",
      "Tour & Task",
      "PC NVR",
    ]);
    expect(labels).toContain("Users");
    expect(labels).toContain("Logs");
  });

  it("marks modules without a backend as unavailable", () => {
    const unavailable = NAV_SECTIONS.flatMap((s) => s.items)
      .filter((i) => i.kind === "unavailable")
      .map((i) => i.label);
    expect(unavailable.sort()).toEqual(["Analytics", "Heat Map", "PC NVR", "People Counting", "Reports", "Video Wall"]);
  });

  it("offers a live-view-only user just Live View (owner's requirement 5f)", () => {
    const can = (p: string) => ["live.view"].includes(p);
    expect(allowedPages(can).map((p) => p.label)).toEqual(["Live View"]);
  });

  it("keeps Home and Settings for users with any administrative permission", () => {
    const can = (p: string) => ["live.view", "devices.view"].includes(p);
    expect(allowedPages(can).map((p) => p.label)).toEqual(["Home", "Live View", "Devices", "Settings"]);
  });

  it("puts Recordings and Storage under Settings, not in the sidebar", () => {
    const labels = NAV_SECTIONS.flatMap((s) => s.items.map((i) => i.label));
    expect(labels).not.toContain("Recordings");
    expect(labels).not.toContain("Storage");
  });
});

describe("Shell", () => {
  it("renders the top bar and the main navigation", () => {
    render(<Shell locked={false} />);
    expect(screen.getByText("CUL VMS")).toBeTruthy();
    expect(screen.getByText("Video Management System")).toBeTruthy();
    expect(screen.getByText("the institution")).toBeTruthy();
    const nav = screen.getByRole("navigation", { name: "Main" });
    expect(within(nav).getByRole("button", { name: "Devices" })).toBeTruthy();
    expect(within(nav).getByRole("button", { name: "Home" }).getAttribute("aria-current")).toBe("page");
  });

  it("does not list modules that are not built yet (owner, 17 Nov)", () => {
    render(<Shell locked={false} />);
    const nav = screen.getByRole("navigation", { name: "Main" });
    for (const name of [/Video Wall/, /People Counting/, /Heat Map/, /PC NVR/, /Reports/, /Analytics/]) {
      expect(within(nav).queryByRole("button", { name })).toBeNull();
    }
    expect(within(nav).getByRole("button", { name: /Tour & Task/ })).toBeTruthy();
  });

  it("shows a live-view-only user only Live View, with no Home, Settings or unavailable modules", () => {
    useApp.setState({ session: session(["live.view"]) });
    render(<Shell locked={false} />);
    const nav = screen.getByRole("navigation", { name: "Main" });
    expect(within(nav).queryByRole("button", { name: "Devices" })).toBeNull();
    expect(within(nav).queryByRole("button", { name: "Home" })).toBeNull();
    expect(within(nav).queryByRole("button", { name: "Settings" })).toBeNull();
    expect(within(nav).queryByRole("button", { name: /Video Wall/ })).toBeNull();
    expect(within(nav).getByRole("button", { name: "Live View" }).getAttribute("aria-current")).toBe("page");
    expect(screen.queryByRole("button", { name: "Settings" })).toBeNull();
  });

  it("navigates when a nav item is chosen", () => {
    render(<Shell locked={false} />);
    fireEvent.click(within(screen.getByRole("navigation", { name: "Main" })).getByRole("button", { name: "Logs" }));
    expect(useApp.getState().page).toBe("logs");
  });

  it("opens global search with Ctrl+K and closes it with Escape", () => {
    render(<Shell locked={false} />);
    act(() => {
      fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    });
    const input = screen.getByRole("combobox", { name: /Search cameras/ });
    expect(document.activeElement).toBe(input);
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("combobox", { name: /Search cameras/ })).toBeNull();
  });

  it("collapses the sidebar to icons and keeps names as tooltips", () => {
    render(<Shell locked={false} />);
    fireEvent.click(screen.getByRole("button", { name: "Collapse sidebar" }));
    const nav = screen.getByRole("navigation", { name: "Main" });
    expect(within(nav).getByTitle("Devices")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Expand sidebar" })).toBeTruthy();
  });
});

describe("global search ranking", () => {
  const item = (id: string, kind: PaletteItem["kind"], label: string, detail: string): PaletteItem => ({ id, kind, label, detail, icon: null, run: () => undefined });
  const items = [
    item("p", "page", "Devices", "Page"),
    item("d", "device", "Library NVR", "192.0.2.52 · DHI-NVR5216-EI"),
    item("c1", "camera", "Reading Hall", "Library NVR · 192.0.2.52 · Library"),
    item("c2", "camera", "Entrance", "Entrance XVR · 192.0.2.61 · Perimeter"),
  ];
  it("finds recorders and their cameras by IP address", () => {
    expect(rankItems(items, "0.2.52").map((i) => i.id)).toEqual(["d", "c1"]);
  });
  it("finds cameras by place", () => {
    expect(rankItems(items, "perimeter").map((i) => i.id)).toEqual(["c2"]);
  });
  it("shows pages when the query is empty", () => {
    expect(rankItems(items, "").map((i) => i.id)).toEqual(["p"]);
  });
});

describe("H.265 decoder warning", () => {
  const cap = (over: object) => ({ checked: true, hevc_hardware: false, hevc_windows_decoder: false, adapters: [], summary: "Install the HEVC Video Extensions.", ...over });
  it("warns only when the check ran and found no hardware H.265 decoding", () => {
    expect(shouldWarn(null)).toBe(false);
    expect(shouldWarn(cap({ checked: false }))).toBe(false);
    expect(shouldWarn(cap({ hevc_hardware: true }))).toBe(false);
    expect(shouldWarn(cap({}))).toBe(true);
  });
});

// ---- D-07: a page is not loaded behind the required password change ----------

describe("D-07 required password change", () => {
  it("does not load the page until the password is changed, then loads it", async () => {
    const { invoke } = await import("@tauri-apps/api/core");
    const calls = () => vi.mocked(invoke).mock.calls.filter((c) => c[0] === "camera_tree").length;
    vi.mocked(invoke).mockClear();
    useApp.setState({ page: "live", session: { ...session(["live.view"]), must_change_password: true } });
    await act(async () => {
      render(<Shell locked={false} />);
    });
    // Behind the dialog the backend refuses everything; asking would only
    // leave the page in an error state that is never retried.
    expect(calls()).toBe(0);
    await act(async () => {
      useApp.setState((s) => ({ session: s.session ? { ...s.session, must_change_password: false } : s.session }));
    });
    expect(calls()).toBeGreaterThan(0);
  });
});
