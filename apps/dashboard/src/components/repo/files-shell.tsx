import { PanelLeftClose, PanelLeftOpen, X } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore, type CSSProperties, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { useModal } from "@/components/use-modal";
import type { Repo } from "@/lib/code-api";
import { Breadcrumbs } from "./breadcrumbs";
import { showTree, TreePanel, useTreeShown } from "./file-tree";
import { RefPicker } from "./ref-picker";
import { EditLink } from "./edit-links";

const ICON = "grid size-8 shrink-0 place-items-center rounded-lg text-subtle outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg";
const CORNER = "grid size-7 shrink-0 place-items-center rounded-md text-subtle outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg";

// How wide the tree is: this browser's choice, dragged at its edge.
const WIDTH = { min: 220, max: 560, first: 312, key: "roll.repo.tree.w" };
const widthChanged = new Set<() => void>();
let width: number | null = null;
function readWidth() {
  if (width !== null) return width;
  try {
    const v = Number(localStorage.getItem(WIDTH.key));
    width = v >= WIDTH.min && v <= WIDTH.max ? v : WIDTH.first;
  } catch {
    width = WIDTH.first;
  }
  return width;
}
function writeWidth(w: number, keep: boolean) {
  width = Math.round(Math.min(WIDTH.max, Math.max(WIDTH.min, w)));
  if (keep) {
    try {
      localStorage.setItem(WIDTH.key, String(width));
    } catch {
      // Storage off: the width lasts this page.
    }
  }
  widthChanged.forEach((f) => f());
}
const onWidth = (f: () => void) => {
  widthChanged.add(f);
  return () => widthChanged.delete(f);
};

/**
 * Where a file and a folder are read: a workspace as tall and as wide as the window under the
 * repo's header. The repository's tree is a pane down the left edge (its width dragged at its edge
 * and kept; folded away to a button, where it stays folded; a sheet from the left anywhere
 * narrower), and beside it the page under a bar that stays as it scrolls, with the ref being read
 * and the path. It stays put while the page inside changes, so the tree never blinks between files.
 * What sticks under the bar reads where it ends from `--files-top`.
 */
export function FilesWorkspace({ repo, rev, at, path, dir, children }: { repo: Repo; rev: string; at?: string; path: string; dir: boolean; children: ReactNode }) {
  const shown = useTreeShown();
  const [sheet, setSheet] = useState(false);
  const full = repo.full_name;
  const w = useSyncExternalStore(onWidth, readWidth, () => WIDTH.first);

  useEffect(() => setSheet(false), [rev, path]);

  return (
    <div className="flex min-h-[calc(100svh-var(--public-top)-var(--around,0px))] min-w-0 flex-1" style={{ "--files-top": "calc(var(--public-top) + 3rem)" } as CSSProperties}>
      {shown && (
        <aside aria-label="Files" className="relative hidden shrink-0 border-r border-line xl:block" style={{ width: w }}>
          <TreePanel
            repo={full}
            rev={rev}
            at={at}
            path={path}
            dir={dir}
            inset
            className="sticky top-(--public-top) h-[calc(100svh-var(--public-top)-var(--around,0px))]"
            action={
              <button type="button" onClick={() => showTree(false)} aria-label="Hide the file tree" title="Hide the file tree" className={CORNER}>
                <PanelLeftClose className="size-4" />
              </button>
            }
          />
          <Resizer width={w} />
        </aside>
      )}
      <main className="flex min-w-0 flex-1 flex-col">
        <div className="sticky top-(--public-top) z-10 flex h-12 shrink-0 items-center gap-2 border-b border-line bg-bg/85 px-3 backdrop-blur-xl sm:px-4">
          <button type="button" onClick={() => setSheet(true)} aria-label="Show the file tree" title="Show the file tree" className={`${ICON} xl:hidden`}>
            <PanelLeftOpen className="size-4" />
          </button>
          {!shown && (
            <button type="button" onClick={() => showTree(true)} aria-label="Show the file tree" title="Show the file tree" className={`${ICON} max-xl:hidden`}>
              <PanelLeftOpen className="size-4" />
            </button>
          )}
          <RefPicker repo={full} rev={rev} kind={dir ? "tree" : "blob"} path={path} defaultBranch={repo.default_branch} />
          <Breadcrumbs repo={full} rev={rev} path={path} />
          {dir && (
            <span className="ml-auto flex items-center gap-1">
              <EditLink repo={full} rev={rev} path={path} mode="new" className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg" />
              <EditLink repo={full} rev={rev} path={path} mode="upload" className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg" />
            </span>
          )}
        </div>
        <div className="flex min-w-0 flex-1 flex-col">{children}</div>
      </main>
      {sheet && (
        <FilesSheet onClose={() => setSheet(false)}>
          <TreePanel
            repo={full}
            rev={rev}
            at={at}
            path={path}
            dir={dir}
            className="pop sheet-in-left absolute inset-y-0 left-0 w-80 max-w-[86vw] rounded-r-xl"
            action={
              <button type="button" onClick={() => setSheet(false)} aria-label="Close the file tree" className={CORNER}>
                <X className="size-4" />
              </button>
            }
          />
        </FilesSheet>
      )}
    </div>
  );
}

/** The file tree as a sheet on narrow screens: a modal (focus moves in, Tab stays, Escape closes,
 *  focus goes back to the Files button), a press on the scrim closes it. */
function FilesSheet({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  const panel = useRef<HTMLDivElement>(null);
  useModal(panel, onClose);
  return (
    <div ref={panel} tabIndex={-1} role="dialog" aria-modal="true" aria-label="Files" className="fade-in fixed inset-0 z-50 bg-black/50 outline-none xl:hidden" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      {children}
    </div>
  );
}

/** The tree's right edge: drag it (or the arrow keys on it) to size the tree; Home puts it back. */
function Resizer({ width: w }: { width: number }) {
  const from = useRef<{ x: number; w: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const down = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    from.current = { x: e.clientX, w };
    setDragging(true);
  };
  const move = (e: PointerEvent<HTMLDivElement>) => {
    if (from.current) writeWidth(from.current.w + e.clientX - from.current.x, false);
  };
  const up = () => {
    if (!from.current) return;
    from.current = null;
    setDragging(false);
    writeWidth(readWidth(), true);
  };
  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = e.key === "ArrowLeft" ? -16 : e.key === "ArrowRight" ? 16 : 0;
    if (step) writeWidth(w + step, true);
    else if (e.key === "Home") writeWidth(WIDTH.first, true);
    else return;
    e.preventDefault();
  };
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize the file tree"
      aria-valuenow={w}
      aria-valuemin={WIDTH.min}
      aria-valuemax={WIDTH.max}
      tabIndex={0}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={up}
      onPointerCancel={up}
      onKeyDown={keys}
      className={`group absolute inset-y-0 -right-[4px] z-20 w-[7px] cursor-col-resize touch-none outline-none ${dragging ? "select-none" : ""}`}
    >
      <span
        aria-hidden
        className={`sticky top-(--public-top) mx-auto block h-[calc(100svh-var(--public-top)-var(--around,0px))] w-px transition-colors duration-150 group-hover:bg-accent/70 group-focus-visible:bg-accent ${
          dragging ? "bg-accent" : "bg-transparent"
        }`}
      />
    </div>
  );
}
