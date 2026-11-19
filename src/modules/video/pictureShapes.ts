// The picture shape of each camera, shared by Live View and Playback: the
// shape chosen for a camera (right-click on its picture) is remembered for
// this user, and every other camera uses the Settings default
// ("live.picture_shape", stretch unless changed). One shared copy, so a
// change on one page shows at once on the other.

import { useCallback, useEffect, useSyncExternalStore } from "react";
import { errorMessage } from "../../services/api";
import { loadLivePrefs, patchLivePrefs, pictureShapes } from "../../services/livePrefs";
import { useApp } from "../../services/store";
import { DEFAULT_ASPECT, isAspectMode, pictureShapeFor, type AspectMode } from "./aspect";

/** `shapes` with camera `channelId` set to `mode`, or back to the default (null). Exported for tests. */
export function withShape(shapes: Record<number, AspectMode>, channelId: number, mode: AspectMode | null): Record<number, AspectMode> {
  const next = { ...shapes };
  if (mode === null) delete next[channelId];
  else next[channelId] = mode;
  return next;
}

let shared: Record<number, AspectMode> = {};
const listeners = new Set<() => void>();
function setShared(next: Record<number, AspectMode>) {
  shared = next;
  listeners.forEach((l) => l());
}
function subscribe(l: () => void) {
  listeners.add(l);
  return () => listeners.delete(l);
}
const snapshot = () => shared;

/** Reads the signed-in user's remembered shapes again (on every page that shows video). */
function reload() {
  loadLivePrefs()
    .then((d) => setShared(pictureShapes(d)))
    .catch(() => undefined);
}

export function usePictureShapes(): {
  shapeOf: (channelId: number) => AspectMode;
  /** True when the camera has its own shape rather than the Settings default. */
  hasOwnShape: (channelId: number) => boolean;
  /** Sets a camera's own shape; null returns it to the Settings default. */
  setShape: (channelId: number, mode: AspectMode | null) => void;
} {
  const setting = useApp((s) => s.settings["live.picture_shape"]);
  const user = useApp((s) => s.session?.user_id ?? null);
  const fallback = isAspectMode(setting) ? setting : DEFAULT_ASPECT;
  const saved = useSyncExternalStore(subscribe, snapshot, snapshot);

  // Another user signs in: their own shapes, not the previous user's.
  useEffect(() => {
    setShared({});
    reload();
  }, [user]);

  const shapeOf = useCallback((channelId: number) => pictureShapeFor(saved, channelId, fallback), [saved, fallback]);
  const hasOwnShape = useCallback((channelId: number) => saved[channelId] !== undefined, [saved]);

  const setShape = useCallback((channelId: number, mode: AspectMode | null) => {
    // Shown at once; saved from the stored document as it is now, so a
    // late or failed first load never drops other cameras' shapes.
    setShared(withShape(shared, channelId, mode));
    loadLivePrefs()
      .then((d) => {
        const next = withShape(pictureShapes(d), channelId, mode);
        setShared(next);
        return patchLivePrefs({ pictureShapes: next });
      })
      .catch((e: unknown) => useApp.getState().toast("error", `The picture shape was not saved: ${errorMessage(e)}`));
  }, []);

  return { shapeOf, hasOwnShape, setShape };
}
