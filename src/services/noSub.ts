// Cameras whose recorder refuses the sub stream (404 or no answer) while the
// main stream plays. They are shown on the main stream from the start, so a
// 4x4 grid does not spend seconds rediscovering this after every restart.
// Kept per computer: it is a property of the recorders this computer reaches.
// Each entry expires after a week, so a sub stream that is switched on again
// at the recorder is used again.

const KEY = "sentravue.noSubStream";
const KEEP_MS = 7 * 24 * 3600 * 1000;
/** A stored entry younger than this is not rewritten. */
const REFRESH_MS = 24 * 3600 * 1000;

type Stored = Record<string, number>;

function read(): Stored {
  try {
    const raw = JSON.parse(window.localStorage.getItem(KEY) ?? "{}");
    return raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Stored) : {};
  } catch {
    return {};
  }
}

function write(s: Stored) {
  try {
    window.localStorage.setItem(KEY, JSON.stringify(s));
  } catch {
    // Storage unavailable: remembered for this session only.
  }
}

/** Cameras known to have no usable sub stream, as of `now`. */
export function loadNoSub(now = Date.now()): Set<number> {
  const s = read();
  return new Set(
    Object.entries(s)
      .filter(([, at]) => typeof at === "number" && now - at < KEEP_MS)
      .map(([id]) => Number(id))
      .filter(Number.isInteger),
  );
}

/** Remembers `id` (its main stream played after the sub stream failed). */
export function rememberNoSub(id: number, now = Date.now()) {
  const s = read();
  // Called on every status update of a live tile: write only when the
  // entry is new or a day old, not every few seconds.
  const at = s[String(id)];
  if (typeof at === "number" && now - at >= 0 && now - at < REFRESH_MS) return;
  s[String(id)] = now;
  write(s);
}

/** Forgets `id` (its sub stream played). */
export function forgetNoSub(id: number) {
  const s = read();
  if (!(String(id) in s)) return;
  delete s[String(id)];
  write(s);
}
