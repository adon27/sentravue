// Plays one recorded fragmented-MP4 file in a <video> element through
// Media Source Extensions. Bytes come from the backend by recording id in
// bounded chunks; the page never sees a file path. Only a window around the
// playhead is kept in the decoder's buffer, so files of any size play.

import { api, MAX_RECORDING_CHUNK, type Recording, type RecordingIndex } from "../../services/api";
import { chunkRanges, fragmentAt, planBatch } from "./plan";

/** Seconds of video kept ready ahead of the playhead. */
const AHEAD = 20;
/** Seconds kept behind the playhead (for short backward steps). */
const BEHIND = 15;
/** Bytes fetched per append. */
const BATCH_BYTES = 8 * 1024 * 1024;

export class PlaybackError extends Error {}

export interface LoadedInfo {
  duration: number;
  fps: number;
}

export class RecordingPlayer {
  private ms: MediaSource | null = null;
  private sb: SourceBuffer | null = null;
  private url = "";
  private index: RecordingIndex | null = null;
  private next = 0;
  private generation = 0;
  private pumping = false;
  private ended = false;
  private rec: Recording | null = null;
  private readonly onTime = () => void this.pump();

  constructor(
    private readonly video: HTMLVideoElement,
    private readonly onError: (message: string) => void,
  ) {
    video.addEventListener("timeupdate", this.onTime);
    video.addEventListener("seeking", this.onTime);
  }

  get recording(): Recording | null {
    return this.rec;
  }

  /** Opens a recording and positions at `startAt` seconds. */
  async load(rec: Recording, startAt: number): Promise<LoadedInfo> {
    const gen = ++this.generation;
    this.teardownSource();
    this.rec = rec;
    const mime = `video/mp4; codecs="${rec.codec}"`;
    if (!("MediaSource" in window) || !MediaSource.isTypeSupported(mime)) {
      throw new PlaybackError(`This computer cannot decode ${rec.codec || "this video format"}. Install the matching Windows video extension.`);
    }
    const index = await api.recordingIndex(rec.id);
    if (gen !== this.generation) throw new PlaybackError("superseded");
    if (index.fragments.length === 0) throw new PlaybackError("This recording contains no complete video yet.");
    this.index = index;

    const ms = new MediaSource();
    this.ms = ms;
    this.url = URL.createObjectURL(ms);
    this.video.src = this.url;
    await new Promise<void>((resolve) => ms.addEventListener("sourceopen", () => resolve(), { once: true }));
    if (gen !== this.generation) throw new PlaybackError("superseded");
    ms.duration = index.duration;
    const sb = ms.addSourceBuffer(mime);
    this.sb = sb;
    await this.append(await this.read(0, index.init_size, gen), gen);

    const t = Math.max(0, Math.min(startAt, index.duration - 0.05));
    this.next = fragmentAt(index.fragments, t);
    this.ended = false;
    await this.pump();
    if (gen === this.generation) this.video.currentTime = t;
    const fps = index.duration > 0 ? index.samples / index.duration : 25;
    return { duration: index.duration, fps: Math.max(1, Math.min(120, fps)) };
  }

  /** Moves the playhead within the loaded file. */
  async seek(t: number): Promise<void> {
    const index = this.index;
    const sb = this.sb;
    if (!index || !sb) return;
    t = Math.max(0, Math.min(t, index.duration - 0.05));
    if (!this.isBuffered(t)) {
      // Drop what is buffered and refill from the fragment covering t.
      const gen = ++this.generation;
      await this.waitIdle(sb);
      if (gen !== this.generation) return;
      if (sb.buffered.length > 0) await this.remove(0, Number.MAX_VALUE, gen);
      this.next = fragmentAt(index.fragments, t);
      this.ended = false;
      this.pumping = false;
      this.video.currentTime = t;
      await this.pump();
      return;
    }
    this.video.currentTime = t;
  }

  destroy() {
    this.generation++;
    this.video.removeEventListener("timeupdate", this.onTime);
    this.video.removeEventListener("seeking", this.onTime);
    this.teardownSource();
  }

  // ---- internals -----------------------------------------------------------------

  private teardownSource() {
    this.video.pause();
    this.video.removeAttribute("src");
    this.video.load();
    if (this.url) URL.revokeObjectURL(this.url);
    this.url = "";
    this.ms = null;
    this.sb = null;
    this.index = null;
    this.pumping = false;
  }

  private isBuffered(t: number): boolean {
    const b = this.sb?.buffered;
    if (!b) return false;
    for (let i = 0; i < b.length; i++) if (b.start(i) <= t && t < b.end(i) - 0.1) return true;
    return false;
  }

  private bufferedAhead(): number {
    const b = this.sb?.buffered;
    const t = this.video.currentTime;
    if (!b) return 0;
    for (let i = 0; i < b.length; i++) if (b.start(i) <= t + 0.2 && t < b.end(i)) return b.end(i) - t;
    return 0;
  }

  /** Keeps the buffer filled ahead of the playhead and trimmed behind it. */
  private async pump(): Promise<void> {
    if (this.pumping || !this.index || !this.sb || !this.ms) return;
    const gen = this.generation;
    const index = this.index;
    this.pumping = true;
    try {
      while (gen === this.generation && this.next < index.fragments.length && this.bufferedAhead() < AHEAD) {
        const batch = planBatch(index.fragments, this.next, BATCH_BYTES);
        if (!batch) break;
        const data = await this.read(batch.offset, batch.length, gen);
        if (gen !== this.generation) return;
        await this.trimBehind(gen);
        try {
          await this.append(data, gen);
        } catch (e) {
          if (e instanceof DOMException && e.name === "QuotaExceededError") {
            // The decoder buffer is full: free everything behind the
            // playhead and try once more.
            await this.remove(0, Math.max(0, this.video.currentTime - 1), gen);
            await this.append(data, gen);
          } else throw e;
        }
        this.next = batch.to;
      }
      if (gen === this.generation && this.next >= index.fragments.length && !this.ended && this.ms?.readyState === "open" && !this.sb.updating) {
        this.ended = true;
        this.ms.endOfStream();
      }
    } catch (e) {
      if (gen === this.generation && !(e instanceof PlaybackError && e.message === "superseded")) {
        this.onError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (gen === this.generation) this.pumping = false;
    }
  }

  private async trimBehind(gen: number) {
    const b = this.sb?.buffered;
    const cut = this.video.currentTime - BEHIND;
    if (b && b.length > 0 && b.start(0) < cut - 5) await this.remove(0, cut, gen);
  }

  private async read(offset: number, length: number, gen: number): Promise<Uint8Array> {
    const out = new Uint8Array(length);
    let filled = 0;
    for (const [at, len] of chunkRanges(offset, length, MAX_RECORDING_CHUNK)) {
      const part = new Uint8Array(await api.readRecording(this.rec!.id, at, len));
      if (gen !== this.generation) throw new PlaybackError("superseded");
      if (part.length !== len) throw new PlaybackError("The recording file changed or was removed during playback.");
      out.set(part, filled);
      filled += part.length;
    }
    return out;
  }

  private waitIdle(sb: SourceBuffer): Promise<void> {
    if (!sb.updating) return Promise.resolve();
    return new Promise((resolve) => sb.addEventListener("updateend", () => resolve(), { once: true }));
  }

  private async append(data: Uint8Array, gen: number): Promise<void> {
    const sb = this.sb;
    if (!sb || gen !== this.generation) throw new PlaybackError("superseded");
    await this.waitIdle(sb);
    await new Promise<void>((resolve, reject) => {
      const done = () => {
        sb.removeEventListener("error", fail);
        resolve();
      };
      const fail = () => {
        sb.removeEventListener("updateend", done);
        reject(new PlaybackError("The video data could not be decoded. The file may be damaged; use Verify on the Recordings page."));
      };
      sb.addEventListener("updateend", done, { once: true });
      sb.addEventListener("error", fail, { once: true });
      sb.appendBuffer(data as BufferSource);
    });
  }

  private async remove(start: number, end: number, gen: number): Promise<void> {
    const sb = this.sb;
    if (!sb || gen !== this.generation || end <= start) return;
    await this.waitIdle(sb);
    await new Promise<void>((resolve) => {
      sb.addEventListener("updateend", () => resolve(), { once: true });
      sb.remove(start, end);
    });
  }
}
