import { useReducedMotion } from "@roll/brand";
import { useEffect, useLayoutEffect, useRef, type RefObject } from "react";

/** How close to the end a reader counts as following it. */
const NEAR = 96;

/** The element that scrolls `el` (its nearest ancestor that scrolls on y), or null for the page. */
function scroller(el: HTMLElement): HTMLElement | null {
  for (let p = el.parentElement; p; p = p.parentElement) {
    const o = getComputedStyle(p).overflowY;
    if (o === "auto" || o === "scroll") return p;
  }
  return null;
}

const metrics = (box: HTMLElement | null) => {
  const e = box ?? ((document.scrollingElement ?? document.documentElement) as HTMLElement);
  return { top: e.scrollTop, gap: e.scrollHeight - e.scrollTop - e.clientHeight, height: e.scrollHeight };
};

/**
 * Keep the end of a live log in view while the reader is at it, and leave them be once they
 * scroll up to read (T3 Code's transcript): when `change` moves and they were within `NEAR` px of
 * the end, it scrolls there (smoothly; at once with reduced motion). Scrolling back down to the
 * end follows again. `start`: follow from the first render (a chat opens at its newest message,
 * there at once rather than scrolling through everything above it). `hold`: the reader was taken to
 * something above the end (a link to one turn), so it stops following until they reach the end.
 */
export function useFollowEnd(end: RefObject<HTMLElement | null>, change: unknown, start = false, hold: unknown = null) {
  const reduced = useReducedMotion();
  const pinned = useRef(start);
  const opened = useRef(!start);
  const box = useRef<HTMLElement | null>(null);
  useEffect(() => {
    const el = end.current;
    if (!el) return;
    box.current ??= scroller(el);
    const target: HTMLElement | Window = box.current ?? window;
    let last = metrics(box.current).top;
    const on = () => {
      const m = metrics(box.current);
      // Up: the reader left the end, unless they're still at it. Down (theirs, or the follow's
      // own smooth scroll passing through): following holds, and reaching the end starts it.
      pinned.current = m.top < last - 1 ? m.gap < NEAR : pinned.current || m.gap < NEAR;
      last = m.top;
    };
    target.addEventListener("scroll", on, { passive: true });
    // Narrowing the chat reflows old messages. Keep the latest one in sight only for
    // readers already at the bottom, without interrupting a smooth scroll on each token.
    const root = box.current;
    const size = new ResizeObserver(() => {
      if (root && pinned.current) root.scrollTop = root.scrollHeight;
    });
    if (start && root) size.observe(root);
    return () => {
      target.removeEventListener("scroll", on);
      size.disconnect();
    };
  }, [end, start]);
  useLayoutEffect(() => {
    if (hold) pinned.current = false;
  }, [hold]);
  useLayoutEffect(() => {
    if (!pinned.current || !end.current) return;
    box.current ??= scroller(end.current);
    const m = metrics(box.current);
    if (m.gap <= 1) return;
    const to = { top: m.height, behavior: reduced || !opened.current ? ("auto" as const) : ("smooth" as const) };
    opened.current = true;
    if (box.current) box.current.scrollTo?.(to);
    else if (m.height > window.innerHeight) window.scrollTo(to);
  }, [change, reduced, end]);
}
