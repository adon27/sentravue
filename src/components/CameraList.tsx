// Camera list shared by Live View, Playback and the View editor.
// Two ways to list cameras, both always available (owner's requirement):
//   By recorder: one row per NVR / DVR with its cameras, as in SmartPSS.
//   By place:    cameras grouped by their place (block, hostel, gate...),
//                falling back to the recorder's place when not placed.
// Search matches camera name, recorder name, recorder IP and place.

import { ChevronDown, ChevronRight, Server, Tag, Video } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { CameraTree, TreeChannel } from "../services/api";
import { cameraListPrefs, loadLivePrefs, patchLivePrefs, type CameraListPrefs, type RecorderLabel } from "../services/livePrefs";
import { ContextMenu, cx, MenuButton, SearchField, SegmentedControl, StatusDot, statusLabel, statusTone } from "./ui";
import { RenameCameraDialog } from "./RenameCamera";
import { useApp } from "../services/store";

export interface ListRow {
  channel: TreeChannel;
  recorderName: string;
  host: string;
  place: string;
}

interface Section {
  key: string;
  title: string;
  subtitle?: string;
  status?: string;
  icon: "recorder" | "place";
  rows: ListRow[];
  /** Shown under a recorder whose cameras have not been read yet. */
  note?: string;
}

/** Why a recorder has no cameras listed yet. Exported for tests. */
export function waitingNote(status: string, enabled: boolean): string {
  if (!enabled) return "Recorder disabled.";
  if (status === "auth_failed") return "Sign-in refused: check the user name and password in Devices.";
  if (status === "online") return "Reading its cameras…";
  return "Not reachable. Its cameras appear once it can be reached.";
}

function pathOf(tree: CameraTree): (id: number | null | undefined) => string {
  const byId = new Map(tree.groups.map((g) => [g.id, g]));
  return (id) => {
    const parts: string[] = [];
    let g = id == null ? undefined : byId.get(id);
    for (let guard = 0; g && guard < 32; guard++) {
      parts.unshift(g.name);
      g = g.parent_id === null ? undefined : byId.get(g.parent_id);
    }
    return parts.join(" › ");
  };
}

export function recorderTitle(name: string, host: string, label: RecorderLabel): { title: string; subtitle?: string } {
  if (!host) return { title: name };
  if (label === "ip") return { title: host };
  if (label === "name") return { title: name || host };
  // A recorder named after its IP (the import default) shows the IP once.
  return { title: name || host, subtitle: name && name !== host ? host : undefined };
}

/** Builds the sections shown for a mode and query. Exported for tests. */
export function buildSections(tree: CameraTree, hosts: Map<number, string>, mode: CameraListPrefs["mode"], label: RecorderLabel, query: string, only?: Set<number>): Section[] {
  const path = pathOf(tree);
  const devices = new Map(tree.devices.map((d) => [d.id, d]));
  const q = query.trim().toLowerCase();
  const rows: ListRow[] = [];
  for (const c of tree.channels) {
    if (only && !only.has(c.id)) continue;
    const d = devices.get(c.device_id);
    const row: ListRow = {
      channel: c,
      recorderName: d?.name ?? "",
      host: hosts.get(c.device_id) ?? "",
      place: path(c.group_id ?? d?.group_id ?? null),
    };
    if (q && ![c.name, row.recorderName, row.host, row.place].some((v) => v.toLowerCase().includes(q))) continue;
    rows.push(row);
  }
  const sections = new Map<string, Section>();
  for (const r of rows) {
    if (mode === "recorder") {
      const d = devices.get(r.channel.device_id);
      const key = `d${r.channel.device_id}`;
      if (!sections.has(key)) {
        const t = recorderTitle(r.recorderName, r.host, label);
        sections.set(key, { key, ...t, status: d ? (d.enabled ? d.status : "idle") : undefined, icon: "recorder", rows: [] });
      }
      sections.get(key)!.rows.push(r);
    } else {
      const key = `p${r.place}`;
      if (!sections.has(key)) sections.set(key, { key, title: r.place || "Not placed", icon: "place", rows: [] });
      sections.get(key)!.rows.push(r);
    }
  }
  // A recorder whose cameras have not been read yet (offline since it was
  // added, wrong password) is still listed, as SmartPSS lists offline devices.
  // Not when the list is restricted to given cameras (Playback).
  if (mode === "recorder" && !only) {
    const withCameras = new Set(tree.channels.map((c) => c.device_id));
    for (const d of tree.devices) {
      if (withCameras.has(d.id)) continue;
      const host = hosts.get(d.id) ?? "";
      if (q && ![d.name, host].some((v) => v.toLowerCase().includes(q))) continue;
      const key = `d${d.id}`;
      sections.set(key, { key, ...recorderTitle(d.name, host, label), status: d.enabled ? d.status : "idle", icon: "recorder", rows: [], note: waitingNote(d.status, d.enabled) });
    }
  }
  const out = [...sections.values()];
  for (const s of out) s.rows.sort((a, b) => a.recorderName.localeCompare(b.recorderName) || a.channel.channel_number - b.channel.channel_number);
  out.sort((a, b) => (a.title === "Not placed" ? 1 : b.title === "Not placed" ? -1 : 0) || a.title.localeCompare(b.title, undefined, { numeric: true }));
  return out;
}

/** Status dot with its status as a tooltip and for screen readers. */
function Dot({ status }: { status: string }) {
  const label = statusLabel(status);
  return (
    <span title={label} className="inline-flex shrink-0">
      <StatusDot tone={statusTone(status)} />
      <span className="sr-only">{label}</span>
    </span>
  );
}

export function CameraList({
  tree,
  hosts,
  only,
  variant,
  inUse,
  checked,
  onToggle,
  onActivate,
  onActivateMany,
  startCollapsed = false,
  emptyText = "No cameras are available to you.",
  dense,
  onRenamed,
}: {
  tree: CameraTree;
  /** Recorder IP addresses by device id, when the user may see them. */
  hosts: Map<number, string>;
  /** Restrict to these channel ids (e.g. cameras with recordings). */
  only?: Set<number>;
  /** "drag": rows can be dragged onto tiles and double-clicked; "check": rows have tick boxes. */
  variant: "drag" | "check";
  inUse?: Set<number>;
  checked?: Set<number>;
  onToggle?: (ids: number[], on: boolean) => void;
  onActivate?: (id: number) => void;
  /** "drag" variant: a whole recorder (or place) was double-clicked; its enabled cameras in order. */
  onActivateMany?: (ids: number[]) => void;
  /** Recorders start folded; the operator opens the ones needed (Playback, as in SmartPSS). */
  startCollapsed?: boolean;
  emptyText?: string;
  dense?: boolean;
  /** A camera was renamed (right-click > Rename): reload the list. */
  onRenamed?: () => void;
}) {
  const [prefs, setPrefs] = useState<CameraListPrefs>(cameraListPrefs(null));
  const [query, setQuery] = useState("");
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  // Right-click on a camera (SmartPSS): Rename, for users who manage devices.
  const canRename = useApp((s) => s.can)("devices.manage") && !!onRenamed;
  const [menu, setMenu] = useState<{ x: number; y: number; id: number; name: string; recorder: string } | null>(null);
  const [renaming, setRenaming] = useState<{ id: number; name: string; recorder: string } | null>(null);
  const cameraMenu = (e: React.MouseEvent, r: ListRow) => {
    if (!canRename) return;
    e.preventDefault();
    e.stopPropagation();
    setMenu({ x: e.clientX, y: e.clientY, id: r.channel.id, name: r.channel.name, recorder: r.recorderName || r.host });
  };
  /** The menu key or Shift+F10 opens the camera menu, as right-click does. */
  const cameraMenuKey = (e: React.KeyboardEvent<HTMLElement>, r: ListRow) => {
    if (!canRename || !(e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey))) return;
    e.preventDefault();
    e.stopPropagation();
    const box = e.currentTarget.getBoundingClientRect();
    setMenu({ x: box.left + 40, y: box.bottom, id: r.channel.id, name: r.channel.name, recorder: r.recorderName || r.host });
  };

  // A choice made before the stored preference arrives wins over it.
  const touched = useRef(false);
  useEffect(() => {
    let alive = true;
    loadLivePrefs()
      .then((d) => alive && !touched.current && setPrefs(cameraListPrefs(d)))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);
  const update = (p: Partial<CameraListPrefs>) => {
    touched.current = true;
    const next = { ...prefs, ...p };
    setPrefs(next);
    // Not saved if preferences could not be loaded (FE-02); the choice still applies here.
    void patchLivePrefs({ cameraList: next }).catch(() => undefined);
  };

  const sections = useMemo(() => buildSections(tree, hosts, prefs.mode, prefs.label, query, only), [tree, hosts, prefs, query, only]);
  const searching = query.trim() !== "";
  const toggle = (key: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (!next.delete(key)) next.add(key);
      return next;
    });

  const rowLabel = (r: ListRow): ReactNode =>
    prefs.mode === "place" ? (
      <>
        <span className="truncate">{r.channel.name}</span>
        <span className="truncate text-[12px] text-muted">{prefs.label === "ip" && r.host ? r.host : r.recorderName}</span>
      </>
    ) : (
      <span className="truncate">{r.channel.name}</span>
    );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="grid gap-2 px-3 pb-2">
        <div className="flex items-center gap-1.5">
          <SegmentedControl
            label="List cameras"
            size="sm"
            className="flex-1"
            value={prefs.mode}
            onChange={(mode) => update({ mode })}
            options={[
              { id: "place", label: "By place" },
              { id: "recorder", label: "By recorder" },
            ]}
          />
          <MenuButton
            label="Recorder names"
            icon={<Tag size={15} />}
            buttonClassName="flex h-8 w-8 shrink-0 items-center justify-center rounded-full text-muted hover:bg-c-high hover:text-fg"
            items={[
              { label: "Name and IP address", checked: prefs.label === "both", onSelect: () => update({ label: "both" }) },
              { label: "Name only", checked: prefs.label === "name", onSelect: () => update({ label: "name" }) },
              { label: "IP address only (as SmartPSS)", checked: prefs.label === "ip", onSelect: () => update({ label: "ip" }) },
            ]}
          />
        </div>
        <SearchField label="Search cameras" placeholder="Camera, recorder, IP or place" value={query} onChange={setQuery} />
      </div>
      <div className="min-h-0 flex-1 overflow-auto px-1.5 pb-2" role="tree" aria-label={prefs.mode === "place" ? "Cameras by place" : "Cameras by recorder"}>
        {sections.length === 0 && <div className="px-3 py-6 text-center text-xs text-muted">{searching ? "No cameras match the search." : emptyText}</div>}
        {sections.map((s) => {
          // "collapsed" holds the sections the operator flipped from the default.
          const open = searching || (startCollapsed ? collapsed.has(s.key) : !collapsed.has(s.key));
          // Empty recorder slots ("No camera") are listed but not opened with the section.
          const ids = s.rows.filter((r) => r.channel.enabled && r.channel.status !== "no_camera").map((r) => r.channel.id);
          const all = variant === "check" && ids.length > 0 && ids.every((id) => checked?.has(id));
          const some = variant === "check" && ids.some((id) => checked?.has(id));
          return (
            <div key={s.key} role="treeitem" aria-expanded={open} aria-selected={false}>
              <div
                className={cx("flex items-center gap-1.5 rounded-lg pr-2 hover:bg-c", dense ? "h-8" : "h-9", variant === "drag" && ids.length > 0 && "cursor-grab")}
                // As in SmartPSS: drag a whole recorder onto the grid, or
                // double-click it, to open all its cameras.
                draggable={variant === "drag" && ids.length > 0}
                onDragStart={(e) => {
                  e.dataTransfer.setData("application/x-sentravue-channels", JSON.stringify(ids));
                  e.dataTransfer.effectAllowed = "copy";
                }}
                onDoubleClick={() => {
                  if (variant === "drag" && ids.length > 0) onActivateMany?.(ids);
                }}
                title={variant === "drag" && ids.length > 0 ? `Drag onto the grid, double-click or press Enter to open all ${ids.length} cameras` : undefined}
              >
                <button type="button" onClick={() => toggle(s.key)} aria-label={`${open ? "Collapse" : "Expand"} ${s.title}`} className="flex h-full items-center pl-1 text-faint">
                  {open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
                </button>
                {variant === "check" && (
                  <input
                    type="checkbox"
                    aria-label={`All cameras of ${s.title}`}
                    className="h-4 w-4 accent-[var(--primary)]"
                    checked={all}
                    ref={(el) => {
                      if (el) el.indeterminate = some && !all;
                    }}
                    onChange={(e) => onToggle?.(ids, e.target.checked)}
                  />
                )}
                {s.icon === "recorder" ? (
                  s.status ? (
                    <Dot status={s.status} />
                  ) : (
                    <Server size={13} className="text-faint" aria-hidden />
                  )
                ) : null}
                <button
                  type="button"
                  onClick={() => toggle(s.key)}
                  onKeyDown={(e) => {
                    // Enter opens all its cameras (as double-click); Space still folds.
                    if (e.key === "Enter" && variant === "drag" && ids.length > 0 && onActivateMany) {
                      e.preventDefault();
                      e.stopPropagation();
                      onActivateMany(ids);
                    }
                  }}
                  className="flex min-w-0 flex-1 items-baseline gap-1.5 text-left"
                >
                  <span className="truncate text-[15px] font-semibold text-fg">{s.title}</span>
                  {s.subtitle && <span className="tabular truncate text-[12px] text-muted">{s.subtitle}</span>}
                </button>
                <span className="tabular text-[12px] font-medium text-muted">{s.rows.length}</span>
              </div>
              {open && (
                <div role="group">
                  {s.note && s.rows.length === 0 && <div className="pl-7 pr-2 pb-1.5 text-[11px] leading-snug text-faint">{s.note}</div>}
                  {s.rows.map((r) => {
                    const c = r.channel;
                    const on = checked?.has(c.id) ?? false;
                    return variant === "drag" ? (
                      <div
                        key={c.id}
                        role="treeitem"
                        aria-selected={inUse?.has(c.id) ?? false}
                        tabIndex={c.enabled ? 0 : -1}
                        draggable={c.enabled}
                        onDragStart={(e) => {
                          e.dataTransfer.setData("application/x-sentravue-channel", String(c.id));
                          e.dataTransfer.effectAllowed = "copy";
                        }}
                        onDoubleClick={() => c.enabled && onActivate?.(c.id)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && c.enabled) {
                            e.preventDefault();
                            e.stopPropagation();
                            onActivate?.(c.id);
                          } else cameraMenuKey(e, r);
                        }}
                        onContextMenu={(e) => cameraMenu(e, r)}
                        title={c.enabled ? "Drag onto a tile, or double-click / Enter to add" : "This camera is disabled"}
                        className={cx("flex items-center gap-2 rounded-lg pl-7 pr-2 text-[14px] text-fg", dense ? "h-8" : "h-9", c.enabled ? "cursor-grab hover:bg-c" : "opacity-50")}
                      >
                        <Video size={15} className={inUse?.has(c.id) ? "text-accent" : "text-muted"} aria-hidden />
                        <span className={cx("flex min-w-0 flex-1 items-baseline gap-1.5", inUse?.has(c.id) && "font-medium")}>{rowLabel(r)}</span>
                        {c.ptz_capable && <span className="text-[11px] text-muted">PTZ</span>}
                        <Dot status={c.enabled ? c.status : "idle"} />
                      </div>
                    ) : (
                      <label key={c.id} onContextMenu={(e) => cameraMenu(e, r)} onKeyDown={(e) => cameraMenuKey(e, r)} className={cx("flex cursor-pointer items-center gap-2 rounded-lg pl-7 pr-2 text-[14px] text-fg hover:bg-c", dense ? "h-8" : "h-9", !c.enabled && "opacity-50")}>
                        <input type="checkbox" className="h-4 w-4 accent-[var(--primary)]" disabled={!c.enabled} checked={on} onChange={(e) => onToggle?.([c.id], e.target.checked)} />
                        <span
                          className="flex min-w-0 flex-1 items-baseline gap-1.5"
                          draggable={c.enabled}
                          onDragStart={(e) => {
                            e.dataTransfer.setData("application/x-sentravue-channel", String(c.id));
                            e.dataTransfer.effectAllowed = "copy";
                          }}
                        >
                          {rowLabel(r)}
                        </span>
                        <Dot status={c.enabled ? c.status : "idle"} />
                      </label>
                    );
                  })}
                </div>
              )}
            </div>
          );
        })}
      </div>
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          label={menu.name}
          items={[{ label: "Rename…", onSelect: () => setRenaming({ id: menu.id, name: menu.name, recorder: menu.recorder }) }]}
          onClose={() => setMenu(null)}
        />
      )}
      {renaming && <RenameCameraDialog id={renaming.id} name={renaming.name} recorder={renaming.recorder || undefined} onDone={() => onRenamed?.()} onClose={() => setRenaming(null)} />}
    </div>
  );
}
