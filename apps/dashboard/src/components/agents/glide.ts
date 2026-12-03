import { useReducedMotion } from "@roll/brand";
import { useLayoutEffect, useRef } from "react";
import { EASE_EMPHASIZED } from "@/lib/agents-motion";

// Heights that ease to fit their content, with the browser's own animations (no motion library):
// a dialog's sheet, the transcript, the palette. Their own module, so the shared Dialog, which the
// app shell mounts on every page, doesn't bring motion with it.

/**
 * The height of `el` eases from what it was to what it is whenever `key` changes (a page replaced by
 * a taller or shorter one), over 200 ms, then lets go; between changes it follows its content.
 */
export function useHeightGlide(el: React.RefObject<HTMLElement | null>, key: string) {
  const reduced = useReducedMotion();
  // The height it showed before this commit (kept by the observer), and the glide running.
  const last = useRef<{ key: string; height: number } | null>(null);
  const run = useRef<Animation | null>(null);
  useLayoutEffect(() => {
    const node = el.current;
    if (!node) return;
    const prev = last.current;
    if (prev && prev.key === key) return;
    // Mid-glide, from where it is now; else from what it showed.
    const gliding = run.current && run.current.playState !== "finished" && run.current.playState !== "idle";
    const from = gliding ? node.getBoundingClientRect().height : prev?.height;
    run.current?.cancel();
    run.current = null;
    const to = node.getBoundingClientRect().height;
    last.current = { key, height: to };
    if (from === undefined || reduced || Math.abs(from - to) < 1 || typeof node.animate !== "function") return;
    const a = node.animate({ height: [`${from}px`, `${to}px`] }, { duration: 200, easing: `cubic-bezier(${EASE_EMPHASIZED.join(",")})` });
    run.current = a;
    a.onfinish = () => {
      if (run.current === a) run.current = null;
    };
  }, [el, key, reduced]);
  useLayoutEffect(() => {
    const node = el.current;
    if (!node || typeof ResizeObserver === "undefined") return;
    // Between page changes it follows its content (typing filters the list).
    const ro = new ResizeObserver(() => {
      const gliding = run.current && run.current.playState !== "finished" && run.current.playState !== "idle";
      if (last.current && !gliding) last.current.height = node.getBoundingClientRect().height;
    });
    ro.observe(node);
    return () => {
      ro.disconnect();
      run.current?.cancel();
    };
  }, [el]);
}

/**
 * `el`'s height eases (200 ms, from wherever it is) to its new natural height whenever one of
 * `parts` changes size: a dialog whose content changes (a step replaced by the next, a result
 * appearing) grows or shrinks instead of jumping. `el` is the box whose height follows its parts
 * (the dialog's sheet, capped by its max height); the parts keep their natural size (a scroller's
 * content, not the scroller). While it eases, `el` has `data-gliding` (a scroller hides its bar).
 * Reduced motion: the new height at once.
 */
export function useContentGlide(el: () => HTMLElement | null, parts: readonly React.RefObject<HTMLElement | null>[]) {
  const reduced = useReducedMotion();
  useLayoutEffect(() => {
    const node = el();
    if (!node || typeof ResizeObserver === "undefined") return;
    // offsetHeight: the layout height, not scaled by the sheet's own way in.
    let last = node.offsetHeight;
    let run: Animation | null = null;
    const gliding = () => run !== null && run.playState === "running";
    // The parts only, never `el` itself: easing it inside the callback would resize what's observed
    // in the same frame (WebKit reports "ResizeObserver loop completed with undelivered notifications").
    const ro = new ResizeObserver(() => {
      const from = gliding() ? node.offsetHeight : last;
      run?.cancel();
      run = null;
      const to = node.offsetHeight;
      last = to;
      if (reduced || Math.abs(from - to) < 1 || typeof node.animate !== "function") return;
      const a = node.animate({ height: [`${from}px`, `${to}px`] }, { duration: 200, easing: `cubic-bezier(${EASE_EMPHASIZED.join(",")})` });
      run = a;
      node.setAttribute("data-gliding", "");
      const settle = () => {
        if (run !== a) return;
        run = null;
        node.removeAttribute("data-gliding");
      };
      a.onfinish = settle;
      a.oncancel = settle;
    });
    for (const p of parts) if (p.current) ro.observe(p.current);
    // The window resized it (its max height): where it is now, unless it's easing.
    const resized = () => {
      if (!gliding()) last = node.offsetHeight;
    };
    window.addEventListener("resize", resized);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", resized);
      run?.cancel();
      node.removeAttribute("data-gliding");
    };
    // The parts are refs, read once their elements exist.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [el, reduced]);
}
