import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// The worker module runs in a dedicated worker; give it what it uses.
class FakeSocket {
  binaryType = "";
  onmessage: unknown = null;
  onclose: unknown = null;
  onerror: unknown = null;
  close() {}
}
const draws: Array<{ at: number; ts: number }> = [];
let clock = 0;
function fakeCtx() {
  return { drawImage: (img: { timestamp: number }) => draws.push({ at: clock, ts: img.timestamp }) };
}
class FakeOffscreen {
  width = 0;
  height = 0;
  getContext() {
    return fakeCtx();
  }
  convertToBlob() {
    return Promise.resolve(new Blob(["jpeg"]));
  }
}

function frame(ms: number) {
  return { timestamp: ms * 1000, displayWidth: 352, displayHeight: 288, codedWidth: 352, codedHeight: 288, close: vi.fn() };
}

beforeEach(() => {
  draws.length = 0;
  clock = 0;
  vi.stubGlobal("self", globalThis);
  vi.stubGlobal("WebSocket", FakeSocket);
  vi.stubGlobal("OffscreenCanvas", FakeOffscreen);
  vi.stubGlobal("postMessage", vi.fn());
  vi.spyOn(performance, "now").mockImplementation(() => clock);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

async function player() {
  const { Player } = await import("./player.worker");
  return new Player(1, "ws://x", new FakeOffscreen() as unknown as OffscreenCanvas, "prefer-hardware");
}
type Internals = { render: (f: unknown) => void };

describe("render worker", () => {
  it("draws decoded pictures at their timestamps, not on arrival", async () => {
    const p = await player();
    for (let i = 0; i < 5; i++) (p as unknown as Internals).render(frame(i * 40));
    expect(draws).toHaveLength(0);
    for (clock = 0; clock <= 400; clock += 1000 / 60) p.tick(clock);
    expect(draws.map((d) => d.ts / 1000)).toEqual([0, 40, 80, 120, 160]);
    draws.slice(1).forEach((d, i) => expect(d.at - draws[i].at).toBeGreaterThanOrEqual(33));
    p.close();
  });

  it("hold moves queued pictures into the step buffer", async () => {
    const p = await player();
    const fs = [frame(0), frame(40), frame(80)];
    fs.forEach((f) => (p as unknown as Internals).render(f));
    p.hold(true);
    expect(p.step(1)).toBe(true);
    expect(draws[0].ts).toBe(0);
    p.close();
    fs.forEach((f) => expect(f.close.mock.calls.length).toBeLessThanOrEqual(1));
  });

  it("closes every queued picture on close()", async () => {
    const p = await player();
    const fs = [frame(0), frame(40), frame(80), frame(120)];
    fs.forEach((f) => (p as unknown as Internals).render(f));
    p.close();
    fs.forEach((f) => expect(f.close).toHaveBeenCalledTimes(1));
  });

  it("serves a snapshot from the next picture shown", async () => {
    const p = await player();
    const snap = p.snapshot();
    (p as unknown as Internals).render(frame(0));
    clock = 200;
    p.tick(clock);
    await expect(snap).resolves.not.toBeNull();
    p.close();
  });

  it("keeps drawing while requestAnimationFrame never fires (hidden window)", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    vi.stubGlobal("requestAnimationFrame", vi.fn());
    const mod = await import("./player.worker");
    const p = new mod.Player(7, "ws://x", new FakeOffscreen() as unknown as OffscreenCanvas, "prefer-hardware");
    mod.players.set(7, p);
    mod.ensureLoop();
    (p as unknown as Internals).render(frame(0));
    clock = 300;
    vi.advanceTimersByTime(200);
    expect(draws).toHaveLength(1);
    mod.players.delete(7);
    p.close();
    vi.advanceTimersByTime(100);
  });
});

describe("decoder backlog", () => {
  it("never skips for a small queue, even after a long gap", async () => {
    const { decoderBehind } = await import("./player.worker");
    expect(decoderBehind(2, [1_000_000], 1)).toBe(false);
    expect(decoderBehind(3, [40_000, 900_000, 40_000], 1)).toBe(false);
  });
  it("skips when more than 1.5 s of video waits", async () => {
    const { decoderBehind } = await import("./player.worker");
    expect(decoderBehind(40, Array(8).fill(40_000), 1)).toBe(true);
    expect(decoderBehind(20, Array(8).fill(40_000), 1)).toBe(false);
    // A 7 fps camera: 12 pictures are 1.7 s of video.
    expect(decoderBehind(12, Array(8).fill(143_000), 1)).toBe(true);
  });
  it("one long step among normal ones does not count", async () => {
    const { decoderBehind } = await import("./player.worker");
    expect(decoderBehind(10, [40_000, 40_000, 40_000, 5_000_000, 40_000], 1)).toBe(false);
  });
  it("at high speed, a hard picture limit still applies", async () => {
    const { decoderBehind } = await import("./player.worker");
    expect(decoderBehind(100, Array(8).fill(40_000), 8)).toBe(true);
    expect(decoderBehind(90, Array(8).fill(40_000), 8)).toBe(false);
  });
});
