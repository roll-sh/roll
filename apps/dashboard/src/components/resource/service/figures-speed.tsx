import { useState } from "react";
import { ChevronRight } from "lucide-react";
import type { CspGroup, CspReports, Vitals } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { Say } from "../states";
import type { Desk } from "./desk";
import { allowOf, blockedName, RATING, saySpeed, VITALS, vitalRead } from "./figures";
import { Answer, Take, TurnOn, useMeasure, Where } from "./figures-parts";
import type { Figures } from "./figures-read";
import { ago, stamp } from "./words";

/** How fast its pages are for the people who open them. */
export function SpeedOff({ desk }: { desk: Desk }) {
  const { put, busy } = useMeasure(desk);
  return (
    <TurnOn title="How fast its pages are for the people who open them" may={desk.rights.deploy} busy={busy} on={() => void put({ vitals: true }, { vitals: false }, "On. The first numbers come with the next visitors")}>
      Their browsers measure it: when a page shows, how soon it reacts, and whether things jump around. roll adds one small script to each page for it.
    </TurnOn>
  );
}
export function Speed({ desk, speed }: { desk: Desk; speed: Vitals }) {
  if (!speed.samples) return <Say title="Nothing measured yet" action={<Where desk={desk} item="environment">Page speed in Settings</Where>}>The first numbers come when somebody opens a page.</Say>;
  return (
    <>
      <Answer said={saySpeed(speed)} />
      <ul className="an-vitals">
        {VITALS.map((v) => {
          const is = speed.metrics[v.id];
          // Three parts as long as each other: good, could be better, poor.
          const at = is && Math.min(1, is.p75 <= v.good ? is.p75 / v.good / 3 : is.p75 <= v.poor ? (1 + (is.p75 - v.good) / (v.poor - v.good)) / 3 : (2 + Math.min(1, (is.p75 - v.poor) / v.poor)) / 3);
          return (
            <li key={v.id}>
              <span>
                {v.name} <small>{v.id.toUpperCase()}</small>
              </span>
              <b>{is ? vitalRead(v.id, is.p75) : "–"}</b>
              <div className="an-scale" data-rating={is?.rating} aria-hidden>
                <i />
                <i />
                <i />
                {at !== undefined && <u style={{ left: `${at * 100}%` }} />}
              </div>
              <em data-rating={is?.rating}>{is ? RATING[is.rating] : "Not measured"}</em>
            </li>
          );
        })}
      </ul>
      <div className="an-pages">
        <div>
          <h3>By page</h3>
          {VITALS.slice(0, 3).map((v) => (
            <span key={v.id} title={v.name}>
              {v.short}
            </span>
          ))}
          <span>Opened</span>
        </div>
        {speed.routes.map((r) => (
          <div key={r.route}>
            <code title={r.route}>{r.route}</code>
            {VITALS.slice(0, 3).map((v) => (
              <span key={v.id} data-rating={r.metrics[v.id]?.rating}>
                {r.metrics[v.id] ? vitalRead(v.id, r.metrics[v.id]!.p75) : "–"}
              </span>
            ))}
            <span>{formatCount(r.samples)}</span>
          </div>
        ))}
      </div>
      <p className="an-foot">
        3 in 4 people had it this good or better.
        <Where desk={desk} item="environment">
          Page speed in Settings
        </Where>
      </p>
    </>
  );
}

/** What browsers didn't load, because the app's own policy says so. */
export function BlockedOff({ desk }: { desk: Desk }) {
  const { put, busy } = useMeasure(desk);
  return (
    <TurnOn title="What browsers refused to load" may={desk.rights.deploy} busy={busy} on={() => void put({ csp_reports: true }, { csp_reports: false }, "On. Browsers report from the next page on")}>
      When the app sends a Content-Security-Policy, browsers stop what it doesn&apos;t allow and tell nobody. With this they tell roll, and it&apos;s here.
    </TurnOn>
  );
}
export function Blocked({ desk, reports, figures }: { desk: Desk; reports: CspReports; figures: Figures }) {
  const [open, setOpen] = useState<string>();
  const all = [...reports.groups].sort((a, b) => b.count - a.count);
  if (!all.length)
    return (
      <Say title="Nothing was blocked" action={<Where desk={desk} item="visitors">What browsers are told, in Settings</Where>}>
        Browsers report it when the app&apos;s Content-Security-Policy stops something. In the last {figures.short === "24h" ? "day" : figures.short === "7d" ? "week" : figures.short === "1h" ? "hour" : "six hours"} none did.
      </Say>
    );
  const [first] = all;
  const most = first.count;
  const key = (g: CspGroup) => [g.directive, g.blocked, g.path].join(" ");
  return (
    <>
      <Answer said={{ title: `${blockedName(first)} was blocked most`, text: `${formatCount(first.count)} times on ${first.path}. If the app needs it, its Content-Security-Policy has to allow it.` }} />
      <ul className="an-blocked">
        {all.map((g) => {
          const allow = allowOf(g);
          return (
            <li key={key(g)}>
              <button type="button" aria-expanded={open === key(g)} onClick={() => setOpen(open === key(g) ? undefined : key(g))}>
                <ChevronRight />
                <strong>{blockedName(g)}</strong>
                <code>{g.path}</code>
                <span className="an-span" aria-hidden>
                  <i data-half="" style={{ width: `max(2px, ${(g.count / most) * 100}%)` }} />
                </span>
                <b>{formatCount(g.count)}</b>
              </button>
              {open === key(g) && (
                <div className="an-inside">
                  <p>
                    {g.disposition === "report" ? "Only reported, it loaded all the same. " : ""}
                    First {stamp(g.first_seen)}, last {ago(g.last_seen)}.{" "}
                    {allow
                      ? "To allow it, add this to the policy the app sends:"
                      : g.blocked === "inline"
                        ? "Give it a nonce or move it into a file of its own. Allowing everything written into the page takes the policy's point away."
                        : g.blocked === "eval"
                          ? "Some library makes code while it runs. Look for a build of it that doesn't."
                          : `The rule that stopped it is ${g.directive}.`}
                  </p>
                  {allow && (
                    <p>
                      <code>{allow}</code>
                      <Take text={allow}>Copy</Take>
                    </p>
                  )}
                </div>
              )}
            </li>
          );
        })}
      </ul>
      <p className="an-foot">
        <Where desk={desk} item="visitors">
          What browsers are told, in Settings
        </Where>
      </p>
    </>
  );
}
