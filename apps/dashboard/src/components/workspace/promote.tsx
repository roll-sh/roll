import { useEffect, useRef, useState } from "react";
import { ArrowRight } from "lucide-react";
import { appLogo } from "@/lib/app-logo";
import { appsApi, type Deployment, type Service } from "@/lib/apps-api";
import { env as envPath, PRODUCTION } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { refreshInventory } from "@/lib/workspace-store";
import { Select } from "../agents/ui/select";
import { ShellDialog as Dialog } from "../lazy-dialogs";
import { Face } from "../resource/face";
import { bareDeploy, usePeople, type Deploy } from "../resource/service/data";
import { useLacks } from "../resource/service/lacks";
import { listed, titleOf, under, versionsIn } from "../resource/service/model";
import { ago, envName, sha, whyFailed } from "../resource/service/words";
import type { OpenedPromote } from "./environment-open";
import { Item, main, quiet, text, toggled, type Went } from "./environment-rows";
import { appsOf, environmentsOf, promotes, promotionOf, type Promotion } from "./environments";
import type { May } from "./may";
import { trouble } from "./trouble";

/** Their titles are one read an app: with more than this only the first have them. */
const READS = 20;
const TITLES = 3;

/**
 * What goes along: whatever was deployed in the one since the version that runs in the other, the newest
 * first and each version once. Only what runs there when it isn't known what came between.
 */
export function bringsOf(deploys: readonly Deploy[], next: string, now: string | null | undefined): Deploy[] {
  const from = deploys.slice(deploys.findIndex((d) => d.id === next));
  if (from[0]?.id !== next) return [];
  const until = now && from[0].trigger !== "rollback" ? from.findIndex((d) => d.revision === now) : -1;
  if (until < 1) return [from[0]];
  const all = versionsIn(from.slice(0, until), deploys);
  return all.length ? all : [from[0]];
}

/** One that was sent, as it was last heard. `lost`: the last try to hear of it failed. `first`: nothing ran there before. */
type Sent = Went & { d?: Deploy; lost?: boolean; first?: boolean };
const didnt = (d: Deploy) => d.status === "failed" || d.status === "canceled" || d.status === "superseded";
/** What's said over all that were sent, once nothing is left to send. `alone`: one of them stops before its new version starts. */
function endOf(all: readonly (Sent & { d: Deploy })[], from: string, to: string, alone: boolean): { title: string; lead: string } {
  const there = envName(to);
  const some = (n: number, one: string, more: string) => (all.length === 1 ? `It ${one}` : n === all.length ? `They ${more}` : `${n} of ${all.length} ${n === 1 ? one : more}`);
  /** What those that aren't live leave running. */
  const before = (of: readonly Sent[]) =>
    of.length === 1
      ? of[0].first ? "Nothing of it runs there yet." : "The version before it still runs there."
      : of.every((s) => s.first) ? "Nothing of them runs there yet." : "What they ran there before still runs.";
  if (all.some((s) => under(s.d)))
    return {
      title: `On its way to ${there}`,
      lead: all.some((s) => s.lost && under(s.d))
        ? "roll can't say right now how it goes. It asks again by itself."
        : alone ? "An app that can't run twice at once stops first, and answers again when the new version is up." : `${there} keeps running what it has until each one answers.`,
    };
  const out = all.filter((s) => didnt(s.d));
  if (out.length) return { title: `${some(out.length, "didn't go live", "didn't go live")} in ${there}`, lead: out.some((s) => s.d.status === "superseded") ? "Something newer went first." : before(out) };
  const waits = all.filter((s) => s.d.status === "ready");
  if (waits.length) return { title: `${some(waits.length, "waits", "wait")} to go live in ${there}`, lead: before(waits) };
  const gone = all.filter((s) => s.d.status !== "active");
  if (gone.length) return { title: `${some(gone.length, "isn't live", "aren't live")} in ${there} any more`, lead: gone.every((s) => s.d.status === "inactive") ? "Something newer went live since." : "It was taken down since." };
  return { title: `Live in ${there}`, lead: `The same ${all.length === 1 ? "build" : "builds"} as in ${envName(from)}.` };
}
/** How one of them goes, in a word or two. Why it failed is said under it. */
function saysOf(d: Deploy): string | undefined {
  switch (d.status) {
    case "failed":
      return undefined;
    case "active":
      return "Live";
    case "ready":
      return d.release?.state === "waiting" ? `Waits for ${d.release.leader_name}` : "Waits to go live";
    case "canceled":
      return "Stopped";
    case "superseded":
      return "Skipped for a newer one";
    case "queued":
      return "Queued";
    case "removed":
      return "Taken down";
    default:
      return under(d) ? "Starting" : "A newer one is live";
  }
}

/** What runs in one environment goes live in another, for the apps that are ticked: exactly what's listed, or nothing. */
export function Promote({ project, services, may, open, from: asked, to: into, app: only, onClose, onChanged, look, set }: OpenedPromote & {
  project: WorkspaceProject;
  services: readonly Service[];
  may: May;
  onClose: () => void;
  /** Something is on its way: read the apps again. */
  onChanged: () => void;
  /** Its deployments there, or the one named. */
  look: (service: string, env: string, deployment?: string) => void;
  /** Its variables there, open on the one named. */
  set: (service: string, env: string, name?: string) => void;
}) {
  const apps = appsOf(services);
  const places = environmentsOf(services).map((p) => p.name);
  const live = places.filter((env) => apps.some((a) => a.environments.some((e) => e.name === env && e.active)));
  const [{ from, to }, setWay] = useState({ from: "", to: PRODUCTION });
  /** Ticked or not against what it starts with. */
  const [turned, setTurned] = useState<ReadonlySet<string>>(new Set());
  const [went, setWent] = useState<Readonly<Record<string, Sent>>>({});

  const begins = asked ? { from: asked, to: into ?? PRODUCTION } : (promotes(services, may)[0] ?? { from: live.find((l) => l !== PRODUCTION) ?? "", to: PRODUCTION });
  useEffect(() => {
    if (!open) return;
    setWay({ from: begins.from, to: begins.to });
    setTurned(new Set());
    setWent({});
    // eslint-disable-next-line react-hooks/exhaustive-deps -- each time it opens
  }, [open]);

  const way = (next: { from: string; to: string }) => {
    setWay(next);
    setTurned(new Set());
    setWent({});
  };
  const all = apps.map((app) => ({ app, ...promotionOf(app, from, to, may) }));
  const at = (id: string) => went[id]?.at;
  const ticked = ({ app, why, same }: (typeof all)[number]) => !why && (only ? app.id === only : !same) !== turned.has(app.id);
  const goes = all.filter((a) => ticked(a) && at(a.app.id) !== "sent");
  const busy = Object.values(went).some((w) => w.at === "going");
  const sent = Object.values(went).some((w) => w.at === "sent");
  const failed = Object.values(went).some((w) => w.at === "failed");
  const lacks = useLacks(open ? all.filter((a) => !a.why && !a.same).map((a) => a.app.id) : [], from, to);
  /** Pressed before it was known what the other one lacks: it goes by itself then, unless there's something to read first. */
  const [asks, setAsks] = useState(false);

  const one = async ({ app, next, now }: (typeof all)[number]) => {
    const say = (how: Sent) => setWent((w) => ({ ...w, [app.id]: how }));
    say({ at: "going" });
    try {
      // What's on screen and nothing newer.
      const made = await toDo(`Deploy to ${envName(to)}`, () => appsApi.promote(app.id, to, from, next!.id));
      say({ at: "sent", d: bareDeploy(made), first: !now });
    } catch (e) {
      const newer = (e as { code?: string }).code === "stale";
      const { says: why, exact } = trouble(e, "roll couldn't promote it just now.");
      say({ at: "failed", ...(newer ? { why: `Something newer went live in ${envName(from)} just now. Try again takes that.` } : { why, exact }) });
      may.again();
    }
  };
  const go = async () => {
    if (busy || !goes.length) return;
    if (!lacks && goes.some((a) => !a.same)) return setAsks(true);
    // The first by itself: it may ask who they are, and once is enough.
    const [first, ...rest] = goes;
    await one(first);
    await Promise.all(rest.map(one));
    onChanged();
    await refreshInventory().catch(() => {});
  };

  useEffect(() => {
    if (!asks || !lacks) return;
    setAsks(false);
    if (goes.every(({ app }) => lacks[app.id]?.length === 0)) void go();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, when it's known
  }, [asks, lacks]);

  /** How a sent one goes, as it's heard. Once it's over, or goes live after a wait, the cards are asked too. */
  const hear = (id: string, d: Deploy | undefined, lost: boolean) => {
    const was = went[id];
    if (!was?.d) return;
    setWent((w) => (w[id]?.d ? { ...w, [id]: { ...w[id], d: d ?? w[id].d, lost } } : w));
    if (d && !under(d) && d.status !== was.d.status) onChanged();
  };
  /** What's beside its name: a sent one by what became of it. */
  const howOf = ({ d, ...how }: Sent): Went => {
    if (how.at !== "sent" || !d) return how;
    if (under(d)) return { at: "going" };
    if (d.status === "failed") return { at: "failed", why: (whyFailed(d).why ?? "It didn't start").replace(/([^.!?])$/, "$1.") };
    return { at: didnt(d) || d.status === "ready" ? "waits" : "sent" };
  };

  // What had the keyboard waited or went: the next thing to press has it.
  const [press, shut] = [useRef<HTMLButtonElement>(null), useRef<HTMLButtonElement>(null)];
  const tried = Object.keys(went).length > 0;
  useEffect(() => {
    const now = document.activeElement;
    if (!open || busy || (now && now !== document.body && now.getAttribute("role") !== "dialog")) return;
    if (tried) (press.current ?? shut.current)?.focus();
  }, [open, busy, tried]);

  const options = (of: readonly string[]) => of.map((value) => ({ value, label: envName(value) }));
  const over = sent && !goes.length;
  const end = over ? endOf(Object.values(went).filter((s): s is Sent & { d: Deploy } => !!s.d), from, to, all.some(({ app }) => went[app.id]?.d && ((app.run.volume && !app.run.volume.shared) || app.run.rollout?.overlap === false))) : undefined;
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title={end?.title ?? "Promote"}
      lead={end?.lead ?? `The same builds, with ${envName(to)}'s own variables.`}
      footer={
        <>
          {/* What goes to Production is live at once, so Enter doesn't start on it. */}
          <button ref={shut} type="button" autoFocus={begins.to === PRODUCTION} onClick={onClose} disabled={busy} className={quiet}>
            {sent ? "Close" : "Cancel"}
          </button>
          {!over && (
            <button ref={press} type="button" autoFocus={begins.to !== PRODUCTION} onClick={() => void go()} disabled={busy || !goes.length} className={main}>
              {busy || asks ? "One moment…" : failed ? "Try again" : goes.length === 1 ? `Promote ${goes[0].app.name}` : goes.length ? `Promote ${goes.length} apps` : "Promote"}
            </button>
          )}
        </>
      }
    >
      <div className="flex items-center gap-2.5 pt-1 pb-4">
        <div className="min-w-0 flex-1">
          <Select label="From" title="" disabled={busy || sent} value={from} onChange={(from) => way({ from, to: from === to ? (places.find((p) => p !== from) ?? to) : to })} options={options(live)} />
        </div>
        <ArrowRight aria-hidden className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
        <div className="min-w-0 flex-1">
          <Select label="To" title="" disabled={busy || sent} value={to} onChange={(to) => way({ from, to })} options={options(places.filter((p) => p !== from))} />
        </div>
      </div>
      <ul aria-label={`What goes from ${envName(from)} to ${envName(to)}`} className="divide-y divide-line border-y border-line text-[13px]">
        {all.map((a, i) => (
          <Item
            key={a.app.id}
            mark={<Face kind="service" logo={appLogo(a.app)} size={20} />}
            name={a.app.name}
            how={went[a.app.id] && howOf(went[a.app.id])}
            there={false}
            ticked={ticked(a)}
            fixed={!!a.why || busy || sent}
            tick={() => setTurned(toggled(turned, a.app.id, turned.has(a.app.id)))}
            says={
              went[a.app.id]?.d ? (
                <SentTo d={went[a.app.id].d!} look={() => (onClose(), look(a.app.id, to, went[a.app.id].d!.id))} />
              ) : (
                (a.why ?? <What {...a} to={to} />)
              )
            }
            under={
              !a.why &&
              !a.same && (
                <>
                  {i < READS && <Brings key={from + to} project={project.id} app={a.app.id} from={from} next={a.next!.id} now={a.now?.revision} />}
                  {lacks && !went[a.app.id]?.d && <Without names={lacks[a.app.id]} from={from} to={to} set={() => (onClose(), set(a.app.id, to, lacks[a.app.id]?.[0]))} />}
                </>
              )
            }
          />
        ))}
      </ul>
      {!apps.length && <p className="text-[13px] text-muted">There are no apps in {project.name}.</p>}
      {all.map(({ app }) => {
        const d = went[app.id]?.d;
        return d && <Follow key={d.id} path={`${envPath(app.id, to)}/deploys/${d.id}`} every={under(d) ? 2000 : d.status === "ready" ? 10_000 : 0} hear={(now, lost) => hear(app.id, now, lost)} />;
      })}
      <p role="status" className="sr-only">
        {end?.title}
      </p>
    </Dialog>
  );
}

/** Asks how one goes until it's over, while the dialog is open. One that waits for somebody is asked less often. */
function Follow({ path, every, hear }: { path: string; every: number; hear: (d: Deploy | undefined, lost: boolean) => void }) {
  const { value, error } = useKnown<Deploy>(path, { every, read: () => callQuiet<Deployment>(path).then(bareDeploy) });
  useEffect(() => {
    if (value || error) hear(value, !!error);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once for each answer
  }, [value, error]);
  return null;
}

/** Beside a sent one: how it goes, and the way to it. What to do about one that failed is there, with its log. */
function SentTo({ d, look }: { d: Deploy; look: () => void }) {
  const says = saysOf(d);
  return (
    <span className="flex items-center justify-end gap-3">
      {says && <span className="truncate">{says}</span>}
      <button type="button" className={`${text} shrink-0`} onClick={look}>
        {under(d) ? "Follow it" : d.status === "failed" ? "See why" : "See it"}
      </button>
    </span>
  );
}

/** What changes with it: what each version is called, and who made it. */
function Brings({ project, app, from, next, now }: { project: string; app: string; from: string; next: string; now?: string | null }) {
  const path = `${envPath(app, from)}/deploys`;
  const { value: deploys, error } = useKnown<Deploy[]>(path, { read: () => callQuiet<Deployment[]>(path).then((all) => all.map(bareDeploy)) });
  const who = usePeople(project);
  if (error && !deploys) return null;
  const all = deploys && bringsOf(deploys, next, now);
  if (all && !all.length) return null;
  return (
    <ul className="mt-0.5 pl-[56px] text-[12.5px] leading-5 text-muted" aria-busy={!all}>
      {!all && <li>&nbsp;</li>}
      {all?.slice(0, all.length > TITLES + 1 ? TITLES : undefined).map((d) => (
        <li key={d.id} className="flex gap-3">
          <span className="min-w-0 flex-1 truncate">{titleOf(d, deploys!).title}</span>
          <span className="shrink-0 text-subtle">
            {who(d.person ?? d.actor).name}, {ago(d.created_at)}
          </span>
        </li>
      ))}
      {all && all.length > TITLES + 1 && <li className="text-subtle">and {all.length - TITLES} more</li>}
    </ul>
  );
}

/** What it would go live without: set where it runs now, and not where it goes. */
function Without({ names, from, to, set }: { names: string[] | null; from: string; to: string; set: () => void }) {
  if (names && !names.length) return null;
  const there = envName(to);
  return (
    <p role="status" className={`mt-1 pl-[56px] text-[12.5px] leading-5 ${names ? "text-danger" : "text-muted"}`}>
      {names ? (
        <>
          {there} lacks <span className="font-mono text-[11.5px] break-words">{listed(names)}</span>, which {envName(from)} has.
        </>
      ) : (
        `roll couldn't tell whether ${there} has every variable ${envName(from)} has.`
      )}{" "}
      <button type="button" className={text} onClick={set}>
        {names ? (names.length > 1 ? "Set them" : "Set it") : "Look"}
      </button>
    </p>
  );
}

const hash = "font-mono text-[11px]";
/** What goes, and what it takes the place of. */
function What({ next, now, same, to }: Promotion & { to: string }) {
  if (same) return `Runs in ${envName(to)} already`;
  const [is, was] = [sha(next!.revision), now && sha(now.revision)];
  return (
    <span className="tabular-nums">
      {is ? <span className={hash}>{is}</span> : <>Live since {ago(next!.created_at)}</>}
      {is && was && (
        <span className="text-subtle">
          {" "}
          replaces <span className={hash}>{was}</span>
        </span>
      )}
      {!now && ", the first there"}
    </span>
  );
}
