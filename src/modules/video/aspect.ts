// Window scale (SmartPSS "Window Scale"): how a camera's picture fits its
// tile. Some cameras send pictures in a shape that looks squashed (an
// analog 960x576 channel shown as 16:9, for example), so the operator can
// force 4:3 or 16:9.

import { useEffect, type RefObject } from "react";

export type AspectMode = "original" | "fill" | "4:3" | "16:9";

export const ASPECT_LABELS: Record<AspectMode, string> = {
  original: "Original shape",
  fill: "Fill the tile",
  "4:3": "4:3",
  "16:9": "16:9",
};

const RATIO: Partial<Record<AspectMode, number>> = { "4:3": 4 / 3, "16:9": 16 / 9 };

/** The largest box of `ratio` that fits in w x h, centred. Exported for tests. */
export function fitBox(w: number, h: number, ratio: number): { left: number; top: number; width: number; height: number } {
  if (w <= 0 || h <= 0) return { left: 0, top: 0, width: 0, height: 0 };
  const width = Math.min(w, h * ratio);
  const height = width / ratio;
  return { left: (w - width) / 2, top: (h - height) / 2, width, height };
}

/** Applies `mode` to every canvas in `layer`, inside `host`, and keeps it applied on resize. */
export function useAspect(host: RefObject<HTMLElement | null>, layer: RefObject<HTMLElement | null>, mode: AspectMode) {
  useEffect(() => {
    const apply = () => {
      const h = host.current;
      const l = layer.current;
      if (!h || !l) return;
      const ratio = RATIO[mode];
      l.querySelectorAll("canvas").forEach((c) => {
        if (ratio) {
          const b = fitBox(h.clientWidth, h.clientHeight, ratio);
          c.className = "absolute object-fill";
          Object.assign(c.style, { left: `${b.left}px`, top: `${b.top}px`, width: `${b.width}px`, height: `${b.height}px` });
        } else {
          c.className = `absolute inset-0 h-full w-full ${mode === "fill" ? "object-cover" : "object-contain"}`;
          Object.assign(c.style, { left: "", top: "", width: "", height: "" });
        }
      });
    };
    apply();
    // New canvases (a reconnect) and tile resizes get the same shape.
    const ro = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(apply);
    if (host.current) ro?.observe(host.current);
    const mo = typeof MutationObserver === "undefined" || !layer.current ? null : new MutationObserver(apply);
    if (layer.current) mo?.observe(layer.current, { childList: true });
    return () => {
      ro?.disconnect();
      mo?.disconnect();
    };
  }, [host, layer, mode]);
}
