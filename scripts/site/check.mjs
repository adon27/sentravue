// Checks the static website in site/ in a real browser.
//
//   node scripts/site/check.mjs            normal motion
//   node scripts/site/check.mjs --reduced  prefers-reduced-motion: reduce
//
// Serves site/ on a free local port, loads the page at desktop, tablet and
// phone widths, and fails on: console or page errors, images that do not
// load, horizontal scrolling, requests to any other host, and missing
// content. Screenshots go to scripts/site/out/ (not committed).

import { createServer } from "node:http";
import { createRequire } from "node:module";
import { mkdirSync, readFileSync, statSync } from "node:fs";
import { extname, join, normalize, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { chromium } = require("playwright");

const here = fileURLToPath(new URL(".", import.meta.url));
const root = resolve(here, "../../site");
const out = join(here, "out");
const reduced = process.argv.includes("--reduced");

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".png": "image/png",
  ".webp": "image/webp",
  ".svg": "image/svg+xml",
  ".woff2": "font/woff2",
  ".ico": "image/x-icon",
  ".txt": "text/plain; charset=utf-8",
};

function serve() {
  const server = createServer((req, res) => {
    const path = decodeURIComponent(new URL(req.url, "http://x").pathname);
    let file = normalize(join(root, path));
    if (!file.startsWith(root)) {
      res.writeHead(403).end();
      return;
    }
    try {
      if (statSync(file).isDirectory()) file = join(file, "index.html");
      const body = readFileSync(file);
      res.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream" });
      res.end(body);
    } catch {
      res.writeHead(404).end();
    }
  });
  return new Promise((ok) => server.listen(0, "127.0.0.1", () => ok(server)));
}

const failures = [];
const fail = (msg) => failures.push(msg);

const WIDTHS = [
  { name: "desktop", width: 1440, height: 900 },
  { name: "tablet", width: 834, height: 1112 },
  { name: "phone", width: 390, height: 844 },
];

const IDS = ["top", "modules", "people", "tech", "roadmap", "download", "docs"];

async function checkWidth(browser, base, size) {
  const context = await browser.newContext({
    viewport: { width: size.width, height: size.height },
    reducedMotion: reduced ? "reduce" : "no-preference",
  });
  const page = await context.newPage();
  const tag = `${size.name}${reduced ? " (reduced)" : ""}`;
  page.on("console", (m) => m.type() === "error" && fail(`${tag}: console error: ${m.text()}`));
  page.on("pageerror", (e) => fail(`${tag}: page error: ${e.message}`));
  page.on("request", (r) => {
    const url = r.url();
    if (!url.startsWith(base) && !url.startsWith("data:")) fail(`${tag}: request to another host: ${url}`);
  });
  page.on("response", (r) => r.status() >= 400 && fail(`${tag}: HTTP ${r.status()} for ${r.url()}`));

  await page.goto(base, { waitUntil: "load" });
  // Scroll through the page so lazy images load, then back to the top.
  await page.evaluate(async () => {
    for (let y = 0; y < document.body.scrollHeight; y += 600) {
      window.scrollTo({ top: y, behavior: "instant" });
      await new Promise((r) => setTimeout(r, 40));
    }
    window.scrollTo({ top: 0, behavior: "instant" });
  });
  await page.waitForLoadState("networkidle");

  const title = await page.title();
  if (!title.includes("Sentravue")) fail(`${tag}: title is "${title}"`);

  const broken = await page.$$eval("img", (imgs) =>
    imgs.filter((i) => !(i.complete && i.naturalWidth > 0)).map((i) => i.currentSrc || i.src),
  );
  for (const src of broken) fail(`${tag}: image did not load: ${src}`);

  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  if (overflow > 0) fail(`${tag}: page scrolls sideways by ${overflow}px`);

  // The page clips sideways overflow, which would hide it from scrollWidth:
  // also measure elements, skipping those inside a deliberate overflow box.
  const wide = await page.evaluate(() => {
    const W = document.documentElement.clientWidth;
    const clipped = (el) => {
      for (let p = el.parentElement; p && p !== document.body; p = p.parentElement) {
        const o = getComputedStyle(p).overflowX;
        if (o === "hidden" || o === "clip" || o === "auto" || o === "scroll") return true;
      }
      return false;
    };
    return [...document.body.querySelectorAll("*")]
      .filter((e) => e.getBoundingClientRect().right > W + 0.5 && !clipped(e))
      .slice(0, 5)
      .map((e) => `${e.tagName.toLowerCase()}.${e.className}`);
  });
  for (const w of wide) fail(`${tag}: ${w} sticks out past the right edge`);

  // Small text must reach 4.5:1 against the background it sits on.
  const lowContrast = await page.evaluate(() => {
    const rgb = (c) => (c.match(/[\d.]+/g) || []).map(Number);
    const lum = ([r, g, b]) => {
      const f = (v) => ((v /= 255) <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
      return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
    };
    const ratio = (a, b) => {
      const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
      return (x + 0.05) / (y + 0.05);
    };
    const bg = (el) => {
      for (let p = el; p; p = p.parentElement) {
        const c = rgb(getComputedStyle(p).backgroundColor);
        if (c.length === 3 || (c.length === 4 && c[3] === 1)) return c.slice(0, 3);
      }
      return [4, 6, 12];
    };
    const bad = [];
    for (const el of document.body.querySelectorAll("*")) {
      if (el.closest("[aria-hidden='true'], .tiles, .focus-line")) continue;
      const own = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim());
      if (!own) continue;
      const cs = getComputedStyle(el);
      if (parseFloat(cs.fontSize) >= 24 || cs.visibility === "hidden" || el.getClientRects().length === 0) continue;
      const r = ratio(rgb(cs.color).slice(0, 3), bg(el));
      if (r < 4.5) bad.push(`${el.tagName.toLowerCase()}.${el.className} "${el.textContent.trim().slice(0, 30)}" ${r.toFixed(2)}:1`);
    }
    return bad.slice(0, 10);
  });
  for (const b of lowContrast) fail(`${tag}: low contrast: ${b}`);

  // The focus ring must show on the blue download band (3:1).
  await page.keyboard.press("Tab");
  await page.focus("#download .btn");
  const ring = await page.$eval("#download .btn", (el) => {
    const rgb = (c) => (c.match(/[\d.]+/g) || []).map(Number);
    const lum = ([r, g, b]) => {
      const f = (v) => ((v /= 255) <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
      return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
    };
    const a = lum(rgb(getComputedStyle(el).outlineColor));
    const b = lum(rgb(getComputedStyle(el.closest("#download")).backgroundColor));
    return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
  });
  if (ring < 3) fail(`${tag}: focus ring on the download band is only ${ring.toFixed(2)}:1`);
  await page.evaluate(() => document.activeElement?.blur());

  for (const check of extraChecks) await check(page, size, tag);

  mkdirSync(out, { recursive: true });
  await page.screenshot({ path: join(out, `${size.name}${reduced ? "-reduced" : ""}.png`), fullPage: true });
  await context.close();
}

// Content and behaviour checks, added task by task.
const extraChecks = [
  async (page, size, tag) => {
    for (const id of IDS) {
      if (!(await page.$(`#${id}`))) fail(`${tag}: missing section #${id}`);
    }
    const modules = await page.$$eval("#modules ol > li", (l) => l.length);
    if (modules !== 8) fail(`${tag}: ${modules} modules, expected 8`);
    const roadmap = await page.$$eval("#roadmap li", (l) => l.length);
    if (roadmap !== 4) fail(`${tag}: ${roadmap} roadmap items, expected 4`);
    const footer = (await page.$eval("footer", (e) => e.textContent).catch(() => "")) ?? "";
    if (!footer.includes("Created and maintained by ADON DOMINIC")) fail(`${tag}: footer credit missing`);
    if (!footer.includes("not affiliated")) fail(`${tag}: independence statement missing`);
    const linksVisible = await page.isVisible("#nav-links").catch(() => false);
    const buttonVisible = await page.isVisible("#menu-button").catch(() => false);
    if (size.width <= 720 && (linksVisible || !buttonVisible)) fail(`${tag}: phone nav should show only the menu button`);
    if (size.width > 720 && (!linksVisible || buttonVisible)) fail(`${tag}: wide nav should show links, not the menu button`);
  },
  async (page, size, tag) => {
    if (!(await page.$("#menu-button")) || !(await page.$("[data-timecode]"))) {
      fail(`${tag}: menu button or timecode missing`);
      return;
    }
    if (size.width <= 720) {
      await page.click("#menu-button");
      if ((await page.getAttribute("#menu-button", "aria-expanded")) !== "true") fail(`${tag}: menu did not open`);
      if (!(await page.isVisible("#nav-links"))) fail(`${tag}: links hidden after opening the menu`);
      await page.keyboard.press("Escape");
      if ((await page.getAttribute("#menu-button", "aria-expanded")) !== "false") fail(`${tag}: Escape did not close the menu`);
    }
    const before = await page.textContent("[data-timecode]");
    await page.waitForTimeout(2500);
    const after = await page.textContent("[data-timecode]");
    if (before === after) fail(`${tag}: timecode does not tick`);
    if (reduced) {
      const covering = await page.$$eval(".boot, .scan", (els) => els.filter((e) => getComputedStyle(e).opacity !== "0").length);
      if (covering) fail(`${tag}: ${covering} animation overlays still visible with reduced motion`);
      const hidden = await page.$$eval(".reveal", (els) => els.filter((e) => getComputedStyle(e).opacity !== "1").length);
      if (hidden) fail(`${tag}: ${hidden} .reveal elements not fully visible with reduced motion`);
    }
  },
];

const server = await serve();
const base = `http://127.0.0.1:${server.address().port}/`;
const browser = await chromium.launch();
try {
  for (const size of WIDTHS) await checkWidth(browser, base, size);
} finally {
  await browser.close();
  server.close();
}

if (failures.length) {
  console.error(`FAIL: ${failures.length} problem(s)`);
  for (const f of failures) console.error(`  - ${f}`);
  process.exit(1);
}
console.log(`PASS: ${WIDTHS.map((w) => w.name).join(", ")}${reduced ? " with reduced motion" : ""}`);
