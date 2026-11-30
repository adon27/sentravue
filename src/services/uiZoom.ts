// Interface size (Settings > Display): how large Sentravue draws its interface,
// from 90% to 200%. "auto" picks a size from the screen, so the same
// install is readable from a 1080p monitor to a 4K screen left at 100%
// Windows scaling. The choice belongs to the screen, so it is kept per
// computer (browser storage), not per user.

const KEY = "sentravue.interfaceSize";

export type InterfaceSize = "auto" | 0.9 | 1 | 1.1 | 1.15 | 1.25 | 1.5 | 1.75 | 2;
export const INTERFACE_SIZES: InterfaceSize[] = ["auto", 0.9, 1, 1.1, 1.15, 1.25, 1.5, 1.75, 2];

/** Size chosen by "auto" for a screen `cssWidth` px wide (after Windows scaling). Exported for tests. */
export function autoSize(cssWidth: number): number {
  if (cssWidth >= 3400) return 2; // 4K at 100% Windows scaling
  if (cssWidth >= 2800) return 1.75;
  if (cssWidth >= 2300) return 1.5; // 1440p / 4K at 150%
  if (cssWidth >= 1700) return 1.15; // 1080p
  if (cssWidth >= 1200) return 1; // laptops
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
  return s === "auto" ? autoSize(window.screen?.width ?? 1920) : s;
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
