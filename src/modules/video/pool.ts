// Main-thread side of the video render workers. Streams are spread over a
// small, fixed number of workers so that thread count stays bounded no
// matter how many tiles are shown.
//
// Audit FE-06: a worker that throws, or stops answering pings, is replaced,
// and each of its streams is told "closed" so its tile reconnects on a fresh
// worker instead of freezing silently.

import type { FromWorker, HardwarePreference, ToWorker } from "./player.worker";

type Handler = (message: FromWorker) => void;

/** How often a busy worker is pinged, and how long it may stay silent. */
export const PING_MS = 5000;
export const SILENT_LIMIT_MS = 15000;
const CRASH_REASON = "The video decoder stopped unexpectedly; reconnecting.";

function workerCount(): number {
  const cores = navigator.hardwareConcurrency || 4;
  // Up to 8: on site (16 logical cores) 4 workers held a 144-tile wall to
  // 0-5 fps while the processor was 80% idle; each worker is one thread
  // that receives, decodes and draws its share of the tiles.
  return Math.max(1, Math.min(8, Math.floor(cores / 2)));
}

export class PlayerPool {
  private workers: Worker[] = [];
  private load: number[] = [];
  private lastHeard: number[] = [];
  private handlers = new Map<number, Handler>();
  private assignment = new Map<number, number>();
  private snapshots = new Map<number, { worker: number; resolve: (blob: Blob | null) => void }>();
  private nextId = 1;
  private nextRequest = 1;
  private pingSeq = 1;
  private pingTimer: number | undefined;

  constructor(private readonly makeWorker: () => Worker = () => new Worker(new URL("./player.worker.ts", import.meta.url), { type: "module" })) {}

  private spawn(index: number) {
    const worker = this.makeWorker();
    worker.onmessage = (ev: MessageEvent<FromWorker>) => {
      if (this.workers[index] !== worker) return;
      this.lastHeard[index] = Date.now();
      const m = ev.data;
      if (m.type === "pong") return;
      if (m.type === "snapshot") {
        this.snapshots.get(m.requestId)?.resolve(m.blob);
        this.snapshots.delete(m.requestId);
        return;
      }
      this.handlers.get(m.id)?.(m);
    };
    const crashed = () => this.workers[index] === worker && this.replace(index);
    worker.onerror = (e) => {
      e.preventDefault?.();
      crashed();
    };
    worker.onmessageerror = crashed;
    this.workers[index] = worker;
    this.load[index] = 0;
    this.lastHeard[index] = Date.now();
  }

  private ensureWorkers() {
    if (this.workers.length > 0) return;
    for (let i = 0; i < workerCount(); i++) this.spawn(i);
    this.pingTimer = window.setInterval(() => this.checkHealth(), PING_MS);
  }

  /** Pings busy workers and replaces any that has gone silent. */
  checkHealth(now = Date.now()) {
    for (let i = 0; i < this.workers.length; i++) {
      if (this.load[i] === 0) {
        this.lastHeard[i] = now;
        continue;
      }
      if (now - this.lastHeard[i] > SILENT_LIMIT_MS) {
        this.replace(i);
        continue;
      }
      this.workers[i].postMessage({ type: "ping", seq: this.pingSeq++ } satisfies ToWorker);
    }
  }

  /** Terminates a failed worker, starts a new one and closes its streams. */
  private replace(index: number) {
    const old = this.workers[index];
    try {
      old.terminate();
    } catch {
      // already gone
    }
    const affected = [...this.assignment].filter(([, w]) => w === index).map(([id]) => id);
    for (const [req, s] of this.snapshots) {
      if (s.worker === index) {
        s.resolve(null);
        this.snapshots.delete(req);
      }
    }
    this.spawn(index);
    for (const id of affected) {
      const handler = this.handlers.get(id);
      this.assignment.delete(id);
      this.handlers.delete(id);
      // The tile closes its side and opens a new stream (on a healthy worker).
      handler?.({ type: "closed", id, reason: CRASH_REASON });
    }
  }

  private send(index: number, message: ToWorker, transfer: Transferable[] = []) {
    this.workers[index].postMessage(message, transfer);
  }

  /** Starts rendering `url` into `canvas`. Returns a stream id. */
  /** `rate`: for recorder playback, the speed asked of the recorder (live video omits it). */
  open(url: string, canvas: OffscreenCanvas, hardware: HardwarePreference, handler: Handler, rate?: number): number {
    this.ensureWorkers();
    const id = this.nextId++;
    // Least-loaded worker.
    let index = 0;
    for (let i = 1; i < this.load.length; i++) if (this.load[i] < this.load[index]) index = i;
    this.load[index]++;
    this.assignment.set(id, index);
    this.handlers.set(id, handler);
    this.send(index, { type: "open", id, url, canvas, hardware, ...(rate === undefined ? {} : { rate }) }, [canvas]);
    return id;
  }

  /** Tells the worker the tile's size in device pixels (pictures are drawn no larger). */
  resize(id: number, width: number, height: number) {
    const index = this.assignment.get(id);
    if (index === undefined) return;
    this.send(index, { type: "resize", id, width, height });
  }

  close(id: number) {
    const index = this.assignment.get(id);
    if (index === undefined) return;
    this.assignment.delete(id);
    this.handlers.delete(id);
    this.load[index] = Math.max(0, this.load[index] - 1);
    this.send(index, { type: "close", id });
  }

  /** Pauses a stream on its current picture (true) or lets it draw again. */
  hold(id: number, on: boolean) {
    const index = this.assignment.get(id);
    if (index !== undefined) this.send(index, { type: "hold", id, on });
  }

  /** While held: next (1) or previous (-1) picture. */
  step(id: number, dir: 1 | -1) {
    const index = this.assignment.get(id);
    if (index !== undefined) this.send(index, { type: "step", id, dir });
  }

  snapshot(id: number): Promise<Blob | null> {
    const index = this.assignment.get(id);
    if (index === undefined) return Promise.resolve(null);
    const requestId = this.nextRequest++;
    return new Promise((resolve) => {
      this.snapshots.set(requestId, { worker: index, resolve });
      this.send(index, { type: "snapshot", id, requestId });
      window.setTimeout(() => {
        if (this.snapshots.delete(requestId)) resolve(null);
      }, 5000);
    });
  }

  activeStreams(): number {
    return this.assignment.size;
  }

  /** For tests. */
  dispose() {
    window.clearInterval(this.pingTimer);
    this.workers.forEach((w) => w.terminate());
    this.workers = [];
  }
}

export const playerPool = new PlayerPool();
