/**
 * Big diffs stay cheap: a file's rows go in blocks of BLOCK (one `<tbody>` each), and only the
 * blocks near the scroll viewport hold their rows; the rest are one row of their last measured
 * height. Syntax highlighting happens per block once it's been near the viewport (a small diff's
 * others after those), one block per idle slot, with shiki loaded on first use.
 */

import { startTransition, useCallback, useEffect, useReducer, useRef, useState } from "react";
import type { Line } from "@/lib/diff";
import type { Token } from "@/lib/highlight";

export const BLOCK = 64;
/** A row's height in a unified diff (`leading-5`); split rows that wrap get measured. */
export const ROW_PX = 20;
/** Blocks this far outside the viewport are already rendered, so scrolling never shows a gap. */
const MARGIN = "1500px 0px";
/** Blocks shown before the first intersection report (and where there's no IntersectionObserver). */
const FIRST = 2;

/** The element that scrolls the diff: the first scrolling ancestor above `from`, or the page. */
export function scroller(from: HTMLElement | null): Element | null {
  for (let el = from; el; el = el.parentElement) {
    const y = getComputedStyle(el).overflowY;
    if (y === "auto" || y === "scroll" || y === "overlay") return el;
  }
  return null;
}

/** Calls `then` once `el` is as near the screen as rows are drawn (at once where nothing can say). */
export function whenNear(el: HTMLElement, then: () => void): () => void {
  if (typeof IntersectionObserver === "undefined") {
    then();
    return () => {};
  }
  const obs = new IntersectionObserver((entries) => entries.some((e) => e.isIntersecting) && then(), { root: scroller(el.parentElement), rootMargin: MARGIN });
  obs.observe(el);
  return () => obs.disconnect();
}

/** Keeps what's being read where it is when `el`, all of it above the screen, just grew by `by` px. */
export function keepPlace(el: HTMLElement, by: number) {
  if (!by) return;
  const box = scroller(el.parentElement);
  const top = box ? box.getBoundingClientRect().top : 0;
  if (el.getBoundingClientRect().bottom - by > top) return;
  if (box) box.scrollTop += by;
  else window.scrollBy(0, by);
}

export interface RowWindow {
  /** On the table's horizontal scroller; the vertical scroller is found above it. */
  frame: (el: HTMLDivElement | null) => void;
  /** On each block's `<tbody>`. */
  block: (b: number) => (el: HTMLTableSectionElement | null) => void;
  /** Whether block `b` renders its rows. */
  live: (b: number) => boolean;
  /** Whether block `b` has been near the viewport (and may be highlighted). */
  seen: (b: number) => boolean;
  /** A placeholder's height for block `b` of `rows` rows. */
  height: (b: number, rows: number) => number;
}

/** `whole`: every block's rows stay (a small diff), so the browser's own find and selecting see them. */
export function useRowWindow(forced: ReadonlySet<number>, rowPx = ROW_PX, layout = "", whole = false): RowWindow {
  const [near, setNear] = useState<ReadonlySet<number> | null>(null);
  // The rest of them come after the first ones, without holding up the page.
  const [all, setAll] = useState(false);
  useEffect(() => startTransition(() => setAll(whole)), [whole]);
  const [frameEl, setFrame] = useState<HTMLDivElement | null>(null);
  const heights = useRef(new Map<number, number>()).current;
  // Heights measured under another layout (wrapped lines, a gutter) are wrong now: estimate again.
  useEffect(() => heights.clear(), [heights, layout]);
  const index = useRef(new Map<Element, number>()).current;
  const refs = useRef(new Map<number, (el: HTMLTableSectionElement | null) => void>()).current;
  const io = useRef<IntersectionObserver | null>(null);
  const ro = useRef<ResizeObserver | null>(null);

  useEffect(() => {
    if (!frameEl || typeof IntersectionObserver === "undefined") return;
    const obs = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          const b = index.get(e.target);
          // Keep a block's real height for when it's a placeholder again.
          if (b != null && !e.isIntersecting && (e.target as HTMLElement).dataset.live) heights.set(b, (e.target as HTMLElement).offsetHeight);
        }
        setNear((prev) => {
          const next = new Set(prev ?? []);
          for (const e of entries) {
            const b = index.get(e.target);
            if (b == null) continue;
            if (e.isIntersecting) next.add(b);
            else next.delete(b);
          }
          return next;
        });
      },
      { root: scroller(frameEl.parentElement), rootMargin: MARGIN },
    );
    io.current = obs;
    for (const el of index.keys()) obs.observe(el);
    // Scroll anchoring of our own: a block above the viewport that changes height (a placeholder's
    // estimate becoming wrapped split rows, a thread opening) moves what's being read by as much, so
    // the scroller follows it. Where the browser has none (Safari), and in a DiffViewer, which opts
    // out of the browser's (`data-diff-anchor`): Chromium's anchor, picked before find jumped far
    // down, scrolled the jump back by the blocks it swapped out.
    const box = scroller(frameEl.parentElement);
    const px = new Map<number, number>();
    const manual = typeof CSS === "undefined" || !CSS.supports("overflow-anchor", "auto") || frameEl.closest("[data-diff-anchor]") != null;
    const anchors =
      typeof ResizeObserver !== "undefined" && manual
        ? new ResizeObserver((entries) => {
            const top = box ? box.getBoundingClientRect().top : 0;
            let shift = 0;
            for (const e of entries) {
              const b = index.get(e.target);
              if (b == null) continue;
              const h = (e.target as HTMLElement).offsetHeight;
              const was = px.get(b);
              px.set(b, h);
              if (was != null && was !== h && e.target.getBoundingClientRect().top < top) shift += h - was;
            }
            if (shift && box) box.scrollTop += shift;
            else if (shift) window.scrollBy(0, shift);
          })
        : null;
    ro.current = anchors;
    if (anchors) for (const el of index.keys()) anchors.observe(el);
    return () => {
      obs.disconnect();
      anchors?.disconnect();
      io.current = null;
      ro.current = null;
    };
  }, [frameEl, heights, index]);

  const block = useCallback(
    (b: number) => {
      let ref = refs.get(b);
      if (!ref) {
        let mine: Element | null = null;
        ref = (el) => {
          if (mine) {
            index.delete(mine);
            io.current?.unobserve(mine);
            ro.current?.unobserve(mine);
          }
          mine = el;
          if (el) {
            index.set(el, b);
            io.current?.observe(el);
            ro.current?.observe(el);
          }
        };
        refs.set(b, ref);
      }
      return ref;
    },
    [refs, index],
  );

  return {
    frame: setFrame,
    block,
    live: (b) => all || forced.has(b) || (near ? near.has(b) : b < FIRST),
    seen: (b) => near?.has(b) ?? false,
    height: (b, rows) => heights.get(b) ?? rows * rowPx,
  };
}

// ── lazy highlighting ──

/** Tokens per parsed line; null when the file's language has no grammar (or the line is too long). */
const tokens = new WeakMap<Line, Token[] | null>();
const MAX_LINE = 2_000;

type Job = { cancelled: boolean; run: () => Promise<void> };
const jobs: Job[] = [];
let pumping = false;

const idle = () =>
  new Promise<void>((r) => (typeof requestIdleCallback === "function" ? requestIdleCallback(() => r(), { timeout: 300 }) : setTimeout(r, 16)));

/** One block per idle slot, newest first (the block just scrolled to beats the ones scrolled past). */
async function pump() {
  if (pumping) return;
  pumping = true;
  try {
    while (jobs.length) {
      await idle();
      const job = jobs.pop()!;
      if (!job.cancelled) await job.run().catch(() => {});
    }
  } finally {
    pumping = false;
  }
}

async function tokenize(path: string, lines: Line[]) {
  const { highlight, languageFor } = await import("@/lib/highlight");
  const lang = languageFor(path);
  const sides: Line[][] = [lines.filter((l) => l.kind === "add" || l.kind === "ctx"), lines.filter((l) => l.kind === "del")];
  for (const side of sides) {
    if (!side.length) continue;
    const plain = !lang || lang === "plaintext" || lang === "txt" || side.some((l) => l.text.length > MAX_LINE);
    const out = plain ? null : await highlight(side.map((l) => l.text).join("\n"), lang);
    side.forEach((l, i) => tokens.set(l, out?.[i] ?? null));
  }
}

/** Highlights `lines` (one block's) once `on`, the ones that aren't `near` the screen after all others;
 *  re-renders the caller when the tokens are in. */
export function useHighlight(path: string, lines: Line[], on: boolean, near = true) {
  const [, bump] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (!on) return;
    const todo = lines.filter((l) => l.kind !== "hunk" && l.kind !== "note" && !tokens.has(l));
    if (!todo.length) return;
    const job: Job = {
      cancelled: false,
      run: async () => {
        await tokenize(path, todo);
        if (!job.cancelled) bump();
      },
    };
    if (near) jobs.push(job);
    else jobs.unshift(job);
    void pump();
    return () => {
      job.cancelled = true;
    };
  }, [path, lines, on, near]);
}

/** A line's code: highlighted when its tokens are in, plain text until then. */
export function codeOf(l: Line) {
  return tokens.get(l) ?? null;
}
