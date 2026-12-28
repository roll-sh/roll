import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronRight, CircleAlert, Undo2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { codeApi, type Change, type Repo } from "@/lib/code-api";
import { remoteHost } from "@/lib/hosts";
import { blockerCopy } from "@/lib/queue-blockers";
import { Unreachable } from "@/lib/roll-api";
import { ago } from "@/lib/time";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { Button } from "../states";
import { addPull, changePull, type App, type Deploy, type Pull, type Repository } from "./data";
import { laneOf, landingAt, landingsOf, redFrom, type Broken, type Landing } from "./landings";
import { landingHref, Line, useNames, Who } from "./line";
import { ActivityChart, Checks, WhoLanded } from "./activity-chart";
import { Revert } from "./revert";
import { lasting, listed, spans, standingOf, when, type Span } from "./words";

/** Now, near enough for "2 minutes ago". */
export function useNow() {
  const [now, set] = useState(() => Math.floor(Date.now() / 1000));
  useEffect(() => {
    const id = setInterval(() => set(Math.floor(Date.now() / 1000)), 30_000);
    return () => clearInterval(id);
  }, []);
  return now;
}
/** The shortest time in which something landed: a day, unless the last landing is longer ago. */
export function spanOf(log: Repository["log"]["value"], landed: Repository["landed"]["value"]): Span | undefined {
  if (!log || !landed) return;
  const last = Date.now() / 1000 - (landingsOf(log, landed)[0]?.at ?? 0);
  return last < spans["24h"] ? "24h" : last < spans["7d"] ? "7d" : "30d";
}

type Props = {
  repo: Repo;
  all: Repository;
  apps: readonly App[] | undefined;
  deploys: ReadonlyMap<string, readonly Deploy[]>;
  usual: Span;
  is: "red" | "green" | undefined;
  /** May land and revert here. */
  writes: boolean;
};
/** What happened to it: how much landed, by whom and how fast, which of it each app runs, and how its checks do. */
export function Landings({ repo, all, apps, deploys, usual, is, writes }: Props) {
  const { asked, go, link } = usePageAddress();
  const now = useNow();
  const names = useNames();
  const ref = repo.full_name;
  const span = (Object.keys(spans) as Span[]).find((s) => s === asked.range) ?? usual;
  const past = asked.to && /^\d{9,11}$/.test(asked.to) && Number(asked.to) < now - 60 ? Number(asked.to) : undefined;
  const end = past ?? now;
  const log = all.allLog.value ?? all.log.value!;
  const pulls = all.allLanded.value ?? all.landed.value!;
  const landings = useMemo(() => landingsOf(log, pulls), [log, pulls]);
  const lanes = useMemo(() => (apps ?? []).map((a) => laneOf(a, deploys.get(a.id), landings)), [apps, deploys, landings]);
  const inside = useMemo(() => landings.filter((l) => l.at > end - spans[span] && l.at <= end), [landings, end, span]);
  const within = inside.length;
  // What was read ends inside the window: there's more than what's counted.
  const cut = log.length >= 100 && (landings.at(-1)?.at ?? 0) > end - spans[span];
  const broken = all.broken.value?.[0];
  const red = redFrom(all.broken.value ?? [], landings);
  const queue = repo.land_policy === "queue" ? (all.queue.value?.entries ?? []) : null;
  const last = landings[0];
  const shown = inside.slice(0, 40);
  return (
    <div className="rr">
      <div className="rr-controls">
        <h2>
          {within ? `${within}${cut ? "+" : ""} landed` : "Nothing landed"} in {lasting[span]}
          {past && <small> until {when(past, now)}</small>}
        </h2>
        <div role="group" aria-label="How far back">
          {past && (
            <button className="rp-place" onClick={() => go({ to: null })}>
              Back to now
            </button>
          )}
          {(Object.keys(spans) as Span[]).map((s) => (
            <button key={s} className="rp-place" aria-pressed={s === span} onClick={() => go({ range: s === usual ? null : s, to: null })}>
              {s}
            </button>
          ))}
        </div>
      </div>
      <Trouble repo={repo} all={all} landings={landings} lanes={lanes} writes={writes} now={now} />
      <ActivityChart landings={landings} pulls={pulls} lanes={lanes} span={span} end={end} live={!past} cut={cut} />
      {(lanes.length > 0 || queue) && (
        <section className="rr-under">
          <div className="rr-title">
            <h2>{lanes.length ? `From ${repo.default_branch} to your apps` : `On ${repo.default_branch}`}</h2>
          </div>
          <Line
            of={ref}
            main={repo.default_branch}
            says={past ? "" : is === "red" ? <em>{fails(broken?.checks)}</em> : is === "green" ? "Checks pass" : last ? (last.exact ? `Last landing ${ago(last.at, now)}` : `${last.who} pushed last`) : ""}
            landings={landings}
            red={red && { ...red, checks: broken!.checks }}
            lanes={lanes}
            appHref={(id) => link({ card: "service:" + id, place: null, range: null, to: null })}
            queue={queue}
            span={span}
            end={end}
            live={!past}
          />
        </section>
      )}
      {apps?.length === 0 && <p className="rr-quiet rr-none">No app in this project is built from this repository. One that is shows here which landings it runs.</p>}
      <div className="rr-under rr-split">
        <section>
          <div className="rr-title">
            <h2>Landed</h2>
            <Link className="rp-place" href={`/${ref}/commits`}>
              All
              <ChevronRight />
            </Link>
          </div>
          {!shown.length && <p className="rr-quiet">Nothing landed in {lasting[span]}. Look further back for what did.</p>}
          <ul className="rr-list">
            {shown.map((l) => (
              <li key={l.id}>
                <Who name={l.who} bot={l.bot} />
                <Link href={landingHref(ref, l)}>
                  <strong>{l.title}</strong>
                  <span>
                    {l.pull && `#${l.pull.number} `}
                    {names.landed(l)}, {l.exact ? ago(l.at, now) : `pushed to ${repo.default_branch}`}
                  </span>
                </Link>
                <span className="rr-went">{lanes.filter((lane) => lane.runs.some((r) => r.straight && r.landing?.id === l.id)).map((lane) => lane.app.name).join(", ")}</span>
              </li>
            ))}
          </ul>
        </section>
        <aside>
          <WhoLanded landed={inside} />
          <Checks of={ref} checks={all.ci.value?.checks} />
        </aside>
      </div>
    </div>
  );
}

type Lane = ReturnType<typeof laneOf>;
/** What's wrong with it, over the code as over what landed: main is red, its other home fell behind, nothing lands. */
export function Trouble({ repo, all, landings, lanes, writes, now }: { repo: Repo; all: Repository; landings: readonly Landing[]; lanes: readonly Lane[]; writes: boolean; now: number }) {
  const { go } = usePageAddress();
  const ref = repo.full_name;
  const broken = all.broken.value?.[0];
  const culprit = broken && landingAt(landings, broken.traced);
  return (
    <>
      {broken && <Red of={ref} main={repo.default_branch} head={repo.head!} broken={broken} more={all.broken.value!.length - 1} culprit={culprit} apps={lanes.filter((lane) => lane.runs.some((r) => r.straight && r.landing === culprit)).map((lane) => lane.app.name)} open={all.open.value} writes={writes} now={now} />}
      <Mirror repo={repo} settle={() => go({ place: "settings" })} />
      {all.queue.value?.paused && (
        <Note>
          <strong>The queue is paused</strong>
          <span>Nothing lands until somebody resumes it.</span>
          <Link className="rp-button" href={`/${ref}/queue`}>
            Open the queue
          </Link>
        </Note>
      )}
    </>
  );
}

const fails = (checks: readonly string[] = []) => (checks.length ? `${checks.slice(0, 2).join(" and ")} ${checks.length > 1 ? "fail" : "fails"}` : "A check fails");

function Note({ bad, children }: { bad?: boolean; children: ReactNode }) {
  return (
    <div className="rr-note" data-bad={bad || undefined} role="status">
      <CircleAlert />
      {children}
    </div>
  );
}

/** main is red: what fails, since when, and the way back. */
function Red({ of, main, head, broken, more, culprit, apps, open, writes, now }: { of: string; main: string; head: string; broken: Broken; more: number; culprit?: Landing; apps: readonly string[]; open?: readonly Pull[]; writes: boolean; now: number }) {
  const [asking, ask] = useState(false);
  // roll opens one itself once it knows what broke it.
  const [mine, made] = useState<number>();
  const revert = open?.find((c) => c.work_item === broken.id)?.number ?? mine;
  const { pull } = culprit ?? {};
  const { card } = useOpenCard();
  const opened = (c: Change) => {
    addPull(card.ref, c);
    made(c.number);
  };
  return (
    <Note bad>
      <strong>
        {fails(broken.checks)} on {main}
      </strong>
      <span>
        {culprit ? (
          <>
            since <b>{culprit.title}</b> {culprit.exact ? `landed, ${when(culprit.at, now)}` : `was pushed by ${culprit.who}`}
          </>
        ) : (
          `since ${when(broken.since, now)}`
        )}
        {more > 0 && `, and ${more} more`}
      </span>
      <Link className="rp-button" href={`/${of}/work/${broken.number}`}>
        See what failed
      </Link>
      {revert ? (
        <Link className="rp-button" data-main="" href={`/${of}/changes/${revert}`}>
          Open the revert
        </Link>
      ) : (
        writes &&
        pull && (
          <Button data-main="" onClick={() => ask(true)}>
            <Undo2 />
            Revert it
          </Button>
        )
      )}
      {writes && culprit && pull && <Revert of={of} main={main} head={head} landing={{ ...culprit, pull }} apps={apps} open={asking} close={() => ask(false)} made={opened} now={now} />}
    </Note>
  );
}

/** Where else it's kept, once that stops following. */
function Mirror({ repo, settle }: { repo: Repo; settle: () => void }) {
  const r = repo.remote;
  if (!r || (r.connected && r.mirror.state !== "paused" && r.mirror.state !== "error")) return null;
  const name = remoteHost(r);
  const [title, says] = !r.connected
    ? [`Disconnected from ${name}`, "It keeps landing here. Nothing goes there until it's connected again."]
    : r.mirror.state === "paused"
      ? [`Pushes to ${name} are paused`, r.mirror.error ?? `${name} and roll have different commits.`]
      : [`The last push to ${name} failed`, r.mirror.error ?? "roll keeps trying."];
  return (
    <Note bad={r.mirror.state !== "error"}>
      <strong>{title}</strong>
      <span>{says}</span>
      <Button onClick={settle}>Open settings</Button>
    </Note>
  );
}

type Doing = { busy?: string; wrong?: string };
/** What's open and what somebody can do about it, first what waits for whoever looks. */
export function Pulls({ repo, all, writes, now }: { repo: Repo; all: Repository; writes: boolean; now: number }) {
  const ref = repo.full_name;
  const { card } = useOpenCard();
  const [doing, set] = useState<Readonly<Record<string, Doing>>>({});
  const say = (id: string, d: Doing) => set((was) => ({ ...was, [id]: d }));
  const asked = new Set(all.mine.value);
  const open = all.open.value ?? [];
  const latest = useRef(all);
  latest.current = all;
  const hear = () => void Promise.all((["repo", "open", "landed", "log", "queue"] as const).map((w) => latest.current[w].again()));
  // What waits for whoever looks comes first; the rest as they moved last.
  const first = (c: Pull) => (asked.has(c.number) ? 0 : 1);
  const rows = [...open].sort((a, b) => first(a) - first(b)).slice(0, 5);
  const count = Math.max(repo.stats.open_changes, open.length);

  const run = async (c: Pull, busy: string, act: () => Promise<string | undefined>) => {
    say(c.id, { busy });
    try {
      say(c.id, { wrong: await act() });
    } catch (e) {
      say(c.id, { wrong: e instanceof Unreachable ? "Can't reach roll" : e instanceof Error ? e.message : String(e) });
    }
    hear();
  };
  const land = (c: Pull) =>
    run(c, "Landing…", async () => {
      const r = await codeApi.landChange(c.id);
      if (r.status === "landed") changePull(card.ref, c.id, () => null);
      if (r.status === "queued") changePull(card.ref, c.id, () => r.change);
      if (r.status === "conflict") return `Conflicts in ${r.paths.length === 1 ? r.paths[0] : `${r.paths.length} files`}`;
      if (r.status === "blocked") return r.blockers[0] ? blockerCopy(r.blockers[0]).title : r.error;
    });
  const unqueue = async (c: Pull) => {
    if (c.queue?.batch) {
      const { batch, entries } = all.queue.value ?? {};
      const others = batch?.changes.includes(c.id) ? entries!.filter((e) => e.change !== c.id && batch.changes.includes(e.change)).map((e) => `#${e.number}`) : [];
      const also = others.length > 3 ? [...others.slice(0, 3), `${others.length - 3} more`] : others;
      const start = also.length ? ` ${listed(also)} ${others.length > 1 ? "are" : "is"} tested together with it, and ${others.length > 1 ? "their" : "its"} test starts over.` : "";
      if (!(await confirmAction(`Take #${c.number} out of the queue? It's being tested right now, and that test is lost.${start} The pull request stays open.`, { action: "Take it out", danger: false }))) return;
    }
    await run(c, "Taking it out…", async () => {
      const now = await codeApi.dequeue(c.id);
      changePull(card.ref, c.id, () => now);
      return undefined;
    });
  };

  return (
    <section>
      <div className="rr-title">
        <h2>
          Open pull requests <small>{count || ""}</small>
        </h2>
        <Link className="rp-place" href={`/${ref}/changes`}>
          All
          <ChevronRight />
        </Link>
      </div>
      {all.open.value && !open.length && <p className="rr-quiet">None are open.</p>}
      {!all.open.value && all.open.error && <p className="rr-quiet">Couldn't read them: {all.open.error.message}</p>}
      <ul className="rr-list">
        {rows.map((c) => {
          const is = standingOf(c, all.mine.value && asked.has(c.number), repo.default_branch);
          const { busy, wrong } = doing[c.id] ?? {};
          const href = `/${ref}/changes/${c.number}`;
          return (
            <li key={c.id} title={wrong ?? is.says}>
              <Who name={c.author} bot={c.bot} />
              <Link href={href}>
                <strong>{c.title}</strong>
                <span>
                  #{c.number} ·{" "}
                  <span className="rr-is" data-tone={wrong ? "bad" : busy ? "busy" : is.tone} role={wrong ? "alert" : undefined}>
                    {wrong ?? busy ?? is.says}
                  </span>
                </span>
              </Link>
              {is.can === "review" ? (
                <Link className="rp-button" href={href}>
                  Review
                </Link>
              ) : is.can === "land" && writes ? (
                <Button disabled={!!busy} onClick={() => void land(c)}>
                  Land
                </Button>
              ) : is.can === "unqueue" && writes ? (
                <Button disabled={!!busy} onClick={() => void unqueue(c)}>
                  Take out
                </Button>
              ) : null}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
