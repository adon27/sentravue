// Sentravue design system: shared, accessible building blocks.
//
// Material 3 dark with an Electric Blue accent (tokens in styles/index.css).
// Desktop density: controls are 28 to 36 px tall. Every interactive element
// has a visible focus ring, and status is always colour plus text plus
// shape, never colour alone.

import { AlertTriangle, Check, ChevronDown, ChevronLeft, ChevronRight, ChevronsUpDown, ArrowDown, ArrowUp, Eye, EyeOff, Loader2, Search, X } from "lucide-react";
import {
  createContext,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type InputHTMLAttributes,
  type ReactNode,
  type SelectHTMLAttributes,
} from "react";

export function cx(...parts: Array<string | false | null | undefined>): string {
  return parts.filter(Boolean).join(" ");
}

// ---- buttons -----------------------------------------------------------------

/**
 * filled: the one main action of a view. tonal: secondary actions.
 * outlined: neutral alternatives. text: low-emphasis links. danger:
 * destructive. The older names primary / secondary / ghost stay valid.
 */
export type Variant = "filled" | "tonal" | "outlined" | "text" | "danger" | "primary" | "secondary" | "ghost";

const VARIANTS: Record<Variant, string> = {
  filled: "bg-accent-strong text-accent-fg hover:bg-accent-hover border-transparent",
  primary: "bg-accent-strong text-accent-fg hover:bg-accent-hover border-transparent",
  tonal: "bg-c-high text-fg hover:bg-c-highest border-transparent",
  secondary: "bg-c-high text-fg hover:bg-c-highest border-transparent",
  outlined: "bg-transparent text-fg hover:bg-c border-line-strong",
  text: "bg-transparent text-accent hover:bg-accent-soft border-transparent",
  ghost: "bg-transparent text-muted hover:text-fg hover:bg-c border-transparent",
  danger: "bg-transparent text-crit hover:bg-crit/10 border-crit/50",
};

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: Variant;
  size?: "sm" | "md";
  busy?: boolean;
  icon?: ReactNode;
}

export function Button({ variant = "secondary", size = "md", busy, icon, children, className, disabled, ...rest }: ButtonProps) {
  return (
    <button
      type="button"
      {...rest}
      disabled={disabled || busy}
      aria-busy={busy || undefined}
      className={cx(
        "inline-flex items-center justify-center gap-1.5 rounded-full border font-medium whitespace-nowrap",
        "transition-colors disabled:opacity-45 disabled:pointer-events-none",
        size === "sm" ? "h-7 px-3 text-xs" : "h-[34px] px-4 text-[13px]",
        VARIANTS[variant],
        className,
      )}
    >
      {busy ? <Loader2 size={14} className="spin" aria-hidden /> : icon}
      {children}
    </button>
  );
}

interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  label: string;
  active?: boolean;
  size?: "sm" | "md";
}

/** Round icon-only button. `label` is both the tooltip and the accessible name. */
export function IconButton({ label, active, size = "sm", className, children, ...rest }: IconButtonProps) {
  return (
    <button
      type="button"
      {...rest}
      title={label}
      aria-label={label}
      aria-pressed={active}
      className={cx(
        "relative inline-flex shrink-0 items-center justify-center rounded-full transition-colors",
        size === "md" ? "h-9 w-9" : "h-7 w-7",
        "disabled:opacity-40 disabled:pointer-events-none",
        active ? "bg-accent-soft text-accent" : "text-muted hover:bg-c-high hover:text-fg",
        className,
      )}
    >
      {children}
    </button>
  );
}

// ---- form controls -----------------------------------------------------------

const CONTROL =
  "h-9 w-full rounded-[10px] border border-line-strong bg-c-lowest px-3 text-[13px] text-fg placeholder:text-faint " +
  "hover:border-faint focus:border-accent disabled:opacity-50 aria-[invalid=true]:border-crit";

export function Input({ className, ...rest }: React.ComponentProps<"input">) {
  const describedBy = useDescribedBy(rest["aria-describedby"]);
  return <input {...rest} aria-describedby={describedBy} className={cx(CONTROL, className)} />;
}

/** Password input with a show / hide toggle. */
export function PasswordInput({ className, ...rest }: Omit<InputHTMLAttributes<HTMLInputElement>, "type">) {
  const [shown, setShown] = useState(false);
  const describedBy = useDescribedBy(rest["aria-describedby"]);
  return (
    <div className="relative">
      <input {...rest} aria-describedby={describedBy} type={shown ? "text" : "password"} className={cx(CONTROL, "pr-10", className)} />
      <button
        type="button"
        onClick={() => setShown((s) => !s)}
        aria-label={shown ? "Hide password" : "Show password"}
        aria-pressed={shown}
        title={shown ? "Hide password" : "Show password"}
        className="absolute right-1.5 top-1/2 flex h-7 w-7 -translate-y-1/2 items-center justify-center rounded-full text-faint hover:bg-c-high hover:text-fg"
      >
        {shown ? <EyeOff size={16} /> : <Eye size={16} />}
      </button>
    </div>
  );
}

export function Select({ className, children, ...rest }: SelectHTMLAttributes<HTMLSelectElement>) {
  const describedBy = useDescribedBy(rest["aria-describedby"]);
  return (
    <div className={cx("relative", className?.includes("w-") ? undefined : "w-full")}>
      <select {...rest} aria-describedby={describedBy} className={cx(CONTROL, "appearance-none pr-8", className)}>
        {children}
      </select>
      <ChevronDown size={15} aria-hidden className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-faint" />
    </div>
  );
}

/** Search box with a magnifier and an optional keyboard hint. */
export function SearchField({
  value,
  onChange,
  placeholder = "Search",
  label,
  shortcut,
  className,
  inputRef,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  label: string;
  shortcut?: string;
  className?: string;
  inputRef?: React.Ref<HTMLInputElement>;
}) {
  return (
    <div className={cx("relative", className)}>
      <Search size={15} aria-hidden className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-faint" />
      <input
        ref={inputRef}
        type="search"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        aria-label={label}
        spellCheck={false}
        className={cx(CONTROL, "pl-9", (value || shortcut) && "pr-14")}
      />
      {value ? (
        <button type="button" aria-label="Clear search" onClick={() => onChange("")} className="absolute right-2 top-1/2 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded-full text-faint hover:bg-c-high hover:text-fg">
          <X size={14} />
        </button>
      ) : shortcut ? (
        <kbd className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2">{shortcut}</kbd>
      ) : null}
    </div>
  );
}

export function Checkbox({ label, className, ...rest }: InputHTMLAttributes<HTMLInputElement> & { label: ReactNode }) {
  return (
    <label className={cx("inline-flex cursor-pointer items-center gap-2 text-[13px] text-fg", className)}>
      <input type="checkbox" {...rest} className="h-4 w-4 accent-[var(--primary)]" />
      <span>{label}</span>
    </label>
  );
}

/** On / off switch. Renders a real checkbox with role="switch". */
export function Switch({ label, description, checked, onChange, disabled }: { label: ReactNode; description?: ReactNode; checked: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <label className={cx("flex cursor-pointer items-start gap-3", disabled && "cursor-not-allowed opacity-50")}>
      <input type="checkbox" role="switch" className="peer sr-only" checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} />
      <span
        aria-hidden
        className={cx(
          "relative mt-0.5 h-5 w-9 shrink-0 rounded-full border transition-colors peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-[var(--primary)]",
          checked ? "border-accent bg-accent" : "border-line-strong bg-c-highest",
        )}
      >
        <span className={cx("absolute top-[3px] h-3 w-3 rounded-full transition-all", checked ? "left-[19px] bg-white" : "left-[3px] bg-faint")} />
      </span>
      <span className="min-w-0">
        <span className="block text-[13px] text-fg">{label}</span>
        {description && <span className="block text-xs text-faint">{description}</span>}
      </span>
    </label>
  );
}

/** Lets controls inside a Field point at its hint or error (aria-describedby). */
const FieldContext = createContext<string | undefined>(undefined);

/** aria-describedby for a control: the enclosing Field's message plus any given. */
function useDescribedBy(own?: string): string | undefined {
  const field = useContext(FieldContext);
  return [own, field].filter(Boolean).join(" ") || undefined;
}

export function Field({ label, hint, error, required, children }: { label: string; hint?: string; error?: string; required?: boolean; children: ReactNode }) {
  const id = useId();
  const message = error || hint ? `${id}-msg` : undefined;
  return (
    <div>
      <label className="block">
        {/* The label holds only the label text and the control, so the
            accessible name is exactly `label`; the required marker is drawn
            by CSS and the hint / error are linked with aria-describedby. */}
        <span className={cx("mb-1.5 block text-xs font-medium text-muted", required && "after:ml-0.5 after:text-[var(--crit-text)] after:content-['*']")}>{label}</span>
        <FieldContext.Provider value={message}>{children}</FieldContext.Provider>
      </label>
      {error ? (
        <span id={message} role="alert" className="mt-1 flex items-center gap-1 text-xs text-crit">
          <AlertTriangle size={12} aria-hidden />
          {error}
        </span>
      ) : hint ? (
        <span id={message} className="mt-1 block text-xs text-faint">
          {hint}
        </span>
      ) : null}
    </div>
  );
}

/** Two to five mutually exclusive options shown side by side. */
export function SegmentedControl<T extends string>({
  options,
  value,
  onChange,
  label,
  size = "md",
  className,
}: {
  options: Array<{ id: T; label: ReactNode; title?: string; disabled?: boolean }>;
  value: T;
  onChange: (v: T) => void;
  label: string;
  size?: "sm" | "md";
  className?: string;
}) {
  return (
    <div role="radiogroup" aria-label={label} className={cx("inline-flex rounded-full border border-line bg-c-lowest p-[3px]", className)}>
      {options.map((o) => (
        <button
          key={o.id}
          type="button"
          role="radio"
          aria-checked={value === o.id}
          title={o.title}
          disabled={o.disabled}
          onClick={() => onChange(o.id)}
          className={cx(
            "flex-1 rounded-full px-3 font-medium whitespace-nowrap transition-colors disabled:opacity-40",
            size === "sm" ? "h-6 text-xs" : "h-[30px] text-[13px]",
            value === o.id ? "bg-accent-strong text-accent-fg" : "text-muted hover:text-fg",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

// ---- status ------------------------------------------------------------------

export type Tone = "ok" | "warn" | "crit" | "info" | "neutral";

const TONE_TEXT: Record<Tone, string> = {
  ok: "text-ok",
  warn: "text-warn",
  crit: "text-crit",
  info: "text-info",
  neutral: "text-faint",
};

export function statusTone(status: string): Tone {
  switch (status) {
    case "online":
    case "live":
    case "success":
    case "complete":
      return "ok";
    case "offline":
    case "auth_failed":
    case "error":
    case "critical":
    case "failure":
    case "denied":
    case "corrupt":
    case "missing":
      return "crit";
    case "reconnecting":
    case "connecting":
    case "warning":
    case "interrupted":
    case "waiting":
      return "warn";
    case "info":
    case "recording":
      return "info";
    default:
      return "neutral";
  }
}

const STATUS_LABEL: Record<string, string> = {
  online: "Online",
  offline: "Offline",
  unknown: "Not checked",
  auth_failed: "Login rejected",
  error: "Error",
  live: "Live",
  connecting: "Connecting",
  reconnecting: "Reconnecting",
  idle: "Idle",
  stopped: "Stopped",
  unsupported: "Unsupported",
  complete: "Complete",
  recording: "Recording",
  interrupted: "Interrupted",
  corrupt: "Damaged",
  missing: "File missing",
  waiting: "Waiting for video",
  disabled: "Disabled",
  no_camera: "No camera",
  // Event severities.
  critical: "Critical",
  warning: "Warning",
  info: "Info",
};

export function statusLabel(status: string): string {
  return STATUS_LABEL[status] ?? status;
}

/**
 * Status marker whose shape also encodes the tone, for colour-blind users:
 * ok = circle, crit = square, warn = diamond, info = circle, neutral = ring.
 */
export function StatusDot({ tone, className }: { tone: Tone; className?: string }) {
  const shape: Record<Tone, string> = {
    ok: "rounded-full bg-ok",
    info: "rounded-full bg-info",
    crit: "rounded-[2px] bg-crit",
    warn: "rotate-45 rounded-[1px] bg-warn",
    neutral: "rounded-full border-2 border-faint",
  };
  return <span aria-hidden data-tone={tone} className={cx("inline-block h-2 w-2 shrink-0", shape[tone], className)} />;
}

/** Status with colour, shape and text, so state never relies on colour alone. */
export function Status({ status, label, title }: { status: string; label?: string; title?: string }) {
  const tone = statusTone(status);
  return (
    <span title={title} className={cx("inline-flex items-center gap-1.5 text-xs font-medium whitespace-nowrap", TONE_TEXT[tone])}>
      <StatusDot tone={tone} />
      {label ?? statusLabel(status)}
    </span>
  );
}

/** Small outlined chip for attributes (PTZ, ONVIF, Disabled...). */
export function Badge({ tone = "neutral", icon, children, title }: { tone?: Tone; icon?: ReactNode; children: ReactNode; title?: string }) {
  const tones: Record<Tone, string> = {
    ok: "text-ok border-ok/40 bg-ok/10",
    warn: "text-warn border-warn/45 bg-warn/10",
    crit: "text-crit border-crit/45 bg-crit/10",
    info: "text-info border-info/45 bg-info/10",
    neutral: "text-muted border-line-strong bg-transparent",
  };
  return (
    <span title={title} className={cx("inline-flex h-[22px] items-center gap-1 rounded-md border px-2 text-[11px] font-medium whitespace-nowrap", tones[tone])}>
      {icon}
      {children}
    </span>
  );
}

/** Marks a module or action that has no working backend yet. */
export function UnavailableBadge({ label = "Soon", title = "Not available yet: this function has no backend" }: { label?: string; title?: string }) {
  return (
    <span title={title} className="inline-flex h-[18px] shrink-0 items-center rounded-md border border-line px-1.5 text-[10px] font-medium text-faint">
      {label}
    </span>
  );
}

// ---- layout ------------------------------------------------------------------

export function Card({ title, actions, children, className }: { title?: ReactNode; actions?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={cx("rounded-lg border border-line bg-surface", className)}>
      {(title || actions) && (
        <header className="flex h-12 items-center justify-between gap-2 border-b border-line px-4">
          <h2 className="truncate text-[15px] font-medium text-fg">{title}</h2>
          <div className="flex items-center gap-1">{actions}</div>
        </header>
      )}
      {children}
    </section>
  );
}

/**
 * Page title row. Large title (26 px), optional round icon and description,
 * actions on the right.
 */
export function PageHeader({ title, description, actions, icon, size = "page" }: { title: string; description?: ReactNode; actions?: ReactNode; icon?: ReactNode; size?: "page" | "section" }) {
  if (size === "section")
    return (
      <div className="flex shrink-0 items-center justify-between gap-4 px-5 pb-2 pt-4">
        <div className="min-w-0">
          <h2 className="truncate text-[19px] leading-tight font-semibold text-fg">{title}</h2>
          {description && <p className="mt-0.5 text-[13px] text-muted">{description}</p>}
        </div>
        <div className="flex shrink-0 items-center gap-2">{actions}</div>
      </div>
    );
  return (
    <div className="flex shrink-0 items-center justify-between gap-4 px-5 pb-3 pt-4">
      <div className="flex min-w-0 items-center gap-3.5">
        {icon && (
          <div aria-hidden className="flex h-12 w-12 shrink-0 items-center justify-center rounded-full bg-pc text-on-pc">
            {icon}
          </div>
        )}
        <div className="min-w-0">
          <h1 className="truncate text-[26px] leading-tight font-semibold tracking-[-0.2px] text-fg">{title}</h1>
          {description && <p className="mt-0.5 truncate text-[13px] text-muted">{description}</p>}
        </div>
      </div>
      <div className="flex shrink-0 items-center gap-2">{actions}</div>
    </div>
  );
}

export function Spinner({ label }: { label?: string }) {
  return (
    <div role="status" className="flex items-center justify-center gap-2 p-6 text-muted">
      <Loader2 size={16} className="spin" aria-hidden />
      <span className="text-xs">{label ?? "Loading"}</span>
    </div>
  );
}

export function EmptyState({ icon, title, children, action }: { icon?: ReactNode; title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex flex-col items-center justify-center gap-2 px-6 py-12 text-center">
      {icon && <div className="mb-1 flex h-12 w-12 items-center justify-center rounded-full bg-c text-faint">{icon}</div>}
      <div className="text-[15px] font-medium text-fg">{title}</div>
      {children && <div className="max-w-md text-[13px] text-muted">{children}</div>}
      {action && <div className="mt-2">{action}</div>}
    </div>
  );
}

export function Notice({ tone = "info", children }: { tone?: Tone; children: ReactNode }) {
  const tones: Record<Tone, string> = {
    ok: "border-ok/40 bg-ok/8",
    warn: "border-warn/45 bg-warn/8",
    crit: "border-crit/45 bg-crit/8",
    info: "border-info/45 bg-info/8",
    neutral: "border-line bg-c-low",
  };
  return (
    <div className={cx("flex items-start gap-2 rounded-[10px] border px-3 py-2 text-[13px]", tones[tone])}>
      <StatusDot tone={tone} className="mt-[5px]" />
      <span className="min-w-0 text-fg">{children}</span>
    </div>
  );
}

// ---- tables ------------------------------------------------------------------

export function Table({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div className={cx("overflow-auto", className)}>
      <table className="w-full border-collapse text-left text-[13px]">{children}</table>
    </div>
  );
}

export function Th({ children, className, ...rest }: { children?: ReactNode; className?: string } & React.ThHTMLAttributes<HTMLTableCellElement>) {
  return (
    <th {...rest} className={cx("sticky top-0 z-10 h-10 border-b border-line bg-c-low px-3 text-xs font-medium whitespace-nowrap text-muted", className)}>
      {children}
    </th>
  );
}

/** Column header that sorts. `dir` is the current direction if this column is active. */
export function SortTh<K extends string>({ label, column, sort, onSort, className }: { label: string; column: K; sort: { key: K; dir: "asc" | "desc" }; onSort: (key: K) => void; className?: string }) {
  const active = sort.key === column;
  return (
    <Th className={className} aria-sort={active ? (sort.dir === "asc" ? "ascending" : "descending") : "none"}>
      <button type="button" onClick={() => onSort(column)} className={cx("-mx-1 inline-flex min-h-6 items-center gap-1 rounded px-1 hover:text-fg", active && "text-fg")}>
        {label}
        {active ? sort.dir === "asc" ? <ArrowUp size={13} aria-hidden /> : <ArrowDown size={13} aria-hidden /> : <ChevronsUpDown size={13} aria-hidden className="text-faint" />}
      </button>
    </Th>
  );
}

export function Td({ children, className, title }: { children?: ReactNode; className?: string; title?: string }) {
  return (
    <td title={title} className={cx("h-10 border-b border-line px-3 align-middle", className)}>
      {children}
    </td>
  );
}

/** Pagination footer: "Showing a–b of n", rows per page, page buttons. */
export function Pagination({
  page,
  pageSize,
  total,
  onPage,
  onPageSize,
  sizes = [12, 25, 50, 100],
  noun = "items",
}: {
  page: number;
  pageSize: number;
  total: number;
  onPage: (p: number) => void;
  onPageSize: (s: number) => void;
  sizes?: number[];
  noun?: string;
}) {
  const pages = Math.max(1, Math.ceil(total / pageSize));
  const first = total === 0 ? 0 : (page - 1) * pageSize + 1;
  const last = Math.min(total, page * pageSize);
  const nums = pageNumbers(page, pages);
  return (
    <nav aria-label="Pagination" className="flex items-center gap-3 px-4 py-2.5 text-[13px] text-muted">
      <span className="tabular">
        Showing {first}–{last} of {total} {noun}
      </span>
      <span className="flex-1" />
      <label className="flex items-center gap-2">
        Rows per page
        <Select value={pageSize} onChange={(e) => onPageSize(Number(e.target.value))} className="!h-8 !w-20">
          {sizes.map((s) => (
            <option key={s} value={s}>
              {s}
            </option>
          ))}
        </Select>
      </label>
      <div className="flex items-center gap-1">
        <IconButton label="Previous page" size="md" disabled={page <= 1} onClick={() => onPage(page - 1)}>
          <ChevronLeft size={16} />
        </IconButton>
        {nums.map((n, i) =>
          n === null ? (
            <span key={`gap${i}`} className="w-6 text-center text-faint">
              …
            </span>
          ) : (
            <button
              key={n}
              type="button"
              aria-current={n === page ? "page" : undefined}
              onClick={() => onPage(n)}
              className={cx("tabular h-8 min-w-8 rounded-full px-2 text-[13px]", n === page ? "bg-accent-strong font-semibold text-accent-fg" : "text-muted hover:bg-c-high hover:text-fg")}
            >
              {n}
            </button>
          ),
        )}
        <IconButton label="Next page" size="md" disabled={page >= pages} onClick={() => onPage(page + 1)}>
          <ChevronRight size={16} />
        </IconButton>
      </div>
    </nav>
  );
}

/** Page numbers to show, with null for a gap. Exported for tests. */
export function pageNumbers(page: number, pages: number): Array<number | null> {
  if (pages <= 7) return Array.from({ length: pages }, (_, i) => i + 1);
  const out: Array<number | null> = [1];
  const start = Math.max(2, page - 1);
  const end = Math.min(pages - 1, page + 1);
  if (start > 2) out.push(null);
  for (let n = start; n <= end; n++) out.push(n);
  if (end < pages - 1) out.push(null);
  out.push(pages);
  return out;
}

// ---- tabs --------------------------------------------------------------------

export function Tabs<T extends string>({ tabs, value, onChange, className }: { tabs: Array<{ id: T; label: ReactNode; disabled?: boolean; title?: string }>; value: T; onChange: (id: T) => void; className?: string }) {
  const refs = useRef<Array<HTMLButtonElement | null>>([]);
  const move = (from: number, step: number) => {
    for (let i = 1; i <= tabs.length; i++) {
      const next = (from + step * i + tabs.length) % tabs.length;
      if (!tabs[next].disabled) {
        refs.current[next]?.focus();
        onChange(tabs[next].id);
        return;
      }
    }
  };
  return (
    <div role="tablist" className={cx("flex gap-1 border-b border-line px-4", className)}>
      {tabs.map((t, i) => (
        <button
          key={t.id}
          ref={(el) => {
            refs.current[i] = el;
          }}
          role="tab"
          type="button"
          aria-selected={value === t.id}
          aria-disabled={t.disabled || undefined}
          tabIndex={value === t.id ? 0 : -1}
          title={t.title}
          onClick={() => !t.disabled && onChange(t.id)}
          onKeyDown={(e) => {
            if (e.key === "ArrowRight") move(i, 1);
            else if (e.key === "ArrowLeft") move(i, -1);
            else return;
            e.preventDefault();
          }}
          className={cx(
            "relative flex h-11 items-center gap-2 px-4 text-[13px] font-medium transition-colors",
            value === t.id ? "text-fg" : t.disabled ? "cursor-not-allowed text-disabled" : "text-muted hover:text-fg",
          )}
        >
          {t.label}
          {value === t.id && <span aria-hidden className="absolute inset-x-2 -bottom-px h-[3px] rounded-t-[3px] bg-accent" />}
        </button>
      ))}
    </div>
  );
}

// ---- tooltip -----------------------------------------------------------------

/** Tooltip shown on hover and keyboard focus, linked with aria-describedby. */
export function Tooltip({ text, children, side = "top" }: { text: string; children: ReactNode; side?: "top" | "bottom" }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  return (
    <span
      className="relative inline-flex"
      aria-describedby={open ? id : undefined}
      onMouseEnter={() => setOpen(true)}
      onMouseLeave={() => setOpen(false)}
      onFocus={() => setOpen(true)}
      onBlur={() => setOpen(false)}
      onKeyDown={(e) => e.key === "Escape" && setOpen(false)}
    >
      {children}
      {open && (
        <span
          role="tooltip"
          id={id}
          className={cx(
            "pointer-events-none absolute left-1/2 z-[80] -translate-x-1/2 whitespace-nowrap rounded-md border border-line-strong bg-c-highest px-2 py-1 text-[11px] text-fg",
            side === "top" ? "bottom-full mb-1.5" : "top-full mt-1.5",
          )}
          style={{ boxShadow: "var(--shadow-sm)" }}
        >
          {text}
        </span>
      )}
    </span>
  );
}

// ---- dialogs -----------------------------------------------------------------

/** Keeps Tab focus inside `root` while it is open. */
function trapFocus(root: HTMLElement | null, e: KeyboardEvent) {
  if (e.key !== "Tab" || !root) return;
  const items = Array.from(root.querySelectorAll<HTMLElement>('button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])')).filter(
    (el) => el.offsetParent !== null || el === document.activeElement,
  );
  if (items.length === 0) return;
  const first = items[0];
  const last = items[items.length - 1];
  if (e.shiftKey && document.activeElement === first) {
    last.focus();
    e.preventDefault();
  } else if (!e.shiftKey && document.activeElement === last) {
    first.focus();
    e.preventDefault();
  }
}

interface ModalProps {
  title: string;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
  width?: number;
  icon?: ReactNode;
  /** False: no Close button, and Escape does nothing (FE-09). Clicking outside never closes. */
  dismissible?: boolean;
}

export function Modal({ title, onClose, children, footer, width = 520, icon, dismissible = true }: ModalProps) {
  const titleId = useId();
  const panel = useRef<HTMLDivElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const dismissRef = useRef(dismissible);
  dismissRef.current = dismissible;

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    // Focus the first control so keyboard users start inside the dialog,
    // or the one marked data-autofocus (e.g. Close rather than an action).
    const first =
      panel.current?.querySelector<HTMLElement>("[data-autofocus]") ?? panel.current?.querySelector<HTMLElement>("input, select, textarea, button:not([data-close])");
    (first ?? panel.current)?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        if (dismissRef.current) closeRef.current();
      } else trapFocus(panel.current, e);
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      previous?.focus?.();
    };
  }, []);

  return (
    // A click outside never closes a dialog (owner: "without clicking close do
    // not close the window"): only Close / ✕, the dialog's own buttons or Escape.
    <div className="fixed inset-0 z-50 flex items-center justify-center p-6" style={{ background: "var(--scrim)" }}>
      <div
        ref={panel}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        style={{ width, boxShadow: "var(--shadow)" }}
        className="rise flex max-h-full max-w-full flex-col rounded-xl border border-line-strong bg-c-low"
      >
        <header className="flex shrink-0 items-center justify-between gap-3 px-5 pb-2 pt-4">
          <h2 id={titleId} className="flex items-center gap-2.5 text-lg font-semibold">
            {icon}
            {title}
          </h2>
          {dismissible && (
            <IconButton label="Close" size="md" data-close onClick={onClose}>
              <X size={18} />
            </IconButton>
          )}
        </header>
        <div className="min-h-0 flex-1 overflow-auto px-5 py-3">{children}</div>
        {footer && <footer className="flex shrink-0 justify-end gap-2 px-5 pb-4 pt-3">{footer}</footer>}
      </div>
    </div>
  );
}

interface ConfirmProps {
  title: string;
  message: ReactNode;
  confirmLabel: string;
  danger?: boolean;
  busy?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}

export function Confirm({ title, message, confirmLabel, danger, busy, onConfirm, onCancel }: ConfirmProps) {
  return (
    <Modal
      title={title}
      onClose={onCancel}
      width={440}
      icon={danger ? <AlertTriangle size={20} className="text-crit" aria-hidden /> : undefined}
      footer={
        <>
          <Button variant="tonal" onClick={onCancel}>
            Cancel
          </Button>
          <Button variant={danger ? "filled" : "filled"} className={danger ? "!bg-crit !text-[#2b0609] hover:!bg-crit/90" : undefined} busy={busy} onClick={onConfirm}>
            {confirmLabel}
          </Button>
        </>
      }
    >
      <div className="text-[13px] text-muted">{message}</div>
    </Modal>
  );
}

/**
 * Side panel docked on the right of the page (not modal: the page stays
 * usable beside it). Escape closes it.
 */
export function Drawer({ title, onClose, children, footer, width = 380, header }: { title: string; onClose: () => void; children: ReactNode; footer?: ReactNode; width?: number; header?: ReactNode }) {
  const titleId = useId();
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const panel = useRef<HTMLElement>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && panel.current?.contains(document.activeElement) && !document.querySelector('[role="dialog"][aria-modal="true"]')) {
        e.stopPropagation();
        closeRef.current();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
  return (
    <aside
      ref={panel}
      role="dialog"
      aria-modal="false"
      aria-labelledby={titleId}
      style={{ width }}
      className="slide-in flex min-h-0 shrink-0 flex-col rounded-xl border border-line bg-c-low"
    >
      <header className="flex shrink-0 items-center gap-2 px-5 pb-3 pt-4">
        <h2 id={titleId} className="min-w-0 flex-1 truncate text-xl font-semibold">
          {title}
        </h2>
        <IconButton label="Close" size="md" onClick={onClose}>
          <X size={18} />
        </IconButton>
      </header>
      {header}
      <div className="min-h-0 flex-1 overflow-auto px-5 py-3">{children}</div>
      {footer && <footer className="grid shrink-0 grid-cols-2 gap-2.5 border-t border-line px-5 py-4">{footer}</footer>}
    </aside>
  );
}

// ---- menus -------------------------------------------------------------------

export interface MenuItem {
  label: string;
  onSelect: () => void;
  disabled?: boolean;
  danger?: boolean;
  separatorBefore?: boolean;
  icon?: ReactNode;
  shortcut?: string;
  checked?: boolean;
}

export function ContextMenu({ x, y, items, onClose, label = "Actions" }: { x: number; y: number; items: MenuItem[]; onClose: () => void; label?: string }) {
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const close = () => onClose();
    const onKey = (e: KeyboardEvent) => {
      const buttons = Array.from(ref.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? []);
      const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
      if (e.key === "Escape" || e.key === "Tab") onClose();
      else if (e.key === "ArrowDown") buttons[(index + 1) % buttons.length]?.focus();
      else if (e.key === "ArrowUp") buttons[(index - 1 + buttons.length) % buttons.length]?.focus();
      else if (e.key === "Home") buttons[0]?.focus();
      else if (e.key === "End") buttons[buttons.length - 1]?.focus();
      else return;
      e.preventDefault();
      // Other window key handlers (Live View tiles, Playback) do not also act.
      e.stopImmediatePropagation();
    };
    window.addEventListener("mousedown", close);
    window.addEventListener("blur", close);
    window.addEventListener("keydown", onKey, true);
    ref.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus();
    return () => {
      window.removeEventListener("mousedown", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [onClose]);

  // Keep the menu inside the window.
  const left = Math.max(4, Math.min(x, window.innerWidth - 236));
  const top = Math.max(4, Math.min(y, window.innerHeight - items.length * 34 - 24));

  return (
    <div
      ref={ref}
      role="menu"
      aria-label={label}
      style={{ left, top, boxShadow: "var(--shadow)" }}
      // Above toasts (z-[70]): a toast must not cover the menu just opened (D-14).
      className="rise fixed z-[75] min-w-56 rounded-xl border border-line-strong bg-c-high p-1.5"
      onMouseDown={(e) => e.stopPropagation()}
    >
      {items.map((item) => (
        <div key={item.label}>
          {item.separatorBefore && <div className="mx-1 my-1 border-t border-line" />}
          <button
            role={item.checked === undefined ? "menuitem" : "menuitemcheckbox"}
            aria-checked={item.checked}
            type="button"
            disabled={item.disabled}
            onClick={() => {
              onClose();
              item.onSelect();
            }}
            className={cx(
              "flex h-8 w-full items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] disabled:opacity-40",
              "hover:bg-c-highest focus:bg-c-highest focus:outline-none",
              item.danger ? "text-crit" : "text-fg",
            )}
          >
            <span aria-hidden className={cx("flex w-4 justify-center", item.danger ? "text-crit" : "text-muted")}>
              {item.checked ? <Check size={15} /> : item.icon}
            </span>
            <span className="flex-1">{item.label}</span>
            {item.shortcut && <kbd>{item.shortcut}</kbd>}
          </button>
        </div>
      ))}
    </div>
  );
}

/** Opens a ContextMenu below an anchor button. */
export function MenuButton({ label, icon, items, buttonClassName, children }: { label: string; icon?: ReactNode; items: MenuItem[]; buttonClassName?: string; children?: ReactNode }) {
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const ref = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button
        ref={ref}
        type="button"
        aria-haspopup="menu"
        aria-expanded={at !== null}
        aria-label={children ? undefined : label}
        title={label}
        className={buttonClassName}
        onMouseDown={(e) => e.stopPropagation()}
        onClick={() => {
          if (at) return setAt(null);
          const r = ref.current!.getBoundingClientRect();
          setAt({ x: r.right - 224, y: r.bottom + 6 });
        }}
      >
        {icon}
        {children}
      </button>
      {at && (
        <ContextMenu
          x={at.x}
          y={at.y}
          items={items}
          label={label}
          onClose={() => {
            setAt(null);
            ref.current?.focus();
          }}
        />
      )}
    </>
  );
}
