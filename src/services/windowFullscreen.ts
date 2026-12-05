import { getCurrentWindow } from "@tauri-apps/api/window";

// The window starts full screen (tauri.conf.json); F11 changes that for this run.
let preferred = true;

/** A video view enters full screen, or leaves it and returns the window to how it was. */
export async function windowFullscreen(on: boolean) {
  try {
    await getCurrentWindow().setFullscreen(on || preferred);
  } catch {
    // Browser preview or tests: only the in-page full-size view applies.
  }
}

/** F11: the whole application in or out of full screen. */
export async function toggleWindowFullscreen() {
  try {
    const w = getCurrentWindow();
    preferred = !(await w.isFullscreen());
    await w.setFullscreen(preferred);
  } catch {
    // Outside the desktop shell.
  }
}
