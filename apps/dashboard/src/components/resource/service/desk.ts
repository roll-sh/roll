import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { appsApi, type DataRollback, type NewDeploy, type VolumeWork } from "@/lib/apps-api";
import { env as envPath, hostOf, mainEnvironment, PRODUCTION } from "@/lib/apps-services";
import { useSession } from "@/lib/accounts-session";
import { appLogo } from "@/lib/app-logo";
import { NoAnswer } from "@/lib/in-time";
import { setKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { proving, toDo } from "@/lib/reauth";
import { service as viewOf } from "@/lib/workspace-resources";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { confirmAction } from "@/components/confirm-dialog";
import { openEnvironment, openPromote } from "@/components/workspace/environment-open";
import { appsOf, makes, promotionOf } from "@/components/workspace/environments";
import { useMay } from "@/components/workspace/may";
import { problemsOf, take } from "@/components/workspace/team/problem";
import { Here, usePageAddress, type Change } from "../address";
import type { Can, PageCard } from "../page";
import { endedAs, goingOn } from "./backups-model";
import { useApp, usePeople, type App, type Deploy, type Env } from "./data";
import { packed, type Folder } from "./folder-files";
import { startsWithout } from "./links";
import { needsOf, sizeSaid, titleOf, type Do, type Need, type SizeField } from "./model";
import { useNow } from "./parts";
import { goesOn, pastStop } from "./stopped";
import { rightsOf } from "./rights";
import { envName, stamp } from "./words";

const TONE = { online: "good", idle: "quiet", off: "quiet", closed: "quiet", starting: "busy", failed: "bad", missing: "bad" } as const;

export type Desk = ReturnType<typeof useDesk>;
const BACK: Partial<Record<DataRollback["state"], string>> = { maintenance: "Closing it for visitors…", rewinding: "Taking the data back…", deploying: "Starting the older version…" };
/** What a roll back with the data put aside, where it can be opened and put back. */
export const keptOf = (b: DataRollback) => b.databases.flatMap((d) => (d.kept ? [{ kind: d.kind, ref: d.ref, name: d.backup ?? d.kept }] : []));
/** Going back with the data goes on by itself: followed until it's done, by whoever has the page open. */
function useDataBack({ id, name, env, again }: App, see?: (deploy: string) => void) {
  const [back, set] = useState<DataRollback>();
  const look = useRef(see);
  look.current = see;
  const closed = !!env.value?.maintenance;
  // Somebody else may have started it.
  useEffect(() => set(undefined), [id, name]);
  useEffect(() => {
    if (!closed) return;
    let gone = false;
    appsApi.dataRollback(id, name).then((b) => !gone && BACK[b.state] && set(b), () => {});
    return () => void (gone = true);
  }, [id, name, closed]);
  const going = back && BACK[back.state] ? back.id : undefined;
  useEffect(() => {
    if (!going) return;
    const timer = setInterval(
      () =>
        appsApi.dataRollback(id, name).then((b) => {
          if (b.id !== going) return;
          set(b);
          if (BACK[b.state]) return;
          void again();
          const made = b.deployment;
          if (b.state === "done") showNotice({ text: "It went back, with its data. What was written since is kept.", action: made && look.current && keptOf(b).length ? { label: "See where", run: () => look.current?.(made) } : undefined });
          else noticeFailed("Couldn't go back with the data", new Error(b.error ?? "It stopped on the way."));
        }, () => {}),
      1500,
    );
    return () => clearInterval(timer);
  }, [going, id, name, again]);
  return { going: going && back, start: set };
}

/** Longer than this without an answer, it's being done. */
const SOON = 2_000;
/** A backup or a restore goes on by itself. Whoever asked for it hears how it ended wherever they are on the page by then. */
export function useDisk({ id, name, env, show, act, again }: App, me: string | undefined, place: string | undefined, see: (backup: string | null) => void) {
  const mine = useRef<string>(undefined);
  /** Where they are when it's done, with what may be opened from there. Nothing once the page is closed. */
  const here = useRef<{ place?: string; see?: typeof see }>({});
  useEffect(() => {
    here.current = { place, see };
    return () => void (here.current = {});
  });
  /** What was asked for here, by the environment's path, where the answer is all the server says of it. */
  const [asked, setAsked] = useState<Readonly<Record<string, VolumeWork | undefined>>>({});
  const work = env.value?.volume_work;
  const going = !!goingOn(work);
  const went = useRef(going);
  useEffect(() => {
    // What it made or brought back is in the other reads.
    if (went.current && !going) void again();
    went.current = going;
  }, [going, again]);
  /** The place itself says it too. */
  const tell = useCallback((text: string) => {
    const { place, see } = here.current;
    if (place !== "backups") showNotice({ text, action: see && { label: "See them", run: () => see(null) } });
  }, []);
  useEffect(() => {
    if (!work?.finished_at || work.id !== mine.current) return;
    mine.current = undefined;
    const made = work.kind === "backup";
    if (made && !work.error && here.current.place === "backups") return here.current.see?.(null);
    if (!work.error) tell(`The files of ${envName(name)} are ${made ? "backed up" : "restored"}`);
    else if (here.current.place !== "backups") noticeFailed(made ? "Couldn't back it up" : "Couldn't restore its files", new Error(work.error));
  }, [work, name, tell]);
  return {
    /** What was done last with an environment's disk, or is being done. */
    workOf: (e: Env): VolumeWork | undefined => e.volume_work ?? asked[envPath(id, e.name)],
    backUp: async () => {
      const begun = await act("backup", "Couldn't back it up", () => appsApi.backUp(id, name));
      if (!begun) return;
      if ("kind" in begun) {
        mine.current = begun.id;
        return show({ volume_work: begun });
      }
      // It's there already.
      if (here.current.place === "backups") here.current.see?.(null);
      else tell(`The files of ${envName(name)} are backed up`);
    },
    /** What was there is backed up first. `from`: another environment, whose backup it is. Answers with what it is by now: begun, or done. */
    restore: async (to: string, backup: string, from?: string) => {
      const begun: VolumeWork = { id: `${to}:${Date.now()}`, kind: "restore", actor: me ?? null, backup, from, started_at: Date.now(), finished_at: null };
      const put = (w?: VolumeWork) => setAsked((all) => ({ ...all, [envPath(id, to)]: w }));
      const said = from ? `Copy files to ${envName(to)}` : `Restore ${envName(to)}'s files`;
      try {
        const answer = await toDo(said, () => {
          const slow = setInterval(() => {
            if (proving()) return;
            clearInterval(slow);
            put(begun);
          }, SOON);
          return appsApi.restore(id, to, backup, from).finally(() => clearInterval(slow));
        });
        if ("kind" in answer) {
          put(undefined);
          if (to === name) mine.current = answer.id;
          setKnown<Env>(envPath(id, to), (was) => ({ ...was, volume_work: answer }));
          return answer;
        }
        // It was all done before the answer came, which only names the backup.
        const ended = endedAs(begun, await appsApi.backups(id, to).catch(() => []), Date.now());
        put(ended);
        void again();
        tell(from ? `${envName(from)}'s files are copied to ${envName(to)}` : `The files of ${envName(to)} are restored`);
        return ended;
      } catch (e) {
        put(undefined);
        if (here.current.place !== "backups" || e instanceof NoAnswer) noticeFailed(from ? `Couldn't copy them to ${envName(to)}` : "Couldn't restore its files", e);
        throw e;
      }
    },
  };
}

export type Hand = ReturnType<typeof useHand>;
/** What's known of one environment and may be done to it, without a page around it: the page has it, and so has a repair in the team's panel. `see` opens a deployment, where there's a page for it. */
export function useHand(app: App, project: string, can: Can, see?: (deploy: string) => void) {
  const session = useSession();
  const mySelf = session.status === "signed_in" ? session.user : undefined;
  const who = usePeople(project, mySelf);
  const { id, name, act: run } = app;
  const [service, env, deploys] = [app.service.value, app.env.value, app.deploys.value];
  const rights = rightsOf(can, env);

  const dataBack = useDataBack(app, see);
  const minute = useNow(60_000);
  const waiting = useMemo(
    () => (service && env && deploys ? needsOf({ service, env, deploys, events: app.events.value ?? [], alerts: app.alerts.value ?? [], pending: app.pending.value, unset: app.unset, now: Math.max(minute, Date.now()), time: stamp, named: (by) => { const w = who(by); return w.me ? "You" : w.kind === "roll" ? "" : w.name; } }) : []),
    [service, env, deploys, app.events.value, app.alerts.value, app.pending.value, app.unset, minute, who],
  );

  const { going, start } = dataBack;
  const needs = useMemo<Need[]>(() => (going ? [{ id: "going", title: "Going back, with its data", text: `${BACK[going.state]} Nobody gets an answer until it's done.`, buttons: [] }, ...waiting.filter((n) => n.id !== "maintenance")] : waiting), [going, waiting]);

  const act = {
    /** `past` a stop: said already, where the button itself says so. */
    deploy: async (body: NewDeploy = {}, past?: boolean) => {
      past ??= await pastStop(env, rights);
      return past === undefined ? undefined : run("deploy", "Couldn't deploy", () => appsApi.deploy(id, name, body, past));
    },
    again: async (past?: boolean) => {
      past ??= await pastStop(env, rights);
      return past === undefined ? undefined : run("again", "Couldn't deploy", () => appsApi.redeploy(id, name, {}, past));
    },
    /** A size of its own stays its own. The version that's live starts again with it. */
    size: async (field: SizeField, to: number) => {
      const past = await pastStop(env, rights);
      if (past === undefined) return;
      const done = await run("size", "Couldn't change its size", async () => {
        await (name !== PRODUCTION || field in (env?.run ?? {}) ? appsApi.putEnvironment(id, name, { run: { [field]: to } }) : appsApi.update(id, { run: { [field]: to } }));
        return appsApi.redeploy(id, name, {}, past);
      });
      if (done) showNotice({ text: `Going back to ${sizeSaid(field, to)}` });
    },
    /** What waits goes back to what runs now, so nothing starts again. */
    put: async (back: Record<string, unknown>, own: boolean) => {
      const all = (own ? env?.run : service?.run) as Record<string, unknown> | undefined;
      const set = Object.fromEntries(Object.keys(back).map((f) => [f, all?.[f] ?? null]));
      const send = (what: Record<string, unknown>, failed: string) => run<unknown>("put", failed, () => (own ? appsApi.putEnvironment(id, name, { run: what }) : appsApi.update(id, { run: what })));
      const one = Object.keys(back).length === 1;
      if (await send(back, one ? "Couldn't put it back" : "Couldn't put them back")) showNotice({ text: one ? "Put back" : "All put back", action: { label: "Undo", run: () => void send(set, "Couldn't undo it") } });
    },
    back: async (what: string, to: Deploy, keep: boolean) => {
      const done = await run(what, "Couldn't roll back", () => appsApi.rollback(id, name, to.id, keep));
      if (done) showNotice({ text: `Going back to "${titleOf(to, deploys ?? []).title}"` });
    },
    backWithData: async (to: Deploy, keep: boolean) => {
      const begun = await run("back:" + to.id, "Couldn't roll back", () => appsApi.rollbackWithData(id, name, to.id, keep));
      if (begun) start(begun);
    },
  };
  return {
    app,
    who,
    me: mySelf?.id,
    /** An admin of this roll, whose lists leave nothing out. */
    admin: !!mySelf?.admin,
    rights,
    needs,
    act,
  };
}

/** What every place of the page works with: the environment that's chosen, what may be done to it, and doing it. */
export function useDesk(card: PageCard, project: WorkspaceProject, can: Can) {
  const { asked, go } = usePageAddress();
  const here = useContext(Here)!;
  const app = useApp(card.ref, asked.env, project.id, asked.place);
  const hand = useHand(app, project.id, can, (item) => go({ place: "deployments", item }));
  const { who, me, rights } = hand;
  const { id, name, act: run, again, show } = app;
  const service = app.service.value;
  const env = app.env.value;
  const deploys = app.deploys.value;
  const main = service && mainEnvironment(service)?.name;
  const type = service?.run.type;
  const web = type === "web" && !service?.run.tcp && !service?.run.udp;
  /** Something of it always runs, unless it's paused. */
  const on = type !== "web" || !!(env?.run?.min_instances ?? service?.run.min_instances);
  // What runs here isn't what Production runs, and they may put it there.
  const may = useMay(project);
  const { why, same } = service && name !== PRODUCTION ? promotionOf(service, name, PRODUCTION, may) : { why: "", same: true };

  // The card's own words, for the environment that's chosen: the page and its card can't disagree.
  const look = useMemo(() => {
    const summary = service?.environments.find((e) => e.name === name);
    if (!service || !summary) return { state: card.stateLabel, tone: TONE[card.state], note: undefined };
    const view = viewOf({ ...service, environments: [{ ...summary, scheduled: env?.scheduled }] });
    const [state, note] = view.stateLabel.split(" · ");
    return { state, tone: TONE[view.state], note: note && note[0].toUpperCase() + note.slice(1) };
  }, [service, name, env?.scheduled, card.stateLabel, card.state]);

  // Chosen in one place, it's there in the other that takes one too.
  const [folder, setFolder] = useState<Folder | "reading">();
  const [sent, setSent] = useState<number>();
  const looking = useRef(0);
  /** `next`: one that's still being looked through. Without: none. */
  const takeFolder = (next?: Promise<Folder>) => {
    const turn = ++looking.current;
    setFolder(next && "reading");
    next?.then(
      (f) => turn === looking.current && setFolder(f),
      (e) => turn === looking.current && (setFolder(undefined), noticeFailed("Couldn't look through it", e)),
    );
  };
  useEffect(() => {
    looking.current++;
    setFolder(undefined);
  }, [id, name]);
  const alsoSend = (path: string, goes: boolean) => setFolder((f) => (f && f !== "reading" ? { ...f, also: goes ? [...f.also, path] : f.also.filter((p) => p !== path) } : f));
  /** A folder's .env on its way to the paste in Variables, which takes it. In memory, like all that's typed there. */
  const [handed, handEnv] = useState<string>();

  /** Somewhere on this page, in the environment that's chosen. */
  const visit = (place: string | null, more: Record<string, string | null | undefined> = {}) => go({ place, ...more });
  const disk = useDisk(app, me, asked.place, (item) => go({ place: "backups", item }, asked.place === "backups"));
  const act = {
    ...hand.act,
    /** Its files stay chosen until they're there, to try again. */
    folder: async (f: Folder, message: string, past: boolean) => {
      const made = await run("deploy", "Couldn't deploy", async () => appsApi.uploadDeploy(id, name, await packed(f), message, past, setSent));
      setSent(undefined);
      if (made) takeFolder();
      return made;
    },
    cancel: (d: Deploy) => run("cancel:" + d.id, "Couldn't stop it", () => appsApi.cancel(id, name, d.id)),
    approve: (d: Deploy) => run("approve:" + d.id, "Couldn't approve it", () => appsApi.approve(id, name, d.id)),
    live: async (d: Deploy) => {
      const past = await pastStop(env, rights);
      if (past === undefined) return;
      const before = deploys?.find((x) => x.id === env?.active?.id);
      const says = `Put “${titleOf(d, deploys ?? []).title}” live in Production? ${web ? "Visitors get it" : "It runs"}${before ? ` instead of “${titleOf(before, deploys!).title}”` : ""} as soon as it's up.`;
      if (!past && !(await goesOn(name, says, "Put it live"))) return;
      return run("live:" + d.id, "Couldn't put it live", () => appsApi.rollback(id, name, d.id, false, past));
    },
    pin: (d: Deploy) => run("pin:" + d.id, "Couldn't keep it", () => appsApi.pin(id, name, d.id, !d.pinned_at)),
    wake: () => {
      show({ state: "waking" });
      return run("wake", "Couldn't wake it", () => appsApi.wake(id, name));
    },
    sleep: async () => {
      const says = `Put ${service?.name} to sleep in Production? ${on ? `It's set to stay on, so it starts again by itself. Until then ${web ? "nobody gets an answer" : "nothing runs"}` : `The next ${web ? "visitor" : "connection"} wakes it and waits until it's up`}.`;
      if (await goesOn(name, says, "Put to sleep")) await run("sleep", "Couldn't put it to sleep", () => appsApi.sleep(id, name));
    },
    restart: async () => {
      const without = await startsWithout(id, env);
      const says = `Restart ${service?.name} in ${envName(name)}? It stops first, so ${web ? "visitors wait" : "what uses it waits"} until it's up again.${without}`;
      // Going without something is asked everywhere.
      if (await goesOn(without ? PRODUCTION : name, says, "Restart")) await run("restart", "Couldn't restart it", () => appsApi.restart(id, name));
    },
    backUp: disk.backUp,
    restore: disk.restore,
    pause: async () => {
      if (!(await confirmAction(`Pause ${service?.name} in ${envName(name)}? Nobody gets an answer, nothing runs on a schedule, and pushes don't deploy until somebody resumes it.`, { danger: true }))) return;
      await run("pause", "Couldn't pause it", () => appsApi.putEnvironment(id, name, { paused: true }));
    },
  };
  const problem = problemsOf(app.alerts.value ?? []).get("service:" + id);
  /** Takes what's wrong with it, as its card does, and shows what was done to it before. */
  const mine = async (alert: string) => {
    go({ problem: alert });
    const { wrong, theirs } = await take(project.id, problem ?? [], me);
    if (wrong) showNotice({ text: wrong, error: true });
    else if (theirs) showNotice({ text: `${who(theirs).name || "Somebody else"} took it before you` });
  };
  /** What a button on a line does. */
  const press = (d: Do) => {
    const dep = (of: string) => deploys?.find((x) => x.id === of);
    switch (d.do) {
      case "logs":
        return visit("logs", { show: d.kind, item: d.deploy, instance: d.instance, end: d.end ? String(d.end) : null });
      case "place":
        return visit(d.place, { item: d.item, show: d.show, sort: d.sort });
      case "deploy":
        return void act.deploy();
      case "fresh":
        return void act.deploy({ no_cache: true });
      case "again":
        return void act.again();
      case "rebuild":
        return void act.deploy({ revision: d.revision });
      case "wake":
        return void act.wake();
      case "resume":
        return void run("resume", "Couldn't resume it", () => appsApi.putEnvironment(id, name, { paused: false }));
      case "keep":
        // Sent again by somebody who reads it, it may be read again.
        return void run("keep", "Couldn't keep using it", () => appsApi.update(id, { source: service!.source })).then((s) => s && !s.source_unreadable && showNotice({ text: `${s.name} reads its repository again` }));
      case "end":
        return void run("end", "Couldn't open it again", () => appsApi.putEnvironment(id, name, { maintenance: false }));
      case "run":
        if (name === PRODUCTION && !d.sure) return go({ place: "jobs", item: null, run: null, add: "run" });
        return void run("run", "Couldn't run it", () => appsApi.runNow(id, name)).then((made) => made && go({ place: "jobs", item: made.id }));
      case "seed":
        return void run("seed", "Couldn't run it again", () => appsApi.seedAgain(id, name)).then((r) => r && !r.now && showNotice({ text: "It runs after the next deploy" }));
      case "schedules":
        return void run("schedules", "Couldn't turn it on", () => appsApi.putEnvironment(id, name, { scheduled: true }));
      case "pushes":
        return void run("pushes", "Couldn't let pushes deploy again", () => appsApi.putEnvironment(id, name, { held: false }));
      case "roll":
        return void run("roll", "Couldn't change how many get the new version", () => appsApi.rollout(id, name, d.deployment, d.how, d.share));
      case "size":
        return void act.size(d.field, d.to);
      case "put":
        return void act.put(d.run, d.own);
      case "back":
      case "undo": {
        const to = dep(d.to);
        return to && void act.back(d.do, to, false);
      }
    }
  };
  return {
    ...hand,
    card,
    project,
    can,
    look,
    /** What it's built with, which its last build found. */
    logo: service && appLogo(service, (deploys?.find((d) => d.status === "active") ?? deploys?.[0])?.plan),
    main,
    host: hostOf(env?.url) || env?.tcp || env?.udp || undefined,
    /** Another environment, for this app and whichever of the project's are ticked beside it. */
    another: service && appsOf([service]).some((a) => makes(a, may, "")) ? () => openEnvironment({ app: service.id }) : undefined,
    choose: (e: string) => go({ env: e === main ? null : e, item: null, instance: null, end: null }),
    visit,
    open: (key: string, more?: Change) => here.address.open(key, more),
    asked,
    go,
    act,
    mine,
    press,
    /** Opens the project's popup with only this app ticked: it says what replaces what before anything goes. */
    promote: why === undefined && !same ? () => openPromote({ from: name, app: id }) : undefined,
    again,
    folder,
    takeFolder,
    alsoSend,
    handed,
    handEnv,
    sent,
    workOf: disk.workOf,
  };
}
