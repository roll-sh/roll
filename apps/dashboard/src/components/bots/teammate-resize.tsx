import { useLayoutEffect, useRef, useState, type PointerEvent } from "react";
import { DEFAULT_PANEL_WIDTH } from "@/lib/bots-panel";

const KEY = "roll.teammate.width";
const MIN = 380;
// Keep room for the dashboard's sidebar and at least 500 px of the page when docked.
const maximum = () => typeof window === "undefined" ? 960 : Math.min(960, Math.max(640, window.innerWidth - 752));
function preference() {
  try {
    const n = Number(localStorage.getItem(KEY));
    if (Number.isFinite(n) && n >= MIN) return n;
  } catch {
    // Storage is optional.
  }
  return DEFAULT_PANEL_WIDTH;
}

/** Drive the sheet and both shells together without re-rendering the page or chat on each move. */
export function TeammateResize() {
  const [preferred, setPreferred] = useState(preference);
  const [max, setMax] = useState(maximum);
  const [preview, setPreview] = useState<number | null>(null);
  const width = Math.min(max, preview ?? preferred);
  const drag = useRef<{ id: number; x: number; width: number; last: number } | null>(null);
  const dragging = preview !== null;

  useLayoutEffect(() => {
    const resize = () => setMax(maximum());
    window.addEventListener("resize", resize);
    return () => {
      window.removeEventListener("resize", resize);
      document.documentElement.style.removeProperty("--teammate-width");
      document.documentElement.style.removeProperty("--teammate-slide");
    };
  }, []);
  useLayoutEffect(() => {
    const style = document.documentElement.style;
    style.setProperty("--teammate-width", `${width}px`);
    if (dragging) style.setProperty("--teammate-slide", "0ms");
    else style.removeProperty("--teammate-slide");
  }, [width, dragging]);

  const clamp = (n: number) => Math.max(MIN, Math.min(max, Math.round(n)));
  function save(n: number) {
    const next = clamp(n);
    setPreferred(next);
    try {
      localStorage.setItem(KEY, String(next));
    } catch {
      // The panel still works without storage.
    }
  }
  function finish(e: PointerEvent) {
    const from = drag.current;
    if (from?.id !== e.pointerId) return;
    drag.current = null;
    setPreview(null);
    // A click on a narrow screen shouldn't replace a wider saved preference.
    if (e.type === "pointerup" && from.last !== from.width) save(from.last);
  }

  return (
    <div
      role="separator"
      tabIndex={0}
      aria-label="Resize teammate panel"
      aria-orientation="vertical"
      aria-valuemin={MIN}
      aria-valuemax={max}
      aria-valuenow={width}
      aria-valuetext={`${width} pixels`}
      title="Drag or use the arrow keys to resize. Double-click to reset."
      onPointerDown={(e) => {
        if (e.button !== 0 || drag.current) return;
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        drag.current = { id: e.pointerId, x: e.clientX, width, last: width };
        setPreview(width);
      }}
      onPointerMove={(e) => {
        const from = drag.current;
        if (from?.id !== e.pointerId) return;
        from.last = clamp(from.width + from.x - e.clientX);
        setPreview(from.last);
      }}
      onPointerUp={finish}
      onPointerCancel={finish}
      onLostPointerCapture={finish}
      onDoubleClick={() => save(DEFAULT_PANEL_WIDTH)}
      onKeyDown={(e) => {
        if (e.key === "ArrowLeft") save(width + 16);
        else if (e.key === "ArrowRight") save(width - 16);
        else if (e.key === "Home") save(MIN);
        else if (e.key === "End") save(max);
        else if (e.key === "Enter") save(DEFAULT_PANEL_WIDTH);
        else return;
        e.preventDefault();
      }}
      className="group absolute inset-y-0 left-0 z-40 hidden w-3 cursor-col-resize touch-none items-center justify-center outline-none select-none md:flex"
    >
      <span aria-hidden className={`w-[3px] rounded-full transition-colors duration-150 group-hover:bg-accent group-focus-visible:bg-accent motion-reduce:transition-none ${dragging ? "h-16 bg-accent" : "h-10 bg-muted/50"}`} />
    </div>
  );
}
