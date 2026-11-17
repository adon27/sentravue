import { describe, expect, it } from "vitest";
import { clampZoom, MAX_ZOOM, NO_ZOOM, zoomAt } from "./zoom";

describe("digital zoom", () => {
  it("zooms around the cursor: the point under it stays put", () => {
    const z = zoomAt(NO_ZOOM, 2, 300, 200, 800, 450);
    expect(z.s).toBe(2);
    // The picture point under the cursor before (300, 200) is still under it.
    expect((300 - z.x) / z.s).toBeCloseTo(300);
    expect((200 - z.y) / z.s).toBeCloseTo(200);
  });

  it("never leaves an empty edge and never goes below 1x or above the limit", () => {
    expect(clampZoom({ s: 2, x: 50, y: 50 }, 800, 450)).toEqual({ s: 2, x: 0, y: 0 });
    expect(clampZoom({ s: 2, x: -5000, y: -5000 }, 800, 450)).toEqual({ s: 2, x: -800, y: -450 });
    expect(zoomAt({ s: 1.1, x: 0, y: 0 }, 0.5, 10, 10, 800, 450)).toEqual(NO_ZOOM);
    let z = NO_ZOOM;
    for (let i = 0; i < 30; i++) z = zoomAt(z, 1.25, 400, 225, 800, 450);
    expect(z.s).toBe(MAX_ZOOM);
  });
});
