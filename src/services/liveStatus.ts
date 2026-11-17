// Live online / offline status pushed by the backend (Tauri event
// "vms://status"): recorders from the device supervisor, cameras from stream
// state while they stream or record. Pages update from it at once; nothing
// polls for it.

import { listen } from "@tauri-apps/api/event";
import { useEffect, useRef } from "react";
import type { Device } from "./api";
import { useApp } from "./store";

/** Pushes reach the window whatever the state; act on them only while signed in and unlocked. */
export function acceptingPushes(): boolean {
  const { phase, session } = useApp.getState();
  return phase === "ready" && !!session && !session.locked;
}

export interface StatusChange {
  kind: "device" | "channel";
  id: number;
  device_id: number;
  status: "online" | "offline" | "auth_failed" | "error" | "unknown";
  /** The reason in words; empty when online. */
  detail: string;
  /** When it changed (ISO time). */
  at: string;
}

/** Calls `onChange` for every status change while mounted. */
export function useStatusChanges(onChange: (c: StatusChange) => void) {
  const ref = useRef(onChange);
  ref.current = onChange;
  useEffect(() => {
    const unlisten = listen<StatusChange>("vms://status", (e) => {
      if (acceptingPushes()) ref.current(e.payload);
    });
    return () => void unlisten.then((f) => f());
  }, []);
}

const STATUS_WORDS: Record<string, string> = { online: "online", offline: "offline", auth_failed: "refusing the password", error: "in error", unknown: "not checked" };

/** "NVR Block A went offline at 10:42: no answer." — for a status line. */
export function statusChangeText(c: StatusChange, name?: string): string {
  const who = name ?? (c.kind === "device" ? `Recorder ${c.id}` : `Camera ${c.id}`);
  const t = new Date(c.at);
  const when = isNaN(t.getTime()) ? "" : ` at ${t.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}`;
  const verb = c.status === "online" ? "came online" : `is ${STATUS_WORDS[c.status] ?? c.status}`;
  return `Last change: ${who} ${verb}${when}${c.detail && c.status !== "online" ? ` — ${c.detail}` : ""}.`;
}

/** The device list with one change applied. Exported for tests. */
export function applyDeviceStatus(devices: Device[], c: StatusChange): Device[] {
  if (c.kind !== "device") return devices;
  return devices.map((d) => (d.id === c.id ? { ...d, status: c.status, status_detail: c.detail, last_seen_at: c.status === "online" ? c.at : d.last_seen_at } : d));
}
