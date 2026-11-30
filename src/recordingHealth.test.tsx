// @vitest-environment jsdom
// Home "Recording" card (recording_health) and the Diagnostics backup card.
// Backend responses are fixtures shaped like src-tauri/src/recording_health.rs
// and src-tauri/src/backup.rs.

import { act, cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));

import type { Diagnostics, RecordingHealthReport } from "./services/api";
import { DashboardPage, recordingProblems } from "./pages/Dashboard";
import { SettingsPage } from "./pages/Settings";
import { useApp } from "./services/store";
import { eventKindLabel } from "./services/format";

const pending = () => new Promise(() => undefined);

const dashboard = {
  devices: { total: 1, online: 1, offline: 0, other: 0 },
  recorders: { total: 1, online: 1, offline: 0, other: 0 },
  channels: { total: 2, online: 2, offline: 0, other: 0 },
  active_streams: 0, live_streams: 0, viewers: 0, max_viewers: 64, total_bitrate_kbps: 0, recordings_active: 0,
  storage: [],
  events: { unacknowledged: 0, unacknowledged_critical: 0, last_24h: 0 },
  recent_events: [],
  health: { uptime_secs: 60, database_ok: true, cpu_percent: 1, logical_cpus: 8, memory_total_bytes: 16e9, memory_available_bytes: 9e9, process_memory_bytes: 60e6, signed_in_users: 1, version: "0.1.0" },
};

const report: RecordingHealthReport = {
  enabled: true,
  interval_minutes: 10,
  window_minutes: 30,
  free_warn_percent: 5,
  summary: { devices: 1, devices_checked: 1, devices_with_problems: 1, channels_ok: 1, channels_missing: 1, channels_unknown: 0, disk_problems: 1 },
  devices: [
    {
      device_id: 1,
      device_name: "Hostel XVR",
      driver: "dahua",
      device_status: "online",
      state: "problem",
      detail: "",
      checked_at: "2026-11-17T09:00:00",
      clock_skew_known: true,
      disk: { status: "error", detail: "Disk 1 reports an error", total_bytes: 4e12, free_bytes: 1e12, free_percent: 25, overwrite: true, disks: [] },
      channels: [
        { channel_id: 10, channel_number: 1, name: "Main gate", recording: "ok", reason: "", last_recording_end: "2026-11-17T09:00:00", checked_at: "2026-11-17T09:00:00" },
        { channel_id: 11, channel_number: 2, name: "Back gate", recording: "missing", reason: "No recording in the last 30 minutes", last_recording_end: "2026-11-17T06:15:00", checked_at: "2026-11-17T09:00:00" },
      ],
    },
  ],
};

function signIn(permissions: string[], is_admin = false) {
  useApp.setState({
    phase: "ready",
    page: "dashboard",
    toasts: [],
    session: { token: "t", user_id: 1, username: "a", display_name: "A", role_name: "Operator", is_admin, permissions, must_change_password: false, locked: false, idle_lock_seconds: 0 },
  });
}

beforeEach(() => {
  invoke.mockReset();
  signIn(["live.view", "playback.view", "events.view"]);
});
afterEach(cleanup);

function backend(health: RecordingHealthReport) {
  invoke.mockImplementation((cmd: string) => {
    if (cmd === "dashboard") return Promise.resolve(dashboard);
    if (cmd === "recording_health") return Promise.resolve(health);
    return pending();
  });
}

describe("Home recording card", () => {
  it("lists cameras that are not recording first, then recorder disk problems", () => {
    const p = recordingProblems(report);
    expect(p.map((x) => [x.what, x.recorder])).toEqual([
      ["Back gate", "Hostel XVR"],
      ["Disk error", "Hostel XVR"],
    ]);
    expect(p[0].lastEnd).toBe("2026-11-17T06:15:00");
  });

  it("does not report a full disk that overwrites as a problem", () => {
    const ok = { ...report, devices: [{ ...report.devices[0], state: "ok" as const, disk: { ...report.devices[0].disk!, status: "full_overwriting" as const }, channels: [report.devices[0].channels[0]] }] };
    expect(recordingProblems(ok)).toEqual([]);
  });

  it("shows counts and each problem with its reason", async () => {
    backend(report);
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    const card = await screen.findByRole("region", { name: "Recording" });
    expect(within(card).getByText("Not recording").previousElementSibling?.textContent).toBe("1");
    expect(within(card).getAllByText("Recording").at(-1)!.previousElementSibling?.textContent).toBe("1");
    const list = within(card).getByRole("list", { name: "Recording problems" });
    expect(list.textContent).toMatch(/Back gate.*Hostel XVR.*No recording in the last 30 minutes.*last recording ended/);
    expect(list.textContent).toMatch(/Disk error.*Disk 1 reports an error/);
  });

  it("says when the check is turned off", async () => {
    backend({ ...report, enabled: false });
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    expect(await screen.findByText(/The recording check is turned off/)).toBeTruthy();
  });

  it("is not shown to users without live or playback permission", async () => {
    signIn(["events.view"]);
    backend(report);
    await act(async () => {
      render(<DashboardPage eventTick={0} />);
    });
    await screen.findByText("Welcome to");
    expect(screen.queryByRole("region", { name: "Recording" })).toBeNull();
    expect(invoke.mock.calls.some(([c]) => c === "recording_health")).toBe(false);
  });

  it("gives the recording events labels", () => {
    for (const k of ["recording_missing", "recording_restored", "recorder_disk_error", "recorder_disk_full", "recorder_no_disk", "recorder_disk_ok"]) expect(eventKindLabel(k)).not.toBe(k);
  });
});

describe("Diagnostics backup card", () => {
  it("shows the last backups, a failure, and files left after a restore", async () => {
    signIn([], true);
    const diag: Diagnostics = {
      health: dashboard.health as Diagnostics["health"],
      data_dir: "D:\\Sentravue",
      log_dir: "D:\\Sentravue\\logs",
      database_size_bytes: 1e6,
      media_port: 8899,
      engine: { sessions: 0, viewers: 0, max_viewers: 64, total_bitrate_kbps: 0, streams: [] } as unknown as Diagnostics["engine"],
      storage: [],
      audit_chain_intact: true,
      audit_records: 3,
      backup: {
        last_backup_at: "2026-11-17T02:00:00",
        last_backup_name: "auto-20261117-020000.db",
        last_automatic_backup_at: "2026-11-17T02:00:00",
        backup_count: 4,
        daily_at: "02:00",
        keep: 7,
        last_error: { at: "2026-11-16T02:00:00", error: "Disk is full" },
        orphan_recordings: { scanned_at: "2026-11-17T08:00:00", files: 2, bytes: 2e9, examples: ["D:\\rec\\a.mp4"], missing_files: 0 },
      },
    };
    invoke.mockImplementation((cmd: string) => (cmd === "diagnostics" ? Promise.resolve(diag) : pending()));
    useApp.setState({ settingsSection: "diagnostics" });
    await act(async () => {
      render(<SettingsPage />);
    });
    const card = (await screen.findByText("Last automatic backup")).closest("dl")!;
    expect(card.textContent).toMatch(/Daily at 02:00, keeping 7/);
    expect(card.textContent).toMatch(/Last automatic backup failed.*Disk is full/);
    expect(card.textContent).toMatch(/2 recording file\(s\).*not in the database/);
  });
});
