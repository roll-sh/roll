import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ArrowLeft, ArrowRight, CopyPlus, RotateCcw, Undo2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type Backup, type EnvironmentSummary, type Run, type VolumeWork } from "@/lib/apps-api";
import { env as envPath, PRODUCTION } from "@/lib/apps-services";
import { NoAnswer } from "@/lib/in-time";
import { useKnown } from "@/lib/known";
import { sizeOf } from "../chart";
import { PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { Pick } from "../settings";
import { Button, Failed, Heard, Lost, Say, Wait } from "../states";
import { clockAt, dateAt } from "../trace";
import { failedOf, goesOf, goingOn, heldUp, justEnded, nextOf, often, USUAL, whysOf, within, type Why } from "./backups-model";
import { bareEnv, calledBy, type Env, type Who } from "./data";
import type { Desk } from "./desk";
import { At, Environments } from "./parts";
import { ago, dayAt, dayOf, envName, refusalOf, sentence } from "./words";
import "./backups.css";

type Volume = NonNullable<Run["volume"]>;
const on = (ms: number) => within(dayAt(ms));
const sized = (bytes: number) => sizeOf(bytes).join(" ");
const dotted = (why: string) => sentence(why).replace(/([^.!?])$/, "$1.");

/** The files on its disk as they were: restored here, or copied to another environment. */
export function Backups({ desk }: { desk: Desk }) {
  const { app, rights } = desk;
  const { value: all } = app.backups;
  const { volume } = app.service.value!.run;
  if (!volume) return null;
  return (
    <div className="ap-page ab">
      <PlaceTools of={<Environments desk={desk} />}>
        {rights.deploy && !!all?.length && <BackUp desk={desk} />}
      </PlaceTools>
      <Heard of={app.env} what="this environment">
        {(env) => (all?.length ? <Past key={env.name} desk={desk} env={env} all={all} volume={volume} /> : <None desk={desk} env={env} volume={volume} />)}
      </Heard>
    </div>
  );
}

function BackUp({ desk: { app, act }, main }: { desk: Desk; main?: boolean }) {
  const going = goingOn(app.env.value?.volume_work);
  return (
    <Button data-main={main ? "" : undefined} disabled={!!app.acting || !!going} onClick={() => void act.backUp()}>
      {app.acting === "backup" || going === "backup" ? "Backing up…" : "Back up now"}
    </Button>
  );
}

function None({ desk, env, volume }: { desk: Desk; env: Env; volume: Volume }) {
  const { app, rights } = desk;
  const { backups, service } = app;
  const { every_hours } = volume.backups ?? USUAL;
  if (!backups.value) {
    if (!backups.error) return <Wait />;
    if (/object storage/.test(backups.error.message)) return <Say title="Backups are off here">This roll has nowhere to keep them. Whoever runs it can change that.</Say>;
    return <Failed what="its backups" error={backups.error} again={backups.again} />;
  }
  if (service.value!.template && env.ephemeral) return <Say title="A preview's data isn't backed up">It goes with the preview.</Say>;
  if (!env.active) return <Say title="Nothing to back up yet">{`${envName(env.name)} has files once it's deployed.`}</Say>;
  const failed = failedOf(app.events.value ?? [], env.name, 0, env.volume_work);
  return (
    <Say title={failed ? "It couldn't be backed up" : "No backup yet"} action={rights.deploy && <BackUp desk={desk} main />}>
      {failed ? `${dotted(failed.why)}${every_hours ? " roll tries again every hour." : ""}` : every_hours ? `roll copies ${volume.mount} ${often(every_hours)}. The first copy comes within the hour.` : `${volume.mount} is only copied when somebody asks for it.`}
    </Say>
  );
}

function Past({ desk, env, all, volume }: { desk: Desk; env: Env; all: readonly Backup[]; volume: Volume }) {
  const { app, asked, go, rights, visit } = desk;
  const { every_hours, keep } = volume.backups ?? USUAL;
  const events = app.events.value;
  const whys = useMemo(() => whysOf(events ?? [], env.name), [events, env.name]);
  const failed = failedOf(events ?? [], env.name, all[0].at, env.volume_work);
  const at = Math.max(0, all.findIndex((b) => b.id === asked.item));
  const b = all[at];
  const why = said(whys.get(b.id), desk);
  const next = nextOf(all[0].at, every_hours, Date.now());
  const goes = goesOf(all, keep);
  const choose = (i: number) => go({ item: i ? all[i].id : null }, true);
  return (
    <>
      {!!asked.item && all[at].id !== asked.item && <Lost clear={() => go({ item: null }, true)}>That backup isn&apos;t kept any more. This is the newest one.</Lost>}
      {failed && (
        <section className="ap-needs">
          <article data-bad="" role="alert">
            <i />
            <div>
              <strong>The last backup failed</strong>
              <p>{`${dayAt(failed.at)}. ${dotted(failed.why)} The one from ${on(all[0].at)} is still there.`}</p>
            </div>
          </article>
        </section>
      )}
      <header className="ab-one">
        <h2>
          Files from <At ms={b.at}>{on(b.at)}</At>
        </h2>
        <p className="ap-line">
          <span>{ago(b.at)}</span>
          <span>{sized(b.size)}</span>
          {why && <span>{why}</span>}
        </p>
        {all.length > 1 && (
          <span className="ab-steps">
            <button type="button" aria-label="The one before" disabled={at === all.length - 1} onClick={() => choose(at + 1)}>
              <ArrowLeft />
            </button>
            <button type="button" aria-label="The one after" disabled={!at} onClick={() => choose(at - 1)}>
              <ArrowRight />
            </button>
          </span>
        )}
      </header>
      <Strip all={all} at={at} choose={choose} />
      <p className="ab-kept">
        {every_hours ? `${volume.mount} is copied ${often(every_hours)}, and the newest ${keep === 1 ? "one is" : `${keep} are`} kept.` : `${volume.mount} is only copied when somebody asks for it, and the newest ${keep === 1 ? "one is" : `${keep} are`} kept.`}
        {!!next && !failed && ` The next copy comes ${next - Date.now() < 3_600_000 ? "within the hour" : on(next)}.`}
        {rights.service && (
          <button type="button" onClick={() => visit("settings", { item: "disk" })}>
            Change it
          </button>
        )}
      </p>
      <Ways desk={desk} env={env} b={b} keep={keep} goes={goes} mount={volume.mount} />
    </>
  );
}

/** Who it was, in a sentence. An open roll names nobody: that isn't roll doing it by itself. */
const personOf = (w: Who) => (w.kind === "roll" ? "" : calledBy(w));
/** Who made it, or what it was made before. */
function said(why: Why | undefined, { who }: Desk) {
  if (!why) return undefined;
  const by = personOf(who(why.by));
  if (!("before" in why)) return `Made by ${by || "hand"}`;
  return `${why.from ? `What it had before ${envName(why.from)}'s files were copied here` : `What it had before it was restored to ${on(Number(why.before))}`}${by && `, by ${by}`}`;
}

/** What stands under the bars. With room for all: the day, and the time where that day has one already. Else the first of a day, and the newest at the end. */
function daysOf(all: readonly Backup[]) {
  const name = (b: Backup) => (dayOf(b.at) === "Today" ? "Today" : dateAt(b.at / 1000));
  if (all.length <= 14) return new Map(all.map((b, i) => [b.id, all[i + 1] && name(all[i + 1]) === name(b) ? clockAt(b.at / 1000) : name(b)]));
  const last = name(all[0]);
  const first = all.filter((b, i) => name(b) !== last && (!all[i + 1] || name(all[i + 1]) !== name(b)));
  const every = Math.ceil(first.length / 7);
  return new Map([[all[0].id, last], ...first.filter((_, i) => i % every === 0).map((b) => [b.id, name(b)] as const)]);
}

/** The oldest on the left. As high as it's large. */
function Strip({ all, at, choose }: { all: readonly Backup[]; at: number; choose: (i: number) => void }) {
  const row = useRef<HTMLDivElement>(null);
  const most = Math.max(...all.map((b) => b.size), 1);
  // What was there when it was opened stands still; one that's made comes up.
  const [there] = useState(() => new Set(all.map((b) => b.id)));
  const names = useMemo(() => daysOf(all), [all]);
  const move = (e: KeyboardEvent) => {
    const to = { ArrowLeft: at + 1, ArrowDown: at + 1, ArrowRight: at - 1, ArrowUp: at - 1, Home: all.length - 1, End: 0 }[e.key];
    if (to === undefined || !all[to]) return;
    e.preventDefault();
    choose(to);
    row.current?.querySelector<HTMLElement>(`[data-id="${all[to].id}"]`)?.focus();
  };
  return (
    <div className="ab-strip" role="radiogroup" aria-label="Which backup" data-days={all.length > 14 || undefined} ref={row} onKeyDown={move}>
      {all
        .map((b, i) => (
          <button key={b.id} type="button" role="radio" aria-checked={i === at} aria-label={`${dayAt(b.at)}, ${sized(b.size)}`} title={dayAt(b.at)} tabIndex={i === at ? 0 : -1} data-id={b.id} data-fresh={!there.has(b.id) || undefined} style={{ "--part": Math.max(0.12, b.size / most) } as React.CSSProperties} onClick={() => choose(i)}>
            <i />
            {names.has(b.id) && <span>{names.get(b.id)}</span>}
          </button>
        ))
        .reverse()}
    </div>
  );
}

type WaysProps = { desk: Desk; env: Env; b: Backup; /** How many stay, and which one goes when another is made. */ keep: number; goes?: Backup; mount: string };
/** Restores one, or copies it somewhere. The server does it by itself and says how it goes, so whoever opens the page sees it. */
function Ways({ desk, env, b, keep, goes, mount }: WaysProps) {
  const { app, act, can, rights, workOf } = desk;
  const service = app.service.value!;
  const here = envName(env.name);
  // Either replaces what's there; copied, they show what's in them too.
  const may = (to: string) => can.in({ name: to }).manage && (to === env.name || (rights.values && (to !== PRODUCTION || can.in({ name: to }).contents)));
  const others = service.environments.filter((e) => e.name !== env.name && may(e.name)).sort((a, z) => order(a) - order(z));
  const [chosen, choose] = useState<string>();
  const to = others.find((e) => e.name === chosen) ?? others[0];
  // It says what goes on there, and a preview's whether anything may be copied to it.
  const [soon, setSoon] = useState(false);
  const other = useKnown<Env>(to ? envPath(app.id, to.name) : null, { every: soon ? 2_000 : 30_000, read: () => appsApi.environment(app.id, to!.name).then(bareEnv) });
  const refused = other.value?.restore_refused;
  const own = workOf(env);
  const theirs = other.value && workOf(other.value);
  useEffect(() => setSoon(!!goingOn(theirs)), [theirs]);
  /** Asked for, until the server says it began, or why it doesn't. */
  const [asked, ask] = useState<{ to: string; why?: string }>();
  const [undone, setUndone] = useState<string>();
  const start = async (on: string, backup: string, from?: string) => {
    ask({ to: on });
    try {
      const work = await act.restore(on, backup, from);
      ask(undefined);
      if (work.finished_at) void other.again();
      return work.id;
    } catch (e) {
      ask(e instanceof NoAnswer ? undefined : { to: on, why: dotted(refusalOf(e)) });
      // It may have begun all the same.
      void app.again();
      void other.again();
    }
  };
  const asking = !!asked && !asked.why;
  const busy = asking || !!goingOn(own);
  const full = asking || !!goingOn(theirs);
  const now = Date.now();
  const went = [{ to: env, work: own }, { to: other.value, work: theirs?.from === env.name || theirs?.id === undone ? theirs : undefined }]
    .flatMap(({ to, work }) => (to && justEnded(work, now) && !work!.error ? [{ to, work: work! }] : []))
    .sort((a, z) => z.work.finished_at! - a.work.finished_at!)[0];
  const web = service.run.type === "web";
  const keeps = !(service.template && to?.ephemeral);
  const lost = goes && goes.id !== b.id && !busy ? ` ${keep === 1 ? "One is" : `${keep} are`} kept, so the one from ${on(goes.at)} goes then.` : "";
  const stops = web ? "Nobody gets an answer" : "It doesn't run";
  const back = async () => {
    if (!(await confirmAction(`Restore ${here}'s files to ${on(b.at)}? What was written since then is gone from ${mount}. What's there now is backed up first, so you can undo this. If that fails, nothing changes. ${stops} until it's done.`, { action: "Restore", word: env.name }))) return;
    // Another one comes in front of it, and this one stays the one that's shown.
    desk.go({ item: b.id }, true);
    void start(env.name, b.id);
  };
  const over = async () => {
    const name = envName(to!.name);
    if (await confirmAction(`Copy these files to ${name}? They replace what ${name} has in ${mount}${keeps ? ", which is backed up first" : ", which isn't kept"}. Whoever can open ${name} can then read them. ${stops} there until it's done.`, { action: "Copy", danger: !keeps, word: keeps && to!.name !== PRODUCTION ? undefined : to!.name })) void start(to!.name, b.id, env.name);
  };
  const undo = async ({ to: { name }, work }: Ended) => {
    if (await confirmAction(`Give ${envName(name)} back what it had? What was written since ${on(work.finished_at!)} is gone from ${mount}. What's there now is backed up first. ${stops}${name === env.name ? "" : " there"} until it's done.`, { action: "Undo it", word: name })) void start(name, work.before!).then(setUndone);
  };
  return (
    <>
      <div className="ab-ways">
        <section>
          <h2>Restore to {here}</h2>
          <p>
            {env.restore_refused ? `${dotted(env.restore_refused)} So nothing is restored here.` : `What's there now is backed up first, so you can undo it.${lost}`}
            {!env.restore_refused && service.template && " The server keeps the password it has."}
          </p>
          {!env.restore_refused &&
            (may(env.name) ? (
              <Button disabled={busy || !!app.acting} onClick={() => void back()}>
                <RotateCcw />
                {goingOn(own) === "restore" ? "Restoring…" : asked?.to === env.name && asking ? "One moment…" : "Restore"}
              </Button>
            ) : (
              <small>
                Only admins can. <AskAdmins environment={{ name: env.name }} />
              </small>
            ))}
          <Told desk={desk} work={own} why={asked?.to === env.name ? asked.why : undefined} />
        </section>
        {to && (
          <section>
            <h2>Copy to another environment</h2>
            <p>{refused ? `${dotted(refused)} So nothing is copied to ${envName(to.name)}.` : `${here} stays as it is.${keeps ? ` What ${envName(to.name)} has now is backed up first.` : ` What ${envName(to.name)} has now isn't kept.`}${service.template ? " Its server keeps its own password." : ""}`}</p>
            <div>
              {others.length > 1 && <Pick label="Which environment" value={to.name} options={others.map((e) => [e.name, envName(e.name)] as const)} onChange={choose} />}
              {!refused && (
                <Button disabled={full || !!app.acting} onClick={() => void over()}>
                  <CopyPlus />
                  {goingOn(theirs) === "restore" ? "Copying…" : asked?.to === to.name && asking ? "One moment…" : "Copy"}
                </Button>
              )}
            </div>
            <Told desk={desk} work={goingOn(theirs) || theirs?.from === env.name ? theirs : undefined} why={asked?.to === to.name ? asked.why : undefined} copied />
          </section>
        )}
      </div>
      {went && <Went desk={desk} of={went} undone={went.work.id === undone} undo={may(went.to.name) && !busy && !full ? () => void undo(went) : undefined} />}
    </>
  );
}
/** Where trying something out hurts nobody comes first. */
const order = (e: EnvironmentSummary) => (e.name === PRODUCTION ? 2 : e.ephemeral ? 1 : 0);

/** How it goes, under the button that began it. */
function Told({ desk: { app, who }, work, why, copied }: { desk: Desk; work?: VolumeWork; /** It didn't begin. */ why?: string; copied?: boolean }) {
  const going = goingOn(work);
  if (work && going && work.stuck)
    return (
      <p role="alert" className="ab-not">
        They can&apos;t be put in place{copied ? " there" : ""} yet. {heldUp(work.stuck.since)}
      </p>
    );
  if (work && going) {
    const w = who(work.actor);
    const by = personOf(w) && !w.me ? `${w.name} started it ${ago(work.started_at)}. ` : "";
    return (
      <p role="status" className="ab-going">
        {going === "backup" ? "Its files are being backed up. After that they can be replaced." : `${by}${app.service.value!.run.type === "web" ? "Nobody gets an answer" : "It doesn't run"}${copied ? " there" : ""} until it's done. You can leave, it goes on.`}
      </p>
    );
  }
  const failed = why ?? justEnded(work, Date.now())?.error;
  if (!failed) return null;
  return (
    <p role="alert" className="ab-not">
      {(why ? copied : work!.from) ? "They weren't copied." : "They weren't restored."} {dotted(failed)}
    </p>
  );
}

type Ended = { to: Env; work: VolumeWork };
/** What the last restore came to, and the way back. */
function Went({ desk, of: { to: env, work }, undone, undo }: { desk: Desk; of: Ended; undone: boolean; undo?: () => void }) {
  const { app, choose, who } = desk;
  const { backup, from, before, actor, finished_at } = work;
  const by = who(actor);
  const name = envName(env.name);
  const when = on(Number(backup));
  return (
    <section className="ab-went" role="status">
      <div>
        <h2>{undone ? `${name} has what it had before` : from ? `${envName(from)}'s files from ${when} are copied to ${name}` : `${name}'s files are restored to ${when}`}</h2>
        <p>{[personOf(by) && !by.me && `By ${by.name}, ${ago(finished_at!)}.`, before && !undone && "What it had until then is kept as a backup.", app.service.value!.run.type === "web" && env.state === "stopped" && "It starts at the next visit."].filter(Boolean).join(" ")}</p>
      </div>
      {env.name !== app.name && <Button onClick={() => choose(env.name)}>Open {name}</Button>}
      {before && !undone && undo && (
        <Button disabled={!!app.acting} onClick={undo}>
          <Undo2 />
          Undo
        </Button>
      )}
    </section>
  );
}
