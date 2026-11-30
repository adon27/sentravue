// @vitest-environment jsdom
// Live View regression tests: camera list modes and search, view editor,
// stored grid parsing, playback search helpers. The camera tree below is a
// test fixture only.

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CameraTree, Layout } from "../../services/api";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { useApp } from "../../services/store";
import { resetLivePrefsCache } from "../../services/livePrefs";
import { buildSections, CameraList, recorderTitle, waitingNote } from "../../components/CameraList";
import { fitTiles, layoutTiles, ViewEditor } from "./ViewEditor";
import { placeMany } from "../LiveView";
import { fromLocalInput, groupByCamera, isSingleDay, presetRange, ticks, toLocalInput, validRange } from "../playback/search";

const tree: CameraTree = {
  groups: [
    { id: 1, parent_id: null, name: "Academic Block", kind: "building", sort_order: 0 },
    { id: 2, parent_id: null, name: "Entrance", kind: "custom", sort_order: 0 },
  ],
  devices: [
    { id: 10, name: "Library NVR", kind: "nvr", group_id: 1, status: "online", enabled: true },
    { id: 11, name: "Gate XVR", kind: "dvr", group_id: 2, status: "offline", enabled: true },
  ],
  channels: [
    { id: 100, device_id: 10, channel_number: 1, name: "Reading Hall", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null },
    { id: 101, device_id: 10, channel_number: 2, name: "Gate In", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: 2 },
    { id: 110, device_id: 11, channel_number: 1, name: "Gate Out", status: "offline", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null },
  ],
};
const hosts = new Map([
  [10, "192.0.2.52"],
  [11, "192.0.2.61"],
]);

beforeEach(() => {
  resetLivePrefsCache();
  invoke.mockReset();
  invoke.mockImplementation((cmd: string) => {
    if (cmd === "get_preference") return Promise.resolve(null);
    if (cmd === "set_preference") return Promise.resolve(null);
    if (cmd === "save_layout") return Promise.resolve(7);
    return new Promise(() => undefined);
  });
  useApp.setState({
    toasts: [],
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Administrator", is_admin: true, permissions: [], must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
});
afterEach(cleanup);

describe("camera list sections", () => {
  it("groups by recorder with name and IP, as SmartPSS", () => {
    const s = buildSections(tree, hosts, "recorder", "both", "");
    expect(s.map((x) => [x.title, x.subtitle])).toEqual([
      ["Gate XVR", "192.0.2.61"],
      ["Library NVR", "192.0.2.52"],
    ]);
    expect(buildSections(tree, hosts, "recorder", "ip", "").map((x) => x.title)).toEqual(["192.0.2.52", "192.0.2.61"]);
  });
  it("groups by place, using the camera's own place before its recorder's", () => {
    const s = buildSections(tree, hosts, "place", "both", "");
    expect(s.map((x) => [x.title, x.rows.map((r) => r.channel.name)])).toEqual([
      ["Academic Block", ["Reading Hall"]],
      ["Entrance", ["Gate Out", "Gate In"]],
    ]);
  });
  it("searches camera, recorder, IP and place", () => {
    expect(buildSections(tree, hosts, "recorder", "both", "0.2.61").flatMap((x) => x.rows.map((r) => r.channel.id))).toEqual([110]);
    expect(buildSections(tree, hosts, "recorder", "both", "entrance").flatMap((x) => x.rows.map((r) => r.channel.id)).sort()).toEqual([101, 110]);
    expect(buildSections(tree, hosts, "place", "both", "reading").flatMap((x) => x.rows.map((r) => r.channel.id))).toEqual([100]);
  });
  it("lists a recorder whose cameras are not read yet, with the reason", () => {
    const waiting: CameraTree = { ...tree, devices: [...tree.devices, { id: 12, name: "192.0.2.100", kind: "nvr", group_id: null, status: "offline", enabled: true }] };
    const h = new Map([...hosts, [12, "192.0.2.100"]]);
    const s = buildSections(waiting, h, "recorder", "ip", "");
    expect(s.map((x) => [x.title, x.rows.length])).toEqual([
      ["192.0.2.52", 2],
      ["192.0.2.61", 1],
      ["192.0.2.100", 0],
    ]);
    expect(s[2].note).toBe(waitingNote("offline", true));
    expect(s[2].status).toBe("offline");
    expect(recorderTitle("192.0.2.100", "192.0.2.100", "both")).toEqual({ title: "192.0.2.100", subtitle: undefined });
    // Search by IP finds it; a camera search does not.
    expect(buildSections(waiting, h, "recorder", "ip", "0.2.100").map((x) => x.title)).toEqual(["192.0.2.100"]);
    expect(buildSections(waiting, h, "recorder", "ip", "reading").map((x) => x.title)).toEqual(["192.0.2.52"]);
    // Not in the place list, nor in a list restricted to given cameras (Playback).
    expect(buildSections(waiting, h, "place", "ip", "").flatMap((x) => x.rows).length).toBe(3);
    expect(buildSections(waiting, h, "recorder", "ip", "", new Set([100])).map((x) => x.title)).toEqual(["192.0.2.52"]);
    expect(waitingNote("auth_failed", true)).toMatch(/password/);
    expect(waitingNote("offline", false)).toBe("Recorder disabled.");
  });
  it("shows recorders without cameras in the list instead of 'no cameras'", () => {
    const only: CameraTree = { groups: [], devices: [{ id: 12, name: "192.0.2.100", kind: "nvr", group_id: null, status: "offline", enabled: true }], channels: [] };
    render(<CameraList tree={only} hosts={new Map([[12, "192.0.2.100"]])} variant="drag" />);
    expect(screen.getByText("192.0.2.100")).toBeTruthy();
    expect(screen.getByText(/appear once it can be reached/)).toBeTruthy();
    expect(screen.queryByText("No cameras are available to you.")).toBeNull();
  });
  it("falls back to the IP when a recorder has no name", () => {
    expect(recorderTitle("", "192.0.2.9", "both")).toEqual({ title: "192.0.2.9", subtitle: undefined });
  });
});

describe("CameraList", () => {
  it("switches between by recorder and by place and remembers it for the user", async () => {
    await act(async () => {
      render(<CameraList tree={tree} hosts={hosts} variant="drag" />);
    });
    expect(screen.getByRole("tree", { name: "Cameras by recorder" })).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("radio", { name: "By place" }));
    });
    expect(screen.getByRole("tree", { name: "Cameras by place" })).toBeTruthy();
    await act(async () => {
      await new Promise((r) => setTimeout(r, 600));
    });
    const saved = invoke.mock.calls.find((c) => c[0] === "set_preference");
    expect(saved?.[1]).toMatchObject({ key: "live.working_layout" });
    expect(JSON.parse((saved![1] as { value: string }).value).cameraList.mode).toBe("place");
  });
  it("makes camera rows draggable with the channel id (drag onto a tile)", () => {
    const { container } = render(<CameraList tree={tree} hosts={hosts} variant="drag" />);
    const row = [...container.querySelectorAll("[draggable=true]")].find((el) => el.textContent?.includes("Reading Hall"))!;
    const data = new Map<string, string>();
    fireEvent.dragStart(row, { dataTransfer: { setData: (k: string, v: string) => data.set(k, v), effectAllowed: "" } });
    expect(data.get("application/x-sentravue-channel")).toBe("100");
  });
  it("adds a camera on double-click", () => {
    const onActivate = vi.fn();
    render(<CameraList tree={tree} hosts={hosts} variant="drag" onActivate={onActivate} />);
    fireEvent.doubleClick(screen.getByText("Gate Out"));
    expect(onActivate).toHaveBeenCalledWith(110);
  });
});

describe("view editor", () => {
  it("fits tiles to a new grid size", () => {
    expect(fitTiles([1, null, 2, 3, 4], 3)).toEqual([1, 3, 2]);
    expect(fitTiles([1], 4)).toEqual([1, null, null, null]);
    const l = { rows: 2, cols: 2, tiles: [{ index: 3, channel_id: 9 }] } as Pick<Layout, "rows" | "cols" | "tiles">;
    expect(layoutTiles(l)).toEqual([null, null, null, 9]);
  });

  it("builds a view from ticked cameras and saves it with the chosen grid", async () => {
    const onSaved = vi.fn();
    render(<ViewEditor tree={tree} hosts={hosts} existing={null} initial={{ rows: 1, cols: 1, tiles: [null] }} startup={false} onSaved={onSaved} onClose={() => undefined} />);
    const dialog = screen.getByRole("dialog", { name: "New view" });
    fireEvent.click(within(dialog).getByRole("button", { name: "2×2" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "More rows" }));
    expect(within(dialog).getByText(/· 6 tiles/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("checkbox", { name: "All cameras of Library NVR" }));
    // Cameras are added in channel order: Reading Hall (1), Gate In (2).
    expect(within(dialog).getByRole("group", { name: "Position 1: Reading Hall" })).toBeTruthy();
    expect(within(dialog).getByRole("group", { name: "Position 2: Gate In" })).toBeTruthy();

    // A name is required.
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Save view" }));
    });
    expect(within(dialog).getByText("Enter a name for the view.")).toBeTruthy();

    fireEvent.change(within(dialog).getByLabelText("View name"), { target: { value: "Control room TV" } });
    fireEvent.click(within(dialog).getByRole("switch", { name: /Open automatically in full screen/ }));
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Save and open" }));
    });
    const call = invoke.mock.calls.find((c) => c[0] === "save_layout")!;
    expect(call[1]).toMatchObject({ id: null, input: { name: "Control room TV", rows: 3, cols: 2 } });
    expect((call[1] as { input: { tiles: unknown[] } }).input.tiles).toEqual([
      { index: 0, channel_id: 100 },
      { index: 1, channel_id: 101 },
    ]);
    expect(onSaved).toHaveBeenCalledWith(expect.objectContaining({ id: 7, rows: 3, cols: 2 }), { open: true, startup: true });
  });
});

describe("playback search helpers", () => {
  it("round-trips local date-times", () => {
    const t = new Date(2026, 10, 16, 9, 41, 27).getTime();
    expect(toLocalInput(t)).toBe("2026-11-16T09:41:27");
    expect(fromLocalInput("2026-11-16T09:41:27")).toBe(t);
    expect(Number.isNaN(fromLocalInput("bad"))).toBe(true);
  });
  it("knows a single day from a longer period", () => {
    const now = new Date(2026, 10, 16, 12).getTime();
    expect(isSingleDay(presetRange("today", now))).toBe(true);
    expect(isSingleDay(presetRange("yesterday", now))).toBe(true);
    expect(isSingleDay(presetRange("week", now))).toBe(false);
    expect(isSingleDay(presetRange("hour", now))).toBe(false);
  });
  it("rejects reversed or over-long periods", () => {
    expect(validRange({ from: 2, to: 1 })).toMatch(/after the start/);
    expect(validRange({ from: 0, to: 40 * 86_400_000 })).toMatch(/31 days/);
    expect(validRange({ from: 0, to: 1000 })).toBeNull();
  });
  it("groups recordings by camera and filters by record type", () => {
    const rec = (id: number, ch: number, trigger: string) => ({ id, channel_id: ch, channel_name: `Cam ${ch}`, started_at: "2026-11-16T01:00:00Z", ended_at: "2026-11-16T02:00:00Z", trigger, codec: "h264", size_bytes: 1, frame_count: 1, status: "complete" });
    const g = groupByCamera([rec(1, 5, "manual"), rec(2, 6, "scheduled"), rec(3, 5, "scheduled")], "scheduled", new Map([[5, "Gate"], [6, "Hall"]]));
    expect(g.map((x) => [x.name, x.spans.length])).toEqual([
      ["Gate", 1],
      ["Hall", 1],
    ]);
  });
  it("places timeline ticks on round times", () => {
    const day = presetRange("today", new Date(2026, 10, 16, 12).getTime());
    const t = ticks(day);
    expect(t.length).toBeGreaterThanOrEqual(8);
    expect(t.every((x) => new Date(x).getMinutes() === 0)).toBe(true);
  });
});

describe("Dropping a whole recorder (as in SmartPSS)", () => {
  const sixteen = Array.from({ length: 16 }, (_, i) => 100 + i);

  it("fills an empty 2x2 grid by growing it to 4x4, in channel order", () => {
    const r = placeMany({ rows: 2, cols: 2, tiles: [null, null, null, null], layoutId: 7 }, 0, sixteen);
    expect([r.working.rows, r.working.cols]).toEqual([4, 4]);
    expect(r.working.tiles).toEqual(sixteen);
    expect(r.added).toBe(16);
    expect(r.working.layoutId).toBeNull();
  });

  it("never replaces cameras already on screen, and skips ones shown already", () => {
    const start = { rows: 2, cols: 2, tiles: [1, null, 2, null], layoutId: null };
    const r = placeMany(start, 1, [2, 3, 4]);
    expect(r.working.tiles).toEqual([1, 3, 2, 4]);
    expect(r.added).toBe(2);
  });

  it("starts at the tile it was dropped on", () => {
    const r = placeMany({ rows: 2, cols: 2, tiles: [null, null, null, null], layoutId: null }, 2, [5, 6]);
    expect(r.working.tiles).toEqual([null, null, 5, 6]);
  });

  it("adds a second recorder after the first, growing to 6x6", () => {
    const first = placeMany({ rows: 2, cols: 2, tiles: [null, null, null, null], layoutId: null }, 0, sixteen).working;
    const r = placeMany(first, 0, Array.from({ length: 16 }, (_, i) => 200 + i));
    expect([r.working.rows, r.working.cols]).toEqual([6, 6]);
    expect(r.working.tiles.filter((t) => t !== null)).toHaveLength(32);
  });

  it("dropping the same recorder twice adds nothing", () => {
    const first = placeMany({ rows: 4, cols: 4, tiles: Array(16).fill(null), layoutId: null }, 0, sixteen).working;
    const r = placeMany(first, 0, sixteen);
    expect(r.added).toBe(0);
    expect(r.working).toBe(first);
  });

  it("stops at 8x8 and reports what did not fit", () => {
    const many = Array.from({ length: 70 }, (_, i) => i + 1);
    const r = placeMany({ rows: 2, cols: 2, tiles: [null, null, null, null], layoutId: null }, 0, many);
    expect([r.working.rows, r.working.cols]).toEqual([8, 8]);
    expect([r.added, r.left]).toEqual([64, 6]);
  });
});
