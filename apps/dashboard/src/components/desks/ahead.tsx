import { useEffect, useRef, useState } from "react";
import { savesData } from "@/lib/early";
import { isComing, pagePanel, stillOf, takeStill } from "@/lib/desk-stills";
import { deskMotion, HOME, pageFor } from "@/lib/desk-switch";
import { contextOf, DeskOf, NEW, useDesks, type Desk } from "@/lib/desks";
import { ScopeOf } from "@/lib/org-scope";
import { onDemand } from "../on-demand";
import { Pictured } from "../shell-context";

const Home = onDemand(() => import("../workspace/home").then((m) => m.Home));

/** The open page comes first: looked at this often until it has all it shows. */
const REST_MS = 300;
/** Nothing came or went in it for this long: it's all there. */
const QUIET_MS = 200;
/** What's still missing by then comes when it's opened. */
const MOST_MS = 6000;
/** The desks beside the open one, nearest first: further ones are drawn once somebody is closer. */
const NEAR = 4;

/**
 * Draws the desks nobody opened yet in this tab, one at a time and out of sight while nothing else
 * happens, for the picture a swipe brings in (`lib/desk-stills.ts`): the first swipe to a desk then shows
 * its page and not its icon, and what that page reads is here already. Only a desk that opens on Home; a
 * project's canvas has keys and listeners of its own, so there's never a second one.
 */
export function DrawAhead() {
  const s = useDesks();
  const [now, setNow] = useState<string | null>(null);
  const [turn, next] = useState(0);
  const at = s.desks.findIndex((d) => d.id === s.current);
  const todo = s.desks
    .map((d, i) => ({ d, off: Math.abs(i - at) }))
    .sort((a, b) => a.off - b.off)
    .slice(0, NEAR + 1)
    .find(({ d }) => d.id !== s.current && !stillOf(d.id) && pageFor(d.id) === HOME)?.d;
  const id = s.current === NEW ? undefined : todo?.id;
  useEffect(() => {
    if (!id || now || savesData()) return;
    let idle = 0;
    const start = () => (deskMotion.get() || document.hidden || (turn < 4 && isComing(pagePanel())) ? next((n) => n + 1) : setNow(id));
    const t = setTimeout(() => {
      if ("requestIdleCallback" in window) idle = requestIdleCallback(start, { timeout: 300 });
      else start();
    }, REST_MS);
    return () => {
      clearTimeout(t);
      if (idle) cancelIdleCallback(idle);
    };
  }, [id, now, turn]);
  const desk = now && now !== s.current ? s.desks.find((d) => d.id === now) : undefined;
  useEffect(() => {
    if (now && !desk) setNow(null);
  }, [now, desk]);
  return desk ? <Drawn key={desk.id} desk={desk} done={() => (setNow(null), next(0))} /> : null;
}

function Drawn({ desk, done }: { desk: Desk; done: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [width] = useState(() => pagePanel()?.offsetWidth);
  /** Drawn once more after everything was read: as whoever opens it then finds it, without what only stood there on the way. */
  const [again, setAgain] = useState(0);
  const end = useRef(done);
  end.current = done;
  useEffect(() => {
    const el = box.current!;
    const from = performance.now();
    let last = from;
    /** Something was still read in this one. */
    let read = isComing(el);
    const seen = new MutationObserver(() => {
      last = performance.now();
      read ||= isComing(el);
    });
    seen.observe(el, { childList: true, subtree: true });
    const page = () => el.querySelector<HTMLElement>("[data-pictured]") ?? undefined;
    const take = () => {
      if (page() && !stillOf(desk.id)) takeStill(desk.id, page());
      end.current();
    };
    const t = setInterval(() => {
      const now = performance.now();
      const ready = page() && now - last > QUIET_MS && !isComing(el);
      if (!ready && now - from < MOST_MS) return;
      clearInterval(t);
      if (again && (!read || again > 2)) take();
      else setAgain(again + 1);
    }, 50);
    // On their way there already: what's there of it is more than its icon.
    const off = deskMotion.subscribe(() => {
      const m = deskMotion.get();
      if (m && (m.from === desk.id || m.to === desk.id) && page()?.querySelector("h1")?.textContent) take();
    });
    return () => {
      clearInterval(t);
      off();
      seen.disconnect();
    };
  }, [desk.id, again]);
  return (
    <div ref={box} inert aria-hidden data-agents className="pointer-events-none invisible fixed top-0 left-0 -z-10 flex h-svh flex-col overflow-hidden md:py-2 print:hidden" style={{ width }}>
      <Pictured.Provider value={HOME}>
        <DeskOf.Provider value={desk.id}>
          <ScopeOf.Provider value={contextOf(desk)}>
            <Home key={again} />
          </ScopeOf.Provider>
        </DeskOf.Provider>
      </Pictured.Provider>
    </div>
  );
}
