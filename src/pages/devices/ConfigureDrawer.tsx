// "Configure" drawer: one device's details, why it is offline, its clock,
// and its channels (cameras). After a device is added it shows the
// background channel import until the backend reports a result.

import { KeyRound, Pencil, Plus, RefreshCw, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { api, type Channel, type Device, type DeviceGroup } from "../../services/api";
import { deviceKindLabel, driverLabel, formatDateTime, formatRelative } from "../../services/format";
import { attempt, useApp } from "../../services/store";
import { usePolling } from "../../hooks";
import { Badge, Button, Confirm, cx, Drawer, EmptyState, IconButton, Notice, Spinner, Status } from "../../components/ui";
import { ChannelDialog, GenerateDialog } from "./dialogs";
import { displayStatus, formatSkew, groupPath } from "./model";

const IMPORT_WAIT_MS = 90_000;

export function ConfigureDrawer({
  device,
  groups,
  canManage,
  importing,
  onEdit,
  onEditCredentials,
  onChanged,
  onClose,
}: {
  device: Device;
  groups: DeviceGroup[];
  canManage: boolean;
  /** True right after the device was added: show the background import. */
  importing: boolean;
  onEdit: () => void;
  onEditCredentials: () => void;
  onChanged: () => void;
  onClose: () => void;
}) {
  const [waiting, setWaiting] = useState(importing);
  const channels = usePolling(() => api.listChannels(device.id), waiting ? 2000 : 10_000, [device.id]);
  const [channelDialog, setChannelDialog] = useState<{ channel: Channel | null } | null>(null);
  const [remove, setRemove] = useState<Channel | null>(null);
  const [generate, setGenerate] = useState(false);
  const [probing, setProbing] = useState(false);
  const refresh = () => {
    void channels.reload();
    onChanged();
  };

  // Stop showing "importing" once the backend has a result: channels exist,
  // or the device reports an error / rejected login, or after a time limit.
  const count = channels.data?.length ?? 0;
  const failed = device.status === "error" || device.status === "auth_failed";
  useEffect(() => {
    if (!waiting) return;
    if (count > 0 || failed) setWaiting(false);
    const t = window.setTimeout(() => setWaiting(false), IMPORT_WAIT_MS);
    return () => window.clearTimeout(t);
  }, [waiting, count, failed]);

  const probe = async () => {
    setProbing(true);
    const r = await attempt(() => api.probeDevice(device.id));
    setProbing(false);
    if (r) {
      useApp.getState().toast("success", `Read from ${device.name}: ${r.added} channel(s) added, ${r.updated} refreshed.`);
      refresh();
    }
  };

  const nextNumber = (channels.data ?? []).reduce((max, c) => Math.max(max, c.channel_number), 0) + 1;
  const templated = device.driver === "dahua" || device.driver === "hikvision";
  const skew = formatSkew(device.clock_skew_secs);
  const place = groupPath(groups, device.group_id);
  const placeName = (id: number | null | undefined) => (id === null || id === undefined ? "" : groupPath(groups, id));

  return (
    <Drawer title={device.name} onClose={onClose} width={420}>
      <div className="-mx-1 grid gap-3">
        <div className="rounded-[12px] border border-line bg-c-lowest p-3">
          <div className="flex items-center gap-2">
            <Status status={displayStatus(device)} label={device.enabled ? undefined : "Disabled"} />
            {device.last_seen_at && <span className="text-[11px] text-faint">last seen {formatRelative(device.last_seen_at)}</span>}
          </div>
          {device.status_detail && (
            <p data-selectable className={cx("mt-1.5 text-[13px]", device.status === "online" ? "text-muted" : "text-fg")}>
              {device.status_detail}
            </p>
          )}
          {device.status === "auth_failed" && canManage && (
            <div className="mt-2.5 flex items-center gap-2">
              <span className="flex-1 text-xs text-muted">Sentravue will not try again until the credentials are changed, so the account is not locked.</span>
              <Button size="sm" variant="filled" icon={<KeyRound size={13} />} onClick={onEditCredentials}>
                Edit credentials
              </Button>
            </div>
          )}
        </div>

        <dl className="grid grid-cols-[112px_1fr] gap-x-3 gap-y-1.5 px-1 text-[13px]">
          <dt className="text-faint">Type</dt>
          <dd>{deviceKindLabel(device.kind)}</dd>
          <dt className="text-faint">Integration</dt>
          <dd>{driverLabel(device.driver)}</dd>
          <dt className="text-faint">IP address</dt>
          <dd data-selectable className="tabular">
            {device.host}
          </dd>
          <dt className="text-faint">Ports</dt>
          <dd className="tabular">
            HTTP {device.http_port} · RTSP {device.rtsp_port}
          </dd>
          <dt className="text-faint">Location</dt>
          <dd>{place || <span className="text-faint">Not set</span>}</dd>
          {device.notes && (
            <>
              <dt className="text-faint">Detail / notes</dt>
              <dd data-selectable>{device.notes}</dd>
            </>
          )}
          <dt className="text-faint">Model</dt>
          <dd data-selectable>{[device.manufacturer, device.model].filter(Boolean).join(" ") || <span className="text-faint">Not read yet</span>}</dd>
          <dt className="text-faint">Firmware</dt>
          <dd data-selectable>{device.firmware || <span className="text-faint">Not read yet</span>}</dd>
          <dt className="text-faint">Serial number</dt>
          <dd data-selectable className="tabular">
            {device.serial_number || <span className="text-faint">Not read yet</span>}
          </dd>
          <dt className="text-faint">Clock</dt>
          <dd>
            {skew ? (
              <span className={skew.warn ? "text-warn" : undefined} title={device.clock_checked_at ? `Checked ${formatDateTime(device.clock_checked_at)}` : undefined}>
                {skew.text} {skew.warn ? "· differs from this computer by 30 s or more" : "· in step with this computer"}
              </span>
            ) : (
              <span className="text-faint">Not checked</span>
            )}
          </dd>
          <dt className="text-faint">Credentials</dt>
          <dd>
            {device.username || "No user name"} · {device.has_password ? "password stored (encrypted)" : "no password"}
          </dd>
        </dl>

        {canManage && (
          <div className="flex flex-wrap gap-1.5 border-y border-line py-3">
            <Button size="sm" variant="tonal" icon={<Pencil size={13} />} onClick={onEdit}>
              Edit
            </Button>
            {device.driver !== "rtsp" && (
              <Button size="sm" variant="tonal" busy={probing} icon={<RefreshCw size={13} />} onClick={() => void probe()} title="Read identity, channels and PTZ support from the device">
                Read channels from device
              </Button>
            )}
            {templated && (
              <Button size="sm" variant="tonal" onClick={() => setGenerate(true)} title="Create channels using the manufacturer's RTSP address scheme">
                Generate channels
              </Button>
            )}
            <Button size="sm" variant="tonal" icon={<Plus size={13} />} onClick={() => setChannelDialog({ channel: null })}>
              Add channel
            </Button>
          </div>
        )}

        <h3 className="px-1 text-[13px] font-medium text-muted">Channels ({count})</h3>
        <div aria-live="polite">
          {waiting && count === 0 && <Spinner label="Reading channels from the device…" />}
          {!waiting && importing && count === 0 && failed && <Notice tone="crit">Channels were not read: {device.status_detail || "the device did not answer"}.</Notice>}
        </div>
        {channels.loading && !channels.data ? (
          <Spinner />
        ) : count === 0 ? (
          !waiting && (
            <EmptyState title="No channels registered">
              {device.driver === "rtsp" ? "Add a channel and enter its RTSP address." : "Read the channels from the device, or add them manually."}
            </EmptyState>
          )
        ) : (
          <ul className="-mx-1">
            {(channels.data ?? []).map((c) => (
              <li key={c.id} className="group flex items-center gap-2 rounded-lg px-2 py-1.5 hover:bg-c">
                <span className="tabular w-7 text-right text-xs text-faint">{c.channel_number}</span>
                <div className="min-w-0 flex-1">
                  <div className={cx("truncate text-[13px]", !c.enabled && "text-faint line-through")}>{c.name}</div>
                  <div className="truncate text-[11px] text-faint" title={c.main_stream_url}>
                    {placeName(c.group_id) ? `Place: ${placeName(c.group_id)}` : c.main_stream_url || "No stream address"}
                  </div>
                </div>
                {c.ptz_capable && <Badge tone="info">PTZ</Badge>}
                {!c.sub_stream_url && c.main_stream_url && <Badge>No sub</Badge>}
                <Status status={c.enabled ? (c.no_camera ? "no_camera" : c.status) : "disabled"} />
                {canManage && (
                  <span className="flex opacity-0 focus-within:opacity-100 group-hover:opacity-100">
                    <IconButton label={`Edit ${c.name}`} onClick={() => setChannelDialog({ channel: c })}>
                      <Pencil size={13} />
                    </IconButton>
                    <IconButton label={`Delete ${c.name}`} onClick={() => setRemove(c)}>
                      <Trash2 size={13} />
                    </IconButton>
                  </span>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>

      {channelDialog && (
        <ChannelDialog
          device={device}
          channel={channelDialog.channel}
          nextNumber={nextNumber}
          onClose={() => setChannelDialog(null)}
          onSaved={() => {
            setChannelDialog(null);
            refresh();
          }}
        />
      )}
      {remove && (
        <Confirm
          title="Delete channel"
          message={`Delete "${remove.name}"? Its live view tiles and permissions are removed. Recordings on the recorder are not affected.`}
          confirmLabel="Delete channel"
          danger
          onCancel={() => setRemove(null)}
          onConfirm={async () => {
            await attempt(() => api.deleteChannel(remove.id), "Channel deleted.");
            setRemove(null);
            refresh();
          }}
        />
      )}
      {generate && (
        <GenerateDialog
          device={device}
          onClose={() => setGenerate(false)}
          onDone={() => {
            setGenerate(false);
            refresh();
          }}
        />
      )}
    </Drawer>
  );
}
