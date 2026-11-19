// Events and alarms: history, filtering, acknowledgement.

import { BellRing, Check, CheckCheck, RefreshCw, Search } from "lucide-react";
import { useEffect, useState } from "react";
import { api, type EventFilter, type VmsEvent } from "../services/api";
import { eventKindLabel, eventPeriod, formatDateTime, RECORDER_ALARM_KINDS } from "../services/format";
import { attempt, useApp } from "../services/store";
import { usePolling } from "../hooks";
import { Button, Checkbox, Confirm, cx, EmptyState, IconButton, Input, Modal, Notice, PageHeader, Select, Spinner, Status, Table, Td, Th } from "../components/ui";

const KINDS = ["device_offline", "device_online", "device_auth_failed", "video_loss", "video_restored", "stream_error", "storage_warning", "storage_critical", "recording_error", "device_event", "clock_skew", "decoder_support", "app_recovered", "recording_missing", "recording_restored", "recorder_disk_error", "recorder_disk_full", "recorder_no_disk", "recorder_disk_ok"];
const PAGE = 200;
/** Most open events counted before asking; more than this shows as "1000+". */
const ACK_COUNT_LIMIT = 1000;

/** The question asked before "Acknowledge all". Exported for tests. */
export function acknowledgeAllQuestion(open: number, critical: number, capped: boolean, filtered: boolean): string {
  const n = capped ? `${open}+` : String(open);
  const m = capped ? `at least ${critical}` : String(critical);
  const what = `Acknowledge ${n} open event${open === 1 && !capped ? "" : "s"} (${m} critical)?`;
  return filtered ? `${what} Only events that match the filters.` : what;
}

function toIso(local: string): string | undefined {
  if (!local) return undefined;
  const d = new Date(local);
  return Number.isNaN(d.getTime()) ? undefined : d.toISOString();
}

export function EventsPage({ eventTick }: { eventTick: number }) {
  const can = useApp((s) => s.can);
  const [kind, setKind] = useState("");
  const [severity, setSeverity] = useState("");
  const [search, setSearch] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [openOnly, setOpenOnly] = useState(false);
  const [limit, setLimit] = useState(PAGE);
  const [detail, setDetail] = useState<VmsEvent | null>(null);
  const [ackAsk, setAckAsk] = useState<{ upTo: number; open: number; critical: number; capped: boolean } | null>(null);
  const [ackBusy, setAckBusy] = useState(false);

  const filter: EventFilter = {
    kind: kind || undefined,
    severity: severity || undefined,
    search: search.trim() || undefined,
    from: toIso(from),
    to: toIso(to),
    unacknowledged_only: openOnly,
    limit,
  };
  const events = usePolling(() => api.listEvents(filter), 30_000, [kind, severity, search, from, to, openOnly, limit]);

  useEffect(() => {
    if (eventTick > 0) void events.reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [eventTick]);

  const rows = events.data ?? [];
  const openCount = rows.filter((e) => !e.acknowledged_at).length;

  const acknowledge = async (e: VmsEvent) => {
    const updated = await attempt(() => api.acknowledgeEvent(e.id));
    if (updated) {
      events.setData(rows.map((r) => (r.id === updated.id ? updated : r)));
      setDetail((d) => (d?.id === updated.id ? updated : d));
    }
  };

  // "Acknowledge all" covers what the filters show (type, severity, search, dates).
  const ackFilter = { kind: filter.kind, severity: filter.severity, search: filter.search, from: filter.from, to: filter.to };
  const filtered = Object.values(ackFilter).some((v) => v !== undefined);
  const askAcknowledgeAll = async () => {
    const open = await attempt(() => api.listEvents({ ...ackFilter, unacknowledged_only: true, limit: ACK_COUNT_LIMIT }));
    if (!open) return;
    if (open.length === 0) {
      useApp.getState().toast("info", "No open events match the filters.");
      return;
    }
    setAckAsk({
      upTo: open.reduce((max, e) => Math.max(max, e.id), 0),
      open: open.length,
      critical: open.filter((e) => e.severity === "critical").length,
      capped: open.length >= ACK_COUNT_LIMIT,
    });
  };

  const acknowledgeAll = async () => {
    if (!ackAsk) return;
    setAckBusy(true);
    const n = await attempt(() => api.acknowledgeMatchingEvents(ackAsk.upTo, ackFilter));
    setAckBusy(false);
    setAckAsk(null);
    if (n !== undefined) {
      useApp.getState().toast("success", `${n} event(s) acknowledged.`);
      void events.reload();
    }
  };

  return (
    <>
      <PageHeader
        icon={<BellRing size={22} />}
        title="Events & Alerts"
        description={events.data ? `${rows.length} shown · ${openCount} unacknowledged in this list` : undefined}
        actions={
          <>
            {can("events.acknowledge") && can("channels.all") && (
              <Button icon={<CheckCheck size={14} />} disabled={openCount === 0} onClick={() => void askAcknowledgeAll()}>
                Acknowledge all
              </Button>
            )}
            <IconButton label="Refresh" onClick={() => void events.reload()}>
              <RefreshCw size={15} />
            </IconButton>
          </>
        }
      />
      <div className="flex flex-wrap items-center gap-2 border-b border-line bg-surface px-3 py-2">
        <div className="relative w-56">
          <Search size={14} className="pointer-events-none absolute left-2 top-1/2 -translate-y-1/2 text-faint" aria-hidden />
          <Input value={search} onChange={(e) => setSearch(e.target.value)} placeholder="Search message or camera" aria-label="Search events" className="!h-7 pl-7" />
        </div>
        <Select aria-label="Event type" className="!h-7 w-40 text-xs" value={kind} onChange={(e) => setKind(e.target.value)}>
          <option value="">All types</option>
          <optgroup label="System">
            {KINDS.map((k) => (
              <option key={k} value={k}>
                {eventKindLabel(k)}
              </option>
            ))}
          </optgroup>
          <optgroup label="Recorder alarms">
            {RECORDER_ALARM_KINDS.map((k) => (
              <option key={k} value={k}>
                {eventKindLabel(k)}
              </option>
            ))}
          </optgroup>
        </Select>
        <Select aria-label="Severity" className="!h-7 w-32 text-xs" value={severity} onChange={(e) => setSeverity(e.target.value)}>
          <option value="">All severities</option>
          <option value="critical">Critical</option>
          <option value="warning">Warning</option>
          <option value="info">Information</option>
        </Select>
        <label className="flex items-center gap-1.5 text-xs text-muted">
          From
          <Input type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} className="!h-7 w-44 text-xs" />
        </label>
        <label className="flex items-center gap-1.5 text-xs text-muted">
          To
          <Input type="datetime-local" value={to} onChange={(e) => setTo(e.target.value)} className="!h-7 w-44 text-xs" />
        </label>
        <Checkbox label="Unacknowledged only" checked={openOnly} onChange={(e) => setOpenOnly(e.target.checked)} />
      </div>

      {events.loading && !events.data ? (
        <Spinner label="Loading events" />
      ) : events.error && !events.data ? (
        <div className="p-4"><Notice tone="crit">{events.error}</Notice></div>
      ) : rows.length === 0 ? (
        <EmptyState title="No events">No event matches the current filters.</EmptyState>
      ) : (
        <Table className="flex-1">
          <thead>
            <tr>
              <Th>Time</Th>
              <Th>Severity</Th>
              {/* On narrow windows Type and Period are left out (both are in the
                  event's details), as Devices does with Clock and Location. */}
              <Th className="hidden xl:table-cell">Type</Th>
              <Th>Source</Th>
              <Th className="w-full">Message</Th>
              <Th className="hidden 2xl:table-cell">Period</Th>
              <Th>State</Th>
              <Th />
            </tr>
          </thead>
          <tbody>
            {rows.map((e) => (
              <tr key={e.id} tabIndex={0} onClick={() => setDetail(e)} onKeyDown={(k) => k.key === "Enter" && setDetail(e)} className={cx("cursor-pointer hover:bg-surface-2", !e.acknowledged_at && e.severity === "critical" && "bg-crit/5")}>
                <Td className="tabular whitespace-nowrap text-muted">{formatDateTime(e.occurred_at)}</Td>
                <Td>
                  <Status status={e.severity} />
                </Td>
                <Td className="hidden whitespace-nowrap xl:table-cell">{eventKindLabel(e.kind)}</Td>
                {/* A cell ignores max-width; the inner block truncates. The message
                    takes the width that is left (max-w-0 + w-full), so a long one
                    cannot push Acknowledge off the right edge. */}
                <Td className="text-muted">
                  <div className="max-w-48 truncate">{e.channel_name ?? e.device_name ?? "System"}</div>
                </Td>
                <Td className="w-full max-w-0" title={e.message}>
                  <div className="truncate">{e.message}</div>
                </Td>
                <Td className="tabular hidden whitespace-nowrap text-xs text-muted 2xl:table-cell">{eventPeriod(e) ?? ""}</Td>
                <Td className="whitespace-nowrap text-xs">{e.acknowledged_at ? <span className="text-muted" title={e.acknowledged_by_name ? `By ${e.acknowledged_by_name}, ${formatDateTime(e.acknowledged_at)}` : undefined}>Acknowledged</span> : <span className="font-medium text-warn">Open</span>}</Td>
                <Td className="text-right">
                  {!e.acknowledged_at && can("events.acknowledge") && (
                    <IconButton
                      label="Acknowledge"
                      onClick={(ev) => {
                        ev.stopPropagation();
                        void acknowledge(e);
                      }}
                    >
                      <Check size={14} />
                    </IconButton>
                  )}
                </Td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
      {rows.length >= limit && (
        <div className="border-t border-line bg-surface p-2 text-center">
          <Button size="sm" onClick={() => setLimit((l) => Math.min(1000, l + PAGE))} disabled={limit >= 1000}>
            {limit >= 1000 ? "Narrow the filters to see older events" : "Show more"}
          </Button>
        </div>
      )}

      {detail && (
        <Modal
          title={eventKindLabel(detail.kind)}
          onClose={() => setDetail(null)}
          width={520}
          footer={
            <>
              {!detail.acknowledged_at && can("events.acknowledge") && (
                <Button variant="primary" icon={<Check size={14} />} onClick={() => void acknowledge(detail)}>
                  Acknowledge
                </Button>
              )}
              {/* Focus starts on Close, so Enter never acknowledges by accident. */}
              <Button data-autofocus onClick={() => setDetail(null)}>
                Close
              </Button>
            </>
          }
        >
          <dl className="grid grid-cols-[120px_1fr] gap-x-3 gap-y-2 text-[13px]">
            <dt className="text-muted">Time</dt>
            <dd className="tabular">{formatDateTime(detail.occurred_at)}</dd>
            <dt className="text-muted">Severity</dt>
            <dd>
              <Status status={detail.severity} />
            </dd>
            <dt className="text-muted">Device</dt>
            <dd>{detail.device_name ?? "–"}</dd>
            <dt className="text-muted">Camera</dt>
            <dd>{detail.channel_name ?? "–"}</dd>
            <dt className="text-muted">Reported by</dt>
            <dd>{detail.source}</dd>
            <dt className="text-muted">Message</dt>
            <dd data-selectable>{detail.message}</dd>
            {eventPeriod(detail) && (
              <>
                <dt className="text-muted">Period</dt>
                <dd className="tabular">{eventPeriod(detail)}</dd>
              </>
            )}
            <dt className="text-muted">Details</dt>
            <dd data-selectable className="break-all font-mono text-xs text-muted">
              {detail.details}
            </dd>
            <dt className="text-muted">Acknowledged</dt>
            <dd>{detail.acknowledged_at ? `${formatDateTime(detail.acknowledged_at)}${detail.acknowledged_by_name ? ` by ${detail.acknowledged_by_name}` : ""}` : "Not yet"}</dd>
          </dl>
        </Modal>
      )}
      {ackAsk && (
        <Confirm
          title="Acknowledge all"
          message={acknowledgeAllQuestion(ackAsk.open, ackAsk.critical, ackAsk.capped, filtered)}
          confirmLabel="Acknowledge"
          busy={ackBusy}
          onCancel={() => setAckAsk(null)}
          onConfirm={() => void acknowledgeAll()}
        />
      )}
    </>
  );
}
