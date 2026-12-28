import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { createPortal } from "react-dom";

/**
 * A sidebar row's hover card: open 300 ms after the pointer comes to the row (or at once when a
 * keyboard focuses it), shut 150 ms after it leaves both the row and the card, and at once when the
 * row is pressed (opened, or dragged). Not on touch.
 */
export function useSideCard(anchor: RefObject<HTMLElement | null>) {
  const [open, setOpen] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  const later = (v: boolean, ms: number) => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setOpen(v), ms);
  };
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const coarse = () => typeof matchMedia !== "undefined" && matchMedia("(pointer: coarse)").matches;
  return {
    open,
    trigger: {
      onPointerEnter: (e: React.PointerEvent) => e.pointerType === "mouse" && !coarse() && later(true, 300),
      onPointerLeave: () => later(false, 150),
      onPointerDown: () => later(false, 0),
      onFocus: () => anchor.current?.matches(":focus-visible") && later(true, 0),
      onBlur: () => later(false, 150),
      onClick: () => later(false, 0),
      onKeyDown: (e: React.KeyboardEvent) => e.key === "Escape" && setOpen(false),
    },
    surface: { onPointerEnter: () => window.clearTimeout(timer.current), onPointerLeave: () => later(false, 150) },
  };
}

/** The card itself (`pop`), beside the whole sidebar: next to a row it would cover the other rows. */
export function SideCard({ label, anchor, children, ...surface }: { label: string; anchor: HTMLElement; children: ReactNode; onPointerEnter: () => void; onPointerLeave: () => void }) {
  const at = anchor.getBoundingClientRect();
  const right = (anchor.closest("aside") ?? anchor).getBoundingClientRect().right;
  const top = Math.max(8, Math.min(at.top - 6, window.innerHeight - 240));
  // The slim sidebar is itself a card under the pointer: no second one beside it.
  if (anchor.closest("[data-slim]")) return null;
  return createPortal(
    <div
      data-agents
      role="dialog"
      aria-label={label}
      {...surface}
      className="pop pop-in fixed z-[70] w-[280px] rounded-xl p-3 text-[12.5px] text-fg"
      style={{ left: right + 4, top, transformOrigin: "left top", ["--pop-from" as string]: "0px" }}
    >
      {children}
    </div>,
    document.body,
  );
}
