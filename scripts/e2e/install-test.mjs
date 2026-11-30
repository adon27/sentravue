// Installer validation for Sentravue (per-user, silent).
//
// Usage: node scripts/e2e/install-test.mjs <installer.exe> [<newer-installer.exe>]
//
// Steps:
//   1. Fresh silent install; check program files, Start menu shortcut and
//      uninstall registration.
//   2. Start the installed application, create the administrator and a
//      device.
//   3. Restart it: the configuration must still be there.
//   4. If a second installer is given: install it over the first (upgrade)
//      and check the configuration again.
//   5. Silent uninstall; check that program files, shortcut and registration
//      are gone and that user data was not deleted.
//
// The application data for the test lives in a temporary folder
// (SENTRAVUE_DATA_DIR), so a real installation's data is never touched.
// Refuses to run if Sentravue is already installed for this user.

import { spawn, spawnSync, execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import { join, resolve } from "node:path";

const [first, second] = process.argv.slice(2).map((p) => resolve(p));
if (!first || !existsSync(first) || (second && !existsSync(second))) {
  console.error("usage: node scripts/e2e/install-test.mjs <installer.exe> [<newer-installer.exe>]");
  process.exit(2);
}
const installDir = join(process.env.LOCALAPPDATA, "Sentravue");
const exe = join(installDir, "Sentravue.exe");
const uninstaller = join(installDir, "uninstall.exe");
const shortcut = join(process.env.APPDATA, "Microsoft", "Windows", "Start Menu", "Programs", "Sentravue", "Sentravue.lnk");
const shortcutFlat = join(process.env.APPDATA, "Microsoft", "Windows", "Start Menu", "Programs", "Sentravue.lnk");
const DEBUG_PORT = 9335;
const PASSWORD = "install-test-password-1";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
let failed = false;

function registered() {
  const r = spawnSync("reg", ["query", "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall", "/s", "/f", "Sentravue", "/d"], { encoding: "utf8" });
  const text = r.stdout ?? "";
  const version = /DisplayVersion\s+REG_SZ\s+(\S+)/.exec(text)?.[1] ?? null;
  return { present: /DisplayName\s+REG_SZ\s+Sentravue/.test(text), version };
}

function check(name, ok, detail = "") {
  results.push({ name, ok, detail });
  if (!ok) failed = true;
  console.log(`  ${ok ? "ok  " : "FAIL"}  ${name}${detail ? ` (${detail})` : ""}`);
}

function runInstaller(path) {
  const started = Date.now();
  const r = spawnSync(path, ["/S"], { stdio: "ignore" });
  if (r.error) throw new Error(`could not start the installer (${r.error.code}); a per-machine installer needs elevation and cannot be tested unattended`);
  return { code: r.status, ms: Date.now() - started };
}

async function withApp(dataDir, fn) {
  const app = spawn(exe, [], {
    env: { ...process.env, SENTRAVUE_DATA_DIR: dataDir, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG_PORT}` },
    stdio: "ignore",
  });
  let ws;
  try {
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
    if (!ws) throw new Error("the installed application did not open a window");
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
    const waitFor = async (what, expression, timeout = 30_000) => {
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
      click(text, selector = "button") {
        const el = [...document.querySelectorAll(selector)].find((e) => e.textContent.trim() === text || e.getAttribute("aria-label") === text);
        if (!el) return false; el.click(); return true;
      },
      fill(label, value) {
        const l = [...document.querySelectorAll("label")].find((x) => x.querySelector("span")?.textContent.trim() === label);
        const el = l?.querySelector("input, select");
        if (!el) return false;
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, String(value));
        el.dispatchEvent(new Event("input", { bubbles: true }));
        return true;
      },
      tick(label) {
        const l = [...document.querySelectorAll("label")].find((x) => x.querySelector("span")?.textContent.trim() === label);
        const el = l?.querySelector("input[type=checkbox]");
        if (!el) return false;
        if (!el.checked) el.click();
        return el.checked;
      },
      text() { return document.body.innerText; },
    }`);
    const page = {
      evaluate,
      waitFor,
      tick: (l) => waitFor(`tick ${l}`, `__e2e.tick(${JSON.stringify(l)})`),
      click: (t, s) => waitFor(`click ${t}`, `__e2e.click(${JSON.stringify(t)}${s ? `, ${JSON.stringify(s)}` : ""})`),
      fill: (l, v) => waitFor(`fill ${l}`, `__e2e.fill(${JSON.stringify(l)}, ${JSON.stringify(v)})`),
      see: (t) => waitFor(`text ${t}`, `__e2e.text().includes(${JSON.stringify(t)})`),
      text: () => evaluate("__e2e.text()"),
    };
    return await fn(page);
  } finally {
    try {
      ws?.close();
    } catch {
      // ignore
    }
    // Ask the window to close, then make sure the process tree is gone so
    // the next installer step is not blocked by a running application.
    spawnSync("taskkill", ["/PID", String(app.pid), "/T", "/F"], { stdio: "ignore" });
    await sleep(1500);
  }
}

async function loginAndSeeDevice(dataDir, label) {
  await withApp(dataDir, async (page) => {
    await page.see("Sign in");
    await page.fill("User name", "admin");
    await page.fill("Password", PASSWORD);
    await page.click("Sign in");
    await page.click("Devices", "nav button");
    await page.see("Persistence NVR");
    const about = await page.text();
    check(`${label}: sign-in works and the device is still registered`, about.includes("192.0.2.77"));
  });
}

async function main() {
  if (existsSync(exe) || registered().present) {
    console.error("Sentravue is already installed for this user; refusing to run the install test over it.");
    process.exit(2);
  }
  const dataDir = mkdtempSync(join(os.tmpdir(), "sentravue-install-"));
  console.log(`installer test\n  first:  ${first}\n  second: ${second ?? "(none)"}\n  data:   ${dataDir}`);
  try {
    // 1. Fresh install.
    const i1 = runInstaller(first);
    check("fresh install exits successfully", i1.code === 0, `${i1.ms} ms, exit ${i1.code}`);
    check("application binary installed", existsSync(exe), exe);
    if (!existsSync(exe)) throw new Error("installation did not produce the application; stopping");
    check("uninstaller installed", existsSync(uninstaller));
    check("Start menu shortcut created", existsSync(shortcut) || existsSync(shortcutFlat));
    const reg1 = registered();
    check("registered in Apps & features", reg1.present, `version ${reg1.version}`);
    const size = Number(execFileSync("powershell", ["-NoProfile", "-Command", `(Get-ChildItem -Recurse '${installDir}' | Measure-Object Length -Sum).Sum`], { encoding: "utf8" }).trim());
    check("installed size recorded", size > 0, `${(size / 2 ** 20).toFixed(1)} MB`);

    // 2. First start and configuration.
    await withApp(dataDir, async (page) => {
      await page.see("Create the administrator account");
      await page.fill("Password", PASSWORD);
      await page.fill("Confirm password", PASSWORD);
      await page.click("Create account and continue");
      await page.click("Devices", "nav button");
      await page.click("Add device");
      await page.fill("Name", "Persistence NVR");
      await page.fill("IP address or host name", "192.0.2.77");
      await page.fill("Password", "device-password-for-test");
      await page.click("Add device", "[role=dialog] button");
      await page.see("Persistence NVR");
      check("installed application starts and accepts configuration", true);
    });
    check("database created in the data folder", existsSync(join(dataDir, "sentravue.db")));
    check("log file written", existsSync(join(dataDir, "logs")));

    // 3. Restart.
    await loginAndSeeDevice(dataDir, "after restart");

    // 3b. Automatic sign-in survives a restart and is cancelled by signing out.
    const remembered = join(dataDir, "autologin.bin");
    await withApp(dataDir, async (page) => {
      await page.see("Sign in");
      await page.fill("User name", "admin");
      await page.fill("Password", PASSWORD);
      await page.tick("Sign in automatically on this computer");
      await page.click("Sign in");
      await page.waitFor("signed in", "!!document.querySelector('nav[aria-label=Main]')");
    });
    check("automatic sign-in stores a protected secret", existsSync(remembered));
    await withApp(dataDir, async (page) => {
      await page.waitFor("signed in without a password", "!!document.querySelector('nav[aria-label=Main]')");
      await page.click("Devices", "nav button");
      await page.see("Persistence NVR");
      check("restart signs in automatically", true);
      await page.click("Sign out");
      await page.see("Sign in");
    });
    check("signing out removes the automatic sign-in", !existsSync(remembered));
    await withApp(dataDir, async (page) => {
      await page.see("Sign in");
      const nav = await page.evaluate("!!document.querySelector('nav[aria-label=Main]')");
      check("after signing out, a restart asks for the password again", !nav);
    });

    // 4. Upgrade.
    if (second) {
      const i2 = runInstaller(second);
      check("upgrade install exits successfully", i2.code === 0, `${i2.ms} ms, exit ${i2.code}`);
      check("application binary present after upgrade", existsSync(exe));
      check("still registered once", registered().present);
      await loginAndSeeDevice(dataDir, "after upgrade");
    }

    // 5. Uninstall.
    const u = spawnSync(uninstaller, ["/S"], { stdio: "ignore" });
    // The NSIS uninstaller copies itself to a temporary folder and returns
    // immediately; wait for the removal to finish.
    for (let i = 0; i < 60 && (existsSync(exe) || existsSync(uninstaller)); i++) await sleep(500);
    check("uninstaller exits successfully", u.status === 0, `exit ${u.status}`);
    check("application binary removed", !existsSync(exe));
    check("install folder removed", !existsSync(installDir));
    check("Start menu shortcut removed", !existsSync(shortcut) && !existsSync(shortcutFlat));
    check("registration removed", !registered().present);
    check("user data kept by uninstall", existsSync(join(dataDir, "sentravue.db")));
  } catch (e) {
    failed = true;
    console.log(`  FAIL  ${e.message ?? e}`);
    // Never leave a half-tested installation behind.
    if (existsSync(uninstaller)) {
      spawnSync("taskkill", ["/IM", "Sentravue.exe", "/T", "/F"], { stdio: "ignore" });
      spawnSync(uninstaller, ["/S"], { stdio: "ignore" });
      await sleep(5000);
    }
  } finally {
    try {
      rmSync(dataDir, { recursive: true, force: true });
    } catch {
      // may be locked briefly
    }
  }
  console.log(failed ? "\nRESULT: FAILED" : "\nRESULT: PASSED");
  process.exit(failed ? 1 : 0);
}

await main();
