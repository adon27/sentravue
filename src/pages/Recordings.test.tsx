// @vitest-environment jsdom
// Recordings > Recorded files: ticks never reach files that are not shown.

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { useApp } from "../services/store";
import { FilesTab } from "./Recordings";

const rec = (id: number, channel: number, name: string, hour: number) => ({
  id,
  channel_id: channel,
  channel_name: name,
  started_at: new Date(2026, 10, 17, hour, 0, 0).toISOString(),
  ended_at: new Date(2026, 10, 17, hour, 30, 0).toISOString(),
  trigger: "manual",
  codec: "h264",
  size_bytes: 1000,
  frame_count: 10,
  status: "complete",
});

beforeEach(() => {
  invoke.mockReset();
  invoke.mockImplementation((cmd: string, args: { query?: { channel_ids?: number[] } }) => {
    switch (cmd) {
      case "recording_channels":
        return Promise.resolve([
          { id: 1, name: "Gate", device_name: "NVR A", enabled: true, has_sub_stream: true },
          { id: 2, name: "Gate", device_name: "NVR B", enabled: true, has_sub_stream: true },
        ]);
      case "search_recordings": {
        const ids = args.query?.channel_ids ?? [];
        const all = [rec(11, 1, "Gate", 8), rec(22, 2, "Gate", 9)];
        return Promise.resolve(ids.length ? all.filter((r) => ids.includes(r.channel_id)) : all);
      }
      case "delete_recordings":
        return Promise.resolve(1);
      default:
        return new Promise(() => undefined);
    }
  });
  useApp.setState({ toasts: [] });
});
afterEach(cleanup);

describe("Recorded files", () => {
  it("B3: changing the camera clears the ticks, so Delete cannot remove hidden files", async () => {
    await act(async () => {
      render(<FilesTab />);
    });
    await screen.findAllByRole("checkbox", { name: /Select recording from/ });
    // Tick camera 2's file, then show only camera 1.
    const boxes = screen.getAllByRole("checkbox", { name: /Select recording from/ });
    fireEvent.click(boxes[1]);
    expect((screen.getByRole("button", { name: /Delete 1/ }) as HTMLButtonElement).disabled).toBe(false);
    await act(async () => {
      fireEvent.change(screen.getByLabelText("Camera"), { target: { value: "1" } });
    });
    expect((screen.getByRole("button", { name: /Delete/ }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("the confirmation lists the time and camera of each file, and deletes only those", async () => {
    await act(async () => {
      render(<FilesTab />);
    });
    const boxes = await screen.findAllByRole("checkbox", { name: /Select recording from/ });
    fireEvent.click(boxes[0]);
    fireEvent.click(screen.getByRole("button", { name: /Delete 1/ }));
    const dialog = screen.getByRole("dialog", { name: "Delete recordings" });
    const items = within(within(dialog).getByRole("list", { name: "Recordings to delete" })).getAllByRole("listitem");
    expect(items).toHaveLength(1);
    expect(items[0].textContent).toMatch(/Gate · NVR A/);
    expect(items[0].textContent).toMatch(/08:00/);
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Delete permanently" }));
    });
    expect(invoke).toHaveBeenCalledWith("delete_recordings", expect.objectContaining({ ids: [11] }));
  });
});
