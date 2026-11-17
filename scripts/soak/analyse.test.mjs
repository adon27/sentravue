// Run with: node --test scripts/soak/analyse.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { parseCsv, slope, summarise } from "./analyse.mjs";

const header =
  "time,engine_running,engine_pid,engine_restarted,engine_private_mb,engine_working_mb,engine_handles,engine_threads," +
  "webview_processes,webview_private_mb,webview_working_mb,webview_handles,log_stream_ended,log_device_status,log_errors,log_panics";

/** Builds a CSV of hourly samples; f(hour) returns overrides. */
function csv(hours, f = () => ({})) {
  const t0 = Date.parse("2026-11-20T00:00:00Z");
  const rows = [];
  for (let h = 0; h <= hours; h++) {
    const r = {
      time: new Date(t0 + h * 3_600_000).toISOString(),
      engine_running: 1,
      engine_pid: 100,
      engine_restarted: 0,
      engine_private_mb: 60,
      engine_working_mb: 80,
      engine_handles: 900,
      engine_threads: 40,
      webview_processes: 6,
      webview_private_mb: 700,
      webview_working_mb: 900,
      webview_handles: 3000,
      log_stream_ended: 0,
      log_device_status: 0,
      log_errors: 0,
      log_panics: 0,
      ...f(h),
    };
    rows.push(header.split(",").map((c) => r[c]).join(","));
  }
  return parseCsv([header, ...rows].join("\n"));
}

test("slope of a straight line", () => {
  assert.equal(slope([0, 1, 2, 3], [5, 7, 9, 11]), 2);
  assert.equal(slope([1], [1]), 0);
});

test("flat memory over three days passes", () => {
  const s = summarise(csv(72));
  assert.equal(s.verdict, "pass", s.reasons.join("; "));
  assert.equal(s.facts.engine_mb_per_day, 0);
});

test("warm-up growth is ignored, steady growth is not", () => {
  // Rises in the first hour, then flat: a normal start.
  const warm = summarise(csv(72, (h) => (h === 0 ? { webview_private_mb: 300 } : {})));
  assert.equal(warm.verdict, "pass", warm.reasons.join("; "));
  // WebView grows 5 MB an hour = 120 MB/day: a leak.
  const leak = summarise(csv(72, (h) => ({ webview_private_mb: 700 + 5 * h })));
  assert.equal(leak.verdict, "fail");
  assert.ok(leak.reasons.some((r) => r.includes("WebView memory grows")));
});

test("restarts, downtime and panics fail the run", () => {
  const s = summarise(
    csv(48, (h) => (h === 10 ? { engine_restarted: 1 } : h === 20 ? { engine_running: 0, log_panics: 1 } : {})),
  );
  assert.equal(s.verdict, "fail");
  assert.equal(s.facts.restarts, 1);
  assert.equal(s.facts.panics, 1);
});

test("a short run is reported as too short, not as a pass", () => {
  assert.equal(summarise(csv(2)).verdict, "too short");
});
