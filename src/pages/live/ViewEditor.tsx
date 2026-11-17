// View editor: name a view, choose its grid (rows x columns), pick its
// cameras with tick boxes or by dragging, order the tiles, and save it with
// the existing layouts store (save_layout). "Open automatically in full
// screen" makes Live View open this view full screen after sign-in.

import { GripVertical, Minus, Plus, Save, X } from "lucide-react";
import { useState } from "react";
import { api, errorMessage, type CameraTree, type Layout } from "../../services/api";
import { useApp } from "../../services/store";
import { CameraList } from "../../components/CameraList";
import { Badge, Button, cx, Field, Input, Modal, Notice, Switch } from "../../components/ui";

export const MAX_GRID = 16;
const QUICK = [
  [1, 1],
  [2, 2],
  [3, 3],
  [3, 4],
  [4, 4],
  [5, 5],
  [6, 6],
  [8, 8],
] as const;

/** Tile list for a layout, length rows * cols. */
export function layoutTiles(l: Pick<Layout, "rows" | "cols" | "tiles">): Array<number | null> {
  const tiles: Array<number | null> = Array(l.rows * l.cols).fill(null);
  for (const t of l.tiles) if (t.index < tiles.length) tiles[t.index] = t.channel_id;
  return tiles;
}

/** Fits tiles into a new size, keeping cameras in order and filling gaps. Exported for tests. */
export function fitTiles(tiles: Array<number | null>, cells: number): Array<number | null> {
  const out = tiles.slice(0, cells);
  while (out.length < cells) out.push(null);
  const overflow = tiles.slice(cells).filter((t): t is number => t !== null);
  for (let i = 0; i < out.length && overflow.length > 0; i++) if (out[i] === null) out[i] = overflow.shift()!;
  return out;
}

function Stepper({ label, value, onChange }: { label: string; value: number; onChange: (v: number) => void }) {
  return (
    <div role="group" aria-label={label} className="flex items-center gap-1 rounded-[12px] border border-line-strong bg-c-lowest p-1">
      <span className="px-1.5 text-[11px] text-faint">{label}</span>
      <button type="button" aria-label={`Fewer ${label.toLowerCase()}`} disabled={value <= 1} onClick={() => onChange(value - 1)} className="flex h-7 w-7 items-center justify-center rounded-lg bg-c-high disabled:opacity-40">
        <Minus size={14} />
      </button>
      <span className="tabular w-6 text-center text-[15px] font-semibold" aria-live="polite">
        {value}
      </span>
      <button type="button" aria-label={`More ${label.toLowerCase()}`} disabled={value >= MAX_GRID} onClick={() => onChange(value + 1)} className="flex h-7 w-7 items-center justify-center rounded-lg bg-c-high disabled:opacity-40">
        <Plus size={14} />
      </button>
    </div>
  );
}

export function ViewEditor({
  tree,
  hosts,
  existing,
  initial,
  startup,
  onSaved,
  onClose,
}: {
  tree: CameraTree;
  hosts: Map<number, string>;
  /** The view being edited, or null for a new one. */
  existing: Layout | null;
  /** Starting grid for a new view (e.g. the current screen). */
  initial: { rows: number; cols: number; tiles: Array<number | null> };
  /** Whether this view is the one that opens full screen at start. */
  startup: boolean;
  onSaved: (layout: { id: number; rows: number; cols: number; tiles: Array<number | null> }, opts: { open: boolean; startup: boolean }) => void;
  onClose: () => void;
}) {
  const can = useApp((s) => s.can);
  const [name, setName] = useState(existing?.name ?? "");
  const [rows, setRows] = useState(existing?.rows ?? initial.rows);
  const [cols, setCols] = useState(existing?.cols ?? initial.cols);
  const [tiles, setTiles] = useState<Array<number | null>>(existing ? layoutTiles(existing) : initial.tiles.slice(0, initial.rows * initial.cols));
  const [favorite, setFavorite] = useState(existing?.is_favorite ?? false);
  const [shared, setShared] = useState(existing?.is_shared ?? false);
  const [autoOpen, setAutoOpen] = useState(startup);
  const [busy, setBusy] = useState<"save" | "open" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [touched, setTouched] = useState(false);
  const [dragFrom, setDragFrom] = useState<number | null>(null);
  const names = new Map(tree.channels.map((c) => [c.id, c.name]));
  const cells = rows * cols;
  const shown = fitTiles(tiles, cells);
  const picked = new Set(shown.filter((t): t is number => t !== null));
  const filled = picked.size;

  const resize = (r: number, c: number) => {
    setRows(r);
    setCols(c);
    setTiles((t) => fitTiles(t, r * c));
  };
  const toggle = (ids: number[], on: boolean) =>
    setTiles((t) => {
      let next = fitTiles(t, cells);
      if (on) {
        for (const id of ids) {
          if (next.includes(id)) continue;
          const free = next.indexOf(null);
          if (free === -1) break;
          next[free] = id;
        }
      } else next = next.map((x) => (x !== null && ids.includes(x) ? null : x));
      return next;
    });
  const dropOn = (index: number, data: { channel?: number; tile?: number }) =>
    setTiles((t) => {
      const next = fitTiles(t, cells);
      if (data.channel !== undefined) {
        const old = next.indexOf(data.channel);
        if (old !== -1) next[old] = next[index];
        next[index] = data.channel;
      } else if (data.tile !== undefined) {
        [next[data.tile], next[index]] = [next[index], next[data.tile]];
      }
      return next;
    });

  const save = async (open: boolean) => {
    setTouched(true);
    if (name.trim() === "") return;
    setBusy(open ? "open" : "save");
    setError(null);
    try {
      const id = await api.saveLayout(existing?.id ?? null, {
        name: name.trim(),
        rows,
        cols,
        tiles: shown.map((channel_id, index) => ({ index, channel_id })).filter((t) => t.channel_id !== null),
        is_favorite: favorite,
        is_shared: shared,
      });
      useApp.getState().toast("success", `View "${name.trim()}" saved.`);
      onSaved({ id, rows, cols, tiles: shown }, { open, startup: autoOpen });
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  };

  const tooMany = cells > 16;

  return (
    <Modal
      title={existing ? `Edit view: ${existing.name}` : "New view"}
      onClose={onClose}
      width={1180}
      footer={
        <>
          <span className="mr-auto self-center text-xs text-faint">Saved for {shared ? "all users" : "you"}; each user still sees only the cameras they are allowed to.</span>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="outlined" busy={busy === "open"} disabled={busy !== null} onClick={() => void save(true)}>
            Save and open
          </Button>
          <Button variant="filled" icon={<Save size={15} />} busy={busy === "save"} disabled={busy !== null} onClick={() => void save(false)}>
            Save view
          </Button>
        </>
      }
    >
      <div className="grid min-h-[480px] grid-cols-[290px_minmax(0,1fr)_290px] gap-5">
        <section className="grid content-start gap-4">
          <Field label="View name" required error={touched && name.trim() === "" ? "Enter a name for the view." : undefined}>
            <Input value={name} onChange={(e) => setName(e.target.value)} maxLength={64} placeholder="e.g. Control room TV · Academic" aria-invalid={touched && name.trim() === ""} />
          </Field>
          <div>
            <div className="mb-1.5 text-xs font-medium text-muted">Grid</div>
            <div className="flex flex-wrap items-center gap-2">
              <Stepper label="Rows" value={rows} onChange={(r) => resize(r, cols)} />
              <span className="text-faint">×</span>
              <Stepper label="Columns" value={cols} onChange={(c) => resize(rows, c)} />
            </div>
            <div className="mt-2 flex flex-wrap gap-1" role="group" aria-label="Quick grid sizes">
              {QUICK.map(([r, c]) => (
                <button
                  key={`${r}x${c}`}
                  type="button"
                  aria-pressed={rows === r && cols === c}
                  onClick={() => resize(r, c)}
                  className={cx("tabular h-7 rounded-lg border px-2.5 text-xs", rows === r && cols === c ? "border-accent-strong bg-accent-strong text-accent-fg" : "border-line text-muted hover:text-fg")}
                >
                  {r}×{c}
                </button>
              ))}
            </div>
            <p className="mt-1.5 text-[11px] text-faint">
              1 to {MAX_GRID} rows and columns · {cells} tiles
            </p>
            {tooMany && <p className="mt-1 text-[11px] text-warn">Large grids use sub streams; how many play smoothly depends on this computer (Settings → Diagnostics).</p>}
          </div>
          <div className="grid gap-3 rounded-[12px] border border-line bg-c-lowest p-3">
            <Switch label="Open automatically in full screen" description="After sign-in, Live View opens this view full screen. Only one view can do this; for an unattended TV, also tick “Sign in automatically on this computer” at sign-in." checked={autoOpen} onChange={setAutoOpen} />
            <Switch label="Favourite" description="Shown first in the Views list." checked={favorite} onChange={setFavorite} />
            {can("layouts.shared") && <Switch label="Share with all users" description="Users still see only the cameras they are allowed to." checked={shared} onChange={setShared} />}
          </div>
        </section>

        <section className="flex min-w-0 flex-col gap-2">
          <div className="flex items-center gap-2 text-xs font-medium text-muted">
            Tile order <span className="font-normal text-faint">drag to reorder, drop a camera on a tile</span>
            <span className="flex-1" />
            <Button
              variant="text"
              size="sm"
              onClick={() =>
                setTiles(() => {
                  const order = tree.channels.filter((c) => c.enabled).map((c) => c.id);
                  return fitTiles(order, cells);
                })
              }
            >
              Fill in list order
            </Button>
            <Button variant="text" size="sm" onClick={() => setTiles(Array(cells).fill(null))}>
              Clear
            </Button>
          </div>
          <div
            className="grid min-h-0 flex-1 gap-1.5 rounded-[12px] bg-video p-1.5"
            style={{ gridTemplateColumns: `repeat(${cols}, minmax(0,1fr))`, gridTemplateRows: `repeat(${rows}, minmax(28px,1fr))` }}
            aria-label={`Grid ${rows} by ${cols}`}
          >
            {shown.map((id, i) => (
              <div
                key={i}
                role="group"
                aria-label={id !== null ? `Position ${i + 1}: ${names.get(id) ?? "camera"}` : `Position ${i + 1}: empty`}
                draggable={id !== null}
                onDragStart={(e) => {
                  setDragFrom(i);
                  e.dataTransfer.setData("application/x-culvms-slot", String(i));
                  e.dataTransfer.effectAllowed = "move";
                }}
                onDragEnd={() => setDragFrom(null)}
                onDragOver={(e) => e.preventDefault()}
                onDrop={(e) => {
                  e.preventDefault();
                  const ch = e.dataTransfer.getData("application/x-culvms-channel");
                  const slot = e.dataTransfer.getData("application/x-culvms-slot");
                  if (ch) dropOn(i, { channel: Number(ch) });
                  else if (slot !== "") dropOn(i, { tile: Number(slot) });
                }}
                className={cx(
                  "relative flex min-h-0 items-center justify-center overflow-hidden rounded-md px-1 text-center",
                  id !== null ? "cursor-grab border border-[#2a4c8f] bg-gradient-to-br from-[#1a2b4a] to-[#0f1a2e]" : "border border-dashed border-line-strong",
                  dragFrom === i && "opacity-50",
                )}
              >
                <span className="tabular absolute left-1.5 top-1 text-[10px] text-faint">{i + 1}</span>
                {id !== null ? (
                  <>
                    <span className="truncate text-[12px] font-medium">{names.get(id) ?? "Unavailable camera"}</span>
                    {cells <= 36 && <GripVertical size={12} className="absolute bottom-1 left-1 text-faint" aria-hidden />}
                    <button
                      type="button"
                      aria-label={`Remove ${names.get(id) ?? "camera"} from position ${i + 1}`}
                      onClick={() => toggle([id], false)}
                      className="absolute right-1 top-1 flex h-5 w-5 items-center justify-center rounded bg-black/40 text-muted hover:text-fg"
                    >
                      <X size={12} />
                    </button>
                  </>
                ) : (
                  cells <= 36 && <span className="text-[11px] text-faint">Empty</span>
                )}
              </div>
            ))}
          </div>
          <p className="text-[11px] text-faint">
            {filled} of {cells} tiles filled. Empty tiles stay blank on screen.
          </p>
          {error && <Notice tone="crit">Not saved: {error}</Notice>}
        </section>

        <section className="flex min-h-0 flex-col gap-2">
          <div className="flex items-center gap-2 text-xs font-medium text-muted">
            Cameras <Badge tone="info">{filled} selected</Badge>
          </div>
          <div className="flex min-h-0 flex-1 flex-col rounded-[12px] border border-line bg-c-lowest pt-2.5">
            <CameraList tree={tree} hosts={hosts} variant="check" checked={picked} onToggle={toggle} dense />
          </div>
          <p className="text-[11px] text-faint">Tick a recorder or place to add all its cameras. Cameras that do not fit are left out.</p>
        </section>
      </div>
    </Modal>
  );
}
