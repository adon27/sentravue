// Application frame: top bar, navigation, global search, notifications and
// idle locking. Modules without a backend are listed but marked unavailable;
// they are never shown with made-up content.

import { listen } from "@tauri-apps/api/event";
import {
  Bell,
  BellRing,
  ChartLine,
  CircleHelp,
  CirclePlay,
  Cctv,
  FileBarChart,
  HardDriveDownload,
  House,
  KeyRound,
  LayoutGrid,
  Lock,
  LogOut,
  MapPin,
  Move,
  PanelLeftClose,
  PanelLeftOpen,
  Route,
  ScrollText,
  Search,
  Server,
  Settings as SettingsIcon,
  UserCog,
  UsersRound,
  X,
} from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, type EventCounts, type VmsEvent } from "../services/api";
import { eventKindLabel, formatRelative } from "../services/format";
import { attempt, useApp, type PageId, type Toast } from "../services/store";
import { ChangePasswordDialog } from "../pages/Auth";
import { DashboardPage } from "../pages/Dashboard";
import { DevicesPage } from "../pages/Devices";
import { EventsPage } from "../pages/Events";
import { LiveViewPage } from "../pages/LiveView";
import { ToursPage } from "../pages/Tours";
import { LogsPage } from "../pages/Logs";
import { PlaybackPage } from "../pages/Playback";
import { PtzPage } from "../pages/Ptz";
import { SettingsPage } from "../pages/Settings";
import { UsersPage } from "../pages/Users";
import { CommandPalette } from "./CommandPalette";
import { DecoderBanner } from "./DecoderBanner";
import { PageErrorBoundary } from "./ErrorBoundary";
import { Logo } from "./Logo";
import { Button, cx, EmptyState, IconButton, MenuButton, Spinner, Status, UnavailableBadge } from "./ui";
import { acceptingPushes } from "../services/liveStatus";

// ---- navigation model --------------------------------------------------------

interface NavPage {
  kind: "page";
  id: PageId;
  label: string;
  icon: ReactNode;
  /** Any one of these permissions makes the page available. */
  permissions: string[];
  /** All of these are needed as well (the page reads data behind them). */
  alsoRequires?: string[];
}

interface NavUnavailable {
  kind: "unavailable";
  key: string;
  label: string;
  icon: ReactNode;
  reason: string;
}

type NavEntry = NavPage | NavUnavailable;

const ICON = 18;

/** Sidebar sections, in order. Exported for tests. */
export const NAV_SECTIONS: Array<{ title: string; items: NavEntry[] }> = [
  {
    title: "Workspace",
    items: [
      { kind: "page", id: "dashboard", label: "Home", icon: <House size={ICON} />, permissions: [] },
      { kind: "page", id: "live", label: "Live View", icon: <Cctv size={ICON} />, permissions: ["live.view"] },
      { kind: "page", id: "playback", label: "Playback", icon: <CirclePlay size={ICON} />, permissions: ["playback.view"] },
      { kind: "page", id: "ptz", label: "PTZ", icon: <Move size={ICON} />, permissions: ["ptz.control"], alsoRequires: ["live.view"] },
      { kind: "unavailable", key: "video-wall", label: "Video Wall", icon: <LayoutGrid size={ICON} />, reason: "Showing views on other screens is planned; it is not available yet." },
      { kind: "page", id: "events", label: "Events & Alerts", icon: <BellRing size={ICON} />, permissions: ["events.view"] },
      { kind: "page", id: "devices", label: "Devices", icon: <Server size={ICON} />, permissions: ["devices.view"] },
      { kind: "unavailable", key: "people", label: "People Counting", icon: <UsersRound size={ICON} />, reason: "Needs camera analytics support; not available yet." },
      { kind: "unavailable", key: "heatmap", label: "Heat Map", icon: <MapPin size={ICON} />, reason: "Needs camera analytics support; not available yet." },
      { kind: "page", id: "tour", label: "Tour & Task", icon: <Route size={ICON} />, permissions: ["layouts.shared"], alsoRequires: ["live.view"] },
      { kind: "unavailable", key: "pcnvr", label: "PC NVR", icon: <HardDriveDownload size={ICON} />, reason: "Serving recordings to other clients is not available yet. Local recording is under Recordings." },
    ],
  },
  {
    title: "Administration",
    items: [
      { kind: "page", id: "users", label: "Users", icon: <UserCog size={ICON} />, permissions: ["users.manage"] },
      { kind: "page", id: "logs", label: "Logs", icon: <ScrollText size={ICON} />, permissions: ["audit.view"] },
      // Recordings and Storage are sections of Settings, as in SmartPSS.
      { kind: "unavailable", key: "reports", label: "Reports", icon: <FileBarChart size={ICON} />, reason: "Reports are not available yet." },
      { kind: "unavailable", key: "analytics", label: "Analytics", icon: <ChartLine size={ICON} />, reason: "Analytics are not available yet." },
    ],
  },
];

const SETTINGS_ENTRY: NavPage = { kind: "page", id: "settings", label: "Settings", icon: <SettingsIcon size={ICON} />, permissions: [] };

/** Permissions that make a user more than an operator (Home and Settings are shown). */
const ADMIN_PERMISSIONS = ["devices.view", "devices.manage", "discovery.run", "recording.manage", "storage.manage", "users.manage", "settings.manage", "audit.view", "backup.manage"];

/**
 * A restricted user (for example "live view only, these cameras") has none
 * of the administrative permissions; they see only their own modules, not
 * Home or Settings.
 */
export function isRestricted(can: (p: string) => boolean): boolean {
  return !ADMIN_PERMISSIONS.some(can);
}

/** Pages the user may open, in navigation order. */
export function allowedPages(can: (p: string) => boolean): NavPage[] {
  const pages = NAV_SECTIONS.flatMap((s) => s.items).filter((i): i is NavPage => i.kind === "page");
  const restricted = isRestricted(can);
  return [...pages, SETTINGS_ENTRY].filter((n) => (n.permissions.length === 0 ? !restricted : n.permissions.some(can)) && (n.alsoRequires ?? []).every(can));
}

// ---- idle lock ---------------------------------------------------------------

/**
 * Idle time does not count while a guard watches video: Live View or a Tour
 * on screen in a visible window. Exported for tests.
 */
export function idleCounts(page: PageId, windowVisible: boolean): boolean {
  return !(windowVisible && (page === "live" || page === "tour"));
}

/** Idle-lock limit in seconds: the live setting if loaded, else the one given at sign-in. Exported for tests. */
export function idleLimitSeconds(settings: Record<string, string>, signInSeconds: number): number {
  const raw = settings["session.idle_lock_minutes"];
  const minutes = Number(raw);
  return raw !== undefined && raw.trim() !== "" && Number.isFinite(minutes) && minutes >= 0 ? minutes * 60 : signInSeconds;
}

/** How often the backend is told the user is still there while video is watched. */
const KEEP_ALIVE_MS = 60_000;
/** Least time between refreshes caused by pushed events. */
const PUSH_REFRESH_MS = 2_000;

// ---- small pieces ------------------------------------------------------------

/** One audio context for every alert tone: a new one per alert piles up when they start suspended (no user gesture yet) and never end. */
let alertAudio: AudioContext | null = null;

function playAlert() {
  try {
    alertAudio ??= new AudioContext();
    const ctx = alertAudio;
    if (ctx.state !== "running") {
      // Not allowed to play yet (no click in the window so far): ask, and
      // skip this tone rather than queue it, or queued tones would all sound
      // together, loudly, when audio starts.
      void ctx.resume().catch(() => undefined);
      return;
    }
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.frequency.value = 880;
    gain.gain.setValueAtTime(0.0001, ctx.currentTime);
    gain.gain.exponentialRampToValueAtTime(0.15, ctx.currentTime + 0.02);
    gain.gain.exponentialRampToValueAtTime(0.0001, ctx.currentTime + 0.35);
    osc.connect(gain).connect(ctx.destination);
    osc.start();
    osc.stop(ctx.currentTime + 0.36);
    osc.onended = () => {
      osc.disconnect();
      gain.disconnect();
    };
  } catch {
    // Audio is optional.
  }
}

function readCollapsed(): boolean {
  try {
    return window.localStorage.getItem("culvms.sidebar") === "collapsed";
  } catch {
    return false;
  }
}

function writeCollapsed(v: boolean) {
  try {
    window.localStorage.setItem("culvms.sidebar", v ? "collapsed" : "open");
  } catch {
    // A per-computer convenience only.
  }
}

/**
 * Snackbars: bottom right, newest last. Each disappears after its time
 * unless the mouse or keyboard focus is on it (the timer then starts again
 * when it leaves); sticky ones (critical alerts) stay until dismissed.
 */
function Snackbar({ t, onDismiss }: { t: Toast; onDismiss: () => void }) {
  const tone = { info: "info", success: "complete", error: "error", warning: "warning" } as const;
  const [held, setHeld] = useState(false);
  const dismissRef = useRef(onDismiss);
  dismissRef.current = onDismiss;
  useEffect(() => {
    if (t.ttl === 0 || held) return;
    const timer = window.setTimeout(() => dismissRef.current(), t.ttl);
    return () => window.clearTimeout(timer);
  }, [t.ttl, held]);
  return (
    <div
      className={cx("rise pointer-events-auto flex items-start gap-3 rounded-[10px] border bg-c-highest py-2.5 pl-3.5 pr-2 text-[13px]", t.ttl === 0 ? "border-crit/60" : "border-line-strong")}
      style={{ boxShadow: "var(--shadow)" }}
      onMouseEnter={() => setHeld(true)}
      onMouseLeave={() => setHeld(false)}
      onFocus={() => setHeld(true)}
      onBlur={(e) => !e.currentTarget.contains(e.relatedTarget as Node | null) && setHeld(false)}
    >
      <span className="mt-[3px]">
        <Status status={tone[t.kind]} label="" />
      </span>
      <span data-selectable className="min-w-0 flex-1 text-fg">
        <span className="sr-only">{t.kind === "error" ? "Error: " : t.kind === "warning" ? "Warning: " : ""}</span>
        {t.text}
      </span>
      {t.action && (
        <Button
          variant="text"
          size="sm"
          onClick={() => {
            onDismiss();
            t.action?.run();
          }}
        >
          {t.action.label}
        </Button>
      )}
      <IconButton label="Dismiss" onClick={onDismiss}>
        <X size={14} />
      </IconButton>
    </div>
  );
}

/**
 * Where toasts appear. Dialogs and drawers keep their main button at the
 * bottom right, where toasts normally are, and drawers keep their close button
 * at the top right; while one is open, toasts move to the bottom left so a
 * quick click never lands on a toast
 * instead (D-05: Save of the schedule dialog was covered by "Exported to …").
 * Exported for tests.
 */
export function snackbarPosition(dialogOpen: boolean): string {
  return dialogOpen ? "bottom-4 left-4" : "bottom-4 right-4";
}

/** True while any dialog or drawer is in the page. */
function useDialogOpen(): boolean {
  const [open, setOpen] = useState(() => typeof document !== "undefined" && !!document.querySelector('[role="dialog"]'));
  useEffect(() => {
    const check = () => setOpen(!!document.querySelector('[role="dialog"]'));
    check();
    // Dialogs are added and removed as elements; text changes do not matter.
    const mo = new MutationObserver(check);
    mo.observe(document.body, { childList: true, subtree: true });
    return () => mo.disconnect();
  }, []);
  return open;
}

/**
 * Distance from the bottom of the window that keeps toasts clear of a bottom
 * control bar (an element marked `data-snackbar-above`, such as the Live View
 * and Playback toolbars), or null when there is none. Without it a toast with
 * Undo, which waits while the mouse is over it, covered the grid buttons (D-14).
 * Exported for tests.
 */
export function bottomBarOffset(doc: Document = document, viewHeight = window.innerHeight): number | null {
  const bar = doc.querySelector("[data-snackbar-above]");
  if (!bar) return null;
  const r = bar.getBoundingClientRect();
  if (r.width === 0 && r.height === 0) return null;
  return Math.max(0, Math.round(viewHeight - r.top)) + 16;
}

function useBottomBarOffset(): number | null {
  const [offset, setOffset] = useState<number | null>(null);
  useEffect(() => {
    let watched: Element | null = null;
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => check()) : null;
    const check = () => {
      setOffset(bottomBarOffset());
      const bar = document.querySelector("[data-snackbar-above]");
      if (bar !== watched) {
        if (watched) ro?.unobserve(watched);
        if (bar) ro?.observe(bar);
        watched = bar;
      }
    };
    check();
    // Bars come and go with pages and full screen; their height changes with wrapping.
    const mo = new MutationObserver(check);
    mo.observe(document.body, { childList: true, subtree: true });
    window.addEventListener("resize", check);
    return () => {
      mo.disconnect();
      ro?.disconnect();
      window.removeEventListener("resize", check);
    };
  }, []);
  return offset;
}

/** Exported for tests. */
export function Snackbars() {
  const toasts = useApp((s) => s.toasts);
  const dismiss = useApp((s) => s.dismissToast);
  const dialogOpen = useDialogOpen();
  const barOffset = useBottomBarOffset();
  return (
    <div
      className={cx("pointer-events-none fixed z-[70] flex w-[380px] flex-col gap-2", snackbarPosition(dialogOpen))}
      style={!dialogOpen && barOffset !== null ? { bottom: barOffset } : undefined}
      role="status"
      aria-live="polite"
    >
      {toasts.map((t) => (
        <Snackbar key={t.id} t={t} onDismiss={() => dismiss(t.id)} />
      ))}
    </div>
  );
}

/** Small anchored panel that closes on outside click or Escape. */
function Popover({ label, open, onClose, children, width = 360 }: { label: string; open: boolean; onClose: () => void; children: ReactNode; width?: number }) {
  const ref = useRef<HTMLDivElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!ref.current?.parentElement?.contains(e.target as Node)) closeRef.current();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && closeRef.current();
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);
  if (!open) return null;
  return (
    <div ref={ref} role="dialog" aria-label={label} style={{ width, boxShadow: "var(--shadow)" }} className="rise absolute right-0 top-full z-[60] mt-2 rounded-xl border border-line-strong bg-c-high p-3">
      {children}
    </div>
  );
}

function NotificationsButton({ counts, onChanged }: { counts: EventCounts | null; onChanged: () => void }) {
  const go = useApp((s) => s.go);
  const can = useApp((s) => s.can);
  const [open, setOpen] = useState(false);
  const [events, setEvents] = useState<VmsEvent[] | null>(null);
  const unack = counts?.unacknowledged ?? 0;

  useEffect(() => {
    if (!open) return;
    setEvents(null);
    api
      .listEvents({ unacknowledged_only: true, limit: 8 })
      .then(setEvents)
      .catch(() => setEvents([]));
  }, [open]);

  return (
    <div className="relative">
      <IconButton
        label={unack > 0 ? `Notifications: ${unack} unacknowledged` : "Notifications"}
        size="md"
        active={open}
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen((o) => !o)}
      >
        <Bell size={19} />
        {unack > 0 && (
          <span aria-hidden className={cx("tabular absolute right-0.5 top-0.5 flex h-4 min-w-4 items-center justify-center rounded-full px-1 text-[10px] font-semibold", counts && counts.unacknowledged_critical > 0 ? "bg-crit text-[#2b0609]" : "bg-warn text-[#2b1c03]")}>
            {unack > 99 ? "99+" : unack}
          </span>
        )}
      </IconButton>
      <Popover label="Notifications" open={open} onClose={() => setOpen(false)} width={380}>
        <div className="mb-2 flex items-center justify-between px-1">
          <h2 className="text-[15px] font-medium">Unacknowledged events</h2>
          <span className="text-xs text-muted">{counts ? `${counts.last_24h} in the last 24 h` : ""}</span>
        </div>
        {events === null ? (
          <Spinner />
        ) : events.length === 0 ? (
          <p className="px-1 py-4 text-center text-[13px] text-muted">Nothing waiting for acknowledgement.</p>
        ) : (
          <ul className="max-h-[50vh] overflow-auto">
            {events.map((e) => (
              <li key={e.id} className="flex items-start gap-2.5 border-b border-line px-1 py-2 last:border-0">
                <span className="mt-0.5">
                  <Status status={e.severity === "critical" ? "critical" : e.severity} label="" />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block text-[13px] text-fg">{e.message}</span>
                  <span className="block truncate text-[11px] text-faint">{[e.device_name, e.channel_name].filter(Boolean).join(" · ") || "System"}</span>
                </span>
                <span className="shrink-0 text-[11px] text-faint">{formatRelative(e.occurred_at)}</span>
                {can("events.acknowledge") && (
                  <Button
                    variant="text"
                    size="sm"
                    onClick={async () => {
                      if (await attempt(() => api.acknowledgeEvent(e.id))) {
                        setEvents((list) => list?.filter((x) => x.id !== e.id) ?? null);
                        onChanged();
                      }
                    }}
                  >
                    Acknowledge
                  </Button>
                )}
              </li>
            ))}
          </ul>
        )}
        <div className="mt-2 flex justify-end">
          <Button
            variant="tonal"
            size="sm"
            onClick={() => {
              setOpen(false);
              go("events");
            }}
          >
            View all events
          </Button>
        </div>
      </Popover>
    </div>
  );
}

const SHORTCUTS: Array<[string, string]> = [
  ["Ctrl+K", "Search cameras, recorders and pages"],
  ["Ctrl+L", "Lock the session"],
  ["1 – 7", "Live View: grid of 1, 4, 9, 16, 25, 36 or 64"],
  ["← → ↑ ↓", "Live View: move between tiles (when enlarged: previous / next camera)"],
  ["Enter", "Live View: enlarge / restore the selected tile"],
  ["Delete", "Live View: remove the camera from the tile (Undo in the message)"],
  ["F / F11", "Live View: full screen"],
  ["Shift+F10 / Menu key", "Live View: tile menu"],
  ["Enter on a recorder", "Live View: open all its cameras"],
  ["S", "Live View: snapshot of the selected camera"],
  ["I", "Live View: camera information overlay"],
  ["Esc", "Leave full screen, close a dialog or menu"],
  ["Space", "Playback: play / pause"],
  [", / .", "Playback: previous / next frame"],
  ["Shift+← / →", "Playback: back / forward 10 seconds"],
  ["← / →", "Playback timeline: back / forward 1 minute"],
];

function HelpButton() {
  const status = useApp((s) => s.status);
  const [open, setOpen] = useState(false);
  return (
    <div className="relative">
      <IconButton label="Help and keyboard shortcuts" size="md" active={open} aria-expanded={open} aria-haspopup="dialog" onClick={() => setOpen((o) => !o)}>
        <CircleHelp size={19} />
      </IconButton>
      <Popover label="Help" open={open} onClose={() => setOpen(false)} width={460}>
        <h2 className="mb-2 px-1 text-[15px] font-medium">Keyboard shortcuts</h2>
        <dl className="grid grid-cols-[150px_1fr] gap-x-3 gap-y-1.5 px-1 text-[13px]">
          {SHORTCUTS.map(([k, v]) => (
            <div key={k} className="contents">
              <dt>
                <kbd>{k}</kbd>
              </dt>
              <dd className="text-muted">{v}</dd>
            </div>
          ))}
        </dl>
        <p className="mt-3 border-t border-line px-1 pt-2 text-[11px] text-faint">
          {status ? `${status.product} ${status.version}` : "CUL VMS"}
        </p>
      </Popover>
    </div>
  );
}

function initials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return "?";
  return (parts.length === 1 ? parts[0].slice(0, 2) : parts[0][0] + parts[parts.length - 1][0]).toUpperCase();
}

// ---- top bar -----------------------------------------------------------------

function TopBar({ counts, onSearch, onPassword, refreshCounts }: { counts: EventCounts | null; onSearch: () => void; onPassword: () => void; refreshCounts: () => void }) {
  const session = useApp((s) => s.session)!;
  const go = useApp((s) => s.go);
  const lock = useApp((s) => s.lock);
  const signOut = useApp((s) => s.signOut);
  const can = useApp((s) => s.can);
  const name = session.display_name || session.username;
  return (
    <header className="flex h-16 shrink-0 items-center gap-4 border-b border-line bg-c-lowest px-4">
      <div className="flex w-[200px] shrink-0 items-center gap-2.5">
        <Logo size={36} />
        <div className="min-w-0 leading-tight">
          <div className="text-[17px] font-bold tracking-[0.2px]">CUL VMS</div>
          <div className="truncate text-[11px] text-muted">Video Management System</div>
        </div>
      </div>
      <div className="hidden shrink-0 border-l border-line pl-4 text-xs leading-snug text-muted lg:block">
        <div className="font-medium text-fg">the institution</div>
        <div>Video management</div>
      </div>
      <button
        type="button"
        onClick={onSearch}
        aria-keyshortcuts="Control+K"
        className="mx-auto flex h-10 w-full max-w-[560px] min-w-[180px] items-center gap-2.5 rounded-full border border-line bg-c px-4 text-[13px] text-faint hover:border-line-strong hover:text-muted"
      >
        <Search size={16} aria-hidden />
        <span className="flex-1 truncate text-left">Search cameras, devices, IP addresses…</span>
        <kbd>Ctrl K</kbd>
      </button>
      <div className="flex shrink-0 items-center gap-1">
        {can("events.view") && <NotificationsButton counts={counts} onChanged={refreshCounts} />}
        <HelpButton />
        {!isRestricted(can) && (
          <IconButton label="Settings" size="md" onClick={() => go("settings")}>
            <SettingsIcon size={19} />
          </IconButton>
        )}
        <IconButton label="Lock session (Ctrl+L)" size="md" onClick={() => void lock()}>
          <Lock size={18} />
        </IconButton>
        <MenuButton
          label={`Account: ${name}`}
          buttonClassName="ml-1.5 flex h-9 w-9 items-center justify-center rounded-full bg-accent-strong text-[13px] font-semibold text-accent-fg hover:bg-accent-hover"
          items={[
            { label: `${name} · ${session.role_name}`, onSelect: () => undefined, disabled: true },
            { label: "Change password", icon: <KeyRound size={15} />, onSelect: onPassword, separatorBefore: true },
            { label: "Lock session", icon: <Lock size={15} />, shortcut: "Ctrl+L", onSelect: () => void lock() },
            { label: "Sign out", icon: <LogOut size={15} />, onSelect: () => void signOut(), separatorBefore: true },
          ]}
        >
          <span aria-hidden>{initials(name)}</span>
          <span className="sr-only">Account: {name}</span>
        </MenuButton>
      </div>
    </header>
  );
}

// ---- sidebar -----------------------------------------------------------------

function Sidebar({ current, counts, collapsed, onToggle }: { current: PageId; counts: EventCounts | null; collapsed: boolean; onToggle: () => void }) {
  const go = useApp((s) => s.go);
  const can = useApp((s) => s.can);
  const restricted = isRestricted(can);
  const allowed = (n: NavPage) => (n.permissions.length === 0 ? !restricted : n.permissions.some(can)) && (n.alsoRequires ?? []).every(can);

  const pageItem = (n: NavPage) => {
    const on = current === n.id;
    const badge = n.id === "events" && counts && counts.unacknowledged > 0 ? counts.unacknowledged : 0;
    return (
      <li key={n.id}>
        <button
          type="button"
          onClick={() => go(n.id)}
          aria-current={on ? "page" : undefined}
          title={collapsed ? n.label : undefined}
          className={cx(
            "relative flex h-9 w-full items-center gap-3 rounded-full text-left text-[14px] transition-colors",
            collapsed ? "justify-center px-0" : "px-3.5",
            on ? "bg-pc font-medium text-on-pc" : "text-muted hover:bg-c hover:text-fg",
          )}
        >
          <span aria-hidden className={on ? "text-[var(--primary-text)]" : ""}>
            {n.icon}
          </span>
          {!collapsed && <span className="flex-1 truncate">{n.label}</span>}
          {badge > 0 && (
            <span
              className={cx(
                "tabular flex h-5 min-w-5 items-center justify-center rounded-full px-1.5 text-[11px] font-semibold",
                counts && counts.unacknowledged_critical > 0 ? "bg-crit text-[#2b0609]" : "bg-warn text-[#2b1c03]",
                collapsed && "absolute right-1 top-0.5 h-4 min-w-4 px-1 text-[10px]",
              )}
              aria-label={`${badge} unacknowledged events`}
            >
              {badge > 999 ? "999+" : badge}
            </span>
          )}
        </button>
      </li>
    );
  };

  const unavailableItem = (n: NavUnavailable) => (
    <li key={n.key}>
      <button
        type="button"
        aria-disabled="true"
        title={`${n.label}: ${n.reason}`}
        onClick={() => useApp.getState().toast("info", `${n.label}: ${n.reason}`)}
        className={cx("flex h-9 w-full cursor-default items-center gap-3 rounded-full text-left text-[14px] text-disabled", collapsed ? "justify-center px-0" : "px-3.5")}
      >
        <span aria-hidden>{n.icon}</span>
        {!collapsed && (
          <>
            <span className="flex-1 truncate">{n.label}</span>
            <UnavailableBadge />
          </>
        )}
        <span className="sr-only">(not available yet)</span>
      </button>
    </li>
  );

  return (
    <nav aria-label="Main" className={cx("flex shrink-0 flex-col border-r border-line bg-c-lowest transition-[width]", collapsed ? "w-[72px]" : "w-[244px]")}>
      <div className="flex-1 overflow-y-auto overflow-x-hidden px-2.5 py-2">
        {NAV_SECTIONS.map((section) => {
          // Modules not built yet ("Soon") are not listed; they appear once they exist.
          const items = section.items.filter((i) => i.kind !== "unavailable" && allowed(i));
          if (items.length === 0) return null;
          return (
            <div key={section.title} className="mb-1">
              {collapsed ? (
                <div className="mx-3 my-2 border-t border-line" aria-hidden />
              ) : (
                <h2 className="mx-3.5 mb-1 mt-1.5 text-[11px] font-medium tracking-[0.6px] text-faint uppercase">{section.title}</h2>
              )}
              <ul className="space-y-0.5">{items.map((i) => (i.kind === "page" ? pageItem(i) : unavailableItem(i)))}</ul>
            </div>
          );
        })}
      </div>
      <ul className="space-y-0.5 border-t border-line px-2.5 py-2">
        {!restricted && pageItem(SETTINGS_ENTRY)}
        <li>
          <button
            type="button"
            onClick={onToggle}
            aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
            title={collapsed ? "Expand sidebar" : "Collapse sidebar"}
            className={cx("flex h-9 w-full items-center gap-3 rounded-full text-left text-[14px] text-muted hover:bg-c hover:text-fg", collapsed ? "justify-center" : "px-3.5")}
          >
            {collapsed ? <PanelLeftOpen size={ICON} aria-hidden /> : <PanelLeftClose size={ICON} aria-hidden />}
            {!collapsed && <span>Collapse</span>}
          </button>
        </li>
      </ul>
    </nav>
  );
}

// ---- shell -------------------------------------------------------------------

export function Shell({ locked }: { locked: boolean }) {
  const session = useApp((s) => s.session);
  const page = useApp((s) => s.page);
  const can = useApp((s) => s.can);
  const lock = useApp((s) => s.lock);
  const toast = useApp((s) => s.toast);
  const soundOn = useApp((s) => s.settings["events.sound"] !== "false");
  const [counts, setCounts] = useState<EventCounts | null>(null);
  const [passwordOpen, setPasswordOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [collapsed, setCollapsed] = useState(readCollapsed);
  const [eventTick, setEventTick] = useState(0);
  const soundRef = useRef(soundOn);
  soundRef.current = soundOn;
  const canEvents = can("events.view");

  const refreshCounts = useRef(() => undefined as unknown);
  // Live event notifications from the backend.
  useEffect(() => {
    if (!canEvents) return;
    let disposed = false;
    const refresh = () => api.eventCounts().then((c) => !disposed && setCounts(c)).catch(() => undefined);
    refreshCounts.current = refresh;
    void refresh();
    // During an alarm storm (a recorder flapping, many cameras at once) the
    // counts and the open page refresh at most every 2 s, not per event.
    let pending: number | undefined;
    let lastPush = 0;
    const pushRefresh = () => {
      if (pending !== undefined) return;
      pending = window.setTimeout(() => {
        pending = undefined;
        lastPush = Date.now();
        void refresh();
        setEventTick((n) => n + 1);
      }, Math.max(0, lastPush + PUSH_REFRESH_MS - Date.now()));
    };
    const unlisten = listen<VmsEvent>("vms://event", (ev) => {
      // Counted for the lock screen ("N critical alerts while locked").
      if (ev.payload.severity === "critical" && useApp.getState().phase === "locked") useApp.setState((s) => ({ alertsWhileLocked: s.alertsWhileLocked + 1 }));
      if (!acceptingPushes()) return;
      pushRefresh();
      const e = ev.payload;
      if (e.severity === "critical") {
        // Critical alerts stay until dismissed (FE-10); the Events page keeps the record.
        // Recorder alarms already name the recorder in the message; lead with what happened.
        const text = e.source === "device" ? `${eventKindLabel(e.kind)}: ${e.message}` : `${e.device_name ?? e.channel_name ?? "System"}: ${e.message}`;
        toast("error", text, { label: "Events", run: () => useApp.getState().go("events") }, { sticky: true });
        if (soundRef.current) playAlert();
      }
    });
    const timer = window.setInterval(refresh, 30_000);
    return () => {
      disposed = true;
      window.clearInterval(timer);
      window.clearTimeout(pending);
      void unlisten.then((f) => f());
    };
  }, [canEvents, toast]);

  // Global shortcuts: Ctrl+K search, Ctrl+L lock.
  useEffect(() => {
    if (locked || session?.must_change_password) return;
    const onKey = (e: KeyboardEvent) => {
      if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey) return;
      const k = e.key.toLowerCase();
      if (k === "k") {
        e.preventDefault();
        setSearchOpen(true);
      } else if (k === "l") {
        e.preventDefault();
        void lock();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [locked, lock, session?.must_change_password]);

  // Counts are read again after unlocking (they are not read while locked).
  const wasLocked = useRef(locked);
  useEffect(() => {
    if (wasLocked.current && !locked) void refreshCounts.current();
    wasLocked.current = locked;
  }, [locked]);

  // Idle locking. The backend enforces the same limit; this makes the
  // lock screen appear without waiting for the next request. While Live
  // View or a Tour is on screen, idle time does not count, and the backend
  // is told every minute that the user is still there.
  const idleSeconds = useApp((s) => idleLimitSeconds(s.settings, s.session?.idle_lock_seconds ?? 0));
  const currentRef = useRef<PageId>(page);
  useEffect(() => {
    if (locked || idleSeconds <= 0) return;
    let last = Date.now();
    let lastKeepAlive = 0;
    const touch = () => (last = Date.now());
    const events = ["mousemove", "mousedown", "keydown", "wheel"] as const;
    events.forEach((e) => window.addEventListener(e, touch, { passive: true }));
    const timer = window.setInterval(() => {
      const now = Date.now();
      if (!idleCounts(currentRef.current, document.visibilityState === "visible")) {
        last = now;
        if (now - lastKeepAlive >= KEEP_ALIVE_MS) {
          lastKeepAlive = now;
          // Any signed-in request counts as activity for the backend.
          void api.getSettings().catch(() => undefined);
        }
        return;
      }
      if (now - last >= idleSeconds * 1000) void lock();
    }, 5000);
    return () => {
      events.forEach((e) => window.removeEventListener(e, touch));
      window.clearInterval(timer);
    };
  }, [locked, idleSeconds, lock]);

  if (!session) return null;
  const pages = allowedPages(can);
  const current: PageId = pages.some((n) => n.id === page) ? page : (pages[0]?.id ?? "dashboard");
  currentRef.current = current;

  // While the backend requires a new password, the dialog is the only thing
  // that can be used: the rest of the window is inert (audit FE-09 / backend).
  const forcedPassword = session.must_change_password && !locked;
  return (
    <>
    <div className="flex h-full flex-col" inert={forcedPassword} aria-hidden={forcedPassword || undefined}>
      <TopBar counts={counts} onSearch={() => setSearchOpen(true)} onPassword={() => setPasswordOpen(true)} refreshCounts={() => void refreshCounts.current()} />
      <DecoderBanner />
      <div className="flex min-h-0 flex-1">
        <Sidebar
          current={current}
          counts={counts}
          collapsed={collapsed}
          onToggle={() =>
            setCollapsed((c) => {
              writeCollapsed(!c);
              return !c;
            })
          }
        />
        <main className="flex min-w-0 flex-1 flex-col bg-bg">
          {/* Only the current page is mounted; leaving Live View releases
              its streams. While a new password is required, no page is
              mounted: the backend refuses its requests, and a page loaded
              then stayed broken after the change (D-07). */}
          {forcedPassword ? null : pages.length === 0 ? (
            <EmptyState title="No modules assigned – ask an administrator" />
          ) : (
          <PageErrorBoundary key={current} page={current}>
            {current === "dashboard" && <DashboardPage eventTick={eventTick} />}
            {current === "live" && <LiveViewPage paused={locked} />}
            {current === "tour" && <ToursPage />}
            {current === "devices" && <DevicesPage />}
            {current === "playback" && <PlaybackPage />}
            {current === "events" && <EventsPage eventTick={eventTick} />}
            {current === "ptz" && <PtzPage paused={locked} />}
            {current === "users" && <UsersPage />}
            {current === "logs" && <LogsPage />}
            {current === "settings" && <SettingsPage />}
          </PageErrorBoundary>
          )}
        </main>
      </div>

      <Snackbars />
      {searchOpen && !locked && !forcedPassword && <CommandPalette pages={pages.map((p) => ({ id: p.id, label: p.label, icon: p.icon }))} onClose={() => setSearchOpen(false)} />}
    </div>
    {(passwordOpen || session.must_change_password) && !locked && <ChangePasswordDialog forced={session.must_change_password} onClose={() => setPasswordOpen(false)} />}
    </>
  );
}
