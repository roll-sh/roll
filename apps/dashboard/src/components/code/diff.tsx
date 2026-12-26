import { Check, ChevronDown, Link2, ChevronRight, ChevronsUpDown, ChevronUp, Copy, FileText, FoldVertical, MessageSquare, MessageSquarePlus, Search, UnfoldVertical } from "lucide-react";
import { Fragment, memo, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { DiffTree } from "./diff-tree";
import { diffPrint, markViewed, mergeViewed, overPending, readPending, readViewed, sendMark, viewedState, writeViewed, type Viewed, type ViewedMap } from "@/lib/diff-viewed";
import { codeApi, type FileDiff, type Thread, type ThreadSide } from "@/lib/code-api";
import { diffLines, fileLines, FOLD_ROWS, splitRows, toPatch, type Expansion, type Gap, type Line, type Side } from "@/lib/diff";
import {
  draftsOnRow,
  endsSelection,
  inSelection,
  newSideText,
  placeSplit,
  placeUnified,
  rowSpots,
  selectLine,
  stepThread,
  threadOrder,
  threadsForFile,
  type DraftComment,
  type LineSelection,
  type PendingReview,
  type Placement,
} from "@/lib/review";
import { drawing, fileRowCount, startsFolded, type DiffFile } from "@/lib/diff-later";
import { diffHash, parseDiffHash } from "@/lib/diff-link";
import { isMac } from "@/lib/agents-selection";
import { findInDiff, matchFrom, type DiffMatch, type DiffQuery } from "@/lib/diff-search";
import { FindBar, firstVisibleLine, revealMatch, usePaintMatches } from "./diff-find";
import { useRest, type Rest } from "./diff-rest";
import { BLOCK, codeOf, keepPlace, ROW_PX, useHighlight, useRowWindow, whenNear } from "./diff-window";
import { ThreadCard, type ThreadActions } from "./thread";
import { isLetter } from "@/lib/letter-key";
import { Link } from "@/components/link";
import { blobHref } from "@/components/repo/paths";
import { useCopy } from "@/components/ui";

/** The link (`#diff-…`) this page last followed or made, with its address's query: a viewer
 *  mounted again for the same view doesn't follow it again; a shared link to a revision's view
 *  (`?revisions=2#diff-…`) is followed there. Picking another view drops the line from the address. */
const followed = { at: "" };
const here = (hash: string) => window.location.pathname + window.location.search + hash;

/** Where a diff's files are: their repo and the revision they're read at (the file links). */
export type DiffAt = {
  repo: string;
  rev: string;
  /** The old side's revision (a pull request's merge base, a changeset's parent): a file too large to
   *  diff by default is diffed in the browser from it ("Load diff"). */
  base?: string;
};

export type DiffMode = "unified" | "split";

/** Threads in the diff, and on the dashboard, writing them. */
export interface DiffReview {
  threads: Thread[];
  /** Replying, resolving, applying suggestions; absent on read-only pages. */
  actions?: ThreadActions;
  /** Commenting on lines: clickable line numbers, pending comments and the line composer. */
  compose?: {
    selection: LineSelection | null;
    onSelect: (sel: LineSelection | null) => void;
    pending: PendingReview;
    renderComposer: (sel: LineSelection, original: string[] | null) => ReactNode;
    renderDraft: (draft: DraftComment, original: string[] | null) => ReactNode;
    /** Comments only on the new side: a part of the diff whose old side isn't the merge base the
     *  server anchors old-side comments at (a revision picked, Since your review). */
    newSideOnly?: boolean;
  };
  /** The thread `n`/`p` landed on; controlled by the page when it handles more keys. */
  focused?: string | null;
  onFocus?: (thread: string | null) => void;
}

const rowCls: Record<Line["kind"], string> = {
  hunk: "bg-panel-2 text-subtle",
  add: "bg-ok/10",
  del: "bg-danger/10",
  ctx: "",
  note: "text-subtle italic",
};

const sign: Record<Line["kind"], string> = { hunk: "", add: "+", del: "−", ctx: "", note: "" };
const signCls = (k: Line["kind"]) => (k === "add" ? "text-ok" : k === "del" ? "text-danger" : "");
const num = "w-10 select-none border-r border-line px-2 text-right align-top text-[11px] text-subtle tabular-nums";

/** The unified table's widths from its lines alone: the number columns' and the whole table's. */
function unifiedWidth(lines: readonly Line[]): { num: string; table: string } {
  let chars = 0;
  let top = 0;
  for (const l of lines) {
    // Tabs to the browser's 8 columns; a wide character counts once (close enough to not shift).
    let w = 0;
    for (let i = 0; i < l.text.length; i++) w = l.text.charCodeAt(i) === 9 ? w + 8 - (w % 8) : w + 1;
    if (w > chars) chars = w;
    top = Math.max(top, l.old ?? 0, l.new ?? 0);
  }
  // 11 px tabular digits (~6.7 px) and the cell's 16 px of padding; never under its 2.5 rem.
  const num = Math.max(40, Math.ceil(String(top).length * 6.7) + 17);
  // Two numbers, the sign (1 rem) and the text cell's 1.25 rem of padding.
  return { num: `${num}px`, table: `calc(${2 * num + 36}px + ${chars}ch)` };
}
const selected = "bg-accent/10";

interface FileCtx {
  file: FileDiff;
  /** The file's place in the diff: its lines' `data-l` keys (find in the diff paints and reveals by them). */
  index: number;
  lines: Line[];
  review?: DiffReview;
  focused: string | null;
  /** Show more of a gap's unchanged lines (a file whose text can be read). */
  onGap?: (gap: Gap, step: GapStep) => void;
  /** The lines a link names (`#diff-<path>:R12`), highlighted, and picking them by their numbers. */
  mark: LineSelection | null;
  onMark?: (at: { side: ThreadSide; line: number }, extend: boolean) => void;
  /** Its rows all stay drawn (a small diff's), unless it's a long file opened. */
  whole: boolean;
}

/** Whether a row shows a line of the selection: a context row is on both sides. */
const rowIn = (sel: LineSelection | null, path: string, l: Line) => sel != null && rowSpots(l).some((s) => inSelection(sel, path, s.side, s.line));

type GapStep = "up" | "down" | "all";
/** A link to a folded line shows the whole file only up to this size (else the page opens at the file). */
const LINK_EXPAND_MAX = 1024 * 1024;

/** How many lines a step shows (GitHub's). */
const GAP_STEP = 20;

/** Whether a file's unchanged lines can be shown (its new text read): not an added or deleted
 *  file's (it shows every line already), a binary's, nor a submodule's. */
const canExpand = (f: FileDiff) => !!f.patch && f.change !== "deleted" && f.change !== "added" && !f.binary && f.mode !== "160000";

/** The gap button pressed last: its row moves (or remounts) as lines come in, and it takes the focus back. */
let refocus: string | null = null;

/**
 * A hunk row's buttons for the unchanged lines above it: twenty more from the change above (down),
 * twenty more up from the change below (up), or all of them when that's twenty or fewer.
 */
function GapButtons({ gap, onGap, path }: { gap: Gap; onGap: (gap: Gap, step: GapStep) => void; path: string }) {
  if (gap.hidden === 0) return null;
  const btn = "grid h-5 w-6 place-items-center rounded text-subtle hover:bg-fg/[0.08] hover:text-accent";
  // Past the last hunk before the file's read, how many are there isn't known: twenty down.
  const steps: GapStep[] = gap.hidden === null ? ["down"] : gap.hidden <= GAP_STEP ? ["all"] : gap.at === "start" ? ["up"] : gap.at === "end" ? ["down"] : ["down", "up"];
  const label = (s: GapStep) =>
    s === "all" ? `Show ${gap.hidden} hidden line${gap.hidden === 1 ? "" : "s"}` : `Show ${GAP_STEP} more lines ${s === "down" ? "below the change above" : "above the change below"}`;
  return (
    <span className="inline-flex items-center gap-0.5 align-middle print:hidden">
      {steps.map((s) => (
        <button
          key={s}
          type="button"
          ref={(el) => {
            if (el && refocus === `${path}\0${gap.index}\0${s}`) {
              refocus = null;
              el.focus({ preventScroll: true });
            }
          }}
          onClick={() => {
            refocus = `${path}\0${gap.index}\0${s}`;
            onGap(gap, s);
          }}
          aria-label={`${label(s)} in ${path}`}
          title={label(s)}
          className={btn}
        >
          {s === "all" ? <ChevronsUpDown className="size-3.5" strokeWidth={1.5} /> : s === "down" ? <ChevronDown className="size-3.5" strokeWidth={1.5} /> : <ChevronUp className="size-3.5" strokeWidth={1.5} />}
        </button>
      ))}
    </span>
  );
}

/**
 * A line number: a link to the line (shift-click for a range, GitHub's), and on the dashboard it
 * also selects the line to comment on.
 */
function NumCell({ n, side, ctx, className = "" }: { n: number | null; side: ThreadSide; ctx: FileCtx; className?: string }) {
  const compose = ctx.review?.compose && !(ctx.review.compose.newSideOnly && side === "old") ? ctx.review.compose : undefined;
  if (n == null || (!compose && !ctx.onMark)) return <td className={`${num} ${className}`}>{n ?? ""}</td>;
  if (!compose)
    return (
      <td className={`${num} ${className} p-0`}>
        <a
          href={diffHash(ctx.file.path, { path: ctx.file.path, side, start: n, end: n })}
          onClick={(e) => {
            // A new tab or window is the browser's; a plain click marks the line here.
            if (e.metaKey || e.ctrlKey || e.altKey || e.button !== 0) return;
            e.preventDefault();
            ctx.onMark?.({ side, line: n }, e.shiftKey);
          }}
          // Not a tab stop per line (two a row): the file's header has its link.
          tabIndex={-1}
          className="block px-2 text-right hover:text-accent"
          title="Link to this line (shift-click for a range)"
          aria-label={`Link to ${side === "old" ? "old " : ""}line ${n}`}
        >
          {n}
        </a>
      </td>
    );
  return (
    <td className={`${num} ${className} p-0`}>
      <button
        type="button"
        onClick={(e) => {
          compose.onSelect(selectLine(compose.selection, { path: ctx.file.path, side, line: n }, e.shiftKey));
          ctx.onMark?.({ side, line: n }, e.shiftKey);
        }}
        className="group/num relative block w-full px-2 text-right hover:text-accent"
        title="Comment on this line (shift-click for a range)"
        aria-label={`Comment on ${side === "old" ? "old " : ""}line ${n}`}
      >
        <MessageSquare className="absolute top-1/2 left-0.5 size-3.5 -translate-y-1/2 opacity-0 transition-opacity group-hover/num:opacity-100" />
        {n}
      </button>
    </td>
  );
}

/** What goes under a row: its threads, pending comments, and the composer when the selection ends here. */
function rowExtras(ctx: FileCtx, threads: Thread[], l: Line | null, side?: ThreadSide): ReactNode[] {
  const out: ReactNode[] = [];
  const compose = ctx.review?.compose;
  for (const t of threads)
    out.push(
      <ThreadCard
        key={t.id}
        thread={t}
        original={t.side === "new" ? newSideText(ctx.lines, t.start_line, t.line) : null}
        actions={ctx.review?.actions}
        focused={ctx.focused === t.id}
      />,
    );
  if (compose) {
    for (const d of draftsOnRow(compose.pending, ctx.file.path, l, side, ctx.file.old_path)) {
      const original = (d.side ?? "new") === "new" ? newSideText(ctx.lines, d.start_line ?? d.line, d.line) : null;
      out.push(<Fragment key={d.id}>{compose.renderDraft(d, original)}</Fragment>);
    }
    if (compose.selection && endsSelection(compose.selection, ctx.file.path, l, side)) {
      const sel = compose.selection;
      const original = sel.side === "new" ? newSideText(ctx.lines, sel.start, sel.end) : null;
      // A renamed file's old side is its old name's (where the API reads it).
      const at = sel.side === "old" && ctx.file.old_path ? { ...sel, path: ctx.file.old_path } : sel;
      out.push(<Fragment key="composer">{compose.renderComposer(at, original)}</Fragment>);
    }
  }
  return out;
}

/** The blocks that stay rendered wherever they scroll: threads, drafts and the composer live in them. */
function useForced(ctx: FileCtx, inline: Map<number, Thread[]> | undefined, rows: number, hasExtra: (i: number) => boolean, pin: number | null) {
  const compose = ctx.review?.compose;
  const path = ctx.file.path;
  const busy = !!compose && (compose.selection?.path === path || compose.pending.comments.some((c) => c.path === path || (c.side === "old" && c.path === ctx.file.old_path)));
  const extra = useRef(hasExtra);
  extra.current = hasExtra;
  return useMemo(() => {
    const s = new Set<number>();
    for (const i of inline?.keys() ?? []) s.add(Math.floor(i / BLOCK));
    if (busy) for (let i = 0; i < rows; i++) if (extra.current(i)) s.add(Math.floor(i / BLOCK));
    // The row find in the diff is on stays rendered, so it can be scrolled to and painted.
    if (pin != null) s.add(Math.floor(pin / BLOCK));
    return s;
  }, [inline, busy, compose?.selection, compose?.pending, rows, ctx.lines, pin]);
}

/** A line's code, highlighted once its block's tokens are in. */
function Code({ l }: { l: Line }) {
  const t = codeOf(l);
  if (!t) return <>{l.text}</>;
  return <>{t.map((k, i) => (k.c ? <span key={i} className={k.c}>{k.t}</span> : k.t))}</>;
}

interface BlockProps {
  ctx: FileCtx;
  start: number;
  end: number;
  live: boolean;
  seen: boolean;
  height: number;
  tbody: (el: HTMLTableSectionElement | null) => void;
}

/** A block that isn't near the viewport: one row of its height, and on paper a word that it's left out (globals.css). */
const Spacer = ({ tbody, height }: Pick<BlockProps, "tbody" | "height">) => (
  <tbody ref={tbody} aria-hidden data-spacer="">
    <tr style={{ height }}>
      <td colSpan={4} data-unprinted="The lines here aren't printed." />
    </tr>
  </tbody>
);

const UnifiedBlock = memo(function UnifiedBlock({ ctx, start, end, live, seen, height, tbody, placement }: BlockProps & { placement: Placement | null }) {
  const slice = useMemo(() => ctx.lines.slice(start, end), [ctx.lines, start, end]);
  // All of a small diff, ahead: colours that came once the browser's find went to a line would take its mark away.
  useHighlight(ctx.file.path, slice, live && (seen || ctx.whole), seen);
  if (!live) return <Spacer tbody={tbody} height={height} />;
  const sel = ctx.review?.compose?.selection ?? null;
  return (
    <tbody ref={tbody} data-live="" className="print:align-top">
      {slice.map((l, k) => {
        const i = start + k;
        const extras = rowExtras(ctx, placement?.inline.get(i) ?? [], l);
        const isSel = rowIn(sel, ctx.file.path, l) || rowIn(ctx.mark, ctx.file.path, l);
        return (
          <Fragment key={i}>
            <tr className={isSel ? selected : rowCls[l.kind]}>
              {l.gap && ctx.onGap && l.gap.hidden !== 0 ? (
                <td colSpan={2} className="border-r border-line px-1 text-right select-none">
                  <GapButtons gap={l.gap} onGap={ctx.onGap} path={ctx.file.path} />
                </td>
              ) : (
                <>
                  <NumCell n={l.kind === "hunk" || l.kind === "note" ? null : l.old} side="old" ctx={ctx} />
                  <NumCell n={l.kind === "hunk" || l.kind === "note" ? null : l.new} side="new" ctx={ctx} />
                </>
              )}
              <td className={`w-4 select-none pl-2 ${signCls(l.kind)}`}>{sign[l.kind]}</td>
              <td className="pr-4 pl-1 whitespace-pre print:wrap-anywhere print:whitespace-pre-wrap" data-l={`${ctx.index}:${i}`}>
                <Code l={l} />
              </td>
            </tr>
            {extras.length > 0 && (
              <tr>
                <td colSpan={4} className="border-y border-line bg-bg px-3 py-3">
                  <div className="max-w-3xl space-y-2 whitespace-normal">{extras}</div>
                </td>
              </tr>
            )}
          </Fragment>
        );
      })}
    </tbody>
  );
});

function Unified({ ctx, placement, findLine }: { ctx: FileCtx; placement: Placement | null; findLine: number | null }) {
  const compose = ctx.review?.compose;
  const forced = useForced(
    ctx,
    placement?.inline,
    ctx.lines.length,
    (i) => !!compose && (draftsOnRow(compose.pending, ctx.file.path, ctx.lines[i], undefined, ctx.file.old_path).length > 0 || endsSelection(compose.selection, ctx.file.path, ctx.lines[i])),
    findLine,
  );
  const n = ctx.lines.length;
  const win = useRowWindow(forced, ROW_PX, "", ctx.whole && n <= FOLD_ROWS);
  const wide = useMemo(() => unifiedWidth(ctx.lines), [ctx.lines]);
  return (
    <div ref={win.frame} className="overflow-x-auto focus-visible:outline-1 focus-visible:outline-accent/60 print:overflow-visible" data-diff-frame tabIndex={0} role="region" aria-label={`Changes to ${ctx.file.path}`}>
      {/* As wide as its widest line and numbers from the start: rows render as they near the
          screen, and a long line or a 5-digit number mounting widened the table under the reader. On
          paper nobody can scroll to a long line's end: it wraps. */}
      <table className="w-full border-collapse font-mono text-[12px] leading-5 print:min-w-0!" style={{ minWidth: wide.table }}>
        <colgroup>
          <col style={{ width: wide.num }} />
          <col style={{ width: wide.num }} />
          <col className="w-4" />
          <col />
        </colgroup>
        {Array.from({ length: Math.ceil(n / BLOCK) }, (_, b) => {
          const start = b * BLOCK;
          const end = Math.min(start + BLOCK, n);
          return (
            <UnifiedBlock
              key={b}
              ctx={ctx}
              placement={placement}
              start={start}
              end={end}
              live={win.live(b)}
              seen={win.seen(b)}
              height={win.height(b, end - start)}
              tbody={win.block(b)}
            />
          );
        })}
      </table>
    </div>
  );
}

const SplitBlock = memo(function SplitBlock({
  ctx,
  start,
  end,
  live,
  seen,
  height,
  tbody,
  rows,
  placement,
  at,
}: BlockProps & { rows: [Side, Side][]; placement: Placement; at: Map<Line, number> }) {
  const slice = useMemo(() => {
    const here = new Set<Line>();
    for (const [a, b] of rows.slice(start, end)) {
      if (a) here.add(a);
      if (b) here.add(b);
    }
    return [...here];
  }, [rows, start, end]);
  useHighlight(ctx.file.path, slice, live && (seen || ctx.whole), seen);
  if (!live) return <Spacer tbody={tbody} height={height} />;
  const sel = ctx.review?.compose?.selection ?? null;
  const cell = (l: Side, side: "old" | "new") => {
    if (!l) return <td colSpan={2} className="border-r border-line bg-panel-2/40 last:border-r-0" />;
    if (l.kind === "hunk" || l.kind === "note") {
      return side === "old" ? (
        <td colSpan={4} className={`px-3 ${rowCls[l.kind]}`}>
          {l.gap && ctx.onGap && l.gap.hidden !== 0 && (
            <span className="mr-2 select-none">
              <GapButtons gap={l.gap} onGap={ctx.onGap} path={ctx.file.path} />
            </span>
          )}
          {l.text}
        </td>
      ) : null;
    }
    const n = side === "old" ? l.old : l.new;
    const on = (side === "old" && (l.kind === "del" || l.kind === "ctx")) || (side === "new" && (l.kind === "add" || l.kind === "ctx"));
    const cls = on && (inSelection(sel, ctx.file.path, side, n) || inSelection(ctx.mark, ctx.file.path, side, n)) ? selected : l.kind === "ctx" ? "" : rowCls[l.kind];
    return (
      <>
        <NumCell n={on ? n : null} side={side} ctx={ctx} className={cls} />
        <td className={`w-1/2 border-r border-line pr-3 pl-2 align-top whitespace-pre-wrap break-all last:border-r-0 ${cls}`}>
          <span className={`mr-2 select-none ${signCls(l.kind)}`}>{sign[l.kind] || " "}</span>
          <span data-l={`${ctx.index}:${at.get(l)}`}>
            <Code l={l} />
          </span>
        </td>
      </>
    );
  };
  return (
    <tbody ref={tbody} data-live="" className="print:align-top">
      {rows.slice(start, end).map(([a, b], k) => {
        const i = start + k;
        const here = placement.inline.get(i) ?? [];
        const left = rowExtras(ctx, here.filter((t) => t.side === "old"), a, "old");
        const right = rowExtras(ctx, here.filter((t) => t.side === "new"), b, "new");
        return (
          <Fragment key={i}>
            <tr>
              {cell(a, "old")}
              {cell(b, "new")}
            </tr>
            {(left.length > 0 || right.length > 0) && (
              <tr>
                <td colSpan={2} className="border-y border-r border-line bg-bg px-3 py-3 align-top">
                  <div className="space-y-2 whitespace-normal">{left}</div>
                </td>
                <td colSpan={2} className="border-y border-line bg-bg px-3 py-3 align-top">
                  <div className="space-y-2 whitespace-normal">{right}</div>
                </td>
              </tr>
            )}
          </Fragment>
        );
      })}
    </tbody>
  );
});

function Split({ ctx, threads, findLine }: { ctx: FileCtx; threads: Thread[]; findLine: number | null }) {
  const rows = useMemo(() => splitRows(ctx.lines), [ctx.lines]);
  // Each line's index (its `data-l`) and each line's row (a context line's is its only row).
  const at = useMemo(() => new Map(ctx.lines.map((l, i) => [l, i])), [ctx.lines]);
  const rowOf = useMemo(() => {
    const m = new Map<Line, number>();
    rows.forEach(([a, b], i) => {
      if (a) m.set(a, i);
      if (b) m.set(b, i);
    });
    return m;
  }, [rows]);
  const findRow = findLine == null ? null : (rowOf.get(ctx.lines[findLine]) ?? null);
  const placement = useMemo(() => placeSplit(rows, threads), [rows, threads]);
  const compose = ctx.review?.compose;
  const forced = useForced(ctx, placement.inline, rows.length, (i) => {
    if (!compose) return false;
    const [a, b] = rows[i];
    const p = ctx.file.path;
    return (
      draftsOnRow(compose.pending, p, a, "old", ctx.file.old_path).length > 0 ||
      draftsOnRow(compose.pending, p, b, "new").length > 0 ||
      endsSelection(compose.selection, p, a, "old") ||
      endsSelection(compose.selection, p, b, "new")
    );
  }, findRow);
  const n = rows.length;
  const win = useRowWindow(forced, ROW_PX, "", ctx.whole && n <= FOLD_ROWS);
  return (
    <div ref={win.frame} className="overflow-x-auto focus-visible:outline-1 focus-visible:outline-accent/60 print:overflow-visible" data-diff-frame tabIndex={0} role="region" aria-label={`Changes to ${ctx.file.path}`}>
      <table className="w-full table-fixed border-collapse font-mono text-[12px] leading-5">
        <colgroup>
          <col className="w-10" />
          <col />
          <col className="w-10" />
          <col />
        </colgroup>
        {Array.from({ length: Math.ceil(n / BLOCK) }, (_, b) => {
          const start = b * BLOCK;
          const end = Math.min(start + BLOCK, n);
          return (
            <SplitBlock
              key={b}
              ctx={ctx}
              rows={rows}
              at={at}
              placement={placement}
              start={start}
              end={end}
              live={win.live(b)}
              seen={win.seen(b)}
              height={win.height(b, end - start)}
              tbody={win.block(b)}
            />
          );
        })}
      </table>
    </div>
  );
}

/** "Load diff" reads both sides only up to this each: past it the file's own page is the way. */
const LOAD_DIFF_MAX = 4 * 1024 * 1024;

/**
 * A file the server didn't diff (GitHub's "Load diff"): both sides read as the viewer, their sizes
 * asked first, and diffed here; added or deleted, one side whole. Without the old side's revision
 * (`at.base`) it only says so.
 */
type Loaded = { patch: string; additions: number; deletions: number };

/** Rows a loaded diff shows at most: past it, the file's own page (the viewer draws every row). */
const LOAD_DIFF_ROWS = 20_000;

function LoadDiff({ file, at, onLoaded }: { file: FileDiff; at?: DiffAt; onLoaded: (l: Loaded) => void }) {
  const [state, setState] = useState<"idle" | "loading" | { error: string }>("idle");
  const old = file.change === "added" ? null : at?.base ? { rev: at.base, path: file.old_path ?? file.path } : undefined;
  const now = file.change === "deleted" ? null : at ? { rev: at.rev, path: file.path } : undefined;
  if (!at || old === undefined || now === undefined) return <p className="px-4 py-3 text-[12px] text-subtle">Diff too large to show</p>;
  const load = async () => {
    setState("loading");
    try {
      const sides = [old, now];
      const heads = await Promise.all(sides.map((x) => (x ? codeApi.blobHead(at.repo, x.rev, x.path) : null)));
      if (heads.some((h) => h && h.size > LOAD_DIFF_MAX)) {
        return setState({ error: `It's over ${LOAD_DIFF_MAX >> 20} MB: the file's own page shows it whole.` });
      }
      const bytes = await Promise.all(
        sides.map(async (x) => {
          if (!x) return null;
          const blob = await codeApi.blob(at.repo, x.rev, x.path);
          if (!blob) throw new Error("gone");
          return blob.bytes;
        }),
      );
      // The server diffs no file this big, whatever it holds: a picture or an archive is no text.
      if (bytes.some((b) => b && b.subarray(0, 8000).includes(0))) return setState({ error: "It's a binary file." });
      const [rawA, rawB] = bytes.map((b) => (b ? new TextDecoder().decode(b) : null));
      if (rawA === rawB) return setState({ error: "Its two sides are the same." });
      const [a, b] = [rawA, rawB].map((t) => (t === null ? null : t.replace(/\n$/, "")));
      if (a !== null && a === b) return setState({ error: "Only the newline at the end of the file differs." });
      const whole = (text: string, kind: "add" | "del"): Line[] => text.split("\n").map((t, k) => (kind === "add" ? { kind, text: t, old: null, new: k + 1 } : { kind, text: t, old: k + 1, new: null }));
      const rows = a === null ? whole(b ?? "", "add") : b === null ? whole(a, "del") : diffLines(a, b);
      const diff = toPatch(rows);
      if (diff.additions + diff.deletions > LOAD_DIFF_ROWS) return setState({ error: "Too many lines changed to show here: the file's own page shows it whole." });
      onLoaded(diff);
    } catch {
      setState({ error: "It couldn't be read." });
    }
  };
  return (
    <p className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3 text-[12px] text-subtle">
      Large diffs aren&apos;t shown by default.
      <button type="button" onClick={load} disabled={state === "loading"} className="text-accent hover:underline disabled:opacity-60">
        {state === "loading" ? <span className="shimmer">Loading…</span> : "Load diff"}
      </button>
      {typeof state === "object" && <span className="text-danger">{state.error}</span>}
    </p>
  );
}

/** In the place of rows that aren't here yet: that they're being read, or that they couldn't be. */
function Waiting({ rest }: { rest?: Rest }) {
  return (
    <p className="sticky top-24 px-4 py-3 text-[12px] text-subtle" role="status">
      {rest?.state === "failed" ? (
        <>
          <span className="text-danger">This file&apos;s changes couldn&apos;t be read.</span>{" "}
          <button type="button" onClick={() => rest.ask(true)} className="text-accent hover:underline">
            Try again
          </button>
        </>
      ) : (
        <span className="shimmer">Reading…</span>
      )}
    </p>
  );
}

export function FileDiffView({
  file: given,
  mode = "unified",
  review,
  focused = null,
  index = 0,
  findLine = null,
  viewed,
  onViewed,
  at,
  quiet = false,
  expansion = null,
  onExpansion,
  mark = null,
  onMark,
  reveal = 0,
  first = true,
  whole = false,
  rest,
}: {
  file: DiffFile;
  /** Drawn from the start; else its rows are once it's near the screen (a large diff's later files). */
  first?: boolean;
  /** Every row stays drawn wherever it scrolls (a small diff). */
  whole?: boolean;
  /** Reading the files the page left for later: one that's wanted asks for them. */
  rest?: Rest;
  /** This file's lines a link names, and picking them (the viewer holds them; see `diffHash`). */
  mark?: LineSelection | null;
  onMark?: (path: string, at: { side: ThreadSide; line: number }, extend: boolean) => void;
  /** Counts each link followed to the marked lines: the file opens and scrolls to them. */
  reveal?: number;
  /** The file at its revision, from the header (and copying its path). */
  at?: DiffAt;
  /** Whitespace hidden: lines that differ only in it read as unchanged. */
  quiet?: boolean;
  /** The file's text read to show its unchanged lines, and how many, held by the viewer (find reads the same lines). */
  expansion?: Expansion | null;
  onExpansion?: (e: Expansion | null) => void;
  mode?: DiffMode;
  review?: DiffReview;
  focused?: string | null;
  /** Its place in the diff (find in the diff's keys). */
  index?: number;
  /** The line (into its parsed lines) find in the diff is on: opens the file and keeps the row rendered. */
  findLine?: number | null;
  /** Marked Viewed (a pull request's diff): folded; `changed`: a newer revision touched it since. */
  viewed?: Viewed;
  onViewed?: (on: boolean) => void;
}) {
  // A file the server didn't diff (too large by default), diffed here once asked ("Load diff"),
  // kept with the revisions it was read at (a new one shows the button again).
  const [loaded, setLoaded] = useState<(Loaded & { at: string }) | null>(null);
  const at_ = `${at?.base}:${at?.rev}`;
  const file = useMemo(
    () => (loaded && loaded.at === at_ && !given.patch ? { ...given, patch: loaded.patch, additions: loaded.additions, deletions: loaded.deletions } : given),
    [given, loaded, at_],
  );
  const threads = useMemo(() => (review ? threadsForFile(file, review.threads) : []), [file, review]);
  // On the whole file (line 0): under its header, not at a line.
  const fileThreads = useMemo(() => threads.filter((t) => t.line === 0 && !t.outdated), [threads]);
  const lineThreads = useMemo(() => threads.filter((t) => t.line !== 0 || t.outdated), [threads]);
  const [open, setOpen] = useState(() => !startsFolded(file) || threads.length > 0);
  const focusedHere = focused != null && threads.some((t) => t.id === focused);
  // Drawn once it's near the screen, or something in it is gone to, and then it stays drawn. Until
  // then it's its name, its counts and a box as tall as its rows.
  const count = useMemo(() => fileRowCount(file), [file]);
  const [near, setNear] = useState(first || !count.unified);
  const drawn = near || first || focusedHere || findLine != null || reveal > 0;
  if (drawn && !near) setNear(true);
  // Not here to be read yet: not drawn, or its patch comes after the page.
  const waiting = !drawn || !!file.later;
  // Unchanged lines shown (all, or a gap's twenty at a time): the new file's text, read when first
  // asked for. Not an added or deleted file's (it shows every line already), nor a submodule's.
  const [expanding, setExpanding] = useState(false);
  const [unread, setUnread] = useState(false);
  const expandable = !!(at && onExpansion && canExpand(file));
  const withText = (then: (text: string) => void) => {
    if (!at || expanding) return;
    if (expansion) return then(expansion.text);
    setExpanding(true);
    setUnread(false);
    codeApi
      .blob(at.repo, at.rev, file.path)
      .then(
        (b) => {
          if (!b) return setUnread(true);
          then(new TextDecoder().decode(b.bytes));
          setOpen(true);
        },
        () => setUnread(true),
      )
      .finally(() => setExpanding(false));
  };
  const toggleAll = () => {
    if (expansion?.reveal === "all") onExpansion?.(null);
    else withText((text) => onExpansion?.({ text, reveal: "all" }));
  };
  const step = (gap: Gap, s: GapStep) =>
    withText((text) => {
      const reveal = expansion && expansion.reveal !== "all" ? expansion.reveal : {};
      const was = reveal[gap.index] ?? { top: 0, bottom: 0 };
      const next = s === "up" ? { ...was, bottom: was.bottom + GAP_STEP } : { ...was, top: was.top + (s === "all" ? (gap.hidden ?? 0) : GAP_STEP) };
      onExpansion?.({ text, reveal: { ...reveal, [gap.index]: next } });
    });
  // Stable for the memoized blocks; the latest `step` is read when a button is pressed.
  const stepRef = useRef(step);
  stepRef.current = step;
  const onGap = useCallback((gap: Gap, s: GapStep) => stepRef.current(gap, s), []);
  const lines = useMemo(() => (open && !waiting && file.patch ? fileLines(file.patch, expansion, quiet, expandable) : []), [open, waiting, file.patch, expansion, quiet, expandable]);
  const placement = useMemo(() => (review && !waiting ? placeUnified(lines, lineThreads) : null), [lines, lineThreads, review, waiting]);
  const [showOutdated, setShowOutdated] = useState(false);
  const focusedOutdated = focused != null && (placement?.outdated.some((t) => t.id === focused) ?? false);

  useEffect(() => {
    if (focusedHere || findLine != null) setOpen(true);
    if (focusedOutdated) setShowOutdated(true);
  }, [focusedHere, focusedOutdated, findLine]);
  // A viewed file folds (when it's marked, and when the page reads the marks).
  useEffect(() => {
    if (viewed === "viewed") setOpen(false);
  }, [viewed]);

  // A link to a line: the file opens, the line's row stays drawn and the page scrolls to it (to
  // the file when the line isn't in the diff), once per link followed.
  // The first row the range shows (its first line can be outside the diff).
  const markLine = useMemo(() => (mark ? lines.findIndex((l) => rowSpots(l).some((s) => s.side === mark.side && s.line >= mark.start && s.line <= mark.end)) : -1), [mark, lines]);
  const box = useRef<HTMLDivElement>(null);
  const head = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!drawn && box.current) return whenNear(box.current, () => setNear(true));
  }, [drawn]);
  const missing = open && drawn && !!file.later;
  useEffect(() => {
    if (missing && rest?.state === "later") rest.ask();
  }, [missing, rest]);
  // The box in place of its rows, by the rows it'll have. When they come and it was wrong (lines
  // that wrap, a comment), what's being read below stays where it is.
  const held = open && waiting && count.unified ? ((mode === "split" ? count.split : count.unified) + (count.more && at && onExpansion ? 1 : 0)) * ROW_PX : null;
  const wasHeld = useRef<number | null>(null);
  useLayoutEffect(() => {
    const was = wasHeld.current;
    wasHeld.current = held;
    if (was != null && was !== held && box.current && head.current) keepPlace(box.current, box.current.clientHeight - head.current.offsetHeight - was);
  }, [held]);
  useEffect(() => {
    if (reveal) setOpen(true);
  }, [reveal]);
  const revealed = useRef(0);
  // A thread or a linked line in a file that isn't read yet: the page goes to the file at once, and
  // to the line when it's here (unless the reader went on meanwhile).
  const placed = useRef(0);
  const goTo = focusedHere && !!file.later;
  useEffect(() => {
    if (goTo) box.current?.scrollIntoView({ block: "start" });
  }, [goTo]);
  // A linked line the diff folds away (an unchanged one): every line is shown first, once per link
  // (the file couldn't be read, or the line isn't in it: the page opens at the file).
  const expandedFor = useRef(0);
  const expandAll = useRef(() => {});
  expandAll.current = async () => {
    // Only a file small enough to read for one line (a generated one can be huge): else its header.
    const head = at ? await codeApi.blobHead(at.repo, at.rev, file.path).catch(() => null) : null;
    if (head && head.size <= LINK_EXPAND_MAX) withText((text) => onExpansion?.({ text, reveal: "all" }));
    else box.current?.scrollIntoView({ block: "start" });
  };
  useEffect(() => {
    if (!reveal || revealed.current === reveal || (file.patch && !lines.length) || expanding) return;
    if (file.later) {
      if (placed.current !== reveal) requestAnimationFrame(() => box.current?.scrollIntoView({ block: "start" }));
      placed.current = reveal;
      return;
    }
    if (placed.current === reveal && box.current) {
      const { top, bottom } = box.current.getBoundingClientRect();
      if (bottom < 0 || top > window.innerHeight) {
        revealed.current = reveal;
        return;
      }
    }
    if (markLine < 0 && expandable && expansion?.reveal !== "all" && expandedFor.current !== reveal) {
      expandedFor.current = reveal;
      expandAll.current();
      return;
    }
    revealed.current = reveal;
    requestAnimationFrame(() => {
      // The line's whole row: with a long line's own cell, its numbers would scroll out of view.
      const row = markLine >= 0 ? box.current?.querySelector(`[data-l="${index}:${markLine}"]`)?.closest("tr") : null;
      (row ?? box.current)?.scrollIntoView({ block: row ? "center" : "start" });
    });
  }, [reveal, lines, markLine, index, file.path, file.patch, file.later, expanding, expandable, expansion]);
  const pin = findLine ?? (markLine >= 0 ? markLine : null);

  const onMarkHere = useMemo(() => onMark && ((at: { side: ThreadSide; line: number }, extend: boolean) => onMark(file.path, at, extend)), [onMark, file.path]);
  const ctx: FileCtx = useMemo(
    () => ({ file, index, lines, review, focused, onGap: expandable ? onGap : undefined, mark, onMark: onMarkHere, whole }),
    [file, index, lines, review, focused, expandable, onGap, mark, onMarkHere, whole],
  );
  const kind = file.change === "added" ? "A" : file.change === "deleted" ? "D" : file.change === "renamed" ? "R" : "M";
  const unresolved = threads.filter((t) => !t.resolved).length;
  const offDiff = placement?.offDiff ?? [];
  // Commenting on the whole file: on its new side, a deleted file's old one (where it still is).
  const compose = review?.compose;
  const fileSide: ThreadSide = file.change === "deleted" ? "old" : "new";
  const composingFile = !!compose?.selection && compose.selection.path === file.path && compose.selection.end === 0;
  const fileDrafts = compose ? compose.pending.comments.filter((c) => c.line === 0 && !c.outdated && (c.path === file.path || c.path === file.old_path)) : [];
  const outdated = placement?.outdated ?? [];
  const changed = file.additions + file.deletions;
  const unprinted = changed && (!open || held != null) ? `Its ${changed === 1 ? "changed line isn't" : `${changed.toLocaleString("en-US")} changed lines aren't`} printed.` : undefined;

  return (
    // `overflow-clip`, not hidden: the corners stay rounded and the header can stick (hidden would
    // make the file its own scroller).
    <div ref={box} id={`diff-${file.path}`} data-unprinted={unprinted} className="min-w-0 scroll-mt-32 overflow-clip rounded-lg border border-line">
      {/* The file's name stays in view while its lines scroll (GitHub's), under the page's header
          (`--diff-top` where the diff has a scroller of its own). Square: stuck mid-file, rounded
          corners would show the lines through them; the file's box rounds it at rest. */}
      <div ref={head} className="sticky top-[var(--diff-top,var(--public-top,2.75rem))] z-10 flex items-center border-b border-line bg-panel-2 print:static">
        <button
          type="button"
          onClick={() => setOpen((o) => !o)}
          aria-expanded={open}
          className="flex min-w-0 flex-1 items-center gap-2 px-3 py-2 text-left"
        >
          {open ? <ChevronDown className="size-3.5 text-subtle" /> : <ChevronRight className="size-3.5 text-subtle" />}
          <span
            className={`w-3 font-mono text-[11px] ${kind === "A" ? "text-ok" : kind === "D" ? "text-danger" : "text-muted"}`}
            title={file.change}
          >
            {kind}
          </span>
          <span className="min-w-0 flex-1 truncate font-mono text-[12px] print:wrap-anywhere print:whitespace-normal">
            {file.old_path && file.old_path !== file.path && <span className="text-subtle">{file.old_path} → </span>}
            {file.path}
          </span>
          {threads.length > 0 && (
            <span className={`inline-flex items-center gap-1 font-mono text-[11px] ${unresolved ? "text-accent" : "text-subtle"}`} title="threads">
              <MessageSquare className="size-3.5" /> {unresolved || threads.length}
            </span>
          )}
          {file.old_mode && file.mode && file.old_mode !== file.mode && (
            <span className="font-mono text-[11px] text-subtle">
              {file.old_mode} → {file.mode}
            </span>
          )}
          <span className="font-mono text-[11px] tabular-nums">
            <span className="text-ok">+{file.additions}</span> <span className="text-danger">−{file.deletions}</span>
          </span>
        </button>
        {drawn && compose && (
          <button
            type="button"
            onClick={() => {
              compose.onSelect({ path: file.path, side: fileSide, start: 0, end: 0 });
              setOpen(true);
            }}
            aria-label={`Comment on ${file.path}`}
            title="Comment on this file"
            className="grid size-6 shrink-0 place-items-center rounded text-subtle transition hover:bg-fg/[0.06] hover:text-fg print:hidden"
          >
            <MessageSquarePlus className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
        {drawn && <FileActions file={file} at={at} whole={expandable ? { shown: expansion?.reveal === "all", busy: expanding, unread, toggle: toggleAll } : undefined} />}
        {drawn && onViewed && (
          <label className="mr-3 flex shrink-0 cursor-pointer items-center gap-1.5 text-[11.5px] text-muted hover:text-fg print:hidden">
            {viewed === "changed" && <span className="text-accent">changed since you viewed</span>}
            <input type="checkbox" checked={viewed === "viewed"} onChange={(e) => onViewed(e.target.checked)} className="accent-[var(--accent)]" aria-label={`Viewed ${file.path}`} />
            Viewed
          </label>
        )}
      </div>
      {open && drawn && (fileThreads.length > 0 || fileDrafts.length > 0 || composingFile) && (
        <div className="space-y-2 border-b border-line bg-bg px-3 py-3">
          {fileThreads.map((t) => (
            <ThreadCard key={t.id} thread={t} actions={review?.actions} focused={focused === t.id} />
          ))}
          {compose && fileDrafts.map((d) => <Fragment key={d.id}>{compose.renderDraft(d, null)}</Fragment>)}
          {compose && composingFile && compose.renderComposer({ ...compose.selection!, path: fileSide === "old" ? (file.old_path ?? file.path) : file.path }, null)}
        </div>
      )}
      {held != null && <div className="print:hidden" style={{ height: held }}>{drawn && <Waiting rest={rest} />}</div>}
      {open &&
        !waiting &&
        (file.binary ? (
          <p className="px-4 py-3 text-[12px] text-subtle">Binary file</p>
        ) : file.change === "renamed" && file.patch === "" ? (
          <p className="px-4 py-3 text-[12px] text-subtle">Moved without changes</p>
        ) : !file.patch ? (
          <LoadDiff file={file} at={at} onLoaded={(l) => setLoaded({ ...l, at: at_ })} />
        ) : (
          mode === "split" ? <Split ctx={ctx} threads={lineThreads} findLine={pin} /> : <Unified ctx={ctx} placement={placement} findLine={pin} />
        ))}
      {open && (offDiff.length > 0 || outdated.length > 0) && (
        <div className="space-y-2 border-t border-line bg-bg px-3 py-3">
          {offDiff.map((t) => (
            <ThreadCard key={t.id} thread={t} actions={review?.actions} focused={focused === t.id} location />
          ))}
          {outdated.length > 0 && (
            <div>
              <button
                type="button"
                onClick={() => setShowOutdated((s) => !s)}
                className="inline-flex items-center gap-1.5 text-[12px] text-subtle transition hover:text-fg"
                aria-expanded={showOutdated}
              >
                {showOutdated ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                <span className="rounded-full border border-line px-1.5 py-px text-[11px]">outdated</span>
                {outdated.length} thread{outdated.length === 1 ? "" : "s"} on lines that changed since
              </button>
              {showOutdated && (
                <div className="mt-2 space-y-2">
                  {outdated.map((t) => (
                    <ThreadCard key={t.id} thread={t} actions={review?.actions} focused={focused === t.id} location />
                  ))}
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * A file's header actions: every line of it or only the changes, the file at the diff's revision (not
 * for a deleted one) and copying its path.
 */
function FileActions({ file, at, whole }: { file: FileDiff; at?: DiffAt; whole?: { shown: boolean; busy: boolean; unread: boolean; toggle: () => void } }) {
  const { copied, copy } = useCopy();
  const btn = "grid size-6 shrink-0 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg";
  return (
    <span className="mr-2 flex items-center print:hidden">
      {whole?.unread && (
        <span role="status" className="mr-1 text-[11px] text-danger">
          Couldn't read the file
        </span>
      )}
      {whole && (
        // Not disabled while it reads: a disabled button drops the focus.
        <button
          type="button"
          onClick={whole.toggle}
          aria-pressed={whole.shown}
          aria-busy={whole.busy}
          aria-label={`Show all lines of ${file.path}`}
          title={whole.shown ? "Show the changes only" : "Show all lines"}
          className={`${btn} ${whole.busy ? "opacity-40" : ""} ${whole.shown ? "text-fg" : ""}`}
        >
          {whole.shown ? <FoldVertical className="size-3.5" strokeWidth={1.5} /> : <UnfoldVertical className="size-3.5" strokeWidth={1.5} />}
        </button>
      )}
      {at && file.change !== "deleted" && (
        <Link href={blobHref(at.repo, at.rev, file.path)} aria-label={`View ${file.path} at this revision`} title="View the file" className={btn}>
          <FileText className="size-3.5" strokeWidth={1.5} />
        </Link>
      )}
      <button type="button" onClick={() => copy("path", file.path)} aria-label={`Copy the path ${file.path}`} title="Copy the path" className={btn}>
        {copied === "path" ? <Check className="size-3.5 text-ok" strokeWidth={1.5} /> : <Copy className="size-3.5" strokeWidth={1.5} />}
      </button>
      {/* A link to this file in this diff (`#diff-<path>`: the page opens at it). */}
      <button
        type="button"
        onClick={() => copy("link", `${window.location.origin}${window.location.pathname}${window.location.search}${diffHash(file.path)}`)}
        aria-label={`Copy a link to ${file.path} in this diff`}
        title="Copy a link to this file"
        className={btn}
      >
        {copied === "link" ? <Check className="size-3.5 text-ok" strokeWidth={1.5} /> : <Link2 className="size-3.5" strokeWidth={1.5} />}
      </button>
    </span>
  );
}

export function DiffList({
  files,
  mode = "unified",
  review,
  focused = null,
  found = null,
  viewed,
  onViewed,
  at,
  quiet = false,
  expansions,
  onExpansion,
  mark = null,
  onMark,
  reveal,
  first = Infinity,
  whole = false,
  rest,
}: {
  files: DiffFile[];
  /** How many of the files are drawn from the start (see `FileDiffView`). */
  first?: number;
  whole?: boolean;
  rest?: Rest;
  at?: DiffAt;
  quiet?: boolean;
  /** The lines a link names, picking them, and each link followed (see `FileDiffView`). */
  mark?: LineSelection | null;
  onMark?: (path: string, at: { side: ThreadSide; line: number }, extend: boolean) => void;
  reveal?: { n: number; path: string };
  /** Each expanded file's text and how far it's expanded. */
  expansions?: (f: FileDiff) => Expansion | null;
  onExpansion?: (f: FileDiff, e: Expansion | null) => void;
  mode?: DiffMode;
  review?: DiffReview;
  focused?: string | null;
  /** The match find in the diff is on. */
  found?: DiffMatch | null;
  viewed?: ViewedMap;
  onViewed?: (f: FileDiff, on: boolean) => void;
}) {
  if (!files.length) return <p className="text-[13px] text-subtle">No file changes.</p>;
  return (
    <div className="space-y-3">
      {files.map((f, i) => (
        <FileDiffView
          key={f.path}
          file={f}
          mode={mode}
          review={review}
          focused={focused}
          index={i}
          findLine={found?.file === i ? found.line : null}
          viewed={viewed ? viewedState(viewed, f) : undefined}
          onViewed={onViewed && ((on) => onViewed(f, on))}
          at={at}
          quiet={quiet}
          expansion={expansions?.(f) ?? null}
          onExpansion={onExpansion && ((e) => onExpansion(f, e))}
          mark={mark?.path === f.path ? mark : null}
          onMark={onMark}
          reveal={reveal?.path === f.path ? reveal.n : 0}
          first={i < first}
          whole={whole}
          rest={rest}
        />
      ))}
    </div>
  );
}

const MODE_KEY = "roll.diff-mode";
const QUIET_KEY = "roll.diff-hide-whitespace";

/**
 * Diff with a unified/split toggle and a file summary; the choice is remembered. With `review`,
 * threads sit at their lines and `n`/`p` walk them. With `viewedScope` (a pull request's id), files
 * are marked Viewed in this browser, as on GitHub (`lib/diff-viewed.ts`).
 */
/** Viewed marks kept with roll too (a signed-in person's, on a pull request's whole diff). */
/** Where the diff remembers its file tree was closed ("0") or open. */
const TREE_KEY = "roll.diff.tree";

export type ViewedSync = { read: () => Promise<ViewedMap>; mark: (path: string, print: string | null) => Promise<unknown> };

export function DiffViewer({
  files: given,
  rest: read,
  review,
  viewedScope,
  viewedSync,
  at,
  lineLinks = false,
  followLinks = true,
}: {
  /** The marks follow the person across browsers: read from roll and merged, each mark written there too. */
  viewedSync?: ViewedSync;
  files: DiffFile[];
  /** The whole diff again, for the files a large one's page left for later. */
  rest?: () => Promise<FileDiff[]>;
  review?: DiffReview;
  viewedScope?: string;
  at?: DiffAt;
  /** Line numbers link their lines and the address follows (a page of its own; not a panel). */
  lineLinks?: boolean;
  /** False while the page is about to show another view (an address's revisions not yet applied):
   *  the link is that view's. Changes no markup (it can differ from the server's render). */
  followLinks?: boolean;
}) {
  const { files, rest } = useRest(given, read);
  // A large diff's files are drawn as they come near the screen; a small one is drawn whole.
  const { first, whole } = useMemo(() => drawing(files), [files]);
  const large = first < files.length;
  const [viewed, setViewed] = useState<ViewedMap>({});
  const sync = useRef(viewedSync);
  sync.current = viewedSync;
  const syncing = !!viewedSync;
  useEffect(() => {
    if (!viewedScope) return;
    const here = readViewed(viewedScope);
    setViewed(here);
    if (!sync.current) return;
    let alive = true;
    sync.current.read().then(
      (there) => {
        if (!alive || !sync.current) return;
        const { merged, up } = mergeViewed(viewedScope, here, there);
        // What this browser marked that roll doesn't have yet (a send that failed, a click before
        // roll answered) wins, and goes again.
        const pending = readPending(viewedScope);
        const shown = overPending(merged, pending);
        for (const [path, print] of Object.entries({ ...up, ...pending })) sendMark(viewedScope, sync.current.mark, path, print);
        writeViewed(viewedScope, shown);
        setViewed(shown);
      },
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [viewedScope, syncing]);
  const markFile = (f: FileDiff, on: boolean) => {
    if (!viewedScope) return;
    setViewed((m) => {
      const next = markViewed(m, f, on);
      writeViewed(viewedScope, next);
      return next;
    });
    if (sync.current) sendMark(viewedScope, sync.current.mark, f.path, on ? diffPrint(f) : null);
  };
  const viewedCount = viewedScope ? files.filter((f) => viewedState(viewed, f) === "viewed").length : 0;
  // Every file at a glance, each a jump to it (GitHub's file tree, as a list): for diffs of a few files on.
  const [listing, setListing] = useState(false);
  // On a wide screen the files are a tree beside the diff, open unless it was closed (remembered).
  const [tree, setTree] = useState(false);
  useEffect(() => {
    try {
      setTree(localStorage.getItem(TREE_KEY) !== "0");
    } catch {
      setTree(true);
    }
  }, []);
  const toggleFiles = () => {
    if (!window.matchMedia?.("(min-width: 1024px)").matches) return setListing((l) => !l);
    setTree((t) => {
      try {
        localStorage.setItem(TREE_KEY, t ? "0" : "1");
      } catch {
        // The choice lasts as long as the page.
      }
      return !t;
    });
  };
  const withTree = tree && files.length > 2;
  const openThreads = useMemo(() => {
    const out: Record<string, number> = {};
    if (review) for (const f of files) out[f.path] = threadsForFile(f, review.threads).filter((t) => !t.resolved).length;
    return out;
  }, [files, review]);
  const jump = (path: string) => document.getElementById(`diff-${path}`)?.scrollIntoView({ block: "start", behavior: large ? "auto" : "smooth" });
  const [mode, setMode] = useState<DiffMode>("unified");
  const [innerFocus, setInnerFocus] = useState<string | null>(null);
  const focused = review?.focused !== undefined ? review.focused : innerFocus;
  const setFocus = review?.onFocus ?? setInnerFocus;
  useEffect(() => {
    const saved = localStorage.getItem(MODE_KEY);
    if (saved === "split" || saved === "unified") setMode(saved);
  }, []);
  const choose = (m: DiffMode) => {
    setMode(m);
    localStorage.setItem(MODE_KEY, m);
  };
  // Whitespace hidden, remembered like the layout.
  const [quiet, setQuiet] = useState(false);
  useEffect(() => {
    try {
      setQuiet(localStorage.getItem(QUIET_KEY) === "1");
    } catch {
      // No storage: shown.
    }
  }, []);
  const toggleQuiet = () => {
    setQuiet((q) => {
      try {
        localStorage.setItem(QUIET_KEY, q ? "0" : "1");
      } catch {
        // No storage: this page only.
      }
      return !q;
    });
  };

  // Files' unchanged lines shown: each file's text with the revision and patch it was read for, so a
  // new revision or patch of the file shows its changes again.
  const [expansions, setExpansions] = useState<Record<string, Expansion & { rev: string; patch: string }>>({});
  const rev = at?.rev;
  const expansionOf = useCallback(
    (f: FileDiff): Expansion | null => {
      const x = expansions[f.path];
      return x && x.rev === rev && x.patch === f.patch ? x : null;
    },
    [expansions, rev],
  );
  const setExpansion = (f: FileDiff, e: Expansion | null) => {
    if (!rev) return;
    setExpansions((m) => {
      const next = { ...m };
      if (e === null || !f.patch) delete next[f.path];
      else next[f.path] = { ...e, rev, patch: f.patch };
      return next;
    });
  };

  const order = useMemo(() => (review ? threadOrder(files, review.threads) : []), [files, review]);
  // A link to a file in the diff (`#diff-<path>`, a file header's copied link) or to its lines
  // (`:R12-R18`, a line number's): the page opens at it once the files are drawn (the diff comes
  // after the page, so the browser's own jump missed), the lines highlighted.
  const [mark, setMark] = useState<LineSelection | null>(null);
  // Which file a followed link opens, counted per link (a click elsewhere marks without a jump).
  const [reveal, setReveal] = useState<{ n: number; path: string }>({ n: 0, path: "" });
  const markRef = useRef(mark);
  markRef.current = mark;
  // A line number clicked: its line marked (shift: the range to it) and the address names it,
  // without a jump (the reader is there) or a new history entry.
  const onMark = useCallback((path: string, at: { side: ThreadSide; line: number }, extend: boolean) => {
    const next = selectLine(markRef.current, { path, ...at }, extend);
    const h = diffHash(path, next);
    setMark(next);
    followed.at = here(h);
    // The same address again would be a navigation to the router (it reloads the route).
    if (window.location.hash !== h) window.history.replaceState(window.history.state, "", `${window.location.pathname}${window.location.search}${h}`);
  }, []);
  useEffect(() => {
    const go = () => {
      const h = window.location.hash;
      // Once a link on this page: the files are read again, a part of the diff picked mounts
      // another viewer, and the reader scrolls on from it.
      if (!followLinks || followed.at === here(h)) return;
      const link = parseDiffHash(h);
      if (!link || !files.some((f) => f.path === link.path)) return;
      followed.at = here(h);
      if (link.line && lineLinks) {
        setMark(link.line);
        setReveal((r) => ({ n: r.n + 1, path: link.path }));
        return;
      }
      requestAnimationFrame(() => document.getElementById(`diff-${link.path}`)?.scrollIntoView({ block: "start" }));
    };
    go();
    window.addEventListener("hashchange", go);
    return () => window.removeEventListener("hashchange", go);
  }, [files, lineLinks, followLinks]);
  // A link to a comment on a line (a notification's `#<comment id>`, or `#thread-<id>`): its
  // thread, focused (its file opens, the card scrolls to it), once the threads are in, and once a
  // link: the threads are read again on every event, and the reader moves on from it.
  const linked = useRef<string | null>(null);
  useEffect(() => {
    if (!review?.threads.length) return;
    const go = () => {
      let id = "";
      try {
        id = decodeURIComponent(window.location.hash.slice(1));
      } catch {
        return;
      }
      if (!id || linked.current === id) return;
      const t = review.threads.find((t) => t.id === id || `thread-${t.id}` === id || t.comments.some((c) => c.id === id));
      if (!t) return;
      linked.current = id;
      setFocus(t.id);
    };
    go();
    window.addEventListener("hashchange", go);
    return () => window.removeEventListener("hashchange", go);
    // Once a thread list arrives: not on every focus change.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [review?.threads]);
  useEffect(() => {
    if (!order.length) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      if (e.key === "n" || e.key === "p") {
        e.preventDefault();
        setFocus(stepThread(order, focused, e.key === "n" ? 1 : -1));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [order, focused, setFocus]);

  const keyed = useRef<number | null>(null);
  // A pull request's review keys (GitHub's): j / k to the next or previous file, v to mark the one
  // at the top Viewed. Not while typing, and only where files are marked (a pull request's diff).
  useEffect(() => {
    if (!viewedScope || !files.length) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || !["j", "k", "v"].includes(e.key)) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.closest("[role=dialog]"))) return;
      // The file at the top: the last whose header has reached where scrolling to a file leaves it
      // (its own scroll margin, under the sticky header), a few pixels' leeway.
      const tops = files.map((f) => {
        const el = document.getElementById(`diff-${f.path}`);
        return el ? el.getBoundingClientRect().top - (parseFloat(getComputedStyle(el).scrollMarginTop) || 0) : Infinity;
      });
      // The file a key last went to stays current while its header is in the top half of the
      // window: a short file near the page's end never reaches the top, and `j` from it goes on.
      const top = tops.reduce((last, t, i) => (t <= 8 ? i : last), -1);
      const went = keyed.current;
      const at = Math.max(0, went !== null && went > top && tops[went] < window.innerHeight / 2 ? went : top);
      e.preventDefault();
      if (e.key === "v") return markFile(files[at], viewedState(viewed, files[at]) !== "viewed");
      // Before the first file reaches the top, j goes to it.
      const to = e.key === "j" ? (tops[0] > 8 ? 0 : Math.min(at + 1, files.length - 1)) : Math.max(at - 1, 0);
      keyed.current = to;
      document.getElementById(`diff-${files[to].path}`)?.scrollIntoView({ block: "start" });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
    // `markFile` reads the latest marks through its setter.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [viewedScope, files, viewed]);

  // Threads on files this diff doesn't show (renamed away, or gone).
  const elsewhere = useMemo(() => {
    if (!review) return [];
    const shown = new Set(files.flatMap((f) => threadsForFile(f, review.threads).map((t) => t.id)));
    return review.threads.filter((t) => !shown.has(t.id));
  }, [files, review]);

  // Find in the diff: every file's lines are parsed for it (folded ones too) only while it's open.
  const root = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState<DiffQuery | null>(null);
  const [current, setCurrent] = useState(0);
  const finding = query != null;
  // The same lines the files show (expanded, whitespace hidden), so a match's index is its row's.
  const reads = !!at;
  const parsed = useMemo(() => (finding ? files.map((f) => (f.patch && !f.binary ? fileLines(f.patch, expansionOf(f), quiet, reads && canExpand(f)) : [])) : null), [finding, files, expansionOf, quiet, reads]);
  const deferred = useDeferredValue(query);
  const matches = useMemo(() => (parsed && deferred ? findInDiff(parsed, deferred) : []), [parsed, deferred]);
  const found = matches.length ? matches[Math.min(current, matches.length - 1)] : null;
  // A new query starts at the first match from where the reader is (T3's first visible match).
  useEffect(() => {
    const at = root.current && firstVisibleLine(root.current);
    setCurrent(at ? matchFrom(matches, at[0], at[1]) : 0);
  }, [matches]);
  // Get the match on screen: its file opens and its block renders first, so try for a few frames.
  useEffect(() => {
    if (!found || !root.current) return;
    let tries = 0;
    let frame = requestAnimationFrame(function go() {
      if (root.current && !revealMatch(root.current, found) && ++tries < 30) frame = requestAnimationFrame(go);
    });
    return () => cancelAnimationFrame(frame);
  }, [found]);
  usePaintMatches(root, matches, found);
  const openFind = () => {
    rest.ask();
    const picked = document.getSelection()?.toString() ?? "";
    setQuery((q) => (picked && !picked.includes("\n") ? { text: picked, caseSensitive: q?.caseSensitive ?? false } : (q ?? { text: "", caseSensitive: false })));
    requestAnimationFrame(() => input.current?.select());
  };
  const closeFind = () => {
    setQuery(null);
    root.current?.focus({ preventScroll: true });
  };
  const step = (by: 1 | -1) => {
    if (matches.length) setCurrent((c) => (Math.min(c, matches.length - 1) + by + matches.length) % matches.length);
  };
  const onKeyDown = (e: React.KeyboardEvent) => {
    const mod = e.metaKey || e.ctrlKey;
    if (mod && !e.altKey && !e.shiftKey && isLetter(e, "f")) {
      if (large && e.target === input.current) return;
      e.preventDefault();
      openFind();
    } else if (finding && mod && !e.altKey && isLetter(e, "g")) {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    } else if (finding && e.key === "Escape" && !(e.target as HTMLElement).closest("input, textarea, [role=dialog]")) {
      e.preventDefault();
      closeFind();
    }
  };

  // Of a large diff the browser's find sees only what's drawn: ⌘F anywhere on its page finds in the
  // diff (as a long file's page does, `code-lines.tsx`). Pressed again in the bar, it's the browser's.
  const finder = useRef(openFind);
  finder.current = openFind;
  useEffect(() => {
    if (!large || !lineLinks) return;
    const onFind = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !(isMac() ? e.metaKey : e.ctrlKey) || e.shiftKey || e.altKey || !isLetter(e, "f")) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      e.preventDefault();
      finder.current();
    };
    window.addEventListener("keydown", onFind);
    return () => window.removeEventListener("keydown", onFind);
  }, [large, lineLinks]);

  const adds = files.reduce((s, f) => s + f.additions, 0);
  const dels = files.reduce((s, f) => s + f.deletions, 0);
  const open = review ? review.threads.filter((t) => !t.resolved).length : 0;
  return (
    // Focusable, so ⌘F in it finds in the diff (rows not drawn yet included), not in the page; out of
    // the browser's scroll anchoring (useRowWindow anchors its blocks itself).
    <div ref={root} tabIndex={-1} onKeyDown={onKeyDown} data-diff-anchor className="space-y-3 outline-none [overflow-anchor:none]">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="font-mono text-[12px] text-subtle">
          {files.length} file{files.length === 1 ? "" : "s"} changed · <span className="text-ok">+{adds}</span>{" "}
          <span className="text-danger">−{dels}</span>
          {review && review.threads.length > 0 && (
            <span>
              {" "}
              · {open} open thread{open === 1 ? "" : "s"}
              {order.length > 0 && <span className="text-line-2"> · n / p to step</span>}
            </span>
          )}
          {viewedScope && files.length > 0 && (
            <span>
              {" "}
              · {viewedCount} / {files.length} viewed
              <span className="text-line-2 max-sm:hidden"> · j / k files · v viewed</span>
            </span>
          )}
        </p>
        <div className="ml-auto flex items-center gap-2 print:hidden">
          {files.length > 2 && (
            <button
              type="button"
              onClick={toggleFiles}
              aria-expanded={listing || withTree}
              aria-controls="diff-files"
              className={`h-7 rounded-lg border border-line px-2.5 text-[12px] transition hover:text-fg ${listing ? "bg-panel-2 text-fg" : "bg-panel text-subtle"} ${withTree ? "lg:bg-panel-2 lg:text-fg" : ""}`}
            >
              Files
            </button>
          )}
          <button
            type="button"
            onClick={openFind}
            aria-label="Find in diff"
            title={`Find in diff (${isMac() ? "⌘" : "Ctrl+"}F)`}
            className={`grid size-7 place-items-center rounded-lg border border-line transition hover:text-fg ${finding ? "bg-panel-2 text-fg" : "bg-panel text-subtle"}`}
          >
            <Search className="size-3.5" strokeWidth={1.5} />
          </button>
          <button
            type="button"
            onClick={toggleQuiet}
            aria-pressed={quiet}
            title="Lines that differ only in whitespace read as unchanged"
            className={`rounded-lg border border-line px-2.5 py-1 text-[12px] transition hover:text-fg ${quiet ? "bg-panel-2 text-fg" : "bg-panel text-subtle"}`}
          >
            Hide whitespace
          </button>
          <div className="flex rounded-lg border border-line bg-panel p-0.5" role="radiogroup" aria-label="Diff layout">
            {(["unified", "split"] as const).map((m) => (
              <button
                key={m}
                type="button"
                role="radio"
                aria-checked={m === mode}
                onClick={() => choose(m)}
                className={`rounded-md px-2.5 py-1 text-[12px] transition ${m === mode ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"}`}
              >
                {m}
              </button>
            ))}
          </div>
        </div>
      </div>
      {listing && (
        <ul id="diff-files" aria-label="Files changed" className="max-h-72 overflow-y-auto overscroll-contain rounded-lg border border-line bg-panel py-1 lg:hidden">
          {files.map((f) => {
            const v = viewedScope ? viewedState(viewed, f) : null;
            const slash = f.path.lastIndexOf("/");
            return (
              <li key={f.path}>
                <button type="button" onClick={() => jump(f.path)} className="flex w-full min-w-0 items-center gap-2 px-3 py-1 text-left font-mono text-[12px] transition-colors hover:bg-fg/[0.06]">
                  <span className={`w-3 shrink-0 text-[11px] ${f.change === "added" ? "text-ok" : f.change === "deleted" ? "text-danger" : "text-muted"}`}>{f.change === "added" ? "A" : f.change === "deleted" ? "D" : f.change === "renamed" ? "R" : "M"}</span>
                  <span className="min-w-0 flex-1 truncate" title={f.path}>
                    {slash > 0 && <span className="text-subtle">{f.path.slice(0, slash + 1)}</span>}
                    {f.path.slice(slash + 1)}
                  </span>
                  {v === "viewed" && <span className="shrink-0 font-sans text-[11px] text-subtle">viewed</span>}
                  {v === "changed" && <span className="shrink-0 font-sans text-[11px] text-accent">changed</span>}
                  <span className="shrink-0 text-[11px] tabular-nums">
                    <span className="text-ok">+{f.additions}</span> <span className="text-danger">−{f.deletions}</span>
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      <div className={withTree ? "lg:grid lg:grid-cols-[15rem_minmax(0,1fr)] lg:gap-3 print:block" : ""}>
        {withTree && (
          <div className="hidden lg:block print:hidden">
            <div className="sticky top-[calc(var(--diff-top,var(--public-top,2.75rem))+0.5rem)] flex max-h-[calc(100vh-var(--diff-top,var(--public-top,2.75rem))-1.5rem)] flex-col">
              <DiffTree files={files} viewed={viewedScope ? (f) => viewedState(viewed, f) : undefined} threads={openThreads} onJump={jump} />
            </div>
          </div>
        )}
        <div className="min-w-0">
          {query && <FindBar query={query} onQuery={setQuery} count={matches.length} current={Math.min(current, matches.length - 1)} onStep={step} onClose={closeFind} input={input} pending={rest.state === "in" ? undefined : { failed: rest.state === "failed", again: () => rest.ask(true) }} />}
          <DiffList files={files} mode={mode} review={review} focused={focused} found={found} viewed={viewedScope ? viewed : undefined} onViewed={viewedScope ? markFile : undefined} at={at} quiet={quiet} expansions={expansionOf} onExpansion={setExpansion} mark={mark} onMark={lineLinks ? onMark : undefined} reveal={reveal} first={first} whole={whole && lineLinks} rest={rest} />
        </div>
      </div>
      {elsewhere.length > 0 && (
        <div className="space-y-2">
          <p className="text-[12px] text-subtle">Threads on files this revision no longer changes</p>
          {elsewhere.map((t) => (
            <ThreadCard key={t.id} thread={t} actions={review?.actions} focused={focused === t.id} location />
          ))}
        </div>
      )}
    </div>
  );
}
