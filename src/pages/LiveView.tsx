// Live surveillance: camera list, saved views, video grid.
//
// Stream economy: only tiles that are on screen are mounted, so only they
// hold a stream. A maximised tile unmounts the others. Grids larger than
// the configured threshold use sub streams; a maximised or small grid uses
// main streams. The video engine (modules/video) is unchanged; this page
// only arranges it.
//
// Layout follows SmartPSS so operators keep their habits: camera list and
// Views on the left, one control bar along the bottom of the grid.

import {
  AlertTriangle,
  Camera,
  CircleDot,
  CirclePlay,
  Expand,
  Info,
  LayoutDashboard,
  Maximize2,
  Minimize2,
  Move,
  PanelLeftClose,
  PanelLeftOpen,
  Pencil,
  Route,
  Plus,
  RotateCcw,
  Save,
  Square,
  Star,
  Trash2,
  Users,
  Video,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from "react";
import { windowFullscreen } from "../services/windowFullscreen";
import { api, errorMessage, type Layout, type StreamProfile, type TreeChannel } from "../services/api";
import { formatBitrate } from "../services/format";
import { saveSnapshot, snapshotName } from "../services/snapshot";
import { forgetNoSub, loadNoSub, rememberNoSub } from "../services/noSub";
import { attempt, useApp } from "../services/store";
import { loadLivePrefs, patchLivePrefs, startupView } from "../services/livePrefs";
import { useHotkeys, usePageActive, usePolling } from "../hooks";
import { VideoTile, type TileHandle } from "../modules/video/VideoTile";
import { CameraList } from "../components/CameraList";
import { PtzControls } from "../components/PtzControls";
import { Button, Confirm, ContextMenu, cx, EmptyState, Field, IconButton, Modal, Notice, Select, type MenuItem } from "../components/ui";
import { fitTiles, layoutTiles, MAX_GRID, ViewEditor } from "./live/ViewEditor";
import { differsFromLayout, resizeGrid } from "./live/grid";
import { dueTour, loadTours, releaseStopped, scheduleActive, tourHasCameras, tourTilesAt, type Tour } from "../services/tours";
import { ASPECT_LABELS, type AspectMode } from "../modules/video/aspect";
import { usePictureShapes } from "../modules/video/pictureShapes";

const PRESETS = [1, 2, 3, 4, 5, 6, 8] as const; // n x n: 1, 4, 9, 16, 25, 36, 64 tiles
type Mode = "auto" | StreamProfile;

interface Working {
  rows: number;
  cols: number;
  tiles: Array<number | null>;
  layoutId: number | null;
}

const DEFAULT_WORKING: Working = { rows: 2, cols: 2, tiles: [null, null, null, null], layoutId: null };

/** Grids above this many tiles ask first (8×8 is the largest preset). */
const BIG_GRID = 64;
/** The running tour: what was on screen before, to put back when it stops. */
type TouringState = { id: string; startedAt: number; scheduled: boolean; before: Working };
/** The running tour and the hand-stopped scheduled tours, kept while Live View is not shown. */
let keptTour: TouringState | null = null;
const keptStoppedByHand = new Set<string>();
/** Whose they are: another user signing in starts clean. */
let keptFor: number | null = null;
function keptTourFor(userId: number | null): TouringState | null {
  if (keptFor !== userId) {
    keptFor = userId;
    keptTour = null;
    keptStoppedByHand.clear();
  }
  return keptTour;
}
/** How long a camera stays on main after sub-stream time-outs (no 404) before sub is tried again. */
const GUESSED_NO_SUB_MS = 10 * 60_000;

/** Plain words for a tile's stream state, for its accessible name. */
const STATE_WORDS: Record<string, string> = {
  live: "live",
  connecting: "connecting",
  reconnecting: "reconnecting",
  paused: "paused",
  error: "no video",
  stopped: "stopped",
  auth_failed: "sign-in refused",
  unsupported: "cannot play",
  idle: "waiting",
};

/** Stream choice in plain words; the stored values stay auto / main / sub. */
const QUALITY_LABEL: Record<Mode, string> = { auto: "Quality: Auto", main: "Quality: High", sub: "Quality: Low" };

/**
 * Places several cameras at once (a whole recorder dragged or double-clicked,
 * as in SmartPSS). Cameras already on screen are skipped; the rest fill empty
 * tiles from `start` onward, then the empty tiles before it. Tiles already in
 * use are never replaced. If the grid is too small it grows to the smallest
 * square that holds everything (up to 8x8); cameras beyond that are left out
 * and counted in `left`. Exported for tests.
 */
export function placeMany(w: Working, start: number, ids: number[]): { working: Working; added: number; left: number } {
  const onScreen = new Set(w.tiles.filter((t): t is number => t !== null));
  const add = ids.filter((id, i) => !onScreen.has(id) && ids.indexOf(id) === i);
  if (add.length === 0) return { working: w, added: 0, left: 0 };
  let { rows, cols } = w;
  let tiles = w.tiles.slice();
  const free = tiles.filter((t) => t === null).length;
  if (add.length > free) {
    const need = onScreen.size + add.length;
    const n = PRESETS.find((p) => p * p >= need) ?? PRESETS[PRESETS.length - 1];
    if (n * n > rows * cols) {
      rows = n;
      cols = n;
      tiles = fitTiles(tiles, n * n);
    }
  }
  const order = [...tiles.keys()].map((i) => (i + Math.max(0, Math.min(start, tiles.length - 1))) % tiles.length);
  let k = 0;
  for (const i of order) {
    if (k >= add.length) break;
    if (tiles[i] === null) tiles[i] = add[k++];
  }
  const changed = rows !== w.rows || cols !== w.cols || k > 0;
  return { working: changed ? { rows, cols, tiles, layoutId: null } : w, added: k, left: add.length - k };
}

/** Validates a stored working grid; anything malformed is ignored. Exported for tests. */
export function parseWorking(raw: unknown): Working | null {
  if (!raw || typeof raw !== "object") return null;
  const w = raw as Partial<Working>;
  if (typeof w.rows === "number" && typeof w.cols === "number" && w.rows >= 1 && w.rows <= MAX_GRID && w.cols >= 1 && w.cols <= MAX_GRID && Array.isArray(w.tiles)) {
    const tiles = w.tiles.map((t) => (typeof t === "number" ? t : null));
    return { rows: w.rows, cols: w.cols, tiles: fitTiles(tiles, w.rows * w.cols), layoutId: typeof w.layoutId === "number" ? w.layoutId : null };
  }
  return null;
}

/** The startup view is applied once per sign-in, not on every visit to Live View. */
let startupAppliedFor: string | null = null;

// ---- dialogs -------------------------------------------------------------------

function CustomGridDialog({ rows, cols, onApply, onClose }: { rows: number; cols: number; onApply: (r: number, c: number) => void; onClose: () => void }) {
  const [r, setR] = useState(rows);
  const [c, setC] = useState(cols);
  // A very large grid asks once more before it is applied.
  const [asked, setAsked] = useState(false);
  const options = Array.from({ length: MAX_GRID }, (_, i) => i + 1);
  const tiles = r * c;
  const big = tiles > BIG_GRID;
  return (
    <Modal
      title="Custom grid"
      onClose={onClose}
      width={380}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="filled"
            onClick={() => {
              if (big && !asked) setAsked(true);
              else onApply(r, c);
            }}
          >
            {big && asked ? `Show ${tiles} tiles` : "Apply"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-2 gap-3">
        <Field label="Rows">
          <Select
            value={r}
            onChange={(e) => {
              setR(Number(e.target.value));
              setAsked(false);
            }}
          >
            {options.map((n) => (
              <option key={n}>{n}</option>
            ))}
          </Select>
        </Field>
        <Field label="Columns">
          <Select
            value={c}
            onChange={(e) => {
              setC(Number(e.target.value));
              setAsked(false);
            }}
          >
            {options.map((n) => (
              <option key={n}>{n}</option>
            ))}
          </Select>
        </Field>
      </div>
      <p className="mt-3 text-xs text-muted">{tiles} tiles</p>
      {tiles > 16 && !big && <p className="mt-1 text-[11px] text-warn">Large grids use low quality. How many play smoothly depends on this computer.</p>}
      {big && (
        <div className="mt-2">
          <Notice tone="warn">{asked ? `Show ${tiles} videos at once? This can make the computer slow.` : `${tiles} videos at once can make the computer slow.`}</Notice>
        </div>
      )}
    </Modal>
  );
}

// ---- page ----------------------------------------------------------------------

export function LiveViewPage({ paused }: { paused: boolean }) {
  const session = useApp((s) => s.session)!;
  const go = useApp((s) => s.go);
  const can = useApp((s) => s.can);
  const toast = useApp((s) => s.toast);
  const focusChannel = useApp((s) => s.focusChannel);
  const threshold = useApp((s) => Number(s.settings["stream.main_stream_max_tiles"] ?? "4"));
  const pageActive = usePageActive();

  const tree = usePolling(() => api.cameraTree(), 10_000);
  const layouts = usePolling(() => api.listLayouts(), 0);
  const devices = usePolling(() => (can("devices.view") ? api.listDevices() : Promise.resolve([])), 60_000);
  const stats = usePolling(() => api.streamStats(), paused ? 0 : 3000);
  const recording = usePolling(() => (can("recording.manage") ? api.recordingStatus() : Promise.resolve(null)), 15_000);

  const [working, setWorking] = useState<Working>(DEFAULT_WORKING);
  const [restored, setRestored] = useState(false);
  const [prefsError, setPrefsError] = useState<string | null>(null);
  const [prefsAttempt, setPrefsAttempt] = useState(0);
  const [startup, setStartup] = useState<number | null>(null);
  const [selected, setSelected] = useState(0);
  const [maximised, setMaximised] = useState<number | null>(null);
  /** PTZ control panel docked over Live View, for the selected camera (SmartPSS-style). */
  const [ptzOpen, setPtzOpen] = useState(false);
  const [mode, setMode] = useState<Mode>("auto");
  /** Stream chosen by hand, per camera (channel id), so it follows the camera when tiles move. */
  const [overrides, setOverrides] = useState<Record<number, StreamProfile>>({});
  /** Window scale per camera (SmartPSS "Window Scale"), remembered by channel id. */
  const { shapeOf, hasOwnShape, setShape } = usePictureShapes();
  /** Last stream state of each camera on screen, for the tiles' accessible names. */
  const [tileStatus, setTileStatus] = useState<Record<number, string>>({});
  /** The grid as last rendered, for snapshots (Undo) and callbacks that must not change identity. */
  const workingRef = useRef(working);
  workingRef.current = working;
  /** Cameras pushed off by a smaller grid; they come back when it grows (in order). */
  const parkedRef = useRef<number[]>([]);
  /** Cameras whose main stream could not be decoded here; they use the sub stream. */
  const fellBack = useRef(new Set<number>());
  // Cameras whose sub stream the recorder refuses: shown on the main stream.
  const [noSub, setNoSub] = useState<Set<number>>(() => loadNoSub());
  /** Cameras moved to main after sub-stream time-outs only, with the timer that moves them back. */
  const guessedNoSub = useRef(new Map<number, number>());
  useEffect(() => {
    const timers = guessedNoSub.current;
    return () => timers.forEach((t) => window.clearTimeout(t));
  }, []);
  const [showInfo, setShowInfo] = useState(true);
  const [fullscreen, setFullscreen] = useState(false);
  const [panelOpen, setPanelOpen] = useState(true);
  const [panelWidth, setPanelWidth] = useState(270);
  const [menu, setMenu] = useState<{ x: number; y: number; items: MenuItem[]; label: string } | null>(null);
  const [dialog, setDialog] = useState<
    | { kind: "custom" }
    | { kind: "delete"; layout: Layout }
    // fromScreen: opened by Save view for the current screen; the screen then shows the new view.
    | { kind: "editor"; layout: Layout | null; fromScreen?: boolean }
    | { kind: "replace"; layout: Layout }
    | { kind: "stopRec"; id: number; name: string }
    | null
  >(null);
  const [dragOver, setDragOver] = useState<number | null>(null);
  const tileRefs = useRef(new Map<number, TileHandle>());
  const gridRef = useRef<HTMLDivElement>(null);
  /** Full screen: the Exit button shows for a moment after the mouse moves. */
  const [exitShown, setExitShown] = useState(false);
  const exitTimer = useRef<number | undefined>(undefined);

  const hosts = useMemo(() => new Map((devices.data ?? []).map((d) => [d.id, d.host])), [devices.data]);

  // The arrangement on screen is stored per user in the database (not in
  // browser storage), so it follows the user and can never refer to
  // cameras of a different database.
  useEffect(() => {
    let cancelled = false;
    loadLivePrefs()
      .then((doc) => {
        if (cancelled) return;
        const w = parseWorking(doc);
        if (w) setWorking(w);
        setStartup(startupView(doc));
        setPrefsError(null);
        setRestored(true);
      })
      .catch((e: unknown) => {
        // Never save over a layout that could not be read.
        if (!cancelled) setPrefsError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [session.user_id, prefsAttempt]);

  // ---- tours (Tour & Task) ----
  const [tours, setTours] = useState<Tour[]>([]);
  const [tourChoice, setTourChoice] = useState<string>("");
  /** The running tour: what was on screen before, to put back when it stops. */
  // Kept outside the page, so a tour carries on (and a stopped scheduled tour
  // stays stopped) while the guard looks at another page and comes back.
  const [touring, setTouring] = useState<TouringState | null>(() => keptTourFor(useApp.getState().session?.user_id ?? null));
  useEffect(() => {
    keptTour = touring;
  }, [touring]);
  const touringRef = useRef(touring);
  touringRef.current = touring;
  const toursRef = useRef(tours);
  toursRef.current = tours;
  /**
   * Scheduled tours the operator stopped (or took the grid from) during
   * their current run. The schedule skips them until that run ends.
   */
  const stoppedByHand = useRef(keptStoppedByHand);
  // Until the tours are read, a kept tour must not be judged (it would look
  // deleted, or not due, and be stopped as Live View comes back).
  const [toursLoaded, setToursLoaded] = useState(false);
  useEffect(() => {
    if (!restored) return;
    loadTours()
      .then((t) => {
        setTours(t);
        setTourChoice((c) => c || (t.find(tourHasCameras)?.id ?? ""));
      })
      .catch(() => undefined)
      .finally(() => setToursLoaded(true));
  }, [restored]);

  // `working` is read through a ref so startTour keeps its identity while
  // the grid changes (a new identity re-ran the schedule check at once).
  const startTour = useCallback(
    (id: string, scheduled: boolean) => {
      const t = tours.find((x) => x.id === id);
      if (!t || !tourHasCameras(t)) return;
      if (!scheduled) stoppedByHand.current.delete(id);
      setMaximised(null);
      // Read now: the updater runs during the next render, after the ref holds the tour's grid.
      const screen = touringRef.current?.before ?? workingRef.current;
      setTouring((cur) => ({ id, startedAt: Date.now(), scheduled, before: cur?.before ?? screen }));
      setWorking({ rows: t.size, cols: t.size, tiles: tourTilesAt(t, 0), layoutId: null });
      setSelected(0);
    },
    [tours],
  );

  /** Pauses every scheduled tour due now until its current run ends. */
  const holdSchedules = useCallback(() => {
    const now = new Date();
    for (const t of toursRef.current) if (scheduleActive(t.schedule, now)) stoppedByHand.current.add(t.id);
  }, []);

  /** Stops the running tour and puts back what was on screen before it. */
  const stopTour = useCallback(
    (byHand: boolean) => {
      const cur = touringRef.current;
      if (!cur) return;
      if (byHand) holdSchedules();
      touringRef.current = null;
      setTouring(null);
      setWorking(cur.before);
    },
    [holdSchedules],
  );

  /**
   * The operator changes the grid while a tour runs: the tour stops and the
   * grid stays as it is, so the change applies to what is on screen.
   */
  const takeOver = useCallback(() => {
    if (!touringRef.current) return;
    holdSchedules();
    touringRef.current = null;
    setTouring(null);
    toast("info", "Tour stopped");
  }, [holdSchedules, toast]);

  // Advance the running tour once a second.
  useEffect(() => {
    if (!touring || !toursLoaded) return;
    const t = tours.find((x) => x.id === touring.id);
    if (!t) {
      stopTour(false);
      return;
    }
    const tick = () => {
      // Stopped in the meantime (the operator took over the grid).
      if (touringRef.current?.id !== touring.id) return;
      const tiles = tourTilesAt(t, Math.floor((Date.now() - touring.startedAt) / 1000));
      setWorking((w) => (w.rows === t.size && w.tiles.length === tiles.length && w.tiles.every((x, i) => x === tiles[i]) ? w : { rows: t.size, cols: t.size, tiles, layoutId: null }));
    };
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [touring, tours, toursLoaded, stopTour]);

  // Scheduled tours start and stop by themselves; a tour started by hand is
  // left alone, and one stopped by hand stays stopped until its run ends.
  useEffect(() => {
    if (!restored || !toursLoaded) return;
    const check = () => {
      const now = new Date();
      releaseStopped(tours, now, stoppedByHand.current);
      const cur = touringRef.current;
      if (cur && !cur.scheduled) return;
      const due = dueTour(tours, now, stoppedByHand.current);
      if (due && cur?.id !== due.id) startTour(due.id, true);
      else if (!due && cur?.scheduled) stopTour(false);
    };
    check();
    const timer = window.setInterval(check, 15_000);
    return () => window.clearInterval(timer);
  }, [restored, toursLoaded, tours, startTour, stopTour]);

  useEffect(() => {
    if (!restored) return;
    // A running tour changes the grid every few seconds; that is not saved.
    if (touringRef.current) return;
    void patchLivePrefs({ rows: working.rows, cols: working.cols, tiles: working.tiles, layoutId: working.layoutId }).catch(() => undefined);
  }, [working, restored]);

  const channels = useMemo(() => new Map((tree.data?.channels ?? []).map((c) => [c.id, c])), [tree.data]);
  const inUse = useMemo(() => new Set(working.tiles.filter((t): t is number => t !== null)), [working.tiles]);
  const currentLayout = layouts.data?.find((l) => l.id === working.layoutId) ?? null;
  const cells = working.rows * working.cols;
  const recordingNow = useMemo(() => new Map((recording.data?.active ?? []).map((a) => [a.channel_id, a])), [recording.data]);
  const editable = (l: Layout) => !l.is_shared || can("layouts.shared");
  /** The open saved view has changes on screen that are not saved. */
  const viewChanged = currentLayout !== null && differsFromLayout(working, currentLayout);
  const layoutsRef = useRef(layouts.data);
  layoutsRef.current = layouts.data;

  // ---- Undo ----
  // Changes that throw away what is on screen offer Undo on their message.
  type Snapshot = { working: Working; parked: number[] };
  const snap = (): Snapshot => ({ working: workingRef.current, parked: parkedRef.current.slice() });
  /** True when the screen holds something not kept in a saved view. */
  const unsavedNow = useCallback(() => {
    const w = workingRef.current;
    const l = w.layoutId === null ? undefined : layoutsRef.current?.find((x) => x.id === w.layoutId);
    return l ? differsFromLayout(w, l) : w.tiles.some((t) => t !== null);
  }, []);
  const restore = useCallback(
    (s: Snapshot) => {
      takeOver();
      setMaximised(null);
      parkedRef.current = s.parked;
      setWorking(s.working);
    },
    [takeOver],
  );
  // An Undo is for the change that offered it. The next change to the wall
  // withdraws it, so an old Undo cannot roll back newer work.
  const undoOffer = useRef<{ id: number; armed: boolean } | null>(null);
  const offerUndo = useCallback(
    (text: string, s: Snapshot) => {
      if (undoOffer.current) useApp.getState().dismissToast(undoOffer.current.id);
      undoOffer.current = { id: toast("info", text, { label: "Undo", run: () => restore(s) }), armed: false };
    },
    [toast, restore],
  );
  useEffect(() => {
    const offer = undoOffer.current;
    if (!offer) return;
    // The first change after the offer is its own; any later one withdraws it.
    if (!offer.armed) offer.armed = true;
    else {
      useApp.getState().dismissToast(offer.id);
      undoOffer.current = null;
    }
  }, [working]);

  const setGrid = useCallback(
    (rows: number, cols: number) => {
      takeOver();
      const before = { working: workingRef.current, parked: parkedRef.current.slice() };
      const r = resizeGrid(before.working, rows, cols, before.parked);
      const hidden = r.hidden.filter((id) => !before.parked.includes(id)).length;
      parkedRef.current = r.hidden;
      setMaximised(null);
      setWorking(r.working);
      setSelected(0);
      // Cameras that no longer fit are kept and come back on a larger grid.
      if (hidden > 0) offerUndo(`${hidden} ${hidden === 1 ? "camera" : "cameras"} hidden. ${hidden === 1 ? "It comes" : "They come"} back on a larger grid.`, before);
    },
    [takeOver, offerUndo],
  );

  const place = useCallback((index: number, channelId: number | null) => {
    takeOver();
    setWorking((w) => {
      const tiles = w.tiles.slice();
      if (channelId !== null) {
        // A camera appears once per view: moving it frees its old tile.
        const existing = tiles.indexOf(channelId);
        if (existing !== -1) tiles[existing] = tiles[index];
      }
      tiles[index] = channelId;
      return { ...w, tiles };
    });
  }, [takeOver]);

  const addCamera = useCallback(
    (channelId: number) => {
      if (inUse.has(channelId)) {
        setSelected(working.tiles.indexOf(channelId));
        return;
      }
      const free = working.tiles[selected] === null ? selected : working.tiles.indexOf(null);
      if (free === -1) {
        toast("info", "Every tile is in use. Choose a larger grid or drop the camera onto a tile to replace it.");
        return;
      }
      place(free, channelId);
      setSelected(free);
    },
    [inUse, working.tiles, selected, place, toast],
  );

  /** SmartPSS's "Close All Videos": every tile emptied (streams released), the grid kept. */
  const closeAll = useCallback(() => {
    const before = snap();
    const had = before.working.tiles.some((t) => t !== null);
    takeOver();
    setMaximised(null);
    parkedRef.current = [];
    setWorking((w) => ({ ...w, tiles: w.tiles.map(() => null), layoutId: null }));
    setSelected(0);
    if (had) offerUndo("All videos closed.", before);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [takeOver, offerUndo]);

  /** Empties one tile (Delete key or tile menu), with Undo. */
  const removeTile = (index: number) => {
    const id = working.tiles[index];
    if (id === null) return;
    const before = snap();
    place(index, null);
    if (maximised === index) setMaximised(null);
    offerUndo(`${channels.get(id)?.name ?? "Camera"} removed.`, before);
  };

  const addMany = useCallback(
    (start: number, ids: number[]) => {
      const r = placeMany(working, start, ids);
      if (r.added > 0 || r.working !== working) {
        takeOver();
        setMaximised(null);
        setWorking(r.working);
      }
      if (r.left > 0) toast("info", `Showing ${r.added} more camera(s); ${r.left} did not fit in the ${r.working.rows}×${r.working.cols} grid.`);
      else if (r.added === 0) toast("info", "These cameras are already on screen.");
    },
    [working, toast, takeOver],
  );

  /**
   * Shows a saved view. Unsaved changes on screen can be got back with Undo
   * (`undo` names the message; false for the start-up view).
   */
  const applyLayout = useCallback(
    (l: Layout, undo: string | false = `Opened "${l.name}".`) => {
      const before = snap();
      const offer = undo !== false && !touringRef.current && unsavedNow();
      takeOver();
      setMaximised(null);
      parkedRef.current = [];
      setWorking({ rows: l.rows, cols: l.cols, tiles: layoutTiles(l), layoutId: l.id });
      setSelected(0);
      if (offer) offerUndo(undo, before);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [takeOver, offerUndo, unsavedNow],
  );

  const profileFor = (index: number, channel: TreeChannel): StreamProfile => {
    const explicit = overrides[channel.id] ?? (mode === "auto" ? null : mode);
    if (explicit) return explicit;
    if (maximised === index) return "main";
    if (!channel.has_sub_stream || noSub.has(channel.id)) return "main";
    return cells <= threshold ? "main" : "sub";
  };

  const snapshot = async (index: number) => {
    const id = working.tiles[index];
    if (id === null) return;
    const handle = tileRefs.current.get(index);
    if (!handle) {
      // The tile is not on screen (another one is maximised).
      toast("info", "This camera is not on screen. Show it first.");
      return;
    }
    if (!can("export.video")) {
      toast("warning", "You do not have permission to export snapshots.");
      return;
    }
    const blob = await handle.snapshot();
    if (!blob) {
      toast("warning", "No picture is available to capture yet.");
      return;
    }
    // Local time in the name, like playback snapshots and clips.
    await saveSnapshot(snapshotName(channels.get(id)?.name ?? `camera-${id}`, Date.now()), blob);
  };

  const setFull = useCallback(async (next: boolean) => {
    setFullscreen(next);
    await windowFullscreen(next);
  }, []);
  const toggleFullscreen = useCallback(() => setFull(!fullscreen), [fullscreen, setFull]);

  useEffect(
    () => () => {
      void windowFullscreen(false);
      window.clearTimeout(exitTimer.current);
    },
    [],
  );

  // Full screen hides the toolbar, so an Exit button shows when the mouse moves.
  const showExit = useCallback(() => {
    setExitShown(true);
    window.clearTimeout(exitTimer.current);
    exitTimer.current = window.setTimeout(() => setExitShown(false), 2500);
  }, []);
  useEffect(() => {
    if (fullscreen) showExit();
    else setExitShown(false);
  }, [fullscreen, showExit]);

  // Keyboard focus follows the selected tile (roving tab stop).
  useEffect(() => {
    const grid = gridRef.current;
    if (!grid || !grid.contains(document.activeElement)) return;
    const el = grid.querySelector<HTMLElement>(`[data-tile="${maximised ?? selected}"]`);
    if (el && el !== document.activeElement && !el.contains(document.activeElement)) el.focus();
  }, [selected, maximised]);

  // Open the startup view full screen, once per sign-in.
  useEffect(() => {
    if (!restored || startup === null || !layouts.data || startupAppliedFor === session.token) return;
    startupAppliedFor = session.token;
    const l = layouts.data.find((x) => x.id === startup);
    if (!l) return;
    applyLayout(l, false);
    void setFull(true);
  }, [restored, startup, layouts.data, session.token, applyLayout, setFull]);

  // A camera chosen in global search goes into a tile.
  useEffect(() => {
    if (focusChannel === null || !tree.data || !restored) return;
    if (channels.has(focusChannel)) addCamera(focusChannel);
    useApp.setState({ focusChannel: null });
  }, [focusChannel, tree.data, restored, channels, addCamera]);

  useHotkeys((e) => {
    if (e.ctrlKey || e.altKey || e.metaKey) return;
    const step = (delta: number) => setSelected((s) => Math.max(0, Math.min(cells - 1, s + delta)));
    // While one camera is maximised, arrows show the previous / next camera.
    const stepMaximised = (delta: number) => {
      const shown = working.tiles.flatMap((t, i) => (t !== null ? [i] : []));
      if (maximised === null || shown.length === 0) return;
      const at = shown.indexOf(maximised);
      const next = shown[(((at === -1 ? 0 : at) + delta) % shown.length + shown.length) % shown.length];
      setMaximised(next);
      setSelected(next);
    };
    // Keys act on the tile that can be seen.
    const target = maximised ?? selected;
    switch (e.key) {
      case "ArrowLeft":
        if (maximised !== null) stepMaximised(-1);
        else step(-1);
        break;
      case "ArrowRight":
        if (maximised !== null) stepMaximised(1);
        else step(1);
        break;
      case "ArrowUp":
        if (maximised !== null) stepMaximised(-1);
        else step(-working.cols);
        break;
      case "ArrowDown":
        if (maximised !== null) stepMaximised(1);
        else step(working.cols);
        break;
      case "Enter":
        if (maximised !== null) setMaximised(null);
        else if (working.tiles[selected] !== null) setMaximised(selected);
        break;
      case "Escape":
        if (maximised !== null) setMaximised(null);
        else if (fullscreen) void setFull(false);
        break;
      case "f":
      case "F":
        void toggleFullscreen();
        break;
      case "s":
      case "S":
        void snapshot(target);
        break;
      case "i":
      case "I":
        setShowInfo((v) => !v);
        break;
      case "Delete":
        removeTile(target);
        break;
      default: {
        const n = Number(e.key);
        if (n >= 1 && n <= PRESETS.length) setGrid(PRESETS[n - 1], PRESETS[n - 1]);
        else return;
      }
    }
    e.preventDefault();
  });

  const onDrop = (e: DragEvent, index: number) => {
    e.preventDefault();
    setDragOver(null);
    const fromTree = e.dataTransfer.getData("application/x-sentravue-channel");
    const fromTile = e.dataTransfer.getData("application/x-sentravue-tile");
    const fromRecorder = e.dataTransfer.getData("application/x-sentravue-channels");
    if (fromRecorder) {
      let ids: number[] = [];
      try {
        const parsed: unknown = JSON.parse(fromRecorder);
        if (Array.isArray(parsed)) ids = parsed.filter((x): x is number => typeof x === "number");
      } catch {
        // not ours
      }
      addMany(index, ids);
      setSelected(index);
    } else if (fromTree) {
      place(index, Number(fromTree));
      setSelected(index);
    } else if (fromTile !== "") {
      const from = Number(fromTile);
      takeOver();
      setWorking((w) => {
        const tiles = w.tiles.slice();
        [tiles[from], tiles[index]] = [tiles[index], tiles[from]];
        return { ...w, tiles };
      });
      setSelected(index);
    }
  };

  const toggleRecording = async (id: number, on: boolean, profile: StreamProfile) => {
    const name = channels.get(id)?.name ?? "camera";
    const ok = await attempt(() => (on ? api.startRecording(id, profile).then(() => true) : api.stopRecording(id)), on ? `Recording ${name}.` : `Stopped recording ${name}.`);
    if (ok !== undefined) void recording.reload();
  };

  const tileMenu = (index: number): MenuItem[] => {
    const id = working.tiles[index];
    const ch = id === null ? undefined : channels.get(id);
    const exitFull: MenuItem[] = fullscreen ? [{ label: "Exit full screen", icon: <Minimize2 size={15} />, shortcut: "Esc", onSelect: () => void setFull(false) }] : [];
    if (id === null || !ch) return [{ label: "Empty tile", onSelect: () => undefined, disabled: true }, ...exitFull];
    const current = profileFor(index, ch);
    const items: MenuItem[] = [
      { label: maximised === index ? "Restore grid" : "Maximise", icon: maximised === index ? <Minimize2 size={15} /> : <Maximize2 size={15} />, shortcut: "Enter", onSelect: () => setMaximised((m) => (m === index ? null : index)) },
      ...exitFull,
      { label: "Capture snapshot", icon: <Camera size={15} />, shortcut: "S", onSelect: () => void snapshot(index), disabled: !can("export.video") },
    ];
    if (can("recording.manage")) {
      const rec = recordingNow.get(id);
      if (rec && rec.trigger !== "manual")
        // Started by the recording schedule; it stops by itself.
        items.push({ label: "Recording: controlled by schedule", icon: <CircleDot size={15} />, onSelect: () => undefined, disabled: true });
      else
        items.push({
          label: rec ? "Stop recording…" : "Record now",
          icon: rec ? <Square size={15} /> : <CircleDot size={15} />,
          onSelect: () => (rec ? setDialog({ kind: "stopRec", id, name: ch.name }) : void toggleRecording(id, true, "main")),
        });
    }
    if (can("playback.view"))
      items.push(
        {
          // SmartPSS's "Start Instant Playback": the last minute of this camera.
          label: "Instant playback (last minute)",
          icon: <CirclePlay size={15} />,
          onSelect: () => {
            useApp.setState({ focusTime: Date.now() - 60_000 });
            go("playback", id);
          },
        },
        { label: "Open in Playback", icon: <CirclePlay size={15} />, onSelect: () => go("playback", id) },
      );
    const shape = shapeOf(id);
    items.push(
      ...(Object.keys(ASPECT_LABELS) as AspectMode[]).map((m, i) => ({
        label: `Picture: ${ASPECT_LABELS[m]}`,
        checked: shape === m,
        onSelect: () => setShape(id, m),
        separatorBefore: i === 0,
      })),
      {
        label: "Picture: Use the Settings default",
        onSelect: () => setShape(id, null),
        disabled: !hasOwnShape(id),
      },
      {
        label: current === "main" ? "Switch to low quality" : "Switch to high quality",
        onSelect: () => setOverrides((o) => ({ ...o, [id]: current === "main" ? "sub" : "main" })),
        disabled: !ch.has_sub_stream,
        separatorBefore: true,
      },
      {
        label: "Use automatic quality",
        onSelect: () =>
          setOverrides((o) => {
            const next = { ...o };
            delete next[id];
            return next;
          }),
        disabled: overrides[id] === undefined,
      },
      { label: "Open PTZ controls", icon: <Move size={15} />, onSelect: () => go("ptz", id), disabled: !ch.ptz_capable || !can("ptz.control"), separatorBefore: true },
      { label: "Remove from view", icon: <Trash2 size={15} />, shortcut: "Del", onSelect: () => removeTile(index), danger: true, separatorBefore: true },
      { label: "Close all videos", icon: <Square size={15} />, onSelect: closeAll, danger: true },
    );
    return items;
  };

  const setStartupView = (id: number | null) => {
    setStartup(id);
    patchLivePrefs({ startupView: id }).catch((e: unknown) => toast("error", `The start-up view was not saved: ${errorMessage(e)}`));
  };

  const toggleFavorite = async (l: Layout) => {
    await attempt(() => api.saveLayout(l.id, { name: l.name, rows: l.rows, cols: l.cols, tiles: l.tiles, is_shared: l.is_shared, is_favorite: !l.is_favorite }));
    void layouts.reload();
  };

  const viewMenu = (l: Layout): MenuItem[] => [
    { label: "Open here", icon: <LayoutDashboard size={15} />, onSelect: () => applyLayout(l) },
    { label: "Open full screen", icon: <Expand size={15} />, onSelect: () => {
      applyLayout(l);
      void setFull(true);
    } },
    { label: "Edit view…", icon: <Pencil size={15} />, onSelect: () => setDialog({ kind: "editor", layout: l }), disabled: !editable(l), separatorBefore: true },
    { label: "Favourite", checked: l.is_favorite, onSelect: () => void toggleFavorite(l), disabled: !editable(l) },
    { label: "Open automatically in full screen", checked: startup === l.id, onSelect: () => setStartupView(startup === l.id ? null : l.id) },
    { label: "Delete view", icon: <Trash2 size={15} />, danger: true, separatorBefore: true, disabled: !editable(l), onSelect: () => setDialog({ kind: "delete", layout: l }) },
  ];

  // "Save view": update the open view in place (after asking), or create a new one.
  const saveView = () => {
    if (currentLayout && editable(currentLayout)) setDialog({ kind: "replace", layout: currentLayout });
    else setDialog({ kind: "editor", layout: null, fromScreen: true });
  };
  const replaceView = async (l: Layout) => {
    const id = await attempt(
      () =>
        api.saveLayout(l.id, {
          name: l.name,
          rows: working.rows,
          cols: working.cols,
          tiles: working.tiles.map((channel_id, index) => ({ index, channel_id })).filter((t) => t.channel_id !== null),
          is_favorite: l.is_favorite,
          is_shared: l.is_shared,
        }),
      `View "${l.name}" saved.`,
    );
    if (id !== undefined) void layouts.reload();
  };

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWidth = panelWidth;
    const move = (ev: MouseEvent) => setPanelWidth(Math.max(200, Math.min(480, startWidth + ev.clientX - startX)));
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  const visible = maximised !== null ? [maximised] : working.tiles.map((_, i) => i);
  const streamsActive = !paused && pageActive;
  const sortedLayouts = (layouts.data ?? []).slice().sort((a, b) => Number(b.is_favorite) - Number(a.is_favorite) || a.sort_order - b.sort_order || a.name.localeCompare(b.name));
  const selectedId = working.tiles[selected];
  const selectedStream = selectedId !== null ? stats.data?.streams.find((s) => s.channel_id === selectedId) : undefined;
  // Cameras on screen with a live stream, each counted once: a camera can have
  // its main and sub stream live at once (the unused one lingers for 120 s).
  const playing = new Set((stats.data?.streams ?? []).filter((s) => inUse.has(s.channel_id) && s.state === "live").map((s) => s.channel_id)).size;

  return (
    <div className="flex min-h-0 flex-1">
      {!fullscreen && panelOpen && (
        <>
          <aside style={{ width: panelWidth }} className="flex shrink-0 flex-col border-r border-line bg-c-lowest" aria-label="Cameras">
            <div className="flex h-11 shrink-0 items-center gap-2 px-3">
              <Video size={16} className="text-accent" aria-hidden />
              <h2 className="flex-1 text-[14px] font-medium">Cameras</h2>
              <IconButton label="Hide camera list" onClick={() => setPanelOpen(false)}>
                <PanelLeftClose size={16} />
              </IconButton>
            </div>
            {tree.data ? (
              <CameraList tree={tree.data} hosts={hosts} variant="drag" startCollapsed inUse={inUse} onActivate={addCamera} onActivateMany={(ids) => addMany(selected, ids)} onRenamed={() => void tree.reload()} />
            ) : (
              <div className="flex-1 p-4 text-xs text-muted">{tree.error ?? "Loading cameras"}</div>
            )}

            <section aria-label="Views" className="flex max-h-[38%] shrink-0 flex-col border-t border-line">
              <div className="flex h-10 shrink-0 items-center gap-2 px-3">
                <LayoutDashboard size={15} className="text-accent" aria-hidden />
                <h2 className="flex-1 text-[14px] font-medium">Views</h2>
                <IconButton label="New view" onClick={() => setDialog({ kind: "editor", layout: null })} disabled={!tree.data}>
                  <Plus size={16} />
                </IconButton>
              </div>
              <ul className="min-h-0 flex-1 overflow-auto px-1.5 pb-2">
                {sortedLayouts.length === 0 && <li className="px-3 py-2 text-xs text-faint">No saved views. Arrange cameras and press Save view, or use + to build one.</li>}
                {sortedLayouts.map((l) => (
                  <li key={l.id}>
                    <button
                      type="button"
                      onClick={() => applyLayout(l)}
                      onContextMenu={(e) => {
                        e.preventDefault();
                        setMenu({ x: e.clientX, y: e.clientY, items: viewMenu(l), label: `View ${l.name}` });
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
                          e.preventDefault();
                          const r = e.currentTarget.getBoundingClientRect();
                          setMenu({ x: r.left + 40, y: r.bottom, items: viewMenu(l), label: `View ${l.name}` });
                        }
                      }}
                      aria-current={working.layoutId === l.id ? "true" : undefined}
                      title={`${l.name} · ${l.rows}×${l.cols}. Right-click for options.`}
                      className={cx("flex h-8 w-full items-center gap-2 rounded-lg px-2.5 text-left text-[13px]", working.layoutId === l.id ? "bg-pc text-on-pc" : "text-muted hover:bg-c hover:text-fg")}
                    >
                      {l.is_favorite ? <Star size={13} className="fill-[var(--warn)] text-warn" aria-label="Favourite" /> : l.is_shared ? <Users size={13} className="text-faint" aria-label="Shared" /> : <LayoutDashboard size={13} className="text-faint" aria-hidden />}
                      <span className="flex-1 truncate">
                        {l.name}
                        {working.layoutId === l.id && viewChanged && (
                          <span title="Changed, not saved">
                            {" •"}
                            <span className="sr-only"> (not saved)</span>
                          </span>
                        )}
                      </span>
                      {startup === l.id && <Expand size={12} className="text-ok" aria-label="Opens full screen at start" />}
                      <span className="tabular text-[11px] text-faint">
                        {l.rows}×{l.cols}
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          </aside>
          <div role="separator" aria-orientation="vertical" aria-label="Resize camera list" onMouseDown={startResize} className="w-1 shrink-0 cursor-col-resize bg-transparent hover:bg-accent/60" />
        </>
      )}

      <div className={cx("flex min-w-0 flex-1 flex-col", fullscreen ? "fixed inset-0 z-40 bg-video" : "relative")} onMouseMove={fullscreen ? showExit : undefined}>
        {fullscreen && (
          <button
            type="button"
            onClick={() => void setFull(false)}
            onFocus={showExit}
            className={cx(
              "absolute right-3 top-3 z-50 flex items-center gap-1.5 rounded-lg bg-black/75 px-3 py-1.5 text-[12.5px] font-medium text-white transition-opacity hover:bg-black/90",
              exitShown ? "opacity-100" : "pointer-events-none opacity-0",
            )}
          >
            <Minimize2 size={14} aria-hidden />
            Exit full screen (Esc)
          </button>
        )}
        {prefsError && !fullscreen && (
          <div role="alert" className="flex shrink-0 items-center gap-3 border-b border-warn/40 bg-warn/10 px-3 py-1.5 text-[12.5px]">
            <span className="min-w-0 flex-1">Your saved screen arrangement could not be loaded, so changes here are not being saved. ({prefsError})</span>
            <Button size="sm" variant="tonal" onClick={() => setPrefsAttempt((n) => n + 1)}>
              Retry
            </Button>
          </div>
        )}
        <div
          ref={gridRef}
          className="grid min-h-0 flex-1 gap-[2px] bg-video p-[2px]"
          style={{
            gridTemplateColumns: `repeat(${maximised !== null ? 1 : working.cols}, minmax(0, 1fr))`,
            gridTemplateRows: `repeat(${maximised !== null ? 1 : working.rows}, minmax(0, 1fr))`,
          }}
        >
          {visible.map((index) => {
            const id = working.tiles[index];
            const ch = id === null ? undefined : channels.get(id);
            const rec = id === null ? undefined : recordingNow.get(id);
            const status = !streamsActive ? "paused" : (STATE_WORDS[(id !== null && tileStatus[id]) || "connecting"] ?? "no video");
            const menuLabel = ch ? `Tile ${index + 1}: ${ch.name}` : `Tile ${index + 1}`;
            return (
              <div
                key={index}
                data-tile={index}
                role="group"
                aria-label={ch ? `Tile ${index + 1}: ${ch.name}, ${status}${rec?.state === "recording" ? ", recording" : ""}` : id !== null ? `Tile ${index + 1}: not available` : `Tile ${index + 1}: empty`}
                // One tile is in the Tab order; arrow keys move between tiles.
                tabIndex={index === (maximised ?? selected) ? 0 : -1}
                onFocus={(e) => {
                  if (e.target === e.currentTarget && maximised === null) setSelected(index);
                }}
                onKeyDown={(e) => {
                  if (e.target !== e.currentTarget || !(e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey))) return;
                  e.preventDefault();
                  const r = e.currentTarget.getBoundingClientRect();
                  setMenu({ x: r.left + 24, y: r.top + 24, items: tileMenu(index), label: menuLabel });
                }}
                draggable={id !== null && maximised === null}
                onDragStart={(e) => {
                  e.dataTransfer.setData("application/x-sentravue-tile", String(index));
                  e.dataTransfer.effectAllowed = "move";
                }}
                onDragOver={(e) => {
                  e.preventDefault();
                  setDragOver(index);
                }}
                onDragLeave={() => setDragOver((d) => (d === index ? null : d))}
                onDrop={(e) => onDrop(e, index)}
                onClick={() => setSelected(index)}
                onDoubleClick={() => id !== null && setMaximised((m) => (m === index ? null : index))}
                onContextMenu={(e) => {
                  e.preventDefault();
                  setSelected(index);
                  setMenu({ x: e.clientX, y: e.clientY, items: tileMenu(index), label: menuLabel });
                }}
                className={cx(
                  "relative min-h-0 min-w-0 overflow-hidden rounded-[3px] bg-[#0a0f18] outline-offset-[-2px] focus-visible:outline focus-visible:outline-2 focus-visible:outline-accent",
                  selected === index && maximised === null && "outline outline-2 outline-accent",
                  dragOver === index && "outline outline-2 outline-ok",
                )}
              >
                {id !== null && ch ? (
                  <>
                    <VideoTile
                      // A new camera in this tile starts fresh (digital zoom, retries).
                      key={id}
                      ref={(h) => {
                        if (h) tileRefs.current.set(index, h);
                        else tileRefs.current.delete(index);
                      }}
                      channelId={id}
                      profile={profileFor(index, ch)}
                      aspect={shapeOf(id)}
                      name={ch.name}
                      active={streamsActive}
                      showInfo={showInfo}
                      onSubMissing={(definite) => {
                        // Try the main stream; remembered only once it plays (a camera that is
                        // simply offline must not move to the heavier stream for good).
                        if (overrides[id] === "sub" || noSub.has(id)) return;
                        if (!definite) {
                          // Time-outs only (a slow or rebooting recorder): use main for a while,
                          // then try the sub stream again. Never remembered across restarts.
                          guessedNoSub.current.set(
                            id,
                            window.setTimeout(() => {
                              guessedNoSub.current.delete(id);
                              setNoSub((s) => {
                                const n = new Set(s);
                                n.delete(id);
                                return n;
                              });
                            }, GUESSED_NO_SUB_MS),
                          );
                        }
                        setNoSub((s) => new Set(s).add(id));
                      }}
                      onInfo={(info) => {
                        setTileStatus((s) => (s[id] === info.state ? s : { ...s, [id]: info.state }));
                        if (info.state !== "live" || !noSub.has(id)) return;
                        const profile = profileFor(index, ch);
                        if (profile === "main") {
                          if (!guessedNoSub.current.has(id)) rememberNoSub(id);
                        }
                        else if (profile === "sub") {
                          // The sub stream plays again (chosen from the tile menu): forget the fallback.
                          forgetNoSub(id);
                          setNoSub((s) => {
                            const n = new Set(s);
                            n.delete(id);
                            return n;
                          });
                        }
                      }}
                      onUnsupported={() => {
                        // An undecodable main stream falls back to the sub stream, once.
                        if (profileFor(index, ch) !== "main" || !ch.has_sub_stream || fellBack.current.has(id)) return;
                        fellBack.current.add(id);
                        setOverrides((o) => ({ ...o, [id]: "sub" }));
                        toast("info", `${ch.name}: the main stream cannot be decoded on this computer, so the sub stream is shown.`);
                      }}
                    />
                    {/* Bottom left, clear of the zoom Reset button (bottom right). */}
                    {rec &&
                      (rec.state === "recording" ? (
                        <span role="img" className="pointer-events-none absolute bottom-1.5 left-1.5 z-30 rounded bg-crit px-1.5 py-px text-[10px] font-semibold text-[#2b0609]" aria-label="Recording">
                          REC
                        </span>
                      ) : (
                        <span
                          role="img"
                          title={rec.state === "waiting" ? "Recording is waiting to start" : `Not recording: ${rec.state}`}
                          aria-label={rec.state === "waiting" ? "Recording is waiting to start" : `Not recording: ${rec.state}`}
                          className="absolute bottom-1.5 left-1.5 z-30 flex items-center gap-1 rounded bg-warn px-1.5 py-px text-[10px] font-semibold text-[#2b1d00]"
                        >
                          <AlertTriangle size={10} aria-hidden />
                          REC
                        </span>
                      ))}
                  </>
                ) : id !== null ? (
                  <div className="flex h-full items-center justify-center p-2 text-center text-[11px] text-muted">This camera is no longer available to you.</div>
                ) : (
                  <div
                    className="flex h-full items-center justify-center text-[11px] text-faint"
                    style={{ background: "repeating-linear-gradient(135deg, #0a0f18 0 10px, #0c121c 10px 20px)" }}
                  >
                    {cells <= 16 ? "Drag a camera here" : ""}
                  </div>
                )}
              </div>
            );
          })}
        </div>

        {ptzOpen && !fullscreen && selectedId !== null && channels.get(selectedId)?.ptz_capable && (
          <div className="absolute bottom-[54px] left-3 z-30 flex max-h-[calc(100%-72px)] w-[300px] flex-col overflow-hidden rounded-xl border border-line bg-surface shadow-[var(--shadow)]" aria-label="PTZ controls">
            <div className="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2">
              <Move size={15} className="text-accent" aria-hidden />
              <span className="flex-1 truncate text-[13px] font-medium">{channels.get(selectedId)?.name}</span>
              <IconButton label="Close PTZ" onClick={() => setPtzOpen(false)}>
                <X size={15} />
              </IconButton>
            </div>
            <div className="min-h-0 flex-1 overflow-auto p-2.5">
              <PtzControls key={selectedId} channelId={selectedId} paused={paused} />
            </div>
          </div>
        )}

        {!fullscreen && (
          <div className="flex min-h-[46px] min-w-0 shrink-0 items-stretch border-t border-line bg-surface" role="toolbar" aria-label="Live view controls" data-snackbar-above>
          {/* Wraps onto a second row on narrow windows, like Playback's bar, so
              every control stays visible; the controls on the right stay pinned. */}
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1 px-2 py-1">
            {!panelOpen && (
              <IconButton label="Show camera list" size="md" className="!h-8 !w-8" onClick={() => setPanelOpen(true)}>
                <PanelLeftOpen size={17} />
              </IconButton>
            )}
            <IconButton
              label={currentLayout && editable(currentLayout) ? `Save view "${currentLayout.name}"${viewChanged ? " (changed)" : ""}` : "Save view"}
              size="md"
              className="!h-8 !w-8"
              active={viewChanged}
              onClick={saveView}
            >
              <Save size={17} />
            </IconButton>
            <Select
              aria-label="View"
              className="!h-8 !w-32 !text-xs xl:!w-36 2xl:!w-48"
              value={working.layoutId ?? ""}
              onChange={(e) => {
                const l = layouts.data?.find((x) => x.id === Number(e.target.value));
                if (l) applyLayout(l);
                else setWorking((w) => ({ ...w, layoutId: null }));
              }}
            >
              <option value="">Not saved</option>
              {sortedLayouts.map((l) => (
                <option key={l.id} value={l.id}>
                  {l.is_favorite ? "★ " : ""}
                  {l.name}
                  {l.is_shared ? " (shared)" : ""}
                  {l.id === working.layoutId && viewChanged ? " •" : ""}
                </option>
              ))}
            </Select>
            <IconButton
              label="Revert to saved view"
              size="md"
              className="!h-8 !w-8"
              disabled={!currentLayout || !viewChanged}
              onClick={() => currentLayout && applyLayout(currentLayout, "Reverted to saved view.")}
            >
              <RotateCcw size={16} />
            </IconButton>
            <div className="mx-1 h-6 w-px bg-line" />
            {/* Tour & Task, as in SmartPSS's Live View bar. */}
            <Select
              aria-label="Tour"
              className="!h-8 !w-32 !text-xs"
              value={touring?.id ?? tourChoice}
              disabled={!!touring}
              onChange={(e) => setTourChoice(e.target.value)}
            >
              <option value="">{tours.length === 0 ? "No tours" : "Choose a tour"}</option>
              {tours.map((t) => (
                <option key={t.id} value={t.id} disabled={!tourHasCameras(t)}>
                  {t.name}
                  {t.schedule.enabled ? " (scheduled)" : ""}
                </option>
              ))}
            </Select>
            <Button
              size="sm"
              variant={touring ? "filled" : "tonal"}
              className="!h-8"
              icon={touring ? <Square size={13} /> : <Route size={14} />}
              disabled={!touring && !tours.find((t) => t.id === tourChoice && tourHasCameras(t))}
              onClick={() => (touring ? stopTour(true) : startTour(tourChoice, false))}
              title={touring?.scheduled ? "Stops it until its next scheduled time" : undefined}
            >
              {touring ? (touring.scheduled ? "Stop scheduled tour" : "Stop tour") : "Start tour"}
            </Button>
            <div className="mx-1 hidden h-6 w-px bg-line xl:block" />
            {/* Fills the space that is left and truncates, so it never forces a second row (it did at 1920 px). */}
            <span className="hidden min-w-0 grow basis-0 truncate text-[11.5px] text-muted 2xl:block" aria-live="off">
              {stats.data ? (
                <>
                  <b className="font-medium text-fg">{formatBitrate(stats.data.total_bitrate_kbps)}</b> · viewers{" "}
                  <b className="font-medium text-fg">{stats.data.viewers}</b>/{stats.data.max_viewers}
                  {selectedStream && (
                    <>
                      {" "}
                      · {channels.get(selectedStream.channel_id)?.name}: {selectedStream.codec} {selectedStream.width}×{selectedStream.height} {Math.round(selectedStream.fps)} fps
                    </>
                  )}
                </>
              ) : null}
            </span>
            <span className="flex-1 2xl:hidden" />
            <Select aria-label="Video quality" title="Auto: high quality on small grids, low on large ones" className="!h-8 !w-[124px] !text-xs" value={mode} onChange={(e) => setMode(e.target.value as Mode)}>
              {(Object.keys(QUALITY_LABEL) as Mode[]).map((m) => (
                <option key={m} value={m}>
                  {QUALITY_LABEL[m]}
                </option>
              ))}
            </Select>
            <div role="group" aria-label="Grid size" className="ml-1 flex rounded-[10px] border border-line bg-c-lowest p-[3px]">
              {PRESETS.map((n, i) => (
                <button
                  key={n}
                  type="button"
                  title={`${n * n} cameras (key ${i + 1})`}
                  aria-pressed={working.rows === n && working.cols === n}
                  onClick={() => setGrid(n, n)}
                  className={cx("tabular h-7 min-w-7 rounded-[7px] px-1 text-xs font-medium", working.rows === n && working.cols === n ? "bg-accent-strong text-accent-fg" : "text-muted hover:text-fg")}
                >
                  {n * n}
                </button>
              ))}
              <button
                type="button"
                title="Custom grid (rows × columns)"
                aria-pressed={!PRESETS.some((n) => n === working.rows && n === working.cols)}
                onClick={() => setDialog({ kind: "custom" })}
                className={cx("flex h-7 min-w-7 items-center justify-center rounded-[7px] px-1 text-xs", !PRESETS.some((n) => n === working.rows && n === working.cols) ? "bg-accent-strong text-accent-fg" : "text-muted hover:text-fg")}
              >
                {PRESETS.some((n) => n === working.rows && n === working.cols) ? <Pencil size={13} aria-hidden /> : `${working.rows}×${working.cols}`}
                <span className="sr-only">Custom grid</span>
              </button>
            </div>
            <div className="mx-1 hidden h-6 w-px bg-line xl:block" />
            <IconButton label="Camera information overlay (I)" size="md" className="!h-8 !w-8" active={showInfo} onClick={() => setShowInfo((v) => !v)}>
              <Info size={17} />
            </IconButton>
            <IconButton label="Snapshot of selected camera (S)" size="md" className="!h-8 !w-8" disabled={selectedId === null} onClick={() => void snapshot(maximised ?? selected)}>
              <Camera size={17} />
            </IconButton>
            {can("ptz.control") && (
              <IconButton label="PTZ for selected camera" size="md" className="!h-8 !w-8" active={ptzOpen} disabled={selectedId === null || !channels.get(selectedId)?.ptz_capable} onClick={() => setPtzOpen((v) => !v)}>
                <Move size={17} />
              </IconButton>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-1 self-stretch border-l border-line pl-2 pr-2">
            {stats.data && (
              <span className="tabular whitespace-nowrap px-1 text-[11.5px] text-muted" title="Cameras playing / cameras on screen">
                <b className="font-medium text-fg">{playing}</b>/{inUse.size} live
              </span>
            )}
            <IconButton
              label={maximised !== null ? "Restore grid (Esc)" : "Maximise selected camera (Enter)"}
              size="md" className="!h-8 !w-8"
              disabled={selectedId === null && maximised === null}
              onClick={() => setMaximised((m) => (m === null ? selected : null))}
            >
              {maximised !== null ? <Minimize2 size={17} /> : <Maximize2 size={17} />}
            </IconButton>
            <IconButton label="Full screen (F)" size="md" className="!h-8 !w-8" onClick={() => void toggleFullscreen()}>
              <Expand size={17} />
            </IconButton>
          </div>
          </div>
        )}

        {inUse.size === 0 && tree.data && tree.data.channels.length === 0 && !fullscreen && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center">
            <div className="pointer-events-auto rounded-lg border border-line bg-surface">
              {tree.data.devices.length > 0 ? (
                // Recorders are added but none has had its cameras read yet
                // (unreachable since it was added, or a wrong password).
                <EmptyState
                  icon={<Video size={24} />}
                  title="Waiting for the recorders"
                  action={
                    can("devices.manage") ? (
                      <Button variant="tonal" onClick={() => go("devices")}>
                        Open Devices
                      </Button>
                    ) : undefined
                  }
                >
                  {`${tree.data.devices.length} ${tree.data.devices.length === 1 ? "recorder is" : "recorders are"} added, but no cameras have been read yet. Cameras appear here by themselves once a recorder can be reached.`}
                </EmptyState>
              ) : (
                <EmptyState
                  icon={<Video size={24} />}
                  title="No cameras yet"
                  action={
                    can("devices.manage") ? (
                      <Button variant="filled" onClick={() => go("devices")}>
                        Add a device
                      </Button>
                    ) : undefined
                  }
                >
                  {can("devices.manage") ? "Register a camera or recorder to start live monitoring." : "No cameras have been assigned to your role."}
                </EmptyState>
              )}
            </div>
          </div>
        )}
      </div>

      {menu && <ContextMenu x={menu.x} y={menu.y} items={menu.items} label={menu.label} onClose={() => setMenu(null)} />}
      {dialog?.kind === "custom" && (
        <CustomGridDialog
          rows={working.rows}
          cols={working.cols}
          onClose={() => setDialog(null)}
          onApply={(r, c) => {
            setGrid(r, c);
            setDialog(null);
          }}
        />
      )}
      {dialog?.kind === "editor" && tree.data && (
        <ViewEditor
          tree={tree.data}
          hosts={hosts}
          existing={dialog.layout}
          initial={{ rows: working.rows, cols: working.cols, tiles: working.tiles }}
          startup={dialog.layout !== null && startup === dialog.layout.id}
          onClose={() => setDialog(null)}
          onSaved={(saved, opts) => {
            const fromScreen = dialog.fromScreen === true;
            setDialog(null);
            void layouts.reload();
            if (opts.startup) setStartupView(saved.id);
            else if (startup === saved.id) setStartupView(null);
            // Saved from the screen: the screen now shows that view (not "Not saved").
            if (opts.open || fromScreen || working.layoutId === saved.id) {
              takeOver();
              setMaximised(null);
              parkedRef.current = [];
              setWorking({ rows: saved.rows, cols: saved.cols, tiles: saved.tiles, layoutId: saved.id });
            }
          }}
        />
      )}
      {dialog?.kind === "replace" && (
        <Confirm
          title="Save view"
          message={`Replace saved view "${dialog.layout.name}" with what is on screen?`}
          confirmLabel="Replace"
          onCancel={() => setDialog(null)}
          onConfirm={() => {
            const l = dialog.layout;
            setDialog(null);
            void replaceView(l);
          }}
        />
      )}
      {dialog?.kind === "stopRec" && (
        <Confirm
          title="Stop recording"
          message={`Stop recording ${dialog.name}?`}
          confirmLabel="Stop recording"
          danger
          onCancel={() => setDialog(null)}
          onConfirm={() => {
            const id = dialog.id;
            setDialog(null);
            void toggleRecording(id, false, "main");
          }}
        />
      )}
      {dialog?.kind === "delete" && (
        <Confirm
          title="Delete view"
          message={`Delete the view "${dialog.layout.name}"? The cameras stay on screen.`}
          confirmLabel="Delete view"
          danger
          onCancel={() => setDialog(null)}
          onConfirm={async () => {
            const ok = await attempt(() => api.deleteLayout(dialog.layout.id).then(() => true), "View deleted.");
            // A failed delete changes nothing (the start-up view stays too).
            if (ok) {
              if (working.layoutId === dialog.layout.id) setWorking((w) => ({ ...w, layoutId: null }));
              if (startup === dialog.layout.id) setStartupView(null);
            }
            setDialog(null);
            void layouts.reload();
          }}
        />
      )}
    </div>
  );
}
