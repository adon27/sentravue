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
