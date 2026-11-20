/// <reference lib="webworker" />
// Video render worker.
//
// One worker serves several tiles. For each stream it owns a WebSocket to
// the engine's media plane, a platform video decoder (WebCodecs) and the
// tile's OffscreenCanvas. It contains no camera, protocol or reconnection
// logic: the Rust engine decides what is sent and when.

import { parseMessage, parseState, type ConfigMessage } from "./wire";
import { Pacer } from "./pacer";

export type HardwarePreference = "prefer-hardware" | "prefer-software" | "no-preference";

export type ToWorker =
  /** `rate`: the speed asked of the recorder, for recorder playback only (live video omits it). */
  | { type: "open"; id: number; url: string; canvas: OffscreenCanvas; hardware: HardwarePreference; rate?: number }
  | { type: "close"; id: number }
  | { type: "snapshot"; id: number; requestId: number }
  /** Size of the tile in device pixels; pictures are drawn no larger (VID-11). */
  | { type: "resize"; id: number; width: number; height: number }
  /** Pause (keep the picture, buffer what follows) or carry on drawing. */
  | { type: "hold"; id: number; on: boolean }
  /** While paused: show the next (1) or previous (-1) picture. */
  | { type: "step"; id: number; dir: 1 | -1 }
  /** Liveness check from the pool (FE-06). */
  | { type: "ping"; seq: number };

export type FromWorker =
  | { type: "state"; id: number; state: string; message: string; code?: string }
  | { type: "info"; id: number; codec: string; width: number; height: number; hardware: string }
  /** `delay`: the jitter buffer in ms; `late`: pictures skipped as late since the last report. */
  | { type: "stats"; id: number; fps: number; dropped: number; queue: number; delay: number; late: number; timing: number }
  | { type: "snapshot"; id: number; requestId: number; blob: Blob | null }
  | { type: "closed"; id: number; reason: string }
  /** Presentation time (µs, media time) of the picture just shown; at most 4 per second (VID-04). */
  | { type: "frame"; id: number; pts: number }
  | { type: "pong"; seq: number };

/** Video waiting in the decoder (ms, at the playing rate) beyond which we skip to the next key frame. */
export const MAX_DECODE_QUEUE_MS = 1500;
/** Below this many queued pictures the decoder is never treated as behind. */
const MIN_BACKLOG_FRAMES = 4;
/** Pictures queued in the decoder at 1x beyond which it is behind (scaled by speed, capped). */
const MAX_DECODE_QUEUE_FRAMES = 24;
const MAX_DECODE_QUEUE_FRAMES_CAP = 96;
/** Minimum interval between frame-time reports. */
const FRAME_REPORT_MS = 250;
/** How long a full-resolution snapshot waits for the next picture. */
const SNAPSHOT_WAIT_MS = 1500;

/** Pictures kept while paused, for next-frame steps (about a second). */
const HOLD_AHEAD = 30;
/** Pictures kept behind the one shown, for previous-frame steps. */
const HOLD_BEHIND = 12;

const post = (m: FromWorker) => (self as unknown as DedicatedWorkerGlobalScope).postMessage(m);

export class Player {
  private ws: WebSocket | null = null;
  private decoder: VideoDecoder | null = null;
  private ctx: OffscreenCanvasRenderingContext2D | null;
  private config: ConfigMessage | null = null;
  private needKey = true;
  private closed = false;
  private rendered = 0;
  private dropped = 0;
  /** Frames handed to the decoder since it last produced a picture. */
  private fedSinceOutput = 0;
  private starvedReports = 0;
  private starvedNotified = false;
  private statsTimer: number;
  private lastStats = performance.now();
  /** Tile size in device pixels (0 = not known yet: draw at full size). */
  private targetW = 0;
  private targetH = 0;
  private lastFrameReport = 0;
  /** Last problem the server reported, kept for the close reason (VID-10). */
  private lastProblem = "";
  private snapshotWaiters: Array<(b: Blob | null) => void> = [];
  /** Paused: pictures are kept instead of drawn. */
  private holding = false;
  private ahead: Kept[] = [];
  /** Pictures kept ahead while paused, for the current picture size. */
  private aheadLimit = HOLD_AHEAD;
  private behind: Kept[] = [];
  private shown: Kept | null = null;
  /** Pictures being copied out of the decoder (they join `ahead` in order). */
  private copying = 0;
  private copyChain: Promise<void> = Promise.resolve();
  /** Changes whenever what is kept is dropped, so a late copy is discarded. */
  private keepGen = 0;
  /** Decoded pictures waiting until their timestamps are due. */
  private pacer: Pacer<Pic>;
  /** Live pictures being copied out of the decoder before they queue (see DECODER_HELD). */
  private liveCopying = 0;
  private liveChain: Promise<void> = Promise.resolve();
  private liveGen = 0;
  /** Pictures skipped because they were due before the screen could show them. */
  private late = 0;
  /** Recent timestamp steps fed to the decoder (µs), for the backlog in time. */
  private steps: number[] = [];
  private lastFedPts = -1;
  /** Worst gap between a picture's due time and its drawing, this stats period (ms). */
  private timing = 0;

  constructor(
    private id: number,
    url: string,
    private canvas: OffscreenCanvas,
    private hardware: HardwarePreference,
    rate?: number,
  ) {
    // Recorder playback follows the speed the recorder really plays at; live video is 1x.
    this.pacer = new Pacer<Pic>(rate === undefined ? {} : { rate, followRate: true });
    // Synced with the compositor: steady pictures matter more here than the
    // last few ms of latency (findings.md §1, item D).
    this.ctx = canvas.getContext("2d", { alpha: false, desynchronized: false });
    this.statsTimer = self.setInterval(() => this.reportStats(), 2000);
    this.connect(url);
  }

  private connect(url: string) {
    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    this.ws = ws;
    ws.onmessage = (ev) => {
      if (this.closed) return;
      // An error here would reach the worker's global handler, which
      // restarts the whole worker and every stream on it; contain it to
      // this stream (skip to the next key frame).
      try {
        if (typeof ev.data === "string") {
          const s = parseState(ev.data);
          if (s) {
            if (s.state !== "live") this.needKey = true;
            if (s.state === "live") this.lastProblem = "";
            else if (s.message) this.lastProblem = s.message;
            post({ type: "state", id: this.id, state: s.state, message: s.message, ...(s.code ? { code: s.code } : {}) });
          }
          return;
        }
        const msg = parseMessage(ev.data as ArrayBuffer);
        if (!msg) return;
        if (msg.kind === "config") void this.configure(msg).catch((e) => console.warn("configure failed", e));
        else this.onFrame(msg.key, msg.timestamp, msg.payload);
      } catch (e) {
        this.needKey = true;
        console.warn("stream message failed", e);
      }
    };
    ws.onclose = (ev) => {
      if (this.closed) return;
      // 1006 with no data usually means the ticket was refused.
      // Keep the server's own explanation (for example the viewer limit)
      // rather than a generic "connection closed" (VID-10).
      post({ type: "closed", id: this.id, reason: ev.reason || this.lastProblem || `connection closed (${ev.code})` });
    };
    ws.onerror = () => {
      // onclose follows and reports the failure.
    };
  }

  private async configure(cfg: ConfigMessage) {
    this.config = cfg;
    this.needKey = true;
    this.resetDecoder();
    if (cfg.codec === "jpeg") {
      post({ type: "info", id: this.id, codec: "MJPEG", width: cfg.width, height: cfg.height, hardware: "software" });
      return;
    }
    if (typeof VideoDecoder === "undefined") {
      post({ type: "state", id: this.id, state: "unsupported", message: "This system has no video decoder (WebCodecs is unavailable)." });
      return;
    }
    const base: VideoDecoderConfig = {
      codec: cfg.codecString,
      codedWidth: cfg.width,
      codedHeight: cfg.height,
      optimizeForLatency: true,
    };
    if (cfg.extraData.length > 0) base.description = cfg.extraData;

    // Try the preferred acceleration first, then whatever the platform has.
    const order: HardwarePreference[] =
      this.hardware === "no-preference" ? ["no-preference"] : [this.hardware, "no-preference"];
    let chosen: VideoDecoderConfig | null = null;
    let used = "";
    for (const pref of order) {
      const candidate = { ...base, hardwareAcceleration: pref };
      try {
        const support = await VideoDecoder.isConfigSupported(candidate);
        if (support.supported) {
          chosen = candidate;
          used = pref;
          break;
        }
      } catch {
        // try the next preference
      }
    }
    if (this.closed || this.config !== cfg) return;
    const label = cfg.codec === "h265" ? "H.265" : "H.264";
    if (!chosen) {
      const hint =
        cfg.codec === "h265"
          ? " Install the HEVC Video Extensions or switch this camera's stream to H.264."
          : "";
      post({
        type: "state",
        id: this.id,
        state: "unsupported",
        message: `${label} (${cfg.codecString}) cannot be decoded on this computer.${hint}`,
      });
      return;
    }
    const decoder = new VideoDecoder({
      output: (frame) => this.render(frame),
      error: (e) => {
        // A decode error breaks the picture chain: start again at a key frame.
        if (this.decoder === decoder) {
          this.needKey = true;
          this.resetDecoder();
          if (this.config) void this.configure(this.config);
        }
        console.warn("decoder error", e.message);
      },
    });
    try {
      decoder.configure(chosen);
    } catch (e) {
      // Release the decoder now: it may hold one of the few hardware slots.
      try {
        decoder.close();
      } catch {
        // already closed
      }
      post({ type: "state", id: this.id, state: "unsupported", message: `${label} decoder could not be started: ${String(e)}` });
      return;
    }
    this.decoder = decoder;
    post({ type: "info", id: this.id, codec: label, width: cfg.width, height: cfg.height, hardware: used });
  }

  private resetDecoder() {
    const d = this.decoder;
    this.decoder = null;
    if (d && d.state !== "closed") {
      try {
        d.close();
      } catch {
        // already closed
      }
    }
  }

  private onFrame(key: boolean, timestamp: number, payload: Uint8Array) {
    const cfg = this.config;
    if (!cfg) return;
    if (cfg.codec === "jpeg") {
      void this.renderJpeg(payload, timestamp);
      return;
    }
    const decoder = this.decoder;
    if (!decoder || decoder.state !== "configured") return;
    if (this.holding && this.ahead.length + this.copying + decoder.decodeQueueSize >= this.aheadLimit) {
      // Pictures skipped while paused break the chain the next ones are
      // decoded from: decoding starts again at a key frame.
      this.needKey = true;
      return;
    }
    if (this.lastFedPts >= 0 && timestamp > this.lastFedPts) {
      this.steps.push(timestamp - this.lastFedPts);
      if (this.steps.length > 8) this.steps.shift();
    }
    this.lastFedPts = timestamp;
    if (decoderBehind(decoder.decodeQueueSize, this.steps, this.pacer.rate)) {
      // The decoder cannot keep up. Skip to the next key frame instead of
      // letting latency and memory grow.
      this.needKey = true;
    }
    if (this.needKey) {
      if (!key) {
        this.dropped++;
        return;
      }
      this.needKey = false;
    }
    try {
      decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp, data: payload }));
      this.fedSinceOutput++;
    } catch {
      this.needKey = true;
    }
  }

  /** Canvas size for a picture: the tile's size, never larger than the picture, same aspect. */
  private drawSize(w: number, h: number): [number, number] {
    if (this.targetW <= 0 || this.targetH <= 0) return [w, h];
    const scale = Math.min(1, this.targetW / w, this.targetH / h);
    return [Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(h * scale))];
  }

  private draw(image: CanvasImageSource, w: number, h: number) {
    const [cw, ch] = this.drawSize(w, h);
    if (this.canvas.width !== cw || this.canvas.height !== ch) {
      this.canvas.width = cw;
      this.canvas.height = ch;
    }
    this.ctx!.drawImage(image, 0, 0, cw, ch);
  }

  private reportFrame(pts: number) {
    const now = performance.now();
    if (now - this.lastFrameReport < FRAME_REPORT_MS) return;
    this.lastFrameReport = now;
    post({ type: "frame", id: this.id, pts });
  }

  /** Serves waiting snapshots from a picture at its full resolution. */
  private serveSnapshots(image: CanvasImageSource, w: number, h: number) {
    if (this.snapshotWaiters.length === 0) return;
    const waiters = this.snapshotWaiters;
    this.snapshotWaiters = [];
    try {
      const full = new OffscreenCanvas(w, h);
      full.getContext("2d")!.drawImage(image, 0, 0, w, h);
      void full
        .convertToBlob({ type: "image/jpeg", quality: 0.92 })
        .then((b) => waiters.forEach((r) => r(b)))
        .catch(() => waiters.forEach((r) => r(null)));
    } catch {
      waiters.forEach((r) => r(null));
    }
  }

  setTarget(width: number, height: number) {
    this.targetW = Math.max(0, Math.round(width));
    this.targetH = Math.max(0, Math.round(height));
  }

  /** Pause or carry on. Carrying on drops what was kept. */
  hold(on: boolean) {
    this.liveGen++;
    this.liveCopying = 0;
    if (on && !this.holding) {
      this.holding = true;
      // Pictures decoded but not yet shown are the next ones to step to.
      for (const f of this.pacer.clear()) {
        this.keep(f);
      }
    }
    this.holding = on;
    if (!on) {
      this.dropHeld();
      for (const f of this.pacer.clear()) f.image.close();
    }
  }

  /** Keeps a decoded picture for frame steps, in order, if there is room. */
  private keep(pic: VideoFrame | Pic) {
    const frame = "image" in pic ? (pic.decoder ? (pic.image as VideoFrame) : null) : pic;
    if (this.ahead.length + this.copying >= this.aheadLimit) {
      ("image" in pic ? pic.image : pic).close();
      return;
    }
    // Already a copy (queued while playing): keep it as it is.
    if (!frame) {
      this.ahead.push(pic as Pic);
      return;
    }
    // Without createImageBitmap (tests) the picture itself is kept.
    if (typeof createImageBitmap !== "function") {
      this.ahead.push(fromDecoder(frame));
      return;
    }
    const gen = this.keepGen;
    this.copying++;
    // One after another, so pictures join `ahead` in decode order.
    this.copyChain = this.copyChain
      .then(() => copyOut(frame))
      .then(
        (k) => {
          if (gen !== this.keepGen || this.closed) k.image.close();
          else {
            this.ahead.push(k);
            this.stepWaiting();
          }
        },
        (e) => console.warn("keeping a paused picture failed", e),
      )
      .finally(() => {
        if (gen === this.keepGen) this.copying--;
      });
  }

  /** Next-frame presses that came while their picture was still being copied. */
  private pendingSteps = 0;
  private stepWaiting() {
    while (this.pendingSteps > 0 && this.ahead.length > 0) {
      this.pendingSteps--;
      this.step(1);
    }
  }

  /** Shows whichever queued picture is due now (called on every screen refresh). */
  tick(nowMs: number) {
    if (this.closed || this.holding) return;
    const { show, drop } = this.pacer.take(nowMs);
    for (const f of drop) {
      f.image.close();
      this.late++;
    }
    if (show) this.present(show);
  }

  private present(frame: Pic) {
    try {
      if (this.closed || !this.ctx) return;
      const w = frame.width;
      const h = frame.height;
      this.serveSnapshots(frame.image, w, h);
      this.draw(frame.image, w, h);
      this.timing = Math.max(this.timing, Math.abs(this.pacer.lateness(frame.timestamp, performance.now())));
      this.reportFrame(frame.timestamp);
      this.rendered++;
    } catch (e) {
      // An error must not reach the worker's global handler (that restarts
      // every stream on this worker).
      console.warn("drawing a picture failed", e);
    } finally {
      frame.image.close();
    }
  }

  private dropHeld() {
    // Copies still under way are closed when they finish.
    this.keepGen++;
    this.copying = 0;
    this.pendingSteps = 0;
    for (const k of [...this.ahead, ...this.behind]) k.image.close();
    this.ahead = [];
    this.behind = [];
    this.shown?.image.close();
    this.shown = null;
  }

  /** While paused, shows the next or previous kept picture; false when there is none. */
  step(dir: 1 | -1): boolean {
    if (!this.holding || !this.ctx) return false;
    const next = dir === 1 ? this.ahead.shift() : this.behind.pop();
    if (!next) {
      // The next picture is still being copied: show it when it lands.
      if (dir === 1 && this.copying > 0) {
        this.pendingSteps++;
        return true;
      }
      return false;
    }
    if (this.shown) {
      if (dir === 1) {
        this.behind.push(this.shown);
        if (this.behind.length > holdLimit(HOLD_BEHIND, this.shown)) this.behind.shift()!.image.close();
      } else {
        this.ahead.unshift(this.shown);
      }
    }
    this.shown = next;
    this.draw(next.image, next.width, next.height);
    post({ type: "frame", id: this.id, pts: next.timestamp });
    return true;
  }

  private render(frame: VideoFrame) {
    if (this.holding && !this.closed) {
      // Paused: keep the picture for next-frame steps (decoding counts as output).
      this.fedSinceOutput = 0;
      // The decoder is fed only up to this many (see onFrame), so a paused
      // window of large pictures stops decoding instead of discarding.
      this.aheadLimit = holdLimit(HOLD_AHEAD, frame);
      this.keep(frame);
      return;
    }
    if (this.closed) {
      frame.close();
      return;
    }
    // The decoder produced a picture: it is not starved.
    this.fedSinceOutput = 0;
    this.starvedReports = 0;
    if (this.starvedNotified) {
      this.starvedNotified = false;
      post({ type: "state", id: this.id, state: "live", message: "" });
    }
    // Drawn when its timestamp is due (see tick), not now.
    const arrived = performance.now();
    // The decoder has only a few pictures of its own; while more than
    // DECODER_HELD of them wait here it stops decoding (20 Nov, .125 PTZ
    // page: 25 frames stuck in the decoder, then a skip). Waiting pictures
    // beyond that are copied out and the decoder's own released at once.
    if (typeof createImageBitmap !== "function" || (this.liveCopying === 0 && this.pacer.size < DECODER_HELD)) {
      this.queue(fromDecoder(frame), arrived);
      return;
    }
    const gen = this.liveGen;
    this.liveCopying++;
    this.liveChain = this.liveChain
      .then(() => copyOut(frame))
      .then(
        (k) => {
          if (gen !== this.liveGen || this.closed) k.image.close();
          else this.queue(k, arrived);
        },
        (e) => console.warn("copying a picture failed", e),
      )
      .finally(() => {
        if (gen === this.liveGen) this.liveCopying--;
      });
  }

  private queue(pic: Pic, arrived: number) {
    for (const f of this.pacer.push(pic, arrived)) {
      f.image.close();
      this.late++;
    }
  }

  private jpegBusy = false;
  private async renderJpeg(payload: Uint8Array, pts: number) {
    if (this.jpegBusy) {
      this.dropped++;
      return;
    }
    this.jpegBusy = true;
    let bitmap: ImageBitmap | null = null;
    try {
      bitmap = await createImageBitmap(new Blob([payload.slice()], { type: "image/jpeg" }));
      if (!this.closed && this.ctx) {
        this.serveSnapshots(bitmap, bitmap.width, bitmap.height);
        this.draw(bitmap, bitmap.width, bitmap.height);
        this.reportFrame(pts);
        this.rendered++;
      }
    } catch {
      this.dropped++;
    } finally {
      bitmap?.close();
      this.jpegBusy = false;
    }
  }

  private reportStats() {
    const now = performance.now();
    const secs = (now - this.lastStats) / 1000;
    this.lastStats = now;
    post({
      type: "stats",
      id: this.id,
      fps: secs > 0 ? Math.round((this.rendered / secs) * 10) / 10 : 0,
      dropped: this.dropped,
      queue: this.decoder?.decodeQueueSize ?? 0,
      delay: this.pacer.delayMs,
      late: this.late,
      timing: Math.round(this.timing),
    });
    this.rendered = 0;
    this.late = 0;
    this.timing = 0;
    // Watchdog: the decoder accepts frames but returns no pictures. This
    // happens without any error when the system has run out of decoder
    // instances, so it must be detected and reported here.
    if (this.fedSinceOutput > 20) {
      this.starvedReports++;
      if (this.starvedReports >= 3 && !this.starvedNotified) {
        this.starvedNotified = true;
        post({
          type: "state",
          id: this.id,
          state: "unsupported",
          message:
            "The video decoder is not producing pictures. This computer has probably reached the number of streams it can decode at once; show fewer cameras.",
        });
      }
    }
  }

  /**
   * A snapshot at the stream's full resolution, taken from the next picture
   * (the canvas may be smaller than the video). Falls back to the canvas if
   * no picture arrives in time, e.g. a paused or stalled stream.
   */
  snapshot(): Promise<Blob | null> {
    // Paused on a stepped picture: that picture, at full size.
    const held = this.holding ? this.shown : null;
    if (held) {
      return new Promise((resolve) => {
        this.snapshotWaiters.push(resolve);
        this.serveSnapshots(held.image, held.width, held.height);
      });
    }
    return new Promise((resolve) => {
      let settled = false;
      const done = (b: Blob | null) => {
        if (settled) return;
        settled = true;
        resolve(b);
      };
      this.snapshotWaiters.push(done);
      self.setTimeout(() => {
        if (settled) return;
        this.snapshotWaiters = this.snapshotWaiters.filter((w) => w !== done);
        if (this.canvas.width === 0 || this.canvas.height === 0) return done(null);
        this.canvas
          .convertToBlob({ type: "image/jpeg", quality: 0.92 })
          .then(done)
          .catch(() => done(null));
      }, SNAPSHOT_WAIT_MS);
    });
  }

  close() {
    this.closed = true;
    this.snapshotWaiters.forEach((w) => w(null));
    this.snapshotWaiters = [];
    self.clearInterval(this.statsTimer);
    this.liveGen++;
    this.dropHeld();
    for (const f of this.pacer.clear()) f.image.close();
    this.resetDecoder();
    if (this.ws) {
      this.ws.onmessage = null;
      this.ws.onclose = null;
      try {
        this.ws.close();
      } catch {
        // already closed
      }
      this.ws = null;
    }
    // Free the canvas's backing store now rather than at garbage
    // collection: tours create a new canvas per camera every few seconds.
    this.ctx = null;
    this.canvas.width = 0;
    this.canvas.height = 0;
  }
}

/** Most bytes of pictures one paused window keeps (both directions). */
const HOLD_BYTES = 256 * 1024 * 1024;

/** A picture kept while paused, for frame steps. */
export type Kept = { image: CanvasImageSource & { close(): void }; timestamp: number; width: number; height: number };
/** A picture waiting to be drawn: the decoder's own (`decoder`) or a copy. */
type Pic = Kept & { decoder?: boolean };
const fromDecoder = (f: VideoFrame): Pic => ({ image: f, timestamp: f.timestamp, width: f.displayWidth, height: f.displayHeight, decoder: true });
/** Decoder pictures that may wait to be drawn before the rest are copied out. */
const DECODER_HELD = 2;

/**
 * Copies a decoded picture out of the decoder and releases the decoder's own
 * picture at once (D-21). A hardware decoder has only a few output pictures
 * (about 10 seen on this PC); holding them stops it from decoding, so a
 * paused window kept less than half a second to step through.
 */
async function copyOut(frame: VideoFrame): Promise<Kept> {
  const meta = { timestamp: frame.timestamp, width: frame.displayWidth, height: frame.displayHeight };
  try {
    return { image: await createImageBitmap(frame), ...meta };
  } finally {
    frame.close();
  }
}

/**
 * How many pictures like `frame` may be kept: `count`, or fewer for large
 * pictures (kept copies are 4 bytes a pixel: a 1080p picture is about 8 MB,
 * a 4K one 33 MB).
 */
function holdLimit(count: number, frame: VideoFrame | Kept | null): number {
  if (!frame) return count;
  const [w, h] = "codedWidth" in frame ? [frame.displayWidth, frame.displayHeight] : [frame.width, frame.height];
  const bytes = Math.max(1, w * h * 4);
  const share = count / (HOLD_AHEAD + HOLD_BEHIND);
  return Math.max(2, Math.min(count, Math.floor((HOLD_BYTES * share) / bytes)));
}

/**
 * True when the decoder is so far behind that skipping to the next key frame
 * is better than showing ever older pictures: more than MAX_DECODE_QUEUE_MS
 * of video waiting, or more pictures than a decoder should ever queue. A
 * small queue never counts (a gap in a motion recording is one large step).
 * Exported for tests.
 */
export function decoderBehind(queued: number, stepsUs: number[], rate: number): boolean {
  if (queued < MIN_BACKLOG_FRAMES) return false;
  if (queued > Math.min(MAX_DECODE_QUEUE_FRAMES * rate, MAX_DECODE_QUEUE_FRAMES_CAP)) return true;
  const sorted = [...stepsUs].sort((a, b) => a - b);
  const step = sorted.length > 0 ? sorted[Math.floor(sorted.length / 2)] : 40_000;
  return (queued * step) / rate > MAX_DECODE_QUEUE_MS * 1000;
}

/** Exported for tests. */
export const players = new Map<number, Player>();

// One presentation loop per worker, for all its streams: on every screen
// refresh each stream shows the picture that is due. requestAnimationFrame
// stops while the window is hidden, so a timer keeps pictures moving then
// (otherwise every queue would fill and drop).
let rafRunning = false;
let lastRaf = 0;
let fallbackTimer: number | undefined;
const FALLBACK_MS = 50;
const RAF_SILENT_MS = 100;

export function tickAll(nowMs: number) {
  for (const p of players.values()) p.tick(nowMs);
}

function onAnimationFrame() {
  lastRaf = performance.now();
  try {
    tickAll(lastRaf);
  } finally {
    // Always ask for the next frame, or one error would leave only the slow timer.
    if (players.size > 0) self.requestAnimationFrame(onAnimationFrame);
    else rafRunning = false;
  }
}

/** Exported for tests. */
export function ensureLoop() {
  if (!rafRunning && typeof self.requestAnimationFrame === "function") {
    rafRunning = true;
    self.requestAnimationFrame(onAnimationFrame);
  }
  if (fallbackTimer === undefined) {
    fallbackTimer = self.setInterval(() => {
      if (players.size === 0) {
        self.clearInterval(fallbackTimer);
        fallbackTimer = undefined;
        return;
      }
      const now = performance.now();
      if (now - lastRaf > RAF_SILENT_MS) tickAll(now);
    }, FALLBACK_MS);
  }
}

function onMessage(ev: MessageEvent<ToWorker>) {
  const m = ev.data;
  switch (m.type) {
    case "open": {
      players.get(m.id)?.close();
      players.set(m.id, new Player(m.id, m.url, m.canvas, m.hardware, m.rate));
      ensureLoop();
      break;
    }
    case "close": {
      players.get(m.id)?.close();
      players.delete(m.id);
      break;
    }
    case "snapshot": {
      const p = players.get(m.id);
      const done = (blob: Blob | null) => post({ type: "snapshot", id: m.id, requestId: m.requestId, blob });
      if (p) void p.snapshot().then(done);
      else done(null);
      break;
    }
    case "resize": {
      players.get(m.id)?.setTarget(m.width, m.height);
      break;
    }
    case "hold": {
      players.get(m.id)?.hold(m.on);
      break;
    }
    case "step": {
      players.get(m.id)?.step(m.dir);
      break;
    }
    case "ping": {
      post({ type: "pong", seq: m.seq });
      break;
    }
  }
}

// Install the handler only inside a real worker (importing this module
// elsewhere, e.g. in tests, must not take over the page's messages).
const inWorker = typeof WorkerGlobalScope !== "undefined" && self instanceof WorkerGlobalScope;
if (inWorker) self.onmessage = onMessage;
