// Presentation pacer: decoded pictures are shown when their timestamps say,
// not when they happen to arrive. Recorders send video over TCP in bursts;
// drawing on arrival made motion jump ahead and then freeze (findings.md §1).
//
// A short jitter delay absorbs the bursts. It grows when a picture arrives
// late and shrinks again after a calm spell, so a good network stays close
// to live. The pacer also follows the rate the recorder actually plays at
// (recorders may ignore the requested playback speed).

/** Anything with a presentation timestamp in microseconds (a VideoFrame). */
export interface Timed {
  timestamp: number;
}

export const INITIAL_DELAY_MS = 80;
export const MIN_DELAY_MS = 40;
export const MAX_DELAY_MS = 250;
/** Decoded pictures held per stream at most (hardware decoder surfaces are limited). */
export const MAX_QUEUE = 10;

const LATE_STEP_MS = 20;
const LATE_SLACK_MS = 20;
const CALM_AFTER_MS = 5000;
const CALM_STEP_MS = 10;
/** A timestamp step this large (forwards) means a new stream or a seek. */
const JUMP_FORWARD_US = 10_000_000;
/** Backwards steps smaller than this are timestamp jitter, not a new stream. */
const JUMP_BACK_US = 100_000;
const RATE_WINDOW_MS = 3000;
const RATES = [0.25, 0.5, 1, 2, 4, 8];
const RATE_TOLERANCE = 0.25;
/** A pause in arrivals this long (a network stall) spoils a rate measurement. */
const STALL_MS = 500;
/**
 * How long pictures really wait is checked over this window. If even the
 * shortest wait was more than the delay plus TRIM_SLACK_MS, the schedule
 * has drifted later than it needs to (each re-anchor after a late picture
 * can add to it, and nothing else takes it back).
 */
const TRIM_WINDOW_MS = 1000;
const TRIM_SLACK_MS = 20;
/**
 * The excess is taken back by at most this share of the time between two
 * pictures, per picture (up to TRIM_STEP_MS): the video runs up to a quarter
 * faster for a moment, and no two pictures land on one screen refresh.
 */
const TRIM_SHARE = 0.25;
const TRIM_STEP_MS = 12;
/** A picture due within this much of the tick is shown on it. */
const TICK_SLACK_MS = 4;

export interface PacerOptions {
  /** The speed asked of the recorder (1 for live). */
  rate?: number;
  /**
   * Follow the rate the source actually plays at (recorder playback, where a
   * recorder may ignore the requested speed). Live video is always 1x.
   */
  followRate?: boolean;
}

export class Pacer<T extends Timed> {
  private q: T[] = [];
  private anchored = false;
  private anchorPts = 0;
  private anchorWall = 0;
  private delay = INITIAL_DELAY_MS;
  private r: number;
  private readonly followRate: boolean;
  /** A rate measured once; it is taken only when the next window agrees. */
  private candidate: number | null = null;
  private lastArrival = 0;
  private winStalled = false;
  private lastPts = 0;
  private calmSince = 0;
  private winPts = 0;
  private winWall = 0;
  private winOpen = false;
  /** Shortest wait of a newly queued picture in the current trim window (ms). */
  private minWait = Infinity;
  private trimSince = 0;
  /** Excess delay still to take back (ms). */
  private trim = 0;

  constructor(options: PacerOptions = {}) {
    const rate = options.rate ?? 1;
    this.r = RATES.includes(rate) ? rate : 1;
    this.followRate = options.followRate ?? false;
  }

  get size(): number {
    return this.q.length;
  }
  get delayMs(): number {
    return this.delay;
  }
  get rate(): number {
    return this.r;
  }

  /** Wall time (ms) at which a picture of `pts` (µs) is due. */
  private due(pts: number): number {
    return this.anchorWall + (pts - this.anchorPts) / 1000 / this.r;
  }

  private anchor(pts: number, wall: number) {
    this.anchorPts = pts;
    this.anchorWall = wall;
    this.anchored = true;
    // A new schedule: measure the waits afresh.
    this.minWait = Infinity;
    this.trimSince = wall;
    this.trim = 0;
  }

  /** Takes back delay the schedule holds beyond what the jitter needs (see TRIM_WINDOW_MS). */
  private trimExcess(pts: number, prevPts: number, nowMs: number) {
    this.minWait = Math.min(this.minWait, this.due(pts) - nowMs);
    if (nowMs - this.trimSince >= TRIM_WINDOW_MS) {
      const excess = this.minWait - this.delay;
      this.trim = excess > TRIM_SLACK_MS ? excess : 0;
      this.minWait = Infinity;
      this.trimSince = nowMs;
    }
    if (this.trim > 0) {
      const interval = (pts - prevPts) / 1000 / this.r;
      const step = Math.min(TRIM_STEP_MS, this.trim, interval > 0 ? interval * TRIM_SHARE : 0);
      this.anchorWall -= step;
      this.trim -= step;
    }
  }

  /** Queues a picture. Returns pictures the caller must close (evicted or flushed). */
  push(item: T, nowMs: number): T[] {
    const out: T[] = [];
    const pts = item.timestamp;
    const jump = this.anchored && (pts < this.lastPts - JUMP_BACK_US || pts - this.lastPts > JUMP_FORWARD_US * Math.max(1, this.r));
    if (!this.anchored || jump) {
      out.push(...this.q);
      this.q = [];
      this.anchor(pts, nowMs + this.delay);
      this.calmSince = nowMs;
      this.winOpen = false;
    }
    const prevPts = this.lastPts;
    this.lastPts = pts;

    // The rate the source actually plays at, measured over a few seconds
    // (playback only). A window with a stall in it says nothing about the
    // rate, and a new rate is taken only when two windows in a row agree.
    if (this.followRate) {
      if (this.winOpen && nowMs - this.lastArrival > STALL_MS) this.winStalled = true;
      if (!this.winOpen) {
        this.winPts = pts;
        this.winWall = nowMs;
        this.winOpen = true;
        this.winStalled = false;
      } else if (nowMs - this.winWall >= RATE_WINDOW_MS) {
        const measured = (pts - this.winPts) / 1000 / (nowMs - this.winWall);
        const snapped = this.winStalled ? undefined : RATES.find((x) => Math.abs(measured - x) <= x * RATE_TOLERANCE);
        if (snapped === undefined || snapped === this.r) {
          this.candidate = null;
        } else if (this.candidate !== snapped) {
          this.candidate = snapped;
        } else {
          // Keep the next picture at its current due time; the delay starts afresh.
          const ref = this.q[0]?.timestamp ?? pts;
          const refDue = this.due(ref);
          this.r = snapped;
          this.anchor(ref, refDue);
          this.delay = INITIAL_DELAY_MS;
          this.calmSince = nowMs;
          this.candidate = null;
        }
        this.winPts = pts;
        this.winWall = nowMs;
        this.winStalled = false;
      }
      this.lastArrival = nowMs;
    }

    // Late with nothing queued: the picture would have been shown already.
    // Wait a little longer from now on.
    if (this.q.length === 0 && this.due(pts) < nowMs - LATE_SLACK_MS) {
      this.delay = Math.min(MAX_DELAY_MS, this.delay + LATE_STEP_MS);
      this.anchor(pts, nowMs + this.delay);
      this.calmSince = nowMs;
    } else if (nowMs - this.calmSince >= CALM_AFTER_MS && this.delay > MIN_DELAY_MS) {
      const step = Math.min(CALM_STEP_MS, this.delay - MIN_DELAY_MS);
      this.delay -= step;
      this.anchorWall -= step;
      this.calmSince = nowMs;
    }
    this.trimExcess(pts, prevPts, nowMs);

    this.q.push(item);
    if (this.q.length > MAX_QUEUE) {
      while (this.q.length > MAX_QUEUE) out.push(this.q.shift()!);
      // Too far behind: the oldest kept picture is shown now.
      this.anchor(this.q[0].timestamp, nowMs);
    }
    return out;
  }

  /**
   * How late (ms, negative when early) a picture of `pts` is drawn at `nowMs`
   * against the schedule. Pictures are drawn on screen refreshes, so up to one
   * refresh (~17 ms) is normal.
   */
  lateness(pts: number, nowMs: number): number {
    return nowMs - this.due(pts);
  }

  /** The newest picture due by `nowMs` (to show), and older due ones (to close). */
  take(nowMs: number): { show: T | null; drop: T[] } {
    const drop: T[] = [];
    let show: T | null = null;
    while (this.q.length > 0 && this.due(this.q[0].timestamp) <= nowMs + TICK_SLACK_MS) {
      if (show) drop.push(show);
      show = this.q.shift()!;
    }
    return { show, drop };
  }

  /** Everything queued (for the caller to keep or close); timing starts again. */
  clear(): T[] {
    const out = this.q;
    this.q = [];
    this.anchored = false;
    this.winOpen = false;
    return out;
  }
}
