// Plays a recording stored on a recorder (NVR / DVR). The backend opens the
// recorder's playback and serves it on the same media WebSocket format as
// live view, so this uses the existing decoder pool (modules/video) as the
// live tile does; nothing in the video engine changes. Seeking re-opens
// playback at the new time.

import { AlertTriangle, Loader2 } from "lucide-react";
import { forwardRef, useEffect, useImperativeHandle, useRef, useState } from "react";
import { api, errorMessage, type StreamProfile } from "../../services/api";
import { useApp } from "../../services/store";
import { playerPool } from "../../modules/video/pool";
import { useDigitalZoom } from "../../modules/video/zoom";
import { DEFAULT_ASPECT, useAspect, type AspectMode } from "../../modules/video/aspect";
import type { FromWorker, HardwarePreference } from "../../modules/video/player.worker";
import { toLocalInput } from "./search";

/** Shown when the recorder answers "not found" for a camera's playback. */
export const PLAYBACK_REFUSED =
  "The recorder refuses to stream this camera's recordings, over RTSP (it answers 'not found', 404) and over its own protocol (port 37777), although it lists them. Check the camera's recording on the recorder, or play it there.";

export interface RecorderPlayerHandle {
  /** Starts playing at local time `ms`, asking the recorder for `speed`. */
  play: (ms: number, speed?: number) => void;
  stop: () => void;
  /** Freezes on the current picture; play() at the position carries on. */
  pause: () => void;
  /** While paused: next (1) or previous (-1) picture. False when there is none kept (the end of what was received). */
  step: (dir: 1 | -1) => Promise<boolean>;
  snapshot: () => Promise<Blob | null>;
}

export type RecorderState = "idle" | "opening" | "playing" | "paused" | "ended" | "error";

export const RecorderPlayer = forwardRef<
  RecorderPlayerHandle,
  { channelId: number; profile: StreamProfile; onState: (s: RecorderState, message: string) => void; onPosition: (ms: number | null) => void; aspect?: AspectMode }
>(function RecorderPlayer({ channelId, profile, onState, onPosition, aspect = DEFAULT_ASPECT }, ref) {
  const host = useRef<HTMLDivElement>(null);
  /** Holds the picture; scaled and moved by the digital zoom. */
  const layer = useRef<HTMLDivElement>(null);
  const zoom = useDigitalZoom();
  /** Decoded picture size: caps stretching on very wide tiles (ultrawide screens). */
  const [picture, setPicture] = useState({ width: 0, height: 0 });
  useAspect(host, layer, aspect, picture);
  const stream = useRef<number | null>(null);
  const canvas = useRef<HTMLCanvasElement | null>(null);
  const generation = useRef(0);
  /** Start of playback and the first frame's media time (µs); position follows frame times (VID-04). */
  const clock = useRef<{ base: number; firstPts: number | null } | null>(null);
  const [state, setState] = useState<RecorderState>("idle");
  const stateRef = useRef<RecorderState>("idle");
  const [message, setMessage] = useState("");
  const [info, setInfo] = useState("");
  /** Why the recorder has not started yet (shown under "Opening…"). */
  const [openingNote, setOpeningNote] = useState("");
  const hardware = useApp((s) => (s.settings["stream.hardware_decode"] as HardwarePreference) || "prefer-hardware");
  const cb = useRef({ onState, onPosition });
  cb.current = { onState, onPosition };
  /** A frame step waiting for its picture. */
  const stepped = useRef<((ok: boolean) => void) | null>(null);

  const report = (s: RecorderState, m = "") => {
    stateRef.current = s;
    setState(s);
    setMessage(m);
    cb.current.onState(s, m);
  };

  const close = () => {
    if (stream.current !== null) {
      playerPool.close(stream.current);
      stream.current = null;
    }
    canvas.current?.remove();
    canvas.current = null;
    clock.current = null;
  };

  const play = async (ms: number, speed = 1) => {
    const mine = ++generation.current;
    close();
    report("opening");
    setOpeningNote("");
    cb.current.onPosition(ms);
    try {
      const ticket = await api.openDevicePlayback(channelId, profile, toLocalInput(ms), undefined, speed);
      if (mine !== generation.current || !host.current || !layer.current) return;
      const c = document.createElement("canvas");
      c.className = "absolute inset-0 h-full w-full object-contain";
      layer.current.appendChild(c);
      canvas.current = c;
      const id = playerPool.open(ticket.url, c.transferControlToOffscreen(), hardware, (m: FromWorker) => {
        if (mine !== generation.current) return;
        if (m.type === "state") {
          if (stateRef.current === "paused" && m.state !== "stopped" && m.state !== "error") return;
          if (m.state === "live") {
            if (!clock.current) clock.current = { base: ms, firstPts: null };
            report("playing");
          } else if (m.state === "stopped") {
            report("ended", m.code === "session_ended" ? "Playback stopped: session locked or ended." : "The end of the requested period was reached.");
            close(); // release the decoder and its timer (FE-07)
          } else if (m.state === "reconnecting" && stateRef.current === "opening") {
            // A definite refusal: the engine would only ask again in 2 minutes,
            // with "Opening…" on screen all that time (.52, 20 Nov).
            if (m.message.endsWith("(404)")) {
              report("error", PLAYBACK_REFUSED);
              close();
            } else setOpeningNote(m.message);
          } else if (m.state === "error" || m.state === "unsupported" || m.state === "auth_failed") {
            report("error", m.message || m.state);
            close();
          }
        } else if (m.type === "frame") {
          // Position from the picture's own timestamp, so it stays right
          // whatever speed the recorder actually plays at (VID-04).
          const c = clock.current;
          if (!c) return;
          if (c.firstPts === null) c.firstPts = m.pts;
          cb.current.onPosition(c.base + (m.pts - c.firstPts) / 1000);
          stepped.current?.(true);
          stepped.current = null;
        } else if (m.type === "info") {
          setInfo(`${m.codec} ${m.width}×${m.height}`);
          setPicture((p) => (p.width === m.width && p.height === m.height ? p : { width: m.width, height: m.height }));
        } else if (m.type === "closed") {
          // Paused: the recorder may end the period; the frozen picture stays.
          if (stateRef.current === "paused") return;
          // The media connection ended (end of period, session locked or
          // ended, access lost): show why and release the decoder.
          if (stateRef.current !== "ended" && stateRef.current !== "error") report("ended", m.reason);
          close();
        }
        // The speed asked of the recorder, so smooth pacing starts right away.
      }, speed);
      stream.current = id;
      const dpr = window.devicePixelRatio || 1;
      playerPool.resize(id, (host.current?.clientWidth ?? 0) * dpr, (host.current?.clientHeight ?? 0) * dpr);
    } catch (e) {
      if (mine === generation.current) report("error", errorMessage(e));
    }
  };

  useImperativeHandle(ref, () => ({
    play: (ms: number, speed?: number) => void play(ms, speed),
    pause: () => {
      if (stream.current === null || stateRef.current !== "playing") return;
      playerPool.hold(stream.current, true);
      report("paused");
    },
    step: (dir: 1 | -1) =>
      new Promise<boolean>((resolve) => {
        if (stream.current === null || stateRef.current !== "paused") return resolve(false);
        stepped.current?.(false);
        // A stepped picture comes back as a frame; none means nothing is kept that way.
        const timer = window.setTimeout(() => {
          if (stepped.current === done) stepped.current = null;
          resolve(false);
        }, 600);
        const done = (ok: boolean) => {
          window.clearTimeout(timer);
          resolve(ok);
        };
        stepped.current = done;
        playerPool.step(stream.current, dir);
      }),
    stop: () => {
      generation.current++;
      close();
      report("idle");
      cb.current.onPosition(null);
    },
    snapshot: () => (stream.current === null ? Promise.resolve(null) : playerPool.snapshot(stream.current)),
  }));


  // A different camera or stream stops playback; unmounting releases it.
  // A new camera starts stopped, and says so: otherwise the page kept the
  // previous camera's "Playing" state and position over a black picture (D-04).
  useEffect(
    () => {
      report("idle");
      cb.current.onPosition(null);
      return () => {
        generation.current++;
        close();
      };
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [channelId, profile],
  );

  return (
    <div ref={host} className="relative h-full w-full overflow-hidden bg-video" {...(state === "playing" || state === "paused" ? zoom.handlers : {})}>
      <div ref={layer} aria-hidden className="absolute inset-0" style={zoom.style} />
      {(state === "playing" || state === "paused") && zoom.zoom.s > 1 && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            zoom.reset();
          }}
          onPointerDown={(e) => e.stopPropagation()}
          className="tabular absolute bottom-2 right-2 z-30 rounded-md bg-black/70 px-2 py-0.5 text-[11px] font-medium text-white hover:bg-black/85"
          title="Back to the whole picture"
        >
          {zoom.zoom.s.toFixed(1)}× · Reset
        </button>
      )}
      {state === "opening" && (
        <div className="absolute inset-0 z-10 flex flex-col items-center justify-center gap-2 text-center">
          <Loader2 size={22} className="spin text-muted" aria-hidden />
          <span className="text-xs text-muted">Opening the recorder's playback…</span>
          {openingNote && <span className="max-w-sm text-[11px] text-faint">Still trying: {openingNote}</span>}
        </div>
      )}
      {(state === "error" || state === "ended") && message && (
        <div className="absolute inset-0 z-10 flex flex-col items-center justify-center gap-2 bg-video/80 p-4 text-center">
          {state === "error" && <AlertTriangle size={22} className="text-crit" aria-hidden />}
          <span className="max-w-md text-[13px] text-fg">{state === "error" ? "Playback could not be opened" : "Playback ended"}</span>
          <span className="max-w-md text-xs text-muted">{message}</span>
        </div>
      )}
      {state === "playing" && info && <span className="tabular pointer-events-none absolute right-3 top-3 z-20 rounded-md bg-black/60 px-2 py-1 text-[11px] text-white/85">{info}</span>}
    </div>
  );
});
