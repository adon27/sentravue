// Media-plane wire format, mirroring src-tauri/src/stream/types.rs.

export const MSG_CONFIG = 1;
export const MSG_FRAME = 2;
export const FRAME_FLAG_KEY = 1;
export const FRAME_HEADER_LEN = 16;

export type CodecId = "h264" | "h265" | "jpeg";

export interface ConfigMessage {
  kind: "config";
  codec: CodecId;
  codecString: string;
  width: number;
  height: number;
  extraData: Uint8Array;
}

export interface FrameMessage {
  kind: "frame";
  key: boolean;
  /** Presentation time in microseconds. */
  timestamp: number;
  payload: Uint8Array;
}

const CODECS: Record<number, CodecId> = { 1: "h264", 2: "h265", 3: "jpeg" };

/** Parses one binary message. Returns null for malformed or unknown data. */
export function parseMessage(buffer: ArrayBuffer): ConfigMessage | FrameMessage | null {
  const bytes = new Uint8Array(buffer);
  if (bytes.length < 1) return null;
  const view = new DataView(buffer);
  if (bytes[0] === MSG_FRAME) {
    if (bytes.length < FRAME_HEADER_LEN) return null;
    return {
      kind: "frame",
      key: (bytes[1] & FRAME_FLAG_KEY) !== 0,
      timestamp: Number(view.getBigInt64(8, true)),
      payload: bytes.subarray(FRAME_HEADER_LEN),
    };
  }
  if (bytes[0] === MSG_CONFIG) {
    if (bytes.length < 16) return null;
    const codec = CODECS[bytes[1]];
    const codecLen = view.getUint16(2, true);
    const width = view.getUint32(4, true);
    const height = view.getUint32(8, true);
    const extraLen = view.getUint32(12, true);
    if (!codec || 16 + codecLen + extraLen !== bytes.length) return null;
    return {
      kind: "config",
      codec,
      codecString: new TextDecoder().decode(bytes.subarray(16, 16 + codecLen)),
      width,
      height,
      extraData: bytes.slice(16 + codecLen),
    };
  }
  return null;
}

export interface StateMessage {
  type: "state";
  state: string;
  message: string;
  /** Machine-readable reason, e.g. "session_ended" when the session ended or locked. */
  code?: string;
}

export function parseState(text: string): StateMessage | null {
  try {
    const v = JSON.parse(text);
    if (v && v.type === "state" && typeof v.state === "string") {
      return { type: "state", state: v.state, message: typeof v.message === "string" ? v.message : "", ...(typeof v.code === "string" ? { code: v.code } : {}) };
    }
  } catch {
    // not JSON
  }
  return null;
}
