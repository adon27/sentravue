// A smaller grid hides cameras instead of dropping them; a larger one brings them back.

import { describe, expect, it } from "vitest";
import { differsFromLayout, resizeGrid } from "./grid";

describe("grid resize", () => {
  const four = { rows: 2, cols: 2, tiles: [1, 2, 3, 4], layoutId: 5 };

  it("hides the cameras that do not fit and keeps the rest", () => {
    const r = resizeGrid(four, 1, 1, []);
    expect(r.working).toEqual({ rows: 1, cols: 1, tiles: [1], layoutId: 5 });
    expect(r.hidden).toEqual([2, 3, 4]);
  });

  it("brings hidden cameras back in order when the grid grows", () => {
    const small = resizeGrid(four, 1, 1, []);
    const big = resizeGrid(small.working, 2, 2, small.hidden);
    expect(big.working.tiles).toEqual([1, 2, 3, 4]);
    expect(big.hidden).toEqual([]);
    const huge = resizeGrid(small.working, 3, 3, small.hidden);
    expect(huge.working.tiles).toEqual([1, 2, 3, 4, null, null, null, null, null]);
  });

  it("moves cameras into empty tiles before hiding any", () => {
    const r = resizeGrid({ rows: 2, cols: 2, tiles: [null, 2, null, 4] }, 1, 2, []);
    expect(r.working.tiles).toEqual([4, 2]);
    expect(r.hidden).toEqual([]);
  });

  it("never shows a camera twice", () => {
    // Camera 3 was hidden, then placed again by hand.
    const r = resizeGrid({ rows: 1, cols: 2, tiles: [1, 3] }, 2, 2, [3, 4]);
    expect(r.working.tiles).toEqual([1, 3, 4, null]);
    expect(r.hidden).toEqual([]);
  });

  it("shrinking twice keeps every camera", () => {
    const a = resizeGrid({ rows: 3, cols: 3, tiles: [1, 2, 3, 4, 5, 6, 7, 8, 9] }, 2, 2, []);
    const b = resizeGrid(a.working, 1, 1, a.hidden);
    expect([...b.working.tiles, ...b.hidden].sort()).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9]);
    const c = resizeGrid(b.working, 3, 3, b.hidden);
    expect(c.working.tiles.filter((t) => t !== null).sort()).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9]);
  });
});

describe("unsaved view changes", () => {
  const saved = { rows: 2, cols: 2, tiles: [{ index: 0, channel_id: 1 }, { index: 3, channel_id: 4 }] };
  it("matches the saved view", () => {
    expect(differsFromLayout({ rows: 2, cols: 2, tiles: [1, null, null, 4] }, saved)).toBe(false);
  });
  it("sees a changed tile or grid", () => {
    expect(differsFromLayout({ rows: 2, cols: 2, tiles: [1, 2, null, 4] }, saved)).toBe(true);
    expect(differsFromLayout({ rows: 1, cols: 1, tiles: [1] }, saved)).toBe(true);
  });
});
