// Global search (Ctrl+K): pages, recorders and cameras the signed-in user may
// see. Data is read from the backend when the palette opens (list_devices
// with devices.view, camera_tree with live.view); nothing is cached or made up.

import { Cctv, CornerDownLeft, Server, SquareArrowOutUpRight } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, type CameraTree, type Device } from "../services/api";
import { useApp, type PageId } from "../services/store";
import { cx, Spinner, StatusDot, statusLabel, statusTone } from "./ui";

export interface PaletteItem {
  id: string;
  kind: "page" | "device" | "camera";
  label: string;
  detail: string;
  icon: ReactNode;
  status?: string;
  run: () => void;
}

/** Ranks items for a query: prefix matches first, then word matches, then substring. */
export function rankItems(items: PaletteItem[], query: string, limit = 40): PaletteItem[] {
  const q = query.trim().toLowerCase();
  if (q === "") return items.filter((i) => i.kind === "page").slice(0, limit);
  const scored: Array<[number, PaletteItem]> = [];
  for (const item of items) {
    const label = item.label.toLowerCase();
    const hay = `${label} ${item.detail.toLowerCase()}`;
    let score = -1;
    if (label.startsWith(q)) score = 0;
    else if (label.split(/[\s·.-]+/).some((w) => w.startsWith(q))) score = 1;
    else if (hay.includes(q)) score = 2;
    if (score >= 0) scored.push([score * 10 + (item.kind === "page" ? 0 : item.kind === "device" ? 1 : 2), item]);
  }
  scored.sort((a, b) => a[0] - b[0] || a[1].label.localeCompare(b[1].label));
  return scored.slice(0, limit).map(([, i]) => i);
}

export function CommandPalette({ pages, onClose }: { pages: Array<{ id: PageId; label: string; icon: ReactNode }>; onClose: () => void }) {
  const can = useApp((s) => s.can);
  const go = useApp((s) => s.go);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [devices, setDevices] = useState<Device[] | null>(null);
  const [tree, setTree] = useState<CameraTree | null>(null);
  const [loading, setLoading] = useState(true);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    input.current?.focus();
    let disposed = false;
    const loads: Promise<unknown>[] = [];
    if (can("devices.view")) loads.push(api.listDevices().then((d) => !disposed && setDevices(d)).catch(() => undefined));
    if (can("live.view")) loads.push(api.cameraTree().then((t) => !disposed && setTree(t)).catch(() => undefined));
    void Promise.all(loads).then(() => !disposed && setLoading(false));
    return () => {
      disposed = true;
      previous?.focus?.();
    };
  }, [can]);

  const items = useMemo(() => {
    const out: PaletteItem[] = pages.map((p) => ({
      id: `page:${p.id}`,
      kind: "page",
      label: p.label,
      detail: "Page",
      icon: p.icon,
      run: () => go(p.id),
    }));
    const hosts = new Map<number, string>();
    for (const d of devices ?? []) {
      hosts.set(d.id, d.host);
      out.push({
        id: `device:${d.id}`,
        kind: "device",
        label: d.name || d.host,
        detail: [d.host, d.model].filter(Boolean).join(" · "),
        icon: <Server size={16} />,
        status: d.enabled ? d.status : "disabled",
        run: () => useApp.getState().openDevice(d.id),
      });
    }
    if (tree) {
      const deviceName = new Map(tree.devices.map((d) => [d.id, d.name]));
      const groupName = new Map(tree.groups.map((g) => [g.id, g.name]));
      const deviceGroup = new Map(tree.devices.map((d) => [d.id, d.group_id]));
      for (const c of tree.channels) {
        const place = (c as { group_id?: number | null }).group_id ?? deviceGroup.get(c.device_id) ?? null;
        out.push({
          id: `camera:${c.id}`,
          kind: "camera",
          label: c.name,
          detail: [deviceName.get(c.device_id), hosts.get(c.device_id), place !== null ? groupName.get(place) : undefined].filter(Boolean).join(" · "),
          icon: <Cctv size={16} />,
          status: c.enabled ? c.status : "disabled",
          run: () => go("live", c.id),
        });
      }
    }
    return out;
  }, [pages, devices, tree, go]);

  const results = useMemo(() => rankItems(items, query), [items, query]);
  useEffect(() => setActive(0), [query]);
  useEffect(() => {
    list.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView?.({ block: "nearest" });
  }, [active]);

  const choose = (item: PaletteItem | undefined) => {
    if (!item) return;
    closeRef.current();
    item.run();
  };

  return (
    <div className="fixed inset-0 z-[65] flex justify-center p-6 pt-[12vh]" style={{ background: "var(--scrim)" }} onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div role="dialog" aria-modal="true" aria-label="Search" className="rise flex max-h-[70vh] w-[640px] max-w-full flex-col overflow-hidden rounded-xl border border-line-strong bg-c-low" style={{ boxShadow: "var(--shadow)" }}>
        <div className="flex items-center gap-2 border-b border-line px-4">
          <input
            ref={input}
            role="combobox"
            aria-expanded="true"
            aria-controls="palette-results"
            aria-activedescendant={results[active] ? `palette-${results[active].id}` : undefined}
            aria-label="Search cameras, devices and pages"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search cameras, recorders (name or IP) and pages…"
            spellCheck={false}
            className="h-14 flex-1 bg-transparent text-[15px] text-fg outline-none placeholder:text-faint"
            onKeyDown={(e) => {
              if (e.key === "ArrowDown") setActive((a) => Math.min(a + 1, results.length - 1));
              else if (e.key === "ArrowUp") setActive((a) => Math.max(a - 1, 0));
              else if (e.key === "Enter") choose(results[active]);
              else if (e.key === "Escape") onClose();
              else if (e.key === "Tab") e.preventDefault();
              else return;
              e.preventDefault();
            }}
          />
          <kbd>Esc</kbd>
        </div>
        <ul id="palette-results" role="listbox" ref={list} className="min-h-0 flex-1 overflow-auto p-2">
          {results.length === 0 && !loading && <li className="px-3 py-6 text-center text-[13px] text-muted">Nothing matches “{query}”.</li>}
          {results.map((item, i) => (
            <li
              key={item.id}
              id={`palette-${item.id}`}
              data-index={i}
              role="option"
              aria-selected={i === active}
              onMouseMove={() => setActive(i)}
              onClick={() => choose(item)}
              className={cx("flex h-11 cursor-pointer items-center gap-3 rounded-lg px-3", i === active ? "bg-c-high" : "")}
            >
              <span aria-hidden className={cx("flex h-7 w-7 items-center justify-center rounded-lg", item.kind === "page" ? "bg-pc text-on-pc" : "bg-c text-muted")}>
                {item.icon}
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13px] text-fg">{item.label}</span>
                <span className="block truncate text-[11px] text-faint">{item.detail}</span>
              </span>
              {item.status && (
                <span className="flex items-center gap-1.5 text-[11px] text-muted">
                  <StatusDot tone={statusTone(item.status)} />
                  {statusLabel(item.status)}
                </span>
              )}
              {i === active && (item.kind === "page" ? <CornerDownLeft size={14} className="text-faint" aria-hidden /> : <SquareArrowOutUpRight size={14} className="text-faint" aria-hidden />)}
            </li>
          ))}
          {loading && <Spinner label="Loading cameras and recorders" />}
        </ul>
        <div className="flex gap-4 border-t border-line px-4 py-2 text-[11px] text-faint">
          <span>
            <kbd>↑</kbd> <kbd>↓</kbd> move
          </span>
          <span>
            <kbd>Enter</kbd> open
          </span>
          <span className="ml-auto">Cameras open in Live View · recorders open in Devices</span>
        </div>
      </div>
    </div>
  );
}
