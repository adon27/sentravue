// "Add restricted user": a person who may use only chosen cameras, for
// example live view only on a guard-room PC or a TV. Camera grants belong
// to roles in Sentravue, so this creates a role for the person (or reuses an
// existing one with exactly the same rights) and then the user. Success is
// shown only after both are saved; if the user cannot be created, the new
// role is removed again.

import { ShieldCheck } from "lucide-react";
import { useMemo, useState } from "react";
import { api, errorMessage, type CameraTree, type Role } from "../../services/api";
import { useApp } from "../../services/store";
import { CameraList } from "../../components/CameraList";
import { Badge, Button, Checkbox, Field, Input, Modal, Notice, PasswordInput, SegmentedControl, Switch } from "../../components/ui";

export type Preset = "live" | "live_playback" | "live_playback_export";

export const PRESET_PERMISSIONS: Record<Preset, string[]> = {
  live: ["live.view"],
  live_playback: ["live.view", "playback.view"],
  live_playback_export: ["live.view", "playback.view", "export.video"],
};

/** Start of the name of the role created for a preset. Exported for tests. */
export const PRESET_NAME: Record<Preset, string> = {
  live: "Live view",
  live_playback: "Live view and playback",
  live_playback_export: "Live view, playback and export",
};

/** Permissions for a preset plus the optional events permission. Exported for tests. */
export function permissionsFor(preset: Preset, events: boolean): string[] {
  return [...PRESET_PERMISSIONS[preset], ...(events ? ["events.view"] : [])].sort();
}

/** An existing custom role with exactly these rights, if any. Exported for tests. */
export function matchingRole(roles: Role[], permissions: string[], channelIds: number[]): Role | null {
  const p = [...permissions].sort().join(",");
  const c = [...channelIds].sort((a, b) => a - b).join(",");
  return (
    roles.find(
      (r) =>
        !r.is_builtin &&
        r.group_ids.length === 0 &&
        [...r.permissions].sort().join(",") === p &&
        [...r.channel_ids].sort((a, b) => a - b).join(",") === c,
    ) ?? null
  );
}

const PASSWORD_HINT = "At least 10 characters, with letters and at least one digit or symbol.";

export function RestrictedUserDialog({ tree, hosts, roles, onSaved, onClose }: { tree: CameraTree; hosts: Map<number, string>; roles: Role[]; onSaved: () => void; onClose: () => void }) {
  const [username, setUsername] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [mustChange, setMustChange] = useState(false);
  const [preset, setPreset] = useState<Preset>("live");
  const [events, setEvents] = useState(false);
  const [cameras, setCameras] = useState<Set<number>>(new Set());
  const [submitted, setSubmitted] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const permissions = permissionsFor(preset, events);
  const reuse = useMemo(() => matchingRole(roles, permissions, [...cameras]), [roles, permissions, cameras]);
  const who = displayName.trim() || username.trim();
  const roleName = `${PRESET_NAME[preset]}: ${who || "new user"}`.slice(0, 64);

  const errors = {
    username: username.trim() === "" ? "Enter a user name." : undefined,
    password: password.length < 10 ? "Use at least 10 characters." : undefined,
    confirm: confirm !== password ? "The passwords do not match." : undefined,
    cameras: cameras.size === 0 ? "Choose at least one camera." : undefined,
  };
  const valid = !errors.username && !errors.password && !errors.confirm && !errors.cameras;
  const show = (e?: string) => (submitted ? e : undefined);

  const save = async () => {
    setSubmitted(true);
    if (!valid) return;
    setBusy(true);
    setError(null);
    let createdRole: number | null = null;
    try {
      let roleId = reuse?.id ?? null;
      if (roleId === null) {
        roleId = await api.createRole({
          name: roleName,
          description: `Restricted access for ${who}: ${permissions.join(", ")}; ${cameras.size} camera(s).`,
          permissions,
          channel_ids: [...cameras],
          group_ids: [],
        });
        createdRole = roleId;
      }
      await api.createUser({ username: username.trim(), display_name: displayName.trim(), role_id: roleId, password, is_active: true, must_change_password: mustChange });
      useApp.getState().toast("success", `${who} can now sign in and sees ${cameras.size} camera(s)${reuse ? ` (role "${reuse.name}")` : ""}.`);
      onSaved();
    } catch (e) {
      const msg = errorMessage(e);
      if (createdRole !== null) await api.deleteRole(createdRole).catch(() => undefined);
      setError(msg);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title="Add restricted user"
      icon={<ShieldCheck size={20} className="text-accent" aria-hidden />}
      onClose={onClose}
      width={980}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" busy={busy} onClick={() => void save()}>
            Add user
          </Button>
        </>
      }
    >
      <div className="grid min-h-[460px] grid-cols-[minmax(0,1fr)_340px] gap-5">
        <div className="grid content-start gap-4">
          <p className="text-[13px] text-muted">For a person who should see only certain cameras, for example the guard room or a TV. They see only the modules you allow, and none of the others.</p>
          <div className="grid grid-cols-2 gap-3">
            <Field label="User name" required error={show(errors.username)}>
              <Input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="off" spellCheck={false} maxLength={64} />
            </Field>
            <Field label="Full name (optional)">
              <Input value={displayName} onChange={(e) => setDisplayName(e.target.value)} maxLength={128} placeholder="e.g. Reception desk" />
            </Field>
            <Field label="Password" required error={show(errors.password)} hint={PASSWORD_HINT}>
              <PasswordInput value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="new-password" />
            </Field>
            <Field label="Confirm password" required error={show(errors.confirm)}>
              <PasswordInput value={confirm} onChange={(e) => setConfirm(e.target.value)} autoComplete="new-password" />
            </Field>
          </div>
          <Checkbox label="Ask for a new password at first sign-in" checked={mustChange} onChange={(e) => setMustChange(e.target.checked)} />

          <div>
            <div className="mb-1.5 text-xs font-medium text-muted">What can they do?</div>
            <SegmentedControl
              label="What can they do?"
              value={preset}
              onChange={setPreset}
              options={[
                { id: "live", label: "Live view only" },
                { id: "live_playback", label: "Live view and playback" },
                { id: "live_playback_export", label: "… and export" },
              ]}
            />
            <div className="mt-3">
              <Switch label="Can see events and alarms" description="Shows Events & Alerts for these cameras (no acknowledging)." checked={events} onChange={setEvents} />
            </div>
          </div>

          <Notice tone="neutral">
            {reuse ? (
              <>
                Uses the existing role <b className="font-medium">{reuse.name}</b>, which has exactly these rights.
              </>
            ) : (
              <>
                Creates the role <b className="font-medium">{roleName}</b> with {permissions.length} permission(s) and {cameras.size} camera(s). You can change it later under Roles.
              </>
            )}
          </Notice>
          {error && <Notice tone="crit">Not added: {error}</Notice>}
        </div>

        <section className="flex min-h-0 flex-col gap-2">
          <div className="flex items-center gap-2 text-xs font-medium text-muted">
            Which cameras? <Badge tone={cameras.size ? "info" : "neutral"}>{cameras.size} selected</Badge>
          </div>
          <div className="flex min-h-0 flex-1 flex-col rounded-[12px] border border-line bg-c-lowest pt-2.5" aria-invalid={!!show(errors.cameras)}>
            <CameraList
              tree={tree}
              hosts={hosts}
              variant="check"
              checked={cameras}
              dense
              onToggle={(ids, on) =>
                setCameras((prev) => {
                  const next = new Set(prev);
                  ids.forEach((id) => (on ? next.add(id) : next.delete(id)));
                  return next;
                })
              }
            />
          </div>
          {show(errors.cameras) ? <span className="text-xs text-crit">{errors.cameras}</span> : <span className="text-[11px] text-faint">Ticking a recorder or place gives the cameras it has now. Cameras added later must be added under Roles.</span>}
        </section>
      </div>
    </Modal>
  );
}
