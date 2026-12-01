// A live video tile. It asks the backend for permission to open a stream,
// hands the canvas to a render worker, and shows stream health. It holds
// no protocol or decoding logic.

import { AlertTriangle, KeyRound, Loader2, RefreshCw, VideoOff } from "lucide-react";
import { forwardRef, useEffect, useImperativeHandle, useRef, useState } from "react";
import { api, errorMessage, type StreamProfile } from "../../services/api";
import { useApp } from "../../services/store";
import { cx, StatusDot, statusTone } from "../../components/ui";
import { playerPool } from "./pool";
import { useDigitalZoom } from "./zoom";
import { DEFAULT_ASPECT, useAspect, type AspectMode } from "./aspect";
import { plainStreamError } from "./messages";
import type { FromWorker, HardwarePreference } from "./player.worker";

export interface TileHandle {
  snapshot: () => Promise<Blob | null>;
}

export interface TileInfo {
  state: string;
  codec: string;
  width: number;
  height: number;
  fps: number;
  hardware: string;
}

interface Props {
  channelId: number;
  profile: StreamProfile;
  name: string;
  /** False stops the stream (tile hidden or window not visible). */
  active: boolean;
  showInfo: boolean;
  onInfo?: (info: TileInfo) => void;
  /** Called when this stream cannot be decoded here (e.g. H.265 without a decoder), so the page can try the sub stream (VID-07). */
  onUnsupported?: (message: string) => void;
  /** The sub stream is refused (404) or never answers, so the page can show the main stream instead, as SmartPSS does. `definite` is true for a 404, false for time-outs only. */
  onSubMissing?: (definite: boolean) => void;
  /** Window scale: original shape, fill the tile, or forced 4:3 / 16:9. */
  aspect?: AspectMode;
}

const RETRY_MIN = 2000;
const RETRY_MAX = 20000;
/** Wait before trying again a stream the decoder gave up on. */
const UNSUPPORTED_RETRY = 30_000;
/** Wait before asking again when the live stream limit was reached. */
const LIMIT_RETRY = 30_000;

export const VideoTile = forwardRef<TileHandle, Props>(function VideoTile(
  { channelId, profile, name, active, showInfo, onInfo, onUnsupported, onSubMissing, aspect = DEFAULT_ASPECT },
  ref,
) {
  const unsupportedRef = useRef(onUnsupported);
  unsupportedRef.current = onUnsupported;
  const subMissingRef = useRef(onSubMissing);
  subMissingRef.current = onSubMissing;
  const host = useRef<HTMLDivElement>(null);
  /** Holds the picture; scaled and moved by the digital zoom. */
  const layer = useRef<HTMLDivElement>(null);
  const zoom = useDigitalZoom();
  const streamId = useRef<number | null>(null);
  const [state, setState] = useState("connecting");
  const [message, setMessage] = useState("");
  const [info, setInfo] = useState({ codec: "", width: 0, height: 0, hardware: "" });
  // Window scale: applied to the picture showing and to every new one; the
  // picture's size caps stretching on very wide tiles (ultrawide screens).
  useAspect(host, layer, aspect, info);
  const [fps, setFps] = useState(0);
  /** Pictures skipped as late in the last stats period (shown only when not 0). */
  const [late, setLate] = useState(0);
  /** Worst drawing error against the picture timestamps, last stats period (ms; for checks, not shown). */
  const [timing, setTiming] = useState(0);
  const [attempt, setAttempt] = useState(0);
  const hardware = useApp((s) => (s.settings["stream.hardware_decode"] as HardwarePreference) || "prefer-hardware");

  useImperativeHandle(ref, () => ({
    snapshot: () => (streamId.current === null ? Promise.resolve(null) : playerPool.snapshot(streamId.current)),
  }));

  useEffect(() => {
    if (!active) {
      setState("paused");
      return;
    }
    let cancelled = false;
    let retryTimer: number | undefined;
    let retryDelay = RETRY_MIN;
    let canvas: HTMLCanvasElement | null = null;

    const close = () => {
      if (streamId.current !== null) {
        playerPool.close(streamId.current);
        streamId.current = null;
      }
      canvas?.remove();
      canvas = null;
    };

    const scheduleRetry = () => {
      if (cancelled) return;
      // One pending retry at a time: an older one would close the stream
      // this one opens.
      window.clearTimeout(retryTimer);
      retryTimer = window.setTimeout(open, retryDelay);
      retryDelay = Math.min(RETRY_MAX, retryDelay * 2);
    };

    // The server stops streams when the session ends or locks; that is a
    // normal stop and must not be retried (the page reopens on unlock).
    let sessionEnded = false;
    // Failures of the sub stream before it ever played.
    let subFailures = 0;
    let subNotFound = false;
    let everLive = false;
    const onMessage = (m: FromWorker) => {
      if (cancelled) return;
      switch (m.type) {
        case "state":
          if (m.code === "session_ended") sessionEnded = true;
          setState(m.state);
          setMessage(m.message);
          if (m.state === "live") {
            retryDelay = RETRY_MIN;
            everLive = true;
            // Pictures came back (e.g. after a decoder stall): drop any
            // pending reopen, it would only interrupt a working stream.
            window.clearTimeout(retryTimer);
          }
          if (profile === "sub" && !everLive && m.state === "reconnecting" && /\(404\)|timed out/.test(m.message)) {
            // A 404 is definite (switch at once); a time-out may be a passing network problem (switch on the second).
            const notFound = /\(404\)/.test(m.message);
            subNotFound ||= notFound;
            subFailures += notFound ? 2 : 1;
            if (subFailures >= 2 && subFailures < 4) {
              subFailures = 4; // once
              subMissingRef.current?.(subNotFound);
            }
          }
          if (m.state === "unsupported") {
            unsupportedRef.current?.(m.message);
            // The decoder gave up (often a busy or reset GPU): try again later
            // rather than leaving a black tile until someone changes the view.
            window.clearTimeout(retryTimer);
            if (!cancelled) retryTimer = window.setTimeout(open, UNSUPPORTED_RETRY);
          }
          break;
        case "info":
          setInfo({ codec: m.codec, width: m.width, height: m.height, hardware: m.hardware });
          break;
        case "stats":
          setFps(m.fps);
          setLate(m.late ?? 0);
          setTiming(m.timing ?? 0);
          break;
        case "closed":
          close();
          if (sessionEnded) {
            setState("paused");
            break;
          }
          // The media connection ended (ticket refused, viewer limit,
          // channel stopped). Ask the backend again after a delay.
          setState("error");
          setMessage(m.reason);
          // Over the live stream limit, a slot frees only when another tile
          // closes: ask again slowly, not every few seconds from every
          // tile beyond the limit.
          if (/simultaneous live streams/i.test(m.reason)) retryDelay = Math.max(retryDelay, LIMIT_RETRY);
          scheduleRetry();
          break;
      }
    };

    async function open() {
      if (cancelled) return;
      close();
      setState("connecting");
      setMessage("");
      try {
        const ticket = await api.openStream(channelId, profile);
        if (cancelled || !host.current || !layer.current) return;
        // A canvas can be transferred to a worker only once, so each
        // connection gets a fresh one.
        canvas = document.createElement("canvas");
        canvas.className = "absolute inset-0 h-full w-full object-contain";
        layer.current.appendChild(canvas);
        streamId.current = playerPool.open(ticket.url, canvas.transferControlToOffscreen(), hardware, onMessage);
        sendSize();
      } catch (e) {
        if (cancelled) return;
        setState("error");
        setMessage(errorMessage(e));
        scheduleRetry();
      }
    }

    // Pictures are drawn at the tile's size, not the stream's (VID-11).
    const sendSize = () => {
      const el = host.current;
      if (!el || streamId.current === null) return;
      const dpr = window.devicePixelRatio || 1;
      playerPool.resize(streamId.current, el.clientWidth * dpr, el.clientHeight * dpr);
    };
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => sendSize());
    if (host.current) observer?.observe(host.current);

    void open();
    return () => {
      cancelled = true;
      observer?.disconnect();
      window.clearTimeout(retryTimer);
      close();
    };
  }, [channelId, profile, active, attempt, hardware]);

  useEffect(() => {
    onInfo?.({ state, fps, ...info });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state, fps, info]);

  const retry = () => {
    void api.retryStream(channelId).catch(() => undefined);
    setAttempt((n) => n + 1);
  };

  const live = state === "live";
  const tone = statusTone(state === "paused" ? "idle" : state);

  return (
    <div ref={host} className="relative h-full w-full overflow-hidden bg-video" {...(live ? zoom.handlers : {})}>
      <div ref={layer} aria-hidden className="absolute inset-0" style={zoom.style} />
      {live && zoom.zoom.s > 1 && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            zoom.reset();
          }}
          onPointerDown={(e) => e.stopPropagation()}
          className="tabular absolute bottom-1.5 right-1.5 z-30 rounded-md bg-black/70 px-2 py-0.5 text-[11px] font-medium text-white hover:bg-black/85"
          title="Back to the whole picture"
        >
          {zoom.zoom.s.toFixed(1)}× · Reset
        </button>
      )}
      {!live && state !== "paused" && (
        <div className="absolute inset-0 z-10 flex flex-col items-center justify-center gap-2 bg-video/80 p-3 text-center">
          {state === "connecting" && <Loader2 size={22} className="spin text-muted" aria-hidden />}
          {state === "reconnecting" && <RefreshCw size={22} className="spin text-warn" aria-hidden />}
          {state === "auth_failed" && <KeyRound size={22} className="text-crit" aria-hidden />}
          {state === "unsupported" && <VideoOff size={22} className="text-warn" aria-hidden />}
          {(state === "error" || state === "stopped") && <AlertTriangle size={22} className="text-crit" aria-hidden />}
          <div className="text-xs font-medium text-fg">
            {state === "connecting" && "Connecting"}
            {state === "reconnecting" && "Reconnecting"}
            {state === "auth_failed" && "Device rejected the credentials"}
            {state === "unsupported" && "Cannot decode this stream"}
            {state === "error" && "Stream unavailable"}
            {state === "stopped" && "Stream stopped"}
            {state === "idle" && "Waiting for the camera"}
          </div>
          {message && (
            <div className="line-clamp-3 max-w-[90%] text-[11px] text-muted" title={message}>
              {plainStreamError(message)}
            </div>
          )}
          {(state === "error" || state === "auth_failed" || state === "stopped" || state === "reconnecting" || state === "unsupported") && (
            <button
              type="button"
              onClick={retry}
              className="mt-1 rounded border border-line-strong px-2 py-0.5 text-[11px] text-fg hover:bg-surface-3"
            >
              Retry now
            </button>
          )}
        </div>
      )}
      {state === "paused" && (
        <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center">
          <span className="rounded bg-black/60 px-2 py-0.5 text-[11px] font-medium text-white/85">Paused</span>
        </div>
      )}
      <div className="pointer-events-none absolute inset-x-0 top-0 z-20 flex items-center gap-1.5 bg-gradient-to-b from-black/70 to-transparent px-2 py-1">
        <StatusDot tone={tone} />
        <span className="truncate text-[11px] font-medium text-white drop-shadow">{name}</span>
        {showInfo && live && (
          <span className={cx("tabular ml-auto shrink-0 text-[10px] text-white/80")} data-timing-ms={timing}>
            {info.codec} {info.width}x{info.height} {fps.toFixed(0)} fps {profile === "main" ? "High" : "Low"}
            {late > 0 && ` · ${late} late`}
          </span>
        )}
      </div>
    </div>
  );
});
