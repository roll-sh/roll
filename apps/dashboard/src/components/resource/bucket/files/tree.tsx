import { Fragment, memo, useEffect, useRef, useState } from "react";
import { ChevronRight, Database, Folder, FolderOpen, Lock, Trash2 } from "lucide-react";
import { formatBytes } from "@/lib/roll-api";
import { nameOf, trail } from "../folder";
import { unseenBytes, useListing, type Ask, type Item, type Shelf } from "./shelf";
import { unnamed } from "./words";

/** A folder's own list, in the order of names. */
export const inside = (dir: string): Ask => ({ dir, q: "", deep: false, sort: { by: "name", desc: false } });
/** Folders come among the files by name, so a few pages of files are read to find the folders after them. */
const pages = 5000;

const [least, usual, widest] = [190, 248, 560];
const WIDTH = "roll.bucket.folders";
/** As wide as it was left in this browser. */
function useWidth() {
  const [width, set] = useState(usual);
  useEffect(() => {
    try {
      const kept = Number(localStorage.getItem(WIDTH));
      if (kept >= least && kept <= widest) set(kept);
    } catch {
      // A browser that keeps nothing.
    }
  }, []);
  const to = (next: number) => {
    const wide = Math.round(Math.max(least, Math.min(widest, next)));
    set(wide);
    try {
      localStorage.setItem(WIDTH, String(wide));
    } catch {
      // The same.
    }
  };
  return [width, to] as const;
}

type Shared = {
  shelf: Shelf;
  here: string | null;
  opened: ReadonlySet<string>;
  /** Folders that are only on this page until a file is in them. */
  made: ReadonlySet<string>;
  /** The folder files are held over. */
  over: string | null;
  toggle: (path: string) => void;
  go: (path: string) => void;
  menu: (folder: Item, x: number, y: number) => void;
};

/** Every folder of the bucket, asked for as it's opened. */
export function Tree({ bucket, size, open, here, trashed, trash, trashBytes, ...rest }: Omit<Shared, "opened" | "toggle"> & {
  bucket: string;
  size: number;
  /** Anyone may open a file put at the top. */
  open: boolean;
  trashed: boolean;
  trash: () => void;
  trashBytes: number;
}) {
  const [opened, setOpened] = useState<ReadonlySet<string>>(() => new Set([""]));
  const [width, setWidth] = useWidth();
  const scroller = useRef<HTMLDivElement>(null);
  const toggle = (path: string) =>
    setOpened((old) => {
      const next = new Set(old);
      if (!next.delete(path)) next.add(path);
      return next;
    });
  // It follows where one is.
  useEffect(() => {
    if (here) setOpened((old) => new Set([...old, "", ...trail(here)]));
    const id = setTimeout(() => scroller.current?.querySelector("[aria-selected=true]")?.scrollIntoView({ block: "nearest" }), 60);
    return () => clearTimeout(id);
  }, [here]);
  const shared: Shared = { ...rest, here: trashed ? null : here, opened, toggle };
  return (
    <aside className="bx-tree" style={{ width }}>
      <div className="bx-tree-scroll" ref={scroller} role="tree" aria-label="Folders">
        <Branch of={{ path: "", name: bucket, dir: true, bytes: size, open }} depth={0} shut={false} {...shared} />
      </div>
      <button className="bx-trash" aria-pressed={trashed} onClick={trash}>
        <Trash2 />
        Trash
        <small>{trashBytes ? formatBytes(trashBytes) : ""}</small>
      </button>
      <div
        className="bx-grip"
        role="separator"
        tabIndex={0}
        aria-orientation="vertical"
        aria-label="Width of the folders"
        aria-valuenow={width}
        aria-valuemin={least}
        aria-valuemax={widest}
        onDoubleClick={() => setWidth(usual)}
        onKeyDown={(e) => {
          const by = { ArrowLeft: -16, ArrowRight: 16 }[e.key];
          if (!by) return;
          e.preventDefault();
          e.stopPropagation();
          setWidth(width + by);
        }}
        onPointerDown={(e) => {
          e.preventDefault();
          const el = e.currentTarget;
          el.setPointerCapture(e.pointerId);
          const start = e.clientX - width;
          el.onpointermove = (m) => setWidth(m.clientX - start);
          el.onpointerup = el.onpointercancel = () => (el.onpointermove = el.onpointerup = el.onpointercancel = null);
        }}
      />
    </aside>
  );
}

/** One folder, and what's in it once it's opened. `shut`: it's in a private one, which says so already. */
const Branch = memo(function Branch({ of, depth, shut, ...shared }: Shared & { of: Item; depth: number; shut: boolean }) {
  const { shelf, here, opened, made, over, toggle, go, menu } = shared;
  const { path, name, bytes, open } = of;
  const is = opened.has(path);
  const list = useListing(shelf, is ? inside(path) : null);
  const folders = list.items.filter((i) => i.dir);
  const { more, asking, items } = list;
  useEffect(() => {
    if (more && !asking && folders.length && items.length < pages) shelf.more(inside(path));
  }, [more, asking, folders.length, items.length, shelf, path]);
  const own = [...made].filter((m) => trail(m).at(-2) === (path || undefined) && !folders.some((f) => f.path === m));
  // Its files alone are known by its size: whether there are folders too is only known once it was opened.
  const none = list.heard && !folders.length && !own.length && !more && !list.hidden.prefixes;
  const Icon = !path ? Database : is && !none ? FolderOpen : Folder;
  return (
    <Fragment>
      <div
        role="treeitem"
        aria-expanded={none ? undefined : is}
        aria-selected={path === here}
        aria-level={depth + 1}
        className="bx-branch"
        data-folder={path}
        data-over={over === path || undefined}
        style={{ paddingLeft: depth * 14 }}
        onContextMenu={(e) => {
          e.preventDefault();
          if (path) menu(of, e.clientX, e.clientY);
        }}
      >
        <button className="bx-fold" tabIndex={-1} aria-label={(is ? "Close " : "Open ") + name} data-open={is || undefined} data-none={none || undefined} onClick={() => toggle(path)}>
          <ChevronRight />
        </button>
        <button className="bx-branch-name" onClick={() => go(path)} onDoubleClick={() => toggle(path)} title={path || name}>
          <Icon />
          <span>{name}</span>
          {!open && !shut && <Lock className="bx-lock" aria-label="Private" />}
          <small>{bytes ? formatBytes(bytes) + (path ? "" : " in files") : ""}</small>
        </button>
      </div>
      {is && (
        <>
          {folders.map((f) => (
            <Branch key={f.path} of={f} depth={depth + 1} shut={!open} {...shared} />
          ))}
          {own.map((m) => (
            <Branch key={m} of={{ path: m, name: nameOf(m), dir: true, open }} depth={depth + 1} shut={!open} {...shared} />
          ))}
          {list.hidden.prefixes > 0 && !more && (
            <p className="bx-branch bx-unnamed" style={{ paddingLeft: 21 + (depth + 1) * 14 }}>
              <Lock aria-hidden />
              <span>{unnamed({ objects: 0, prefixes: list.hidden.prefixes })}</span>
              {!list.hidden.objects && <small>{formatBytes(unseenBytes(list))}</small>}
            </p>
          )}
          {more && !asking && items.length >= pages && folders.length > 0 && (
            <button className="bx-branch bx-further" style={{ paddingLeft: 21 + (depth + 1) * 14 }} onClick={() => shelf.more(inside(path))}>
              More folders
            </button>
          )}
        </>
      )}
    </Fragment>
  );
});
