import { useEffect, useLayoutEffect, useRef, useState, type FocusEvent, type PointerEvent, type ReactNode, type RefObject } from "react";
import { createPortal } from "react-dom";

const EDGE = 8;

/** Where a floating box of `w`×`h` goes for `anchor`: above it (or under, with no room), kept on screen. */
function above(anchor: DOMRect, w: number, h: number) {
  const left = Math.max(EDGE, Math.min(window.innerWidth - w - EDGE, anchor.left + anchor.width / 2 - w / 2));
  const top = anchor.top - h - EDGE < EDGE ? anchor.bottom + EDGE : anchor.top - h - EDGE;
  return { left, top };
}

interface Tip {
  title: string;
  sub: string;
  anchor: DOMRect;
}

/**
 * One tooltip for everything inside it. An element says what its tip is with `data-tip` (the line
 * that matters) and `data-tip-sub` (the rest; a newline breaks it), and the tip follows the pointer
 * and the keyboard's focus from one to the next without closing in between. Text only. It's a
 * sighted extra: whatever it says is also the element's own label or text.
 */
export function Tips({ children, className }: { children: ReactNode; className?: string }) {
  const [tip, setTip] = useState<Tip | null>(null);
  const bubble = useRef<HTMLDivElement>(null);
  const open = tip !== null;

  const from = (e: PointerEvent | FocusEvent) => {
    const el = e.target instanceof Element ? e.target.closest<HTMLElement>("[data-tip]") : null;
    const title = el?.dataset.tip;
    setTip(el && title ? { title, sub: el.dataset.tipSub ?? "", anchor: el.getBoundingClientRect() } : null);
  };

  useLayoutEffect(() => {
    const b = bubble.current;
    if (!tip || !b) return;
    const { left, top } = above(tip.anchor, b.offsetWidth, b.offsetHeight);
    b.style.left = `${left}px`;
    b.style.top = `${top}px`;
  }, [tip]);

  // The page moving under a tip leaves it pointing at nothing.
  useEffect(() => {
    if (!open) return;
    const close = () => setTip(null);
    window.addEventListener("scroll", close, { passive: true, capture: true });
    return () => window.removeEventListener("scroll", close, { capture: true });
  }, [open]);

  return (
    <div className={className} onPointerOver={from} onPointerLeave={() => setTip(null)} onFocus={from} onBlur={() => setTip(null)}>
      {children}
      {tip &&
        createPortal(
          <div
            ref={bubble}
            role="tooltip"
            className="fade-in pointer-events-none fixed top-0 left-0 z-[70] pop max-w-[280px] rounded-lg px-2.5 py-1.5 text-[12px] leading-snug text-muted motion-reduce:animate-none"
          >
            <p className="font-medium text-fg">{tip.title}</p>
            {tip.sub && <p className="whitespace-pre-line">{tip.sub}</p>}
          </div>,
          document.body,
        )}
    </div>
  );
}

/** The attributes that give an element a tip inside `Tips`. */
export const tip = (title: string, sub = "") => ({ "data-tip": title, "data-tip-sub": sub || undefined });

const OPEN_AFTER = 220;
const CLOSE_AFTER = 160;

/**
 * A card that opens beside what it's about: after a short rest of the pointer on the trigger (or
 * the keyboard's focus), staying while the pointer is on either, and scaling out of the trigger's
 * corner. `card` is only rendered while it's open, so it can fetch what it shows. On touch there's
 * no hover: the trigger does what it does (a link goes where it goes). With `tap` the card is all
 * the trigger is for: the trigger is then a button, and pressing it opens and closes the card.
 */
export function HoverCard({
  children,
  card,
  width = 300,
  tap = false,
  className,
}: {
  children: ReactNode;
  card: () => ReactNode;
  width?: number;
  tap?: boolean;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const [shown, setShown] = useState(false);
  const trigger = useRef<HTMLElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const later = (to: boolean, ms: number) => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setOpen(to), ms);
  };
  useEffect(() => () => clearTimeout(timer.current), []);

  const place = () => {
    const t = trigger.current?.getBoundingClientRect();
    const b = box.current;
    if (!t || !b) return;
    const under = t.bottom + EDGE + b.offsetHeight <= window.innerHeight - EDGE || t.top - b.offsetHeight - EDGE < EDGE;
    b.style.left = `${Math.max(EDGE, Math.min(window.innerWidth - width - EDGE, t.left))}px`;
    b.style.top = `${under ? t.bottom + EDGE : t.top - b.offsetHeight - EDGE}px`;
    b.style.transformOrigin = under ? "top left" : "bottom left";
  };

  // Placed before it's seen, then let in on the next frame so it has something to grow from.
  useLayoutEffect(() => {
    if (!open) return setShown(false);
    place();
    const frame = requestAnimationFrame(() => setShown(true));
    return () => cancelAnimationFrame(frame);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    // What it shows may arrive after it opens: keep it where its size says.
    const grown = new ResizeObserver(place);
    if (box.current) grown.observe(box.current);
    const close = () => setOpen(false);
    const esc = (e: KeyboardEvent) => e.key === "Escape" && close();
    const away = (e: globalThis.PointerEvent) => {
      const at = e.target as Node;
      if (!trigger.current?.contains(at) && !box.current?.contains(at)) close();
    };
    window.addEventListener("scroll", close, { passive: true });
    document.addEventListener("keydown", esc);
    document.addEventListener("pointerdown", away);
    return () => {
      grown.disconnect();
      window.removeEventListener("scroll", close);
      document.removeEventListener("keydown", esc);
      document.removeEventListener("pointerdown", away);
    };
  }, [open]);

  // Only a pointer that moved onto it opens it: one standing still while the page shifts under it
  // (a button beside it leaving) gets the browser's synthetic events, which have no movement.
  const wants = useRef(false);
  const moved = (e: PointerEvent) => !(e.movementX === 0 && e.movementY === 0);
  const want = (e: PointerEvent) => {
    if (e.pointerType === "touch" || wants.current || !moved(e)) return;
    wants.current = true;
    later(true, OPEN_AFTER);
  };
  const hover = {
    className,
    onPointerEnter: want,
    onPointerMove: want,
    onPointerLeave: (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
      wants.current = false;
      later(false, CLOSE_AFTER);
    },
    onBlur: (e: FocusEvent) => !box.current?.contains(e.relatedTarget as Node | null) && later(false, CLOSE_AFTER),
  };
  return (
    <>
      {tap ? (
        <button ref={trigger as RefObject<HTMLButtonElement | null>} type="button" aria-expanded={open} onClick={() => later(!open, 0)} {...hover}>
          {children}
        </button>
      ) : (
        <span ref={trigger} onFocus={() => later(true, 0)} {...hover}>
          {children}
        </span>
      )}
      {open &&
        createPortal(
          <div
            ref={box}
            style={{ width }}
            onPointerEnter={() => clearTimeout(timer.current)}
            onPointerLeave={(e) => e.pointerType !== "touch" && later(false, CLOSE_AFTER)}
            className={`fixed top-0 left-0 z-[60] pop max-w-[calc(100vw-16px)] rounded-xl p-4 text-[13px] transition-[opacity,scale] duration-150 ease-out-soft motion-reduce:transition-none ${
              shown ? "opacity-100" : "scale-[0.97] opacity-0"
            }`}
          >
            {card()}
          </div>,
          document.body,
        )}
    </>
  );
}
