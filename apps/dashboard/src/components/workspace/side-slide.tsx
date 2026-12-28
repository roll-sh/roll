import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";

/** An icon in the width of a bot's face, so every name in the sidebar starts on one line. */
export const Slot = ({ children }: { children: ReactNode }) => <span className="grid w-[26px] shrink-0 place-items-center">{children}</span>;
export const navRow = (active: boolean) =>
  `flex h-8 items-center gap-2.5 rounded-lg px-2 text-[13px] transition-colors ${active ? "bg-fg/[0.06] text-fg" : "text-muted hover:bg-fg/[0.03] hover:text-fg"}`;

/** How far each was scrolled: every page draws a sidebar of its own, and the next one starts where this one was. */
const scrolled = new Map<string, number>();

/**
 * All of a sidebar's middle, scrolling as one: the way back, the places and the lists under them. It
 * fades out over its last 20 px, which its padding clears at the end, and at the top once it has moved.
 * `keep` names what stands in it, for the next page's.
 */
export function SideScroll({ keep, children }: { keep: string; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    box.current!.scrollTop = scrolled.get(keep) ?? 0;
  }, [keep]);
  return (
    <div
      ref={box}
      data-scroll
      onScroll={({ currentTarget: el }) => {
        scrolled.set(keep, el.scrollTop);
        el.toggleAttribute("data-scrolled", el.scrollTop > 0);
      }}
      className="side-scroll -mx-2.5 min-h-0 flex-1 overflow-y-auto px-2.5 pb-5"
    >
      {children}
    </div>
  );
}

/**
 * What the sidebar showed last, whichever page's it was. Each page draws a sidebar of its own, so one
 * that opens something starts from what stood there before it and slides from that.
 */
let last: ReactNode;

/** Whether what's inside stands there, and what it is: it stays while it slides away. */
function useSlide(inside: ReactNode) {
  const [was] = useState(last);
  const [drawn, setDrawn] = useState(was === undefined || !!was === !!inside);
  const held = useRef(was ?? null);
  if (inside) held.current = inside;
  useEffect(() => {
    last = inside;
  });
  useEffect(() => {
    if (drawn) return;
    // The frame it starts from is on the screen before it moves.
    let id = requestAnimationFrame(() => (id = requestAnimationFrame(() => setDrawn(true))));
    return () => cancelAnimationFrame(id);
  }, [drawn]);
  return { on: drawn ? !!inside : !!was, held: held.current };
}

const PANE = "absolute inset-0 flex flex-col px-2.5 transition-[translate,opacity] duration-200 ease-drawer motion-reduce:transition-none";

/** The sidebar's middle: everywhere there is to go, and in its place, once something is opened, that thing's own (side-places.tsx). */
export function Slide({ inside, children }: { inside: ReactNode; children: ReactNode }) {
  const { on, held } = useSlide(inside);
  return (
    <div className="relative -mx-2.5 min-h-0 flex-1 overflow-hidden" data-inside={on || undefined}>
      <div inert={on} className={`${PANE} ${on ? "-translate-x-full opacity-0" : ""}`}>
        {children}
      </div>
      <div inert={!on} className={`${PANE} ${on ? "" : "translate-x-full opacity-0"}`}>
        {held}
      </div>
    </div>
  );
}
