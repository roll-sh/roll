import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { flushSync } from "react-dom";

/** How far the pointer goes before a press on a row is a drag and not a click. */
const SLOP = 5;
/** How near the scroller's edge a dragged row scrolls it, and how fast at most (px a frame). */
const EDGE = 32;
const SPEED = 9;
const EASE = "cubic-bezier(0.16, 1, 0.3, 1)";

const still = () => typeof matchMedia !== "undefined" && matchMedia("(prefers-reduced-motion: reduce)").matches;

/** The press that dragged a row ends on a link: letting go isn't opening it. */
function swallowClick() {
  const swallow = (e: Event) => {
    e.preventDefault();
    e.stopPropagation();
  };
  addEventListener("click", swallow, { capture: true, once: true });
  setTimeout(() => removeEventListener("click", swallow, true), 0);
}

/** `ids` with the one at `from` moved to `to`. */
export function moved(ids: readonly string[], from: number, to: number): string[] {
  const next = [...ids];
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
}

/**
 * Rows a person puts in their own order: press one and drag it, the others make room as it passes
 * them, and it settles where it's let go (Escape puts it back). ⌥↑ and ⌥↓ move the focused one a
 * step. Spread `list` on the element that holds the rows, and give each row `data-row={id}`;
 * `onMove` gets every row's id in the new order, and `onDrop` the row let go over something that takes
 * one (`data-takes`). A finger scrolls the list, as it always did.
 */
export function useReorder(onMove: (ids: string[], id: string) => void, onDrop?: (id: string, to: string) => void) {
  const ref = useRef<HTMLElement | null>(null);
  const [said, setSaid] = useState("");
  const stop = useRef<(() => void) | null>(null);
  useEffect(() => () => stop.current?.(), []);

  const rows = () => [...(ref.current?.querySelectorAll<HTMLElement>(":scope > [data-row]") ?? [])];
  const idOf = (r: HTMLElement) => r.dataset.row!;
  const say = (to: number, of: number) => setSaid(`Moved to ${to + 1} of ${of}`);

  const onPointerDown = (e: PointerEvent) => {
    const target = e.target as HTMLElement;
    const row = target.closest<HTMLElement>("[data-row]");
    if (e.button !== 0 || e.ctrlKey || e.pointerType === "touch" || !row || row.parentElement !== ref.current) return;
    // A button in a row is pressed, not dragged, unless it's what the row is held by.
    if (target.closest("button:not([data-grip])")) return;
    stop.current?.();
    const list = ref.current!;
    const scroller = list.closest<HTMLElement>("[data-scroll]");
    const all = rows().filter((r) => r.offsetHeight > 0);
    const from = all.indexOf(row);
    const startY = e.clientY;
    let y = startY;
    let to = from;
    let on = false;
    let over: HTMLElement | null = null;
    let frame = 0;
    let scrolled = scroller?.scrollTop ?? 0;
    const scroll0 = scrolled;
    const box = all.map((r) => ({ top: r.offsetTop, h: r.offsetHeight }));
    const gap = box.length > 1 ? box[1].top - box[0].top - box[0].h : 0;
    const span = { min: box[0].top - box[from].top, max: box[box.length - 1].top + box[box.length - 1].h - box[from].top - box[from].h };
    const offset = () => Math.max(span.min, Math.min(span.max, y - startY + scrolled - scroll0));

    const place = () => {
      const dy = offset();
      // Its leading edge passes the middle of another: rows of any height make way for each other.
      const top = box[from].top + dy;
      const bottom = top + box[from].h;
      to = from + box.filter((b, i) => i > from && b.top + b.h / 2 < bottom).length - box.filter((b, i) => i < from && b.top + b.h / 2 > top).length;
      all.forEach((r, i) => {
        if (i === from) r.style.transform = `translateY(${dy}px)`;
        else {
          const shift = i > from && i <= to ? -1 : i < from && i >= to ? 1 : 0;
          r.style.transform = shift ? `translateY(${shift * (box[from].h + gap)}px)` : "";
        }
      });
    };
    const begin = () => {
      on = true;
      row.focus?.({ preventScroll: true });
      list.dataset.reordering = "";
      row.dataset.lifted = "";
      document.documentElement.classList.add("reordering");
      const tick = () => {
        frame = requestAnimationFrame(tick);
        if (!scroller) return;
        const r = scroller.getBoundingClientRect();
        const by = y < r.top + EDGE ? -Math.min(1, (r.top + EDGE - y) / EDGE) : y > r.bottom - EDGE ? Math.min(1, (y - r.bottom + EDGE) / EDGE) : 0;
        if (!by) return;
        scroller.scrollTop += by * SPEED;
        if (scroller.scrollTop === scrolled) return;
        scrolled = scroller.scrollTop;
        place();
      };
      frame = requestAnimationFrame(tick);
    };
    const move = (ev: globalThis.PointerEvent) => {
      y = ev.clientY;
      if (!on && Math.abs(y - startY) < SLOP) return;
      if (!on) begin();
      ev.preventDefault();
      place();
      const under = (onDrop && document.elementFromPoint?.(ev.clientX, ev.clientY)?.closest<HTMLElement>("[data-takes]")) || null;
      if (under === over) return;
      if (over) delete over.dataset.over;
      if (under) under.dataset.over = "";
      over = under;
    };
    const end = (drop: boolean) => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", up);
      removeEventListener("pointercancel", cancel);
      removeEventListener("blur", cancel);
      removeEventListener("keydown", key, true);
      cancelAnimationFrame(frame);
      stop.current = null;
      const onto = drop && over?.dataset.takes;
      if (over) delete over.dataset.over;
      if (!on) return;
      document.documentElement.classList.remove("reordering");
      const ids = all.map(idOf);
      const before = new Map(all.map((r) => [r, r.getBoundingClientRect().top]));
      for (const r of all) {
        r.style.transition = "none";
        r.style.transform = "";
      }
      delete list.dataset.reordering;
      delete row.dataset.lifted;
      if (onto) onDrop!(ids[from], onto);
      else if (drop && to !== from) {
        flushSync(() => {
          onMove(moved(ids, from, to), ids[from]);
          say(to, ids.length);
        });
      }
      // It settles from where it was let go (and the others too, when it's put back).
      const left = all.map((r) => before.get(r)! - r.getBoundingClientRect().top);
      all.forEach((r, i) => {
        r.style.transition = "";
        if (left[i] && !still()) r.animate?.([{ transform: `translateY(${left[i]}px)` }, { transform: "none" }], { duration: 180, easing: EASE });
      });
    };
    const up = () => {
      if (on) swallowClick();
      end(true);
    };
    const cancel = () => end(false);
    const key = (ev: globalThis.KeyboardEvent) => {
      if (ev.key !== "Escape" || !on) return;
      ev.preventDefault();
      ev.stopPropagation();
      // The button is still down: letting it go now isn't a click either.
      addEventListener("pointerup", swallowClick, { once: true });
      end(false);
    };
    addEventListener("pointermove", move);
    addEventListener("pointerup", up);
    addEventListener("pointercancel", cancel);
    addEventListener("blur", cancel);
    addEventListener("keydown", key, true);
    stop.current = cancel;
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
    const row = (e.target as HTMLElement).closest<HTMLElement>("[data-row]");
    const all = rows();
    const from = row ? all.indexOf(row) : -1;
    if (from < 0) return;
    e.preventDefault();
    const to = from + (e.key === "ArrowUp" ? -1 : 1);
    if (to < 0 || to >= all.length) return;
    const focused = document.activeElement as HTMLElement | null;
    const ids = all.map(idOf);
    flushSync(() => {
      onMove(moved(ids, from, to), ids[from]);
      say(to, ids.length);
    });
    // Moving its node can drop the focus: it stays on the row, so the next press moves it on.
    focused?.focus();
    row!.scrollIntoView?.({ block: "nearest" });
  };

  return {
    list: {
      ref: (el: HTMLElement | null) => {
        ref.current = el;
      },
      onPointerDown,
      onKeyDown,
      // A link's own drag (to another tab) would take the pointer first.
      onDragStart: (e: React.DragEvent) => e.preventDefault(),
    },
    /** Says where a row went, to a screen reader. */
    status: (
      <span role="status" className="sr-only">
        {said}
      </span>
    ),
  };
}
