import { useEffect, useMemo, useState, type FormEvent, type ReactNode, type RefObject } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { Connecting } from "@/components/loading";
import { Portrait } from "@/components/repo/avatar";
import type { Freeze } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import { showNotice } from "@/lib/notice";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { canOf } from "../../resource/page";
import { changeAll, doorsOf, endsOf, giveBack, openOf, stopOf, stopped, stopsOf, useDeploys, useSetters, wrongOf, type One, type Set } from "./deploys";
import { ofAudit } from "./did";
import { useMe, useMyHandle } from "./news";
import { At, Of, Share, Shut } from "./parts";
import type { First } from "./panel";
import { useProjectPeople } from "./people";
import { lent, useAsks } from "./role";
import { useRuns } from "./runs";
import { whenOf } from "./when";
import { takerOf, useNames } from "./who";

const list = new Intl.ListFormat("en-US");
const names = (all: readonly One[]) => list.format(all.map((a) => a.name));
const are = (all: readonly unknown[], one: string, more: string) => (all.length === 1 ? one : more);
const upper = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
const weekly = (a: One) => !!a.env.freeze?.windows?.length;
const DAY: Record<string, string> = { mon: "Monday", tue: "Tuesday", wed: "Wednesday", thu: "Thursday", fri: "Friday", sat: "Saturday", sun: "Sunday" };
/** "fri 17:00", as somebody says it. */
const daySaid = (s: string) => s.trim().replace(/^\S+/, (d) => DAY[d.slice(0, 3).toLowerCase()] ?? d);
const weekSaid = (f: Freeze) => `${list.format(f.windows!.map((w) => `${daySaid(w.from)} to ${daySaid(w.to)}`))}${f.timezone && f.timezone !== Intl.DateTimeFormat().resolvedOptions().timeZone ? ` (${f.timezone.replaceAll("_", " ")})` : ""}`;
/** A time as the field for it writes it. */
const local = (ms: number) => new Date(ms - new Date(ms).getTimezoneOffset() * 60_000).toISOString().slice(0, 16);

type Doing = "yes" | "stop" | "open" | "late";
type Wrong = { at: Doing; says: string };

/** Who and what can put something live, a second yes for it, and stopping it for a while. */
export default function DeploysPanel({ project, stop: straight, first, close }: { project: WorkspaceProject; /** With the choice to stop them out. */ stop?: boolean; first: RefObject<First | null>; close: () => void }) {
  const { all, unheard, error, again, put } = useDeploys(project);
  const runs = useRuns();
  const setters = useSetters(project.id, all);
  const { people, unseen } = useProjectPeople(project);
  const did = useMemo(() => setters.log.map(ofAudit), [setters.log]);
  const called = useNames(project, did);
  const asks = useAsks(project.id);
  const me = useMe();
  const mine = useMyHandle();
  const may = canOf("service", project.role).manage;
  const [doing, setDoing] = useState<Doing>();
  const [wrong, setWrong] = useState<Wrong>();
  const [asked, ask] = useState<"off" | "stop" | undefined>(straight ? "stop" : undefined);
  useEffect(() => {
    first.current = (by) => by === "escape" && !!asked && (ask(undefined), setWrong(undefined), true);
    return () => void (first.current = null);
  }, [first, asked]);
  // A stop ends by itself, and the panel may be open then.
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 20_000);
    return () => clearInterval(id);
  }, []);

  const head = (
    <h2 className="tw-head">
      Deploys to Production
      <Share project={project.id} open={{ what: "deploys" }} />
      <Shut close={close} />
    </h2>
  );
  if (error)
    return (
      <>
        {head}
        <div className="tw-say">
          <p>Couldn&apos;t read how {project.name} deploys.</p>
          <button type="button" className="tw-small" onClick={() => void again()}>
            Try again
          </button>
        </div>
      </>
    );
  if (runs === false)
    return (
      <>
        {head}
        <p className="tw-say">Apps are turned off here.</p>
      </>
    );
  if (!all || runs === undefined)
    return (
      <>
        {head}
        <div className="tw-wait" aria-busy="true" aria-label="Loading">
          <i />
          <i />
          <i />
        </div>
      </>
    );
  if (!all.length && !unheard.length)
    return (
      <>
        {head}
        <p className="tw-say">No app in {project.name} runs in Production yet.</p>
      </>
    );

  /** Every change goes this way: it says which apps didn't take it, and can be taken back. */
  const change = async (at: Doing, /** What it does, should a fresh sign-in be asked for. */ what: string, to: Parameters<typeof changeAll>[0], did: (apps: One[]) => string, didnt: string) => {
    setWrong(undefined);
    setDoing(at);
    const { failed, back } = await changeAll(to, put, what);
    setDoing(undefined);
    setNow(Date.now());
    void setters.again();
    if (failed.length) {
      const why = wrongOf(failed[0].why);
      setWrong({ at, says: why ? `${why}.` : back.length ? `That didn't work for ${names(failed.map((f) => f.app))}. Try again.` : `${didnt}. Try again.` });
    } else ask(undefined);
    if (!back.length) return;
    showNotice({
      text: did(back.map((b) => b.app)),
      action: {
        label: "Undo",
        run: () =>
          void giveBack(back, put).then(({ failed, theirs }) => {
            void setters.again();
            const left = theirs.length ? `Somebody changed ${names(theirs)} since, so ${are(theirs, "that stays", "those stay")} as ${are(theirs, "it is", "they are")}` : "";
            if (failed.length) showNotice({ text: [`Couldn't take it back for ${names(failed.map((f) => f.app))}`, left].filter(Boolean).join(". "), error: true });
            else if (left) showNotice({ text: left });
          }),
      },
    });
  };
  const bad = (at: Doing) =>
    wrong?.at === at ? (
      <p role="alert" className="tw-wrong">
        {wrong.says}
      </p>
    ) : null;
  const by = (set: Set | undefined) => {
    if (!set?.who) return null;
    const { who, name, me: self } = takerOf(set.who, called, me, mine);
    return (
      <span className="tw-by">
        <Of who={who} person /> {self ? "You" : name} <At ms={set.at} />
      </span>
    );
  };

  const can = (people ?? []).filter((p) => !p.inactive && (p.ways[0].role === "admin" || p.ways[0].role === "owner"));
  /** Who may for a while, as far as it's known here. */
  const borrowed = asks.now.filter((a) => lent(a, now) && a.role === "admin" && (!a.environment || a.environment === PRODUCTION) && !can.some((p) => p.user === a.user));
  const doors = doorsOf(all, now);
  const { stops, late, open } = stopsOf(all, (id) => setters.of(id, "freeze"), now);
  const timed = all.filter((a) => weekly(a) && !stopped(a.env, now));

  const asking = all.filter((a) => a.env.approvals);
  const fit = all.filter((a) => a.waits);
  const unfit = all.filter((a) => !a.waits && !a.env.approvals);
  const missing = fit.filter((a) => !a.env.approvals);
  const on = asking.length > 0 && !missing.length;
  const more = asking.filter((a) => a.env.approvals! > 1);
  /** Who asked for the second yes, a line for each of them. */
  const setYes = new Map<string, { set: Set; apps: One[] }>();
  for (const a of asking) {
    const set = setters.of(a.id, "approvals");
    if (!set) continue;
    const was = setYes.get(set.who ?? "");
    setYes.set(set.who ?? "", { set: was && was.set.at > set.at ? was.set : set, apps: [...(was?.apps ?? []), a] });
  }
  const yesBy = [...setYes.values()].map(({ set, apps }) => (
    <p key={set.who} className="tw-set">
      {by(set)}
      {(setYes.size > 1 || apps.length < asking.length) && <span>{names(apps)}</span>}
    </p>
  ));

  return (
    <>
      {head}
      <div className="tw-deploys">
        {stops.map((apps) => {
          const { until, reason } = apps[0].env.freeze!;
          const every = apps.length === all.length;
          const set = apps.map((a) => setters.of(a.id, "freeze")).find(Boolean);
          return (
            <section key={apps[0].id} className="tw-stopped">
              <div>
                <strong>{until ? `No deploys until ${whenOf(until, now)}` : "No deploys until somebody opens them"}</strong>
                {reason && <p>{reason}</p>}
                {!every && <p>{names(apps)}</p>}
                {by(set)}
              </div>
              {may && (
                <button type="button" className="tw-small" disabled={!!doing || !setters.heard} onClick={() => void change("open", "Open deploys again", apps.map((app) => ({ app, to: { freeze: openOf(app.env.freeze) } })), (did) => (did.some(weekly) ? `${did.length === all.length ? "The stop is over" : `The stop of ${names(did)} is over`}. Weekly times stay` : did.length === all.length ? "Deploys are open again" : `Deploys of ${names(did)} are open again`), "Nothing was opened")}>
                  {doing === "open" ? "Opening…" : "Open again"}
                </button>
              )}
            </section>
          );
        })}
        {bad("open")}
        {(late.length > 0 || (stops.length > 0 && open.length > 0)) && (
          <section className="tw-late">
            <div>
              {late.length > 0 && (
                <p>
                  {names(late)} {are(late, "was", "were")} added after the stop and still {are(late, "deploys", "deploy")}
                </p>
              )}
              {open.length > 0 && (
                <p>
                  {names(open)} {are(open, "isn't", "aren't")} stopped
                </p>
              )}
            </div>
            {may && (
              <button type="button" className="tw-small" disabled={!!doing} onClick={() => {
                const { until, reason } = stops[0][0].env.freeze!;
                const to = [...late, ...open].flatMap((app) => {
                  const freeze = stopOf(app.env.freeze, until, reason ?? "");
                  return freeze ? [{ app, to: { freeze } }] : [];
                });
                if (!to.length) return setWrong({ at: "late", says: "That needs a time it ends: these have weekly times of their own." });
                void change("late", `Stop deploys of ${names(to.map((t) => t.app))} too`, to, (did) => `Deploys of ${names(did)} are stopped too`, "Nothing was stopped");
              }}>
                {doing === "late" ? "Stopping…" : `Stop ${late.length + open.length === 1 ? "it" : "them"} too`}
              </button>
            )}
            {bad("late")}
            {bad("stop")}
          </section>
        )}

        <dl className="tw-doors">
          <dt>People</dt>
          <dd>
            {people ? (
              can.length || borrowed.length ? (
                <span className="tw-faces">
                  {can.slice(0, 5).map((p) => (
                    <span key={p.user}>
                      <Portrait name={p.handle} size={18} /> {p.handle}
                    </span>
                  ))}
                  {can.length > 5 && <span>and {can.length - 5} more</span>}
                  {borrowed.map((a) => (
                    <span key={a.id}>
                      <Portrait name={a.handle} size={18} /> {a.handle}, until {whenOf(a.until!)}
                    </span>
                  ))}
                </span>
              ) : (
                "Nobody in the project"
              )
            ) : (
              "…"
            )}
            {unseen.length > 0 && people && <small>Somebody may be missing: you can&apos;t see who is in {list.format(unseen)}</small>}
          </dd>
          {doors.length > 0 && (
            <>
              <dt>By itself</dt>
              <dd>
                {doors.map(([door, apps]) => (
                  <p key={door}>
                    {door} <small>{list.format(apps)}</small>
                  </p>
                ))}
              </dd>
            </>
          )}
          {timed.length > 0 && (
            <>
              <dt>Every week</dt>
              <dd>
                {timed.map((a) => (
                  <p key={a.id}>
                    No deploys {weekSaid(a.env.freeze!)} <small>{a.name}</small>
                  </p>
                ))}
              </dd>
            </>
          )}
        </dl>
        {unheard.length > 0 && (
          <p className="tw-unseen" role="status">
            Couldn&apos;t read {list.format(unheard)}, so {unheard.length === 1 ? "it's" : "they're"} not in here.{" "}
            <button type="button" className="tw-link" onClick={() => void again()}>
              Try again
            </button>
          </p>
        )}

        {(may ? fit.length > 0 || asking.length > 0 : asking.length > 0) && (
          <section className="tw-yes">
            <Choice
              may={may}
              label="A second person approves"
              on={doing === "yes" ? !on : on}
              busy={!!doing}
              flip={() => {
                if (on) return ask(asked === "off" ? undefined : "off");
                void change("yes", "Ask a second person before deploys", missing.map((app) => ({ app, to: { approvals: 1 } })), (did) => (did.length === all.length ? "Every deploy waits for a second person" : `Deploys of ${names(did)} wait for a second person`), "Nothing was changed");
              }}
            >
              {asking.length > 0 && missing.length > 0 && <p>Only {names(asking)}</p>}
              {more.map((a) => (
                <p key={a.id}>
                  {a.name} needs {a.env.approvals} people
                </p>
              ))}
              {may && unfit.length > 0 && (
                <p>
                  Not {names(unfit)}: {are(unfit, "its new version can't run beside the old one", "their new versions can't run beside the old ones")}
                </p>
              )}
              {may && can.length === 1 && !unseen.length && (
                <p>
                  Only {can[0].handle} can approve, so {can[0].handle}&apos;s own deploys {on ? "wait" : "would wait"} for another admin
                </p>
              )}
            </Choice>
            {asked !== "off" && yesBy}
            {asked === "off" && on && (
              <div className="tw-off" role="alert">
                {setters.heard ? yesBy : <Connecting shape="lines" rows={1} label="Looking up who turned it on…" />}
                <p>Without it, a push or one admin alone puts {asking.length > 3 ? "them" : names(asking)} live.</p>
                <button type="button" className="tw-small" autoFocus onClick={() => ask(undefined)}>
                  Keep it
                </button>
                <button type="button" className="tw-small tw-red" disabled={!!doing || !setters.heard} onClick={() => void change("yes", "Stop asking a second person before deploys", asking.map((app) => ({ app, to: { approvals: 0 } })), (did) => (did.length === asking.length ? "Deploys go live without a second person" : `Deploys of ${names(did)} go live without a second person`), "Nothing was changed")}>
                  Turn it off
                </button>
              </div>
            )}
            {bad("yes")}
          </section>
        )}

        {may && !stops.length && all.length > 0 && (
          <section className="tw-stop">
            {asked === "stop" ? (
              <StopFor all={all} busy={doing === "stop"} back={() => (ask(undefined), setWrong(undefined))} stop={(until, why) => {
                const to = all.flatMap((app) => {
                  const freeze = stopOf(app.env.freeze, until, why);
                  return freeze ? [{ app, to: { freeze } }] : [];
                });
                void change("stop", "Stop deploys to Production", to, (did) => (did.length === all.length ? "Deploys are stopped" : `Deploys of ${names(did)} are stopped`), "Nothing was stopped");
              }}>
                {bad("stop")}
              </StopFor>
            ) : (
              <button type="button" className="tw-small" onClick={() => ask("stop")}>
                Stop deploys for a while
              </button>
            )}
          </section>
        )}
      </div>
    </>
  );
}

function Choice({ may, label, on, busy, flip, children }: { may: boolean; label: string; on: boolean; busy: boolean; flip: () => void; children: ReactNode }) {
  return (
    <div className="tw-choice">
      <div>
        <strong>{label}</strong>
        {children}
      </div>
      {may && <Switch checked={on} disabled={busy} onCheckedChange={flip} aria-label={label} />}
    </div>
  );
}

/** Until when, and why, before anything is stopped. */
function StopFor({ all, busy, stop, back, children }: { all: readonly One[]; busy: boolean; stop: (until: number | undefined, why: string) => void; back: () => void; children: ReactNode }) {
  const ends = useMemo(() => endsOf(), []);
  const [until, setUntil] = useState<number | "open" | "other">(ends[0]);
  const [other, setOther] = useState(() => local(ends[0]));
  const [why, setWhy] = useState("");
  const [bad, setBad] = useState("");
  const left = until === "open" ? all.filter(weekly) : [];
  const n = all.length - left.length;
  const waits = all.filter((a) => a.waits && !left.includes(a));
  const cant = all.filter((a) => !a.waits && !left.includes(a));
  const go = (e: FormEvent) => {
    e.preventDefault();
    const at = until === "other" ? +new Date(other) : until === "open" ? undefined : until;
    if (at !== undefined && !(at > Date.now())) return setBad("Choose a time that's still to come.");
    setBad("");
    stop(at, why.trim());
  };
  return (
    <form className="tw-until" onSubmit={go}>
      <strong>No deploys until</strong>
      <div role="group" aria-label="Until" className="tw-chips">
        {[...ends, "open" as const, "other" as const].map((end, i) => (
          <button key={end} type="button" aria-pressed={until === end} autoFocus={i === 0} onClick={() => (setUntil(end), setBad(""))}>
            {end === "open" ? "Somebody opens them" : end === "other" ? "Another time" : upper(whenOf(end))}
          </button>
        ))}
      </div>
      {until === "other" && (
        <label className="tw-when">
          <input type="datetime-local" value={other} min={local(Date.now())} onChange={(e) => (setOther(e.target.value), setBad(""))} aria-label="Until" aria-invalid={!!bad || undefined} aria-describedby={bad ? "tw-until" : undefined} />
          {+new Date(other) > Date.now() && <span>{upper(whenOf(+new Date(other)))}</span>}
        </label>
      )}
      <input value={why} onChange={(e) => setWhy(e.target.value)} maxLength={200} placeholder="Why, for the others" aria-label="Why" autoComplete="off" />
      {waits.length > 0 && <p>Pushes to {names(waits)} are built and wait. Afterwards somebody puts them live.</p>}
      {cant.length > 0 && <p>Pushes to {names(cant)} aren&apos;t built. Deploy {are(cant, "it", "them")} by hand afterwards.</p>}
      {left.length > 0 && (
        <p>
          Not {names(left)}: {are(left, "it has", "they have")} weekly times, so {are(left, "its", "their")} stop needs an end.
        </p>
      )}
      {bad && (
        <p id="tw-until" role="alert" className="tw-wrong">
          {bad}
        </p>
      )}
      {children}
      <footer>
        <button type="button" className="tw-small" onClick={back}>
          Cancel
        </button>
        <button className="tw-small tw-solid" disabled={busy || !n}>
          {busy ? "Stopping…" : `Stop deploys of ${n === 1 ? names(all.filter((a) => !left.includes(a))) : `${n} apps`}`}
        </button>
      </footer>
    </form>
  );
}
