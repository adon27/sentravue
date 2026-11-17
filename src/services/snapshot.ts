// Saves a snapshot in the snapshot folder (Settings > General > Files) and
// says where it went.

import { api, errorMessage } from "./api";
import { useApp } from "./store";

export async function saveSnapshot(name: string, blob: Blob): Promise<void> {
  const { toast } = useApp.getState();
  try {
    const path = await api.saveSnapshot(name, blob);
    toast("success", `Snapshot saved: ${path}`);
  } catch (e) {
    toast("error", `Snapshot not saved: ${errorMessage(e)}`);
  }
}
