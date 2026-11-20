import { describe, expect, it } from "vitest";
import { INITIAL_DELAY_MS, MAX_QUEUE, Pacer } from "./pacer";

const f = (ms: number) => ({ timestamp: ms * 1000 });

/** Runs the display at 60 Hz from `from` to `to` ms; returns [time, pts ms] of each picture shown. */
function run(p: Pacer<{ timestamp: number }>, from: number, to: number) {
  const shown: Array<[number, number]> = [];
  for (let t = from; t <= to; t += 1000 / 60) {
    const { show } = p.take(t);
    if (show) shown.push([Math.round(t), show.timestamp / 1000]);
  }
  return shown;
}

describe("presentation pacer", () => {
  it("spreads a burst of pictures out by their timestamps", () => {
    const p = new Pacer();
    for (let i = 0; i < 5; i++) p.push(f(i * 40), 0);
    const shown = run(p, 0, 400);
    expect(shown.map(([, pts]) => pts)).toEqual([0, 40, 80, 120, 160]);
    const gaps = shown.slice(1).map(([t], i) => t - shown[i][0]);
    gaps.forEach((g) => expect(g).toBeGreaterThanOrEqual(33));
    gaps.forEach((g) => expect(g).toBeLessThanOrEqual(50));
    expect(shown[0][0]).toBeGreaterThanOrEqual(INITIAL_DELAY_MS - 17);
  });

  it("does not show a picture before it is due", () => {
    const p = new Pacer();
    p.push(f(0), 0);
    expect(p.take(10).show).toBeNull();
    expect(p.take(INITIAL_DELAY_MS).show).not.toBeNull();
  });

  it("shows the newest due picture and returns the older ones to be closed", () => {
    const p = new Pacer();
    for (let i = 0; i < 4; i++) p.push(f(i * 40), 0);
    const { show, drop } = p.take(INITIAL_DELAY_MS + 130);
    expect(show?.timestamp).toBe(120_000);
    expect(drop.map((d) => d.timestamp)).toEqual([0, 40_000, 80_000]);
  });

  it("waits a little longer after a picture arrives late", () => {
    const p = new Pacer();
    p.push(f(0), 0);
    p.take(INITIAL_DELAY_MS);
    const before = p.delayMs;
    p.push(f(40), INITIAL_DELAY_MS + 240);
    expect(p.delayMs).toBeGreaterThan(before);
    expect(p.take(INITIAL_DELAY_MS + 241).show).toBeNull();
  });

  it("keeps no more than MAX_QUEUE pictures", () => {
    const p = new Pacer();
    const evicted: number[] = [];
    for (let i = 0; i < MAX_QUEUE + 5; i++) p.push(f(i * 40), 0).forEach((e) => evicted.push(e.timestamp));
    expect(p.size).toBeLessThanOrEqual(MAX_QUEUE);
    expect(evicted.length).toBe(5);
  });

  it("starts again on a timestamp jump", () => {
    const p = new Pacer();
    p.push(f(0), 0);
    p.push(f(40), 0);
    const flushed = p.push(f(60_000), 10);
    expect(flushed.map((d) => d.timestamp)).toEqual([0, 40_000]);
    expect(p.take(10 + INITIAL_DELAY_MS).show?.timestamp).toBe(60_000_000);
  });

  it("starts again when timestamps go backwards", () => {
    const p = new Pacer();
    p.push(f(1000), 0);
    expect(p.push(f(0), 5).map((d) => d.timestamp)).toEqual([1_000_000]);
  });

  it("starts at the speed asked of the recorder", () => {
    const p = new Pacer({ rate: 4, followRate: true });
    expect(p.rate).toBe(4);
    let evicted = 0;
    for (let i = 0; i < 50; i++) {
      evicted += p.push(f(i * 160), i * 40).length;
      p.take(i * 40);
    }
    expect(evicted).toBe(0);
  });

  it("follows the rate the recorder actually plays at, once two measurements agree", () => {
    const p = new Pacer({ rate: 1, followRate: true });
    let wall = 0;
    for (let i = 0; i < 250; i++, wall += 40) {
      p.push(f(i * 80), wall);
      p.take(wall);
    }
    expect(p.rate).toBe(2);
  });

  it("a network stall does not change the playback speed", () => {
    const p = new Pacer({ rate: 1, followRate: true });
    let pts = 0;
    let wall = 0;
    for (let round = 0; round < 4; round++) {
      for (let i = 0; i < 22; i++, pts += 40, wall += 40) {
        p.push(f(pts), wall);
        p.take(wall);
      }
      wall += 2700; // stall
    }
    expect(p.rate).toBe(1);
  });

  it("live video is always shown at normal speed", () => {
    const p = new Pacer();
    let wall = 0;
    for (let i = 0; i < 250; i++, wall += 40) {
      p.push(f(i * 80), wall);
      p.take(wall);
    }
    expect(p.rate).toBe(1);
  });

  it("small backward timestamp jitter does not flush the queue", () => {
    const p = new Pacer();
    p.push(f(0), 0);
    p.push(f(40), 0);
    expect(p.push(f(38), 1)).toEqual([]);
  });

  it("stays at normal speed for playback with uneven arrival", () => {
    const p = new Pacer({ rate: 1, followRate: true });
    let wall = 0;
    for (let i = 0; i < 250; i++) {
      if (i % 5 === 0) wall = i * 40;
      p.push(f(i * 40), wall);
      p.take(wall);
    }
    expect(p.rate).toBe(1);
  });

  it("lowers the delay again after a calm period", () => {
    const p = new Pacer();
    p.push(f(0), 0);
    p.take(INITIAL_DELAY_MS);
    p.push(f(40), INITIAL_DELAY_MS + 240);
    const raised = p.delayMs;
    let wall = INITIAL_DELAY_MS + 240;
    for (let i = 2; i < 200; i++) {
      wall += 40;
      p.push(f(i * 40 - 40 + 40), wall);
      p.take(wall);
    }
    expect(p.delayMs).toBeLessThanOrEqual(raised - 10);
  });
});

// R-04: the Dahua .32 cameras capture at 25 fps and the encoder drops to
// about 20 fps unevenly (timestamp steps 40/80 ms, with stretches of 40 ms).
// A 2 s window really holds 35-43 pictures. The pacer must draw each one at
// its own timestamp (not even them out) and lose none, with TCP arrival
// jitter on top.
describe("uneven source timing (R-04)", () => {
  it("draws every picture, in order, within one screen refresh of when it can be", () => {
    const pattern = [40, 80, 40, 40, 80, 40, 80, 40, 40, 80];
    const steps: number[] = [];
    for (let k = 0; steps.length < 600; k++) {
      if (k % 7 === 6) steps.push(...Array(20).fill(40));
      else steps.push(...pattern);
    }
    let seed = 7;
    const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2 ** 31) / 2 ** 31);
    let pts = 0;
    let arrival = 0;
    const src = steps.map((s) => {
      pts += s;
      arrival = Math.max(arrival, pts + rnd() * 60);
      return { pts, arrival };
    });
    const p = new Pacer();
    const shown: number[] = [];
    const arrived = new Map(src.map((x) => [x.pts, x.arrival]));
    let worst = 0;
    let dropped = 0;
    let i = 0;
    for (let t = 0; t <= src.at(-1)!.arrival + 1000; t += 1000 / 60) {
      while (i < src.length && src[i].arrival <= t) dropped += p.push(f(src[i++].pts), src[i - 1].arrival).length;
      const { show, drop } = p.take(t);
      dropped += drop.length;
      if (show) {
        // Not before it is due, and no later than one refresh after it is
        // due or has arrived (a picture cannot be drawn before it arrives).
        const due = t - p.lateness(show.timestamp, t);
        expect(t).toBeGreaterThanOrEqual(due - 4);
        const e = t - Math.max(due, arrived.get(show.timestamp / 1000)!);
        worst = Math.max(worst, e);
        shown.push(show.timestamp / 1000);
      }
    }
    expect(dropped).toBe(0);
    expect(shown).toEqual(src.map((s) => s.pts));
    // One refresh, plus the 10 ms the schedule moves earlier after a calm
    // spell (to cut delay), which can land between a picture's due time and
    // its refresh.
    expect(worst).toBeLessThanOrEqual(1000 / 60 + 10 + 1);
  });
});

// PTZ page stutter (20 Nov, .125 1080p main streams): after each delivery
// hiccup the pacer kept more pictures waiting (4 → 7 → 10) and never gave
// them back, although its delay had fallen to 40 ms. Those pictures are the
// hardware decoder's own; with ~10 of them held the decoder stalled, fell
// behind and skipped to the next key frame. The waiting line must come back
// down after a hiccup, smoothly (no picture dropped or skipped).
describe("buffer after delivery hiccups (PTZ stutter)", () => {
  it("does not keep more pictures waiting after repeated stalls", () => {
    const src: Array<{ pts: number; arrival: number }> = [];
    let held = 0;
    for (let i = 0; i < 25 * 60; i++) {
      const pts = i * 40;
      // Every 10 s the network stalls 250 ms; the held pictures then arrive together.
      const stall = i % 250 >= 240 && i % 250 < 246;
      if (stall) held++;
      const arrival = stall ? pts + 250 - (i % 250 - 240) * 40 : pts + (held > 0 ? 0 : 5);
      if (!stall) held = 0;
      src.push({ pts, arrival: Math.max(arrival, src.at(-1)?.arrival ?? 0) });
    }
    const p = new Pacer();
    const depth: number[] = [];
    const shown: number[] = [];
    let dropped = 0;
    let i = 0;
    for (let t = 0; t <= src.at(-1)!.arrival + 1000; t += 1000 / 60) {
      while (i < src.length && src[i].arrival <= t) {
        dropped += p.push(f(src[i].pts), src[i].arrival).length;
        i++;
        // Sampled 4 s after each hiccup.
        if (src[i - 1].pts > 20_000 && src[i - 1].pts % 10_000 === 3_600) depth.push(p.size);
      }
      const { show, drop } = p.take(t);
      dropped += drop.length;
      if (show) shown.push(show.timestamp / 1000);
    }
    expect(dropped).toBe(0);
    expect(shown).toEqual(src.map((s) => s.pts));
    // Between hiccups, at most the delay's worth of pictures waits
    // (MAX 250 ms / 40 ms ≈ 6), never the full queue.
    expect(Math.max(...depth)).toBeLessThanOrEqual(4);
  });
});
