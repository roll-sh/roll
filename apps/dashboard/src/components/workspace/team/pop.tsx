import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { unlessHeld } from "@/lib/held-key";

const inside = "a[href], button:not(:disabled), input:not(:disabled), textarea:not(:disabled), [tabindex='0']";

/** Floats at what opened it, or in the middle; on a phone it stands on the bottom edge. Escape or a press outside puts it away. */
export function Pop({ from, wide, label, close, children }: { from?: HTMLElement; wide: number; label: string; close: (by: "escape" | "outside") => void; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const [style, setStyle] = useState<CSSProperties>({ opacity: 0 });
  useLayoutEffect(() => {
    const el = box.current!;
    const put = () => {
      const at = from?.isConnected ? from.getBoundingClientRect() : null;
      if (!at || innerWidth < 640) return setStyle({});
      setStyle({ left: Math.max(12, Math.min(at.left < innerWidth / 2 ? at.left : at.right - el.offsetWidth, innerWidth - el.offsetWidth - 12)), top: at.bottom + 7, maxHeight: innerHeight - at.bottom - 19 });
    };
    put();
    const sized = new ResizeObserver(put);
    sized.observe(el);
    window.addEventListener("resize", put);
    return () => {
      sized.disconnect();
      window.removeEventListener("resize", put);
    };
  }, [from]);
  useEffect(() => {
    const el = box.current!;
    const back = document.activeElement;
    if (!el.contains(back)) el.focus({ preventScroll: true });
    return () => {
      const to = from?.isConnected ? from : back;
      if (to instanceof HTMLElement && to.isConnected) to.focus({ preventScroll: true });
    };
  }, [from]);
  /** In something else that's open over this, or in a notice's Undo. */
  const theirs = (at: Element | null) => !box.current?.contains(at) && !!at?.closest("[role=dialog], [role=alertdialog], [role=menu], [role=listbox], [aria-live]");
  const shut = useRef(close);
  shut.current = close;
  useEffect(() => {
    const press = (e: KeyboardEvent) => {
      const el = box.current;
      const at = document.activeElement;
      if (!el || theirs(at)) return;
      if (e.key === "Escape") {
        e.stopPropagation();
        return shut.current("escape");
      }
      if (e.key !== "Tab") return;
      const all = [...el.querySelectorAll<HTMLElement>(inside)].filter((one) => one.getClientRects().length);
      if (!all.length || (at !== (e.shiftKey ? all[0] : all.at(-1)) && at !== el && el.contains(at))) return;
      e.preventDefault();
      (e.shiftKey ? all.at(-1) : all[0])!.focus();
    };
    // What closes as this opens (⌘K) gives the focus back to the page after this took it.
    let last: HTMLElement | null = null;
    const moved = ({ target }: FocusEvent) => {
      // It's on its way out: the focus is the page's again.
      if (!(target instanceof HTMLElement) || !box.current) return;
      if (box.current.contains(target)) last = target;
      else if (!theirs(target)) (last?.isConnected ? last : box.current).focus({ preventScroll: true });
    };
    if (document.activeElement instanceof HTMLElement && box.current!.contains(document.activeElement)) last = document.activeElement;
    window.addEventListener("keydown", press, true);
    document.addEventListener("focusin", moved);
    return () => {
      window.removeEventListener("keydown", press, true);
      document.removeEventListener("focusin", moved);
    };
  }, []);
  return createPortal(
    <div className="tw-over">
      <div className="tw-back" onPointerDown={() => close("outside")} />
      <div
        ref={box}
        role="dialog"
        aria-modal
        aria-label={label}
        tabIndex={-1}
        data-at={from ? "" : undefined}
        className="tw-pop pop"
        // The key that opened a question says yes to none of them; in a field it goes on writing.
        onKeyDown={unlessHeld}
        style={{ width: wide, ...style }}
      >
        {children}
      </div>
    </div>,
    document.body,
  );
}
