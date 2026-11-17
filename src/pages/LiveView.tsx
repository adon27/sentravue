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

import { getCurrentWindow } from "@tauri-apps/api/window";
import {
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
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from "react";
import { api, errorMessage, type Layout, type StreamProfile, type TreeChannel } from "../services/api";
import { formatBitrate, safeFileName } from "../services/format";
import { saveSnapshot } from "../services/snapshot";
import { forgetNoSub, loadNoSub, rememberNoSub } from "../services/noSub";
import { attempt, useApp } from "../services/store";
import { loadLivePrefs, patchLivePrefs, startupView } from "../services/livePrefs";
import { useHotkeys, usePageActive, usePolling } from "../hooks";
import { VideoTile, type TileHandle } from "../modules/video/VideoTile";
import { CameraList } from "../components/CameraList";
import { Button, Confirm, ContextMenu, cx, EmptyState, Field, IconButton, Modal, Select, type MenuItem } from "../components/ui";
import { fitTiles, layoutTiles, MAX_GRID, ViewEditor } from "./live/ViewEditor";
import { loadTours, scheduleActive, tourHasCameras, tourTilesAt, type Tour } from "../services/tours";
import { ASPECT_LABELS, type AspectMode } from "../modules/video/aspect";

const PRESETS = [1, 2, 3, 4, 5, 6, 8] as const; // n x n: 1, 4, 9, 16, 25, 36, 64 tiles
type Mode = "auto" | StreamProfile;

interface Working {
  rows: number;
  cols: number;
  tiles: Array<number | null>;
  layoutId: number | null;
}

const DEFAULT_WORKING: Working = { rows: 2, cols: 2, tiles: [null, null, null, null], layoutId: null };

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
  const options = Array.from({ length: MAX_GRID }, (_, i) => i + 1);
  return (
    <Modal
      title="Custom grid"
      onClose={onClose}
      width={360}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" onClick={() => onApply(r, c)}>
            Apply
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-2 gap-3">
        <Field label="Rows">
          <Select value={r} onChange={(e) => setR(Number(e.target.value))}>
            {options.map((n) => (
              <option key={n}>{n}</option>
            ))}
          </Select>
        </Field>
        <Field label="Columns">
          <Select value={c} onChange={(e) => setC(Number(e.target.value))}>
            {options.map((n) => (
              <option key={n}>{n}</option>
            ))}
          </Select>
        </Field>
      </div>
      <p className="mt-3 text-xs text-muted">{r * c} tiles. How many streams can play smoothly at once depends on this computer and the network; check Settings → Diagnostics.</p>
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
  const [mode, setMode] = useState<Mode>("auto");
  const [overrides, setOverrides] = useState<Record<number, StreamProfile>>({});
  /** Window scale per tile (SmartPSS "Window Scale"). */
  const [aspects, setAspects] = useState<Record<number, AspectMode>>({});
  /** Cameras whose main stream could not be decoded here; they use the sub stream (VID-07). */
  const fellBack = useRef(new Set<number>());
  // Cameras whose sub stream the recorder refuses: shown on the main stream.
  const [noSub, setNoSub] = useState<Set<number>>(() => loadNoSub());
  const [showInfo, setShowInfo] = useState(true);
  const [fullscreen, setFullscreen] = useState(false);
  const [panelOpen, setPanelOpen] = useState(true);
  const [panelWidth, setPanelWidth] = useState(270);
  const [menu, setMenu] = useState<{ x: number; y: number; items: MenuItem[]; label: string } | null>(null);
  const [dialog, setDialog] = useState<{ kind: "custom" } | { kind: "delete"; layout: Layout } | { kind: "editor"; layout: Layout | null } | null>(null);
  const [dragOver, setDragOver] = useState<number | null>(null);
  const tileRefs = useRef(new Map<number, TileHandle>());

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
        // Never save over a layout that could not be read (FE-02).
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
  const [touring, setTouring] = useState<{ id: string; startedAt: number; scheduled: boolean; before: Working } | null>(null);
  const touringRef = useRef(touring);
  touringRef.current = touring;
  useEffect(() => {
    if (!restored) return;
    loadTours()
      .then((t) => {
        setTours(t);
        setTourChoice((c) => c || (t.find(tourHasCameras)?.id ?? ""));
      })
      .catch(() => undefined);
  }, [restored]);

  const startTour = useCallback(
    (id: string, scheduled: boolean) => {
      const t = tours.find((x) => x.id === id);
      if (!t || !tourHasCameras(t)) return;
      setMaximised(null);
      setTouring((cur) => ({ id, startedAt: Date.now(), scheduled, before: cur?.before ?? working }));
      setWorking({ rows: t.size, cols: t.size, tiles: tourTilesAt(t, 0), layoutId: null });
      setSelected(0);
    },
    [tours, working],
  );
  const stopTour = useCallback(() => {
    const cur = touringRef.current;
    if (!cur) return;
    setTouring(null);
    setWorking(cur.before);
  }, []);

  // Advance the running tour once a second.
  useEffect(() => {
    if (!touring) return;
    const t = tours.find((x) => x.id === touring.id);
    if (!t) {
      stopTour();
      return;
    }
    const tick = () => {
      const tiles = tourTilesAt(t, Math.floor((Date.now() - touring.startedAt) / 1000));
      setWorking((w) => (w.rows === t.size && w.tiles.length === tiles.length && w.tiles.every((x, i) => x === tiles[i]) ? w : { rows: t.size, cols: t.size, tiles, layoutId: null }));
    };
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [touring, tours, stopTour]);

  // Scheduled tours start and stop by themselves; a tour started by hand is left alone.
  useEffect(() => {
    if (!restored) return;
    const check = () => {
      const cur = touringRef.current;
      if (cur && !cur.scheduled) return;
      const due = tours.find((t) => tourHasCameras(t) && scheduleActive(t.schedule, new Date()));
      if (due && cur?.id !== due.id) startTour(due.id, true);
      else if (!due && cur?.scheduled) stopTour();
    };
    check();
    const timer = window.setInterval(check, 15_000);
    return () => window.clearInterval(timer);
  }, [restored, tours, startTour, stopTour]);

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
  const recordingNow = useMemo(() => new Set((recording.data?.active ?? []).map((a) => a.channel_id)), [recording.data]);
  const editable = (l: Layout) => !l.is_shared || can("layouts.shared");

  const setGrid = useCallback((rows: number, cols: number) => {
    setMaximised(null);
    setWorking((w) => ({ ...w, rows, cols, tiles: fitTiles(w.tiles, rows * cols) }));
    setSelected(0);
  }, []);

  const place = useCallback((index: number, channelId: number | null) => {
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
  }, []);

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
    if (touringRef.current) setTouring(null);
    setMaximised(null);
    setWorking((w) => ({ ...w, tiles: w.tiles.map(() => null), layoutId: null }));
    setSelected(0);
  }, []);

  const addMany = useCallback(
    (start: number, ids: number[]) => {
      const r = placeMany(working, start, ids);
      if (r.added > 0 || r.working !== working) {
        setMaximised(null);
        setWorking(r.working);
      }
      if (r.left > 0) toast("info", `Showing ${r.added} more camera(s); ${r.left} did not fit (the largest grid is 8×8).`);
      else if (r.added === 0) toast("info", "These cameras are already on screen.");
    },
    [working, toast],
  );

  const applyLayout = useCallback((l: Layout) => {
    setMaximised(null);
    setWorking({ rows: l.rows, cols: l.cols, tiles: layoutTiles(l), layoutId: l.id });
    setSelected(0);
  }, []);

  const profileFor = (index: number, channel: TreeChannel): StreamProfile => {
    const explicit = overrides[index] ?? (mode === "auto" ? null : mode);
    if (explicit) return explicit;
    if (maximised === index) return "main";
    if (!channel.has_sub_stream || noSub.has(channel.id)) return "main";
    return cells <= threshold ? "main" : "sub";
  };

  const snapshot = async (index: number) => {
    const id = working.tiles[index];
    const handle = tileRefs.current.get(index);
    if (id === null || !handle) return;
    if (!can("export.video")) {
      toast("warning", "You do not have permission to export snapshots.");
      return;
    }
    const blob = await handle.snapshot();
    if (!blob) {
      toast("warning", "No picture is available to capture yet.");
      return;
    }
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    await saveSnapshot(`${safeFileName(channels.get(id)?.name ?? `camera-${id}`)}_${stamp}.jpg`, blob);
  };

  const setFull = useCallback(async (next: boolean) => {
    setFullscreen(next);
    try {
      await getCurrentWindow().setFullscreen(next);
    } catch {
      // Outside the desktop shell (browser preview) only the in-page
      // full-size view applies.
    }
  }, []);
  const toggleFullscreen = useCallback(() => setFull(!fullscreen), [fullscreen, setFull]);

  useEffect(
    () => () => {
      void getCurrentWindow().setFullscreen(false).catch(() => undefined);
    },
    [],
  );

  // Open the startup view full screen, once per sign-in.
  useEffect(() => {
    if (!restored || startup === null || !layouts.data || startupAppliedFor === session.token) return;
    startupAppliedFor = session.token;
    const l = layouts.data.find((x) => x.id === startup);
    if (!l) return;
    applyLayout(l);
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
    switch (e.key) {
      case "ArrowLeft":
        step(-1);
        break;
      case "ArrowRight":
        step(1);
        break;
      case "ArrowUp":
        step(-working.cols);
        break;
      case "ArrowDown":
        step(working.cols);
        break;
      case "Enter":
        if (working.tiles[selected] !== null) setMaximised((m) => (m === null ? selected : null));
        break;
      case "Escape":
        if (maximised !== null) setMaximised(null);
        else if (fullscreen) void setFull(false);
        break;
      case "f":
      case "F":
      case "F11":
        void toggleFullscreen();
        break;
      case "s":
      case "S":
        void snapshot(selected);
        break;
      case "i":
      case "I":
        setShowInfo((v) => !v);
        break;
      case "Delete":
        place(selected, null);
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
    const fromTree = e.dataTransfer.getData("application/x-culvms-channel");
    const fromTile = e.dataTransfer.getData("application/x-culvms-tile");
    const fromRecorder = e.dataTransfer.getData("application/x-culvms-channels");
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
    if (id === null || !ch) return [{ label: "Empty tile", onSelect: () => undefined, disabled: true }];
    const current = profileFor(index, ch);
    const items: MenuItem[] = [
      { label: maximised === index ? "Restore grid" : "Maximise", icon: maximised === index ? <Minimize2 size={15} /> : <Maximize2 size={15} />, shortcut: "Enter", onSelect: () => setMaximised((m) => (m === index ? null : index)) },
      { label: "Capture snapshot", icon: <Camera size={15} />, shortcut: "S", onSelect: () => void snapshot(index), disabled: !can("export.video") },
    ];
    if (can("recording.manage")) {
      const rec = recordingNow.has(id);
      items.push({ label: rec ? "Stop recording" : "Record now", icon: rec ? <Square size={15} /> : <CircleDot size={15} />, onSelect: () => void toggleRecording(id, !rec, "main") });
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
    const shape = aspects[index] ?? "original";
    items.push(
      ...(Object.keys(ASPECT_LABELS) as AspectMode[]).map((m, i) => ({
        label: `Picture: ${ASPECT_LABELS[m]}`,
        checked: shape === m,
        onSelect: () => setAspects((a) => ({ ...a, [index]: m })),
        separatorBefore: i === 0,
      })),
      {
        label: current === "main" ? "Switch to sub stream" : "Switch to main stream",
        onSelect: () => setOverrides((o) => ({ ...o, [index]: current === "main" ? "sub" : "main" })),
        disabled: !ch.has_sub_stream,
        separatorBefore: true,
      },
      {
        label: "Use automatic stream selection",
        onSelect: () =>
          setOverrides((o) => {
            const next = { ...o };
            delete next[index];
            return next;
          }),
        disabled: overrides[index] === undefined,
      },
      { label: "Open PTZ controls", icon: <Move size={15} />, onSelect: () => go("ptz", id), disabled: !ch.ptz_capable || !can("ptz.control"), separatorBefore: true },
      { label: "Remove from view", icon: <Trash2 size={15} />, shortcut: "Del", onSelect: () => place(index, null), danger: true, separatorBefore: true },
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

  // "Save view": update the open view in place, or create a new one.
  const saveView = async () => {
    if (currentLayout && editable(currentLayout)) {
      const id = await attempt(
        () =>
          api.saveLayout(currentLayout.id, {
            name: currentLayout.name,
            rows: working.rows,
            cols: working.cols,
            tiles: working.tiles.map((channel_id, index) => ({ index, channel_id })).filter((t) => t.channel_id !== null),
            is_favorite: currentLayout.is_favorite,
            is_shared: currentLayout.is_shared,
          }),
        `View "${currentLayout.name}" saved.`,
      );
      if (id !== undefined) void layouts.reload();
    } else setDialog({ kind: "editor", layout: null });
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
  const playing = (stats.data?.streams ?? []).filter((s) => inUse.has(s.channel_id) && s.state === "live").length;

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
              <CameraList tree={tree.data} hosts={hosts} variant="drag" startCollapsed inUse={inUse} onActivate={addCamera} onActivateMany={(ids) => addMany(selected, ids)} />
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
                      <span className="flex-1 truncate">{l.name}</span>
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

      <div className={cx("flex min-w-0 flex-1 flex-col", fullscreen ? "fixed inset-0 z-40 bg-video" : "relative")}>
        {prefsError && !fullscreen && (
          <div role="alert" className="flex shrink-0 items-center gap-3 border-b border-warn/40 bg-warn/10 px-3 py-1.5 text-[12.5px]">
            <span className="min-w-0 flex-1">Your saved screen arrangement could not be loaded, so changes here are not being saved. ({prefsError})</span>
            <Button size="sm" variant="tonal" onClick={() => setPrefsAttempt((n) => n + 1)}>
              Retry
            </Button>
          </div>
        )}
        <div
          className="grid min-h-0 flex-1 gap-[2px] bg-video p-[2px]"
          style={{
            gridTemplateColumns: `repeat(${maximised !== null ? 1 : working.cols}, minmax(0, 1fr))`,
            gridTemplateRows: `repeat(${maximised !== null ? 1 : working.rows}, minmax(0, 1fr))`,
          }}
        >
          {visible.map((index) => {
            const id = working.tiles[index];
            const ch = id === null ? undefined : channels.get(id);
            return (
              <div
                key={index}
                role="group"
                aria-label={ch ? `Tile ${index + 1}: ${ch.name}` : `Tile ${index + 1}: empty`}
                draggable={id !== null && maximised === null}
                onDragStart={(e) => {
                  e.dataTransfer.setData("application/x-culvms-tile", String(index));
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
                  setMenu({ x: e.clientX, y: e.clientY, items: tileMenu(index), label: ch ? `Tile ${index + 1}: ${ch.name}` : `Tile ${index + 1}` });
                }}
                className={cx(
                  "relative min-h-0 min-w-0 overflow-hidden rounded-[3px] bg-[#0a0f18] outline-offset-[-2px]",
                  selected === index && maximised === null && "outline outline-2 outline-accent",
                  dragOver === index && "outline outline-2 outline-ok",
                )}
              >
                {id !== null && ch ? (
                  <>
                    <VideoTile
                      ref={(h) => {
                        if (h) tileRefs.current.set(index, h);
                        else tileRefs.current.delete(index);
                      }}
                      channelId={id}
                      profile={profileFor(index, ch)}
                      aspect={aspects[index] ?? "original"}
                      name={ch.name}
                      active={streamsActive}
                      showInfo={showInfo}
                      onSubMissing={() => {
                        // Try the main stream; remembered only once it plays (a camera that is
                        // simply offline must not move to the heavier stream for good).
                        if (overrides[index] === "sub" || noSub.has(id)) return;
                        setNoSub((s) => new Set(s).add(id));
                      }}
                      onInfo={(info) => {
                        if (info.state !== "live" || !noSub.has(id)) return;
                        const profile = profileFor(index, ch);
                        if (profile === "main") rememberNoSub(id);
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
                        // An undecodable main stream falls back to the sub stream, once (VID-07).
                        if (profileFor(index, ch) !== "main" || !ch.has_sub_stream || fellBack.current.has(id)) return;
                        fellBack.current.add(id);
                        setOverrides((o) => ({ ...o, [index]: "sub" }));
                        toast("info", `${ch.name}: the main stream cannot be decoded on this computer, so the sub stream is shown.`);
                      }}
                    />
                    {recordingNow.has(id) && (
                      <span className="pointer-events-none absolute right-1.5 bottom-1.5 rounded bg-crit px-1.5 py-px text-[10px] font-semibold text-[#2b0609]" aria-label="Recording">
                        REC
                      </span>
                    )}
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

        {!fullscreen && (
          <div className="flex h-[46px] min-w-0 shrink-0 items-center gap-1 overflow-x-auto border-t border-line bg-surface px-2 [scrollbar-width:thin]" role="toolbar" aria-label="Live view controls">
            {!panelOpen && (
              <IconButton label="Show camera list" size="md" className="!h-8 !w-8" onClick={() => setPanelOpen(true)}>
                <PanelLeftOpen size={17} />
              </IconButton>
            )}
            <IconButton label={currentLayout && editable(currentLayout) ? `Save view "${currentLayout.name}"` : "Save view"} size="md" className="!h-8 !w-8" onClick={() => void saveView()}>
              <Save size={17} />
            </IconButton>
            <Select
              aria-label="View"
              className="!h-8 !w-36 !text-xs 2xl:!w-48"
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
                </option>
              ))}
            </Select>
            <IconButton label="Reload view" size="md" className="!h-8 !w-8" disabled={!currentLayout} onClick={() => currentLayout && applyLayout(currentLayout)}>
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
              onClick={() => (touring ? stopTour() : startTour(tourChoice, false))}
              title={touring?.scheduled ? "Running on its schedule; Stop pauses it until the schedule next starts it" : undefined}
            >
              {touring ? (touring.scheduled ? "Stop scheduled tour" : "Stop tour") : "Start tour"}
            </Button>
            <div className="mx-1 hidden h-6 w-px bg-line xl:block" />
            <span className="hidden truncate text-[11.5px] text-muted 2xl:inline" aria-live="off">
              {stats.data ? (
                <>
                  <b className="font-medium text-fg">{playing}</b>/{inUse.size} playing · <b className="font-medium text-fg">{formatBitrate(stats.data.total_bitrate_kbps)}</b> · viewers{" "}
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
            <span className="flex-1" />
            <Select aria-label="Stream selection" title="Stream: automatic, main or sub" className="!h-8 !w-[84px] !text-xs" value={mode} onChange={(e) => setMode(e.target.value as Mode)}>
              <option value="auto">Auto</option>
              <option value="main">Main</option>
              <option value="sub">Sub</option>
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
            <IconButton label="Snapshot of selected camera (S)" size="md" className="!h-8 !w-8" disabled={selectedId === null} onClick={() => void snapshot(selected)}>
              <Camera size={17} />
            </IconButton>
            {can("ptz.control") && (
              <IconButton label="PTZ for selected camera" size="md" className="!h-8 !w-8" disabled={selectedId === null || !channels.get(selectedId)?.ptz_capable} onClick={() => selectedId !== null && go("ptz", selectedId)}>
                <Move size={17} />
              </IconButton>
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
            setDialog(null);
            void layouts.reload();
            if (opts.startup) setStartupView(saved.id);
            else if (startup === saved.id) setStartupView(null);
            if (opts.open || working.layoutId === saved.id) {
              setMaximised(null);
              setWorking({ rows: saved.rows, cols: saved.cols, tiles: saved.tiles, layoutId: saved.id });
            }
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
            await attempt(() => api.deleteLayout(dialog.layout.id), "View deleted.");
            if (working.layoutId === dialog.layout.id) setWorking((w) => ({ ...w, layoutId: null }));
            if (startup === dialog.layout.id) setStartupView(null);
            setDialog(null);
            void layouts.reload();
          }}
        />
      )}
    </div>
  );
}
