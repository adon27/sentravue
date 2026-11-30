// Soak-test monitor for Sentravue: watches an installed, running Sentravue
// from outside for hours or days and writes one CSV row per sample.
//
// It records, for Sentravue.exe and the WebView2 processes it started:
// private memory (the best leak signal), working set, handles, threads;
// whether the application is running and whether it restarted; and counts
// of log lines since the previous sample (stream reconnections, device
// status changes, errors, panics). It needs no password and changes
// nothing; it only reads process information and the log folder.
//
// Usage (PowerShell or cmd, on the workstation under test):
//   node scripts/soak/monitor.mjs --hours 72 --interval 300 --out soak-72h.csv
//   node scripts/soak/monitor.mjs --summary soak-72h.csv
//
// Options: --hours H (default 72), --interval S seconds (default 300),
// --out FILE (default soak-<date>.csv), --logs DIR (default
// %ProgramData%\Sentravue\logs). Stop early with Ctrl+C; the summary is
// printed either way. See docs/SOAK-TEST.md for the procedure.

import { execFileSync } from "node:child_process";
import { appendFileSync, existsSync, readFileSync, readdirSync, statSync, openSync, readSync, closeSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseCsv, summarise } from "./analyse.mjs";

const args = process.argv.slice(2);
const opt = (name, def) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && args[i + 1] ? args[i + 1] : def;
};

function printSummary(file) {
  const s = summarise(parseCsv(readFileSync(file, "utf8")));
  console.log(`\nSoak summary for ${file}: ${s.verdict.toUpperCase()}`);
  for (const [k, v] of Object.entries(s.facts)) console.log(`  ${k}: ${v}`);
  for (const r of s.reasons) console.log(`  - ${r}`);
  return s;
}

if (args.includes("--summary")) {
  const s = printSummary(opt("summary"));
  process.exit(s.verdict === "fail" ? 1 : 0);
}

const hours = Number(opt("hours", "72"));
const interval = Number(opt("interval", "300"));
const out = opt("out", `soak-${new Date().toISOString().slice(0, 10)}.csv`);
const logDir = opt("logs", join(process.env.ProgramData ?? "C:\\ProgramData", "Sentravue", "logs"));

const COLUMNS = [
  "time",
  "engine_running",
  "engine_pid",
  "engine_restarted",
  "engine_private_mb",
  "engine_working_mb",
  "engine_handles",
  "engine_threads",
  "webview_processes",
  "webview_private_mb",
  "webview_working_mb",
  "webview_handles",
  "log_stream_ended",
  "log_device_status",
  "log_errors",
  "log_panics",
];

/** Sentravue.exe and its descendant processes, with memory and handles. */
function processes() {
  const script =
    "Get-CimInstance Win32_Process | ForEach-Object { '{0}|{1}|{2}|{3}|{4}|{5}|{6}' -f " +
    "$_.ProcessId, $_.ParentProcessId, $_.Name, $_.PrivatePageCount, $_.WorkingSetSize, $_.HandleCount, $_.ThreadCount }";
  const text = execFileSync("powershell", ["-NoProfile", "-Command", script], { encoding: "utf8", maxBuffer: 64 << 20 });
  const all = text
    .split(/\r?\n/)
    .filter(Boolean)
    .map((l) => {
      const [pid, ppid, name, priv, ws, handles, threads] = l.split("|");
      return { pid: +pid, ppid: +ppid, name, priv: +priv, ws: +ws, handles: +handles, threads: +threads };
    });
  const engine = all.find((p) => p.name.toLowerCase() === "sentravue.exe");
  if (!engine) return { engine: null, children: [] };
  const ids = new Set([engine.pid]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const p of all) {
      if (ids.has(p.ppid) && !ids.has(p.pid)) {
        ids.add(p.pid);
        grew = true;
      }
    }
  }
  return { engine, children: all.filter((p) => p.pid !== engine.pid && ids.has(p.pid)) };
}

// Log lines are counted incrementally: only text appended since last time.
const offsets = new Map();
function logCounts() {
  const counts = { stream: 0, device: 0, errors: 0, panics: 0 };
  if (!existsSync(logDir)) return counts;
  for (const name of readdirSync(logDir).filter((n) => n.startsWith("sentravue") && n.endsWith(".log"))) {
    const path = join(logDir, name);
    const size = statSync(path).size;
    const from = offsets.get(path) ?? (first ? size : 0); // the first sample only sets the baseline
    if (size <= from) {
      offsets.set(path, size);
      continue;
    }
    const fd = openSync(path, "r");
    const buf = Buffer.alloc(size - from);
    readSync(fd, buf, 0, buf.length, from);
    closeSync(fd);
    offsets.set(path, size);
    for (const line of buf.toString("utf8").split(/\r?\n/)) {
      if (line.includes("stream connection ended")) counts.stream++;
      if (line.includes("device status changed")) counts.device++;
      if (/\bERROR\b/.test(line)) counts.errors++;
      if (line.includes(" panic")) counts.panics++;
    }
  }
  return counts;
}

const mb = (bytes) => Math.round(bytes / 1048576);
let first = true;
let lastPid = null;

function sample() {
  const { engine, children } = processes();
  const logs = logCounts();
  const webview = children.filter((p) => p.name.toLowerCase() === "msedgewebview2.exe");
  const sum = (list, key) => list.reduce((a, p) => a + p[key], 0);
  const restarted = engine && lastPid !== null && engine.pid !== lastPid ? 1 : 0;
  if (engine) lastPid = engine.pid;
  const row = {
    time: new Date().toISOString(),
    engine_running: engine ? 1 : 0,
    engine_pid: engine?.pid ?? "",
    engine_restarted: restarted,
    engine_private_mb: engine ? mb(engine.priv) : "",
    engine_working_mb: engine ? mb(engine.ws) : "",
    engine_handles: engine?.handles ?? "",
    engine_threads: engine?.threads ?? "",
    webview_processes: webview.length,
    webview_private_mb: mb(sum(webview, "priv")),
    webview_working_mb: mb(sum(webview, "ws")),
    webview_handles: sum(webview, "handles"),
    log_stream_ended: logs.stream,
    log_device_status: logs.device,
    log_errors: logs.errors,
    log_panics: logs.panics,
  };
  appendFileSync(out, COLUMNS.map((c) => row[c]).join(",") + "\n");
  first = false;
  const status = engine
    ? `engine ${row.engine_private_mb} MB, WebView ${row.webview_private_mb} MB (${webview.length} proc), handles ${row.engine_handles}+${row.webview_handles}`
    : "Sentravue IS NOT RUNNING";
  console.log(`${row.time}  ${status}${restarted ? "  RESTARTED" : ""}`);
}

if (!existsSync(out)) writeFileSync(out, COLUMNS.join(",") + "\n");
console.log(`Soak monitor: ${hours} h, every ${interval} s, writing ${out}; logs from ${logDir}`);
const end = Date.now() + hours * 3_600_000;
const finish = () => {
  printSummary(out);
  process.exit(0);
};
process.on("SIGINT", finish);
sample();
const timer = setInterval(() => {
  if (Date.now() >= end) {
    clearInterval(timer);
    finish();
    return;
  }
  try {
    sample();
  } catch (e) {
    console.error(`sample failed: ${e.message}`);
  }
}, interval * 1000);
