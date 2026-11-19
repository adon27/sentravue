// Device Manager: recorders and cameras, as in the SmartPSS Devices screen.
// Every number and row comes from the backend (list_devices, list_groups,
// list_channels); nothing is estimated. Layout reference:
// docs/design/device-manager-reference.webp.

import { listen } from "@tauri-apps/api/event";
import {
  ChevronDown,
  Clock,
  Columns3,
  Copy,
  DatabaseBackup,
  Download,
  KeyRound,
  MapPin,
  MoreVertical,
  Pencil,
  Plus,
  Power,
  PowerOff,
  Radar,
  RefreshCw,
  Server,
  Settings2,
  Trash2,
  Upload,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, errorMessage, type Device, type DiscoveredEntry, type VmsEvent } from "../services/api";
import { deviceKindLabel, downloadText } from "../services/format";
import { attempt, useApp } from "../services/store";
import { usePolling } from "../hooks";
import { acceptingPushes, applyDeviceStatus, statusChangeText, useStatusChanges, type StatusChange } from "../services/liveStatus";
import {
  Button,
  Confirm,
  ContextMenu,
  cx,
  EmptyState,
  IconButton,
  MenuButton,
  Notice,
  Pagination,
  SearchField,
  Select,
  SortTh,
  Spinner,
  Status,
  StatusDot,
  Tabs,
  Th,
  UnavailableBadge,
  type MenuItem,
} from "../components/ui";
import { ConfigureDrawer } from "./devices/ConfigureDrawer";
import { DeviceDrawer, emptyDevice, toDeviceInput, type DrawerState } from "./devices/DeviceDrawer";
import { DiscoveryDialog, GroupDialog, groupOptions } from "./devices/dialogs";
import { OrganiseCameras } from "./devices/OrganiseCameras";
import { timeCapable, TimeSyncDialog } from "./devices/TimeSync";
import { bucketOf, countDevices, descendantIds, displayStatus, filterDevices, formatSkew, groupPath, paginate, type Bucket, type Query, type SortKey } from "./devices/model";

type OptionalColumn = "location" | "serial" | "clock";
// Location and Clock fit only in a wide window (1600 px or more).
const COLUMN_LABEL: Record<OptionalColumn, string> = { location: "Location (wide window)", serial: "Serial", clock: "Clock (wide window)" };
const DEVICE_EVENTS = new Set(["device_offline", "device_online", "device_auth_failed", "clock_skew", "device_event"]);

function readColumns(): Set<OptionalColumn> {
  try {
    const v = window.localStorage.getItem("culvms.devices.columns");
    if (v) return new Set(JSON.parse(v) as OptionalColumn[]);
  } catch {
    // Defaults below.
  }
  return new Set<OptionalColumn>(["location", "serial", "clock"]);
}

function readPageSize(): number {
  try {
    const n = Number(window.localStorage.getItem("culvms.devices.pageSize"));
    return [12, 25, 50, 100].includes(n) ? n : 25;
  } catch {
    return 25;
  }
}

function remember(key: string, value: string) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Per-computer convenience only.
  }
}

// ---- header counts -------------------------------------------------------------

function CountButton({ label, count, active, tone, onClick }: { label: string; count: number; active: boolean; tone?: "ok" | "crit" | "neutral" | "warn"; onClick: () => void }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onClick}
      className={cx(
        "flex h-9 items-center gap-2 rounded-full border pl-3.5 pr-1.5 text-[13px] whitespace-nowrap transition-colors",
        active ? "border-accent-strong bg-accent-strong text-accent-fg" : "border-line bg-c text-muted hover:text-fg",
      )}
    >
      {tone && <StatusDot tone={tone} className={active ? "!bg-white !border-white" : undefined} />}
      {label}
      <span className={cx("tabular flex h-[26px] min-w-[30px] items-center justify-center rounded-full px-2 font-semibold", active ? "bg-white/20" : "bg-c-highest text-fg")}>{count}</span>
    </button>
  );
}

/** What deleting devices removes; for several, their names and how many the filter hides. */
function DeleteMessage({ ids, all, shown }: { ids: number[]; all: Device[]; shown: Device[] }) {
  const names = ids.map((id) => all.find((d) => d.id === id)?.name ?? `Device ${id}`);
  const visible = new Set(shown.map((d) => d.id));
  const hidden = ids.filter((id) => !visible.has(id)).length;
  const one = ids.length === 1;
  return (
    <div className="space-y-2">
      <p>
        {one ? "The device and all of its cameras are" : "These devices and all of their cameras are"} removed from CUL VMS, with their live view tiles and permissions. Local
        recording schedules for {one ? "its" : "their"} cameras stop. Recordings on the recorder are not affected. This cannot be undone.
      </p>
      {!one && (
        <ul className="max-h-40 list-disc overflow-auto pl-5 text-fg">
          {names.map((n, i) => (
            <li key={`${ids[i]}`}>{n}</li>
          ))}
        </ul>
      )}
      {hidden > 0 && (
        <p className="font-medium text-warn">
          {hidden} of {ids.length} {hidden === 1 ? "is" : "are"} hidden by the current filter.
        </p>
      )}
    </div>
  );
}

// ---- page ----------------------------------------------------------------------

export function DevicesPage() {
  const can = useApp((s) => s.can);
  const toast = useApp((s) => s.toast);
  const canManage = can("devices.manage");
  const devices = usePolling(() => api.listDevices(), 8000);
  const groups = usePolling(() => api.listGroups(), 0);
  const [tab, setTab] = useState<"list" | "encode" | "organise">("list");
  const [bucket, setBucket] = useState<Bucket | "all">("all");
  const [kind, setKind] = useState("");
  const [location, setLocation] = useState<"all" | "none" | number>("all");
  const [text, setText] = useState("");
  const [sort, setSort] = useState<Query["sort"]>({ key: "host", dir: "asc" });
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(readPageSize);
  const [columns, setColumns] = useState(readColumns);
  const [checked, setChecked] = useState<Set<number>>(new Set());
  const [drawer, setDrawer] = useState<DrawerState | null>(null);
  const [moveTo, setMoveTo] = useState("");
  const [confirmDisable, setConfirmDisable] = useState<number[] | null>(null);
  const [discoveryResults, setDiscoveryResults] = useState<DiscoveredEntry[] | null>(null);
  const [addedHosts, setAddedHosts] = useState<Set<string>>(new Set());
  const [fromDiscovery, setFromDiscovery] = useState(false);
  const [configure, setConfigure] = useState<{ id: number; importing: boolean } | null>(null);
  const [discovery, setDiscovery] = useState(false);
  const [newPlace, setNewPlace] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<number[] | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number; device: Device } | null>(null);
  const [probing, setProbing] = useState<Set<number>>(new Set());
  const [backingUp, setBackingUp] = useState(false);
  const [timeSync, setTimeSync] = useState<number[] | null>(null);
  const tableRef = useRef<HTMLTableSectionElement>(null);

  const all = devices.data ?? [];
  const allGroups = groups.data ?? [];
  const counts = useMemo(() => countDevices(all), [all]);

  // Online / offline changes pushed by the backend patch the rows at once.
  const [lastChange, setLastChange] = useState<StatusChange | null>(null);
  const setDevices = devices.setData;
  useStatusChanges((c) => {
    if (c.kind !== "device") return;
    setDevices((prev) => (prev ? applyDeviceStatus(prev, c) : prev));
    // Only recorders this user can see; unknown ids are ignored.
    if (all.some((d) => d.id === c.id)) setLastChange(c);
  });

  // Refresh at once when the backend reports a device change.
  const reloadDevices = devices.reload;
  useEffect(() => {
    const unlisten = listen<VmsEvent>("vms://event", (e) => {
      if (acceptingPushes() && DEVICE_EVENTS.has(e.payload.kind)) void reloadDevices();
    });
    return () => void unlisten.then((f) => f());
  }, [reloadDevices]);

  // A recorder chosen in search (Ctrl+K) opens here.
  const focusDevice = useApp((s) => s.focusDevice);
  useEffect(() => {
    if (focusDevice === null || !devices.data) return;
    useApp.setState({ focusDevice: null });
    if (devices.data.some((d) => d.id === focusDevice)) {
      setTab("list");
      setDrawer(null);
      setConfigure({ id: focusDevice, importing: false });
    }
  }, [focusDevice, devices.data]);

  const query: Query = useMemo(
    () => ({
      text,
      bucket,
      kind,
      groupIds: location === "all" ? null : location === "none" ? new Set() : descendantIds(allGroups, location),
      sort,
    }),
    [text, bucket, kind, location, allGroups, sort],
  );
  const filtered = useMemo(() => filterDevices(all, allGroups, query), [all, allGroups, query]);
  const { rows, page: shownPage } = paginate(filtered, page, pageSize);
  useEffect(() => setPage(1), [text, bucket, kind, location, pageSize]);
  // Selection only keeps devices that still exist.
  const selectedIds = all.filter((d) => checked.has(d.id)).map((d) => d.id);
  const visibleSelected = rows.filter((d) => checked.has(d.id)).length;

  const reloadAll = useCallback(() => {
    void devices.reload();
    void groups.reload();
  }, [devices, groups]);

  const onSort = (key: SortKey) => setSort((s) => (s.key === key ? { key, dir: s.dir === "asc" ? "desc" : "asc" } : { key, dir: "asc" }));
  const toggle = (id: number, on?: boolean) =>
    setChecked((prev) => {
      const next = new Set(prev);
      if (on ?? !next.has(id)) next.add(id);
      else next.delete(id);
      return next;
    });

  const openAdd = (tab: "manual" | "batch" = "manual", initial = emptyDevice(typeof location === "number" ? location : null)) => {
    setConfigure(null);
    setDrawer({ device: null, initial, tab });
  };
  const openEdit = (d: Device, focus?: "credentials") => {
    setConfigure(null);
    setDrawer({ device: d, initial: toDeviceInput(d), tab: "manual", focus });
  };
  const openConfigure = (d: Device) => {
    setDrawer(null);
    setConfigure({ id: d.id, importing: false });
  };

  const probe = async (ids: number[]) => {
    setProbing((p) => new Set([...p, ...ids]));
    let ok = 0;
    const failures: string[] = [];
    for (const id of ids) {
      const d = all.find((x) => x.id === id);
      try {
        await api.probeDevice(id);
        ok++;
      } catch (e) {
        failures.push(`${d?.name ?? id}: ${errorMessage(e)}`);
      }
      setProbing((p) => {
        const n = new Set(p);
        n.delete(id);
        return n;
      });
    }
    void devices.reload();
    if (failures.length === 0) toast("success", ids.length === 1 ? `Read from ${all.find((x) => x.id === ids[0])?.name ?? "device"}.` : `Read ${ok} device(s).`);
    else toast("error", `${failures.length} device(s) could not be read. ${failures.slice(0, 2).join("; ")}`);
  };

  const setEnabled = async (ids: number[], enabled: boolean) => {
    await attempt(() => api.setDevicesEnabled(ids, enabled), enabled ? "Enabled." : "Disabled.");
    void devices.reload();
  };

  const exportInventory = async () => {
    const t = await attempt(() => api.exportInventory());
    if (t) {
      downloadText(`cul-vms-inventory-${new Date().toISOString().slice(0, 10)}.json`, t);
      toast("success", "Inventory exported to your Downloads folder. Passwords are not included.");
    }
  };

  const backup = async () => {
    setBackingUp(true);
    const b = await attempt(() => api.createBackup());
    setBackingUp(false);
    if (b) toast("success", `Backup created: ${b.name}. Manage backups in Settings › Backup & Restore.`, { label: "Open", run: () => useApp.getState().openSettings("backup") });
  };

  const rowMenu = (d: Device): MenuItem[] => {
    const items: MenuItem[] = [{ label: "Configure channels", icon: <Settings2 size={15} />, onSelect: () => openConfigure(d) }];
    if (canManage) {
      items.push(
        { label: "Edit", icon: <Pencil size={15} />, onSelect: () => openEdit(d) },
        { label: "Edit credentials", icon: <KeyRound size={15} />, onSelect: () => openEdit(d, "credentials") },
      );
      if (d.driver !== "rtsp") items.push({ label: "Refresh from device", icon: <RefreshCw size={15} />, onSelect: () => void probe([d.id]), disabled: probing.has(d.id) });
      if (timeCapable(d)) items.push({ label: "Sync time", icon: <Clock size={15} />, onSelect: () => setTimeSync([d.id]) });
      items.push(d.enabled ? { label: "Disable", icon: <PowerOff size={15} />, onSelect: () => void setEnabled([d.id], false) } : { label: "Enable", icon: <Power size={15} />, onSelect: () => void setEnabled([d.id], true) });
    }
    items.push({
      label: "Copy IP address",
      icon: <Copy size={15} />,
      onSelect: () =>
        void navigator.clipboard
          .writeText(d.host)
          .then(() => toast("info", `Copied ${d.host}.`))
          .catch(() => toast("error", "The clipboard is not available.")),
    });
    if (canManage) items.push({ label: "Delete", icon: <Trash2 size={15} />, danger: true, separatorBefore: true, shortcut: "Del", onSelect: () => setConfirmDelete([d.id]) });
    return items;
  };

  const configureDevice = configure ? all.find((d) => d.id === configure.id) ?? null : null;
  // With a drawer open the table keeps only the essential columns so
  // Status and Operation stay visible without horizontal scrolling.
  const compact = drawer !== null || configure !== null;
  const show = (c: OptionalColumn) => !compact && columns.has(c);
  const empty = all.length === 0;

  return (
    <div className="flex min-h-0 flex-1 gap-4 p-4 pl-5">
      <div className="flex min-w-0 flex-1 flex-col">
        {/* header */}
        <div className="flex shrink-0 flex-wrap items-center gap-3.5 pb-3.5">
          <div aria-hidden className="flex h-[52px] w-[52px] items-center justify-center rounded-full bg-pc text-on-pc">
            <Server size={24} />
          </div>
          <div className="min-w-0">
            <h1 className="text-[28px] leading-tight font-semibold tracking-[-0.2px]">Devices</h1>
            <p role="status" className="text-[12px] text-faint">
              {lastChange ? statusChangeText(lastChange, all.find((d) => d.id === lastChange.id)?.name) : ""}
            </p>
          </div>
          <div role="group" aria-label="Show devices by status" className="ml-auto flex flex-wrap gap-2">
            <CountButton label="All Devices" count={counts.all} active={bucket === "all"} onClick={() => setBucket("all")} />
            <CountButton label="Online" tone="ok" count={counts.online} active={bucket === "online"} onClick={() => setBucket(bucket === "online" ? "all" : "online")} />
            <CountButton label="Offline" tone="crit" count={counts.offline} active={bucket === "offline"} onClick={() => setBucket(bucket === "offline" ? "all" : "offline")} />
            {counts.unknown > 0 && <CountButton label="Not checked" tone="neutral" count={counts.unknown} active={bucket === "unknown"} onClick={() => setBucket(bucket === "unknown" ? "all" : "unknown")} />}
            {counts.disabled > 0 && <CountButton label="Disabled" tone="neutral" count={counts.disabled} active={bucket === "disabled"} onClick={() => setBucket(bucket === "disabled" ? "all" : "disabled")} />}
          </div>
        </div>

        <section className="flex min-h-0 flex-1 flex-col rounded-lg border border-line bg-surface">
          <Tabs
            value={tab}
            onChange={setTab}
            tabs={[
              { id: "list", label: "Device List" },
              {
                id: "encode",
                label: (
                  <>
                    Encode Device <UnavailableBadge label="Unavailable" />
                  </>
                ),
                disabled: true,
                title: "Encoders are not supported yet: no backend",
              },
              { id: "organise", label: "Organise cameras" },
            ]}
          />

          {tab === "organise" ? (
            <OrganiseCameras groups={allGroups} canManage={canManage} onGroupsChanged={() => void groups.reload()} />
          ) : (
            <>
              {/* toolbar */}
              <div className="flex shrink-0 flex-wrap items-center gap-2 px-4 pt-3">
                {canManage && (
                  <div className="flex">
                    <Button variant="filled" className="rounded-r-none pr-3" icon={<Plus size={16} />} onClick={() => openAdd()}>
                      Add device
                    </Button>
                    <MenuButton
                      label="More ways to add"
                      icon={<ChevronDown size={16} />}
                      buttonClassName="flex h-[34px] items-center rounded-r-full border-l border-white/25 bg-accent-strong px-2.5 text-accent-fg hover:bg-accent-hover"
                      items={[
                        { label: "Manual Add", icon: <Plus size={15} />, onSelect: () => openAdd("manual") },
                        { label: "Batch Import (SmartPSS / iVMS file)", icon: <Upload size={15} />, onSelect: () => openAdd("batch") },
                        { label: "New place", icon: <MapPin size={15} />, onSelect: () => setNewPlace(true), separatorBefore: true },
                      ]}
                    />
                  </div>
                )}
                {can("discovery.run") && (
                  <Button variant="tonal" icon={<Radar size={16} />} onClick={() => setDiscovery(true)}>
                    Auto Search
                  </Button>
                )}
                {canManage && (
                  <Button variant="tonal" icon={<Upload size={16} />} onClick={() => openAdd("batch")}>
                    Import
                  </Button>
                )}
                <Button variant="tonal" icon={<Download size={16} />} onClick={() => void exportInventory()} disabled={empty}>
                  Export
                </Button>
                {can("backup.manage") && (
                  <Button variant="tonal" icon={<DatabaseBackup size={16} />} busy={backingUp} onClick={() => void backup()} title="Back up the CUL VMS database (devices, cameras, users, settings)">
                    Backup
                  </Button>
                )}
                {canManage && (
                  <Button variant="tonal" icon={<Clock size={16} />} disabled={!all.some(timeCapable)} onClick={() => setTimeSync(selectedIds)} title="Set the recorders' clocks, or point them at an NTP server">
                    Sync time
                  </Button>
                )}
                {canManage && (
                  <Button variant="danger" icon={<Trash2 size={16} />} disabled={selectedIds.length === 0} onClick={() => setConfirmDelete(selectedIds)}>
                    Delete
                  </Button>
                )}
              </div>
              <div className="flex shrink-0 flex-wrap items-center gap-2 px-4 py-2.5">
                <SearchField className="w-72" label="Search devices" placeholder="Name, IP, model, serial" value={text} onChange={setText} />
                <Select aria-label="Device type" className="!w-32" value={kind} onChange={(e) => setKind(e.target.value)}>
                  <option value="">All types</option>
                  {["nvr", "dvr", "hybrid_dvr", "ip_camera"].map((k) => (
                    <option key={k} value={k}>
                      {deviceKindLabel(k)}
                    </option>
                  ))}
                </Select>
                <Select aria-label="Location" className="!w-40" value={String(location)} onChange={(e) => setLocation(e.target.value === "all" ? "all" : e.target.value === "none" ? "none" : Number(e.target.value))}>
                  <option value="all">All locations</option>
                  <option value="none">Location not set</option>
                  {groupOptions(allGroups).map((g) => (
                    <option key={g.id} value={g.id}>
                      {g.label}
                    </option>
                  ))}
                </Select>
                <MenuButton
                  label="Columns"
                  icon={<Columns3 size={17} />}
                  buttonClassName="flex h-9 w-9 items-center justify-center rounded-full text-muted hover:bg-c-high hover:text-fg"
                  items={(Object.keys(COLUMN_LABEL) as OptionalColumn[]).map((c) => ({
                    label: COLUMN_LABEL[c],
                    checked: columns.has(c),
                    onSelect: () =>
                      setColumns((prev) => {
                        const next = new Set(prev);
                        if (next.has(c)) next.delete(c);
                        else next.add(c);
                        remember("culvms.devices.columns", JSON.stringify([...next]));
                        return next;
                      }),
                  }))}
                />
              </div>

              {/* bulk actions */}
              {canManage && selectedIds.length > 0 && (
                <div className="mx-4 mb-2.5 flex flex-wrap items-center gap-2 rounded-[12px] bg-pc px-3 py-1.5 text-on-pc" role="region" aria-label="Selected devices">
                  <span className="text-[13px] font-medium">{selectedIds.length} selected</span>
                  <Button size="sm" variant="text" className="!text-on-pc" onClick={() => setChecked(new Set())}>
                    Clear
                  </Button>
                  <span className="flex-1" />
                  <Button size="sm" variant="tonal" icon={<RefreshCw size={13} />} disabled={probing.size > 0} onClick={() => void probe(selectedIds.filter((id) => all.find((d) => d.id === id)?.driver !== "rtsp"))}>
                    Refresh from device
                  </Button>
                  <Button size="sm" variant="tonal" icon={<Clock size={13} />} onClick={() => setTimeSync(selectedIds)}>
                    Sync time
                  </Button>
                  <Button size="sm" variant="tonal" onClick={() => void setEnabled(selectedIds, true)}>
                    Enable
                  </Button>
                  <Button size="sm" variant="tonal" onClick={() => setConfirmDisable(selectedIds)}>
                    Disable
                  </Button>
                  <Select aria-label="Move selected devices to location" className="!h-7 !w-44 !text-xs" value={moveTo} onChange={(e) => setMoveTo(e.target.value)}>
                    <option value="">Move to location…</option>
                    <option value="none">Not set</option>
                    {groupOptions(allGroups).map((g) => (
                      <option key={g.id} value={g.id}>
                        {g.label}
                      </option>
                    ))}
                  </Select>
                  <Button
                    size="sm"
                    variant="tonal"
                    disabled={moveTo === ""}
                    onClick={async () => {
                      const ok = await attempt(() => api.moveDevices(selectedIds, moveTo === "none" ? null : Number(moveTo)), "Location changed.");
                      if (ok !== undefined) setMoveTo("");
                      void devices.reload();
                    }}
                  >
                    Apply
                  </Button>
                  <Button size="sm" variant="danger" icon={<Trash2 size={13} />} onClick={() => setConfirmDelete(selectedIds)}>
                    Delete
                  </Button>
                </div>
              )}

              {/* table */}
              {devices.loading && !devices.data ? (
                <Spinner label="Loading devices" />
              ) : devices.error && !devices.data ? (
                <div className="p-4">
                  <Notice tone="crit">The device list could not be loaded: {devices.error}</Notice>
                </div>
              ) : filtered.length === 0 ? (
                <EmptyState
                  icon={<Server size={22} />}
                  title={empty ? "No devices registered" : "No devices match"}
                  action={
                    canManage && empty ? (
                      <div className="flex gap-2">
                        <Button variant="filled" icon={<Plus size={15} />} onClick={() => openAdd()}>
                          Add device
                        </Button>
                        <Button variant="tonal" icon={<Upload size={15} />} onClick={() => openAdd("batch")}>
                          Import from SmartPSS
                        </Button>
                      </div>
                    ) : !empty ? (
                      <Button
                        variant="tonal"
                        onClick={() => {
                          setText("");
                          setBucket("all");
                          setKind("");
                          setLocation("all");
                        }}
                      >
                        Clear filters
                      </Button>
                    ) : undefined
                  }
                >
                  {empty ? "Add a recorder by address, import the list from SmartPSS or iVMS-4200, or use Auto Search to find ONVIF devices." : "Change the search, status, type or location filter."}
                </EmptyState>
              ) : (
                <div className="mx-4 min-h-0 flex-1 overflow-auto rounded-[12px] border border-line">
                  <table className="w-full border-collapse text-left text-[13px]" aria-rowcount={filtered.length + 1}>
                    <thead>
                      <tr>
                        {canManage && (
                          <Th className="w-10">
                            <input
                              type="checkbox"
                              aria-label="Select all devices on this page"
                              className="h-4 w-4 accent-[var(--primary)]"
                              checked={visibleSelected > 0 && visibleSelected === rows.length}
                              ref={(el) => {
                                if (el) el.indeterminate = visibleSelected > 0 && visibleSelected < rows.length;
                              }}
                              onChange={(e) => setChecked((prev) => {
                                const next = new Set(prev);
                                rows.forEach((d) => (e.target.checked ? next.add(d.id) : next.delete(d.id)));
                                return next;
                              })}
                            />
                          </Th>
                        )}
                        <Th className="w-12">No.</Th>
                        <SortTh label="Name" column="name" sort={sort} onSort={onSort} />
                        <SortTh label="IP / Domain" column="host" sort={sort} onSort={onSort} />
                        <SortTh label="Type" column="kind" sort={sort} onSort={onSort} />
                        {!compact && <SortTh label="Model" column="model" sort={sort} onSort={onSort} />}
                        {!compact && <SortTh label="Port" column="port" sort={sort} onSort={onSort} />}
                        <SortTh label="Channels" column="channels" sort={sort} onSort={onSort} />
                        <SortTh label="Status" column="status" sort={sort} onSort={onSort} />
                        {show("location") && <SortTh label="Location" column="location" sort={sort} onSort={onSort} className="hidden min-[1600px]:table-cell" />}
                        {show("serial") && <SortTh label="Serial" column="serial" sort={sort} onSort={onSort} />}
                        {show("clock") && <Th className="hidden min-[1600px]:table-cell">Clock</Th>}
                        {/* Pinned to the right edge: on narrow windows the other columns scroll and the actions stay in view. */}
                        <Th className="right-0 z-20 border-l border-line pr-4 text-right">Operation</Th>
                      </tr>
                    </thead>
                    <tbody ref={tableRef}>
                      {rows.map((d, i) => {
                        const n = (shownPage - 1) * pageSize + i + 1;
                        const skew = formatSkew(d.clock_skew_secs);
                        const b = bucketOf(d);
                        const place = groupPath(allGroups, d.group_id);
                        const busy = probing.has(d.id);
                        return (
                          <tr
                            key={d.id}
                            tabIndex={0}
                            aria-rowindex={n + 1}
                            onClick={() => openConfigure(d)}
                            onContextMenu={(e) => {
                              e.preventDefault();
                              setMenu({ x: e.clientX, y: e.clientY, device: d });
                            }}
                            onKeyDown={(e) => {
                              if (e.target !== e.currentTarget) return;
                              if (e.key === "Enter") openConfigure(d);
                              else if (e.key === " " && canManage) toggle(d.id);
                              else if (e.key === "Delete" && canManage) setConfirmDelete([d.id]);
                              else if (e.key === "ArrowDown") (e.currentTarget.nextElementSibling as HTMLElement | null)?.focus();
                              else if (e.key === "ArrowUp") (e.currentTarget.previousElementSibling as HTMLElement | null)?.focus();
                              else if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
                                const r = e.currentTarget.getBoundingClientRect();
                                setMenu({ x: r.left + 120, y: r.bottom, device: d });
                              } else return;
                              e.preventDefault();
                            }}
                            className={cx(
                              "group h-11 cursor-pointer border-b border-line last:border-0 hover:bg-c-low focus-visible:bg-c-low",
                              checked.has(d.id) && "bg-accent-soft",
                              configure?.id === d.id && "bg-c-low",
                            )}
                          >
                            {canManage && (
                              <td className="px-3" onClick={(e) => e.stopPropagation()}>
                                <input type="checkbox" aria-label={`Select ${d.name}`} className="h-4 w-4 accent-[var(--primary)]" checked={checked.has(d.id)} onChange={(e) => toggle(d.id, e.target.checked)} />
                              </td>
                            )}
                            <td className="tabular px-3 text-muted">{n}</td>
                            <td className={cx("max-w-[220px] truncate px-3 font-medium", !d.enabled && "text-faint")} title={d.name}>
                              {d.name}
                            </td>
                            <td className="tabular px-3 whitespace-nowrap">{d.host}</td>
                            <td className="px-3 whitespace-nowrap">{deviceKindLabel(d.kind)}</td>
                            {!compact && (
                              <td className="max-w-[200px] truncate px-3 text-muted" title={[d.manufacturer, d.model].filter(Boolean).join(" ")}>
                                {d.model || <span className="text-faint">—</span>}
                              </td>
                            )}
                            {!compact && (
                              <td className="tabular px-3 whitespace-nowrap text-muted" title={`HTTP ${d.http_port}, RTSP ${d.rtsp_port}`}>
                                {d.http_port} / {d.rtsp_port}
                              </td>
                            )}
                            <td className="tabular px-3">{d.channel_count}</td>
                            <td className="max-w-[260px] px-3 py-1">
                              <Status status={displayStatus(d)} label={d.enabled ? undefined : "Disabled"} title={d.status_detail || undefined} />
                              {d.status_detail && b !== "online" && b !== "disabled" && (
                                <div className="truncate text-[11px] text-faint" title={d.status_detail}>
                                  {d.status_detail}
                                </div>
                              )}
                              {/* "Online" with no cameras is not usable: say why (owner, 17 Nov). */}
                              {b === "online" && d.channel_count === 0 && (
                                <div className="truncate text-[11px] text-warn" title={d.status_detail || undefined}>
                                  {d.status_detail || "no cameras read yet: check Integration and password"}
                                </div>
                              )}
                            </td>
                            {show("location") && (
                              <td className="hidden max-w-[180px] truncate px-3 text-muted min-[1600px]:table-cell" title={place}>
                                {place || <span className="text-faint">—</span>}
                              </td>
                            )}
                            {show("serial") && <td className="max-w-[150px] truncate px-3 font-mono text-[12px] whitespace-nowrap text-muted" title={d.serial_number || undefined}>{d.serial_number || <span className="font-sans text-faint">—</span>}</td>}
                            {show("clock") && (
                              <td className={cx("tabular hidden px-3 whitespace-nowrap min-[1600px]:table-cell", skew?.warn ? "text-warn" : "text-faint")} title={skew ? (skew.warn ? "Device clock differs from this computer by 30 s or more" : "Device clock offset") : "Not checked"}>
                                {skew ? (
                                  <span className="inline-flex items-center gap-1.5">
                                    {skew.warn && <StatusDot tone="warn" />}
                                    {skew.text}
                                  </span>
                                ) : (
                                  "—"
                                )}
                              </td>
                            )}
                            <td
                              className={cx(
                                // Opaque, so scrolled columns do not show through; the row colours are layered on the surface.
                                "sticky right-0 border-l border-line bg-surface px-2 pr-3 group-hover:bg-c-low",
                                checked.has(d.id) && "bg-[linear-gradient(var(--color-accent-soft),var(--color-accent-soft))]",
                                configure?.id === d.id && "bg-c-low",
                              )}
                              onClick={(e) => e.stopPropagation()}
                            >
                              <div className="flex items-center justify-end gap-0.5">
                                {canManage && (d.status === "auth_failed" ? (
                                  <IconButton label={`Edit credentials of ${d.name}`} className="text-crit" onClick={() => openEdit(d, "credentials")}>
                                    <KeyRound size={15} />
                                  </IconButton>
                                ) : (
                                  <IconButton label={`Edit ${d.name}`} onClick={() => openEdit(d)}>
                                    <Pencil size={15} />
                                  </IconButton>
                                ))}
                                <IconButton label={`Configure ${d.name}`} onClick={() => openConfigure(d)}>
                                  <Settings2 size={15} />
                                </IconButton>
                                {canManage && d.driver !== "rtsp" && (
                                  <IconButton label={`Refresh ${d.name} from device`} disabled={busy} onClick={() => void probe([d.id])}>
                                    <RefreshCw size={15} className={busy ? "spin" : undefined} />
                                  </IconButton>
                                )}
                                {canManage && (
                                  <IconButton label={`Delete ${d.name}`} onClick={() => setConfirmDelete([d.id])}>
                                    <Trash2 size={15} />
                                  </IconButton>
                                )}
                                <IconButton
                                  label={`More actions for ${d.name}`}
                                  onClick={(e) => {
                                    const r = e.currentTarget.getBoundingClientRect();
                                    setMenu({ x: r.right - 224, y: r.bottom + 4, device: d });
                                  }}
                                >
                                  <MoreVertical size={15} />
                                </IconButton>
                              </div>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )}
              {filtered.length > 0 && (
                <Pagination
                  page={shownPage}
                  pageSize={pageSize}
                  total={filtered.length}
                  noun="devices"
                  onPage={setPage}
                  onPageSize={(s) => {
                    setPageSize(s);
                    remember("culvms.devices.pageSize", String(s));
                  }}
                />
              )}
            </>
          )}
        </section>
      </div>

      {drawer && (
        <DeviceDrawer
          key={`${drawer.device?.id ?? "new"}-${drawer.tab}-${drawer.focus ?? ""}`}
          state={drawer}
          groups={allGroups}
          onGroupsChanged={() => void groups.reload()}
          onClose={() => {
            setDrawer(null);
            // Back to the Auto Search results it was opened from.
            if (fromDiscovery) {
              setFromDiscovery(false);
              setDiscovery(true);
            }
          }}
          onImported={() => void devices.reload()}
          onSaved={(d, isNew) => {
            setDrawer(null);
            setConfigure({ id: d.id, importing: isNew });
            reloadAll();
            if (fromDiscovery) {
              setFromDiscovery(false);
              setAddedHosts((prev) => new Set(prev).add(d.host));
              setDiscovery(true);
            }
          }}
        />
      )}
      {configure && configureDevice && (
        <ConfigureDrawer
          key={configureDevice.id}
          device={configureDevice}
          groups={allGroups}
          canManage={canManage}
          importing={configure.importing}
          onEdit={() => openEdit(configureDevice)}
          onEditCredentials={() => openEdit(configureDevice, "credentials")}
          onChanged={() => void devices.reload()}
          onClose={() => setConfigure(null)}
        />
      )}

      {timeSync && <TimeSyncDialog devices={all} selectedIds={timeSync} onDone={() => void devices.reload()} onClose={() => setTimeSync(null)} />}
      {menu && <ContextMenu x={menu.x} y={menu.y} label={`Actions for ${menu.device.name}`} items={rowMenu(menu.device)} onClose={() => setMenu(null)} />}
      {discovery && (
        <DiscoveryDialog
          results={discoveryResults}
          onResults={setDiscoveryResults}
          added={addedHosts}
          onClose={() => setDiscovery(false)}
          onAdd={(d: DiscoveredEntry) => {
            // The results stay; Auto Search opens again after the device is added or the form closed.
            setDiscovery(false);
            setFromDiscovery(true);
            const maker = d.manufacturer_hint.toLowerCase();
            openAdd("manual", {
              ...emptyDevice(typeof location === "number" ? location : null),
              name: d.name || d.hardware || d.address,
              host: d.address,
              http_port: d.http_port,
              driver:
                d.suggested_driver === "dahua" || d.suggested_driver === "hikvision" || d.suggested_driver === "onvif"
                  ? d.suggested_driver
                  : maker === "hikvision"
                    ? "hikvision"
                    : maker === "dahua"
                      ? "dahua"
                      : "onvif",
              manufacturer: d.manufacturer_hint,
              model: d.hardware,
            });
          }}
        />
      )}
      {newPlace && (
        <GroupDialog
          group={null}
          groups={allGroups}
          parentId={null}
          onClose={() => setNewPlace(false)}
          onSaved={() => {
            setNewPlace(false);
            void groups.reload();
          }}
        />
      )}
      {confirmDisable && (
        <Confirm
          title={`Disable ${confirmDisable.length} device${confirmDisable.length === 1 ? "" : "s"}?`}
          message={`Alerts and time sync stop for ${confirmDisable.length} device${confirmDisable.length === 1 ? "" : "s"}.`}
          confirmLabel="Disable"
          danger
          onCancel={() => setConfirmDisable(null)}
          onConfirm={() => {
            const ids = confirmDisable;
            setConfirmDisable(null);
            void setEnabled(ids, false);
          }}
        />
      )}
      {confirmDelete && (
        <Confirm
          title={confirmDelete.length === 1 ? `Delete ${all.find((d) => d.id === confirmDelete[0])?.name ?? "device"}?` : `Delete ${confirmDelete.length} devices?`}
          message={<DeleteMessage ids={confirmDelete} all={all} shown={filtered} />}
          confirmLabel={confirmDelete.length === 1 ? "Delete device" : `Delete ${confirmDelete.length} devices`}
          danger
          busy={deleting}
          onCancel={() => setConfirmDelete(null)}
          onConfirm={async () => {
            setDeleting(true);
            const n = await attempt(() => api.deleteDevices(confirmDelete));
            setDeleting(false);
            if (n !== undefined) {
              toast("success", `${n} device(s) deleted.`);
              setChecked((prev) => {
                const next = new Set(prev);
                confirmDelete.forEach((id) => next.delete(id));
                return next;
              });
              if (configure && confirmDelete.includes(configure.id)) setConfigure(null);
            }
            setConfirmDelete(null);
            reloadAll();
          }}
        />
      )}
    </div>
  );
}
