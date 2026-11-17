// Saves a snapshot in the snapshot folder (Settings > General > Files) and
// says where it went.

import { api, errorMessage } from "./api";
import { safeFileName } from "./format";
import { useApp } from "./store";

const pad = (n: number) => String(n).padStart(2, "0");

/** "Gate_2026-11-17T09-30-05.jpg": camera and the picture's local time, as clip names. */
export function snapshotName(camera: string, ms: number): string {
  const d = new Date(ms);
  const stamp = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}-${pad(d.getMinutes())}-${pad(d.getSeconds())}`;
  return `${safeFileName(camera || "camera")}_${stamp}.jpg`;
}

export async function saveSnapshot(name: string, blob: Blob): Promise<void> {
  const { toast } = useApp.getState();
  try {
    const path = await api.saveSnapshot(name, blob);
    toast("success", `Snapshot saved: ${path}`);
  } catch (e) {
    toast("error", `Snapshot not saved: ${errorMessage(e)}`);
  }
}
