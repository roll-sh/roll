import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { mailed, nameOf } from "@/components/workspace/settings/news";
import { settingsHref } from "@/components/workspace/settings/open";
import { long, wasOf } from "@/components/workspace/team/problem";
import type { NotifyTarget } from "@/lib/apps-api";
import { keyTaken } from "@/lib/opened";
import { PlaceTools } from "../named";
import { Outline } from "../outline";
import { Button, Heard, Say } from "../states";
import { Beats, Checks } from "./alerts-checks";
import { daysOf, hears, isOn, wrongFor } from "./alerts-model";
import { Quiet } from "./alerts-quiet";
import { useAlerts, type Alerts as Read } from "./alerts-read";
import { useLists } from "./alerts-save";
import { When } from "./alerts-when";
import type { Desk } from "./desk";
import { listed, runsNext } from "./model";
import { Line } from "./overview";
import { At, Environments, useNow } from "./parts";
import { dayAt, dayOf, envName, sentence } from "./words";
import "./alerts.css";

/** What went wrong with it, who hears about that, and what counts as wrong. */
export function Alerts({ desk }: { desk: Desk }) {
  const { app } = desk;
  return (
    <div className="ap-page ap-alerts">
      <PlaceTools of={<Environments desk={desk} />}>
        <Waits desk={desk} />
      </PlaceTools>
      <Heard of={app.env} what="its alerts" waiting={<Outline />}>
        {(env) => (env.active ? <All desk={desk} key={env.name} /> : <Say title={`Nothing is live in ${envName(env.name)} yet`}>Once it is, you hear here when something goes wrong.</Say>)}
      </Heard>
    </div>
  );
}
/** The live version is judged by what it was deployed with. */
function Waits({ desk: { app, rights, press } }: { desk: Desk }) {
  if (!app.env.value?.active || !app.pending.value?.run?.some((f) => f === "alerts" || f === "slo")) return null;
  return (
    <div className="ap-stands" role="status">
      <span>What counts as a problem changes with the next deploy.{runsNext(app.pending.value)}</span>
      {rights.deploy && (
        <Button disabled={!!app.acting} onClick={() => press({ do: "again" })}>
          {app.acting ? "One moment…" : "Deploy it"}
        </Button>
      )}
    </div>
  );
}

function All({ desk }: { desk: Desk }) {
  const { asked, go } = desk;
  const alerts = useAlerts(desk);
  const lists = useLists(desk);
  const page = useRef<HTMLDivElement>(null);
  const { item } = asked;
  const latest = useRef({ item, go });
  latest.current = { item, go };
  // Escape closes the row that's open, then the page.
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      const { item, go } = latest.current;
      if (e.key !== "Escape" || !item?.includes(".") || keyTaken(e)) return;
      e.preventDefault();
      go({ item: null });
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);
  useEffect(() => {
    if (item) page.current?.querySelector(`[data-item="${CSS.escape(item)}"]`)?.scrollIntoView({ block: "nearest" });
  }, [item]);
  return (
    <div className="al" ref={page}>
      <Now desk={desk} alerts={alerts} />
      <Month desk={desk} alerts={alerts} />
      <div className="al-two">
        <div>
          <Checks desk={desk} lists={lists} />
          <Beats desk={desk} lists={lists} />
          <Quiet desk={desk} alerts={alerts} />
        </div>
        <div>
          <When desk={desk} />
        </div>
      </div>
    </div>
  );
}

/** What's wrong this minute, as the overview has it, and who's told of it. */
function Now({ desk, alerts }: { desk: Desk; alerts: Read }) {
  const { app } = desk;
  const wrong = desk.needs.filter((n) => n.bad || n.alert);
  return (
    <section className="al-now">
      <Heard of={app.alerts} what="what's wrong">
        {() => (
          <>
            <h2>{!wrong.length ? "Nothing is wrong" : wrong.length === 1 ? "Something is wrong" : `${wrong.length} things are wrong`}</h2>
            <Told desk={desk} alerts={alerts} />
            {wrong.length > 0 && (
              <div className="ap-needs">
                {wrong.map((n) => (
                  <Line key={n.id} need={n} desk={desk} />
                ))}
              </div>
            )}
          </>
        )}
      </Heard>
    </section>
  );
}
/** "roll tells Slack and mails the owners". */
function tells(all: readonly NotifyTarget[]): string {
  const [mail, rest] = [all.filter((t) => t.kind === "email"), all.filter((t) => t.kind !== "email")];
  const who = new Set(mail.map((t) => mailed.find(([v]) => v === (t.to ?? "owner"))![2]));
  return [rest.length && `tells ${listed([...new Set(rest.map((t) => nameOf(t)))])}`, who.size && `mails ${listed([...who])}`].filter(Boolean).join(" and ");
}
function Told({ desk, alerts: { quiet, told } }: { desk: Desk; alerts: Read }) {
  const { app, project, rights } = desk;
  const env = app.env.value!;
  const now = useNow(30_000);
  const still = quiet.value?.find((s) => !s.alerts.length && isOn(s, now));
  const href = settingsHref(project.id, "notifications");
  if (still) return <p>{`Nobody is told ${still.every ? "right now" : `until ${dayAt(still.until).replace(/^T/, "t")}`}. ${sentence(still.reason).replace(/([^.!?])$/, "$1.")}`}</p>;
  if (!told.value) return null;
  const all = told.value.filter((t) => hears(t, app.id, env));
  return (
    <p>
      {all.length ? `When something goes wrong, roll ${tells(all)}.` : env.ephemeral ? "Nobody is told when something goes wrong in a preview." : "Nobody is told when something goes wrong."}
      {rights.manage && <Link href={href}>{all.length ? "Change that" : "Choose who"}</Link>}
    </p>
  );
}

const FIRST = 4;
/** The last thirty days, and each thing that was wrong in them. */
function Month({ desk, alerts: { open, past } }: { desk: Desk; alerts: Read }) {
  const { app, go, who } = desk;
  const now = useNow(60_000);
  const [picked, pick] = useState<number>();
  const [full, setFull] = useState(false);
  const made = app.env.value!.created_at;
  return (
    <Heard of={past} what="what was wrong before">
      {({ all: over, since }) => {
        const all = [...(open ?? []), ...over];
        const days = daysOf(all, Math.max(made, since ?? 0), now);
        const day = days.find((d) => d.from === picked);
        const rows = (day?.all ?? over).toSorted((a, b) => b.opened_at - a.opened_at);
        const shown = full ? rows : rows.slice(0, FIRST);
        const span = days.length > 1 ? `in ${days.length} days` : "today";
        const count = days.length ? all.filter((a) => (a.closed_at ?? now) >= days[0].from).length : 0;
        return (
          <section className="al-month">
            {days.length > 1 && (
              <div className="ap-strip">
                <div className="al-days">
                  {days.map((d) => {
                    if (!d.all.length) return <i key={d.from} title={`${dayOf(d.from)}: nothing went wrong`} />;
                    const says = `${dayOf(d.from)}: ${d.all.length === 1 ? "1 problem" : `${d.all.length} problems`}, ${long(wrongFor(d.all, d.from, d.to, now))}`;
                    return (
                      <button key={d.from} type="button" title={says} aria-label={says} aria-pressed={d.from === picked} onClick={() => pick(d.from === picked ? undefined : d.from)}>
                        <i style={{ height: `${Math.round(16 + 84 * d.part)}%` }} />
                      </button>
                    );
                  })}
                </div>
                <p>
                  <span>{dayOf(days[0].from)}</span>
                  <span>{count ? `${count === 1 ? "1 problem" : `${count} problems`} ${span}, ${long(wrongFor(all, days[0].from, now, now))} in all` : `Nothing went wrong ${span}`}</span>
                  <span>Today</span>
                </p>
              </div>
            )}
            {rows.length > 0 && (
              <>
                {day && (
                  <header className="ap-head">
                    <h2>{dayOf(day.from)}</h2>
                    <button type="button" onClick={() => pick(undefined)}>
                      All days
                    </button>
                  </header>
                )}
                <ul className="al-past">
                  {shown.map((a) => (
                    <li key={a.id}>
                      <button type="button" onClick={() => go({ problem: a.id })}>
                        <span>{wasOf(a)}</span>
                        {a.acked && <small>{who(a.acked.by).me ? "You" : who(a.acked.by).name}</small>}
                        <At ms={a.opened_at}>{dayAt(a.opened_at)}</At>
                      </button>
                    </li>
                  ))}
                </ul>
                {rows.length > FIRST && <Button onClick={() => setFull(!full)}>{full ? "Only the newest" : `All ${rows.length}`}</Button>}
              </>
            )}
            {since !== undefined && <p className="ap-none">Only back to {dayOf(since)}: so much went wrong in this project since.</p>}
          </section>
        );
      }}
    </Heard>
  );
}
