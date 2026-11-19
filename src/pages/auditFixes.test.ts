// Small rules behind the usability and safety fixes (audit of the pages
// other than Live View and Playback): confirmation texts, Home health,
// warnings before data is lost, readable names.

import { describe, expect, it } from "vitest";
import type { DeviceGroup, RecordingHealthReport, Role, StorageLocation } from "../services/api";
import { systemHealth } from "./Dashboard";
import { acknowledgeAllQuestion } from "./Events";
import { auditActionLabel, optionLabel } from "./Settings";
import { saveWarnings } from "./Storage";
import { placeRolesText } from "./devices/OrganiseCameras";
import { largestSkew } from "./devices/TimeSync";
import { permissionsFor, PRESET_NAME } from "./users/RestrictedUserDialog";

const recording = (missing: number, disk = 0, enabled = true): RecordingHealthReport => ({
  enabled,
  interval_minutes: 10,
  window_minutes: 15,
  free_warn_percent: 5,
  summary: { devices: 1, devices_checked: 1, devices_with_problems: 0, channels_ok: 10, channels_missing: missing, channels_unknown: 0, disk_problems: disk },
  devices: [],
});

describe("Events: Acknowledge all (B1)", () => {
  it("states the count and the critical count", () => {
    expect(acknowledgeAllQuestion(12, 3, false, false)).toBe("Acknowledge 12 open events (3 critical)?");
    expect(acknowledgeAllQuestion(1, 0, false, false)).toBe("Acknowledge 1 open event (0 critical)?");
  });
  it("says when only filtered events are acknowledged, and when the count is capped", () => {
    expect(acknowledgeAllQuestion(4, 1, false, true)).toBe("Acknowledge 4 open events (1 critical)? Only events that match the filters.");
    expect(acknowledgeAllQuestion(1000, 40, true, false)).toBe("Acknowledge 1000+ open events (at least 40 critical)?");
  });
});

describe("Home: System healthy (B4)", () => {
  const ok = { databaseOk: true, unreachableStorage: 0, recordersOffline: 0, recording: recording(0) };
  it("is healthy only with nothing wrong", () => {
    expect(systemHealth(ok)).toEqual({ healthy: true, reasons: [] });
    expect(systemHealth({ ...ok, recording: null }).healthy).toBe(true);
  });
  it("needs attention when recorders are offline, with the reason", () => {
    expect(systemHealth({ ...ok, recordersOffline: 2 })).toEqual({ healthy: false, reasons: ["2 recorders offline"] });
    expect(systemHealth({ ...ok, recordersOffline: 1 }).reasons).toEqual(["1 recorder offline"]);
  });
  it("needs attention when cameras are not recording or a recorder disk fails", () => {
    expect(systemHealth({ ...ok, recording: recording(3) }).reasons).toEqual(["3 cameras not recording"]);
    expect(systemHealth({ ...ok, recording: recording(0, 1) }).reasons).toEqual(["1 recorder disk problem"]);
    // A switched-off check says nothing either way.
    expect(systemHealth({ ...ok, recording: recording(3, 0, false) }).healthy).toBe(true);
  });
  it("still reports the database and storage", () => {
    expect(systemHealth({ ...ok, databaseOk: false, unreachableStorage: 1 }).reasons).toEqual(["Database not responding", "1 storage location not reachable"]);
  });
});

describe("Storage: warnings before saving (S3)", () => {
  const loc = (id: number, enabled: boolean, retention_days = 30): StorageLocation => ({
    id,
    name: `Disk ${id}`,
    path: `D:\\CCTV${id}`,
    enabled,
    min_free_gb: 10,
    retention_days,
    total_bytes: 100,
    free_bytes: 50,
    recordings: 0,
    recorded_bytes: 0,
    oldest_recording: null,
  });
  const input = (l: StorageLocation) => ({ name: l.name, min_free_gb: l.min_free_gb, retention_days: l.retention_days, enabled: l.enabled });
  it("warns when fewer days are kept", () => {
    const a = loc(1, true, 30);
    expect(saveWarnings([a], 1, { ...input(a), retention_days: 7 })).toEqual([
      'Recordings in "Disk 1" older than 7 days are deleted at the next cleanup (now kept 30 days).',
    ]);
    expect(saveWarnings([a], 1, { ...input(a), retention_days: 60 })).toEqual([]);
  });
  it("warns when the only location in use is turned off", () => {
    const a = loc(1, true);
    expect(saveWarnings([a], 1, { ...input(a), enabled: false })).toEqual(["No other location is in use: local recording stops."]);
    expect(saveWarnings([a, loc(2, true)], 1, { ...input(a), enabled: false })).toEqual([]);
    expect(saveWarnings([], null, { ...input(a), enabled: false })).toEqual([]);
  });
});

describe("Organise: deleting a place (B3)", () => {
  const groups: DeviceGroup[] = [
    { id: 1, name: "Block A", kind: "building", parent_id: null, sort_order: 0 } as DeviceGroup,
    { id: 2, name: "Floor 1", kind: "floor", parent_id: 1, sort_order: 0 } as DeviceGroup,
    { id: 3, name: "Gate", kind: "gate", parent_id: null, sort_order: 0 } as DeviceGroup,
  ];
  const role = (name: string, group_ids: number[], permissions = ["live.view"]): Role => ({ id: group_ids[0] ?? 0, name, description: "", is_builtin: false, permissions, channel_ids: [], group_ids, user_count: 1 });
  it("names the roles that lose cameras, including places inside", () => {
    expect(placeRolesText(1, groups, [role("Guards A", [2]), role("Gate", [3])])).toBe('Role "Guards A" loses access to its cameras.');
    expect(placeRolesText(1, groups, [role("Guards A", [1]), role("Floor 1", [2])])).toBe('Roles "Guards A", "Floor 1" lose access to its cameras.');
    expect(placeRolesText(3, groups, [role("Everything", [3], ["channels.all"])])).toBe("No role uses this place.");
  });
  it("falls back to a general warning without the role list", () => {
    expect(placeRolesText(1, groups, null)).toBe("Roles that use this place lose access to its cameras.");
  });
});

describe("readable names", () => {
  it("names audit actions in words, keeping unknown ones readable", () => {
    expect(auditActionLabel("auth.login")).toBe("Signed in");
    expect(auditActionLabel("event.acknowledge_all")).toBe("Events acknowledged (all)");
    expect(auditActionLabel("something.new_thing")).toBe("Something new thing");
    // Under "device." so the Devices filter lists it.
    expect(auditActionLabel("device.channel_ptz")).toBe("Camera PTZ setting changed");
  });
  it("names choice settings in words", () => {
    expect(optionLabel("prefer-hardware")).toBe("Prefer hardware (GPU)");
    expect(optionLabel("off")).toBe("Off");
    expect(optionLabel("dark")).toBe("Dark");
    expect(optionLabel("02:00")).toBe("02:00");
    expect(optionLabel("stretch")).toBe("Stretch to fill (as SmartPSS)");
    expect(optionLabel("original")).toBe("Original shape");
    expect(optionLabel("crop")).toBe("Crop to fill");
  });
  it("names the export preset correctly (S10)", () => {
    expect(PRESET_NAME.live_playback_export).toBe("Live view, playback and export");
    expect(permissionsFor("live_playback_export", false)).toContain("export.video");
  });
});

describe("Time sync: largest known difference (S8)", () => {
  it("picks the device furthest from this computer's clock", () => {
    expect(largestSkew([{ name: "A", clock_skew_secs: 5 }, { name: "B", clock_skew_secs: -90 }, { name: "C", clock_skew_secs: null }])).toEqual({ name: "B", secs: -90 });
    expect(largestSkew([{ name: "A", clock_skew_secs: null }])).toBeNull();
  });
});
