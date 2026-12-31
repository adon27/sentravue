// Right-side drawer of the Device Manager: Manual Add (and edit) and Batch
// Import. Success is shown only after the backend confirms; errors from the
// backend are shown in the drawer, next to the form, as well as in a
// snackbar.

import { CheckCircle2, FileUp, MapPin, Plug, Plus, Trash2, Upload, XCircle } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api, errorMessage, MAX_PASSWORD_TRIES, type Device, type DeviceDriver, type DeviceGroup, type DeviceInput, type DeviceKind, type ImportResult, type TestResult, type VendorImportResult } from "../../services/api";
import { deviceKindLabel, driverLabel } from "../../services/format";
import { useApp } from "../../services/store";
import { Badge, Button, Checkbox, Confirm, cx, Drawer, Field, IconButton, Input, Notice, PasswordInput, SegmentedControl, Select, Status } from "../../components/ui";
import { GroupDialog, groupOptions } from "./dialogs";
import { validateDevice, type FormErrors } from "./model";

const KINDS: DeviceKind[] = ["nvr", "dvr", "hybrid_dvr", "ip_camera"];
const DRIVERS: DeviceDriver[] = ["dahua", "hikvision", "onvif", "rtsp"];

/** Short hint under the Integration field. */
const DRIVER_HELP: Record<DeviceDriver, string> = {
  auto: "Finds the brand by itself. Cameras are read after adding.",
  onvif: "Standard. Cameras and PTZ are read from the device.",
  hikvision: "Hikvision. Cameras are read after adding.",
  dahua: "Dahua. Cameras are read after adding.",
  rtsp: "Any camera. You type each stream address. No PTZ.",
};

export function emptyDevice(groupId: number | null): DeviceInput {
  return {
    name: "",
    // Both are read from the device, as in SmartPSS; "nvr" is replaced
    // after the first login.
    kind: "nvr",
    driver: "auto",
    host: "",
    http_port: 80,
    rtsp_port: 554,
    use_https: false,
    username: "admin",
    password: "",
    rtsp_transport: "tcp",
    group_id: groupId,
    enabled: true,
    notes: "",
    manufacturer: "",
    model: "",
  };
}

export function toDeviceInput(d: Device): DeviceInput {
  return {
    name: d.name,
    kind: d.kind,
    driver: d.driver,
    host: d.host,
    http_port: d.http_port,
    rtsp_port: d.rtsp_port,
    use_https: d.use_https,
    username: d.username,
    password: null,
    rtsp_transport: d.rtsp_transport,
    group_id: d.group_id,
    enabled: d.enabled,
    notes: d.notes,
    manufacturer: d.manufacturer,
    model: d.model,
  };
}

export interface DrawerState {
  device: Device | null;
  initial: DeviceInput;
  tab: "manual" | "batch";
  /** Open with the user name field focused (fix for "login rejected"). */
  focus?: "credentials";
}

export function DeviceDrawer({
  state,
  groups,
  onGroupsChanged,
  onSaved,
  onImported,
  onClose,
}: {
  state: DrawerState;
  groups: DeviceGroup[];
  onGroupsChanged: () => void;
  onSaved: (device: Device, isNew: boolean) => void;
  onImported: () => void;
  onClose: () => void;
}) {
  const isNew = state.device === null;
  const [tab, setTab] = useState<"manual" | "batch">(isNew ? state.tab : "manual");
  const [form, setForm] = useState<DeviceInput>(state.initial);
  const [passwordTouched, setPasswordTouched] = useState(isNew);
  const [touched, setTouched] = useState<Set<string>>(new Set());
  const [submitted, setSubmitted] = useState(false);
  const [test, setTest] = useState<TestResult | null>(null);
  const [testError, setTestError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [busy, setBusy] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [newPlace, setNewPlace] = useState(false);
  const [askDiscard, setAskDiscard] = useState(false);
  const userRef = useRef<HTMLInputElement>(null);
  const set = <K extends keyof DeviceInput>(key: K, value: DeviceInput[K]) => {
    setForm((f) => ({ ...f, [key]: value }));
    setSaveError(null);
    if (key === "host" || key === "http_port" || key === "rtsp_port" || key === "username" || key === "password" || key === "driver") setTest(null);
  };
  const touch = (k: string) => setTouched((t) => new Set(t).add(k));

  useEffect(() => {
    if (state.focus === "credentials") {
      userRef.current?.focus();
      userRef.current?.select();
    }
  }, [state.focus]);

  const errors = validateDevice(form, { isNew, passwordTouched });
  const shown = (k: keyof FormErrors) => (submitted || touched.has(k) ? errors[k] : undefined);
  const valid = Object.keys(errors).length === 0;

  const runTest = async () => {
    setTesting(true);
    setTest(null);
    setTestError(null);
    try {
      setTest(
        await api.testConnection({
          device_id: state.device?.id ?? null,
          driver: form.driver,
          host: form.host.trim(),
          http_port: form.http_port,
          rtsp_port: form.rtsp_port,
          use_https: form.use_https,
          username: form.username,
          password: passwordTouched ? form.password : null,
        }),
      );
    } catch (e) {
      setTestError(errorMessage(e));
    } finally {
      setTesting(false);
    }
  };

  const save = async () => {
    setSubmitted(true);
    if (!valid) return;
    setBusy(true);
    setSaveError(null);
    const input = { ...form, name: form.name.trim(), host: form.host.trim(), password: passwordTouched ? form.password : null };
    try {
      const saved = state.device ? await api.updateDevice(state.device.id, input) : await api.createDevice(input);
      useApp.getState().toast("success", isNew ? `${saved.name} added. Reading its channels…` : `${saved.name} updated.`);
      onSaved(saved, isNew);
    } catch (e) {
      // Shown in the drawer and as a snackbar; the form keeps its values.
      const msg = errorMessage(e);
      setSaveError(msg);
      useApp.getState().toast("error", msg);
    } finally {
      setBusy(false);
    }
  };

  // Closing with unsaved changes asks first.
  const dirty = tab === "manual" && JSON.stringify(form) !== JSON.stringify(state.initial);
  const close = () => (dirty ? setAskDiscard(true) : onClose());

  const testTone = test ? (test.auth_failed ? "crit" : test.onvif || (test.http_reachable && test.rtsp_reachable) ? "ok" : test.rtsp_reachable || test.http_reachable ? "warn" : "crit") : "info";

  return (
    <Drawer
      title={isNew ? "Add Device" : `Edit ${state.device!.name}`}
      onClose={close}
      width={392}
      header={
        isNew ? (
          <div className="px-5 pb-1">
            <SegmentedControl
              label="How to add"
              className="w-full"
              value={tab}
              onChange={setTab}
              options={[
                { id: "manual", label: "Manual Add" },
                { id: "batch", label: "Batch Import" },
              ]}
            />
          </div>
        ) : undefined
      }
      footer={
        tab === "manual" ? (
          <>
            <Button variant="tonal" className="!h-10" onClick={close}>
              Cancel
            </Button>
            <Button variant="filled" className="!h-10" busy={busy} onClick={() => void save()}>
              {isNew ? "Add device" : "Save changes"}
            </Button>
          </>
        ) : undefined
      }
    >
      {tab === "batch" ? (
        <BatchImport groups={groups} onImported={onImported} onClose={onClose} />
      ) : (
        <form
          className="grid gap-3"
          noValidate
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <Field label="Device name" required error={shown("name")}>
            <Input value={form.name} onChange={(e) => set("name", e.target.value)} onBlur={() => touch("name")} aria-invalid={!!shown("name")} placeholder="e.g. Library NVR" maxLength={128} />
          </Field>
          <div className="grid grid-cols-2 gap-2.5">
            {isNew ? (
              <Field label="Device type" hint="Read from the device after adding.">
                <Input value="Detected automatically" readOnly disabled />
              </Field>
            ) : (
              <Field label="Device type" required>
                <Select value={form.kind} onChange={(e) => set("kind", e.target.value as DeviceKind)}>
                  {KINDS.map((k) => (
                    <option key={k} value={k}>
                      {deviceKindLabel(k)}
                    </option>
                  ))}
                </Select>
              </Field>
            )}
            <Field label="Integration" required hint={DRIVER_HELP[form.driver]}>
              <Select value={form.driver} onChange={(e) => set("driver", e.target.value as DeviceDriver)}>
                {(isNew ? (["auto", ...DRIVERS] as DeviceDriver[]) : DRIVERS).map((d) => (
                  <option key={d} value={d}>
                    {d === "auto" ? "Automatic (recommended)" : driverLabel(d).replace(" (RTSP + ONVIF)", "")}
                  </option>
                ))}
              </Select>
            </Field>
          </div>
          <Field label="IP address or host name" required error={shown("host")}>
            <Input value={form.host} onChange={(e) => set("host", e.target.value)} onBlur={() => touch("host")} aria-invalid={!!shown("host")} placeholder="e.g. 192.0.2.32" spellCheck={false} inputMode="url" />
          </Field>
          <div className="grid grid-cols-2 gap-2.5">
            <Field label="HTTP port" required error={shown("http_port")}>
              <Input type="number" min={1} max={65535} value={form.http_port} onChange={(e) => set("http_port", Number(e.target.value))} onBlur={() => touch("http_port")} aria-invalid={!!shown("http_port")} />
            </Field>
            <Field label="RTSP port" required error={shown("rtsp_port")}>
              <Input type="number" min={1} max={65535} value={form.rtsp_port} onChange={(e) => set("rtsp_port", Number(e.target.value))} onBlur={() => touch("rtsp_port")} aria-invalid={!!shown("rtsp_port")} />
            </Field>
          </div>
          <div>
            <Field label="Location" hint="Where this recorder is installed. Its cameras can be placed elsewhere under Organise cameras.">
              <div className="flex gap-2">
                <Select value={form.group_id ?? ""} onChange={(e) => set("group_id", e.target.value === "" ? null : Number(e.target.value))}>
                  <option value="">Not set</option>
                  {groupOptions(groups).map((g) => (
                    <option key={g.id} value={g.id}>
                      {g.label}
                    </option>
                  ))}
                </Select>
                <IconButton label="New place" size="md" className="!rounded-[10px] border border-line-strong" onClick={() => setNewPlace(true)}>
                  <MapPin size={16} />
                </IconButton>
              </div>
            </Field>
          </div>
          <Field label="Location detail or notes">
            <Input value={form.notes} onChange={(e) => set("notes", e.target.value)} placeholder="e.g. Server room, ground floor" maxLength={2000} />
          </Field>
          <Field label="User name" required={form.driver !== "rtsp"} error={shown("username")}>
            <Input ref={userRef} value={form.username} onChange={(e) => set("username", e.target.value)} onBlur={() => touch("username")} aria-invalid={!!shown("username")} autoComplete="off" spellCheck={false} />
          </Field>
          <Field
            label="Password"
            required={isNew && form.driver !== "rtsp"}
            error={shown("password")}
            hint={!isNew && !passwordTouched ? (state.device!.has_password ? "A password is stored. Type to replace it." : "No password stored.") : "Stored encrypted on this computer."}
          >
            <PasswordInput
              value={passwordTouched ? (form.password ?? "") : ""}
              placeholder={!isNew && state.device!.has_password && !passwordTouched ? "••••••••" : "Enter password"}
              onChange={(e) => {
                setPasswordTouched(true);
                set("password", e.target.value);
              }}
              onBlur={() => touch("password")}
              aria-invalid={!!shown("password")}
              autoComplete="new-password"
            />
          </Field>
          <details className="rounded-[10px] border border-line px-3 py-2">
            <summary className="cursor-pointer text-[13px] text-muted">More options</summary>
            <div className="mt-3 grid gap-3">
              <Field label="RTSP transport" hint="TCP is reliable across VLANs and firewalls.">
                <Select value={form.rtsp_transport} onChange={(e) => set("rtsp_transport", e.target.value as "tcp" | "udp")}>
                  <option value="tcp">TCP (recommended)</option>
                  <option value="udp">UDP (local network only)</option>
                </Select>
              </Field>
              <Checkbox label="Enabled" checked={form.enabled} onChange={(e) => set("enabled", e.target.checked)} />
              <Checkbox label="Use HTTPS (accepts the device's self-signed certificate)" checked={form.use_https} onChange={(e) => set("use_https", e.target.checked)} />
            </div>
          </details>

          <section aria-label="Connection test" className="grid gap-2 rounded-[12px] border border-line bg-c-lowest p-3">
            <div className="flex items-center gap-2">
              <Plug size={16} className="text-accent" aria-hidden />
              <span className="flex-1 text-[13px] font-medium">Connection test</span>
              <Button variant="outlined" size="sm" busy={testing} disabled={!form.host.trim() || !!errors.host || !!errors.http_port || !!errors.rtsp_port} onClick={() => void runTest()}>
                Test connection
              </Button>
            </div>
            <div aria-live="polite" className="grid gap-2">
              {testing && <span className="text-xs text-muted">Contacting {form.host.trim()}…</span>}
              {testError && <Notice tone="crit">{testError}</Notice>}
              {test && (
                <>
                  <Notice tone={testTone}>{test.summary}</Notice>
                  <div className="flex flex-wrap gap-1.5">
                    <Badge tone={test.http_reachable ? "ok" : "crit"} icon={test.http_reachable ? <CheckCircle2 size={12} /> : <XCircle size={12} />}>
                      HTTP {test.http_reachable ? "open" : "closed"}
                    </Badge>
                    <Badge tone={test.rtsp_reachable ? "ok" : "crit"} icon={test.rtsp_reachable ? <CheckCircle2 size={12} /> : <XCircle size={12} />}>
                      RTSP {test.rtsp_reachable ? "open" : "closed"}
                    </Badge>
                    {test.auth_failed && <Badge tone="crit">Login rejected</Badge>}
                    {test.onvif && <Badge tone="ok">ONVIF</Badge>}
                    {test.channels_found > 0 && <Badge tone="info">{test.channels_found} channels</Badge>}
                    {test.ptz && <Badge tone="info">PTZ</Badge>}
                  </div>
                </>
              )}
              {!test && !testing && !testError && <span className="text-xs text-faint">Optional. Checks the address, ports and login before saving.</span>}
            </div>
          </section>

          {saveError && (
            <Notice tone="crit">
              Not saved: {saveError}
            </Notice>
          )}
          {submitted && !valid && <Notice tone="warn">Correct the highlighted fields.</Notice>}
          {/* Lets Enter submit the form. */}
          <button type="submit" hidden aria-hidden tabIndex={-1} />
        </form>
      )}
      {newPlace && (
        <GroupDialog
          group={null}
          groups={groups}
          parentId={null}
          onClose={() => setNewPlace(false)}
          onSaved={(g) => {
            setNewPlace(false);
            onGroupsChanged();
            set("group_id", g.id);
          }}
        />
      )}
      {askDiscard && (
        <Confirm
          title="Discard changes?"
          message="Your changes to this device are not saved."
          confirmLabel="Discard"
          danger
          onCancel={() => setAskDiscard(false)}
          onConfirm={() => {
            setAskDiscard(false);
            onClose();
          }}
        />
      )}
    </Drawer>
  );
}

// ---- Batch Import ----------------------------------------------------------------

type ImportOutcome = { kind: "vendor"; result: VendorImportResult } | { kind: "inventory"; result: ImportResult };

function fileKind(name: string): "smartpss" | "ivms" | "inventory" | "unknown" {
  const n = name.toLowerCase();
  if (n.endsWith(".xml")) return "smartpss";
  if (n.endsWith(".csv")) return "ivms";
  if (n.endsWith(".json")) return "inventory";
  return "unknown";
}

const KIND_LABEL = {
  smartpss: "SmartPSS / KVMS Pro export (XML)",
  ivms: "iVMS-4200 device list (CSV)",
  inventory: "Sentravue inventory (JSON)",
  unknown: "Unrecognised file type",
};

function BatchImport({ groups, onImported, onClose }: { groups: DeviceGroup[]; onImported: () => void; onClose: () => void }) {
  const [file, setFile] = useState<{ name: string; size: number; text: string } | null>(null);
  // Password 1..4: each recorder keeps the first one it accepts.
  const [tryPasswords, setTryPasswords] = useState<string[]>([""]);
  const [username, setUsername] = useState("admin");
  const [groupId, setGroupId] = useState<number | null>(null);
  const [overrides, setOverrides] = useState<Array<{ host: string; password: string }>>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [outcome, setOutcome] = useState<ImportOutcome | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const kind = file ? fileKind(file.name) : null;
  const vendor = kind === "smartpss" || kind === "ivms";
  // SmartPSS exports carry each recorder's password (Sentravue decodes it),
  // so none need be typed; iVMS lists have none, so Password 1 is required.
  const needsPassword = kind === "ivms";
  const hasPassword = (tryPasswords[0] ?? "") !== "";
  const canImport = !!file && kind !== "unknown" && (!needsPassword || hasPassword) && !busy;

  const run = async () => {
    if (!file || !kind) return;
    setBusy(true);
    setError(null);
    try {
      if (kind === "inventory") {
        setOutcome({ kind: "inventory", result: await api.importInventory(file.text) });
      } else {
        const passwords: Record<string, string> = {};
        for (const o of overrides) if (o.host.trim() && o.password) passwords[o.host.trim()] = o.password;
        const given = tryPasswords.filter((p) => p !== "");
        setOutcome({
          kind: "vendor",
          result: await api.importVendorDevices({
            text: file.text,
            password: given[0] ?? null,
            candidates: given.slice(1).map((p) => ({ password: p })),
            passwords,
            username: username.trim() || null,
            group_id: groupId,
          }),
        });
      }
      onImported();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  if (outcome) {
    const matches = outcome.kind === "vendor" ? (outcome.result.matches ?? []) : [];
    const created = outcome.kind === "vendor" && matches.length === 0 ? outcome.result.created.map((d) => `${d.name} · ${d.host}`) : [];
    const skipped = outcome.kind === "vendor" ? outcome.result.skipped : outcome.result.errors;
    const noMatch = matches.filter((m) => m.outcome === "no_match").length;
    return (
      <div className="grid gap-3">
        {outcome.kind === "vendor" ? (
          <Notice tone={outcome.result.created.length === 0 || noMatch > 0 ? "warn" : "ok"}>
            {outcome.result.created.length} device(s) added, {outcome.result.skipped.length} skipped.
            {matches.length > 0 && ` ${matches.filter((m) => m.outcome === "matched").length} matched a password${noMatch > 0 ? `, ${noMatch} need their password (added disabled)` : ""}.`}{" "}
            Channels are being read in the background, one recorder after another; the table updates as each finishes.
            {(outcome.result.candidates_ignored ?? 0) > 0 && ` ${outcome.result.candidates_ignored} extra password(s) were not tried (at most ${MAX_PASSWORD_TRIES}).`}
          </Notice>
        ) : (
          <Notice tone={outcome.result.errors.length > 0 ? "warn" : "ok"}>
            Imported {outcome.result.devices_created} device(s) and {outcome.result.channels_created} channel(s); {outcome.result.devices_skipped} already existed. Enter the device
            passwords to connect.
          </Notice>
        )}
        {matches.length > 0 && (
          <div>
            <h3 className="mb-1 text-xs font-medium text-muted">Passwords</h3>
            <ul aria-label="Password results" className="max-h-64 overflow-auto rounded-[10px] border border-line text-[13px]">
              {matches.map((m) => (
                <li key={m.host} className="flex items-center gap-2 border-b border-line px-3 py-1.5 last:border-0">
                  <Status
                    status={m.outcome === "matched" || m.outcome === "override" || m.outcome === "imported" ? "complete" : m.outcome === "no_match" ? "error" : "warning"}
                    label=""
                  />
                  <span className="min-w-0 flex-1 truncate">
                    {m.name} <span className="tabular text-faint">· {m.host}</span>
                  </span>
                  <span className={cx("shrink-0 text-[12px]", m.outcome === "no_match" ? "text-crit" : "text-muted")}>
                    {m.outcome === "matched"
                      ? `Password ${m.candidate}`
                      : m.outcome === "override"
                        ? "Own password"
                        : m.outcome === "imported"
                          ? "Password from file"
                          : m.outcome === "no_match"
                            ? "No password worked: enter it on the device"
                            : `Not checked, password ${m.candidate}`}
                  </span>
                </li>
              ))}
            </ul>
          </div>
        )}
        {created.length > 0 && (
          <div>
            <h3 className="mb-1 text-xs font-medium text-muted">Added</h3>
            <ul className="max-h-48 overflow-auto rounded-[10px] border border-line text-[13px]">
              {created.map((c) => (
                <li key={c} className="border-b border-line px-3 py-1.5 last:border-0">
                  {c}
                </li>
              ))}
            </ul>
          </div>
        )}
        {skipped.length > 0 && (
          <div>
            <h3 className="mb-1 text-xs font-medium text-muted">Skipped</h3>
            <ul data-selectable className="max-h-48 overflow-auto rounded-[10px] border border-line text-[12px] text-muted">
              {skipped.map((c, i) => (
                <li key={i} className="border-b border-line px-3 py-1.5 last:border-0">
                  {c}
                </li>
              ))}
            </ul>
          </div>
        )}
        <div className="flex gap-2">
          <Button variant="tonal" onClick={() => setOutcome(null)}>
            Import another file
          </Button>
          <Button variant="filled" onClick={onClose}>
            Done
          </Button>
        </div>
      </div>
    );
  }

  return (
    <div className="grid gap-3">
      <p className="text-[13px] text-muted">Add many recorders at once from a SmartPSS or iVMS-4200 export, or restore a Sentravue inventory file.</p>
      <input
        ref={input}
        type="file"
        accept=".xml,.csv,.json,text/xml,text/csv,application/json"
        hidden
        onChange={async (e) => {
          const f = e.target.files?.[0];
          e.target.value = "";
          if (!f) return;
          setError(null);
          setFile({ name: f.name, size: f.size, text: await f.text() });
        }}
      />
      <button
        type="button"
        onClick={() => input.current?.click()}
        className="flex flex-col items-center gap-1.5 rounded-[12px] border border-dashed border-line-strong bg-c-lowest px-4 py-5 text-center hover:border-accent"
      >
        <FileUp size={22} className="text-accent" aria-hidden />
        <span className="text-[13px] font-medium">{file ? file.name : "Choose a file"}</span>
        <span className="text-[11px] text-faint">{file ? `${KIND_LABEL[kind!]} · ${(file.size / 1024).toFixed(1)} KB` : ".xml (SmartPSS) · .csv (iVMS-4200) · .json (Sentravue)"}</span>
      </button>
      {kind === "unknown" && <Notice tone="crit">Choose a .xml, .csv or .json file.</Notice>}

      {vendor && (
        <>
          <Notice tone="info">
            {kind === "smartpss"
              ? "SmartPSS exports include each recorder's password; Sentravue decodes it, so the recorders import ready to connect. Any passwords you enter below are only a fallback for recorders whose password did not decode (for example an older export)."
              : "Enter the passwords your recorders use: each recorder is tried with them in order and keeps the first one that works."}{" "}
            At most {MAX_PASSWORD_TRIES}, so no recorder is locked out.
          </Notice>
          <div className="grid gap-1.5">
            {tryPasswords.map((p, i) => (
              <div key={i} className="grid grid-cols-[1fr_auto] items-end gap-1.5">
                <Field label={i === 0 ? (needsPassword ? "Password 1" : "Fallback password 1 (optional)") : `Password ${i + 1} (optional)`} required={needsPassword && i === 0}>
                  <PasswordInput
                    aria-label={`Password ${i + 1}`}
                    value={p}
                    onChange={(e) => setTryPasswords((all) => all.map((x, j) => (j === i ? e.target.value : x)))}
                    autoComplete="new-password"
                    placeholder={i === 0 ? "Most common password" : "Another password"}
                  />
                </Field>
                {i > 0 && (
                  <IconButton label={`Remove password ${i + 1}`} size="md" onClick={() => setTryPasswords((all) => all.filter((_, j) => j !== i))}>
                    <Trash2 size={15} />
                  </IconButton>
                )}
              </div>
            ))}
            {tryPasswords.length < MAX_PASSWORD_TRIES && (
              <Button variant="text" size="sm" className="justify-self-start" icon={<Plus size={13} />} onClick={() => setTryPasswords((all) => [...all, ""])}>
                Add another password
              </Button>
            )}
          </div>
          <div>
            <div className="mb-1.5 flex items-center justify-between">
              <span className="text-xs font-medium text-muted">Password for a specific address (used as given, not tried)</span>
              <Button variant="text" size="sm" icon={<Plus size={13} />} onClick={() => setOverrides((o) => [...o, { host: "", password: "" }])}>
                Add
              </Button>
            </div>
            {overrides.map((o, i) => (
              <div key={i} className="mb-1.5 grid grid-cols-[1fr_1fr_auto] gap-1.5">
                <Input aria-label={`Address ${i + 1}`} placeholder="192.0.2.62" value={o.host} onChange={(e) => setOverrides((all) => all.map((x, j) => (j === i ? { ...x, host: e.target.value } : x)))} />
                <PasswordInput aria-label={`Password for address ${i + 1}`} placeholder="Password" value={o.password} onChange={(e) => setOverrides((all) => all.map((x, j) => (j === i ? { ...x, password: e.target.value } : x)))} />
                <IconButton label={`Remove address ${i + 1}`} size="md" onClick={() => setOverrides((all) => all.filter((_, j) => j !== i))}>
                  <Trash2 size={15} />
                </IconButton>
              </div>
            ))}
          </div>
          {kind === "ivms" && (
            <Field label="User name" hint="Used where the file has none (iVMS lists).">
              <Input value={username} onChange={(e) => setUsername(e.target.value)} spellCheck={false} />
            </Field>
          )}
          <Field label="Location for the new devices">
            <Select value={groupId ?? ""} onChange={(e) => setGroupId(e.target.value === "" ? null : Number(e.target.value))}>
              <option value="">Not set</option>
              {groupOptions(groups).map((g) => (
                <option key={g.id} value={g.id}>
                  {g.label}
                </option>
              ))}
            </Select>
          </Field>
        </>
      )}
      {kind === "inventory" && <Notice tone="info">A Sentravue inventory contains no passwords. Enter each device's password afterwards with Edit credentials.</Notice>}
      {error && <Notice tone="crit">Not imported: {error}</Notice>}
      <Button variant="filled" className="!h-10" busy={busy} disabled={!canImport} icon={<Upload size={15} />} onClick={() => void run()}>
        Import
      </Button>
      {needsPassword && !hasPassword && file && <span className="-mt-1 text-xs text-faint">Enter Password 1 to import.</span>}
    </div>
  );
}
