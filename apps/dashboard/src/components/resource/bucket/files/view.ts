import { useLayoutEffect, useState, type RefObject } from "react";

/** How tall a row is: a finger needs more of it than a mouse (files.css has the same two). */
export const rowTall = () => (window.matchMedia("(pointer: coarse)").matches ? 44 : 34);

/** Which rows of a long list are in sight. React hears of it every few rows, not on every scroll. */
export function useWindow(ref: RefObject<HTMLElement | null>, rows: number, height: number, above = 0) {
  const [seen, setSeen] = useState({ from: 0, to: 40, width: 0 });
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const look = () => {
      const first = Math.floor(Math.max(0, el.scrollTop - above) / height);
      const from = Math.max(0, Math.floor(first / 6) * 6 - 12);
      const to = Math.ceil((first + el.clientHeight / height) / 6) * 6 + 12;
      setSeen((old) => (old.from === from && old.to === to && old.width === el.clientWidth ? old : { from, to, width: el.clientWidth }));
    };
    look();
    el.addEventListener("scroll", look, { passive: true });
    const size = new ResizeObserver(look);
    size.observe(el);
    return () => {
      el.removeEventListener("scroll", look);
      size.disconnect();
    };
  }, [ref, rows, height, above]);
  return { from: Math.min(seen.from, rows), to: Math.min(seen.to, rows), width: seen.width };
}
