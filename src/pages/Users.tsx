// Users, roles and permissions.

import { Pencil, Plus, ShieldCheck, Trash2, UserCog } from "lucide-react";
import { useState } from "react";
import { api, type CameraTree, type PermissionInfo, type Role, type RoleInput, type User, type UserInput } from "../services/api";
import { formatRelative } from "../services/format";
import { attempt, useApp } from "../services/store";
import { usePolling } from "../hooks";
import { RestrictedUserDialog } from "./users/RestrictedUserDialog";
import { Badge, Button, Checkbox, Confirm, cx, Field, IconButton, Input, Modal, Notice, PageHeader, Select, Spinner, Table, Tabs, Td, Th } from "../components/ui";

function UserDialog({ user, roles, onSaved, onClose }: { user: User | null; roles: Role[]; onSaved: () => void; onClose: () => void }) {
  const [form, setForm] = useState<UserInput>({
    username: user?.username ?? "",
    display_name: user?.display_name ?? "",
    role_id: user?.role_id ?? roles.find((r) => r.name === "Viewer")?.id ?? roles[0]?.id ?? 0,
    password: user ? null : "",
    is_active: user?.is_active ?? true,
    must_change_password: user?.must_change_password ?? true,
  });
  const [busy, setBusy] = useState(false);
  const set = <K extends keyof UserInput>(k: K, v: UserInput[K]) => setForm((f) => ({ ...f, [k]: v }));

  const save = async () => {
    setBusy(true);
    const input = { ...form, password: form.password ? form.password : null };
    const ok = await attempt(() => (user ? api.updateUser(user.id, input) : api.createUser(input)), user ? "User updated." : "User created.");
    setBusy(false);
    if (ok) onSaved();
  };

  return (
    <Modal
      title={user ? `Edit ${user.username}` : "New user"}
      onClose={onClose}
      width={460}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" busy={busy} disabled={form.username.trim() === "" || (!user && !form.password)} onClick={() => void save()}>
            Save
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <div className="grid grid-cols-2 gap-3">
          <Field label="User name">
            <Input value={form.username} onChange={(e) => set("username", e.target.value)} autoComplete="off" spellCheck={false} />
          </Field>
          <Field label="Full name">
            <Input value={form.display_name} onChange={(e) => set("display_name", e.target.value)} autoComplete="off" />
          </Field>
        </div>
        <Field label="Role">
          <Select value={form.role_id} onChange={(e) => set("role_id", Number(e.target.value))}>
            {roles.map((r) => (
              <option key={r.id} value={r.id}>
                {r.name}
              </option>
            ))}
          </Select>
        </Field>
        <Field label={user ? "New password (leave empty to keep the current one)" : "Initial password"} hint="At least 10 characters, with letters and at least one digit or symbol.">
          <Input type="password" value={form.password ?? ""} onChange={(e) => set("password", e.target.value)} autoComplete="new-password" />
        </Field>
        <Checkbox label="Must change password at next sign-in" checked={form.must_change_password} onChange={(e) => set("must_change_password", e.target.checked)} />
        <Checkbox label="Account active" checked={form.is_active} onChange={(e) => set("is_active", e.target.checked)} />
        {user && <Notice>Changing the role, deactivating the account or resetting the password signs this user out everywhere.</Notice>}
      </div>
    </Modal>
  );
}

/** "All" tick box for one recorder's cameras in the role camera list. */
function RecorderToggle({ ids, chosen, name, onChange }: { ids: number[]; chosen: number[]; name: string; onChange: (ids: number[], on: boolean) => void }) {
  const n = ids.filter((id) => chosen.includes(id)).length;
  return (
    <label className="inline-flex min-h-6 cursor-pointer items-center gap-1.5 text-[11px] text-muted">
      <input
        type="checkbox"
        aria-label={`All cameras of ${name}`}
        className="h-4 w-4 accent-[var(--primary)]"
        checked={n > 0 && n === ids.length}
        ref={(el) => {
          if (el) el.indeterminate = n > 0 && n < ids.length;
        }}
        onChange={(e) => onChange(ids, e.target.checked)}
      />
      All
    </label>
  );
}

function RoleDialog({ role, permissions, tree, onSaved, onClose }: { role: Role | null; permissions: PermissionInfo[]; tree: CameraTree | null; onSaved: () => void; onClose: () => void }) {
  const [form, setForm] = useState<RoleInput>({
    name: role?.name ?? "",
    description: role?.description ?? "",
    permissions: role?.permissions ?? ["live.view"],
    channel_ids: role?.channel_ids ?? [],
    group_ids: role?.group_ids ?? [],
  });
  const [busy, setBusy] = useState(false);
  const allChannels = form.permissions.includes("channels.all");

  const toggle = <K extends "permissions" | "channel_ids" | "group_ids">(key: K, value: RoleInput[K][number], on: boolean) =>
    setForm((f) => {
      const list = f[key] as Array<string | number>;
      return { ...f, [key]: on ? [...list, value] : list.filter((v) => v !== value) };
    });

  const setChannels = (ids: number[], on: boolean) =>
    setForm((f) => {
      const rest = f.channel_ids.filter((id) => !ids.includes(id));
      return { ...f, channel_ids: on ? [...rest, ...ids] : rest };
    });

  const save = async () => {
    setBusy(true);
    const ok = await attempt(async () => {
      if (role) await api.updateRole(role.id, form);
      else await api.createRole(form);
      return true;
    }, role ? "Role updated." : "Role created.");
    setBusy(false);
    if (ok) onSaved();
  };

  return (
    <Modal
      title={role ? `Edit role ${role.name}` : "New role"}
      onClose={onClose}
      width={720}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" busy={busy} disabled={form.name.trim() === ""} onClick={() => void save()}>
            Save
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-2 gap-4">
        <div className="space-y-3">
          <Field label="Role name">
            <Input value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} disabled={role?.is_builtin} maxLength={64} />
          </Field>
          <Field label="Description">
            <Input value={form.description} onChange={(e) => setForm({ ...form, description: e.target.value })} />
          </Field>
          <div>
            <div className="mb-1 text-xs font-medium text-muted">Permissions</div>
            <div className="max-h-72 space-y-1.5 overflow-auto rounded-md border border-line p-2">
              {permissions.map((p) => (
                <Checkbox key={p.name} label={p.description} checked={form.permissions.includes(p.name)} onChange={(e) => toggle("permissions", p.name, e.target.checked)} className="flex" />
              ))}
            </div>
          </div>
        </div>
        <div>
          <div className="mb-1 text-xs font-medium text-muted">Camera access</div>
          {allChannels ? (
            <Notice>This role can access every camera because "Access every camera channel" is selected.</Notice>
          ) : !tree ? (
            <Spinner />
          ) : (
            <div className="max-h-[26rem] space-y-2 overflow-auto rounded-md border border-line p-2">
              {tree.groups.length > 0 && (
                <div>
                  <div className="mb-1 text-[10px] font-semibold uppercase tracking-wide text-faint">Whole recorder groups (by the recorder's group, includes sub-groups)</div>
                  {tree.groups.map((g) => (
                    <Checkbox key={g.id} label={g.name} checked={form.group_ids.includes(g.id)} onChange={(e) => toggle("group_ids", g.id, e.target.checked)} className="flex py-0.5" />
                  ))}
                </div>
              )}
              {tree.devices.map((d) => {
                const channels = tree.channels.filter((c) => c.device_id === d.id);
                if (channels.length === 0) return null;
                return (
                  <div key={d.id}>
                    <div className="mb-1 flex items-center gap-2">
                      <span className="flex-1 text-[10px] font-semibold uppercase tracking-wide text-faint">{d.name}</span>
                      <RecorderToggle ids={channels.map((c) => c.id)} chosen={form.channel_ids} name={d.name} onChange={(ids, on) => setChannels(ids, on)} />
                    </div>
                    {channels.map((c) => (
                      <Checkbox key={c.id} label={c.name} checked={form.channel_ids.includes(c.id)} onChange={(e) => toggle("channel_ids", c.id, e.target.checked)} className="flex py-0.5" />
                    ))}
                  </div>
                );
              })}
              {tree.channels.length === 0 && <p className="text-xs text-muted">No cameras are registered yet.</p>}
            </div>
          )}
          <p className="mt-2 text-[11px] text-faint">Without a grant, users in this role see no cameras. Saving signs out users who hold this role.</p>
        </div>
      </div>
    </Modal>
  );
}

export function UsersPage() {
  const session = useApp((s) => s.session)!;
  const [tab, setTab] = useState<"users" | "roles">("users");
  const users = usePolling(() => api.listUsers(), 0);
  const roles = usePolling(() => api.listRoles(), 0);
  const permissions = usePolling(() => api.listPermissions(), 0);
  const tree = usePolling(() => api.cameraTree().catch(() => null), 0);
  const can = useApp((s) => s.can);
  const devices = usePolling(() => (can("devices.view") ? api.listDevices() : Promise.resolve([])), 0);
  const hosts = new Map((devices.data ?? []).map((d) => [d.id, d.host]));
  const permissionText = new Map((permissions.data ?? []).map((p) => [p.name, p.description] as const));
  const [restricted, setRestricted] = useState(false);
  const [userDialog, setUserDialog] = useState<{ user: User | null } | null>(null);
  const [roleDialog, setRoleDialog] = useState<{ role: Role | null } | null>(null);
  const [removeUser, setRemoveUser] = useState<User | null>(null);
  const [removeRole, setRemoveRole] = useState<Role | null>(null);
  const reload = () => {
    void users.reload();
    void roles.reload();
  };

  return (
    <>
      <PageHeader
        icon={<UserCog size={22} />}
        title="Users"
        actions={
          tab === "users" ? (
            <>
              <Button variant="tonal" icon={<ShieldCheck size={15} />} disabled={!roles.data || !tree.data} onClick={() => setRestricted(true)} title="A user who sees only chosen cameras, for example live view only">
                Add restricted user
              </Button>
              <Button variant="primary" icon={<Plus size={14} />} disabled={!roles.data} onClick={() => setUserDialog({ user: null })}>
                New user
              </Button>
            </>
          ) : (
            <Button variant="primary" icon={<Plus size={14} />} disabled={!permissions.data} onClick={() => setRoleDialog({ role: null })}>
              New role
            </Button>
          )
        }
      />
      <Tabs tabs={[{ id: "users", label: "Users" }, { id: "roles", label: "Roles" }]} value={tab} onChange={setTab} />
      {tab === "users" &&
        (users.loading && !users.data ? (
          <Spinner />
        ) : users.error && !users.data ? (
          <div className="p-4"><Notice tone="crit">{users.error}</Notice></div>
        ) : (
          <Table className="flex-1">
            <thead>
              <tr>
                <Th>User name</Th>
                <Th>Full name</Th>
                <Th>Role</Th>
                <Th>State</Th>
                <Th>Last sign-in</Th>
                <Th />
              </tr>
            </thead>
            <tbody>
              {(users.data ?? []).map((u) => {
                const lockedOut = u.locked_until !== null && new Date(u.locked_until).getTime() > Date.now();
                return (
                  <tr key={u.id} className="hover:bg-surface-2">
                    <Td className="font-medium">
                      {u.username}
                      {u.id === session.user_id && <span className="ml-2 text-xs text-faint">(you)</span>}
                    </Td>
                    <Td className="text-muted">{u.display_name || "–"}</Td>
                    <Td>{u.role_name}</Td>
                    <Td>
                      <span className="flex gap-1">
                        {u.is_active ? <Badge tone="ok">Active</Badge> : <Badge>Deactivated</Badge>}
                        {lockedOut && <Badge tone="crit">Locked out</Badge>}
                        {u.must_change_password && <Badge tone="warn">Must change password</Badge>}
                      </span>
                    </Td>
                    <Td className="text-muted">{formatRelative(u.last_login_at)}</Td>
                    <Td className="text-right">
                      <IconButton label={`Edit ${u.username}`} onClick={() => setUserDialog({ user: u })}>
                        <Pencil size={14} />
                      </IconButton>
                      <IconButton label={`Delete ${u.username}`} disabled={u.id === session.user_id} onClick={() => setRemoveUser(u)}>
                        <Trash2 size={14} />
                      </IconButton>
                    </Td>
                  </tr>
                );
              })}
            </tbody>
          </Table>
        ))}
      {tab === "roles" &&
        (roles.loading && !roles.data ? (
          <Spinner />
        ) : (
          <div className="grid flex-1 auto-rows-min gap-3 overflow-auto p-4 xl:grid-cols-2">
            {(roles.data ?? []).map((r) => {
              const admin = r.name === "Administrator";
              return (
                <section key={r.id} className="rounded-lg border border-line bg-surface p-3">
                  <header className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <h2 className="flex items-center gap-2 text-sm font-semibold">
                        <ShieldCheck size={15} className={cx(admin ? "text-accent" : "text-faint")} aria-hidden />
                        {r.name}
                        {r.is_builtin && <Badge>Built-in</Badge>}
                      </h2>
                      <p className="mt-0.5 text-xs text-muted">{r.description || "No description"}</p>
                    </div>
                    {!admin && (
                      <span className="flex shrink-0">
                        <IconButton label={`Edit role ${r.name}`} onClick={() => setRoleDialog({ role: r })}>
                          <Pencil size={14} />
                        </IconButton>
                        <IconButton label={`Delete role ${r.name}`} disabled={r.is_builtin || r.user_count > 0} onClick={() => setRemoveRole(r)}>
                          <Trash2 size={14} />
                        </IconButton>
                      </span>
                    )}
                  </header>
                  <div className="mt-2 text-xs text-muted">
                    {r.user_count} user(s) ·{" "}
                    {admin
                      ? "all permissions, all cameras"
                      : `${r.permissions.length} permission(s) · ${r.permissions.includes("channels.all") ? "all cameras" : `${r.channel_ids.length} camera(s), ${r.group_ids.length} group(s)`}`}
                  </div>
                  {!admin && (
                    <div className="mt-2 flex flex-wrap gap-1">
                      {r.permissions.map((p) => (
                        <span key={p} title={p}>
                          <Badge>{permissionText.get(p) ?? p}</Badge>
                        </span>
                      ))}
                      {r.permissions.length === 0 && <span className="text-xs text-faint">No permissions</span>}
                    </div>
                  )}
                </section>
              );
            })}
          </div>
        ))}

      {userDialog && roles.data && (
        <UserDialog
          user={userDialog.user}
          roles={roles.data}
          onClose={() => setUserDialog(null)}
          onSaved={() => {
            setUserDialog(null);
            reload();
          }}
        />
      )}
      {roleDialog && permissions.data && (
        <RoleDialog
          role={roleDialog.role}
          permissions={permissions.data}
          tree={tree.data}
          onClose={() => setRoleDialog(null)}
          onSaved={() => {
            setRoleDialog(null);
            reload();
          }}
        />
      )}
      {removeUser && (
        <Confirm
          title="Delete user"
          message={`Delete the account "${removeUser.username}"? Their private layouts are removed. Audit records of their actions are kept.`}
          confirmLabel="Delete user"
          danger
          onCancel={() => setRemoveUser(null)}
          onConfirm={async () => {
            await attempt(() => api.deleteUser(removeUser.id), "User deleted.");
            setRemoveUser(null);
            reload();
          }}
        />
      )}
      {restricted && tree.data && roles.data && (
        <RestrictedUserDialog
          tree={tree.data}
          hosts={hosts}
          roles={roles.data}
          onClose={() => setRestricted(false)}
          onSaved={() => {
            setRestricted(false);
            reload();
          }}
        />
      )}
      {removeRole && (
        <Confirm
          title="Delete role"
          message={`Delete the role "${removeRole.name}"?`}
          confirmLabel="Delete role"
          danger
          onCancel={() => setRemoveRole(null)}
          onConfirm={async () => {
            await attempt(() => api.deleteRole(removeRole.id), "Role deleted.");
            setRemoveRole(null);
            reload();
          }}
        />
      )}
    </>
  );
}
