// Device time: set the recorders' clocks from this computer now, or point
// them at an NTP server. Data: sync_device_time, enable_device_ntp. These
// use the vendors' published APIs and have not yet been tried on the site's
// recorders, so results are reported exactly as the backend returns them.

import { Clock } from "lucide-react";
import { useEffect, useState } from "react";
import { api, errorMessage, type Device, type NtpOutcome, type TimeSyncReport } from "../../services/api";
import { Button, cx, Field, Input, Modal, Notice, SegmentedControl, Spinner, Status, Table, Td, Th } from "../../components/ui";
import { formatSkew, validHost } from "./model";

/** Devices whose clock Sentravue can set (Dahua and Hikvision, enabled). */
export function timeCapable(d: Pick<Device, "driver" | "enabled">): boolean {
  return d.enabled && (d.driver === "dahua" || d.driver === "hikvision");
}

const skewText = (s: number | null) => formatSkew(s)?.text ?? "—";

/** The device whose clock differs most from this computer's (last check), if any is known. Exported for tests. */
export function largestSkew(devices: Array<Pick<Device, "name" | "clock_skew_secs">>): { name: string; secs: number } | null {
  let best: { name: string; secs: number } | null = null;
  for (const d of devices) {
    if (d.clock_skew_secs === null || d.clock_skew_secs === undefined) continue;
    if (!best || Math.abs(d.clock_skew_secs) > Math.abs(best.secs)) best = { name: d.name, secs: d.clock_skew_secs };
  }
  return best;
}

export function TimeSyncDialog({ devices, selectedIds, onDone, onClose }: { devices: Device[]; selectedIds: number[]; onDone: () => void; onClose: () => void }) {
  const capable = devices.filter(timeCapable);
  const selectedCapable = capable.filter((d) => selectedIds.includes(d.id));
  const [mode, setMode] = useState<"now" | "ntp">("now");
  const [scope, setScope] = useState<"selected" | "all">(selectedCapable.length > 0 ? "selected" : "all");
  const [server, setServer] = useState("");
  const [interval, setInterval] = useState(60);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<TimeSyncReport | null>(null);
  const [ntp, setNtp] = useState<NtpOutcome[] | null>(null);
  const targets = scope === "selected" ? selectedCapable : capable;
  // This computer's clock, and the device furthest from it (last check).
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const t = window.setInterval(() => setNow(new Date()), 1000);
    return () => window.clearInterval(t);
  }, []);
  const worst = largestSkew(capable);
  const serverOk = validHost(server);
  const intervalOk = Number.isInteger(interval) && interval >= 1 && interval <= 1440;

  const run = async () => {
    setBusy(true);
    setError(null);
    setReport(null);
    setNtp(null);
    try {
      if (mode === "now") {
        // An empty list asks the backend for every enabled Dahua / Hikvision device.
        setReport(await api.syncDeviceTime(scope === "all" ? [] : targets.map((d) => d.id)));
      } else {
        setNtp(await api.enableDeviceNtp(targets.map((d) => d.id), server.trim(), interval));
      }
      onDone();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const done = report !== null || ntp !== null;

  return (
    <Modal
      title="Device time"
      icon={<Clock size={20} className="text-accent" aria-hidden />}
      onClose={onClose}
      width={700}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            {done ? "Close" : "Cancel"}
          </Button>
          {!done && (
            <Button variant="filled" busy={busy} disabled={targets.length === 0 || (mode === "ntp" && (!serverOk || !intervalOk))} onClick={() => void run()}>
              {mode === "now" ? `Set time on ${targets.length} device(s)` : `Use NTP on ${targets.length} device(s)`}
            </Button>
          )}
        </>
      }
    >
      <div className="grid gap-3">
        {!done && (
          <>
            <div className="flex flex-wrap gap-x-6 gap-y-1 text-[13px]">
              <span>
                <span className="text-muted">This computer: </span>
                <span className="tabular font-medium">{now.toLocaleString([], { dateStyle: "medium", timeStyle: "medium" })}</span>
              </span>
              <span>
                <span className="text-muted">Largest difference: </span>
                {worst ? (
                  <span className={cx("tabular font-medium", Math.abs(worst.secs) >= 30 && "text-warn")}>
                    {skewText(worst.secs)} ({worst.name})
                  </span>
                ) : (
                  <span className="text-faint">not checked yet</span>
                )}
              </span>
            </div>
            <SegmentedControl
              label="How to set the time"
              value={mode}
              onChange={setMode}
              options={[
                { id: "now", label: "Set from this computer now" },
                { id: "ntp", label: "Use an NTP server" },
              ]}
            />
            <SegmentedControl
              label="Which devices"
              size="sm"
              value={scope}
              onChange={setScope}
              options={[
                { id: "selected", label: `Selected (${selectedCapable.length})`, disabled: selectedCapable.length === 0 },
                { id: "all", label: `All Dahua and Hikvision (${capable.length})` },
              ]}
            />
            {mode === "ntp" && (
              <div className="grid grid-cols-[1fr_160px] gap-2.5">
                <Field label="NTP server" required error={server && !serverOk ? "Enter a host name or IP address." : undefined} hint="Host name or IP address the recorders can reach.">
                  <Input value={server} onChange={(e) => setServer(e.target.value)} placeholder="e.g. 192.0.2.1 or time.windows.com" spellCheck={false} />
                </Field>
                <Field label="Check every (minutes)" error={!intervalOk ? "1 to 1440." : undefined}>
                  <Input type="number" min={1} max={1440} value={interval} onChange={(e) => setInterval(Number(e.target.value))} />
                </Field>
              </div>
            )}
            <Notice tone="neutral">
              {mode === "now"
                ? "Each device is set to this computer's time and read back; it counts as synced only if the read-back agrees within 3 seconds. Up to 8 devices are set at once; this can take several seconds."
                : "Each device is told to take its time from this server. A daily automatic sync can also be switched on in Settings → General (Daily device time sync)."}{" "}
              Uses the manufacturers' published interfaces; not yet tried on this site's recorders.
            </Notice>
            {capable.length === 0 && <Notice tone="warn">No enabled Dahua or Hikvision devices. Other integrations do not support setting the time.</Notice>}
          </>
        )}

        <div aria-live="polite">
          {busy && <Spinner label={mode === "now" ? `Setting the time on ${targets.length} device(s)…` : `Sending the NTP server to ${targets.length} device(s)…`} />}
          {error && <Notice tone="crit">Not done: {error}</Notice>}
          {report && (
            <Notice tone={report.failed === 0 ? "ok" : report.synced === 0 ? "crit" : "warn"}>
              {report.synced} synced, {report.failed} not synced.
            </Notice>
          )}
          {ntp && (
            <Notice tone={ntp.every((r) => r.ok) ? "ok" : "warn"}>
              {ntp.filter((r) => r.ok).length} accepted the NTP server, {ntp.filter((r) => !r.ok).length} did not.
            </Notice>
          )}
        </div>

        {report && report.results.length > 0 && (
          <Table className="max-h-[42vh] rounded-[12px] border border-line">
            <thead>
              <tr>
                <Th>Device</Th>
                <Th>Before</Th>
                <Th>After</Th>
                <Th>Result</Th>
              </tr>
            </thead>
            <tbody>
              {report.results.map((r) => (
                <tr key={r.device_id}>
                  <Td className="font-medium">{r.name}</Td>
                  <Td className="tabular">{skewText(r.skew_before)}</Td>
                  <Td className="tabular">{skewText(r.skew_after)}</Td>
                  <Td>
                    <Status
                      status={r.synced ? "complete" : "error"}
                      label={r.unchanged ? "Already in sync (not changed)" : r.synced ? "Synced" : "Not synced"}
                    />
                    {r.error && (
                      <div data-selectable className="text-[11px] text-faint">
                        {r.error}
                      </div>
                    )}
                  </Td>
                </tr>
              ))}
            </tbody>
          </Table>
        )}
        {ntp && ntp.length > 0 && (
          <Table className="max-h-[42vh] rounded-[12px] border border-line">
            <thead>
              <tr>
                <Th>Device</Th>
                <Th>Result</Th>
              </tr>
            </thead>
            <tbody>
              {ntp.map((r) => (
                <tr key={r.device_id}>
                  <Td className="font-medium">{r.name}</Td>
                  <Td>
                    <Status status={r.ok ? "complete" : "error"} label={r.ok ? "Accepted" : "Refused"} />
                    {r.error && (
                      <div data-selectable className="text-[11px] text-faint">
                        {r.error}
                      </div>
                    )}
                  </Td>
                </tr>
              ))}
            </tbody>
          </Table>
        )}
      </div>
    </Modal>
  );
}
