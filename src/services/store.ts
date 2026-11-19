// Application state. Video frames never pass through this store.

import { create } from "zustand";
import { api, errorMessage, isApiError, setSessionLostHandler, setToken, type AppStatus, type SessionInfo } from "./api";

export type PageId =
  | "dashboard"
  | "live"
  | "tour"
  | "devices"
  | "playback"
  | "recordings"
  | "events"
  | "ptz"
  | "storage"
  | "users"
  | "logs"
  | "settings";

/** Sections of the Settings page. Recording and storage live here, as in SmartPSS. */
export type SettingsSection = "general" | "display" | "schedule" | "files" | "storage" | "network" | "backup" | "audit" | "diagnostics" | "about";

export type Phase = "loading" | "setup" | "login" | "ready" | "locked" | "fatal";

export interface Toast {
  id: number;
  kind: "info" | "success" | "error" | "warning";
  text: string;
  /** Optional action shown on the snackbar, e.g. "Open" or "Retry". */
  action?: { label: string; run: () => void };
  /** Milliseconds before it disappears by itself; 0 = stays until dismissed. */
  ttl: number;
}

interface State {
  phase: Phase;
  fatal: string;
  status: AppStatus | null;
  /** Device to open when Devices shows (a recorder chosen in search). */
  focusDevice: number | null;
  /** Critical alerts that arrived while the session was locked. */
  alertsWhileLocked: number;
  session: SessionInfo | null;
  page: PageId;
  toasts: Toast[];
  settings: Record<string, string>;
  /** Channel preselected when jumping to another page (e.g. PTZ). */
  focusChannel: number | null;
  /** With focusChannel on Playback: start playing at this time (Instant playback). */
  focusTime: number | null;
  /** Section shown when Settings opens (e.g. "storage"). */
  settingsSection: SettingsSection | null;

  boot: () => Promise<void>;
  signedIn: (session: SessionInfo) => Promise<void>;
  signOut: () => Promise<void>;
  lock: () => Promise<void>;
  unlocked: (session: SessionInfo) => void;
  go: (page: PageId, focusChannel?: number | null) => void;
  openSettings: (section: SettingsSection) => void;
  openDevice: (id: number) => void;
  /** `sticky` keeps the snackbar until the operator dismisses it (critical alerts). */
  toast: (kind: Toast["kind"], text: string, action?: Toast["action"], opts?: { sticky?: boolean }) => number;
  dismissToast: (id: number) => void;
  loadSettings: () => Promise<void>;
  can: (permission: string) => boolean;
}

let toastId = 1;

/** Work to finish before signing out (e.g. a pending preference save). */
const beforeSignOut: Array<() => Promise<unknown>> = [];
export function onBeforeSignOut(fn: () => Promise<unknown>) {
  beforeSignOut.push(fn);
}

export const useApp = create<State>((set, get) => ({
  phase: "loading",
  fatal: "",
  status: null,
  session: null,
  page: "dashboard",
  toasts: [],
  settings: {},
  focusChannel: null,
  focusTime: null,
  settingsSection: null,
  focusDevice: null,
  alertsWhileLocked: 0,

  boot: async () => {
    try {
      const status = await api.appStatus();
      if (!status.needs_setup && status.allow_auto_login) {
        // "Sign in automatically" was ticked on this computer earlier.
        const session = await api.autoLogin().catch(() => null);
        if (session) {
          set({ status });
          await get().signedIn(session);
          return;
        }
      }
      set({ status, phase: status.needs_setup ? "setup" : "login" });
    } catch (e) {
      set({ phase: "fatal", fatal: errorMessage(e) });
    }
  },

  signedIn: async (session) => {
    setToken(session.token);
    set({ session, phase: "ready", page: session.permissions.includes("live.view") ? "live" : "dashboard" });
    await get().loadSettings();
  },

  signOut: async () => {
    await Promise.all(beforeSignOut.map((fn) => fn().catch(() => undefined)));
    try {
      await api.logout();
    } catch {
      // The session may already be gone; signing out locally is still right.
    }
    setToken("");
    set({ session: null, phase: "login", toasts: [] });
  },

  lock: async () => {
    try {
      await api.lock();
    } catch {
      // handled by the session-lost handler
    }
    set({ phase: "locked", alertsWhileLocked: 0 });
  },

  unlocked: (session) => set({ session, phase: "ready", alertsWhileLocked: 0 }),

  // Recordings and Storage are sections of Settings; their old page ids
  // still work and open the matching section.
  go: (page, focusChannel = null) =>
    page === "recordings"
      ? set({ page: "settings", settingsSection: "schedule", focusChannel })
      : page === "storage"
        ? set({ page: "settings", settingsSection: "storage", focusChannel })
        : set({ page, focusChannel }),
  openSettings: (section) => set({ page: "settings", settingsSection: section }),
  openDevice: (id) => set({ page: "devices", focusDevice: id }),

  // Timers live in the snackbar list, which pauses them on hover and focus
  // (FE-10). At most five are kept; sticky ones are dropped last. The same
  // message again replaces the one showing (and restarts its time) instead of
  // stacking: five "No more frames here" were shown at once. Returns the id.
  toast: (kind, text, action, opts) => {
    const id = toastId++;
    const ttl = opts?.sticky ? 0 : kind === "error" || action ? 9000 : 5000;
    set((s) => {
      const next = [...s.toasts.filter((t) => !(t.kind === kind && t.text === text)), { id, kind, text, action, ttl }];
      while (next.length > 5) {
        const drop = next.findIndex((t) => t.ttl !== 0);
        next.splice(drop === -1 ? 0 : drop, 1);
      }
      return { toasts: next };
    });
    return id;
  },

  dismissToast: (id) => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })),

  loadSettings: async () => {
    try {
      const view = await api.getSettings();
      set({ settings: view.values });
      document.documentElement.dataset.theme = view.values["ui.theme"] === "light" ? "light" : "dark";
    } catch {
      // Defaults apply.
    }
  },

  can: (permission) => {
    const s = get().session;
    return !!s && (s.is_admin || s.permissions.includes(permission));
  },
}));

// When the backend reports that the session is gone or locked, reflect it
// immediately regardless of which call discovered it.
setSessionLostHandler((code) => {
  const { phase, session } = useApp.getState();
  if (code === "password_change_required") {
    // Everything else is refused until the password is changed: show the
    // forced dialog (Shell makes it the only usable thing).
    if (session && !session.must_change_password) useApp.setState({ session: { ...session, must_change_password: true } });
    return;
  }
  if (code === "locked") {
    if (phase === "ready") useApp.setState({ phase: "locked", alertsWhileLocked: 0 });
  } else if (phase === "ready" || phase === "locked") {
    setToken("");
    useApp.setState({ session: null, phase: "login" });
  }
});

/** Runs an action and shows its error as a toast. Returns undefined on failure. */
export async function attempt<T>(action: () => Promise<T>, success?: string): Promise<T | undefined> {
  try {
    const result = await action();
    if (success) useApp.getState().toast("success", success);
    return result;
  } catch (e) {
    // The forced password dialog already explains this one.
    if (!(isApiError(e) && e.code === "password_change_required")) useApp.getState().toast("error", errorMessage(e));
    return undefined;
  }
}
