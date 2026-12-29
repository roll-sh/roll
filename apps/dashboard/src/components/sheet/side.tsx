import { PanelLeftClose, PanelLeftOpen } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { setSlim, slimNow, useSlim } from "@/lib/sheet-state";
import "./sheet.css";

/** A menu of the sidebar is open: the sidebar stays open under it. */
const menuOpen = (el: HTMLElement) => !!el.querySelector('[aria-expanded="true"]:not([data-grip])');

/** The pointer has come to rest on the strip: a hand passing over it to the window's edge opens nothing. */
const REST = 100;
const AT_MOST = 300;

/**
 * The sidebar beside a public page, slim unless it was kept open (the dashboard has its own, always whole). Slim is the same sidebar showing only its icons:
 * under the pointer the page beside it, a sheet on top, slides over and the names under it come out.
 * No icon moves, and the page isn't laid out again.
 */
export function Side({ children }: { children: ReactNode }) {
  const slim = useSlim();
  const [open, setOpen] = useState(false);
  const el = useRef<HTMLElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const came = useRef(0);
  /** Something in it was pressed: it's out of the way until the pointer comes again. */
  const spent = useRef(false);
  useEffect(() => () => clearTimeout(timer.current), []);
  /** Whether it moves to where it's going, or is just there: a page that's loading, and a change that shows nothing new. */
  const [still, setStill] = useState(1);
  const moves = still === 0;
  // Each time it's held still is a number of its own: held again just as the last one ends, it's let go again too.
  const holds = useRef(1);
  useEffect(() => {
    if (!still) return;
    // Two frames: the first draws it where it is now.
    let frame = requestAnimationFrame(() => (frame = requestAnimationFrame(() => setStill(0))));
    return () => cancelAnimationFrame(frame);
  }, [still]);
  /** It folds the way it closes: the page takes its full width under the names at once, then slides over them. */
  const [folding, setFolding] = useState(false);
  useEffect(() => {
    if (!folding || !moves) return;
    setFolding(false);
    setOpen(false);
  }, [folding, moves]);
  const toggle = useCallback(() => {
    clearTimeout(timer.current);
    spent.current = true;
    const fold = !slimNow();
    // Opened already, it's kept as it stands.
    if (fold || el.current?.hasAttribute("data-open")) setStill(++holds.current);
    setFolding(fold);
    setOpen(fold);
    setSlim(fold);
  }, []);

  const show = () => {
    clearTimeout(timer.current);
    setOpen(true);
  };
  const hide = useCallback((after: number) => {
    clearTimeout(timer.current);
    const go = () => {
      if (el.current && menuOpen(el.current)) timer.current = setTimeout(go, 250);
      else setOpen(false);
    };
    timer.current = setTimeout(go, after);
  }, []);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape" && el.current?.hasAttribute("data-open") && !menuOpen(el.current)) {
        e.preventDefault();
        setOpen(false);
      }
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey || e.defaultPrevented || e.key.toLowerCase() !== "b" || document.documentElement.dataset.desktop) return;
      if ((e.target as HTMLElement | null)?.closest?.(".xterm, [contenteditable=true]")) return;
      e.preventDefault();
      toggle();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [toggle]);

  const mouse = (e: React.PointerEvent) => e.pointerType === "mouse" && slim;
  return (
    <aside
      ref={el}
      data-shell-sidebar
      data-slim={slim || undefined}
      data-open={(slim && open) || undefined}
      data-still={!moves || undefined}
      className="sheet-side print:hidden"
      onPointerEnter={(e) => {
        if (!mouse(e)) return;
        came.current = e.timeStamp;
        spent.current = false;
        clearTimeout(timer.current);
        if (!open) timer.current = setTimeout(show, REST);
      }}
      onPointerMove={(e) => {
        if (!mouse(e) || open || spent.current) return;
        if (e.timeStamp - came.current > AT_MOST) return show();
        clearTimeout(timer.current);
        timer.current = setTimeout(show, REST);
      }}
      onPointerLeave={(e) => mouse(e) && hide(160)}
      onClickCapture={(e) => {
        if (!slim || e.metaKey || e.ctrlKey || !(e.target as Element).closest("a[href]")) return;
        clearTimeout(timer.current);
        spent.current = true;
        setOpen(false);
      }}
      onFocus={(e) => slim && e.target.matches(":focus-visible") && show()}
      onBlur={(e) => slim && !e.currentTarget.contains(e.relatedTarget) && hide(0)}
    >
      <div className="sheet-whole">{children}</div>
      <button
        type="button"
        className="sheet-pin"
        onClick={toggle}
        aria-label={slim ? "Keep the sidebar open" : "Fold the sidebar"}
        title={slim ? "Keep it open (⌘B)" : "Fold it (⌘B)"}
      >
        {slim ? <PanelLeftOpen className="size-4" /> : <PanelLeftClose className="size-4" />}
      </button>
    </aside>
  );
}
