import { useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronRight, Play } from "lucide-react";
import type { Scheduled } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import { keyTaken } from "@/lib/opened";
import { PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { Folded, Setting } from "../settings";
import { Button, Heard, Lost, Say } from "../states";
import { oftenOf } from "../tasks/words";
import { calledBy } from "./data";
import type { Desk } from "./desk";
import { asBefore, byHand, isBad, looksLikePath, rowsOf, toneOf, wentOf, neverComes, wrongTimes, wrongZone, type Ran, type Row } from "./jobs-model";
import { NewJob } from "./jobs-new";
import { Output } from "./jobs-output";
import { useDoing, type Doing } from "./jobs-save";
import { runsNext, titleOf } from "./model";
import { At, Environments, Limit, useNow } from "./parts";
import { Count, Text } from "./settings-parts";
import { dayAt, dayOf, envName, memory, span, stamp, until } from "./words";

/** What runs besides the app: a cron service's own runs, commands on a schedule, and those somebody ran once. */
export function Jobs({ desk }: { desk: Desk }) {
  const { app } = desk;
  return (
    <div className="ap-page ap-jobs">
      <PlaceTools of={<Environments desk={desk} />}>
        <Stands desk={desk} />
      </PlaceTools>
      <Heard of={app.env} what="its jobs">
        {(env) => (env.active ? <All desk={desk} key={env.name} /> : <Say title={`Nothing is live in ${envName(env.name)} yet`}>A command runs with what&apos;s deployed, so that comes first.</Say>)}
      </Heard>
    </div>
  );
}

/** Why nothing runs by itself here, or that what's set isn't what runs yet. One line, the one that counts most. */
function Stands({ desk }: { desk: Desk }) {
  const { app, rights, press } = desk;
  const [env, service] = [app.env.value, app.service.value];
  if (!env?.active || !service) return null;
  const any = service.run.type === "cron" || !!service.run.schedules?.length || !!env.schedules?.length;
  const button = (name: string, run: () => void) =>
    rights.deploy && (
      <Button disabled={!!app.acting} onClick={run}>
        {app.acting ? "One moment…" : name}
      </Button>
    );
  const says = (text: string, does?: ReactNode) => (
    <div className="ap-stands" role="status">
      <span>{text}</span>
      {does}
    </div>
  );
  if (env.attention?.includes("capped")) return says("The project reached its spending limit, so nothing runs until an admin raises it, or next month.", <Limit desk={desk} />);
  if (env.paused) return says("It's paused, so nothing runs.", button("Resume", () => press({ do: "resume" })));
  if (!any) return null;
  if (env.ephemeral) return says("Nothing runs by itself in a preview.");
  if (env.maintenance && service.run.type !== "cron") return says("It's closed for maintenance, so nothing runs by itself.", button("Open it again", () => press({ do: "end" })));
  if (env.scheduled === false) return says(`Nothing runs by itself in ${envName(env.name)}.`, button("Turn it on", () => press({ do: "schedules" })));
  if (app.pending.value?.run?.some((f) => f === "schedules" || f === "schedule" || f === "timezone")) return says(`What you changed counts from the next deploy.${runsNext(app.pending.value)}`, button("Deploy it", () => press({ do: "again" })));
  return null;
}

function All({ desk }: { desk: Desk }) {
  const { app, rights, asked, go } = desk;
  // Escape closes the run that's open, then its schedule, then the page.
  const latest = useRef({ asked, go });
  latest.current = { asked, go };
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      const { asked, go } = latest.current;
      if (e.key !== "Escape" || !asked.item || keyTaken(e)) return;
      e.preventDefault();
      go(asked.run ? { run: null } : { item: null });
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);
  const doing = useDoing(desk);
  const [typed, type] = useState("");
  const field = useRef<HTMLInputElement>(null);
  const cron = app.service.value?.run.type === "cron";
  // Asked for from somewhere else on the page.
  useEffect(() => {
    if (asked.add !== "one" || !field.current) return;
    field.current.focus();
    go({ add: null }, true);
  }, [asked.add, go]);
  const again = (command: string) => {
    type(command);
    field.current?.focus();
  };
  return (
    <>
      {cron && <Runs desk={desk} doing={doing} />}
      {rights.run ? (
        <NewJob desk={desk} doing={doing} typed={typed} type={type} field={field} />
      ) : (
        desk.can.anywhere.change && (
          <p className="ap-none">
            Only admins run commands in {envName(app.name)}. <AskAdmins environment={{ name: app.name }} />
          </p>
        )
      )}
      <Heard of={app.jobs} what="its jobs">
        {(jobs) => {
          const rows = rowsOf(doing.set, app.env.value?.schedules ?? [], jobs);
          const once = byHand(jobs, rows);
          const lost = asked.item && !rows.some((r) => r.name === asked.item) && !jobs.some((j) => j.id === asked.item) && !(cron && asked.item.startsWith("run_"));
          return (
            <>
              {lost && <Lost clear={() => go({ item: null, run: null }, true)}>That isn&apos;t here any more. The newest 50 are kept.</Lost>}
              {!rows.length && !once.length && !cron && (
                <Say title="Nothing ran besides the app yet">
                  {rights.run ? "Run a command once, such as filling the database, or let one come back every day." : "Commands somebody runs once, and those that come back every day, are here."}
                </Say>
              )}
              {rows.length > 0 && (
                <section>
                  <header className="ap-head">
                    <h2>On a schedule</h2>
                  </header>
                  <ul className="ap-ran">
                    {rows.map((r) => (
                      <OneSchedule key={r.name} desk={desk} doing={doing} row={r} />
                    ))}
                  </ul>
                </section>
              )}
              {once.length > 0 && (
                <section>
                  <header className="ap-head">
                    <h2>Run once</h2>
                  </header>
                  <List desk={desk} doing={doing} kind="job" runs={once} open={asked.item} pick={(item) => go({ item, run: null })} again={rights.run ? again : undefined} />
                </section>
              )}
            </>
          );
        }}
      </Heard>
    </>
  );
}

/** A cron service's overview: how its runs went, instead of a chart that would be empty between them. */
export function RunsHere({ desk }: { desk: Desk }) {
  return <Runs desk={desk} doing={useDoing(desk)} here />;
}

/** A cron service is one schedule, and all it does is its runs. */
function Runs({ desk, doing, here }: { desk: Desk; doing: Doing; /** On the overview: a wide strip and the newest, which open in Jobs. */ here?: boolean }) {
  const { app, asked, go, rights } = desk;
  const env = app.env.value!;
  const run = app.service.value!.run;
  const going = app.runs.value?.find((r) => r.status === "running");
  const [asking, ask] = useState(false);
  const main = useRef<HTMLButtonElement>(null);
  // Asked for from somewhere else on the page.
  useEffect(() => {
    if (here || asked.add !== "run") return;
    ask(true);
    go({ add: null }, true);
  }, [here, asked.add, go]);
  const now = () => (ask(false), desk.press({ do: "run", sure: true }));
  const may = rights.deploy && !app.acting && !going && !env.paused;
  return (
    <section>
      <header className="ap-cron">
        <div>
          <h2>{run.schedule ? oftenOf(run.schedule, run.timezone) : "It has no schedule"}</h2>
          <p>
            {env.next_run_at ? (
              <>
                Next <At ms={env.next_run_at}>{small(dayAt(env.next_run_at))}</At>, {until(env.next_run_at)}
              </>
            ) : (
              "It doesn't run by itself here"
            )}
          </p>
        </div>
        {!here && <Bars runs={app.runs.value ?? []} />}
        {rights.deploy && (
          <Button ref={main} data-main="" disabled={!may || asking} onClick={() => (env.name === PRODUCTION ? ask(true) : now())}>
            <Play />
            {app.acting === "run" ? "One moment…" : going ? "Running" : "Run now"}
          </Button>
        )}
      </header>
      {asking && may && <Sure last={app.runs.value?.[0]?.started_at} run={now} close={() => (ask(false), requestAnimationFrame(() => main.current?.focus()))} />}
      <Heard of={app.runs} what="its runs">
        {(runs) =>
          !runs.length ? (
            <p className="ap-none">It didn&apos;t run yet. Each run stays here with what it printed.</p>
          ) : here ? (
            <>
              <Strip runs={runs} pick={(item) => go({ place: "jobs", item })} />
              <List desk={desk} doing={doing} kind="run" runs={runs.slice(0, 5)} pick={(item) => go({ place: "jobs", item })} />
              {runs.length > 5 && <Button onClick={() => go({ place: "jobs" })}>All runs</Button>}
            </>
          ) : (
            <List desk={desk} doing={doing} kind="run" runs={runs} open={asked.item} pick={(item) => go({ item })} />
          )
        }
      </Heard>
    </section>
  );
}

const endedOf = (runs: readonly Ran[]) => runs.filter((r) => r.status !== "skipped" && r.finished_at !== null);
const tookOf = (r: Ran) => r.finished_at! - r.started_at;
/** The last runs beside each other, as tall as they took long. */
function Bars({ runs, count = 24, pick }: { runs: readonly Ran[]; count?: number; /** The list beside them opens each too, so this is for the mouse. */ pick?: (id: string) => void }) {
  const last = endedOf(runs).slice(0, count).reverse();
  if (last.length < 2) return <span />;
  const most = Math.max(...last.map(tookOf), 1);
  const bad = last.filter(isBad).length;
  return (
    <span className="ap-bars" role="img" aria-label={bad ? `${bad} of the last ${last.length} failed` : `The last ${last.length} went well`}>
      {last.map((r) => (
        <i key={r.id} data-bad={isBad(r) || undefined} data-off={r.status === "canceled" || undefined} title={`${dayAt(r.started_at)}: ${wentOf(r)}, ${span(tookOf(r))}`} style={{ height: `${Math.round(28 + 72 * (tookOf(r) / most))}%` }} onClick={pick && (() => pick(r.id))} />
      ))}
    </span>
  );
}
/** All that are kept, as wide as the page. */
function Strip({ runs, pick }: { runs: readonly Ran[]; pick: (id: string) => void }) {
  const ended = endedOf(runs);
  if (ended.length < 2) return null;
  const bad = ended.filter(isBad).length;
  const [first, newest] = [ended.at(-1)!.started_at, ended[0].started_at];
  const at = dayOf(first) === dayOf(newest) ? stamp : dayOf;
  return (
    <div className="ap-strip">
      <Bars runs={runs} count={50} pick={pick} />
      <p>
        <span>{at(first)}</span>
        <span>
          {bad ? `${bad} of ${ended.length} failed` : `All ${ended.length} went well`}. The longest took {span(Math.max(...ended.map(tookOf)))}.
        </span>
        <span>{at(newest)}</span>
      </p>
    </div>
  );
}

const small = (s: string) => s.replace(/^[TY]o/, (c) => c.toLowerCase());

/** Asked once, where it stands: what it does in Production can't be taken back. */
function Sure({ last, run, close }: { last?: number; run: () => void; close: () => void }) {
  const no = useRef<HTMLButtonElement>(null);
  useEffect(() => no.current?.focus(), []);
  return (
    <div
      className="ap-sure"
      role="group"
      aria-label="Run it now"
      onKeyDown={(e) => {
        // The key that opened it, still held, answers nothing.
        if (e.key === "Escape" || (e.repeat && (e.key === "Enter" || e.key === " "))) e.preventDefault();
        if (e.key === "Escape") close();
      }}
    >
      <p>Run it in Production now? {last ? `It last ran ${small(dayAt(last)).replace(", ", " at ")}.` : "It didn't run yet."}</p>
      <Button data-main="" onClick={run}>
        Run now
      </Button>
      <Button ref={no} onClick={close}>
        Cancel
      </Button>
    </div>
  );
}

/** What's due next, or why it isn't. */
function nextOf({ set, state }: Row, desk: Desk) {
  const env = desk.app.env.value!;
  if (!state) return undefined;
  if (env.ephemeral || env.paused || env.scheduled === false || !state.next_run_at) return "Not by itself here";
  return `Next ${small(dayAt(state.next_run_at))}${set && asBefore(set, state) ? ", as before" : ""}`;
}

function OneSchedule({ desk, doing, row }: { desk: Desk; doing: Doing; row: Row }) {
  const { app, asked, go, rights } = desk;
  const { set, state, runs } = row;
  const open = asked.item === row.name;
  const [busy, wait] = useState(false);
  const [asking, ask] = useState(false);
  const main = useRef<HTMLButtonElement>(null);
  const going = runs.find((r) => r.status === "running");
  const now = useNow(going ? 1000 : null);
  const last = runs[0];
  const call = state?.last_call;
  const waits = app.pending.value?.run?.includes("schedules");
  const calling = !!state?.calling;
  const missed = !!call && !(call.status && call.status < 400);
  const went = call ? (missed ? undefined : "succeeded") : (last ?? state?.last)?.status;
  const command = set?.command ?? last?.command;
  // Only a server that says when it's live runs one by its name. An older one runs its command, and can't call a path.
  const byName = !!state?.schedule;
  const run = async () => {
    ask(false);
    wait(true);
    await app.act("job", "Couldn't run it", () => (byName ? doing.now(row.name) : doing.run({ command: command!, timeout_s: set?.timeout_s, cpu: set?.cpu, memory_mb: set?.memory_mb }, row.name)));
    wait(false);
  };
  // An answer to a call is news nobody sends.
  const { again, at } = app.env;
  useEffect(() => {
    if (!calling) return;
    const t = setTimeout(() => void again(), 2000);
    return () => clearTimeout(t);
  }, [calling, again, at]);
  return (
    <li data-open={open || undefined} data-tone={!calling && (toneOf(last) === "failed" || missed) ? "bad" : undefined}>
      <div>
        <i className="ap-dot" data-tone={calling ? "starting" : went === "succeeded" ? "online" : missed ? "failed" : toneOf(last ?? state?.last ?? undefined)} />
        <button type="button" className="ap-what" aria-expanded={open} onClick={() => go({ item: open ? null : row.name, run: null })}>
          <strong>{row.name}</strong>
          <code title={set?.path ?? command}>{set?.path ? `GET ${set.path}` : command}</code>
        </button>
        <span className="ap-times">
          <b>{set ? oftenOf(set.schedule, set.timezone) : waits ? "Not in the settings" : "Set in its code"}</b>
          {state && <span>{nextOf(row, desk)}</span>}
        </span>
        <Bars runs={runs} />
        <span className="ap-went">
          {!state ? null : calling ? (
            <b>Calling it</b>
          ) : call ? (
            <>
              <b>{call.status ? `Answered ${call.status}` : "No answer"}</b>
              <At ms={call.at}>{dayAt(call.at)}</At>
            </>
          ) : last ? (
            <>
              <b>{wentOf(last)}</b>
              {last.finished_at ? <At ms={last.started_at}>{`${dayAt(last.started_at)}, ${span(last.finished_at - last.started_at)}`}</At> : <span>{span(now - last.started_at)}</span>}
            </>
          ) : state?.last ? (
            <>
              <b>{wentOf(state.last)}</b>
              <At ms={state.last.started_at}>{dayAt(state.last.started_at)}</At>
            </>
          ) : (
            <span>Didn&apos;t run yet</span>
          )}
        </span>
        <span className="ap-do">
          {!state ? (
            <span>From the next deploy</span>
          ) : going
            ? rights.deploy && (
                <Button disabled={!!app.acting} onClick={() => void doing.stop("job", going.id)}>
                  {app.acting === "stop:" + going.id ? "Stopping…" : "Stop"}
                </Button>
              )
            : (byName ? rights.deploy : rights.run && command) && (
                <Button ref={main} disabled={!!app.acting || calling || asking || app.env.value?.paused} onClick={() => (app.name === PRODUCTION ? ask(true) : void run())}>
                  {busy ? "One moment…" : calling ? "Calling…" : "Run now"}
                </Button>
              )}
        </span>
      </div>
      {asking && <Sure last={call?.at ?? last?.started_at ?? state?.last?.started_at} run={() => void run()} close={() => (ask(false), requestAnimationFrame(() => main.current?.focus()))} />}
      {open && (
        <div className="ap-within">
          {set?.path ? (
            <Called desk={desk} row={row} />
          ) : runs.length ? (
            <section>
              <h3>Runs</h3>
              <List desk={desk} doing={doing} kind="job" runs={runs} open={asked.run} pick={(id) => go({ run: id })} few />
            </section>
          ) : null}
          {set ? <How desk={desk} doing={doing} s={set} live={!!state} /> : <p className="ap-none">{waits ? "It isn't in the settings. It goes with the next deploy, unless its code sets it." : "Its code sets it, in roll.toml or vercel.json, so it's changed there."}</p>}
        </div>
      )}
    </li>
  );
}

/** Only how the last call went is kept. */
function Called({ desk, row: { set, state } }: { desk: Desk; row: Row }) {
  const call = state?.last_call;
  if (state?.calling) return <p className="ap-none">roll is asking for it now. What it answers comes here.</p>;
  if (!call) return <p className="ap-none">roll asks for {set!.path} when it&apos;s time. It wasn&apos;t asked for yet.</p>;
  return (
    <div className="ap-line">
      <span>{call.error ? `${call.error}.` : `It answered ${call.status} in ${call.ms} ms.`}</span>
      <Button onClick={() => desk.go({ place: "logs", show: "requests", end: String(call.at + call.ms + 2000) })}>See its requests then</Button>
    </div>
  );
}

const clean = <T extends object>(o: T) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined && v !== null)) as T;
/** When and how one runs, each part changed where it stands. */
function How({ desk, doing, s, live }: { desk: Desk; doing: Doing; s: Scheduled; live: boolean }) {
  const { rights, app } = desk;
  const run = app.service.value!.run;
  const may = rights.service;
  const change = (to: { [K in keyof Scheduled]?: Scheduled[K] | null }) => doing.change(clean({ ...s, ...to }) as Scheduled);
  return (
    <Folded title="When and how it runs">
      <Text name="When" hint={neverComes(s.schedule) ? "It never runs: no date is like that." : oftenOf(s.schedule, s.timezone)} may={may} value={s.schedule} none="0 9 * * *" wrong={wrongTimes} save={(v) => v && change({ schedule: v })} />
      <Text name="Time zone" may={may} value={s.timezone} none="UTC" wrong={wrongZone} save={(timezone) => change({ timezone })} />
      {s.path ? <Text name="What it calls" may={may} value={s.path} none="/api/cron" wrong={(v) => (looksLikePath(v) ? undefined : "It starts with /")} save={(v) => v && change({ path: v })} /> : <Text name="Command" may={may} value={s.command} none="npm run report" save={(v) => v && change({ command: v })} />}
      <Count name="At most" may={may} value={s.timeout_s && Math.round(s.timeout_s / 6) / 10} unit="minutes" none={s.path ? "5 minutes" : "60 minutes"} most={1440} set={(n) => change({ timeout_s: n && n * 60 })} />
      {!s.path && (
        <>
          <Count name="CPU" may={may} value={s.cpu} unit="CPU" none={`${run.cpu}, as the app`} most={8} set={(cpu) => change({ cpu })} />
          <Count name="Memory" may={may} value={s.memory_mb} unit="MB" none={`${memory(run.memory_mb)}, as the app`} least={256} most={16_384} set={(memory_mb) => change({ memory_mb })} />
        </>
      )}
      {may && (
        <Setting
          control={
            <button type="button" className="ls-button" onClick={() => void doing.remove(s, live)}>
              Take it off the schedule
            </button>
          }
        />
      )}
    </Folded>
  );
}

type ListProps = { desk: Desk; doing: Doing; kind: "job" | "run"; runs: readonly Ran[]; open?: string; pick: (id: string | null) => void; /** Puts a command in the field again. */ again?: (command: string) => void; /** Under something else: only the newest at first. */ few?: boolean };
/** Runs, a line each, the newest first. One that's open shows what it printed. */
export function List({ desk, doing, kind, runs, open, pick, again, few }: ListProps) {
  const [all, setAll] = useState(false);
  const first = few ? 5 : 12;
  const deep = runs.findIndex((r) => r.id === open);
  const by = few || kind === "run" ? "when" : "command";
  const shown = all || deep >= first ? runs : runs.slice(0, first);
  return (
    <>
      <ul className="ap-ran" data-few={few || undefined}>
        {shown.map((r) => (
          <One key={r.id} {...{ desk, doing, kind, r, again, by }} open={open === r.id} pick={pick} />
        ))}
      </ul>
      {runs.length > shown.length && <Button onClick={() => setAll(true)}>{runs.length - shown.length} before these</Button>}
    </>
  );
}

function One({ desk, doing, kind, r, by, open, pick, again }: Omit<ListProps, "runs" | "few" | "open"> & { r: Ran; open: boolean; /** What it's told from the others by. */ by: "when" | "command" }) {
  const { app, rights, visit } = desk;
  const running = r.status === "running";
  const now = useNow(running ? 1000 : null);
  const took = (r.finished_at ?? now) - r.started_at;
  const all = app.deploys.value ?? [];
  const of = all.find((d) => d.id === r.deployment);
  const copies = [
    (r.tasks ?? 1) > 1 && `${r.tasks} copies${r.parallelism && r.parallelism < r.tasks! ? `, ${r.parallelism} at once` : ""}`,
    (r.retries ?? 0) > 0 && `tried again up to ${r.retries === 1 ? "once" : `${r.retries} times`}`,
  ].filter(Boolean);
  return (
    <li data-open={open || undefined} data-tone={isBad(r) ? "bad" : undefined}>
      <div>
        <i className="ap-dot" data-tone={toneOf(r)} />
        <button type="button" className="ap-what" aria-expanded={open} onClick={() => pick(open ? null : r.id)}>
          {by === "command" ? <code title={r.command}>{r.command}</code> : <strong>{dayAt(r.started_at)}</strong>}
          {(r.attempt ?? 1) > 1 && <small>Try {r.attempt}</small>}
        </button>
        <span className="ap-went">
          <b>{wentOf(r)}</b>
          <span>{r.status === "skipped" ? "The one before it still ran" : by === "when" || running ? span(took) : `${dayAt(r.started_at)}, ${span(took)}`}</span>
        </span>
        <span className="ap-do">
          {running && rights.deploy && (
            <Button disabled={!!app.acting} onClick={() => void doing.stop(kind, r.id)}>
              {app.acting === "stop:" + r.id ? "Stopping…" : "Stop"}
            </Button>
          )}
          {!running && !open && <ChevronRight />}
        </span>
      </div>
      {open && (
        <div className="ap-within">
          {r.status === "skipped" ? <p className="ap-none">It was due while the one before it still ran, so it was left out.</p> : <Output desk={desk} kind={kind} r={r} what={kind === "job" ? "See what a command printed" : "See what a run printed"} />}
          <div className="ap-line">
            {again && r.command && !running && <Button onClick={() => again(r.command!)}>Use it again</Button>}
            {of && (
              <span>
                With <button type="button" onClick={() => visit("deployments", { item: of.id })}>{titleOf(of, all).title}</button>
              </span>
            )}
            {r.actor && calledBy(desk.who(r.actor)) && <span>By {calledBy(desk.who(r.actor))}</span>}
            {copies.length > 0 && <span>{copies.join(", ")}</span>}
          </div>
        </div>
      )}
    </li>
  );
}
