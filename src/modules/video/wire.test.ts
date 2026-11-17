import { describe, expect, it } from "vitest";
import { parseMessage, parseState } from "./wire";

function configMessage(codec: number, codecString: string, w: number, h: number, extra: number[]): ArrayBuffer {
  const cs = new TextEncoder().encode(codecString);
  const buf = new ArrayBuffer(16 + cs.length + extra.length);
  const view = new DataView(buf);
  view.setUint8(0, 1);
  view.setUint8(1, codec);
  view.setUint16(2, cs.length, true);
  view.setUint32(4, w, true);
  view.setUint32(8, h, true);
  view.setUint32(12, extra.length, true);
  new Uint8Array(buf).set(cs, 16);
  new Uint8Array(buf).set(extra, 16 + cs.length);
  return buf;
}

function frameMessage(key: boolean, pts: bigint, payload: number[]): ArrayBuffer {
  const buf = new ArrayBuffer(16 + payload.length);
  const view = new DataView(buf);
  view.setUint8(0, 2);
  view.setUint8(1, key ? 1 : 0);
  view.setBigInt64(8, pts, true);
  new Uint8Array(buf).set(payload, 16);
  return buf;
}

describe("wire format", () => {
  it("parses a config message", () => {
    const m = parseMessage(configMessage(1, "avc1.4D401F", 1920, 1080, [1, 2, 3]));
    expect(m).toEqual({
      kind: "config",
      codec: "h264",
      codecString: "avc1.4D401F",
      width: 1920,
      height: 1080,
      extraData: new Uint8Array([1, 2, 3]),
    });
  });

  it("parses a frame message", () => {
    const m = parseMessage(frameMessage(true, 1234567n, [9, 8, 7]));
    expect(m?.kind).toBe("frame");
    if (m?.kind !== "frame") return;
    expect(m.key).toBe(true);
    expect(m.timestamp).toBe(1234567);
    expect(Array.from(m.payload)).toEqual([9, 8, 7]);
  });

  it("rejects malformed input", () => {
    expect(parseMessage(new ArrayBuffer(0))).toBeNull();
    expect(parseMessage(new Uint8Array([2, 0, 0]).buffer)).toBeNull();
    expect(parseMessage(new Uint8Array([7, 0, 0, 0]).buffer)).toBeNull();
    // Declared lengths that do not match the actual size.
    const bad = configMessage(1, "avc1", 1, 1, [1]);
    new DataView(bad).setUint32(12, 999, true);
    expect(parseMessage(bad)).toBeNull();
    // Unknown codec id.
    expect(parseMessage(configMessage(9, "x", 1, 1, []))).toBeNull();
  });

  it("parses state messages", () => {
    expect(parseState('{"type":"state","state":"live","message":""}')).toEqual({
      type: "state",
      state: "live",
      message: "",
    });
    expect(parseState("not json")).toBeNull();
    expect(parseState('{"type":"other"}')).toBeNull();
  });
});
