// Digital zoom for a video tile (SmartPSS's "digital zoom"): the mouse wheel
// zooms around the cursor, dragging moves the zoomed picture, Reset returns
// to the whole picture. Only the displayed picture is scaled; the stream is
// unchanged, so it costs nothing on the recorder or the network.

import { useCallback, useRef, useState, type CSSProperties, type PointerEvent, type WheelEvent } from "react";

export const MAX_ZOOM = 8;
const STEP = 1.25;

export interface Zoom {
  /** Scale, 1 = whole picture. */
  s: number;
  /** Offset of the picture's top-left corner, in pixels (always <= 0). */
  x: number;
  y: number;
}

export const NO_ZOOM: Zoom = { s: 1, x: 0, y: 0 };

/** Keeps the zoomed picture covering the tile (no empty edges). */
export function clampZoom(z: Zoom, w: number, h: number): Zoom {
  const s = Math.min(MAX_ZOOM, Math.max(1, z.s));
  if (s === 1) return NO_ZOOM;
  return { s, x: Math.min(0, Math.max(w * (1 - s), z.x)), y: Math.min(0, Math.max(h * (1 - s), z.y)) };
}

/** Zooms by `factor` keeping the point (cx, cy) of the tile under the cursor. */
export function zoomAt(z: Zoom, factor: number, cx: number, cy: number, w: number, h: number): Zoom {
  const s = Math.min(MAX_ZOOM, Math.max(1, z.s * factor));
  const k = s / z.s;
  return clampZoom({ s, x: cx - (cx - z.x) * k, y: cy - (cy - z.y) * k }, w, h);
}

/** Wheel and drag handlers plus the style for the layer that holds the picture. */
export function useDigitalZoom() {
  const [zoom, setZoom] = useState<Zoom>(NO_ZOOM);
  const drag = useRef<{ px: number; py: number; x: number; y: number } | null>(null);

  const onWheel = useCallback((e: WheelEvent<HTMLElement>) => {
    const r = e.currentTarget.getBoundingClientRect();
    const factor = e.deltaY < 0 ? STEP : 1 / STEP;
    setZoom((z) => zoomAt(z, factor, e.clientX - r.left, e.clientY - r.top, r.width, r.height));
  }, []);

  const onPointerDown = useCallback(
    (e: PointerEvent<HTMLElement>) => {
      if (zoom.s === 1 || e.button !== 0) return;
      // Panning a zoomed picture, not dragging the tile to another place.
      e.preventDefault();
      e.stopPropagation();
      e.currentTarget.setPointerCapture?.(e.pointerId);
      drag.current = { px: e.clientX, py: e.clientY, x: zoom.x, y: zoom.y };
    },
    [zoom],
  );

  const onPointerMove = useCallback((e: PointerEvent<HTMLElement>) => {
    const d = drag.current;
    if (!d) return;
    const r = e.currentTarget.getBoundingClientRect();
    setZoom((z) => clampZoom({ s: z.s, x: d.x + e.clientX - d.px, y: d.y + e.clientY - d.py }, r.width, r.height));
  }, []);

  const onPointerUp = useCallback(() => {
    drag.current = null;
  }, []);

  const reset = useCallback(() => setZoom(NO_ZOOM), []);

  const style: CSSProperties =
    zoom.s === 1 ? {} : { transform: `translate(${zoom.x}px, ${zoom.y}px) scale(${zoom.s})`, transformOrigin: "0 0", cursor: drag.current ? "grabbing" : "grab" };

  return { zoom, reset, style, handlers: { onWheel, onPointerDown, onPointerMove, onPointerUp, onPointerCancel: onPointerUp } };
}
