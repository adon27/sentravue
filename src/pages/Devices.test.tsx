// @vitest-environment jsdom
// Device Manager regression tests against a mocked backend. The devices
// below are test fixtures only; the application never shows invented data.

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Channel, Device } from "../services/api";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { useApp } from "../services/store";
import { DevicesPage } from "./Devices";
import { ChannelDialog } from "./devices/dialogs";

function dev(id: number, over: Partial<Device>): Device {
  return {
    id,
    name: `Recorder ${id}`,
    kind: "nvr",
    driver: "dahua",
    manufacturer: "Dahua",
    model: "DHI-NVR5216-EI",
    firmware: "",
    serial_number: `SN${id}`,
    host: `192.0.2.${id}`,
    http_port: 80,
    rtsp_port: 554,
    use_https: false,
    username: "admin",
    has_password: true,
    rtsp_transport: "tcp",
    group_id: null,
    enabled: true,
    status: "online",
    status_detail: "",
    last_seen_at: null,
    notes: "",
    channel_count: 16,
    created_at: "",
    updated_at: "",
    ...over,
  };
}

let devices: Device[];

beforeEach(() => {
  try {
    window.localStorage.clear();
  } catch {
    // ignore
  }
  devices = [
    dev(32, { name: "Admin Block NVR" }),
    dev(61, { name: "Entrance XVR", kind: "dvr", status: "offline", status_detail: "no response (timed out)" }),
    dev(125, { name: "Block C NVR", status: "auth_failed", status_detail: "user name or password rejected; logins paused until the device settings are changed" }),
    dev(244, { name: "Parking XVR", kind: "dvr", status: "unknown", clock_skew_secs: 95 }),
  ];
  invoke.mockReset();
  invoke.mockImplementation((cmd: string, args: Record<string, unknown>) => {
    switch (cmd) {
      case "list_devices":
        return Promise.resolve(devices);
      case "list_groups":
        return Promise.resolve([]);
      case "list_channels":
        return Promise.resolve([]);
      case "delete_devices":
        devices = devices.filter((d) => !(args.ids as number[]).includes(d.id));
        return Promise.resolve((args.ids as number[]).length);
      case "sync_device_time":
        return Promise.resolve({
          results: [
            { device_id: 32, name: "Admin Block NVR", skew_before: 95, skew_after: 1, synced: true, error: null },
            { device_id: 125, name: "Block C NVR", skew_before: null, skew_after: null, synced: false, error: "user name or password rejected" },
          ],
          synced: 1,
          failed: 1,
        });
      case "create_device":
        return Promise.reject({ code: "conflict", message: "a device with this address already exists" });
      case "import_vendor_devices":
        return Promise.resolve({
          created: [dev(70, { name: "192.0.2.70" }), dev(63, { name: "192.0.2.63", enabled: false })],
          skipped: [],
          matches: [
            { host: "192.0.2.70", name: "192.0.2.70", outcome: "matched", candidate: 2, detail: "password 2 accepted" },
            { host: "192.0.2.63", name: "192.0.2.63", outcome: "no_match", candidate: null, detail: "none of the 3 passwords was accepted" },
          ],
          candidates_ignored: 0,
        });
      default:
        return new Promise(() => undefined);
    }
  });
  useApp.setState({
    phase: "ready",
    toasts: [],
    session: {
      token: "t",
      user_id: 1,
      username: "admin",
      display_name: "Admin",
      role_name: "Administrator",
      is_admin: true,
      permissions: [],
      must_change_password: false,
      locked: false,
      idle_lock_seconds: 0,
    },
  });
});
afterEach(cleanup);

async function renderPage() {
  render(<DevicesPage />);
  await screen.findByText("Admin Block NVR");
}

describe("Device Manager", () => {
  it("shows real counts from the device list", async () => {
    await renderPage();
    const group = screen.getByRole("group", { name: "Show devices by status" });
    expect(within(group).getByRole("button", { name: /All Devices\s*4/ })).toBeTruthy();
    expect(within(group).getByRole("button", { name: /Online\s*1/ })).toBeTruthy();
    expect(within(group).getByRole("button", { name: /Offline\s*2/ })).toBeTruthy();
    expect(within(group).getByRole("button", { name: /Not checked\s*1/ })).toBeTruthy();
  });

  it("shows status as text with the backend's reason", async () => {
    await renderPage();
    expect(screen.getAllByText("no response (timed out)").length).toBeGreaterThan(0);
    expect(screen.getByText("Login rejected")).toBeTruthy();
    expect(screen.getByText("+2 min")).toBeTruthy();
  });

  it("offers Edit credentials on a device whose login was rejected", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Edit credentials of Block C NVR" }));
    const drawer = await screen.findByRole("dialog", { name: "Edit Block C NVR" });
    expect(document.activeElement).toBe(within(drawer).getByLabelText("User name"));
  });

  it("imports a SmartPSS list trying passwords in order, with password 1 required", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Import" }));
    const file = new File(['<DeviceManager version="2.0"></DeviceManager>'], "device_smartpss_list.xml", { type: "text/xml" });
    const picker = document.querySelector('input[type="file"]') as HTMLInputElement;
    await act(async () => {
      fireEvent.change(picker, { target: { files: [file] } });
    });
    await screen.findByLabelText("Password 1");
    const importButton = () => screen.getAllByRole("button", { name: "Import" }).at(-1) as HTMLButtonElement;
    expect(importButton().disabled).toBe(true);

    // Passwords 2 and 3 are optional; without password 1 nothing is imported.
    fireEvent.click(screen.getByRole("button", { name: "Add another password" }));
    fireEvent.click(screen.getByRole("button", { name: "Add another password" }));
    fireEvent.change(screen.getByLabelText("Password 2"), { target: { value: "pw-2" } });
    fireEvent.change(screen.getByLabelText("Password 3"), { target: { value: "pw-3" } });
    expect(importButton().disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Password 1"), { target: { value: "pw-1" } });
    expect(importButton().disabled).toBe(false);
    // At most four passwords can be entered.
    fireEvent.click(screen.getByRole("button", { name: "Add another password" }));
    expect(screen.queryByRole("button", { name: "Add another password" })).toBeNull();

    await act(async () => {
      fireEvent.click(importButton());
    });
    const call = invoke.mock.calls.find(([cmd]) => cmd === "import_vendor_devices");
    const request = (call?.[1] as { request: Record<string, unknown> }).request;
    expect(request.password).toBe("pw-1");
    expect(request.candidates).toEqual([{ password: "pw-2" }, { password: "pw-3" }]);

    // The result names the password each recorder took, never the password itself.
    const results = await screen.findByRole("list", { name: "Password results" });
    expect(within(results).getByText("Password 2")).toBeTruthy();
    expect(within(results).getByText("No password worked: enter it on the device")).toBeTruthy();
    expect(results.textContent).not.toContain("pw-");
  });

  it("filters by status from the header", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: /Offline\s*2/ }));
    expect(screen.queryByText("Admin Block NVR")).toBeNull();
    expect(screen.getByText("Entrance XVR")).toBeTruthy();
  });

  it("searches by IP address", async () => {
    await renderPage();
    fireEvent.change(screen.getByLabelText("Search devices"), { target: { value: "0.2.244" } });
    expect(screen.getByText("Parking XVR")).toBeTruthy();
    expect(screen.queryByText("Admin Block NVR")).toBeNull();
  });

  it("sorts by name when the header is clicked", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Name" }));
    const names = screen.getAllByRole("row").slice(1).map((r) => r.querySelectorAll("td")[2]?.textContent);
    expect(names).toEqual(["Admin Block NVR", "Block C NVR", "Entrance XVR", "Parking XVR"]);
  });

  it("deletes only after confirmation and then refreshes", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Delete Parking XVR" }));
    const dialog = screen.getByRole("dialog", { name: /Delete Parking XVR/ });
    expect(invoke).not.toHaveBeenCalledWith("delete_devices", expect.anything());
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Delete device" }));
    });
    expect(invoke).toHaveBeenCalledWith("delete_devices", expect.objectContaining({ ids: [244] }));
    await waitFor(() => expect(screen.queryByText("Parking XVR")).toBeNull());
  });

  it("supports multi-select with bulk actions", async () => {
    await renderPage();
    fireEvent.click(screen.getByLabelText("Select Admin Block NVR"));
    fireEvent.click(screen.getByLabelText("Select Entrance XVR"));
    const bar = screen.getByRole("region", { name: "Selected devices" });
    expect(within(bar).getByText("2 selected")).toBeTruthy();
    expect(within(bar).getByRole("button", { name: "Disable" })).toBeTruthy();
  });

  it("opens a context menu on right-click", async () => {
    await renderPage();
    fireEvent.contextMenu(screen.getByText("Entrance XVR"));
    const menu = screen.getByRole("menu", { name: "Actions for Entrance XVR" });
    expect(within(menu).getByRole("menuitem", { name: /Refresh from device/ })).toBeTruthy();
    expect(within(menu).getByRole("menuitem", { name: /Copy IP address/ })).toBeTruthy();
  });

  it("validates the add form and never reports success when the backend refuses", async () => {
    await renderPage();
    fireEvent.click(screen.getAllByRole("button", { name: "Add device" })[0]);
    const drawer = screen.getByRole("dialog", { name: "Add Device" });
    fireEvent.click(within(drawer).getByRole("button", { name: "Add device" }));
    expect(within(drawer).getByText("Enter a device name.")).toBeTruthy();
    expect(invoke).not.toHaveBeenCalledWith("create_device", expect.anything());

    fireEvent.change(within(drawer).getByLabelText("Device name"), { target: { value: "Library NVR" } });
    fireEvent.change(within(drawer).getByLabelText("IP address or host name"), { target: { value: "192.0.2.52" } });
    fireEvent.change(within(drawer).getByLabelText("Password"), { target: { value: "secret" } });
    await act(async () => {
      fireEvent.click(within(drawer).getByRole("button", { name: "Add device" }));
    });
    expect(invoke).toHaveBeenCalledWith("create_device", expect.anything());
    expect(await within(drawer).findByText(/Not saved: a device with this address already exists/)).toBeTruthy();
    expect(useApp.getState().toasts.some((t) => t.kind === "success")).toBe(false);
  });

  it("marks Encode Device as unavailable", async () => {
    await renderPage();
    const tab = screen.getByRole("tab", { name: /Encode Device/ });
    expect(tab.getAttribute("aria-disabled")).toBe("true");
  });

  it("syncs device time for all Dahua and Hikvision devices and reports each result", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Sync time" }));
    const dialog = screen.getByRole("dialog", { name: "Device time" });
    expect(within(dialog).getByText(/not yet tried on this site's recorders/)).toBeTruthy();
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: /Set time on 4 device/ }));
    });
    expect(invoke).toHaveBeenCalledWith("sync_device_time", expect.objectContaining({ ids: [] }));
    expect(await within(dialog).findByText("1 synced, 1 not synced.")).toBeTruthy();
    expect(within(dialog).getByText("user name or password rejected")).toBeTruthy();
    expect(within(dialog).getByText("Synced")).toBeTruthy();
  });

  it("requires a valid NTP server before sending it", async () => {
    await renderPage();
    fireEvent.click(screen.getByRole("button", { name: "Sync time" }));
    const dialog = screen.getByRole("dialog", { name: "Device time" });
    fireEvent.click(within(dialog).getByRole("radio", { name: "Use an NTP server" }));
    const send = within(dialog).getByRole("button", { name: /Use NTP on/ }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(within(dialog).getByLabelText("NTP server"), { target: { value: "time.windows.com" } });
    expect(send.disabled).toBe(false);
  });

  it("ptz_choice_saves_override", async () => {
    const channel: Channel = {
      id: 7,
      device_id: 32,
      channel_number: 1,
      name: "Gate",
      enabled: true,
      main_stream_url: "",
      sub_stream_url: "",
      onvif_main_token: "",
      onvif_sub_token: "",
      ptz_capable: false,
      ptz_manual: null,
      codec: "",
      width: 0,
      height: 0,
      status: "online",
    };
    const calls: Array<[string, unknown]> = [];
    invoke.mockImplementation((cmd: string, args: unknown) => {
      calls.push([cmd, args]);
      return Promise.resolve(channel);
    });
    const onSaved = vi.fn();
    render(<ChannelDialog device={devices[0]} channel={channel} nextNumber={2} onSaved={onSaved} onClose={() => undefined} />);
    const choice = screen.getByLabelText("PTZ") as HTMLSelectElement;
    expect(choice.value).toBe("auto");
    expect(within(choice).getAllByRole("option").map((o) => o.textContent)).toEqual(["Automatic", "Has PTZ", "No PTZ"]);
    fireEvent.change(choice, { target: { value: "yes" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
    });
    expect(calls.map((c) => c[0])).toEqual(["update_channel", "set_channel_ptz"]);
    expect(calls[1][1]).toMatchObject({ channelId: 7, value: true });
    expect(onSaved).toHaveBeenCalled();
  });

  it("does not offer the PTZ choice for a new camera", () => {
    render(<ChannelDialog device={devices[0]} channel={null} nextNumber={2} onSaved={() => undefined} onClose={() => undefined} />);
    expect(screen.queryByLabelText("PTZ")).toBeNull();
  });
});
