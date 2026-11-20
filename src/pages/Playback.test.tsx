// @vitest-environment jsdom
// Playback regression tests against a mocked backend (fixtures only).

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save: vi.fn(() => Promise.resolve("D:/Clips/gate.mp4")) }));

import { useApp } from "../services/store";
import { resetLivePrefsCache } from "../services/livePrefs";
import { clearPastDayMarks } from "./playback/calendar";
import { PlaybackPage, splitClick } from "./Playback";

const tree = {
  groups: [],
  devices: [{ id: 10, name: "Library NVR", kind: "nvr", group_id: null, status: "online", enabled: true }],
  channels: [
    { id: 100, device_id: 10, channel_number: 1, name: "Reading Hall", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null },
    { id: 101, device_id: 10, channel_number: 2, name: "Stacks", status: "online", enabled: true, ptz_capable: false, has_sub_stream: true, group_id: null },
  ],
};

let jobs: Array<Record<string, unknown>> = [];

beforeEach(() => {
  clearPastDayMarks();
  jobs = [];
  resetLivePrefsCache();
  invoke.mockReset();
  invoke.mockImplementation((cmd: string, args: Record<string, unknown>) => {
    switch (cmd) {
      case "recording_channels":
        return Promise.resolve([
          { id: 100, name: "Reading Hall", device_name: "Library NVR", enabled: true, has_sub_stream: true },
          { id: 101, name: "Stacks", device_name: "Library NVR", enabled: true, has_sub_stream: true },
        ]);
      case "camera_tree":
        return Promise.resolve(tree);
      case "get_preference":
        return Promise.resolve(null);
      case "search_device_recordings":
        if (args.channelId === 101) return Promise.reject({ code: "unsupported", message: "this recorder's playback is not supported" });
        return Promise.resolve({
          channel_id: 100,
          clock_skew_secs: 0,
          skew_known: false,
          spans: [
            { start: `${String(args.from).slice(0, 10)}T06:40:00`, end: `${String(args.from).slice(0, 10)}T11:58:00`, kind: "timing" },
            { start: `${String(args.from).slice(0, 10)}T12:20:00`, end: `${String(args.from).slice(0, 10)}T12:41:00`, kind: "motion" },
          ],
        });
      case "search_recordings":
        return Promise.resolve([]);
      case "file_folders":
        return Promise.resolve({ snapshots: "D:/Snaps", clips: "D:/Clips", default_snapshots: "D:/Snaps", default_clips: "D:/Clips" });
      case "list_device_exports":
        return Promise.resolve(jobs);
      case "export_device_clip":
        jobs = [{ id: 1, channel_id: 100, camera: "Reading Hall", device: "Library NVR", start: (args.request as { start: string }).start, end: (args.request as { end: string }).end, state: "running", progress: 0.25, bytes: 1_048_576, file: "", sha256: "", message: "", requested_by: "a" }];
        return Promise.resolve(jobs[0]);
      case "cancel_device_export":
        jobs = jobs.map((j) => ({ ...j, state: "cancelled" }));
        return Promise.resolve(null);
      default:
        return new Promise(() => undefined);
    }
  });
  useApp.setState({
    toasts: [],
    focusChannel: null,
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Administrator", is_admin: true, permissions: [], must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
});
afterEach(cleanup);

async function renderPage() {
  await act(async () => {
    // As when opened from a Live View tile: that camera is chosen and searched.
    useApp.setState({ focusChannel: 100 });
    render(<PlaybackPage />);
  });
  await screen.findByText(/recorded period\(s\) on the recorder/);
}

describe("Playback", () => {
  it("ticking a camera into the grid searches that camera only; Search asks again (.52 wait)", async () => {
    await renderPage();
    const searches = (id: number) => invoke.mock.calls.filter((c) => c[0] === "search_device_recordings" && !(c[1] as { background?: boolean }).background && (c[1] as { channelId: number }).channelId === id).length;
    expect(searches(100)).toBe(1);
    await act(async () => {
      fireEvent.click(within(screen.getByRole("group", { name: "Playback windows" })).getByRole("button", { name: "4" }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Expand Library NVR" }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("checkbox", { name: /Stacks/ }));
      await new Promise((r) => setTimeout(r, 300));
    });
    // Reading Hall was answered already: not searched again for this tick.
    expect(searches(100)).toBe(1);
    expect(searches(101)).toBe(1);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
      await new Promise((r) => setTimeout(r, 300));
    });
    expect(searches(100)).toBe(2);
  });

  it("searches the recorder by default, in this computer's local time", async () => {
    await renderPage();
    const call = invoke.mock.calls.find((c) => c[0] === "search_device_recordings")!;
    expect(call[1]).toMatchObject({ channelId: 100 });
    expect(String((call[1] as { from: string }).from)).toMatch(/^\d{4}-\d{2}-\d{2}T00:00:00$/);
    expect(screen.getByText("2 recorded period(s) on the recorder on this day")).toBeTruthy();
    expect((screen.getByLabelText("Source") as HTMLSelectElement).value).toBe("nvr");
  });

  it("flags an unchecked recorder clock; frame step waits for playback", async () => {
    await renderPage();
    expect(screen.getByText("Recorder clock not checked")).toBeTruthy();
    expect((screen.getByRole("button", { name: /Next frame/ }) as HTMLButtonElement).disabled).toBe(true);
    // Speed is asked of the recorder (0.25x to 8x); frame step needs playback first.
    const speed = screen.getByLabelText("Playback speed") as HTMLSelectElement;
    expect(speed.disabled).toBe(false);
    expect([...speed.options].map((o) => o.value)).toEqual(["0.25", "0.5", "1", "2", "4", "8"]);
    expect((screen.getByRole("button", { name: "Export clip" }) as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByRole("button", { name: "Play (Space)" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("plays full screen and leaves it with Esc", async () => {
    await renderPage();
    // Page shortcuts work once signed in.
    act(() => useApp.setState({ phase: "ready" }));
    expect(screen.queryByRole("button", { name: /Exit full screen/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Full screen (F)" }));
    expect(screen.getByRole("button", { name: /Exit full screen/ })).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("button", { name: /Exit full screen/ })).toBeNull();
    fireEvent.keyDown(window, { key: "f" });
    expect(screen.getByRole("button", { name: /Exit full screen/ })).toBeTruthy();
  });

  it("validates the period before searching", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: /^End:/ }));
    const picker = screen.getByRole("dialog", { name: "End picker" });
    // The first day shown in the month grid is before today.
    fireEvent.click(within(picker).getAllByRole("gridcell")[0]);
    fireEvent.click(within(picker).getByRole("button", { name: "OK" }));
    fireEvent.click(screen.getByRole("button", { name: "Search" }));
    expect(screen.getByText("The end must be after the start.")).toBeTruthy();
  });

  it("shows the backend's reason when a recorder cannot be searched", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("checkbox", { name: "All cameras of Library NVR" }));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    const tabs = await screen.findByRole("tablist", { name: "Camera to play" });
    await act(async () => {
      fireEvent.click(within(tabs).getByRole("tab", { name: /Stacks/ }));
    });
    expect(await screen.findByText(/this recorder's playback is not supported/)).toBeTruthy();
  });

  it("switches to recordings made on this computer", async () => {
    await renderPage();
    fireEvent.change(screen.getByLabelText("Source"), { target: { value: "local" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    expect(invoke).toHaveBeenCalledWith("search_recordings", expect.objectContaining({ query: expect.objectContaining({ channel_ids: [100] }) }));
    expect(await screen.findByText("0 recording(s) on this day")).toBeTruthy();
  });

  it("exports a clip from the recorder, limits it to 4 hours, and shows progress with cancel", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Export clip" }));
    const dialog = screen.getByRole("dialog", { name: "Export clip from the recorder" });
    const start = (within(dialog).getByLabelText("Start") as HTMLInputElement).value;
    fireEvent.change(within(dialog).getByLabelText("End"), { target: { value: `${start.slice(0, 10)}T23:59:00` } });
    expect(within(dialog).getByText("A clip can be at most 4 hours long.")).toBeTruthy();
    expect((within(dialog).getByRole("button", { name: "Export…" }) as HTMLButtonElement).disabled).toBe(true);

    fireEvent.change(within(dialog).getByLabelText("End"), { target: { value: `${start.slice(0, 10)}T06:45:00` } });
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Export…" }));
    });
    expect(invoke).toHaveBeenCalledWith("export_device_clip", expect.objectContaining({ request: expect.objectContaining({ channel_id: 100, profile: "main", path: "D:/Clips/gate.mp4" }) }));

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /^Exports/ }));
    });
    const panel = await screen.findByRole("dialog", { name: "Exports" });
    expect(await within(panel).findByText("Copying")).toBeTruthy();
    expect(within(panel).getByRole("progressbar", { name: "Export of Reading Hall" }).getAttribute("aria-valuenow")).toBe("25");
    await act(async () => {
      fireEvent.click(within(panel).getByRole("button", { name: "Stop export of Reading Hall" }));
    });
    // Stopping asks first: the partial file is deleted.
    expect(invoke.mock.calls.some((c) => c[0] === "cancel_device_export")).toBe(false);
    expect(within(panel).getByText(/The partial file is deleted/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(within(panel).getByRole("button", { name: "Stop export" }));
    });
    expect(invoke).toHaveBeenCalledWith("cancel_device_export", expect.objectContaining({ id: 1 }));
  });

  it("opens a date picker from Start that marks the days with recordings and sets the date", async () => {
    await renderPage();
    // No calendar takes space until a date field is opened.
    expect(screen.queryByRole("gridcell", { name: /has recordings/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^Start:/ }));
    const picker = screen.getByRole("dialog", { name: "Start picker" });
    // The recorder fixture reports recordings on the first day of each lookup.
    const marked = await within(picker).findAllByRole("gridcell", { name: /has recordings/ }, { timeout: 3000 });
    expect(marked.length).toBeGreaterThan(0);
    // The month was asked in pieces of at most 7 days.
    const monthCalls = invoke.mock.calls.filter((c) => c[0] === "search_device_recordings" && String((c[1] as { from: string }).from).endsWith("-01T00:00:00"));
    expect(monthCalls.length).toBeGreaterThan(0);
    fireEvent.click(marked[0]);
    fireEvent.change(within(picker).getByLabelText("Start time"), { target: { value: "07:30:00" } });
    fireEvent.click(within(picker).getByRole("button", { name: "OK" }));
    expect(screen.queryByRole("dialog", { name: "Start picker" })).toBeNull();
    expect(screen.getByRole("button", { name: /^Start:/ }).textContent).toMatch(/07:30:00/);
  });
});

describe("Playback camera choice (as in SmartPSS)", () => {
  it("does not pick a camera by itself", async () => {
    useApp.setState({ focusChannel: null });
    await act(async () => {
      render(<PlaybackPage />);
    });
    await screen.findByText("Search recordings");
    expect(invoke.mock.calls.some((c) => c[0] === "search_device_recordings")).toBe(false);
  });
});

describe("Split: mark a clip on the timeline and download it", () => {
  it("first click sets the start, the second the end in either order, a third starts again", () => {
    expect(splitClick({ from: null, to: null }, 10)).toEqual({ from: 10, to: null });
    expect(splitClick({ from: 10, to: null }, 30)).toEqual({ from: 10, to: 30 });
    expect(splitClick({ from: 30, to: null }, 10)).toEqual({ from: 10, to: 30 });
    expect(splitClick({ from: 10, to: 30 }, 50)).toEqual({ from: 50, to: null });
  });

  it("marks 06:00 to 12:00 with two clicks and opens Export clip with those times", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Mark clip" }));
    const bar = screen.getByRole("slider", { name: "Time of day" });
    // The bar spans the whole day: 1000 px wide from x = 0.
    bar.getBoundingClientRect = () => ({ left: 0, width: 1000, top: 0, height: 36, right: 1000, bottom: 36, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
    fireEvent.mouseDown(bar, { clientX: 250 });
    fireEvent.mouseUp(bar, { clientX: 250 });
    fireEvent.mouseDown(bar, { clientX: 500 });
    fireEvent.mouseUp(bar, { clientX: 500 });
    expect(screen.getByLabelText("Marked clip")).toBeTruthy();
    expect(screen.getByText(/→/).textContent).toMatch(/06:00:00.*12:00:00.*6h/);
    fireEvent.click(screen.getByRole("button", { name: "Export clip" }));
    const dialog = screen.getByRole("dialog", { name: "Export clip from the recorder" });
    expect((within(dialog).getByLabelText("Start") as HTMLInputElement).value).toMatch(/T06:00/);
    expect((within(dialog).getByLabelText("End") as HTMLInputElement).value).toMatch(/T12:00/);
    // Manual times can still be typed in the dialog.
    expect((within(dialog).getByLabelText("End") as HTMLInputElement).disabled).toBe(false);
  });

  it("Cancel leaves Split without opening anything", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Mark clip" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("button", { name: "Mark clip" })).toBeTruthy();
    expect(screen.queryByRole("dialog", { name: "Export clip from the recorder" })).toBeNull();
  });
});

describe("Multi-camera playback (as in SmartPSS's playback grid)", () => {
  it("plays several cameras together on one timeline", async () => {
    await renderPage();
    const windows = screen.getByRole("group", { name: "Playback windows" });
    fireEvent.click(within(windows).getByRole("button", { name: "4" }));
    expect(screen.getByRole("button", { name: "Window 1: Reading Hall · Library NVR" })).toBeTruthy();
    expect(screen.getAllByText("Tick a camera to add it")).toHaveLength(3);

    // In the grid, ticking a camera adds it to the next window.
    fireEvent.change(screen.getByLabelText("Search cameras"), { target: { value: "Stacks" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("checkbox", { name: /Stacks/ }));
    });
    expect(await screen.findByRole("button", { name: "Window 2: Stacks · Library NVR" })).toBeTruthy();
    // Cameras after the one on screen are asked a moment later.
    expect(await screen.findByText("Recordings could not be listed")).toBeTruthy();

    // Clicking the shared timeline plays every camera that has a recording then.
    const bar = screen.getByRole("slider", { name: "Time of day" });
    bar.getBoundingClientRect = () => ({ left: 0, width: 1000, top: 0, height: 36, right: 1000, bottom: 36, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
    await act(async () => {
      fireEvent.click(bar, { clientX: 400 }); // 09:36
    });
    const opened = invoke.mock.calls.filter((c) => c[0] === "open_device_playback").map((c) => (c[1] as { request: { channel_id: number; profile: string } }).request);
    expect(opened.map((r) => r.profile)).toEqual(["main"]); // recorders record the main stream only
    expect(opened.map((r) => r.channel_id)).toEqual([100]);
  });
});

describe("Instant playback from Live View", () => {
  it("opens the camera and starts playing at the requested time", async () => {
    const today = new Date();
    today.setHours(9, 0, 0, 0);
    useApp.setState({ focusChannel: 100, focusTime: today.getTime() });
    await act(async () => {
      render(<PlaybackPage />);
    });
    await screen.findByText(/recorded period\(s\) on the recorder/);
    const opened = invoke.mock.calls.filter((c) => c[0] === "open_device_playback").map((c) => (c[1] as { request: { channel_id: number; start: string } }).request);
    expect(opened).toHaveLength(1);
    expect(opened[0].channel_id).toBe(100);
    expect(opened[0].start).toMatch(/T09:00:00$/);
    expect(useApp.getState().focusTime).toBeNull();
  });
});

describe("date picker helpers", () => {
  it("changes the day keeping the time, and the time keeping the day", async () => {
    const { withDay, withTime } = await import("./playback/DateTimePicker");
    const v = new Date(2026, 10, 16, 7, 30, 15).getTime();
    expect(new Date(withDay(v, new Date(2026, 10, 3).getTime())).toString()).toBe(new Date(2026, 10, 3, 7, 30, 15).toString());
    expect(new Date(withTime(v, "23:05:09")).toString()).toBe(new Date(2026, 10, 16, 23, 5, 9).toString());
    expect(withTime(v, "bad")).toBe(v);
  });
});

describe("Playback audit fixes", () => {
  const wide = () => ({ left: 0, width: 1000, top: 0, height: 36, right: 1000, bottom: 36, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;

  it("B1: ticking a camera searches the Start and End fields, and the period is shown", async () => {
    const { presetRange, toLocalInput, periodLabel } = await import("./playback/search");
    await renderPage();
    // The fields now say yesterday; the last search was today.
    fireEvent.click(screen.getByRole("button", { name: "Yesterday" }));
    invoke.mockClear();
    fireEvent.change(screen.getByLabelText("Search cameras"), { target: { value: "Reading" } });
    // Untick, then tick again: a single tick searches at once.
    await act(async () => {
      fireEvent.click(screen.getByRole("checkbox", { name: /Reading Hall/ }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("checkbox", { name: /Reading Hall/ }));
    });
    const y = presetRange("yesterday");
    const call = invoke.mock.calls.find((c) => c[0] === "search_device_recordings" && (c[1] as { channelId: number }).channelId === 100 && String((c[1] as { from: string }).from) === toLocalInput(y.from));
    expect(call).toBeTruthy();
    expect(String((call![1] as { to: string }).to)).toBe(toLocalInput(y.to));
    expect(await screen.findByText(new RegExp(periodLabel(y)))).toBeTruthy();
  });

  it("B2: marks are cleared when the camera changes, and kept when the Export dialog is cancelled", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("checkbox", { name: "All cameras of Library NVR" }));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    const tabs = await screen.findByRole("tablist", { name: "Camera to play" });
    expect(within(tabs).getByRole("tab", { name: /Reading Hall · Library NVR/ })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Mark clip" }));
    const bar = screen.getByRole("slider", { name: "Time of day" });
    bar.getBoundingClientRect = wide;
    fireEvent.mouseDown(bar, { clientX: 250 });
    fireEvent.mouseUp(bar, { clientX: 250 });
    fireEvent.mouseDown(bar, { clientX: 500 });
    fireEvent.mouseUp(bar, { clientX: 500 });
    // The Mark clip bar names the camera.
    expect(screen.getByText("Reading Hall · Library NVR:")).toBeTruthy();
    // Cancelling the Export dialog keeps the marks.
    fireEvent.click(screen.getByRole("button", { name: "Export clip" }));
    const dialog = screen.getByRole("dialog", { name: "Export clip from the recorder" });
    expect(within(dialog).getByText(/Library NVR/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.getByLabelText("Marked clip")).toBeTruthy();
    // Another camera: the marks go.
    await act(async () => {
      fireEvent.click(within(tabs).getByRole("tab", { name: /Stacks/ }));
    });
    expect(screen.queryByLabelText("Marked clip")).toBeNull();
    expect(screen.getByRole("button", { name: "Mark clip" })).toBeTruthy();
  });

  it("Space on the focused timeline plays", async () => {
    await renderPage();
    const bar = screen.getByRole("slider", { name: "Time of day" });
    bar.focus();
    await act(async () => {
      fireEvent.keyDown(bar, { key: " " });
    });
    expect(invoke.mock.calls.some((c) => c[0] === "open_device_playback")).toBe(true);
  });

  it("offers only the record types the source can tell apart, and names the filter when empty", async () => {
    await renderPage();
    const typeSelect = screen.getByLabelText("Record type") as HTMLSelectElement;
    expect([...typeSelect.options].map((o) => o.value)).toEqual(["", "continuous", "manual", "event"]);
    fireEvent.change(typeSelect, { target: { value: "manual" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    expect(await screen.findByText("No manual recordings on the recorder")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Source"), { target: { value: "local" } });
    expect([...(screen.getByLabelText("Record type") as HTMLSelectElement).options].map((o) => o.value)).toEqual(["", "continuous", "scheduled", "manual"]);
    // Manual is offered by both, so it stays chosen.
    expect((screen.getByLabelText("Record type") as HTMLSelectElement).value).toBe("manual");
  });

  it("the Export dialog has no stream choice: clips are always main", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Export clip" }));
    const dialog = screen.getByRole("dialog", { name: "Export clip from the recorder" });
    expect(within(dialog).queryByText(/Sub/)).toBeNull();
  });
});
