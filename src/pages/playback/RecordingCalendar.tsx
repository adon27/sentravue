// Month calendar for Playback. Days with recordings for the chosen cameras
// carry a dot (and say so to screen readers); clicking a day searches that
// whole day, as in SmartPSS. Arrow keys move between days.

import { ChevronLeft, ChevronRight, Loader2 } from "lucide-react";
import { useRef } from "react";
import { cx, IconButton } from "../../components/ui";
import { addMonths, dayKey, monthGrid } from "./calendar";

const MONTH = new Intl.DateTimeFormat(undefined, { month: "long", year: "numeric" });
const FULL = new Intl.DateTimeFormat(undefined, { weekday: "long", day: "numeric", month: "long", year: "numeric" });
const WEEKDAYS = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];

export function RecordingCalendar({
  month,
  onMonth,
  marked,
  selected,
  loading,
  note,
  onPick,
}: {
  /** First day of the month shown (local time, ms). */
  month: number;
  onMonth: (first: number) => void;
  /** Day keys ("YYYY-MM-DD") that have recordings. */
  marked: Set<string>;
  /** Day keys inside the searched period. */
  selected: Set<string>;
  loading: boolean;
  /** Short line under the calendar (e.g. what was checked, or a failure). */
  note?: string;
  onPick: (day: number) => void;
}) {
  const grid = monthGrid(month);
  const shownMonth = new Date(month).getMonth();
  const today = dayKey(Date.now());
  const refs = useRef<Array<HTMLButtonElement | null>>([]);

  const move = (i: number, step: number) => {
    const j = i + step;
    if (j < 0) {
      onMonth(addMonths(month, -1));
      return;
    }
    if (j >= grid.length) {
      onMonth(addMonths(month, 1));
      return;
    }
    refs.current[j]?.focus();
  };

  return (
    <div>
      <div className="mb-1 flex items-center gap-1">
        <IconButton label="Previous month" onClick={() => onMonth(addMonths(month, -1))}>
          <ChevronLeft size={16} />
        </IconButton>
        <h3 className="flex-1 text-center text-[13px] font-medium" aria-live="polite">
          {MONTH.format(new Date(month))}
        </h3>
        {loading && <Loader2 size={13} className="spin text-faint" aria-label="Checking for recordings" />}
        <IconButton label="Next month" onClick={() => onMonth(addMonths(month, 1))}>
          <ChevronRight size={16} />
        </IconButton>
      </div>
      <div role="grid" aria-label={`Recordings in ${MONTH.format(new Date(month))}`} className="grid grid-cols-7 gap-0.5 text-center">
        {WEEKDAYS.map((w) => (
          <div key={w} role="columnheader" className="pb-0.5 text-[10.5px] text-faint">
            {w}
          </div>
        ))}
        {grid.map((day, i) => {
          const key = dayKey(day);
          const has = marked.has(key);
          const inMonth = new Date(day).getMonth() === shownMonth;
          const sel = selected.has(key);
          return (
            <button
              key={key}
              ref={(el) => {
                refs.current[i] = el;
              }}
              type="button"
              role="gridcell"
              aria-selected={sel}
              aria-label={`${FULL.format(new Date(day))}${has ? ", has recordings" : ""}`}
              tabIndex={key === today || (i === 0 && !grid.some((d) => dayKey(d) === today)) ? 0 : -1}
              onClick={() => onPick(day)}
              onKeyDown={(e) => {
                const step = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 }[e.key];
                if (step === undefined) return;
                e.preventDefault();
                move(i, step);
              }}
              className={cx(
                "tabular relative flex h-7 items-center justify-center rounded-full text-[12px]",
                sel ? "bg-accent-strong font-semibold text-accent-fg" : inMonth ? "text-fg hover:bg-c-high" : "text-disabled hover:bg-c",
                key === today && !sel && "ring-1 ring-line-strong",
                has && !sel && "font-medium",
              )}
            >
              {new Date(day).getDate()}
              {has && <span aria-hidden className={cx("absolute bottom-[3px] h-1 w-1 rounded-full", sel ? "bg-white" : "bg-ok")} />}
            </button>
          );
        })}
      </div>
      <div className="mt-1 flex items-center gap-1.5 text-[11px] text-faint">
        <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-ok" />
        <span className="min-w-0 flex-1 truncate" title={note}>
          {note ?? "Recordings on that day"}
        </span>
      </div>
    </div>
  );
}
