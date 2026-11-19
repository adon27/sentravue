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
