import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent, type PointerEvent, type ReactNode } from "react";
import { ArrowDown, ArrowUp, ArrowUpRight, Check, ChevronRight, Copy, KeyRound, PanelRight, type LucideIcon } from "lucide-react";
import { Menu, MenuItem, MenuPopup } from "@/components/agents/ui/menu";
import { lookOf, timeOf, tonesOf, type Look, type Tone } from "@/lib/cell-look";
import { copyOrSay } from "@/lib/notice";
import { zoneOf } from "./zone";
import "./grid.css";

export type GridColumn = {
  name: string;
  /** Empty where nothing says, as in a query's answer. */
  type?: string;
  /** It's part of what tells rows apart. */
  key?: boolean;
  /** Where its value leads, as another table's name. */
  to?: string;
  /** Why rows can't be put in its order. */
  unsorted?: string;
  /** Gets all the room the others leave, as what a line of a log says. */
  rest?: boolean;
  /** Which of its values get a dot. Without it a word has one of its own. */
  mark?: (value: string) => Mark | undefined;
};
type Mark = "warn" | "bad";
export type GridSort = { column: string; desc: boolean };
export type GridRow = readonly (string | null)[];
export type GridItem = { name: string; icon: LucideIcon; run: () => void };

type Props = {
  /** What the rows are of. */
  label: string;
  columns: readonly GridColumn[];
  rows: readonly GridRow[];
  /** Where values were cut, if they were. */
  cut?: number;
  /** What they're in the order of. Of several columns the first counts most. */
  sort?: GridSort | readonly GridSort[] | null;
  onSort?: (column: string) => void;
  /** Shift and a press: the column goes after those they're in the order of (`beside` in order.ts). Without it there's one at a time. */
  onBeside?: (column: string) => void;
  /** The row that's open beside it. */
  current?: number;
  /** Opens a row, or the one next to it while one is open. */
  open: (row: number) => void;
  /** Goes where a value leads. */
  follow?: (row: number, column: number) => void;
  /** Somebody typed in it and hasn't saved that. */
  unsaved?: (row: number) => boolean;
  /** What else a cell's menu has. */
  items?: (row: number, column: number) => readonly GridItem[];
  /** Near its last row: asks for more. */
  end?: () => void;
  /** Under the last row. */
  children?: ReactNode;
};

const ROW = 34;
/** Rows drawn beyond both edges, and how far it scrolls before others are drawn. */
const SPARE = 14;
const STEP = 7;
const sideOf = (look: Look) => (look === "number" ? "right" : undefined);

let pen: CanvasRenderingContext2D | null | undefined;
/** Measures texts in the page's own type, at 13 px. It keeps none of them: they're somebody's rows. */
function ruler(): (text: string) => number {
  if (pen === undefined && typeof document !== "undefined") pen = document.createElement("canvas").getContext("2d");
  const by = pen;
  if (!by) return (text) => text.length * 7;
  by.font = "13px " + getComputedStyle(document.body).fontFamily;
  return (text) => by.measureText(text).width;
}

/** How wide a value is drawn, as `Cell` draws it. Digits are all as wide as the widest. */
function wideOf(value: string | null, look: Look, measure: (text: string) => number, dot = look === "word") {
  if (value === null) return 29;
  if (look === "id" || look === "data") return value.length * 7.2;
  const time = look === "time" ? timeOf(value) : null;
  if (time) return measure(`${time.day} ${time.time}`.replace(/\d/g, "0")) + 4;
  return measure(look === "number" ? value.replace(/\d/g, "0") : value.slice(0, 80)) + (dot ? 14 : 0);
}

/** Rows of whatever has columns, as many as there are: only those in sight are drawn. */
export function Grid({ label, columns, rows, cut, sort, onSort, onBeside, current, open, follow, unsaved, items, end, children }: Props) {
  const host = useRef<HTMLDivElement>(null);
  const [room, setRoom] = useState({ width: 0, height: 700, edge: 27 });
  const [top, setTop] = useState(0);
  const [widths, setWidths] = useState<Readonly<Record<number, number>>>({});
  const [at, setAt] = useState({ x: 0, y: 0 });
  const [menu, setMenu] = useState<{ x: number; y: number; anchor: { getBoundingClientRect: () => DOMRect } } | null>(null);

  useLayoutEffect(() => {
    const el = host.current!;
    const measure = () => {
      const first = el.querySelector("th");
      const [width, height, edge] = [el.clientWidth, el.clientHeight, first ? parseFloat(getComputedStyle(first).paddingLeft) + 13 || 27 : 27];
      setRoom((r) => (r.width === width && r.height === height && r.edge === edge ? r : { width, height, edge }));
    };
    const watch = new ResizeObserver(measure);
    watch.observe(el);
    measure();
    return () => watch.disconnect();
  }, []);

  const shown = useMemo(() => {
    const measure = ruler();
    return columns.map((c, i) => {
      const values = rows.slice(0, 200).map((r) => r[i]);
      const look = lookOf(c.name, c.type ?? "", values);
      const zone = look === "time" ? zoneOf(values) : "";
      // Its widest value, but not a lot for the sake of one: nine in ten fit.
      const each = values.map((v) => wideOf(v, look, measure, c.mark && !!c.mark(v ?? ""))).sort((a, b) => a - b);
      const [most, nine] = [each.at(-1) ?? 56, each[Math.floor(each.length * 0.9)] ?? 56];
      const value = look === "word" || most - nine < 40 ? most : nine;
      // Room for its key and the arrow of the order, which take no letter from it.
      const name = measure(c.name) + (zone ? measure(zone) + 5 : 0) + (c.key ? 19 : 0) + 12;
      return { ...c, look, zone, tones: look === "word" && !c.mark ? tonesOf(values) : undefined, wide: Math.ceil(Math.min(340, Math.max(44, value + 2, name)) + 26) };
    });
  }, [columns, rows]);
  // The first starts further in, and has its arrow after it.
  const own = shown.map((c, i) => widths[i] ?? c.wide + (i ? 0 : Math.ceil(room.edge) - 5));
  const free = shown.length - Object.keys(widths).length;
  const over = Math.max(0, room.width - own.reduce((n, w) => n + w, 0));
  const rest = shown.findIndex((c, i) => c.rest && widths[i] === undefined);
  const width = (i: number) => widths[i] ?? own[i] + (rest < 0 ? over / Math.max(1, free) : i === rest ? over : 0);

  const first = Math.max(0, Math.min(rows.length, top) - SPARE);
  const last = Math.min(rows.length, top + Math.ceil(room.height / ROW) + SPARE + STEP);
  const near = rows.length > 0 && last >= rows.length;
  const ask = useRef(end);
  ask.current = end;
  useEffect(() => {
    if (near) ask.current?.();
  }, [near, rows.length]);

  /** The cell the keyboard went to, which may not be drawn yet. */
  const going = useRef(false);
  const go = (x: number, y: number) => {
    const to = { x: Math.max(0, Math.min(columns.length - 1, x)), y: Math.max(0, Math.min(rows.length - 1, y)) };
    const el = host.current!;
    const above = to.y * ROW;
    if (above < el.scrollTop) el.scrollTop = above;
    else if (above + 2 * ROW + 1 > el.scrollTop + el.clientHeight) el.scrollTop = above + 2 * ROW + 1 - el.clientHeight;
    const left = own.slice(0, to.x).reduce((n, _, i) => n + width(i), 0);
    if (to.x === 0) el.scrollLeft = 0;
    else if (left - width(0) < el.scrollLeft) el.scrollLeft = left - width(0);
    else if (left + width(to.x) > el.scrollLeft + el.clientWidth) el.scrollLeft = left + width(to.x) - el.clientWidth;
    setTop(Math.floor(el.scrollTop / ROW / STEP) * STEP);
    going.current = true;
    setAt(to);
    if (current !== undefined && to.y !== at.y) open(to.y);
  };
  useLayoutEffect(() => {
    if (!going.current) return;
    going.current = false;
    host.current!.querySelector<HTMLElement>(`[data-x="${at.x}"][data-y="${at.y}"]`)?.focus({ preventScroll: true });
  });

  const keys = (e: KeyboardEvent) => {
    const cell = (e.target as HTMLElement).closest<HTMLElement>("[data-y]");
    if (!cell || e.altKey) return;
    const [x, y] = [Number(cell.dataset.x), Number(cell.dataset.y)];
    const page = Math.floor(room.height / ROW) - 2;
    const far = e.metaKey || e.ctrlKey;
    if (far && e.key === "c" && !getSelection()?.toString()) void copyOrSay(rows[y][x] ?? "");
    else if (e.key === "ArrowRight") go(far ? columns.length - 1 : x + 1, y);
    else if (e.key === "ArrowLeft") go(far ? 0 : x - 1, y);
    else if (e.key === "ArrowDown") go(x, far ? rows.length - 1 : y + 1);
    else if (e.key === "ArrowUp") go(x, far ? 0 : y - 1);
    else if (e.key === "PageDown") go(x, y + page);
    else if (e.key === "PageUp") go(x, y - page);
    else if (e.key === "Home") go(0, far ? 0 : y);
    else if (e.key === "End") go(columns.length - 1, far ? rows.length - 1 : y);
    else if (e.key === "Enter" && e.target === cell) open(y);
    else if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) setMenu({ x, y, anchor: cell });
    else return;
    e.preventDefault();
  };
  const cellOf = (e: { target: EventTarget }) => {
    const cell = (e.target as HTMLElement).closest<HTMLElement>("[data-y]");
    return cell && { cell, x: Number(cell.dataset.x), y: Number(cell.dataset.y) };
  };
  const press = (e: MouseEvent) => {
    const on = cellOf(e);
    if (!on || getSelection()?.toString()) return;
    setAt({ x: on.x, y: on.y });
    // A finger opens the row; so does a click while one is open.
    if (matchMedia("(pointer: coarse)").matches || current !== undefined) open(on.y);
  };
  const drag = (e: PointerEvent<HTMLElement>, i: number) => {
    e.preventDefault();
    e.stopPropagation();
    const el = e.currentTarget;
    const [from, was] = [e.clientX, width(i)];
    el.setPointerCapture(e.pointerId);
    el.onpointermove = (m) => setWidths((all) => ({ ...all, [i]: Math.max(56, Math.min(900, Math.round(was + m.clientX - from))) }));
    el.onlostpointercapture = () => (el.onpointermove = null);
  };
  const opens = useRef({ open, follow });
  opens.current = { open, follow };
  const openRow = useCallback((y: number) => opens.current.open(y), []);
  const followIt = useCallback((y: number, x: number) => opens.current.follow?.(y, x), []);

  const order = [sort ?? []].flat();
  /** Not every browser says of a click made by a key that Shift was down. */
  const besideByKey = (e: KeyboardEvent, column: string) => {
    if (!onBeside || !e.shiftKey || e.key !== "Enter") return;
    e.preventDefault();
    if (!e.repeat) onBeside(column);
  };
  const picked = menu && rows[menu.y];
  return (
    <div className="gr" ref={host} onScroll={(e) => setTop(Math.floor(e.currentTarget.scrollTop / ROW / STEP) * STEP)}>
      <table
        aria-label={label}
        aria-rowcount={rows.length + 1}
        style={{ width: shown.reduce((n, _, i) => n + width(i), 0) }}
        onKeyDown={keys}
        onClick={press}
        onDoubleClick={(e) => {
          const on = cellOf(e);
          if (!on) return;
          getSelection()?.removeAllRanges();
          open(on.y);
        }}
        onContextMenu={(e) => {
          const on = cellOf(e);
          if (!on) return;
          e.preventDefault();
          setAt({ x: on.x, y: on.y });
          const { clientX, clientY } = e;
          setMenu({ x: on.x, y: on.y, anchor: { getBoundingClientRect: () => new DOMRect(clientX, clientY, 0, 0) } });
        }}
      >
        <colgroup>
          {shown.map((_, i) => (
            <col key={i} style={{ width: width(i) }} />
          ))}
        </colgroup>
        <thead>
          <tr aria-rowindex={1}>
            {shown.map((c, i) => {
              const nth = order.findIndex((s) => s.column === c.name);
              const sorted = nth < 0 ? null : order[nth];
              const Arrow = sorted?.desc ? ArrowDown : ArrowUp;
              const name = (
                <>
                  {c.key && <KeyRound aria-label="Key" />}
                  <span>{c.name}</span>
                  {c.zone && <small>{c.zone}</small>}
                  {sorted && <Arrow />}
                  {sorted && order.length > 1 && <b>{nth + 1}</b>}
                </>
              );
              const title = [c.type, c.unsorted ?? (onBeside && "Shift and a click adds it to the order")].filter(Boolean).join(". ") || undefined;
              return (
                <th key={i} scope="col" title={title} data-side={sideOf(c.look)} aria-sort={sorted ? (sorted.desc ? "descending" : "ascending") : undefined}>
                  {onSort && !c.unsorted ? (
                    <button
                      onClick={(e) => (onBeside && e.shiftKey ? onBeside : onSort)(c.name)}
                      onKeyDown={(e) => besideByKey(e, c.name)}
                    >
                      {name}
                    </button>
                  ) : (
                    <div>{name}</div>
                  )}
                  <i role="separator" aria-orientation="vertical" aria-label={"Width of " + c.name} onPointerDown={(e) => drag(e, i)} onDoubleClick={() => setWidths(({ [i]: _, ...rest }) => rest)} />
                </th>
              );
            })}
          </tr>
        </thead>
        <tbody>
          {first > 0 && (
            <tr aria-hidden>
              <td colSpan={shown.length} style={{ height: first * ROW }} />
            </tr>
          )}
          {rows.slice(first, last).map((row, i) => (
            <Line key={first + i} y={first + i} row={row} columns={shown} cut={cut} here={current === first + i} focus={at.y === first + i ? at.x : -1} unsaved={unsaved?.(first + i)} open={openRow} follow={follow && followIt} />
          ))}
          {last < rows.length && (
            <tr aria-hidden>
              <td colSpan={shown.length} style={{ height: (rows.length - last) * ROW }} />
            </tr>
          )}
        </tbody>
      </table>
      {children}
      <Menu open={!!menu} onOpenChange={(to) => !to && setMenu(null)}>
        <MenuPopup anchor={menu?.anchor} className="w-56">
          {menu && picked && (
            <>
              <MenuItem onClick={() => open(menu.y)}>
                <PanelRight />
                Open row
              </MenuItem>
              <MenuItem onClick={() => void copyOrSay(picked[menu.x] ?? "")}>
                <Copy />
                Copy value
              </MenuItem>
              {items?.(menu.y, menu.x).map((i) => (
                <MenuItem key={i.name} onClick={i.run}>
                  <i.icon />
                  {i.name}
                </MenuItem>
              ))}
            </>
          )}
        </MenuPopup>
      </Menu>
    </div>
  );
}

type Shown = GridColumn & { look: Look; tones?: ReadonlyMap<string, Tone> };
const Line = memo(function Line({ y, row, columns, cut, here, focus, unsaved, open, follow }: { y: number; row: GridRow; columns: readonly Shown[]; cut?: number; here: boolean; /** Which of its cells the keyboard is at. */ focus: number; unsaved?: boolean; open: (y: number) => void; follow?: (y: number, x: number) => void }) {
  return (
    <tr aria-rowindex={y + 2} data-here={here || undefined}>
      {columns.map((c, x) => {
        const v = row[x];
        return (
          <td key={x} data-x={x} data-y={y} data-look={v === null ? "null" : c.look} data-side={sideOf(c.look)} tabIndex={focus === x ? 0 : -1}>
            {x === 0 ? (
              <button className="gr-open" tabIndex={-1} title="Open row (Enter)" onClick={(e) => (e.stopPropagation(), open(y))}>
                <Cell value={v} look={c.look} tone={c.mark ? (c.mark(v ?? "") ?? "none") : c.tones?.get(v ?? "")} cut={cut} />
                {unsaved && <small title="Not saved">not saved</small>}
                <ChevronRight />
              </button>
            ) : c.to && v !== null && follow ? (
              <button className="gr-open" tabIndex={-1} title={`Open in ${c.to}`} onClick={(e) => (e.stopPropagation(), follow(y, x))}>
                <Cell value={v} look={c.look} />
                <ArrowUpRight />
              </button>
            ) : (
              <Cell value={v} look={c.look} tone={c.mark ? (c.mark(v ?? "") ?? "none") : c.tones?.get(v ?? "")} cut={cut} />
            )}
          </td>
        );
      })}
    </tr>
  );
});

/** One value, on one line. */
export function Cell({ value, look, tone, cut }: { value: string | null; look: Look; tone?: Tone | Mark | "none"; cut?: number }) {
  if (value === null) return <span className="gr-null">null</span>;
  if (value === "") return <span className="gr-null">empty</span>;
  if (look === "yes-no") {
    const yes = /^(t|true)$/i.test(value);
    return (
      <span className="gr-check" role="img" aria-label={yes ? "true" : "false"} data-on={yes || undefined}>
        {yes && <Check />}
      </span>
    );
  }
  const time = look === "time" ? timeOf(value) : null;
  if (time)
    return (
      <span title={value}>
        <i>{time.day}</i>
        {time.time}
      </span>
    );
  const dot = tone === "warn" || tone === "bad" || (look === "word" && tone !== "none");
  const text = cut && value.length > cut ? value.slice(0, cut) + "…" : value;
  return (
    <span className={dot ? "gr-word" : undefined} data-tone={dot ? tone : undefined} title={text.length > 18 ? text : undefined}>
      {text}
    </span>
  );
}
