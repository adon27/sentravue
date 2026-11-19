// Per-user Live View preferences, stored in the database through the one
// preference key the backend accepts ("live.working_layout"). The document
// holds the working grid (rows, cols, tiles, layoutId) plus:
//   startupView: id of the view opened full screen after sign-in, or null
//   cameraList:  { mode: "place" | "recorder", label: "both" | "name" | "ip" }
//   pictureShapes: { [channelId]: AspectMode }, the picture shape chosen per camera
// Older builds read only the grid fields and ignore the rest.
//
// Audit FE-02: a failed load is never cached and never saved over: until the
// document has been read, patchLivePrefs refuses to save. Saves report their
// outcome, and a pending save is sent before sign-out.

import { api } from "./api";
import { onBeforeSignOut, useApp } from "./store";
import { isAspectMode, type AspectMode } from "../modules/video/aspect";

export const LIVE_PREF_KEY = "live.working_layout";

export type TreeMode = "place" | "recorder";
export type RecorderLabel = "both" | "name" | "ip";
export interface CameraListPrefs {
  mode: TreeMode;
  label: RecorderLabel;
}
export const DEFAULT_CAMERA_LIST: CameraListPrefs = { mode: "recorder", label: "both" };

type Doc = Record<string, unknown>;

/** The stored document once read; null until a load has succeeded. */
let doc: Doc | null = null;
let docUser: number | null = null;
let loading: Promise<Doc> | null = null;
let timer: number | undefined;
let waiters: Array<{ resolve: () => void; reject: (e: unknown) => void }> = [];

function currentUser(): number | null {
  return useApp.getState().session?.user_id ?? null;
}

/** Reads the document. Rejects if it cannot be read; the failure is not cached. */
export function loadLivePrefs(): Promise<Doc> {
  const user = currentUser();
  if (user !== docUser) {
    doc = null;
    loading = null;
    docUser = user;
  }
  if (doc) return Promise.resolve(doc);
  loading ??= api
    .getPreference(LIVE_PREF_KEY)
    .then((raw) => {
      let parsed: unknown = {};
      try {
        parsed = raw ? JSON.parse(raw) : {};
      } catch {
        // A damaged document is replaced by the next save.
        parsed = {};
      }
      doc = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? (parsed as Doc) : {};
      return doc;
    })
    .catch((e: unknown) => {
      loading = null;
      throw e;
    });
  return loading;
}

function save(): Promise<void> {
  window.clearTimeout(timer);
  timer = undefined;
  const pending = waiters;
  waiters = [];
  const snapshot = JSON.stringify(doc ?? {});
  return api.setPreference(LIVE_PREF_KEY, snapshot).then(
    () => pending.forEach((w) => w.resolve()),
    (e: unknown) => {
      pending.forEach((w) => w.reject(e));
      throw e;
    },
  );
}

/**
 * Merges `patch` into the document and saves it shortly after (several
 * changes in a row are saved together). Resolves when the save is done;
 * rejects if the document was never read or the save fails.
 */
export function patchLivePrefs(patch: Doc): Promise<void> {
  if (doc === null || currentUser() !== docUser) return Promise.reject(new Error("Your preferences have not been loaded yet, so this change was not saved."));
  doc = { ...doc, ...patch };
  window.clearTimeout(timer);
  const done = new Promise<void>((resolve, reject) => waiters.push({ resolve, reject }));
  timer = window.setTimeout(() => void save().catch(() => undefined), 500);
  return done;
}

/** Sends a pending save now (used before sign-out). */
export function flushLivePrefs(): Promise<void> {
  if (timer === undefined) return Promise.resolve();
  return save();
}

onBeforeSignOut(() => flushLivePrefs().catch(() => undefined));

export function cameraListPrefs(d: Doc | null): CameraListPrefs {
  const v = (d?.cameraList ?? {}) as Partial<CameraListPrefs>;
  return {
    mode: v.mode === "place" || v.mode === "recorder" ? v.mode : DEFAULT_CAMERA_LIST.mode,
    label: v.label === "name" || v.label === "ip" || v.label === "both" ? v.label : DEFAULT_CAMERA_LIST.label,
  };
}

/** Picture shapes chosen per camera; unknown entries are left out. */
export function pictureShapes(d: Doc | null): Record<number, AspectMode> {
  const raw = d?.pictureShapes;
  const out: Record<number, AspectMode> = {};
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
  for (const [k, v] of Object.entries(raw)) {
    const id = Number(k);
    if (Number.isInteger(id) && isAspectMode(v)) out[id] = v;
  }
  return out;
}

export function startupView(d: Doc | null): number | null {
  return typeof d?.startupView === "number" ? d.startupView : null;
}

/** For tests. */
export function resetLivePrefsCache() {
  doc = null;
  docUser = null;
  loading = null;
  waiters = [];
  window.clearTimeout(timer);
  timer = undefined;
}
