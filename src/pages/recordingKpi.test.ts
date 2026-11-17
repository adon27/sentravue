import { describe, expect, it } from "vitest";
import type { RecordingHealthReport } from "../services/api";
import { recordingKpi } from "./Dashboard";

type Dev = RecordingHealthReport["devices"][number];
const dev = (state: Dev["state"], n: number): Dev => ({
  device_id: n,
  device_name: `NVR ${n}`,
  driver: "dahua",
  device_status: "online",
  state,
  detail: "",
  checked_at: null,
  clock_skew_known: true,
  disk: null,
  channels: Array.from({ length: n }, (_, i) => ({ channel_id: i, channel_number: i + 1, name: `c${i}`, recording: "unknown", reason: "", last_recording_end: null, checked_at: null })),
});
const report = (devices: Dev[], ok: number, missing: number, unknown: number): RecordingHealthReport => ({
  enabled: true,
  interval_minutes: 10,
  window_minutes: 15,
  free_warn_percent: 5,
  summary: { devices: devices.length, devices_checked: 0, devices_with_problems: 0, channels_ok: ok, channels_missing: missing, channels_unknown: unknown, disk_problems: 0 },
  devices,
});

describe("Recording to NVR / DVR card", () => {
  it("says Checking while recorders are still to be reached after a start", () => {
    const k = recordingKpi(report([dev("ok", 92), dev("pending", 253)], 92, 0, 253));
    expect(k.value).toBe("Checking…");
    expect(k.sub).toBe("92 of 345 cameras checked so far, all recording");
    expect(k.checking).toBe(true);
  });

  it("says the check is starting when no recorder has been reached yet", () => {
    const k = recordingKpi(report([dev("pending", 345)], 0, 0, 345));
    expect(k.value).toBe("Checking…");
    expect(k.sub).toBe("starting the check of 345 cameras");
  });

  it("shows the count once done, and recorders skipped as not checkable", () => {
    const k = recordingKpi(report([dev("ok", 340), dev("not_checked", 5)], 340, 0, 5));
    expect(k.value).toBe("340 / 345");
    expect(k.sub).toBe("5 could not be checked");
    expect(k.checking).toBe(false);
  });

  it("puts cameras that stopped recording first, in red, even while checking", () => {
    const k = recordingKpi(report([dev("problem", 16), dev("pending", 100)], 14, 2, 100));
    expect(k.value).toBe("14 / 116");
    expect(k.sub).toBe("2 not recording, 100 still to check");
    expect(k.tone).toBe("crit");
  });
});
