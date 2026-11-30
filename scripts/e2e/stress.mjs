// Stress measurement for Sentravue live view against the camera simulator.
//
// For each stage (number of simultaneous cameras) it launches a fresh
// simulator and application, fills a grid, lets it run, and records:
//   - tiles rendering video, and the rendered frame rate per tile (as
//     reported by the render workers in each tile's overlay),
//   - whole-computer CPU load (measured by this script),
//   - memory of the Sentravue engine process and of its WebView2 processes.
//
// Usage:  node scripts/e2e/stress.mjs [stages...]      e.g. 4 16 64
//         SENTRAVUE_EXE=<path> selects the binary (default: release build).
//
// The simulator sends uncompressed (I_PCM) 320x240 pictures at 10 fps:
// high bitrate, trivial decode. Results show how the pipeline scales; they
// do not predict performance with real camera streams.

import { spawn, execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync, mkdirSync } from "node:fs";
import os from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const release = join(root, "src-tauri", "target", "release", "Sentravue.exe");
const exe = process.env.SENTRAVUE_EXE ?? (existsSync(release) ? release : join(root, "src-tauri", "target", "debug", "Sentravue.exe"));
const simExe = join(root, "tests", "camsim", "target", "release", "camsim.exe");
const stages = process.argv.slice(2).map(Number).filter((n) => n > 0);
if (stages.length === 0) stages.push(4, 16, 64);
const outDir = join(root, "scripts", "e2e", "out");
mkdirSync(outDir, { recursive: true });
const DEBUG_PORT = 9334;
const RTSP_PORT = 18654;
const ONVIF_PORT = 18680;
const PASSWORD = "stress-admin-password-1";
const CAMERA_PASSWORD = "stress-camera-password-1";
const WARMUP_MS = 20_000;
const SAMPLES = 6;
const SAMPLE_MS = 5_000;

for (const f of [exe, simExe]) {
  if (!existsSync(f)) {
    console.error(`missing ${f}\nbuild with: (cd tests/camsim && cargo build --release) and npx tauri build`);
    process.exit(2);
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function cpuTimes() {
  let idle = 0;
  let total = 0;
  for (const c of os.cpus()) {
    idle += c.times.idle;
    total += c.times.user + c.times.nice + c.times.sys + c.times.irq + c.times.idle;
  }
  return { idle, total };
}

/** Working set (MB) of a process and all of its descendants, by name. */
function memoryMb(rootPid) {
  const script =
    `$all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name, WorkingSetSize; ` +
    `$ids = New-Object System.Collections.Generic.HashSet[int]; [void]$ids.Add(${rootPid}); ` +
    `do { $n = $ids.Count; foreach ($p in $all) { if ($ids.Contains([int]$p.ParentProcessId)) { [void]$ids.Add([int]$p.ProcessId) } } } while ($ids.Count -ne $n); ` +
    `$all | Where-Object { $ids.Contains([int]$_.ProcessId) } | Group-Object Name | ForEach-Object { '{0}={1}' -f $_.Name, [math]::Round(($_.Group | Measure-Object WorkingSetSize -Sum).Sum / 1MB) }`;
  const out = execFileSync("powershell", ["-NoProfile", "-Command", script], { encoding: "utf8" });
  const result = {};
  for (const line of out.split(/\r?\n/)) {
    const [name, mb] = line.split("=");
    if (name && mb) result[name.trim()] = Number(mb);
  }
  return result;
}

async function runStage(n) {
  const dataDir = mkdtempSync(join(os.tmpdir(), "sentravue-stress-"));
  const procs = [];
  const start = (path, argv, env = {}) => {
    const c = spawn(path, argv, { env: { ...process.env, ...env }, stdio: "ignore" });
    procs.push(c);
    return c;
  };
  let ws;
  try {
    start(simExe, ["--channels", String(n), "--rtsp-port", String(RTSP_PORT), "--onvif-port", String(ONVIF_PORT), "--pass", CAMERA_PASSWORD]);
    const app = start(exe, [], { SENTRAVUE_DATA_DIR: dataDir, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG_PORT}` });

    const deadline = Date.now() + 40_000;
    while (!ws && Date.now() < deadline) {
      try {
        const targets = await (await fetch(`http://127.0.0.1:${DEBUG_PORT}/json`)).json();
        const page = targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
        if (page) {
          ws = new WebSocket(page.webSocketDebuggerUrl);
          await new Promise((res, rej) => {
            ws.onopen = res;
            ws.onerror = rej;
          });
        }
      } catch {
        ws = undefined;
      }
      if (!ws) await sleep(300);
    }
    if (!ws) throw new Error("application window did not appear");

    let id = 1;
    const pending = new Map();
    ws.onmessage = (ev) => {
      const m = JSON.parse(ev.data);
      if (m.id && pending.has(m.id)) {
        pending.get(m.id)(m);
        pending.delete(m.id);
      }
    };
    const send = (method, params = {}) =>
      new Promise((res, rej) => {
        const mine = id++;
        pending.set(mine, (m) => (m.error ? rej(new Error(m.error.message)) : res(m.result)));
        ws.send(JSON.stringify({ id: mine, method, params }));
      });
    const evaluate = async (expression) => {
      const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
      return r.result.value;
    };
    const waitFor = async (what, expression, timeout = 60_000) => {
      const end = Date.now() + timeout;
      let last;
      while (Date.now() < end) {
        try {
          last = await evaluate(expression);
          if (last) return last;
        } catch (e) {
          last = String(e);
        }
        await sleep(250);
      }
      throw new Error(`timed out: ${what} (${JSON.stringify(last)})`);
    };
    await send("Runtime.enable");
    await waitFor("page", "document.readyState === 'complete' && !!document.getElementById('root')?.firstChild");
    await evaluate(`window.__e2e = {
      click(text, selector = "button, [role=tab]") {
        const el = [...document.querySelectorAll(selector)].find((e) => e.textContent.trim() === text || e.getAttribute("aria-label") === text || e.title === text);
        if (!el) return false; el.click(); return true;
      },
      fill(label, value) {
        const l = [...document.querySelectorAll("label")].find((x) => x.querySelector("span")?.textContent.trim() === label);
        const el = l?.querySelector("input, select") ?? document.querySelector('[aria-label="' + label + '"]');
        if (!el) return false;
        const proto = el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(proto, "value").set.call(el, String(value));
        el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }));
        return true;
      },
      text() { return document.body.innerText; },
    }`);
    const click = (t, s) => waitFor(`click ${t}`, `__e2e.click(${JSON.stringify(t)}${s ? `, ${JSON.stringify(s)}` : ""})`);
    const fill = (l, v) => waitFor(`fill ${l}`, `__e2e.fill(${JSON.stringify(l)}, ${JSON.stringify(v)})`);
    // The same script drives the original UI and the redesigned one, so a
    // control may be found under either of two names.
    const clickAny = (names) => waitFor(`click ${names[0]}`, names.map((t) => `__e2e.click(${JSON.stringify(t)})`).join(" || "));
    const fillAny = (labels, v) => waitFor(`fill ${labels[0]}`, labels.map((l) => `__e2e.fill(${JSON.stringify(l)}, ${JSON.stringify(v)})`).join(" || "));
    const see = (t, timeout) => waitFor(`text ${t}`, `__e2e.text().includes(${JSON.stringify(t)})`, timeout);

    // Setup, viewer limit, device.
    await see("Create the administrator account");
    await fill("Password", PASSWORD);
    await fill("Confirm password", PASSWORD);
    await click("Create account and continue");
    await waitFor("shell", "!!document.querySelector('nav[aria-label=Main]')");
    await click("Settings", "nav button");
    await fill("Maximum simultaneous live streams", Math.max(64, n));
    if (n > 64) {
      await click("Save");
      await see("updated");
    }
    await click("Devices", "nav button");
    await click("Add device");
    await fillAny(["Device name", "Name"], "Stress NVR");
    await fill("Integration", "onvif");
    await fill("IP address or host name", "127.0.0.1");
    await fill("HTTP port", ONVIF_PORT);
    await fill("RTSP port", RTSP_PORT);
    await fill("Password", CAMERA_PASSWORD);
    await click("Add device", "[role=dialog] button");
    await see("Read channels from device");
    await click("Read channels from device");
    await see(`Channels (${n})`, 60_000);

    // Grid.
    await click("Live View", "nav button");
    await see("Channel 01");
    const side = Math.ceil(Math.sqrt(n));
    await clickAny(["Custom", "Custom grid (rows × columns)"]);
    await fill("Rows", side);
    await fill("Columns", side);
    await click("Apply");
    // Force sub streams so every stage decodes the same kind of stream.
    await fill("Stream selection", "sub");
    const t0 = Date.now();
    await evaluate(`(async () => {
      const rows = [...document.querySelectorAll("aside [draggable=true]")];
      for (const row of rows.slice(0, ${n})) {
        row.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
        await new Promise((r) => setTimeout(r, 25));
      }
      return true;
    })()`);
    const tileStats = `(() => {
      const tiles = [...document.querySelectorAll("[role=group][aria-label^='Tile']")].filter((t) => t.querySelector("canvas"));
      const fps = tiles.map((t) => { const m = /(\\d+) fps/.exec(t.textContent); return m ? Number(m[1]) : 0; });
      return { tiles: tiles.length, rendering: fps.filter((f) => f > 0).length, min: Math.min(...fps), avg: fps.reduce((a, b) => a + b, 0) / (fps.length || 1) };
    })()`;
    try {
      await waitFor(`${n} tiles rendering`, `(() => { const s = ${tileStats}; return s.tiles === ${n} && s.rendering === ${n}; })()`, 120_000);
    } catch (e) {
      // Say what the tiles that are not rendering report, so a failed stage
      // explains itself.
      const why = await evaluate(`(() => {
        const groups = [...document.querySelectorAll("[role=group][aria-label^='Tile']")];
        const counts = {};
        for (const g of groups) {
          const canvas = !!g.querySelector("canvas");
          const m = /(\d+) fps/.exec(g.textContent);
          let key = m && Number(m[1]) > 0 ? "rendering" : canvas ? "connected, not rendering" : "no canvas";
          const msg = [...g.querySelectorAll(".text-xs.font-medium, .line-clamp-3")].map((x) => x.textContent.trim()).filter(Boolean).join(" / ");
          if (key !== "rendering" && msg) key += ": " + msg.slice(0, 140);
          counts[key] = (counts[key] || 0) + 1;
        }
        return counts;
      })()`);
      try {
        const shot = await send("Page.captureScreenshot", { format: "png" });
        writeFileSync(join(outDir, `stress-${n}-failed.png`), Buffer.from(shot.data, "base64"));
      } catch {
        // screenshot is best effort
      }
      throw new Error(`${e.message}; tile states: ${JSON.stringify(why)}`);
    }
    const allLiveMs = Date.now() - t0;

    await sleep(WARMUP_MS);
    const samples = [];
    let cpuPrev = cpuTimes();
    for (let i = 0; i < SAMPLES; i++) {
      await sleep(SAMPLE_MS);
      const cpuNow = cpuTimes();
      const cpu = 100 * (1 - (cpuNow.idle - cpuPrev.idle) / (cpuNow.total - cpuPrev.total));
      cpuPrev = cpuNow;
      samples.push({ cpu, ...(await evaluate(tileStats)) });
    }
    const mem = memoryMb(app.pid);
    const avg = (f) => samples.reduce((a, s) => a + f(s), 0) / samples.length;
    return {
      channels: n,
      grid: `${side}x${side}`,
      seconds_until_all_rendering: Math.round(allLiveMs / 100) / 10,
      tiles_rendering_min: Math.min(...samples.map((s) => s.rendering)),
      fps_avg: Math.round(avg((s) => s.avg) * 10) / 10,
      fps_min_tile: Math.min(...samples.map((s) => s.min)),
      system_cpu_percent_avg: Math.round(avg((s) => s.cpu)),
      system_cpu_percent_max: Math.round(Math.max(...samples.map((s) => s.cpu))),
      engine_memory_mb: mem["Sentravue.exe"] ?? null,
      webview_memory_mb: mem["msedgewebview2.exe"] ?? null,
    };
  } finally {
    try {
      ws?.close();
    } catch {
      // ignore
    }
    for (const p of procs) {
      try {
        p.kill();
      } catch {
        // gone
      }
    }
    await sleep(1500);
    try {
      rmSync(dataDir, { recursive: true, force: true });
    } catch {
      // files may still be locked briefly
    }
  }
}

const results = [];
console.log(`binary: ${exe}`);
console.log(`host: ${os.cpus()[0].model.trim()}, ${os.cpus().length} logical CPUs, ${Math.round(os.totalmem() / 2 ** 30)} GB RAM`);
for (const n of stages) {
  process.stdout.write(`stage ${n} channels ... `);
  try {
    const r = await runStage(n);
    results.push(r);
    console.log(JSON.stringify(r));
  } catch (e) {
    results.push({ channels: n, error: String(e.message ?? e) });
    console.log(`FAILED: ${e.message ?? e}`);
  }
}
writeFileSync(
  join(outDir, "stress.json"),
  JSON.stringify({ at: new Date().toISOString(), binary: exe, host: { cpu: os.cpus()[0].model.trim(), logical_cpus: os.cpus().length, ram_gb: Math.round(os.totalmem() / 2 ** 30) }, results }, null, 2),
);
process.exit(results.some((r) => r.error) ? 1 : 0);
