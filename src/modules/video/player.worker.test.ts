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

  it("reports how far from their timestamps pictures were drawn (R-04)", async () => {
    const p = await player();
    for (let i = 0; i < 5; i++) (p as unknown as Internals).render(frame(i * 40));
    for (clock = 0; clock <= 400; clock += 1000 / 60) p.tick(clock);
    (p as unknown as { reportStats: () => void }).reportStats();
    const stats = (postMessage as unknown as ReturnType<typeof vi.fn>).mock.calls.map((c) => c[0]).find((m) => m.type === "stats");
    expect(stats.timing).toBeGreaterThanOrEqual(0);
    expect(stats.timing).toBeLessThanOrEqual(17);
    p.close();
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

// D-21: a hardware decoder has only a few output pictures. Pictures kept
// while paused must be copied out and the decoder's own released at once,
// or the decoder stops and Next frame runs out after ~10 pictures.
describe("paused pictures (D-21)", () => {
  const bitmaps: Array<{ ts: number; close: ReturnType<typeof vi.fn> }> = [];
  beforeEach(() => {
    bitmaps.length = 0;
    vi.stubGlobal("createImageBitmap", (f: { timestamp: number }) => {
      const b = { timestamp: f.timestamp, ts: f.timestamp, close: vi.fn() };
      bitmaps.push(b);
      return Promise.resolve(b);
    });
  });
  const settle = () => new Promise((r) => setTimeout(r, 0));

  it("releases every decoder picture and keeps 25 to step through, in order", async () => {
    const p = await player();
    p.hold(true);
    const fs = Array.from({ length: 25 }, (_, i) => frame(i * 40));
    fs.forEach((f) => (p as unknown as Internals).render(f));
    await settle();
    // Each decoder picture is released right after its copy, before any step.
    fs.forEach((f) => expect(f.close).toHaveBeenCalledTimes(1));
    for (let i = 0; i < 25; i++) expect(p.step(1)).toBe(true);
    expect(p.step(1)).toBe(false);
    expect(draws.map((d) => d.ts / 1000)).toEqual(fs.map((_, i) => i * 40));
    // And back again.
    expect(p.step(-1)).toBe(true);
    expect(draws.at(-1)!.ts / 1000).toBe(23 * 40);
    p.close();
    bitmaps.forEach((b) => expect(b.close).toHaveBeenCalledTimes(1));
  });

  it("a Next frame pressed while the picture is being copied shows it when ready", async () => {
    const p = await player();
    p.hold(true);
    (p as unknown as Internals).render(frame(0));
    expect(p.step(1)).toBe(true);
    expect(draws).toHaveLength(0);
    await settle();
    expect(draws.map((d) => d.ts)).toEqual([0]);
    p.close();
  });

  it("live: at most 2 decoder pictures wait to be drawn; the rest are copied out, all drawn in order", async () => {
    const p = await player();
    const fs = Array.from({ length: 8 }, (_, i) => frame(i * 40));
    fs.forEach((f) => (p as unknown as Internals).render(f));
    await settle();
    const open = fs.filter((f) => f.close.mock.calls.length === 0);
    expect(open.length).toBeLessThanOrEqual(2);
    for (clock = 0; clock <= 600; clock += 1000 / 60) p.tick(clock);
    expect(draws.map((d) => d.ts / 1000)).toEqual(fs.map((_, i) => i * 40));
    fs.forEach((f) => expect(f.close).toHaveBeenCalledTimes(1));
    p.close();
    bitmaps.forEach((b) => expect(b.close).toHaveBeenCalledTimes(1));
  });

  it("after skipping pictures while paused, decoding starts again at a key frame", async () => {
    const p = await player();
    const decoded: string[] = [];
    const fake = { state: "configured", decodeQueueSize: 0, decode: (c: { type: string }) => decoded.push(c.type), close: vi.fn() };
    vi.stubGlobal("EncodedVideoChunk", class {
      type: string;
      constructor(o: { type: string }) {
        this.type = o.type;
      }
    });
    const inner = p as unknown as { decoder: unknown; config: unknown; needKey: boolean; aheadLimit: number; onFrame: (key: boolean, ts: number, data: Uint8Array) => void };
    inner.decoder = fake;
    inner.config = { codec: "h264" };
    inner.needKey = false;
    p.hold(true);
    inner.aheadLimit = 2;
    fake.decodeQueueSize = 2; // the kept pictures fill what is allowed
    inner.onFrame(false, 1000, new Uint8Array(1));
    expect(decoded).toEqual([]);
    fake.decodeQueueSize = 0; // room again (Next frame pressed)
    inner.onFrame(false, 2000, new Uint8Array(1));
    expect(decoded, "a delta frame after a gap is not decoded").toEqual([]);
    inner.onFrame(true, 3000, new Uint8Array(1));
    expect(decoded).toEqual(["key"]);
    p.close();
  });

  it("a copy that finishes after Play is discarded", async () => {
    const p = await player();
    p.hold(true);
    (p as unknown as Internals).render(frame(0));
    p.hold(false);
    await settle();
    expect(bitmaps[0].close).toHaveBeenCalledTimes(1);
    expect(p.step(1)).toBe(false);
    p.close();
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
