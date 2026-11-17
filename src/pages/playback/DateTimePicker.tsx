// A date and time field that opens a Material 3 style date picker (a modal
// card with the chosen date as a headline, the month grid, a time field and
// Cancel / OK). The month grid marks the days on which the chosen cameras
// have recordings, so the picker replaces the always-open calendar and
// leaves the Playback panel's space to the camera list.

import { CalendarDays } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Button, cx } from "../../components/ui";
import { RecordingCalendar } from "./RecordingCalendar";
import { dayKey, monthStart } from "./calendar";
import { fromLocalInput, toLocalInput } from "./search";

const HEADLINE = new Intl.DateTimeFormat(undefined, { weekday: "short", day: "numeric", month: "short", year: "numeric" });
const FIELD = new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "2-digit", year: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" });
const DATE = new Intl.DateTimeFormat(undefined, { day: "2-digit", month: "2-digit", year: "numeric" });
const TIME = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" });

/** Sets the date of `value` to `day`, keeping its time of day. Exported for tests. */
export function withDay(value: number, day: number): number {
  const v = new Date(Number.isFinite(value) ? value : day);
  const d = new Date(day);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate(), v.getHours(), v.getMinutes(), v.getSeconds()).getTime();
}

/** Sets the time of day of `value` from "HH:MM[:SS]". Exported for tests. */
export function withTime(value: number, hhmmss: string): number {
  const m = /^(\d{2}):(\d{2})(?::(\d{2}))?$/.exec(hhmmss);
  if (!m || !Number.isFinite(value)) return value;
  const d = new Date(value);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate(), Number(m[1]), Number(m[2]), Number(m[3] ?? 0)).getTime();
}

const CARD_W = 300;
const CARD_H = 470;
const MARGIN = 8;

export function DateTimePicker({
  label,
  value,
  onChange,
  month,
  onMonth,
  marked,
  loading,
  note,
}: {
  label: string;
  /** "YYYY-MM-DDTHH:MM:SS", local time. */
  value: string;
  onChange: (v: string) => void;
  month: number;
  onMonth: (first: number) => void;
  /** Days ("YYYY-MM-DD") with recordings for the chosen cameras. */
  marked: Set<string>;
  loading: boolean;
  note?: string;
}) {
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState<number>(NaN);
  const card = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLButtonElement>(null);
  /** Where the card opens: always inside the window (the End field sits at the panel's right edge). */
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const ms = fromLocalInput(value);

  const place = () => {
    const r = field.current?.getBoundingClientRect();
    if (!r) return;
    const w = CARD_W;
    const h = card.current?.offsetHeight ?? CARD_H;
    const left = Math.max(MARGIN, Math.min(r.left, window.innerWidth - w - MARGIN));
    const below = r.bottom + 6;
    const top = below + h + MARGIN <= window.innerHeight ? below : Math.max(MARGIN, r.top - 6 - h);
    setPos({ left, top });
  };

  const show = () => {
    const start = Number.isFinite(ms) ? ms : Date.now();
    setDraft(start);
    onMonth(monthStart(start));
    place();
    setOpen(true);
  };

  // Once open, place again with the card's real height; follow window resizes.
  useEffect(() => {
    if (!open) return;
    place();
    window.addEventListener("resize", place);
    return () => window.removeEventListener("resize", place);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    const onDown = (e: MouseEvent) => {
      if (card.current && !card.current.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("mousedown", onDown);
    };
  }, [open]);

  const time = Number.isFinite(draft) ? toLocalInput(draft).slice(11, 19) : "00:00:00";

  return (
    <div className="relative">
      <span className="mb-1 block text-xs font-medium text-muted">{label}</span>
      <button
        ref={field}
        type="button"
        aria-label={`${label}: ${Number.isFinite(ms) ? FIELD.format(new Date(ms)) : "not set"}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => (open ? setOpen(false) : show())}
        className={cx(
          "tabular flex min-h-11 w-full items-center gap-2 rounded-[10px] border bg-c-lowest px-2.5 py-1 text-left text-[12.5px] text-fg hover:border-line-strong",
          open ? "border-accent" : "border-line",
        )}
      >
        <CalendarDays size={15} className="shrink-0 text-accent" aria-hidden />
        {/* Date and time on two lines, so the narrow panel never cuts the time off. */}
        {Number.isFinite(ms) ? (
          <span className="flex min-w-0 flex-1 flex-col leading-tight">
            <span className="truncate">{DATE.format(new Date(ms))}</span>
            <span className="truncate font-medium">{TIME.format(new Date(ms))}</span>
          </span>
        ) : (
          <span className="min-w-0 flex-1 truncate">Choose…</span>
        )}
      </button>
      {open && (
        <div
          ref={card}
          role="dialog"
          aria-label={`${label} picker`}
          style={pos ? { left: pos.left, top: pos.top } : undefined}
          className="fixed z-50 w-[300px] max-w-[calc(100vw-16px)] rounded-[28px] border border-line bg-c-high p-3 shadow-2xl"
        >
          <div className="px-3 pb-2 pt-1">
            <div className="text-[12px] font-medium text-muted">{label}</div>
            <div className="mt-1 text-[22px] font-normal leading-tight text-fg">{Number.isFinite(draft) ? HEADLINE.format(new Date(draft)) : "—"}</div>
          </div>
          <div className="border-t border-line pt-2">
            <RecordingCalendar
              month={month}
              onMonth={onMonth}
              marked={marked}
              selected={Number.isFinite(draft) ? new Set([dayKey(draft)]) : new Set()}
              loading={loading}
              note={note}
              onPick={(day) => setDraft((d) => withDay(d, day))}
            />
          </div>
          <label className="mt-2 flex items-center justify-between gap-2 px-2 text-[12px] text-muted">
            Time
            <input
              type="time"
              step={1}
              aria-label={`${label} time`}
              value={time}
              onChange={(e) => setDraft((d) => withTime(d, e.target.value))}
              className="tabular h-8 w-[130px] rounded-[10px] border border-line-strong bg-c-lowest px-2 text-[12.5px] text-fg [color-scheme:dark]"
            />
          </label>
          <div className="mt-3 flex justify-end gap-1">
            <Button variant="text" onClick={() => setOpen(false)}>
              Cancel
            </Button>
            <Button
              variant="text"
              disabled={!Number.isFinite(draft)}
              onClick={() => {
                onChange(toLocalInput(draft));
                setOpen(false);
              }}
            >
              OK
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
