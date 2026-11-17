// Cameras whose recorder refuses the sub stream (404 or no answer). They are
// shown on the main stream from the start, so a 4x4 grid does not spend
// seconds rediscovering this after every restart. Kept per computer: it is a
// property of the recorders this computer reaches.

const KEY = "culvms.noSubStream";

export function loadNoSub(): Set<number> {
  try {
    const ids = JSON.parse(window.localStorage.getItem(KEY) ?? "[]");
    return new Set(Array.isArray(ids) ? ids.filter((n): n is number => Number.isInteger(n)) : []);
  } catch {
    return new Set();
  }
}

function save(ids: Set<number>) {
  try {
    window.localStorage.setItem(KEY, JSON.stringify([...ids]));
  } catch {
    // Storage unavailable: remembered for this session only.
  }
}

/** Returns a new set with `id` added, saved. */
export function markNoSub(ids: Set<number>, id: number): Set<number> {
  const next = new Set(ids).add(id);
  save(next);
  return next;
}

/** Returns a new set without `id` (its sub stream played), saved. */
export function clearNoSub(ids: Set<number>, id: number): Set<number> {
  const next = new Set(ids);
  next.delete(id);
  save(next);
  return next;
}
