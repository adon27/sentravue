// Interface size (Settings > Display): how large Sentravue draws its interface,
// from 90% to 400%. "auto" picks a size from the screen, so the same
// install is readable from a 1080p monitor to a 4K or 8K TV left at 100%
// Windows scaling. The choice belongs to the screen, so it is kept per
// computer (browser storage), not per user.

const KEY = "sentravue.interfaceSize";

export type InterfaceSize = "auto" | 0.9 | 1 | 1.1 | 1.15 | 1.25 | 1.5 | 1.75 | 2 | 2.5 | 3 | 4;
export const INTERFACE_SIZES: InterfaceSize[] = ["auto", 0.9, 1, 1.1, 1.15, 1.25, 1.5, 1.75, 2, 2.5, 3, 4];

/**
 * Size chosen by "auto" for a screen of `cssWidth` x `cssHeight` px (after
 * Windows scaling). Exported for tests.
 *
 * It goes by the screen's 16:9-equivalent width, min(width, height x 16/9):
 * a 16:9 screen or TV is sized by its width as before, while an ultrawide
 * is sized by its height (a 3440x1440 screen counts as 2560, so it is not
 * enlarged like a 4K TV and left only 720 px tall). Without a height, the
 * width alone is used.
 */
export function autoSize(cssWidth: number, cssHeight = Number.POSITIVE_INFINITY): number {
  const w = Math.min(cssWidth, cssHeight > 0 ? (cssHeight * 16) / 9 : cssWidth);
  if (w >= 6800) return 4; // 8K at 100% Windows scaling
  if (w >= 4800) return 2.5; // 5K at 100%
  if (w >= 3400) return 2; // 4K at 100%
  if (w >= 2800) return 1.75;
  if (w >= 2300) return 1.5; // 1440p / 4K at 150%
  if (w >= 1700) return 1.15; // 1080p
  if (w >= 1200) return 1; // laptops
  return 0.9; // small screens
}

export function loadInterfaceSize(): InterfaceSize {
  try {
    const raw = window.localStorage.getItem(KEY);
    if (raw === null || raw === "auto") return "auto";
    const n = Number(raw);
    return (INTERFACE_SIZES as Array<InterfaceSize>).includes(n as InterfaceSize) ? (n as InterfaceSize) : "auto";
  } catch {
    return "auto";
  }
}

export function effectiveSize(s: InterfaceSize): number {
  return s === "auto" ? autoSize(window.screen?.width ?? 1920, window.screen?.height ?? 1080) : s;
}

/** Applies a size to the window (no-op outside the desktop app). */
export async function applyInterfaceSize(s: InterfaceSize): Promise<void> {
  try {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    await getCurrentWebview().setZoom(effectiveSize(s));
  } catch {
    // Browser preview or tests: nothing to zoom.
  }
}

export function saveInterfaceSize(s: InterfaceSize): void {
  try {
    window.localStorage.setItem(KEY, String(s));
  } catch {
    // Storage unavailable: the size still applies for this session.
  }
  void applyInterfaceSize(s);
}
