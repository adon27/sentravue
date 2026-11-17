// @vitest-environment jsdom
// Stage 5 regression tests: Home, Settings sections, restricted users.
// Backend responses are mocked fixtures; the app never shows invented data.

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CameraTree, Dashboard, Role } from "../services/api";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { useApp } from "../services/store";
import { resetLivePrefsCache } from "../services/livePrefs";
import { DashboardPage } from "./Dashboard";
import { SECTIONS } from "./Settings";
import { matchingRole, permissionsFor, RestrictedUserDialog } from "./users/RestrictedUserDialog";

const dashboard: Dashboard = {
  devices: { total: 12, online: 11, offline: 1, other: 0 },
  recorders: { total: 12, online: 11, offline: 1, other: 0 },
  channels: { total: 172, online: 164, offline: 8, other: 0 },
  active_streams: 16,
  live_streams: 14,
  viewers: 14,
  max_viewers: 64,
  total_bitrate_kbps: 31_600,
  recordings_active: 4,
  storage: [{ name: "Main disk", path: "D:\\CCTV", total_bytes: 8e12, free_bytes: 4e12, available: true }],
  events: { unacknowledged: 3, unacknowledged_critical: 1, last_24h: 27 },
  recent_events: [],
  health: { uptime_secs: 3600 * 30, database_ok: true, cpu_percent: 18, logical_cpus: 8, memory_total_bytes: 16e9, memory_available_bytes: 9e9, process_memory_bytes: 60e6, signed_in_users: 1, version: "0.1.0" },
};

const tree: CameraTree = {
  groups: [],
  devices: [{ id: 10, name: "Library NVR", kind: "nvr", group_id: null, status: "online", enabled: true }],
  channels: [
    { id: 100, device_id: 10, channel_number: 1, name: "Reading Hall", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null },
    { id: 101, device_id: 10, channel_number: 2, name: "Stacks", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null },
  ],
};

function admin(permissions: string[] = [], is_admin = true) {
  useApp.setState({
    toasts: [],
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Administrator", is_admin, permissions, must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
}

beforeEach(() => {
  resetLivePrefsCache();
  invoke.mockReset();
  admin();
});
afterEach(cleanup);

describe("Home", () => {
  it("shows backend figures, with the cameras online right after its label", async () => {
    invoke.mockImplementation((cmd: string) => (cmd === "dashboard" ? Promise.resolve(dashboard) : new Promise(() => undefined)));
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    await screen.findByText("Welcome to");
    expect(screen.getByText("Camera channels")).toBeTruthy();
    expect(screen.getByText("172")).toBeTruthy();
    expect(screen.getByText("164 online · 8 offline")).toBeTruthy();
    expect(screen.getByText("Cameras online").nextElementSibling?.textContent).toBe("164 / 172");
    expect(screen.getByText("Events, last 24 hours").nextElementSibling?.textContent).toBe("27");
    // Database OK and storage reachable, but one recorder is offline (B4).
    expect(screen.getByText("Needs attention")).toBeTruthy();
    expect(screen.getByText("1 recorder offline")).toBeTruthy();
  });

  it("hides modules that are not built yet and never invents figures for them", async () => {
    invoke.mockImplementation((cmd: string) => (cmd === "dashboard" ? Promise.resolve(dashboard) : new Promise(() => undefined)));
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    await screen.findByText("Welcome to");
    expect(screen.queryByRole("button", { name: /Video Wall/ })).toBeNull();
    expect(screen.queryByText(/People Count\b/)).toBeNull();
    expect(screen.queryByText(/Peak Activity/)).toBeNull();
    expect(screen.queryByText(/%\s*uptime/i)).toBeNull();
  });

  it("opens a module page", async () => {
    invoke.mockImplementation((cmd: string) => (cmd === "dashboard" ? Promise.resolve(dashboard) : new Promise(() => undefined)));
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    fireEvent.click(await screen.findByRole("button", { name: /Devices/ }));
    expect(useApp.getState().page).toBe("devices");
  });
});

describe("Settings sections", () => {
  const visible = (perms: string[]) => SECTIONS.filter((s) => s.show((p) => perms.includes(p))).map((s) => s.label);
  it("puts recording and storage in Settings, by permission", () => {
    expect(visible(["recording.manage", "playback.view", "storage.manage"])).toEqual(expect.arrayContaining(["Record schedule", "Recorded files", "Storage"]));
    expect(visible(["live.view"])).toEqual(["General", "Display", "About"]);
  });
  it("routes the old Recordings and Storage pages to their sections", () => {
    useApp.getState().go("storage");
    expect(useApp.getState()).toMatchObject({ page: "settings", settingsSection: "storage" });
    useApp.getState().go("recordings");
    expect(useApp.getState()).toMatchObject({ page: "settings", settingsSection: "schedule" });
  });
});

describe("restricted users", () => {
  const role = (over: Partial<Role>): Role => ({ id: 5, name: "Live view: Gate", description: "", is_builtin: false, permissions: ["live.view"], channel_ids: [100], group_ids: [], user_count: 1, ...over });

  it("builds permissions from the preset", () => {
    expect(permissionsFor("live", false)).toEqual(["live.view"]);
    expect(permissionsFor("live_playback", true)).toEqual(["events.view", "live.view", "playback.view"]);
  });

  it("reuses only a custom role with exactly the same rights", () => {
    expect(matchingRole([role({})], ["live.view"], [100])?.id).toBe(5);
    expect(matchingRole([role({})], ["live.view"], [100, 101])).toBeNull();
    expect(matchingRole([role({ is_builtin: true })], ["live.view"], [100])).toBeNull();
    expect(matchingRole([role({ group_ids: [1] })], ["live.view"], [100])).toBeNull();
  });

  async function fill() {
    const dialog = screen.getByRole("dialog", { name: "Add restricted user" });
    fireEvent.change(within(dialog).getByLabelText("User name"), { target: { value: "guard1" } });
    fireEvent.change(within(dialog).getByLabelText("Full name (optional)"), { target: { value: "Gate guard" } });
    fireEvent.change(within(dialog).getByLabelText("Password"), { target: { value: "gate-guard-2026" } });
    fireEvent.change(within(dialog).getByLabelText("Confirm password"), { target: { value: "gate-guard-2026" } });
    fireEvent.click(within(dialog).getByRole("checkbox", { name: /Reading Hall/ }));
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Add user" }));
    });
    return dialog;
  }

  it("requires cameras, then creates a live-view-only role for the person and the user", async () => {
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "get_preference") return Promise.resolve(null);
      if (cmd === "create_role") return Promise.resolve(9);
      if (cmd === "create_user") return Promise.resolve({ id: 3 });
      return new Promise(() => undefined);
    });
    const onSaved = vi.fn();
    render(<RestrictedUserDialog tree={tree} hosts={new Map()} roles={[]} onSaved={onSaved} onClose={() => undefined} />);
    const dialog = screen.getByRole("dialog", { name: "Add restricted user" });
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Add user" }));
    });
    expect(within(dialog).getByText("Choose at least one camera.")).toBeTruthy();
    expect(invoke).not.toHaveBeenCalledWith("create_role", expect.anything());

    await fill();
    expect(invoke).toHaveBeenCalledWith("create_role", expect.objectContaining({ input: expect.objectContaining({ permissions: ["live.view"], channel_ids: [100], group_ids: [] }) }));
    expect(invoke).toHaveBeenCalledWith("create_user", expect.objectContaining({ input: expect.objectContaining({ username: "guard1", role_id: 9 }) }));
    expect(onSaved).toHaveBeenCalled();
  });

  it("removes the new role again and reports the reason if the user cannot be created", async () => {
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "get_preference") return Promise.resolve(null);
      if (cmd === "create_role") return Promise.resolve(9);
      if (cmd === "create_user") return Promise.reject({ code: "conflict", message: "the user name is already taken" });
      if (cmd === "delete_role") return Promise.resolve(null);
      return new Promise(() => undefined);
    });
    const onSaved = vi.fn();
    render(<RestrictedUserDialog tree={tree} hosts={new Map()} roles={[]} onSaved={onSaved} onClose={() => undefined} />);
    const dialog = await fill();
    expect(invoke).toHaveBeenCalledWith("delete_role", expect.objectContaining({ id: 9 }));
    expect(within(dialog).getByText(/Not added: the user name is already taken/)).toBeTruthy();
    expect(onSaved).not.toHaveBeenCalled();
    expect(useApp.getState().toasts.some((t) => t.kind === "success")).toBe(false);
  });
});
