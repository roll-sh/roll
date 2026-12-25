import { Fragment, useEffect, useRef, type ReactNode } from "react";
import { Ranges } from "../chart";
import { PlaceTools } from "../named";
import { Outline } from "../outline";
import { Heard, Say } from "../states";
import type { Desk } from "./desk";
import { windowOf } from "./figures";
import { Goal } from "./figures-goal";
import { Instances } from "./figures-instances";
import { Disk, Own, OwnOff } from "./figures-own";
import { Profiles } from "./figures-profiles";
import { useAllFigures, WEEK, type SubjectId } from "./figures-read";
import { Routes } from "./figures-routes";
import { Blocked, BlockedOff, Speed, SpeedOff } from "./figures-speed";
import { OverTime } from "./figures-time";
import { Visitors } from "./figures-visitors";
import { Environments } from "./parts";
import "./figures.css";

/** How long the numbers that aren't about a range go back. */
const FIXED: Partial<Record<SubjectId, string>> = { routes: "The last hour", instances: "The last hour", disk: "The last week" };

/**
 * Where somebody digs. Every question about the app has its answer beside its name, and the one that's
 * picked is told in full: a sentence first, then what it's from.
 */
export function Numbers({ desk }: { desk: Desk }) {
  const { app, go } = desk;
  const figures = useAllFigures(desk);
  const { open, subjects, range, short, at } = figures;
  const env = app.env.value;
  const fixed = open === "goal" ? `The last ${windowOf(figures.goal.value?.slo ?? figures.run?.slo)}` : open && FIXED[open];
  const list = useRef<HTMLElement>(null);
  const been = useRef(false);
  // On a phone the list is a strip that scrolls: what's open is brought into it.
  useEffect(() => {
    const strip = list.current;
    const row = strip?.querySelector<HTMLElement>("[aria-current]");
    if (!strip || !row || strip.scrollWidth <= strip.clientWidth) return;
    const still = !been.current || matchMedia("(prefers-reduced-motion: reduce)").matches;
    strip.scrollTo({ left: row.offsetLeft - (strip.clientWidth - row.offsetWidth) / 2, behavior: still ? "instant" : "smooth" });
    been.current = true;
  }, [open, subjects.length, !env?.active]);
  const pick = (id: SubjectId) => id !== open && go({ show: id === subjects[0].id ? null : id, item: null, sort: null, metric: null });
  return (
    <div className="ap-page an-page">
      <PlaceTools of={<Environments desk={desk} />}>
        {at && open && (fixed ? <p className="an-fixed">{fixed}</p> : <Ranges range={open === "time" ? range : short} to={open === "time" ? figures.to : undefined} most={open === "time" ? "90d" : WEEK} since={open === "time" ? (env?.created_at ?? 0) / 1000 : undefined} pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === "24h" ? null : range }) })} />)}
      </PlaceTools>
      <Heard of={app.env} what="this environment" waiting={<Outline />}>
        {() =>
          !env?.active ? (
            <Say title="No numbers yet">They start when the first version is live.</Say>
          ) : (
            <div className="an-split">
              <nav ref={list} className="an-list" aria-label="Numbers">
                {subjects.map((s) => (
                  <Fragment key={s.id}>
                    {s.of && <small>{s.of}</small>}
                    <button type="button" aria-current={s.id === open || undefined} onClick={() => pick(s.id)}>
                      <span>{s.name}</span>
                      {s.figure && (
                        <b data-bad={s.figure.bad || undefined} data-quiet={s.figure.quiet || undefined}>
                          {s.figure.text}
                        </b>
                      )}
                    </button>
                  </Fragment>
                ))}
              </nav>
              <section className="an-one" key={open} aria-label={subjects.find((s) => s.id === open)?.name}>
                {open && <One id={open} desk={desk} figures={figures} />}
              </section>
            </div>
          )
        }
      </Heard>
    </div>
  );
}

function One({ id, desk, figures }: { id: SubjectId; desk: Desk; figures: ReturnType<typeof useAllFigures> }): ReactNode {
  const env = desk.app.env.value!;
  switch (id) {
    case "routes":
      return (
        <Heard of={figures.routes} what="its routes">
          {(stats) => <Routes desk={desk} figures={figures} stats={stats} />}
        </Heard>
      );
    case "instances":
      return <Instances desk={desk} figures={figures} />;
    case "time":
      return <OverTime desk={desk} figures={figures} />;
    case "visitors":
      return (
        <Heard of={figures.visitors} what="its visitors">
          {(seen) => <Visitors desk={desk} figures={figures} seen={seen} />}
        </Heard>
      );
    case "speed":
      return env.vitals ? (
        <Heard of={figures.speed} what="how fast its pages are">
          {(speed) => <Speed desk={desk} speed={speed} />}
        </Heard>
      ) : (
        <SpeedOff desk={desk} />
      );
    case "blocked":
      return env.csp_reports ? (
        <Heard of={figures.blocked} what="what browsers blocked">
          {(reports) => <Blocked desk={desk} reports={reports} figures={figures} />}
        </Heard>
      ) : (
        <BlockedOff desk={desk} />
      );
    case "goal":
      return figures.run?.slo ? (
        <Heard of={figures.goal} what="its goal">
          {(report) => <Goal desk={desk} figures={figures} report={report} />}
        </Heard>
      ) : (
        <Goal desk={desk} figures={figures} />
      );
    case "disk":
      return (
        <Heard of={figures.metrics} what="its disk">
          {(metrics) => <Disk desk={desk} figures={figures} metrics={metrics} />}
        </Heard>
      );
    case "own":
      return figures.measures ? (
        <Heard of={figures.own} what="its own numbers">
          {(own) => <Own desk={desk} figures={figures} own={own} />}
        </Heard>
      ) : (
        <OwnOff desk={desk} />
      );
    case "profiles":
      return <Profiles desk={desk} figures={figures} />;
  }
}
