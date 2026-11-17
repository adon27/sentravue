// PTZ control. Only functions the camera reports are shown.

import { ArrowDown, ArrowDownLeft, ArrowDownRight, ArrowLeft, ArrowRight, ArrowUp, ArrowUpLeft, ArrowUpRight, Move, Plus, Square, Trash2, ZoomIn, ZoomOut } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, errorMessage, type Preset, type PtzCapabilities } from "../services/api";
import { attempt, useApp } from "../services/store";
import { usePageActive, usePolling } from "../hooks";
import { VideoTile } from "../modules/video/VideoTile";
import { Button, Card, Confirm, cx, EmptyState, Field, IconButton, Input, Notice, PageHeader, Select, Spinner } from "../components/ui";

function HoldButton({ label, onStart, onStop, children, className }: { label: string; onStart: () => void; onStop: () => void; children: ReactNode; className?: string }) {
  const held = useRef(false);
  const start = () => {
    if (held.current) return;
    held.current = true;
    onStart();
  };
  const stop = () => {
    if (!held.current) return;
    held.current = false;
    onStop();
  };
  // Stop even if the pointer is released outside the button or the
  // window loses focus: a camera must never keep moving unattended.
  useEffect(() => {
    window.addEventListener("mouseup", stop);
    window.addEventListener("blur", stop);
    return () => {
      window.removeEventListener("mouseup", stop);
      window.removeEventListener("blur", stop);
      stop();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  return (
    <button
      type="button"
      title={`${label} (hold)`}
      aria-label={label}
      onMouseDown={start}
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
  const [dwell, setDwell] = useState(10);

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

  useEffect(() => {
    setCaps(null);
    setPresets(null);
    setTour(null);
    if (channelId === null) return;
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
  }, [channelId, toast]);

  // Preset tour: visits each preset in turn, dwelling at each. It runs in
  // this window and stops when the page is left or the session locks.
  useEffect(() => {
    if (!tour || channelId === null || !presets || presets.length < 2 || paused) return;
    const preset = presets[tour.index % presets.length];
    void api.ptzGotoPreset(channelId, preset.token).catch((e) => {
      toast("error", `Tour stopped: ${errorMessage(e)}`);
      setTour(null);
    });
    const timer = window.setTimeout(() => setTour((t) => (t ? { ...t, index: t.index + 1 } : t)), tour.dwell * 1000);
    return () => window.clearTimeout(timer);
  }, [tour, channelId, presets, paused, toast]);

  const camera = cameras.find((c) => c.id === channelId) ?? null;
  const pendingMove = useRef<Promise<unknown>>(Promise.resolve());
  const move = (pan: number, tilt: number, zoom: number) => {
    if (channelId === null) return;
    setTour(null);
    pendingMove.current = api.ptzMove(channelId, pan * speed, tilt * speed, zoom * speed).catch((e) => toast("error", errorMessage(e)));
  };
  const stop = () => {
    if (channelId === null) return;
    const id = channelId;
    // Wait for the move to reach the camera first (FE-03).
    void pendingMove.current.finally(() => api.ptzStop(id).catch((e) => toast("error", errorMessage(e))));
  };

  if (tree.loading && !tree.data) return <Spinner label="Loading cameras" />;

  return (
    <>
      <PageHeader
        icon={<Move size={22} />}
        title="PTZ"
        description="Pan, tilt, zoom and presets through the ONVIF PTZ service"
        actions={
          <Select aria-label="Camera" className="w-64" value={channelId ?? ""} onChange={(e) => setChannelId(Number(e.target.value))} disabled={cameras.length === 0}>
            {cameras.length === 0 && <option value="">No PTZ cameras</option>}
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
                      <HoldButton label="Up left" onStart={() => move(-1, 1, 0)} onStop={stop}><ArrowUpLeft size={18} /></HoldButton>
                      <HoldButton label="Up" onStart={() => move(0, 1, 0)} onStop={stop}><ArrowUp size={18} /></HoldButton>
                      <HoldButton label="Up right" onStart={() => move(1, 1, 0)} onStop={stop}><ArrowUpRight size={18} /></HoldButton>
                      <HoldButton label="Left" onStart={() => move(-1, 0, 0)} onStop={stop}><ArrowLeft size={18} /></HoldButton>
                      <button type="button" title="Stop" aria-label="Stop" onClick={stop} className="flex h-11 w-11 items-center justify-center rounded-md border border-crit/50 text-crit hover:bg-crit/10">
                        <Square size={16} />
                      </button>
                      <HoldButton label="Right" onStart={() => move(1, 0, 0)} onStop={stop}><ArrowRight size={18} /></HoldButton>
                      <HoldButton label="Down left" onStart={() => move(-1, -1, 0)} onStop={stop}><ArrowDownLeft size={18} /></HoldButton>
                      <HoldButton label="Down" onStart={() => move(0, -1, 0)} onStop={stop}><ArrowDown size={18} /></HoldButton>
                      <HoldButton label="Down right" onStart={() => move(1, -1, 0)} onStop={stop}><ArrowDownRight size={18} /></HoldButton>
                    </div>
                    {caps.zoom && (
                      <div className="flex gap-1.5">
                        <HoldButton label="Zoom out" onStart={() => move(0, 0, -1)} onStop={stop} className="w-[70px]"><ZoomOut size={18} /></HoldButton>
                        <HoldButton label="Zoom in" onStart={() => move(0, 0, 1)} onStop={stop} className="w-[70px]"><ZoomIn size={18} /></HoldButton>
                      </div>
                    )}
                    {/* The backend offers zoom and presets for every PTZ camera
                        without asking it (FE-08), so say so. */}
                    <p className="text-center text-[11px] text-faint">Zoom and presets are not confirmed by the camera; some cameras do not support them.</p>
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
                          <Field label="Tour dwell (s)">
                            <Input type="number" min={3} max={600} value={dwell} onChange={(e) => setDwell(Math.max(3, Math.min(600, Number(e.target.value))))} />
                          </Field>
                        </div>
                        <Button className="flex-1" variant={tour ? "danger" : "secondary"} disabled={!presets || presets.length < 2} onClick={() => setTour((t) => (t ? null : { dwell, index: 0 }))}>
                          {tour ? "Stop tour" : "Start preset tour"}
                        </Button>
                      </div>
                      <p className="text-[11px] text-faint">The tour runs while this page is open and stops on manual movement.</p>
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
