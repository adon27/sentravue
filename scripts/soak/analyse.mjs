// Analysis of a Sentravue soak-test CSV (written by monitor.mjs).
//
// The question a soak test answers: does anything grow without bound, and
// does the application stay up? Memory and handles are judged by their
// trend (least-squares slope per day) after a warm-up period, because a
// video application's memory rises at start and then levels off.

/** Least-squares slope of y over x. Returns 0 for fewer than two points. */
export function slope(xs, ys) {
  const n = xs.length;
  if (n < 2) return 0;
  const mx = xs.reduce((a, b) => a + b, 0) / n;
  const my = ys.reduce((a, b) => a + b, 0) / n;
  let num = 0;
  let den = 0;
  for (let i = 0; i < n; i++) {
    num += (xs[i] - mx) * (ys[i] - my);
    den += (xs[i] - mx) ** 2;
  }
  return den === 0 ? 0 : num / den;
}

/** Parses the CSV written by monitor.mjs into row objects (numbers where possible). */
export function parseCsv(text) {
  const lines = text.split(/\r?\n/).filter((l) => l.trim() !== "");
  if (lines.length === 0) return [];
  const header = lines[0].split(",");
  return lines.slice(1).map((line) => {
    const cells = line.split(",");
    const row = {};
    header.forEach((h, i) => {
      const v = cells[i] ?? "";
      row[h] = v !== "" && !Number.isNaN(Number(v)) ? Number(v) : v;
    });
    return row;
  });
}

/** Limits for a pass. Generous on purpose: they catch leaks, not noise. */
export const LIMITS = {
  warmupHours: 1,
  engineMbPerDay: 20,
  webviewMbPerDay: 60,
  handlesPerDay: 500,
};

/**
 * Summarises soak rows. Returns { verdict: "pass" | "fail" | "too short",
 * reasons: string[], facts: {...} }.
 */
export function summarise(rows, limits = LIMITS) {
  const reasons = [];
  if (rows.length < 3) {
    return { verdict: "too short", reasons: ["fewer than three samples"], facts: {} };
  }
  const t0 = Date.parse(rows[0].time);
  const hours = (r) => (Date.parse(r.time) - t0) / 3_600_000;
  const span = hours(rows[rows.length - 1]);
  const up = rows.filter((r) => r.engine_running === 1);
  const settled = up.filter((r) => hours(r) >= limits.warmupHours);
  const days = (r) => hours(r) / 24;

  const engine = slope(settled.map(days), settled.map((r) => r.engine_private_mb));
  const webview = slope(settled.map(days), settled.map((r) => r.webview_private_mb));
  const handles = slope(settled.map(days), settled.map((r) => r.engine_handles + r.webview_handles));
  const restarts = rows.reduce((n, r) => n + (r.engine_restarted || 0), 0);
  const down = rows.filter((r) => r.engine_running !== 1).length;
  const panics = rows.reduce((n, r) => n + (r.log_panics || 0), 0);
  const errors = rows.reduce((n, r) => n + (r.log_errors || 0), 0);
  const reconnects = rows.reduce((n, r) => n + (r.log_stream_ended || 0), 0);
  const maxWebview = Math.max(0, ...up.map((r) => r.webview_private_mb || 0));
  const maxEngine = Math.max(0, ...up.map((r) => r.engine_private_mb || 0));

  if (span < limits.warmupHours + 2) reasons.push(`only ${span.toFixed(1)} h of data; run for days`);
  if (restarts > 0) reasons.push(`the application restarted ${restarts} time(s)`);
  if (down > 0) reasons.push(`the application was not running in ${down} sample(s)`);
  if (panics > 0) reasons.push(`${panics} panic(s) in the log`);
  if (engine > limits.engineMbPerDay) reasons.push(`engine memory grows ${engine.toFixed(1)} MB/day`);
  if (webview > limits.webviewMbPerDay) reasons.push(`WebView memory grows ${webview.toFixed(1)} MB/day`);
  if (handles > limits.handlesPerDay) reasons.push(`handles grow ${handles.toFixed(0)}/day`);

  const tooShort = span < limits.warmupHours + 2;
  const failed = reasons.some((r) => !r.startsWith("only "));
  return {
    verdict: failed ? "fail" : tooShort ? "too short" : "pass",
    reasons,
    facts: {
      hours: Number(span.toFixed(1)),
      samples: rows.length,
      engine_mb_per_day: Number(engine.toFixed(1)),
      webview_mb_per_day: Number(webview.toFixed(1)),
      handles_per_day: Math.round(handles),
      engine_private_mb_max: maxEngine,
      webview_private_mb_max: maxWebview,
      restarts,
      samples_not_running: down,
      panics,
      log_errors: errors,
      stream_reconnections: reconnects,
    },
  };
}
