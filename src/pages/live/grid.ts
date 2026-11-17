// Grid helpers for Live View, kept free of React so they can be tested.

import type { Layout } from "../../services/api";
import { fitTiles, layoutTiles } from "./ViewEditor";

export interface GridState {
  rows: number;
  cols: number;
  tiles: Array<number | null>;
}

/**
 * Changes the grid size without losing cameras. Cameras that no longer fit
 * are kept in `hidden` (in order) and put back into empty tiles when the grid
 * grows again. Cameras already on screen are never duplicated.
 */
export function resizeGrid<T extends GridState>(w: T, rows: number, cols: number, hidden: number[]): { working: T; hidden: number[] } {
  const cells = rows * cols;
  const tiles = fitTiles(w.tiles, cells);
  const onScreen = new Set(tiles.filter((t): t is number => t !== null));
  // Cameras that dropped off now, then the ones hidden earlier.
  const dropped = w.tiles.filter((t): t is number => t !== null && !onScreen.has(t));
  const queue = [...dropped, ...hidden].filter((id, i, all) => !onScreen.has(id) && all.indexOf(id) === i);
  for (let i = 0; i < tiles.length && queue.length > 0; i++) {
    if (tiles[i] === null) tiles[i] = queue.shift()!;
  }
  return { working: { ...w, rows, cols, tiles }, hidden: queue };
}

/** True when the grid on screen differs from the saved view. */
export function differsFromLayout(w: GridState, l: Pick<Layout, "rows" | "cols" | "tiles">): boolean {
  if (w.rows !== l.rows || w.cols !== l.cols) return true;
  const saved = layoutTiles(l);
  return saved.length !== w.tiles.length || saved.some((t, i) => t !== w.tiles[i]);
}
