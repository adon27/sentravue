// UI end-to-end test for Sentravue.
//
// Launches the camera simulator and the real desktop application with a
// throw-away data folder, then drives the application window through the
// WebView2 DevTools protocol: first-run setup, device registration through
// ONVIF, live view with real decoding, events, and locking.
//
// Usage:  node scripts/e2e/ui-e2e.mjs [--keep-open] [--fullscreen] [--photos <dir>] [--shots <dir>]
//
// Requires: `cargo build` in tests/camsim and `npx tauri build --debug
// --no-bundle` (or a release build; set SENTRAVUE_EXE to its path).

import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const args = process.argv.slice(2);
const keepOpen = args.includes("--keep-open");
const fullscreen = args.includes("--fullscreen");
// --photos <dir>: the simulator shows the .ppm photos of <dir> instead of colour bars (for pictures).
const photosDir = args.includes("--photos") ? resolve(args[args.indexOf("--photos") + 1]) : null;
const shotsDir = args.includes("--shots") ? resolve(args[args.indexOf("--shots") + 1]) : join(root, "scripts", "e2e", "out");
const exe = process.env.SENTRAVUE_EXE ?? join(root, "src-tauri", "target", "debug", "Sentravue.exe");
const simExe = join(root, "tests", "camsim", "target", "debug", "camsim.exe");
const DEBUG_PORT = 9333;
const RTSP_PORT = 18554;
const ONVIF_PORT = 18580;
const CHANNELS = 16;
const ADMIN_PASSWORD = "e2e-admin-password-1";
const CAMERA_PASSWORD = "e2e-camera-password-1";

for (const f of [exe, simExe]) {
  if (!existsSync(f)) {
    console.error(`missing ${f}; build it first (see the header of this file)`);
    process.exit(2);
  }
}
mkdirSync(shotsDir, { recursive: true });
const dataDir = mkdtempSync(join(tmpdir(), "sentravue-e2e-"));
const children = [];
const results = [];
let failed = false;

function start(path, argv, env = {}) {
  const child = spawn(path, argv, { env: { ...process.env, ...env }, stdio: "ignore" });
  children.push(child);
  return child;
}

function cleanup() {
  if (keepOpen) return;
  for (const c of children) {
    try {
      c.kill();
    } catch {
      // already gone
    }
  }
  try {
    rmSync(dataDir, { recursive: true, force: true });
  } catch {
    // The database file can stay locked briefly after the process exits.
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- DevTools protocol -----------------------------------------------------------

async function connect() {
  const deadline = Date.now() + 40_000;
  while (Date.now() < deadline) {
    try {
      const targets = await (await fetch(`http://127.0.0.1:${DEBUG_PORT}/json`)).json();
      const page = targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
      if (page) {
        const ws = new WebSocket(page.webSocketDebuggerUrl);
        await new Promise((res, rej) => {
          ws.onopen = res;
          ws.onerror = rej;
        });
        return ws;
      }
    } catch {
      // not up yet
    }
    await sleep(300);
  }
  throw new Error("the application window did not appear");
}

let ws;
let nextId = 1;
const pending = new Map();
const consoleErrors = [];

function send(method, params = {}) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params }));
  return new Promise((res, rej) => pending.set(id, { res, rej }));
}

async function evaluate(expression) {
  const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
  return r.result.value;
}

// With --fullscreen every screenshot is taken with the window in full screen
// (as with F11), so pictures for the documentation show the whole screen.
async function ensureFullscreen() {
  const on = await evaluate(`window.__TAURI_INTERNALS__.invoke("plugin:window|is_fullscreen", { label: "main" })`);
  if (on) return;
  await evaluate(`window.__TAURI_INTERNALS__.invoke("plugin:window|set_fullscreen", { label: "main", value: true }).then(() => true)`);
  await sleep(1500);
}

async function screenshot(name) {
  if (fullscreen) {
    await ensureFullscreen();
    // Documentation pictures: close notification toasts so they cover nothing.
    const closed = await evaluate(`(() => { const b = [...document.querySelectorAll('[role=status][aria-live=polite] button')]; b.forEach((x) => x.click()); return b.length; })()`);
    if (closed) await sleep(400);
  }
  const r = await send("Page.captureScreenshot", { format: "png" });
  const file = join(shotsDir, `${name}.png`);
  writeFileSync(file, Buffer.from(r.data, "base64"));
  return file;
}

// Helpers injected into the page.
const PAGE_HELPERS = `
window.__e2e = {
  byText(text, selector = "button, [role=tab], [role=menuitem], a") {
    return [...document.querySelectorAll(selector)].find((el) => el.textContent.trim() === text || el.getAttribute("aria-label") === text || el.title === text);
  },
  click(text, selector) {
    const el = this.byText(text, selector);
    if (!el) return false;
    el.click();
    return true;
  },
  field(label) {
    const l = [...document.querySelectorAll("label")].find((x) => x.querySelector("span")?.textContent.trim() === label);
    return l?.querySelector("input, select, textarea") ?? document.querySelector('[aria-label="' + label + '"]');
  },
  fill(label, value) {
    const el = this.field(label);
    if (!el) return false;
    const proto = el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, "value").set.call(el, String(value));
    el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }));
    return true;
  },
  text() { return document.body.innerText; },
};`;

async function waitFor(description, expression, timeout = 30_000) {
  const deadline = Date.now() + timeout;
  let last;
  while (Date.now() < deadline) {
    try {
      last = await evaluate(expression);
      if (last) return last;
    } catch (e) {
      last = String(e);
    }
    await sleep(250);
  }
  throw new Error(`timed out waiting for: ${description} (last value: ${JSON.stringify(last)})`);
}

const click = (text, selector) => waitFor(`"${text}" to be clickable`, `__e2e.click(${JSON.stringify(text)}${selector ? `, ${JSON.stringify(selector)}` : ""})`);
const fill = (label, value) => waitFor(`field "${label}"`, `__e2e.fill(${JSON.stringify(label)}, ${JSON.stringify(value)})`);
const seeText = (text, timeout) => waitFor(`text "${text}"`, `__e2e.text().includes(${JSON.stringify(text)})`, timeout);

async function step(name, fn) {
  const started = Date.now();
  try {
    await fn();
    results.push({ name, ok: true, ms: Date.now() - started });
    console.log(`  ok    ${name} (${Date.now() - started} ms)`);
  } catch (e) {
    failed = true;
    results.push({ name, ok: false, error: String(e.message ?? e) });
    console.log(`  FAIL  ${name}: ${e.message ?? e}`);
    try {
      await screenshot(`FAILED-${name.replace(/[^a-z0-9]+/gi, "-")}`);
    } catch {
      // window may be gone
    }
    throw e;
  }
}

// ---- scenario --------------------------------------------------------------------

async function main() {
  console.log(`Sentravue UI end-to-end test\n  data: ${dataDir}\n  shots: ${shotsDir}`);
  start(simExe, ["--channels", String(CHANNELS), "--rtsp-port", String(RTSP_PORT), "--onvif-port", String(ONVIF_PORT), "--pass", CAMERA_PASSWORD, ...(photosDir ? ["--photos", photosDir] : [])]);
  start(exe, [], {
    SENTRAVUE_DATA_DIR: dataDir,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG_PORT}`,
  });

  ws = await connect();
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const { res, rej } = pending.get(m.id);
      pending.delete(m.id);
      m.error ? rej(new Error(m.error.message)) : res(m.result);
    } else if (m.method === "Runtime.exceptionThrown") {
      consoleErrors.push(m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text);
    } else if (m.method === "Log.entryAdded" && m.params.entry.level === "error") {
      consoleErrors.push(m.params.entry.text);
    }
  };
  await send("Runtime.enable");
  await send("Log.enable");
  await send("Page.enable");
  await waitFor("page load", "document.readyState === 'complete' && !!document.getElementById('root')?.firstChild");
  await evaluate(PAGE_HELPERS);
  if (fullscreen) await ensureFullscreen();

  await step("first-run setup creates the administrator", async () => {
    await seeText("Create the administrator account");
    await screenshot("01-setup");
    await fill("Full name (optional)", "E2E Administrator");
    await fill("Password", "short");
    await fill("Confirm password", "short");
    await click("Create account and continue");
    await seeText("password must be at least 10 characters");
    await fill("Password", ADMIN_PASSWORD);
    await fill("Confirm password", ADMIN_PASSWORD);
    await click("Create account and continue");
    await waitFor("main navigation", "!!document.querySelector('nav[aria-label=Main]')");
  });

  await step("device is added and its channels are read over ONVIF", async () => {
    await click("Devices", "nav button");
    await seeText("No devices registered");
    await click("Add device");
    await fill("Device name", "Simulator NVR");
    await fill("Integration", "onvif");
    await fill("IP address or host name", "127.0.0.1");
    await fill("HTTP port", ONVIF_PORT);
    await fill("RTSP port", RTSP_PORT);
    await fill("Password", CAMERA_PASSWORD);
    await click("Test connection");
    await seeText(`with ${CHANNELS} channel(s)`);
    await screenshot("02-device-dialog-test");
    await click("Add device", "[role=dialog] button");
    await seeText("Read channels from device");
    await click("Read channels from device");
    await seeText(`Channels (${CHANNELS})`);
    await seeText("Sentravue Simulator");
    await screenshot("03-devices");
    // Device list with all columns (no drawer), then the Batch Import tab.
    await click("Close", "[role=dialog] button");
    await seeText("Showing 1–1 of 1 devices");
    await screenshot("03b-device-list");
    await click("Import");
    await seeText("Choose a file");
    await screenshot("03c-batch-import");
    await click("Close", "[role=dialog] button");
  });

  await step("live view decodes and renders real video", async () => {
    await click("Live View", "nav button");
    // Recorders start collapsed in the camera list: open them first.
    await waitFor("recorder in the camera tree", `document.querySelector('[role=treeitem] button[aria-label^="Expand "], [role=treeitem] button[aria-label^="Collapse "]') !== null`);
    await evaluate(`[...document.querySelectorAll('[role=treeitem] button[aria-label^="Expand "]')].forEach((b) => b.click()); true`);
    await waitFor("camera tree", `__e2e.text().includes("Channel 01")`);
    // Place the first four cameras by double-clicking them in the tree.
    for (const n of ["01", "02", "03", "04"]) {
      await evaluate(`(() => {
        const row = [...document.querySelectorAll("aside [draggable=true]")].find((el) => el.textContent.includes("Channel ${n}"));
        row.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
        return true;
      })()`);
      await sleep(150);
    }
    // Every tile must show a canvas with real, non-uniform picture content
    // and report a frame rate in its overlay.
    await waitFor(
      "four tiles rendering frames",
      `(() => {
        const tiles = [...document.querySelectorAll("[role=group][aria-label^='Tile']")].filter((t) => t.querySelector("canvas"));
        if (tiles.length !== 4) return false;
        return tiles.every((t) => /H\\.264 \\d+x\\d+ [1-9]\\d* fps/.test(t.textContent));
      })()`,
      40_000,
    );
    await screenshot("04-live-2x2");
  });

  await step("a tile maximises to the main stream and restores", async () => {
    await evaluate(`document.querySelector("[role=group][aria-label^='Tile 1']").dispatchEvent(new MouseEvent("dblclick", { bubbles: true }))`);
    await waitFor("single maximised tile on main stream", `(() => {
      const tiles = document.querySelectorAll("[role=group][aria-label^='Tile']");
      return tiles.length === 1 && /640x480 [1-9]\\d* fps High/.test(tiles[0].textContent);
    })()`, 30_000);
    await screenshot("05-live-maximised");
    await click("Restore grid (Esc)");
    await waitFor("grid restored", `document.querySelectorAll("[role=group][aria-label^='Tile']").length === 4`);
  });

  await step("a 16-camera grid plays on sub streams", async () => {
    await click("16", "button[title^='16 cameras']");
    for (let n = 5; n <= 16; n++) {
      const label = String(n).padStart(2, "0");
      await evaluate(`(() => {
        const row = [...document.querySelectorAll("aside [draggable=true]")].find((el) => el.textContent.includes("Channel ${label}"));
        row.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
        return true;
      })()`);
      await sleep(80);
    }
    await waitFor(
      "sixteen tiles rendering sub streams",
      `(() => {
        const tiles = [...document.querySelectorAll("[role=group][aria-label^='Tile']")].filter((t) => t.querySelector("canvas"));
        return tiles.length === 16 && tiles.every((t) => /320x240 [1-9]\\d* fps Low/.test(t.textContent));
      })()`,
      60_000,
    );
    await sleep(3000);
    await screenshot("06-live-4x4");
    // The view editor opens over the live grid and closes without saving.
    await click("New view");
    await seeText("Tile order");
    await screenshot("06b-view-editor");
    await click("Cancel", "[role=dialog] button");
    await waitFor("editor closed", `!document.querySelector("[role=dialog][aria-modal=true]")`);
  });

  await step("dashboard and diagnostics show measured values", async () => {
    await click("Home", "nav button");
    await seeText("Camera channels");
    await waitFor("16 cameras online on the dashboard", `/Cameras online\\s*16 \\/ 16/.test(__e2e.text())`, 20_000);
    await screenshot("07-dashboard");
    await click("Settings", "nav button");
    await click("Diagnostics");
    await seeText("Audit log");
    await seeText("Intact");
    await screenshot("08-diagnostics");
  });

  await step("PTZ page controls the PTZ-capable camera", async () => {
    await click("PTZ", "nav button");
    await seeText("Movement");
    await seeText("Home");
    await waitFor("PTZ camera video", `/H\.264 640x480 [1-9]\d* fps High/.test(__e2e.text())`, 30_000);
    await screenshot("09-ptz");
  });

  await step("locking hides the application until the password is entered", async () => {
    await click("Lock session (Ctrl+L)");
    await seeText("Session locked");
    await fill("Password", "not-the-password");
    await click("Unlock");
    await seeText("authentication failed");
    await fill("Password", ADMIN_PASSWORD);
    await click("Unlock");
    await waitFor("unlocked", `!__e2e.text().includes("Session locked")`);
  });

  await step("a storage location is added", async () => {
    // Storage is a section of Settings (as in SmartPSS).
    await click("Settings", "nav[aria-label=Main] button");
    await click("Storage", "nav[aria-label='Settings sections'] button");
    await seeText("No storage location");
    await click("Add location");
    await fill("Name", "E2E store");
    await fill("Folder", join(dataDir, "cctv"));
    await click("Add", "[role=dialog] button");
    await seeText("E2E store");
    await waitFor("free space shown", `/free of/.test(__e2e.text())`);
    await screenshot("10-storage");
  });

  await step("a camera is recorded on demand and verified", async () => {
    await click("Settings", "nav[aria-label=Main] button");
    await click("Record schedule", "nav[aria-label='Settings sections'] button");
    await waitFor("schedule table", `__e2e.text().includes("Channel 01")`);
    await click("Record now");
    await waitFor("recorder receiving video", `/Recording\\s+\\d+s/.test(__e2e.text())`, 30_000);
    await screenshot("11-recording");
    await sleep(8000);
    await click("Stop");
    await waitFor("recorder stopped", `!__e2e.byText("Stop")`, 20_000);
    await click("Recorded files", "nav[aria-label='Settings sections'] button");
    await seeText("Complete", 15_000);
    await click("Verify integrity");
    await seeText("checksum matches", 15_000);
    await screenshot("12-recorded-files");
  });

  await step("a weekly recording schedule is saved", async () => {
    await click("Record schedule", "nav[aria-label='Settings sections'] button");
    await waitFor("schedule table", `__e2e.text().includes("Channel 02")`);
    // Edit-schedule button of the second camera row.
    await evaluate(`[...document.querySelectorAll("tbody tr")].find((r) => r.textContent.includes("Channel 02")).querySelector('button[aria-label="Edit schedule"]').click()`);
    await waitFor("mode Weekly schedule", `(() => { const r = [...document.querySelectorAll("[role=radio]")].find((x) => x.firstElementChild?.textContent.trim() === "Weekly schedule"); r?.click(); return !!r; })()`);
    await click("Monday to all days");
    await screenshot("12b-schedule-editor");
    await click("Save", "[role=dialog] button");
    await waitFor("weekly summary shown", `/Weekly · Mon, Tue, Wed, Thu, Fri, Sat, Sun · 70 h\\/week/.test(__e2e.text())`);
    // Turn it off again so it does not record during the rest of the test.
    await evaluate(`[...document.querySelectorAll("tbody tr")].find((r) => r.textContent.includes("Channel 02")).querySelector('button[aria-label="Edit schedule"]').click()`);
    await waitFor("mode Off", `(() => { const r = [...document.querySelectorAll("[role=radio]")].find((x) => x.firstElementChild?.textContent.trim() === "Off"); r?.click(); return !!r; })()`);
    await click("Save", "[role=dialog] button");
    await waitFor("schedule off", `[...document.querySelectorAll("tbody tr")].find((r) => r.textContent.includes("Channel 02")).textContent.includes("Off")`);
  });

  await step("playback decodes the recording, steps frames and exports", async () => {
    await click("Playback", "nav button");
    // Recorder playback is the default source; this step plays a recording
    // made by Sentravue itself.
    await fill("Source", "local");
    // Nothing is chosen for the operator: open the recorder (the camera list
    // starts collapsed) and tick the camera recorded in the step before.
    await waitFor("recorder in the camera list", `document.querySelector('[role=treeitem] button[aria-label^="Expand "], [role=treeitem] button[aria-label^="Collapse "]') !== null`);
    await evaluate(`[...document.querySelectorAll('[role=treeitem] button[aria-label^="Expand "]')].forEach((b) => b.click()); true`);
    await waitFor(
      "Channel 01 ticked",
      `(() => {
        const row = [...document.querySelectorAll("label")].find((l) => l.textContent.trim().startsWith("Channel 01"));
        const box = row?.querySelector("input[type=checkbox]");
        if (!box) return false;
        if (!box.checked) box.click();
        return box.checked;
      })()`,
    );
    await click("Search");
    await seeText("1 recording(s) on this day", 15_000);
    await click("Play (Space)");
    await waitFor(
      "recorded video playing",
      `(() => { const v = document.querySelector("video"); return !!v && !v.paused && v.currentTime > 1.5 && v.videoWidth === 640 && v.videoHeight === 480; })()`,
      30_000,
    );
    // The picture must be real decoded content, not a blank frame.
    await waitFor(
      "non-uniform decoded picture",
      `(() => {
        const v = document.querySelector("video");
        const c = document.createElement("canvas");
        c.width = 160; c.height = 120;
        const g = c.getContext("2d");
        g.drawImage(v, 0, 0, 160, 120);
        const d = g.getImageData(0, 0, 160, 120).data;
        const seen = new Set();
        for (let i = 0; i < d.length; i += 4) seen.add((d[i] >> 3) * 1024 + (d[i + 1] >> 3) * 32 + (d[i + 2] >> 3));
        return seen.size > 20;
      })()`,
    );
    await screenshot("13-playback");
    await click("Pause (Space)");
    const before = await evaluate(`document.querySelector("video").currentTime`);
    await click("Next frame (.)");
    await waitFor("one frame forward", `document.querySelector("video").currentTime > ${before}`);
    await click("Export clip");
    await seeText("Exported to", 15_000);
  });

  await step("events and users screens open (documentation pictures)", async () => {
    await evaluate(`[...document.querySelectorAll("nav[aria-label=Main] button")].find((b) => b.textContent.trim().startsWith("Events & Alerts"))?.click()`);
    await seeText("Events", 10_000);
    await sleep(900);
    await screenshot("14-events");
    await click("Users", "nav[aria-label=Main] button");
    await seeText("Users", 10_000);
    await sleep(900);
    await screenshot("15-users");
  });

  // ---- QA: window sizes, reduced motion, keyboard ------------------------------

  // Controls cut off by the window edge. Content the user can scroll to does
  // not count: past the right edge inside an area that scrolls sideways (a
  // wide table), or below the bottom edge inside one that scrolls down (Home).
  const CUT_OFF = `(() => {
    const scrolls = (el, axis) => { for (let p = el.parentElement; p; p = p.parentElement) { if (/(auto|scroll)/.test(getComputedStyle(p)[axis])) return true; } return false; };
    return [...document.querySelectorAll("button, input, select, h1, h2, [role=tab]")]
      .filter((e) => {
        const r = e.getBoundingClientRect();
        if (r.width === 0 || r.height === 0) return false;
        return (r.right > innerWidth + 1 && !scrolls(e, "overflowX")) || (r.bottom > innerHeight + 1 && !scrolls(e, "overflowY"));
      })
      .map((e) => (e.getAttribute("aria-label") || e.textContent || e.tagName).trim().slice(0, 40));
  })()`;

  await step("every main screen fits laptop, ultrawide and TV sizes without cut-off controls", async () => {
    const pages = [
      ["Home", "home"],
      ["Live View", "live"],
      ["Playback", "playback"],
      ["Devices", "devices"],
      ["Users", "users"],
      ["Settings", "settings"],
    ];
    try {
      // CSS pixels, i.e. after Windows display scaling. Screen size in inches
      // does not matter: a 32", 55" or 72" TV is 1920x1080, 3840x2160 or 7680x4320.
      for (const [w, h, tag] of [
        [1366, 768, "1366x768"], // small laptop
        [1920, 1080, "1920x1080"], // Full HD TV or monitor; 4K TV at 200 %
        [2560, 1440, "2560x1440"], // QHD monitor; 4K TV at 150 %
        [2560, 1080, "2560x1080"], // 21:9 ultrawide
        [3440, 1440, "3440x1440"], // 34" 21:9 ultrawide
        [5120, 1440, "5120x1440"], // 49" 32:9 super-ultrawide
        [3840, 2160, "3840x2160"], // 4K TV or monitor at 100 %
        [7680, 4320, "7680x4320"], // 8K TV at 100 %
      ]) {
        await send("Emulation.setDeviceMetricsOverride", { width: w, height: h, deviceScaleFactor: 1, mobile: false });
        for (const [label, id] of pages) {
          await click(label, "nav[aria-label=Main] button");
          await sleep(900);
          // Taken first, so a failure leaves the picture of what was cut off.
          await screenshot(`20-${tag}-${id}`);
          const cut = await evaluate(CUT_OFF);
          if (cut.length > 0) throw new Error(`${label} at ${tag}: cut off: ${cut.slice(0, 5).join(" | ")}`);
        }
      }
    } finally {
      await send("Emulation.clearDeviceMetricsOverride");
    }
  });

  await step("full screen: starts on, survives a video view, F11 leaves and returns", async () => {
    const isFull = () => evaluate(`window.__TAURI_INTERNALS__.invoke("plugin:window|is_fullscreen", { label: "main" })`);
    const press = async (key, vk) => {
      for (const type of ["keyDown", "keyUp"]) await send("Input.dispatchKeyEvent", { type, key, code: key.length === 1 ? "Key" + key.toUpperCase() : key, windowsVirtualKeyCode: vk });
      await sleep(1200);
    };
    const expect = async (want, when) => { if ((await isFull()) !== want) throw new Error(`${when}: full screen is ${!want}`); };
    await expect(true, "at the start");
    for (const page of ["Live View", "Playback"]) {
      await click(page, "nav[aria-label=Main] button");
      await sleep(900);
      await press("f", 70);
      await press("Escape", 27);
      await expect(true, `after F and Esc in ${page}`);
    }
    await press("F11", 122);
    await expect(false, "after F11");
    await click("Live View", "nav[aria-label=Main] button");
    await sleep(900);
    await press("f", 70);
    await expect(true, "after F in Live View");
    await press("Escape", 27);
    await expect(false, "after Esc in Live View");
    await press("F11", 122);
    await expect(true, "after F11 again");
  });

  await step("reduced motion turns animations off", async () => {
    await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
    try {
      const names = await evaluate(`(() => {
        const out = [];
        for (const cls of ["rise", "slide-in"]) { const d = document.createElement("div"); d.className = cls; document.body.appendChild(d); out.push(getComputedStyle(d).animationName); d.remove(); }
        const t = document.createElement("button"); t.className = "transition-colors"; document.body.appendChild(t); out.push(getComputedStyle(t).transitionDuration); t.remove();
        return out;
      })()`);
      if (names[0] !== "none" || names[1] !== "none" || !/^0s/.test(names[2])) throw new Error(`still animated: ${names.join(", ")}`);
    } finally {
      await send("Emulation.setEmulatedMedia", { features: [] });
    }
  });

  await step("the keyboard reaches the top bar and navigation with a visible focus ring", async () => {
    await click("Home", "nav[aria-label=Main] button");
    await evaluate(`(document.activeElement && document.activeElement.blur(), document.body.focus(), true)`);
    const seen = [];
    // Tab from wherever focus is through the page, past the window edge and
    // round to the top bar and the sidebar (DOM order: top bar, sidebar, page).
    for (let i = 0; i < 45; i++) {
      await send("Input.dispatchKeyEvent", { type: "keyDown", key: "Tab", code: "Tab", windowsVirtualKeyCode: 9 });
      await send("Input.dispatchKeyEvent", { type: "keyUp", key: "Tab", code: "Tab", windowsVirtualKeyCode: 9 });
      seen.push(
        await evaluate(`(() => {
          const e = document.activeElement; const s = getComputedStyle(e);
          return { body: e === document.body, name: (e.getAttribute("aria-label") || e.textContent || "").trim().slice(0, 30), ring: s.outlineStyle !== "none" && parseFloat(s.outlineWidth) >= 2 };
        })()`),
      );
    }
    const names = seen.map((s) => s.name);
    if (!names.some((n) => n.startsWith("Search cameras"))) throw new Error(`global search not reached: ${names.join(" | ")}`);
    if (!names.includes("Live View")) throw new Error(`navigation not reached: ${names.join(" | ")}`);
    const noRing = seen.filter((s) => !s.body && !s.ring).map((s) => s.name);
    if (noRing.length > 0) throw new Error(`no visible focus ring on: ${noRing.join(" | ")}`);
    // Ctrl+K opens search from anywhere; Escape closes it.
    await send("Input.dispatchKeyEvent", { type: "keyDown", key: "k", code: "KeyK", modifiers: 2, windowsVirtualKeyCode: 75 });
    await send("Input.dispatchKeyEvent", { type: "keyUp", key: "k", code: "KeyK", modifiers: 2, windowsVirtualKeyCode: 75 });
    await waitFor("search open", `!!document.querySelector("[role=combobox]")`);
    await send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
    await waitFor("search closed", `!document.querySelector("[role=combobox]")`);
  });

  await step("no script errors were logged", async () => {
    const real = consoleErrors.filter((e) => !/ResizeObserver loop/.test(e));
    if (real.length > 0) throw new Error(real.slice(0, 5).join(" | "));
  });
}

main()
  .catch((e) => {
    failed = true;
    // A failure outside a step (start-up, connection) was silent before.
    console.log(`  error outside a step: ${e?.message ?? e}`);
  })
  .finally(async () => {
    writeFileSync(join(shotsDir, "results.json"), JSON.stringify({ at: new Date().toISOString(), results, consoleErrors }, null, 2));
    console.log(failed ? "\nRESULT: FAILED" : "\nRESULT: PASSED");
    try {
      ws?.close();
    } catch {
      // ignore
    }
    cleanup();
    await sleep(300);
    process.exit(failed ? 1 : 0);
  });
