// Sentravue website: the live timecode and the phone menu. Everything else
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

const timecode = document.querySelector("[data-timecode]");
if (timecode) startTimecode(timecode);

const button = document.getElementById("menu-button");
const links = document.getElementById("nav-links");
if (button && links) initMenu(button, links);
