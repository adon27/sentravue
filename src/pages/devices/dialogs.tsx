// Dialogs used by the Device Manager: discovery (Auto Search), places
// (groups) and channels. Behaviour is unchanged from the previous Devices
// page; only the presentation is new.

import { Radar } from "lucide-react";
import { useState } from "react";
import { api, type Channel, type ChannelInput, type Device, type DeviceGroup, type DiscoveredEntry } from "../../services/api";
import { attempt, useApp } from "../../services/store";
import { usePolling } from "../../hooks";
import { Badge, Button, Checkbox, EmptyState, Field, Input, Modal, Select, Spinner, Table, Td, Th } from "../../components/ui";

const SOURCE_LABEL: Record<string, string> = { "ws-discovery": "ONVIF", sadp: "Hikvision SADP", "dahua-search": "Dahua search", "range-scan": "Range scan" };

export const GROUP_KINDS = ["site", "building", "floor", "department", "custom"];

export function groupOptions(groups: DeviceGroup[]): Array<{ id: number; label: string }> {
  const children = (parent: number | null, depth: number): Array<{ id: number; label: string }> =>
    groups
      .filter((g) => g.parent_id === parent)
      .flatMap((g) => [{ id: g.id, label: `${"  ".repeat(depth)}${g.name}` }, ...children(g.id, depth + 1)]);
  return children(null, 0);
}

// ---- Auto Search ---------------------------------------------------------------

export function DiscoveryDialog({ onAdd, onClose }: { onAdd: (d: DiscoveredEntry) => void; onClose: () => void }) {
  const networks = usePolling(() => api.listNetworks(), 0);
  const [results, setResults] = useState<DiscoveredEntry[] | null>(null);
  const [busy, setBusy] = useState<"onvif" | "scan" | null>(null);
  const [cidr, setCidr] = useState("");

  const run = async (kind: "onvif" | "scan") => {
    setBusy(kind);
    const r = await attempt(() => (kind === "onvif" ? api.discoverDevices() : api.scanNetwork(cidr || networks.data?.[0]?.cidr || "")));
    setBusy(null);
    if (r) setResults(r.devices);
  };

  return (
    <Modal title="Auto Search" onClose={onClose} width={820}>
      <div className="space-y-3">
        <div className="flex flex-wrap items-end gap-2">
          <Button variant="filled" busy={busy === "onvif"} disabled={busy !== null} icon={<Radar size={15} />} onClick={() => void run("onvif")}>
            Find on this network segment
          </Button>
          <div className="mx-2 h-8 w-px bg-line" />
          <div className="w-64">
            <Field label="Scan an authorised network">
              <Select value={cidr} onChange={(e) => setCidr(e.target.value)} disabled={!networks.data || networks.data.length === 0}>
                {(networks.data ?? []).length === 0 && <option value="">No authorised networks</option>}
                {(networks.data ?? []).map((n) => (
                  <option key={n.id} value={n.cidr}>
                    {n.cidr}
                    {n.label ? ` — ${n.label}` : ""}
                  </option>
                ))}
              </Select>
            </Field>
          </div>
          <Button variant="tonal" busy={busy === "scan"} disabled={busy !== null || !networks.data || networks.data.length === 0} onClick={() => void run("scan")}>
            Scan range
          </Button>
        </div>
        <p className="text-xs text-muted">
          <b className="font-medium text-fg">Find on this network segment</b> asks ONVIF, Hikvision (SADP) and Dahua devices to announce themselves; it does not cross routers.{" "}
          <b className="font-medium text-fg">Scan range</b> reaches recorders on other networks, such as 192.0.2.0/24, and identifies Dahua and Hikvision devices without sending
          any password. A range must first be authorised by an administrator in Settings → Network.
        </p>
        {busy && <Spinner label={busy === "onvif" ? "Listening for ONVIF devices" : "Scanning; large ranges take a while"} />}
        {results && !busy && (
          <div className="max-h-[46vh] overflow-auto rounded-[12px] border border-line">
            {results.length === 0 ? (
              <EmptyState title="Nothing found">No device answered. Devices on other VLANs do not receive ONVIF discovery; add them by address or scan their range.</EmptyState>
            ) : (
              <Table>
                <thead>
                  <tr>
                    <Th>IP address</Th>
                    <Th>Maker</Th>
                    <Th>Model / name</Th>
                    <Th>Serial</Th>
                    <Th>MAC</Th>
                    <Th>Found by</Th>
                    <Th />
                  </tr>
                </thead>
                <tbody>
                  {results.map((d) => (
                    <tr key={d.address}>
                      <Td className="tabular">{d.address}</Td>
                      <Td>{d.manufacturer_hint || <span className="text-faint">Unknown</span>}</Td>
                      <Td title={d.firmware ? `Firmware ${d.firmware}` : undefined}>{[d.hardware, d.name].filter(Boolean).join(" · ") || <span className="text-faint">Unknown</span>}</Td>
                      <Td className="font-mono text-[12px] text-muted">{d.serial_number || "—"}</Td>
                      <Td className="font-mono text-[12px] text-muted">{d.mac || "—"}</Td>
                      <Td title={d.open_ports.length ? `Open ports: ${d.open_ports.join(", ")}` : undefined}>
                        <span className="flex flex-wrap gap-1">
                          {d.source
                            .split(",")
                            .map((x) => x.trim())
                            .filter(Boolean)
                            .map((x) => (
                              <Badge key={x} tone={x === "range-scan" ? "neutral" : "info"}>
                                {SOURCE_LABEL[x] ?? x}
                              </Badge>
                            ))}
                          {d.onvif && !d.source.includes("ws-discovery") && <Badge tone="ok">ONVIF</Badge>}
                        </span>
                      </Td>
                      <Td className="text-right">
                        {d.registered ? (
                          <span className="text-xs text-muted">Already added</span>
                        ) : (
                          <Button size="sm" variant="tonal" onClick={() => onAdd(d)}>
                            Add
                          </Button>
                        )}
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </Table>
            )}
          </div>
        )}
      </div>
    </Modal>
  );
}

// ---- places (groups) -----------------------------------------------------------

export function GroupDialog({ group, groups, parentId, onSaved, onClose }: { group: DeviceGroup | null; groups: DeviceGroup[]; parentId: number | null; onSaved: (g: DeviceGroup) => void; onClose: () => void }) {
  const [name, setName] = useState(group?.name ?? "");
  const [kind, setKind] = useState(group?.kind ?? "building");
  const [parent, setParent] = useState<number | null>(group ? group.parent_id : parentId);
  const [busy, setBusy] = useState(false);
  const save = async () => {
    setBusy(true);
    const input = { name: name.trim(), kind, parent_id: parent, sort_order: group?.sort_order ?? 0 };
    const saved = await attempt(() => (group ? api.updateGroup(group.id, input) : api.createGroup(input)), group ? "Place updated." : "Place created.");
    setBusy(false);
    if (saved) onSaved(saved);
  };
  return (
    <Modal
      title={group ? "Edit place" : "New place"}
      onClose={onClose}
      width={420}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" busy={busy} disabled={name.trim() === ""} onClick={() => void save()}>
            Save
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <p className="text-[13px] text-muted">A place is where devices and cameras are, for example a block, a hostel, a floor or the main gate.</p>
        <Field label="Name" required>
          <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="e.g. Academic Block A" maxLength={128} />
        </Field>
        <Field label="Type">
          <Select value={kind} onChange={(e) => setKind(e.target.value)}>
            {GROUP_KINDS.map((k) => (
              <option key={k} value={k}>
                {k.charAt(0).toUpperCase() + k.slice(1)}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="Inside">
          <Select value={parent ?? ""} onChange={(e) => setParent(e.target.value === "" ? null : Number(e.target.value))}>
            <option value="">Top level</option>
            {groupOptions(groups.filter((g) => g.id !== group?.id)).map((g) => (
              <option key={g.id} value={g.id}>
                {g.label}
              </option>
            ))}
          </Select>
        </Field>
      </div>
    </Modal>
  );
}

// ---- channels ------------------------------------------------------------------

export function ChannelDialog({ device, channel, nextNumber, onSaved, onClose }: { device: Device; channel: Channel | null; nextNumber: number; onSaved: () => void; onClose: () => void }) {
  const [form, setForm] = useState<ChannelInput>(
    channel
      ? {
          channel_number: channel.channel_number,
          name: channel.name,
          enabled: channel.enabled,
          main_stream_url: channel.main_stream_url,
          sub_stream_url: channel.sub_stream_url,
          onvif_main_token: channel.onvif_main_token,
          onvif_sub_token: channel.onvif_sub_token,
          ptz_capable: channel.ptz_capable,
        }
      : { channel_number: nextNumber, name: "", enabled: true, main_stream_url: "", sub_stream_url: "" },
  );
  const [busy, setBusy] = useState(false);
  const set = <K extends keyof ChannelInput>(key: K, value: ChannelInput[K]) => setForm((f) => ({ ...f, [key]: value }));

  const save = async () => {
    setBusy(true);
    const ok = await attempt(() => (channel ? api.updateChannel(channel.id, form) : api.createChannel(device.id, form)), channel ? "Camera updated." : "Camera added.");
    setBusy(false);
    if (ok) onSaved();
  };

  return (
    <Modal
      title={channel ? `Edit ${channel.name}` : `Add camera to ${device.name}`}
      onClose={onClose}
      width={580}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" busy={busy} disabled={form.name.trim() === ""} onClick={() => void save()}>
            Save
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-4 gap-3">
        <Field label="Number">
          <Input type="number" min={1} value={form.channel_number} onChange={(e) => set("channel_number", Number(e.target.value))} />
        </Field>
        <div className="col-span-3">
          <Field label="Name" required>
            <Input value={form.name} onChange={(e) => set("name", e.target.value)} placeholder="e.g. Entrance" maxLength={128} />
          </Field>
        </div>
        <div className="col-span-4">
          <Field label="Main stream address" hint="rtsp://host:port/path — without user name or password (they come from the device).">
            <Input value={form.main_stream_url} onChange={(e) => set("main_stream_url", e.target.value)} spellCheck={false} placeholder={`rtsp://${device.host}:${device.rtsp_port}/...`} />
          </Field>
        </div>
        <div className="col-span-4">
          <Field label="Sub stream address (optional)" hint="Used in multi-camera grids to save bandwidth and decoding capacity.">
            <Input value={form.sub_stream_url} onChange={(e) => set("sub_stream_url", e.target.value)} spellCheck={false} />
          </Field>
        </div>
        <div className="col-span-4">
          <Checkbox label="Enabled" checked={form.enabled} onChange={(e) => set("enabled", e.target.checked)} />
        </div>
      </div>
    </Modal>
  );
}

export function GenerateDialog({ device, onDone, onClose }: { device: Device; onDone: () => void; onClose: () => void }) {
  const [count, setCount] = useState(16);
  const [busy, setBusy] = useState(false);
  return (
    <Modal
      title="Generate channels"
      onClose={onClose}
      width={420}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="filled"
            busy={busy}
            disabled={!(count >= 1 && count <= 4096)}
            onClick={async () => {
              setBusy(true);
              const r = await attempt(() => api.generateChannels(device.id, 1, count));
              setBusy(false);
              if (r) {
                useApp.getState().toast("success", `${r.added} channel(s) added, ${r.updated} refreshed.`);
                onDone();
              }
            }}
          >
            Generate
          </Button>
        </>
      }
    >
      <Field label="Number of channels on this recorder" hint="Channels 1 to this number are registered using the manufacturer's RTSP address scheme. Existing channels keep their names.">
        <Input type="number" min={1} max={4096} value={count} onChange={(e) => setCount(Number(e.target.value))} />
      </Field>
    </Modal>
  );
}
