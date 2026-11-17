import { useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "../services/api";
import { useApp } from "../services/store";

/**
 * Loads data and refreshes it on an interval. Polling pauses while the
 * window is hidden. `reload` refetches immediately.
 */
export function usePolling<T>(loader: () => Promise<T>, intervalMs: number, deps: unknown[] = []) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const loaderRef = useRef(loader);
  loaderRef.current = loader;
  const generation = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++generation.current;
    try {
      const result = await loaderRef.current();
      if (mine === generation.current) {
        setData(result);
        setError(null);
      }
    } catch (e) {
      if (mine === generation.current) setError(errorMessage(e));
    } finally {
      if (mine === generation.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    setLoading(true);
    void reload();
    if (intervalMs <= 0) return;
    // One timed refresh at a time: a request slower than the interval would
    // otherwise start another each tick, every result would arrive "stale"
    // and be dropped, and the data would freeze while requests pile up.
    // A request that never answers is given up after three intervals, so
    // polling cannot stop for good.
    let inFlightSince = 0;
    const timer = window.setInterval(() => {
      if (document.visibilityState !== "visible") return;
      if (inFlightSince && Date.now() - inFlightSince < intervalMs * 3) return;
      const mine = Date.now();
      inFlightSince = mine;
      void reload().finally(() => {
        if (inFlightSince === mine) inFlightSince = 0;
      });
    }, intervalMs);
    return () => {
      generation.current++;
      window.clearInterval(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [intervalMs, reload, ...deps]);

  return { data, error, loading, reload, setData };
}

/**
 * True while the window is visible, and for `graceMs` after it is hidden.
 * Used to stop decoding video nobody can see without thrashing streams on
 * a brief alt-tab.
 */
export function usePageActive(graceMs = 15_000): boolean {
  const [active, setActive] = useState(document.visibilityState === "visible");
  useEffect(() => {
    let timer: number | undefined;
    const onChange = () => {
      window.clearTimeout(timer);
      if (document.visibilityState === "visible") setActive(true);
      else timer = window.setTimeout(() => setActive(false), graceMs);
    };
    document.addEventListener("visibilitychange", onChange);
    return () => {
      document.removeEventListener("visibilitychange", onChange);
      window.clearTimeout(timer);
    };
  }, [graceMs]);
  return active;
}

/** Keys a focused control uses itself, so page shortcuts must leave them alone (audit FE-05). */
const ACTIVATE_KEYS = new Set(["Enter", " "]);
const NAV_KEYS = new Set(["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown"]);
const INTERACTIVE = 'button, a[href], summary, [role="button"], [role="link"], [role="treeitem"], [role="menuitem"], [role="menuitemcheckbox"], [role="tab"], [role="radio"], [role="option"], [role="gridcell"], [role="switch"], [role="slider"], [role="checkbox"]';
const NAVIGABLE = '[role="treeitem"], [role="menuitem"], [role="menuitemcheckbox"], [role="tab"], [role="radio"], [role="option"], [role="gridcell"], [role="slider"]';

/** True when a page shortcut should ignore this key press. Exported for tests. */
export function hotkeyBlocked(e: KeyboardEvent): boolean {
  if (e.defaultPrevented) return true;
  // Nothing behind the lock screen or before sign-in reacts to page shortcuts.
  if (useApp.getState().phase !== "ready") return true;
  const target = e.target as HTMLElement | null;
  const tag = target?.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target?.isContentEditable) return true;
  if (document.querySelector('[role="dialog"]')) return true;
  // An open context menu owns the keyboard (arrows, Escape, Delete...).
  if (document.querySelector('[role="menu"]')) return true;
  const el = target instanceof Element ? target.closest(INTERACTIVE) : null;
  if (el) {
    if (ACTIVATE_KEYS.has(e.key)) return true;
    if (NAV_KEYS.has(e.key) && el.matches(NAVIGABLE)) return true;
  }
  if (target instanceof Element && target.closest("[data-hotkeys-ignore]")) return true;
  return false;
}

/**
 * Calls `handler` for page shortcuts. Ignored while typing, while a dialog
 * or context menu is open, behind the lock screen, and for Enter / Space (and arrow keys in
 * lists, tabs and sliders) on the control that has focus.
 */
export function useHotkeys(handler: (e: KeyboardEvent) => void, enabled = true) {
  const ref = useRef(handler);
  ref.current = handler;
  useEffect(() => {
    if (!enabled) return;
    const onKey = (e: KeyboardEvent) => {
      if (hotkeyBlocked(e)) return;
      ref.current(e);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [enabled]);
}
