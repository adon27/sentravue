// Organise cameras by place (block, hostel, gate...), independent of the
// recorder they come from. Data: list_channels, list_devices, list_groups;
// changes: move_channels, create/update/delete_group, update_channel.
// A camera's place is for organising and finding cameras only; it does not
// change who may see it (docs/DECISIONS.md D11).

import { FolderPlus, Info, MapPin, MapPinOff, Pencil, Trash2 } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { api, type Channel, type DeviceGroup, type Role } from "../../services/api";
import { attempt, useApp } from "../../services/store";
import { usePolling } from "../../hooks";
import { Button, Confirm, cx, EmptyState, IconButton, Notice, SearchField, Select, Spinner, Status, Table, Td, Th } from "../../components/ui";
import { ChannelDialog, GroupDialog, groupOptions } from "./dialogs";
import { descendantIds, groupPath } from "./model";

type PlaceFilter = "all" | "unplaced" | number;

/**
 * Which roles lose camera access when a place (and the places inside it)
 * is deleted: a role granted the place loses its cameras. Without the role
 * list (no users.manage), a general warning. Exported for tests.
 */
export function placeRolesText(groupId: number, groups: DeviceGroup[], roles: Role[] | null): string {
  if (roles === null) return "Roles that use this place lose access to its cameras.";
  const ids = descendantIds(groups, groupId);
  const using = roles.filter((r) => !r.permissions.includes("channels.all") && r.group_ids.some((g) => ids.has(g))).map((r) => r.name);
  if (using.length === 0) return "No role uses this place.";
  return `${using.length === 1 ? "Role" : "Roles"} ${using.map((n) => `"${n}"`).join(", ")} ${using.length === 1 ? "loses" : "lose"} access to its cameras.`;
}

export function OrganiseCameras({ groups, canManage, onGroupsChanged }: { groups: DeviceGroup[]; canManage: boolean; onGroupsChanged: () => void }) {
  const channels = usePolling(() => api.listChannels(null), 15_000);
  const devices = usePolling(() => api.listDevices(), 15_000);
  const [filter, setFilter] = useState<PlaceFilter>("all");
  const [recorder, setRecorder] = useState<number | "all">("all");
  const [query, setQuery] = useState("");
  const [checked, setChecked] = useState<Set<number>>(new Set());
  const [groupDialog, setGroupDialog] = useState<{ group: DeviceGroup | null } | null>(null);
  const [deleteGroup, setDeleteGroup] = useState<DeviceGroup | null>(null);
  const [edit, setEdit] = useState<Channel | null>(null);
  const [busy, setBusy] = useState(false);
  const [moveTo, setMoveTo] = useState("");
  // Roles, to say which lose cameras when a place is deleted (needs users.manage; otherwise null).
  const [roles, setRoles] = useState<Role[] | null>(null);
  useEffect(() => {
    setRoles(null);
    // Asking without users.manage would only be refused (and logged).
    if (!deleteGroup || !useApp.getState().can("users.manage")) return;
    let alive = true;
    api
      .listRoles()
      .then((r) => alive && setRoles(r))
      .catch(() => alive && setRoles(null));
    return () => {
      alive = false;
    };
  }, [deleteGroup]);

  const deviceById = useMemo(() => new Map((devices.data ?? []).map((d) => [d.id, d])), [devices.data]);
  const all = channels.data ?? [];
  const placeCount = useMemo(() => {
    const m = new Map<number, number>();
    for (const c of all) if (c.group_id != null) m.set(c.group_id, (m.get(c.group_id) ?? 0) + 1);
    return m;
  }, [all]);
  const unplaced = all.filter((c) => c.group_id == null).length;

  const rows = useMemo(() => {
    const q = query.trim().toLowerCase();
    const inPlace = typeof filter === "number" ? descendantIds(groups, filter) : null;
    return all
      .filter((c) => {
        if (filter === "unplaced" && c.group_id != null) return false;
        if (inPlace && (c.group_id == null || !inPlace.has(c.group_id))) return false;
        if (recorder !== "all" && c.device_id !== recorder) return false;
        if (q === "") return true;
        const d = deviceById.get(c.device_id);
        return [c.name, d?.name ?? "", d?.host ?? "", groupPath(groups, c.group_id ?? null)].some((v) => v.toLowerCase().includes(q));
      })
      .sort((a, b) => (deviceById.get(a.device_id)?.name ?? "").localeCompare(deviceById.get(b.device_id)?.name ?? "") || a.channel_number - b.channel_number);
  }, [all, filter, recorder, query, groups, deviceById]);

  const selected = rows.filter((c) => checked.has(c.id)).map((c) => c.id);

  const move = async (groupId: number | null) => {
    if (selected.length === 0) return;
    setBusy(true);
    const n = await attempt(() => api.moveChannels(selected, groupId), groupId === null ? "Cameras unplaced." : `Cameras moved to ${groupPath(groups, groupId)}.`);
    setBusy(false);
    if (n !== undefined) {
      setChecked(new Set());
      setMoveTo("");
      void channels.reload();
    }
  };

  const placeButton = (id: PlaceFilter, label: string, count: number, depth = 0) => (
    <button
      key={String(id)}
      type="button"
      onClick={() => setFilter(id)}
      aria-current={filter === id ? "true" : undefined}
      style={{ paddingLeft: 12 + depth * 14 }}
      className={cx("flex h-8 w-full items-center gap-2 rounded-full pr-3 text-left text-[13px]", filter === id ? "bg-pc text-on-pc" : "text-muted hover:bg-c hover:text-fg")}
    >
      <span className="flex-1 truncate">{label}</span>
      <span className="tabular text-[11px] text-faint">{count}</span>
    </button>
  );
  const tree = (parent: number | null, depth: number): React.ReactNode[] =>
    groups
      .filter((g) => g.parent_id === parent)
      .flatMap((g) => [placeButton(g.id, g.name, [...descendantIds(groups, g.id)].reduce((n, id) => n + (placeCount.get(id) ?? 0), 0), depth), ...tree(g.id, depth + 1)]);
  const activeGroup = typeof filter === "number" ? groups.find((g) => g.id === filter) ?? null : null;

  return (
    <div className="flex min-h-0 flex-1 gap-3 p-4 pt-3">
      <aside aria-label="Places" className="flex w-60 shrink-0 flex-col rounded-[12px] border border-line bg-c-lowest">
        <div className="flex h-11 items-center gap-1 border-b border-line px-3">
          <MapPin size={15} className="text-accent" aria-hidden />
          <span className="flex-1 text-[13px] font-medium">Places</span>
          {canManage && activeGroup && (
            <>
              <IconButton label={`Edit place ${activeGroup.name}`} onClick={() => setGroupDialog({ group: activeGroup })}>
                <Pencil size={14} />
              </IconButton>
              <IconButton label={`Delete place ${activeGroup.name}`} onClick={() => setDeleteGroup(activeGroup)}>
                <Trash2 size={14} />
              </IconButton>
            </>
          )}
          {canManage && (
            <IconButton label="New place" onClick={() => setGroupDialog({ group: null })}>
              <FolderPlus size={15} />
            </IconButton>
          )}
        </div>
        <div className="min-h-0 flex-1 space-y-0.5 overflow-auto p-1.5">
          {placeButton("all", "All cameras", all.length)}
          {placeButton("unplaced", "Not placed yet", unplaced)}
          <div className="mx-2 my-1.5 border-t border-line" />
          {groups.length === 0 ? <p className="px-3 py-2 text-xs text-faint">No places yet. Create one with the folder button.</p> : tree(null, 0)}
        </div>
      </aside>

      <section className="flex min-w-0 flex-1 flex-col rounded-[12px] border border-line bg-surface">
        <div className="flex flex-wrap items-center gap-2 border-b border-line p-3">
          <SearchField className="w-64" label="Search cameras" placeholder="Camera, recorder, IP or place" value={query} onChange={setQuery} />
          <Select aria-label="Recorder" className="!w-56" value={recorder} onChange={(e) => setRecorder(e.target.value === "all" ? "all" : Number(e.target.value))}>
            <option value="all">All recorders</option>
            {(devices.data ?? [])
              .slice()
              .sort((a, b) => a.name.localeCompare(b.name))
              .map((d) => (
                <option key={d.id} value={d.id}>
                  {d.name} · {d.host}
                </option>
              ))}
          </Select>
          <span className="flex-1" />
          {canManage && (
            <>
              <span className="text-xs text-muted">{selected.length} selected</span>
              <Select aria-label="Move selected cameras to place" className="!w-52" disabled={selected.length === 0 || busy} value={moveTo} onChange={(e) => setMoveTo(e.target.value)}>
                <option value="">Move to place…</option>
                {groupOptions(groups).map((g) => (
                  <option key={g.id} value={g.id}>
                    {g.label}
                  </option>
                ))}
              </Select>
              <Button variant="tonal" disabled={selected.length === 0 || busy || moveTo === ""} onClick={() => void move(Number(moveTo))}>
                Apply
              </Button>
              <Button variant="tonal" icon={<MapPinOff size={14} />} disabled={selected.length === 0 || busy} onClick={() => void move(null)}>
                Unplace
              </Button>
            </>
          )}
        </div>
        <div className="px-3 pt-3">
          <Notice tone="neutral">
            <span className="inline-flex items-center gap-1.5">
              <Info size={13} aria-hidden className="text-faint" />
              Places are for organising and finding cameras. Moving a camera does not change who can see it: access still follows the recorder's group, or a camera granted to a
              role individually.
            </span>
          </Notice>
        </div>
        {channels.loading && !channels.data ? (
          <Spinner label="Loading cameras" />
        ) : rows.length === 0 ? (
          <EmptyState title={all.length === 0 ? "No cameras yet" : "No cameras match"}>{all.length === 0 ? "Add a recorder; its cameras appear here once they are read." : "Change the place, recorder or search."}</EmptyState>
        ) : (
          <Table className="m-3 mt-2 flex-1 rounded-[12px] border border-line">
            <thead>
              <tr>
                {canManage && (
                  <Th className="w-10">
                    <input
                      type="checkbox"
                      aria-label="Select all cameras shown"
                      className="h-4 w-4 accent-[var(--primary)]"
                      checked={selected.length > 0 && selected.length === rows.length}
                      ref={(el) => {
                        if (el) el.indeterminate = selected.length > 0 && selected.length < rows.length;
                      }}
                      onChange={(e) => setChecked(e.target.checked ? new Set(rows.map((c) => c.id)) : new Set())}
                    />
                  </Th>
                )}
                <Th>Camera</Th>
                <Th>Recorder</Th>
                <Th>Place</Th>
                <Th>Status</Th>
                {canManage && <Th className="w-12" />}
              </tr>
            </thead>
            <tbody>
              {rows.map((c) => {
                const d = deviceById.get(c.device_id);
                const own = c.group_id != null ? groupPath(groups, c.group_id) : "";
                const inherited = d && d.group_id !== null ? groupPath(groups, d.group_id) : "";
                return (
                  <tr key={c.id} className={cx("hover:bg-c-low", checked.has(c.id) && "bg-accent-soft")}>
                    {canManage && (
                      <Td>
                        <input
                          type="checkbox"
                          aria-label={`Select ${c.name}`}
                          className="h-4 w-4 accent-[var(--primary)]"
                          checked={checked.has(c.id)}
                          onChange={(e) =>
                            setChecked((prev) => {
                              const next = new Set(prev);
                              if (e.target.checked) next.add(c.id);
                              else next.delete(c.id);
                              return next;
                            })
                          }
                        />
                      </Td>
                    )}
                    <Td className={cx("font-medium", !c.enabled && "text-faint line-through")}>
                      <span className="tabular mr-2 text-xs font-normal text-faint">{String(c.channel_number).padStart(2, "0")}</span>
                      {c.name}
                    </Td>
                    <Td className="text-muted">
                      {d ? (
                        <>
                          {d.name} <span className="tabular text-faint">· {d.host}</span>
                        </>
                      ) : (
                        "—"
                      )}
                    </Td>
                    <Td>{own ? own : <span className="text-faint">{inherited ? `Not placed (recorder: ${inherited})` : "Not placed"}</span>}</Td>
                    <Td>
                      <Status status={c.enabled ? (c.no_camera ? "no_camera" : c.status) : "disabled"} />
                    </Td>
                    {canManage && (
                      <Td>
                        {d && (
                          <IconButton label={`Rename or edit ${c.name}`} onClick={() => setEdit(c)}>
                            <Pencil size={14} />
                          </IconButton>
                        )}
                      </Td>
                    )}
                  </tr>
                );
              })}
            </tbody>
          </Table>
        )}
      </section>

      {groupDialog && (
        <GroupDialog
          group={groupDialog.group}
          groups={groups}
          parentId={typeof filter === "number" ? filter : null}
          onClose={() => setGroupDialog(null)}
          onSaved={() => {
            setGroupDialog(null);
            onGroupsChanged();
          }}
        />
      )}
      {deleteGroup && (
        <Confirm
          title="Delete place"
          message={
            <div className="space-y-2">
              <p>Delete "{deleteGroup.name}" and the places inside it? Devices and cameras in them are kept and become unplaced.</p>
              <p className="font-medium text-warn">{placeRolesText(deleteGroup.id, groups, roles)}</p>
            </div>
          }
          confirmLabel="Delete place"
          danger
          onCancel={() => setDeleteGroup(null)}
          onConfirm={async () => {
            await attempt(() => api.deleteGroup(deleteGroup.id), "Place deleted.");
            setDeleteGroup(null);
            setFilter("all");
            onGroupsChanged();
            void channels.reload();
          }}
        />
      )}
      {edit && deviceById.get(edit.device_id) && (
        <ChannelDialog
          device={deviceById.get(edit.device_id)!}
          channel={edit}
          nextNumber={edit.channel_number}
          onClose={() => setEdit(null)}
          onSaved={() => {
            setEdit(null);
            void channels.reload();
          }}
        />
      )}
    </div>
  );
}
