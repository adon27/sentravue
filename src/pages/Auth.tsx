// First-run setup, sign-in, lock screen and password change.

import { Lock, LogOut, TriangleAlert } from "lucide-react";
import { useState, type FormEvent, type KeyboardEvent, type ReactNode } from "react";
import { api, errorMessage } from "../services/api";
import { useApp } from "../services/store";
import { Button, Checkbox, Field, Input, Modal, Notice, PasswordInput } from "../components/ui";
import { Logo } from "../components/Logo";

function AuthFrame({ title, subtitle, children }: { title: string; subtitle: string; children: ReactNode }) {
  const status = useApp((s) => s.status);
  return (
    <div className="flex h-full items-center justify-center p-6" style={{ background: "radial-gradient(120% 90% at 85% 0%, #142a52 0%, var(--bg) 55%)" }}>
      <div className="w-[400px] rounded-xl border border-line bg-c-low p-8" style={{ boxShadow: "var(--shadow)" }}>
        <div className="mb-7 flex items-center gap-3">
          <Logo size={44} />
          <div>
            <div className="text-xl font-bold leading-tight tracking-[0.2px]">Sentravue</div>
            <div className="text-xs text-muted">Video Management System</div>
          </div>
        </div>
        <h1 className="text-[19px] font-semibold">{title}</h1>
        <p className="mb-5 mt-1 text-[13px] text-muted">{subtitle}</p>
        {children}
        <div className="mt-7 border-t border-line pt-3 text-center text-[11px] text-faint">
          Open-source video management for Dahua and Hikvision recorders
          {status ? ` · v${status.version}` : ""}
        </div>
      </div>
    </div>
  );
}

const PASSWORD_HINT = "At least 10 characters, with letters and at least one digit or symbol.";

/** Password box with a show / hide button and a Caps Lock warning (sign-in and lock screen). */
function SignInPassword({ value, onChange, autoFocus }: { value: string; onChange: (v: string) => void; autoFocus?: boolean }) {
  const [caps, setCaps] = useState(false);
  const check = (e: KeyboardEvent<HTMLInputElement>) => setCaps(e.getModifierState?.("CapsLock") ?? false);
  return (
    <>
      <PasswordInput value={value} onChange={(e) => onChange(e.target.value)} onKeyDown={check} onKeyUp={check} onBlur={() => setCaps(false)} autoComplete="current-password" autoFocus={autoFocus} required />
      {caps && (
        <span role="status" className="mt-1 flex items-center gap-1 text-xs text-warn">
          <TriangleAlert size={12} aria-hidden />
          Caps Lock is on
        </span>
      )}
    </>
  );
}

export function SetupScreen() {
  const signedIn = useApp((s) => s.signedIn);
  const [username, setUsername] = useState("admin");
  const [displayName, setDisplayName] = useState("");
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (password !== confirm) {
      setError("The two passwords do not match.");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await signedIn(await api.setupAdmin(username, displayName, password));
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <AuthFrame
      title="Create the administrator account"
      subtitle="This account has full control of Sentravue. There is no default password, so choose one now and keep it safe."
    >
      <form onSubmit={submit} className="space-y-3">
        <Field label="User name">
          <Input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="off" required />
        </Field>
        <Field label="Full name (optional)">
          <Input value={displayName} onChange={(e) => setDisplayName(e.target.value)} autoComplete="off" />
        </Field>
        <Field label="Password" hint={PASSWORD_HINT}>
          <Input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="new-password" required />
        </Field>
        <Field label="Confirm password">
          <Input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} autoComplete="new-password" required />
        </Field>
        {error && <Notice tone="crit">{error}</Notice>}
        <Button type="submit" variant="primary" busy={busy} className="w-full">
          Create account and continue
        </Button>
      </form>
    </AuthFrame>
  );
}

export function LoginScreen() {
  const signedIn = useApp((s) => s.signedIn);
  const allowRemember = useApp((s) => s.status?.allow_auto_login ?? false);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [remember, setRemember] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [forgot, setForgot] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await signedIn(await api.login(username, password, remember && allowRemember));
    } catch (err) {
      setError(errorMessage(err));
      setPassword("");
    } finally {
      setBusy(false);
    }
  };

  return (
    <AuthFrame title="Sign in" subtitle="Enter your Sentravue user name and password.">
      <form onSubmit={submit} className="space-y-3">
        <Field label="User name">
          <Input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" autoFocus required />
        </Field>
        <Field label="Password">
          <SignInPassword value={password} onChange={setPassword} />
        </Field>
        {allowRemember && (
          <div>
            <Checkbox label="Sign in automatically on this computer" checked={remember} onChange={(e) => setRemember(e.target.checked)} />
            {remember && (
              <p className="mt-1 text-[11px] text-faint">
                Sentravue will open without asking for a password for anyone using this Windows account. Use "Sign out" to turn this off.
              </p>
            )}
          </div>
        )}
        {error && <Notice tone="crit">{error}</Notice>}
        <Button type="submit" variant="primary" busy={busy} className="w-full">
          Sign in
        </Button>
        <div className="text-center">
          <button type="button" className="min-h-6 px-1 text-[12.5px] font-medium text-accent hover:underline" onClick={() => setForgot(true)}>
            Forgot password?
          </button>
        </div>
      </form>
      {forgot && <ForgotPasswordDialog initialUsername={username} onClose={() => setForgot(false)} />}
    </AuthFrame>
  );
}

/**
 * Forgotten password. Operators ask a Sentravue administrator; an administrator
 * (or anyone) can have the password reset by someone with Windows administrator
 * rights on this computer, who approves the Windows prompt. The temporary
 * password is shown by Windows, not here.
 */
export function ForgotPasswordDialog({ initialUsername, onClose }: { initialUsername: string; onClose: () => void }) {
  const [username, setUsername] = useState(initialUsername);
  const [error, setError] = useState("");
  const [done, setDone] = useState(false);
  const [busy, setBusy] = useState(false);

  const reset = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await api.requestPasswordReset(username.trim());
      setDone(true);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal title="Forgot password" onClose={onClose} width={460}>
      <form onSubmit={reset} className="space-y-3 text-[13px]">
        <p>
          <strong>Operators:</strong> ask a Sentravue administrator to set a new password for you in Users.
        </p>
        <p>
          <strong>Administrators</strong>, or when no administrator can sign in: someone with Windows administrator rights on this computer
          can reset the password. Windows asks for their approval, then shows a temporary password. You choose a new password at the next
          sign-in.
        </p>
        <Field label="Sentravue user name">
          <Input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" required disabled={done} />
        </Field>
        {done && <Notice tone="ok">Password reset. Sign in with the temporary password Windows showed; Sentravue then asks for a new one.</Notice>}
        {error && <Notice tone="crit">{error}</Notice>}
        <div className="flex justify-end gap-2 pt-1">
          <Button onClick={onClose}>{done ? "Back to sign-in" : "Cancel"}</Button>
          {!done && (
            <Button type="submit" variant="primary" busy={busy} disabled={username.trim() === ""}>
              Reset with Windows administrator rights…
            </Button>
          )}
        </div>
      </form>
    </Modal>
  );
}

export function LockScreen() {
  const session = useApp((s) => s.session);
  const unlocked = useApp((s) => s.unlocked);
  const signOut = useApp((s) => s.signOut);
  const alerts = useApp((s) => s.alertsWhileLocked);
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      unlocked(await api.unlock(password));
    } catch (err) {
      setError(errorMessage(err));
      setPassword("");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-bg">
      <div className="w-[340px] rounded-xl border border-line bg-surface p-7 text-center" style={{ boxShadow: "var(--shadow)" }}>
        <Lock size={28} className="mx-auto mb-3 text-muted" aria-hidden />
        <h1 className="text-sm font-semibold">Session locked</h1>
        <p className="mb-4 mt-1 text-xs text-muted">
          Signed in as <span className="text-fg">{session?.display_name || session?.username}</span>. Enter your password to continue.
        </p>
        {alerts > 0 && (
          <div role="status" className="mb-3 rounded-[10px] border border-crit/45 bg-crit/8 px-3 py-2 text-[13px] font-medium text-crit">
            {alerts} critical alert{alerts === 1 ? "" : "s"} while locked
          </div>
        )}
        <form onSubmit={submit} className="space-y-3 text-left">
          <Field label="Password">
            <SignInPassword value={password} onChange={setPassword} autoFocus />
          </Field>
          {error && <Notice tone="crit">{error}</Notice>}
          <Button type="submit" variant="primary" busy={busy} className="w-full">
            Unlock
          </Button>
          <Button variant="ghost" className="w-full" icon={<LogOut size={14} />} onClick={() => void signOut()}>
            Sign out instead
          </Button>
        </form>
      </div>
    </div>
  );
}

export function ChangePasswordDialog({ forced, onClose }: { forced: boolean; onClose: () => void }) {
  const toast = useApp((s) => s.toast);
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (next !== confirm) {
      setError("The two new passwords do not match.");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await api.changePassword(current, next);
      useApp.setState((s) => ({ session: s.session ? { ...s.session, must_change_password: false } : s.session }));
      toast("success", "Password changed.");
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal title="Change password" onClose={onClose} dismissible={!forced} width={400}>
      <form onSubmit={submit} className="space-y-3">
        {forced && <Notice tone="warn">An administrator requires you to choose a new password before continuing.</Notice>}
        <Field label="Current password">
          <Input type="password" value={current} onChange={(e) => setCurrent(e.target.value)} autoComplete="current-password" required />
        </Field>
        <Field label="New password" hint={PASSWORD_HINT}>
          <Input type="password" value={next} onChange={(e) => setNext(e.target.value)} autoComplete="new-password" required />
        </Field>
        <Field label="Confirm new password">
          <Input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} autoComplete="new-password" required />
        </Field>
        {error && <Notice tone="crit">{error}</Notice>}
        <div className="flex justify-end gap-2 pt-1">
          {forced ? (
            // The only way out of a required change is to sign out.
            <Button className="mr-auto" variant="ghost" onClick={() => void useApp.getState().signOut()}>
              Sign out
            </Button>
          ) : (
            <Button onClick={onClose}>Cancel</Button>
          )}
          <Button type="submit" variant="primary" busy={busy}>
            Change password
          </Button>
        </div>
      </form>
    </Modal>
  );
}
