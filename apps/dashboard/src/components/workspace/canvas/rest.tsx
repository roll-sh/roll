import { useEffect, useRef } from "react";
import { Face } from "../../resource/face";
import type { Linked } from "./card";

/** Whose names had no room on a card, and where their number stands on the screen. */
export type RestAt = { key: string; title: string; all: readonly Linked[]; at: DOMRect };

/** The names behind a card's "+2", each a way to its card, for as long as the pointer is on either. */
export function Rest({ on, stay, leave, close, go }: { on: RestAt; stay: () => void; leave: () => void; close: () => void; go: (key: string) => void }) {
  const panel = useRef<HTMLDivElement>(null);
  const done = useRef(close);
  done.current = close;
  useEffect(() => {
    const away = (e: Event) => !panel.current?.contains(e.target as Node) && done.current();
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      done.current();
    };
    window.addEventListener("pointerdown", away, true);
    window.addEventListener("wheel", away, { capture: true, passive: true });
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("pointerdown", away, true);
      window.removeEventListener("wheel", away, true);
      window.removeEventListener("keydown", key, true);
    };
  }, []);
  return (
    <div
      className="pc-rest pop"
      role="group"
      aria-label={on.title}
      onMouseEnter={stay}
      onMouseLeave={leave}
      ref={(el) => {
        panel.current = el;
        if (!el || el.style.left) return;
        const box = el.parentElement!.getBoundingClientRect();
        const under = on.at.bottom - box.top + 6;
        el.style.left = Math.max(12, Math.min(box.width - el.offsetWidth - 12, on.at.left - box.left - 10)) + "px";
        el.style.top = (under + el.offsetHeight > box.height - 12 ? Math.max(12, on.at.top - box.top - 6 - el.offsetHeight) : under) + "px";
      }}
    >
      {on.all.map((o) => (
        <button key={o.key} type="button" onClick={() => go(o.key)}>
          <Face kind={o.kind} logo={o.logo} size={16} />
          <span>{o.name}</span>
        </button>
      ))}
    </div>
  );
}
