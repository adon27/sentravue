// Sentravue website: the live timecode, the phone menu and the product
// screenshots that follow the module list. Everything else
// is CSS; the page works without this file.

/** Shows the local time as HH:MM:SS in `el`, updated every second. */
function startTimecode(el) {
  const pad = (n) => String(n).padStart(2, "0");
  const tick = () => {
    const d = new Date();
    el.textContent = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  };
  tick();
  setInterval(tick, 1000);
}

/** Opens and closes the phone menu; Escape and following a link close it. */
function initMenu(button, links) {
  const set = (open) => {
    button.setAttribute("aria-expanded", String(open));
    links.classList.toggle("open", open);
  };
  button.addEventListener("click", () => set(button.getAttribute("aria-expanded") !== "true"));
  links.addEventListener("click", (e) => {
    if (e.target.closest("a")) set(false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && button.getAttribute("aria-expanded") === "true") {
      set(false);
      button.focus();
    }
  });
}

/**
 * Product section: shows the screenshot that belongs to the module beside
 * the middle of the window. Above the first module the overview stays.
 * Narrow windows show one picture (the images are not beside the list there).
 */
function initModuleShots(box, items) {
  const pics = [...box.querySelectorAll("picture")];
  const wide = matchMedia("(min-width: 1001px)");
  let shown = -2;
  let queued = false;
  const show = (step) => {
    if (step === shown) return;
    shown = step;
    pics.forEach((p) => p.classList.toggle("on", Number(p.dataset.step) === step));
    items.forEach((li, i) => li.classList.toggle("on", i === step));
  };
  const update = () => {
    queued = false;
    if (!wide.matches) return show(-1);
    const line = innerHeight * 0.5;
    let step = -1;
    items.forEach((li, i) => {
      if (li.getBoundingClientRect().top <= line) step = i;
    });
    show(step);
  };
  const queue = () => {
    if (!queued) {
      queued = true;
      requestAnimationFrame(update);
    }
  };
  addEventListener("scroll", queue, { passive: true });
  addEventListener("resize", queue);
  wide.addEventListener("change", queue);
  update();
}

const timecode = document.querySelector("[data-timecode]");
if (timecode) startTimecode(timecode);

const button = document.getElementById("menu-button");
const links = document.getElementById("nav-links");
if (button && links) initMenu(button, links);

const swap = document.querySelector("[data-swap]");
const moduleItems = [...document.querySelectorAll("#modules .module-list > li")];
if (swap && moduleItems.length) initModuleShots(swap, moduleItems);
