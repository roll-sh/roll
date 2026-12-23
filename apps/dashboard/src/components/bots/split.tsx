import { useEffect, useRef, useState, type ReactNode } from "react";

/** From here the page has room for a chat and a canvas beside it; narrower, it's the chat alone. */
const ROOMY = "(min-width: 1160px)";
const KEY = "roll.bot.chat-width";
const MIN = 380;
const DEFAULT = 500;
/** What the other side keeps at least. */
const REST = 380;

export function useRoomy(): boolean {
  const [roomy, setRoomy] = useState(false);
  useEffect(() => {
    const m = window.matchMedia(ROOMY);
    const on = () => setRoomy(m.matches);
    on();
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return roomy;
}

/** Two sides with a line between them that drags (or ←/→ on it; a double click resets it). The left one's width is kept in this browser. */
export function Split({ left, right, label }: { left: ReactNode; right: ReactNode; label: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(DEFAULT);
  useEffect(() => {
    try {
      const n = Number(localStorage.getItem(KEY));
      if (n >= MIN) setWidth(n);
    } catch {}
  }, []);
  const to = (n: number) => {
    const next = Math.round(Math.max(MIN, Math.min((box.current?.clientWidth ?? 1200) - REST, n)));
    setWidth(next);
    try {
      localStorage.setItem(KEY, String(next));
    } catch {}
  };
  return (
    <div ref={box} className="flex min-h-0 flex-1">
      <div className="flex min-w-0 shrink-0 flex-col" style={{ width, maxWidth: `calc(100% - ${REST}px)` }}>
        {left}
      </div>
      <div
        role="separator"
        tabIndex={0}
        aria-label={label}
        aria-orientation="vertical"
        aria-valuemin={MIN}
        aria-valuenow={width}
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.preventDefault();
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={(e) => {
          if (e.currentTarget.hasPointerCapture(e.pointerId)) to(e.clientX - box.current!.getBoundingClientRect().left);
        }}
        onDoubleClick={() => to(DEFAULT)}
        onKeyDown={(e) => {
          if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
          e.preventDefault();
          to(width + (e.key === "ArrowRight" ? 16 : -16));
        }}
        className="group relative z-10 w-px shrink-0 cursor-col-resize touch-none bg-line-2 outline-none before:absolute before:inset-y-0 before:-left-1.5 before:w-3"
      >
        <span aria-hidden className="absolute inset-y-0 -left-px w-[3px] bg-accent opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-visible:opacity-100 motion-reduce:transition-none" />
      </div>
      <div className="relative min-w-0 flex-1 overflow-hidden bg-canvas">{right}</div>
    </div>
  );
}
