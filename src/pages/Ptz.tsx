// PTZ control. Only functions the camera reports are shown.

import { ArrowDown, ArrowDownLeft, ArrowDownRight, ArrowLeft, ArrowRight, ArrowUp, ArrowUpLeft, ArrowUpRight, Move, Plus, Square, Trash2, ZoomIn, ZoomOut } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, errorMessage, isApiError, type Preset, type PtzCapabilities } from "../services/api";
import { attempt, useApp } from "../services/store";
import { usePageActive, usePolling } from "../hooks";
import { VideoTile } from "../modules/video/VideoTile";
import { Button, Card, Confirm, cx, EmptyState, Field, IconButton, Input, Notice, PageHeader, Select, Spinner } from "../components/ui";

/** How often a held move is sent again; the camera stops itself after 3 s. */
const RENEW_MS = 1000;

/** `endRenewal` stops repeating the move for this press (the recorder refused the password). */
function HoldButton({ label, onStart, onStop, children, className }: { label: string; onStart: (renewal: boolean, endRenewal: () => void) => void; onStop: () => void; children: ReactNode; className?: string }) {
  const held = useRef(false);
  const renewal = useRef<number | null>(null);
  const press = useRef(0);
  const onStopRef = useRef(onStop);
  onStopRef.current = onStop;
  const clearRenewal = () => {
    if (renewal.current !== null) window.clearInterval(renewal.current);
    renewal.current = null;
  };
  const start = () => {
    if (held.current) return;
    held.current = true;
    const thisPress = ++press.current;
    // Only while this press is the one held: a late answer must not end the next press.
    const endRenewal = () => {
      if (press.current === thisPress) clearRenewal();
    };
    onStart(false, endRenewal);
    // The camera stops by itself a few seconds after the last move, so a held
    // button repeats the move every second. The move sent is the one pressed.
    clearRenewal();
    renewal.current = window.setInterval(() => onStart(true, endRenewal), RENEW_MS);
  };
  const stop = () => {
    if (!held.current) return;
    held.current = false;
    clearRenewal();
    onStopRef.current();
  };
  // Stop even if the pointer is released outside the button, the touch is
  // cancelled or the window loses focus: a camera must never keep moving unattended.
  useEffect(() => {
    const events = ["pointerup", "pointercancel", "mouseup", "touchend", "touchcancel", "blur"] as const;
    for (const ev of events) window.addEventListener(ev, stop);
    return () => {
      for (const ev of events) window.removeEventListener(ev, stop);
      stop();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  return (
    <button
      type="button"
      title={`${label} (hold)`}
      aria-label={label}
      // Pointer events cover mouse, pen and touch; mousedown stays for
      // older input paths (start is ignored while already held).
      onPointerDown={(e) => e.button === 0 && start()}
      onMouseDown={(e) => e.button === 0 && start()}
      onContextMenu={(e) => e.preventDefault()}
      onKeyDown={(e) => (e.key === " " || e.key === "Enter") && !e.repeat && start()}
      onKeyUp={(e) => (e.key === " " || e.key === "Enter") && stop()}
      onBlur={stop}
      className={cx("flex h-11 w-11 items-center justify-center rounded-md border border-line bg-surface-2 text-fg hover:bg-surface-3 active:bg-accent active:text-accent-fg", className)}
    >
      {children}
    </button>
  );
}

export function PtzPage({ paused }: { paused: boolean }) {
  const focusChannel = useApp((s) => s.focusChannel);
  const toast = useApp((s) => s.toast);
  const pageActive = usePageActive();
  const tree = usePolling(() => api.cameraTree(), 15_000);
  const cameras = useMemo(() => (tree.data?.channels ?? []).filter((c) => c.ptz_capable && c.enabled), [tree.data]);
  const [channelId, setChannelId] = useState<number | null>(focusChannel);
  const [caps, setCaps] = useState<PtzCapabilities | null>(null);
  const [presets, setPresets] = useState<Preset[] | null>(null);
  const [presetError, setPresetError] = useState("");
  const [speed, setSpeed] = useState(0.5);
  const [newPreset, setNewPreset] = useState("");
  const [remove, setRemove] = useState<Preset | null>(null);
  const [tour, setTour] = useState<{ dwell: number; index: number } | null>(null);
  /** What is typed in the stay box; checked when the box loses focus. */
  const [dwellText, setDwellText] = useState("10");
  const clampDwell = (v: number) => (Number.isFinite(v) ? Math.max(3, Math.min(600, Math.round(v))) : 10);

  useEffect(() => {
    if (channelId === null && cameras.length > 0) setChannelId(cameras[0].id);
  }, [cameras, channelId]);

  const loadPresets = async (id: number) => {
    setPresetError("");
    try {
      setPresets(await api.ptzPresets(id));
    } catch (e) {
      setPresets([]);
      setPresetError(errorMessage(e));
    }
  };

  // Only a camera in the PTZ list is asked for its capabilities.
  const known = channelId !== null && cameras.some((c) => c.id === channelId);
  useEffect(() => {
    setCaps(null);
    setPresets(null);
    setTour(null);
    if (channelId === null || !known) return;
    let cancelled = false;
    api
      .ptzCapabilities(channelId)
      .then((c) => {
        if (cancelled) return;
        setCaps(c);
        if (c.presets) void loadPresets(channelId);
      })
      .catch((e) => !cancelled && toast("error", errorMessage(e)));
    return () => {
      cancelled = true;
    };
  }, [channelId, known, toast]);

  // Preset patrol: visits each preset in turn, staying at each. It runs in
  // this window and stops when the page is left or the session locks.
  useEffect(() => {
    if (!tour || channelId === null || !presets || presets.length < 2 || paused) return;
    const preset = presets[tour.index % presets.length];
    void api.ptzGotoPreset(channelId, preset.token).catch((e) => {
      toast("error", `Patrol stopped: ${errorMessage(e)}`);
      setTour(null);
    });
    const timer = window.setTimeout(() => setTour((t) => (t ? { ...t, index: t.index + 1 } : t)), tour.dwell * 1000);
    return () => window.clearTimeout(timer);
  }, [tour, channelId, presets, paused, toast]);

  const camera = cameras.find((c) => c.id === channelId) ?? null;
  const pendingMove = useRef<Promise<unknown>>(Promise.resolve());
  /** The camera the last move went to; the stop must go to the same one. */
  const movedChannel = useRef<number | null>(null);
  const moveErrorShown = useRef(false);
  /** This press's move was refused for the password; its stop's same refusal is not shown again. */
  const moveAuthRefused = useRef(false);
  const moveInFlight = useRef(false);
  const move = (pan: number, tilt: number, zoom: number, renewal = false, endRenewal?: () => void) => {
    if (channelId === null) return;
    // A renewal is skipped while a move is still on its way (a slow recorder):
    // the stop then waits behind at most one move. The press itself always sends.
    if (renewal && moveInFlight.current) return;
    moveInFlight.current = true;
    setTour(null);
    movedChannel.current = channelId;
    // Chained, so a slow move can never land after the stop; a failure is
    // reported once per press, not on every renewal.
    pendingMove.current = pendingMove.current
      .then(() => api.ptzMove(channelId, pan * speed, tilt * speed, zoom * speed))
      .catch((e) => {
        // A refused password: repeating the move would only add failed logins
        // (recorders lock the account), so this press stops renewing.
        if (isApiError(e) && e.code === "device_auth") {
          endRenewal?.();
          moveAuthRefused.current = true;
        }
        if (moveErrorShown.current) return;
        moveErrorShown.current = true;
        toast("error", errorMessage(e));
      })
      .finally(() => {
        moveInFlight.current = false;
      });
  };
  /** `quietAuth`: a password refusal was already shown for this press. */
  const stopChannel = (id: number, quietAuth = false) => {
    // Wait for the move to reach the camera first (FE-03).
    void pendingMove.current.finally(() =>
      api.ptzStop(id).catch((e) => {
        if (quietAuth && isApiError(e) && e.code === "device_auth") return;
        toast("error", errorMessage(e));
      }),
    );
  };
  /** Letting go of a held button: stops the camera that was moving. */
  const stop = () => {
    moveErrorShown.current = false;
    const id = movedChannel.current ?? channelId;
    // Read when the stop is sent, after the move it waits for has answered.
    void pendingMove.current.finally(() => {
      const quiet = moveAuthRefused.current;
      moveAuthRefused.current = false;
      if (id !== null) stopChannel(id, quiet);
    });
  };
  /** The Stop button: the selected camera, and the last-moved one if different. */
  const stopAll = () => {
    moveErrorShown.current = false;
    if (channelId !== null) stopChannel(channelId);
    const moved = movedChannel.current;
    if (moved !== null && moved !== channelId) stopChannel(moved);
  };

  if (tree.loading && !tree.data) return <Spinner label="Loading cameras" />;

  return (
    <>
      <PageHeader
        icon={<Move size={22} />}
        title="PTZ"
        actions={
          <Select aria-label="Camera" className="w-64" value={camera ? camera.id : ""} onChange={(e) => setChannelId(Number(e.target.value))} disabled={cameras.length === 0}>
            {cameras.length === 0 && <option value="">No PTZ cameras</option>}
            {cameras.length > 0 && !camera && (
              <option value="" disabled>
                Choose a PTZ camera
              </option>
            )}
            {cameras.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name}
              </option>
            ))}
          </Select>
        }
      />
      {tree.error && !tree.data ? (
        <div className="p-5">
          <Notice tone="crit">The camera list could not be loaded: {tree.error}</Notice>
        </div>
      ) : cameras.length > 0 && !camera ? (
        // Opened for a camera without PTZ (or one no longer available).
        <EmptyState icon={<Move size={28} />} title="This camera has no PTZ">
          Choose a PTZ camera from the list at the top.
        </EmptyState>
      ) : cameras.length === 0 || !camera ? (
        <EmptyState icon={<Move size={28} />} title="No PTZ cameras available">
          A camera appears here when its device reports an ONVIF PTZ service and the camera's profile has a PTZ configuration. Use "Read channels from
          device" on the Devices page after enabling ONVIF on the camera.
        </EmptyState>
      ) : (
        <div className="flex min-h-0 flex-1">
          <div className="min-w-0 flex-1 bg-video p-px">
            <VideoTile key={camera.id} channelId={camera.id} profile="main" name={camera.name} active={!paused && pageActive} showInfo />
          </div>
          <aside className="w-80 shrink-0 space-y-3 overflow-auto border-l border-line bg-bg p-3" aria-label="PTZ controls">
            {!caps ? (
              <Spinner label="Reading capabilities" />
            ) : !caps.pan_tilt ? (
              <Notice tone="warn">This camera does not report PTZ support.</Notice>
            ) : (
              <>
                <Card title="Movement">
                  <div className="flex flex-col items-center gap-3 p-3">
                    <div className="grid grid-cols-3 gap-1.5">
                      <HoldButton label="Up left" onStart={(r, end) => move(-1, 1, 0, r, end)} onStop={stop}><ArrowUpLeft size={18} /></HoldButton>
                      <HoldButton label="Up" onStart={(r, end) => move(0, 1, 0, r, end)} onStop={stop}><ArrowUp size={18} /></HoldButton>
                      <HoldButton label="Up right" onStart={(r, end) => move(1, 1, 0, r, end)} onStop={stop}><ArrowUpRight size={18} /></HoldButton>
                      <HoldButton label="Left" onStart={(r, end) => move(-1, 0, 0, r, end)} onStop={stop}><ArrowLeft size={18} /></HoldButton>
                      <button type="button" title="Stop" aria-label="Stop" onClick={stopAll} className="flex h-11 w-11 items-center justify-center rounded-md border border-crit/50 text-crit hover:bg-crit/10">
                        <Square size={16} />
                      </button>
                      <HoldButton label="Right" onStart={(r, end) => move(1, 0, 0, r, end)} onStop={stop}><ArrowRight size={18} /></HoldButton>
                      <HoldButton label="Down left" onStart={(r, end) => move(-1, -1, 0, r, end)} onStop={stop}><ArrowDownLeft size={18} /></HoldButton>
                      <HoldButton label="Down" onStart={(r, end) => move(0, -1, 0, r, end)} onStop={stop}><ArrowDown size={18} /></HoldButton>
                      <HoldButton label="Down right" onStart={(r, end) => move(1, -1, 0, r, end)} onStop={stop}><ArrowDownRight size={18} /></HoldButton>
                    </div>
                    {caps.zoom && (
                      <div className="flex gap-1.5">
                        <HoldButton label="Zoom out" onStart={(r, end) => move(0, 0, -1, r, end)} onStop={stop} className="w-[70px]"><ZoomOut size={18} /></HoldButton>
                        <HoldButton label="Zoom in" onStart={(r, end) => move(0, 0, 1, r, end)} onStop={stop} className="w-[70px]"><ZoomIn size={18} /></HoldButton>
                      </div>
                    )}
                    {/* The backend offers zoom and presets for every PTZ camera
                        without asking it (FE-08), so say so. */}
                    <label className="w-full text-xs text-muted">
                      <span className="flex justify-between">
                        <span>Speed</span>
                        <span className="tabular">{Math.round(speed * 100)}%</span>
                      </span>
                      <input type="range" min={0.1} max={1} step={0.1} value={speed} onChange={(e) => setSpeed(Number(e.target.value))} className="mt-1 w-full accent-[var(--accent)]" />
                    </label>
                    {!caps.focus && <p className="text-[11px] text-faint">Focus control is not available through this integration.</p>}
                  </div>
                </Card>

                {caps.presets && (
                  <Card title={`Presets${presets ? ` (${presets.length})` : ""}`}>
                    <div className="space-y-2 p-3">
                      {presetError && <Notice tone="warn">{presetError}</Notice>}
                      {!presets ? (
                        <Spinner />
                      ) : presets.length === 0 ? (
                        <p className="text-xs text-muted">No presets are stored on this camera.</p>
                      ) : (
                        <ul className="max-h-56 overflow-auto rounded-md border border-line">
                          {presets.map((p, i) => (
                            <li key={p.token} className={cx("flex items-center gap-1 border-b border-line/60 px-2 py-1 last:border-0", tour && tour.index % presets.length === i && "bg-accent-soft")}>
                              <button type="button" className="min-w-0 flex-1 truncate text-left text-[13px] hover:text-accent" title="Go to this preset" onClick={() => { setTour(null); void attempt(() => api.ptzGotoPreset(camera.id, p.token)); }}>
                                {p.name}
                              </button>
                              <IconButton label={`Delete preset ${p.name}`} onClick={() => setRemove(p)}>
                                <Trash2 size={13} />
                              </IconButton>
                            </li>
                          ))}
                        </ul>
                      )}
                      <div className="flex gap-1.5">
                        <Input value={newPreset} onChange={(e) => setNewPreset(e.target.value)} placeholder="Name for current position" aria-label="New preset name" maxLength={64} />
                        <Button
                          icon={<Plus size={14} />}
                          disabled={newPreset.trim() === ""}
                          onClick={async () => {
                            const ok = await attempt(() => api.ptzSetPreset(camera.id, newPreset), "Preset saved.");
                            if (ok !== undefined) {
                              setNewPreset("");
                              void loadPresets(camera.id);
                            }
                          }}
                        >
                          Save
                        </Button>
                      </div>
                      <div className="flex items-end gap-1.5 border-t border-line pt-2">
                        <div className="w-28">
                          <Field label="Stay (s)">
                            <Input
                              type="number"
                              min={3}
                              max={600}
                              value={dwellText}
                              onChange={(e) => setDwellText(e.target.value)}
                              onBlur={() => {
                                const v = clampDwell(Number(dwellText));
                                setDwellText(String(v));
                              }}
                            />
                          </Field>
                        </div>
                        <Button
                          className="flex-1"
                          variant={tour ? "danger" : "secondary"}
                          disabled={!presets || presets.length < 2}
                          title="Visits each preset in turn"
                          onClick={() => {
                            const v = clampDwell(Number(dwellText));
                            setDwellText(String(v));
                            setTour((t) => (t ? null : { dwell: v, index: 0 }));
                          }}
                        >
                          {tour ? "Stop patrol" : "Start preset patrol"}
                        </Button>
                      </div>
                    </div>
                  </Card>
                )}
              </>
            )}
          </aside>
        </div>
      )}
      {remove && camera && (
        <Confirm
          title="Delete preset"
          message={`Delete the preset "${remove.name}" from the camera?`}
          confirmLabel="Delete preset"
          danger
          onCancel={() => setRemove(null)}
          onConfirm={async () => {
            await attempt(() => api.ptzRemovePreset(camera.id, remove.token), "Preset deleted.");
            setRemove(null);
            void loadPresets(camera.id);
          }}
        />
      )}
    </>
  );
}
