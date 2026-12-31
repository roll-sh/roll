import { useEffect, useReducer, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from "react";
import { Day, faces } from "./day";
import { Stage, type StageRefs } from "./stage";
import { Written } from "./written";
import "./tasks-day.css";

const never = () => () => {};
const zoneHere = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "Europe/Budapest";
/** The visitor's time zone, and Budapest until the browser says. */
const useZone = () => useSyncExternalStore(never, zoneHere, () => "Europe/Budapest");

/** The site's header: clear and white over the day, which is dark in both themes, and the page's own after it (tasks-day.css). */
export function DayHeader({ of, children }: { of: RefObject<HTMLDivElement | null>; children: ReactNode }) {
  return (
    <div ref={of} data-over="night" className="td-header">
      {children}
    </div>
  );
}

/**
 * The tasks page: one day on a small planet, from midnight to midnight, which goes by as the page
 * scrolls. Everything roll tasks does happens at its hour, and the visitor puts their own in
 * (docs/marketing.md, "The tasks page").
 */
export function TasksDay({ header }: { header?: RefObject<HTMLDivElement | null> }) {
  const refs: StageRefs = {
    day: useRef(null), stage: useRef(null), sky: useRef(null), world: useRef(null), say: useRef(null), over: useRef(null),
    hits: useRef(null), disc: useRef(null), ground: useRef(null), clock: useRef(null), heard: useRef(null),
  };
  const kept = useRef(refs);
  const [day, setDay] = useState<Day | null>(null);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const zone = useZone();

  useEffect(() => {
    const r = kept.current;
    const bar = header?.current;
    /** What's under the header. */
    const under = () => {
      if (!bar) return;
      const over = r.stage.current!.getBoundingClientRect().bottom > 32 ? "night" : "page";
      if (bar.dataset.over === over) return;
      bar.dataset.over = over;
      inked();
    };
    // The roll marks in the header draw their colour, and look at it again when the document's style
    // changes: once as it turns, and once more when their link has faded to it.
    let turns = 0;
    const inked = () => document.documentElement.style.setProperty("--td-turns", String(++turns));
    bar?.addEventListener("transitionend", inked);
    const d = new Day(
      {
        day: r.day.current!, stage: r.stage.current!, sky: r.sky.current!, world: r.world.current!, say: r.say.current!, over: r.over.current!,
        hits: r.hits.current!, disc: r.disc.current!, ground: r.ground.current!, clock: r.clock.current!, heard: r.heard.current!,
      },
      redraw,
    );
    let live = true;
    // The words are measured in their own face.
    void faces().then(() => {
      if (!live) return;
      d.start();
      setDay(d);
    });
    window.addEventListener("scroll", under, { passive: true });
    under();
    return () => {
      live = false;
      d.stop();
      window.removeEventListener("scroll", under);
      bar?.removeEventListener("transitionend", inked);
      document.documentElement.style.removeProperty("--td-turns");
    };
  }, [header]);

  return (
    <div className="tasks-day">
      <Stage refs={refs} day={day} zone={zone} />
      <Written day={day} zone={zone} />
    </div>
  );
}
