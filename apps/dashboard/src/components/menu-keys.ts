import { useEffect, type KeyboardEvent, type RefObject } from "react";

// A menu's keyboard, its own module: the public header's account menu is on every page's first
// load, and components/ui.tsx (icons, `DotField`, the clipboard) shouldn't come with it.

/**
 * A menu's or popover's dismissal: a press outside `root`, or Escape, closes it. Escape also gives
 * the keyboard back to `trigger` when it was inside: a closed panel is unmounted or inert, and focus
 * would fall to the page.
 */
export function useDismiss(open: boolean, close: () => void, root: RefObject<HTMLElement | null>, trigger?: RefObject<HTMLElement | null>) {
  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => root.current && !root.current.contains(e.target as Node) && close();
    const esc = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const inside = !!root.current?.contains(document.activeElement);
      close();
      if (inside) trigger?.current?.focus();
    };
    document.addEventListener("pointerdown", away);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("pointerdown", away);
      document.removeEventListener("keydown", esc);
    };
  }, [open, close, root, trigger]);
}

/**
 * Arrow keys walk the controls inside the element the handler is on (a menu with its trigger, a
 * command menu's search and options): down to the next, up to the previous, holding at the ends.
 * Anything in a closed (inert) panel is skipped.
 */
export function walkArrows(e: KeyboardEvent<HTMLElement>) {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const stops = [...e.currentTarget.querySelectorAll<HTMLElement>("input, button:not(:disabled), a[href]")].filter((el) => !el.closest("[inert]"));
  const at = stops.indexOf(document.activeElement as HTMLElement);
  if (at < 0) return;
  e.preventDefault();
  stops[Math.min(stops.length - 1, Math.max(0, at + (e.key === "ArrowDown" ? 1 : -1)))]?.focus();
}

/**
 * A radio group's keys (WAI-ARIA's): the arrows choose the next or previous choice (wrapping) and
 * move focus to it; with `tabIndex` 0 on the chosen one and -1 on the rest, Tab stops once.
 */
export function radioArrows<T>(e: { key: string; preventDefault: () => void; currentTarget: Element }, values: readonly T[], current: T, pick: (v: T) => void) {
  const step = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
  if (!step || !values.length) return;
  e.preventDefault();
  const group = e.currentTarget;
  const at = Math.max(0, values.indexOf(current));
  pick(values[(at + step + values.length) % values.length]);
  requestAnimationFrame(() => group.querySelector<HTMLElement>('[role="radio"][aria-checked="true"]')?.focus());
}
