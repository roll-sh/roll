import { memo, useLayoutEffect, useMemo, useRef, useState, type PointerEvent, type ReactNode, type RefObject } from "react";
import { ArrowDown, ArrowUp, Check, Ellipsis, Lock, Minus } from "lucide-react";
import { formatBytes } from "@/lib/roll-api";
import { within } from "../folder";
import { kindWord, Marked, Name, Sign } from "./look";
import type { By, Item, Sort } from "./shelf";
import { Picture, pictured } from "./picture";
import { rowTall, useWindow } from "./view";
import { some, when } from "./words";

const tile = 176;
const top = 32;

export type Choice = { all: ReadonlySet<string>; /** The one the keys are at. */ at: string | null; /** Where a range starts. */ from: string | null };
export const nobody: Choice = { all: new Set(), at: null, from: null };
export const allOf = (items: readonly Item[], at?: string | null): Choice => ({ all: new Set(items.map((i) => i.path)), at: at ?? items[0]?.path ?? null, from: items[0]?.path ?? null });

export type ListProps = {
  bucket: string;
  items: readonly Item[];
  /** What the list is of: another one starts from its top, or from where it was left. */
  id: string;
  /** Files from many folders: each says which it's in. */
  far: boolean;
  find: string;
  sort: Sort;
  setSort: (s: Sort) => void;
  chosen: Choice;
  choose: (next: Choice) => void;
  open: (i: Item) => void;
  click: (i: Item) => void;
  goto: (folder: string) => void;
  menu: (i: Item, x: number, y: number) => void;
  /** The folder files from the desktop are held over. */
  over: string | null;
  /** Everything here is private already, so no row has to say it. */
  shut: boolean;
  pictures: boolean;
  tiles: boolean;
  /** The biggest thing here, which a bar is drawn against. */
  most: number;
  /** How far each upload is, by its path. */
  going: ReadonlyMap<string, number>;
  /** The end of it came in sight. */
  end: () => void;
  scroller: RefObject<HTMLDivElement | null>;
  perRow: RefObject<number>;
  children?: ReactNode;
};

const columns: [By | null, string, string][] = [
  ["name", "Name", "bx-name"],
  [null, "Folder", "bx-place"],
  [null, "Kind", "bx-kind"],
  ["size", "Size", "bx-size"],
  ["modified", "Changed", "bx-changed"],
];

type RowProps = {
  bucket: string;
  item: Item;
  index: number;
  y: number;
  on: boolean;
  at: boolean;
  held: boolean;
  far: boolean;
  find: string;
  lock: boolean;
  picture: boolean;
  most: number;
  going?: number;
};
/** Its press is the list's own (`down`), which has shift and drawing over many. */
const Tick = ({ on, name }: { on: boolean; name: string }) => (
  <button className="bx-check" data-check tabIndex={-1} role="checkbox" aria-checked={on} aria-label={"Select " + name}>
    <i>{on && <Check />}</i>
  </button>
);
/** The row the keys are on, for whoever hears the list. */
const AT = "bx-at";
const Row = memo(function Row({ bucket, item, index, y, on, at, held, far, find, lock, picture, most, going }: RowProps) {
  const inside = within(item.path);
  const part = most ? (item.bytes ?? 0) / most : 0;
  return (
    <div className="bx-row" id={at ? AT : undefined} role="row" aria-selected={on} aria-rowindex={index + 1} data-i={index} data-folder={item.dir ? item.path : undefined} data-at={at || undefined} data-over={held || undefined} style={{ top: y }}>
      <Tick on={on} name={item.name} />
      <div className="bx-name">
        {picture ? (
          <span className="bx-thumb">
            <Picture bucket={bucket} item={item} width={96} />
          </span>
        ) : (
          <Sign of={item} />
        )}
        {item.dir ? (
          <button data-enter tabIndex={-1}>
            <Marked text={item.name} find={find} />
          </button>
        ) : (
          <Name text={item.name} find={find} />
        )}
        {lock && <Lock className="bx-lock" aria-label="Private" />}
      </div>
      {far && (
        <button className="bx-place" data-goto tabIndex={-1} title={inside || bucket}>
          <span>
            <bdi dir="ltr">
              {/* Only what the name doesn't show. */}
              <Marked text={inside.slice(0, -1) || bucket} find={inside && !item.name.toLowerCase().includes(find.toLowerCase()) ? find : ""} />
            </bdi>
          </span>
        </button>
      )}
      <span className="bx-kind">{item.dir ? item.count !== undefined && some(item.count, "file") : kindWord(item)}</span>
      <span className="bx-size">
        {going !== undefined ? (
          <em data-going>
            <i style={{ transform: `scaleX(${going})` }} />
          </em>
        ) : (
          <>
            {part > 0.004 && (
              <em>
                <i style={{ transform: `scaleX(${part})` }} />
              </em>
            )}
            {item.bytes !== undefined && formatBytes(item.bytes)}
          </>
        )}
      </span>
      <span className="bx-changed">{item.at !== undefined && when(item.at)}</span>
      <button className="bx-more" data-more tabIndex={-1} aria-label={"What can be done with " + item.name}>
        <Ellipsis />
      </button>
    </div>
  );
});

const Tile = memo(function Tile({ bucket, item, index, on, at, held, find, lock, picture, going, left, top: y, width }: Omit<RowProps, "y" | "far" | "most"> & { left: number; top: number; width: number }) {
  return (
    <div className="bx-tile" id={at ? AT : undefined} role="row" aria-selected={on} data-i={index} data-folder={item.dir ? item.path : undefined} data-at={at || undefined} data-over={held || undefined} style={{ left, top: y, width }}>
      <Tick on={on} name={item.name} />
      <span className="bx-face">
        {picture ? <Picture bucket={bucket} item={item} width={320} /> : <Sign of={item} />}
        {going !== undefined && (
          <em>
            <i style={{ transform: `scaleX(${going})` }} />
          </em>
        )}
      </span>
      <div className="bx-name">
        {item.dir ? (
          <button data-enter tabIndex={-1}>
            {item.name}
          </button>
        ) : (
          <Name text={item.name} find={find} />
        )}
        {lock && <Lock className="bx-lock" aria-label="Private" />}
      </div>
      <small>{item.dir ? item.count !== undefined && some(item.count, "file") : formatBytes(item.bytes)}</small>
    </div>
  );
});

export function List(props: ListProps) {
  const { bucket, items, id, far, find, sort, setSort, chosen, choose, open, click, goto, menu, over, shut, pictures, tiles, most, going, end, scroller, perRow } = props;
  const [across, setAcross] = useState(1);
  const per = tiles ? across : 1;
  const [row] = useState(rowTall);
  const tall = tiles ? tile : row;
  const { from, to, width } = useWindow(scroller, Math.ceil(items.length / per), tall, tiles ? 0 : top);
  const box = useRef<HTMLDivElement>(null);
  perRow.current = per;
  useLayoutEffect(() => {
    if (width) setAcross(Math.max(1, Math.floor((width - 24) / 170)));
  }, [width]);

  // Back where this list was left.
  const left = useRef(new Map<string, number>());
  const now = useRef(id);
  useLayoutEffect(() => {
    now.current = id;
    scroller.current!.scrollTop = left.current.get(id) ?? 0;
  }, [id, scroller]);
  const near = to * per >= items.length - 60;
  useLayoutEffect(() => {
    if (near) end();
  }, [near, items.length, end]);

  const hit = (e: { target: EventTarget | null }) => {
    const el = (e.target as HTMLElement).closest<HTMLElement>("[data-i]");
    return el ? +el.dataset.i! : -1;
  };
  const indexOf = (path: string | null) => (path === null ? -1 : items.findIndex((i) => i.path === path));

  function down(e: PointerEvent<HTMLDivElement>) {
    if (e.button !== 0) return;
    const target = e.target as HTMLElement;
    if (target.closest(".bx-columns, .bx-after, [data-more]")) return;
    const i = hit(e);
    const item = items[i] as Item | undefined;
    const el = scroller.current!;
    const add = e.metaKey || e.ctrlKey || !!target.closest("[data-check]");
    const was = !!item && chosen.all.has(item.path);
    const only = (it: Item): Choice => ({ all: new Set([it.path]), at: it.path, from: it.path });
    if (item) {
      const start = e.shiftKey ? indexOf(chosen.from) : -1;
      // A range by the boxes comes on top of what's selected; by the names it takes its place.
      if (start >= 0) choose({ all: new Set([...(add ? chosen.all : []), ...items.slice(Math.min(start, i), Math.max(start, i) + 1).map((x) => x.path)]), at: item.path, from: chosen.from });
      else if (add) {
        const all = new Set(chosen.all);
        if (!all.delete(item.path)) all.add(item.path);
        choose({ all, at: item.path, from: item.path });
      } else if (!was) choose(only(item));
    }
    // From here on more is chosen by drawing a box. A finger scrolls instead.
    const rect = el.getBoundingClientRect();
    const [x0, y0] = [e.clientX - rect.left, e.clientY - rect.top + el.scrollTop];
    const before = add || e.shiftKey ? chosen.all : nobody.all;
    let moved = false;
    let last = e.nativeEvent;
    let timer = 0;
    const paint = () => {
      const x1 = Math.max(0, Math.min(rect.width, last.clientX - rect.left));
      const y1 = Math.max(0, last.clientY - rect.top + el.scrollTop);
      const [l, r, t, b] = [Math.min(x0, x1), Math.max(x0, x1), Math.min(y0, y1), Math.max(y0, y1)];
      Object.assign(box.current!.style, { display: "block", left: l + "px", top: t + "px", width: r - l + "px", height: b - t + "px" });
      const head = tiles ? 12 : top;
      const all = new Set(before);
      const w = (width - 24) / per;
      const [c0, c1] = tiles ? [Math.floor((l - 12) / w), Math.floor((r - 12) / w)] : [0, 0];
      for (let n = Math.max(0, Math.floor((t - head) / tall)); n <= Math.floor((b - head) / tall); n++)
        for (let c = Math.max(0, c0); c <= Math.min(per - 1, c1); c++) {
          const v = items[n * per + c] as Item | undefined;
          if (v) all.add(v.path);
        }
      choose({ all, at: item?.path ?? null, from: item?.path ?? null });
    };
    const move = (m: globalThis.PointerEvent) => {
      last = m;
      if (!moved) {
        if (e.pointerType === "touch" || Math.hypot(m.clientX - e.clientX, m.clientY - e.clientY) < 5) return;
        moved = true;
        timer = window.setInterval(() => {
          const edge = last.clientY < rect.top + 44 ? -1 : last.clientY > rect.bottom - 30 ? 1 : 0;
          if (!edge) return;
          el.scrollTop += edge * 16;
          paint();
        }, 16);
      }
      paint();
    };
    const up = () => {
      stop();
      if (moved) return;
      if (!item) return choose(nobody);
      if (add || e.shiftKey) return;
      if (target.closest("[data-enter]")) return open(item);
      if (target.closest("[data-goto]")) return goto(within(item.path));
      if (was && chosen.all.size > 1) choose(only(item));
      click(item);
    };
    function stop() {
      clearInterval(timer);
      if (box.current) box.current.style.display = "none";
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", stop);
    }
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", stop);
  }

  const on = useMemo(() => (chosen.all.size ? items.reduce((n, i) => n + (chosen.all.has(i.path) ? 1 : 0), 0) : 0), [items, chosen.all]);
  const every = on > 0 && on === items.length;
  const shown = [];
  for (let i = from * per; i < Math.min(items.length, to * per); i++) {
    const item = items[i];
    const same = {
      bucket,
      item,
      index: i,
      on: chosen.all.has(item.path),
      at: chosen.at === item.path,
      held: item.dir && over === item.path,
      find,
      lock: !shut && !item.open,
      picture: pictures && pictured(item),
      going: going.get(item.path),
    };
    shown.push(
      tiles ? (
        <Tile key={item.path} {...same} top={12 + Math.floor(i / per) * tile} left={12 + ((i % per) * (width - 24)) / per} width={(width - 24) / per} />
      ) : (
        <Row key={item.path} {...same} y={i * row} far={far} most={most} />
      ),
    );
  }
  return (
    <div
      className="bx-list"
      ref={scroller}
      role="grid"
      aria-label="Files"
      aria-multiselectable
      aria-rowcount={items.length}
      aria-activedescendant={chosen.at === null ? undefined : AT}
      data-far={far || undefined}
      data-timeless={!items.some((i) => i.at !== undefined) || undefined}
      // It has the arrows, and a dialog that closes gives focus back only to what Tab reaches.
      tabIndex={0}
      onScroll={(e) => left.current.set(now.current, e.currentTarget.scrollTop)}
      onPointerDown={down}
      onClick={(e) => {
        const more = (e.target as HTMLElement).closest("[data-more]");
        if (!more) return;
        const r = more.getBoundingClientRect();
        menu(items[hit(e)], r.right - 8, r.bottom);
      }}
      onDoubleClick={(e) => {
        const i = hit(e);
        if (i >= 0 && !(e.target as HTMLElement).closest("button")) open(items[i]);
      }}
      onContextMenu={(e) => {
        const i = hit(e);
        if (i < 0) return;
        e.preventDefault();
        menu(items[i], e.clientX, e.clientY);
      }}
    >
      {!tiles && items.length > 0 && (
        <div className="bx-columns" role="row">
          <button className="bx-check" role="checkbox" aria-checked={every || (on > 0 && "mixed")} aria-label="Select all" title={every ? "Select none" : "Select all"} onClick={() => choose(every ? nobody : allOf(items))}>
            <i>{every ? <Check /> : on > 0 && <Minus />}</i>
          </button>
          {columns
            .filter(([, , c]) => far || c !== "bx-place")
            .map(([by, label, c]) =>
              by ? (
                <button key={c} className={c} aria-pressed={sort.by === by} onClick={() => setSort({ by, desc: sort.by === by ? !sort.desc : by !== "name" })}>
                  {label}
                  {sort.by === by && (sort.desc ? <ArrowDown /> : <ArrowUp />)}
                </button>
              ) : (
                <span key={c} className={c}>
                  {label}
                </span>
              ),
            )}
        </div>
      )}
      <div className="bx-rows" role="rowgroup" style={{ height: Math.ceil(items.length / per) * tall + (tiles ? 24 : 0) }}>
        {shown}
      </div>
      {props.children}
      <div className="bx-marquee" ref={box} />
    </div>
  );
}
