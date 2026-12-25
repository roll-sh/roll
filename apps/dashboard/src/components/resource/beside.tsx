import { useEffect, useRef, useState, type ReactNode } from "react";
import { X } from "lucide-react";
import { onceFree, rescueTarget } from "@/components/agents/focus-rescue";
import { lastInputWasKeyboard } from "@/lib/input-modality";
import { keyTaken } from "@/lib/opened";
import { losesOnce } from "./once";

/**
 * A column next to what's on screen, which gets narrower for it and lays itself out again: one row of a
 * table, a problem, a note. Escape closes it before it closes the page. On a phone it has the whole place.
 */
export function Beside({ title, label, actions, close, children }: { title: ReactNode; /** What it's called, when `title` isn't text. */ label?: string; /** Before its close button. */ actions?: ReactNode; close: () => void; children: ReactNode }) {
  const latest = useRef(close);
  latest.current = close;
  const here = useRef<HTMLElement>(null);
  /** What opened it, which has the keyboard again when this is closed from inside. */
  const [by] = useState(() => (typeof document === "undefined" ? null : (document.activeElement as HTMLElement | null)));
  useEffect(() => {
    const room = here.current!.parentElement!;
    return () =>
      onceFree(() => {
        // It can be gone with what was done in here, as a row that's deleted: then the place goes on with the keyboard.
        const to = by?.isConnected ? by : lastInputWasKeyboard() ? rescueTarget(room, room.lastChild, null, room) : null;
        to?.focus({ preventScroll: true });
      });
  }, [by]);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // A field that had no use for it is left first, with what was typed.
      const field = !e.defaultPrevented && e.target instanceof Element && e.target.closest(".rp-beside :is(input, textarea)");
      if (field && here.current!.contains(field)) return e.preventDefault(), here.current!.focus({ preventScroll: true });
      if (keyTaken(e)) return;
      e.preventDefault();
      if (!losesOnce(e, here.current)) latest.current();
    };
    // Before the page's own Escape, after whatever is open in it.
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);
  return (
    <aside ref={here} tabIndex={-1} data-panel className="rp-beside" aria-label={label ?? (typeof title === "string" ? title : undefined)}>
      <header>
        <strong>{title}</strong>
        {actions}
        <button type="button" className="rp-place rp-more" aria-label="Close" title="Close (Esc)" onClick={close}>
          <X />
        </button>
      </header>
      <div>{children}</div>
    </aside>
  );
}
