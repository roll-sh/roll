import { useRef, useState } from "react";
import { ArrowUpRight, Lock } from "lucide-react";
import { Portrait } from "@/components/repo/avatar";
import { promotionOf } from "@/components/workspace/environments";
import { openPromote } from "@/components/workspace/environment-open";
import { useMay } from "@/components/workspace/may";
import { useMyHandle } from "@/components/workspace/team/news";
import { takerOf } from "@/components/workspace/team/who";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type Link, type OpenAlert, type Service } from "@/lib/apps-api";
import { PRODUCTION, svc } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { resourceKey } from "@/lib/resource-key";
import { KIND_LABEL, missing } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import type { Follow } from "../chart";
import { Face } from "../face";
import { Outline } from "../outline";
import { Button, Heard } from "../states";
import { waysOf, WHO } from "./access";
import { goingOn } from "./backups-model";
import { deploysPath, readDeploys, type Deploy } from "./data";
import type { Desk } from "./desk";
import { Command, DeployButton, upCommand } from "./deploy";
import { FolderIn, takesFolder } from "./folder";
import type { Need } from "./model";
import { aheadOf, liveRun, titleOf, under } from "./model";
import { GoBack } from "./go-back";
import { RunsHere } from "./jobs";
import { isLost } from "./links";
import { Cost, Figure, HowLong, useEffectOf, useFigures, type Figures } from "./overview-chart";
import { At, By, Environments, Limit, useNow } from "./parts";
import { DeployRows } from "./rows";
import { SizeBack } from "./size-back";
import { ago, envName, from, lostLink, memory, sha, span, stamp, until } from "./words";

export function Overview({ desk }: { desk: Desk }) {
  const { app } = desk;
  const figures = useFigures(desk);
  const spent: Follow = useRef(() => {});
  return (
    <div className="ap-page">
      <Bar desk={desk} figures={figures} />
      <Heard of={app.env} what="this environment" waiting={<Outline />}>
        {(env) => (
          <>
            <Needs desk={desk} />
            {!env.active ? <Nothing desk={desk} /> : app.service.value?.run.type === "cron" ? <RunsHere desk={desk} /> : figures.off ? <Now desk={desk} /> : <Figure desk={desk} figures={figures} follow={spent} />}
            <div className="ap-bottom" data-three="">
              <Recent desk={desk} />
              <Around desk={desk} />
              <Cost desk={desk} follow={spent} />
            </div>
          </>
        )}
      </Heard>
    </div>
  );
}

/** Above every place: which environment it's about, and the way to it. */
function Bar({ desk, figures }: { desk: Desk; figures: Figures }) {
  const { app, host, rights, act, go } = desk;
  const env = app.env.value;
  const asleep = env?.active && !env.paused && goingOn(env.volume_work) !== "restore" && app.service.value?.run.type !== "cron" && (env.state === "stopped" || env.state === "suspended");
  const open = env?.private ? `Not public. It lets in: ${WHO[waysOf(env)[0]].toLowerCase()}` : undefined;
  return (
    <div className="ap-bar">
      <Environments desk={desk} />
      {env?.shares_production_data && (
        <p className="ap-shares">
          Uses Production's data. What's tried here changes what customers see.
          {rights.manage && !env.cannot_branch?.length && <button type="button" onClick={() => go({ place: "settings", item: "environment" })}>Give it copies</button>}
        </p>
      )}
      <Soon desk={desk} />
      <HowLong desk={desk} figures={figures} />
      {asleep && rights.deploy && (
        <Button className="ap-end" disabled={!!app.acting} onClick={() => void act.wake()}>
          {app.acting === "wake" ? "Waking…" : "Wake it"}
        </Button>
      )}
      {env?.url && env.active && (
        <a className={"rp-button ap-visit" + (asleep && rights.deploy ? "" : " ap-end")} href={env.url} title={open} target="_blank" rel="noreferrer">
          {env.private && <Lock role="img" aria-label={open} />}
          <span>{host}</span>
          <ArrowUpRight />
        </a>
      )}
    </div>
  );
}

/** What no chart says: how much waits for it, and where it's reached without a browser. */
function Soon({ desk: { app, host } }: { desk: Desk }) {
  const env = app.env.value;
  if (!env?.active) return null;
  if (env.scaling && env.scaling.backlog !== null) return <p className="ap-soon">{env.scaling.backlog.toLocaleString("en-US")} waiting to be worked on</p>;
  return !env.url && host ? <Command>{host}</Command> : null;
}

/** What wants a person. The worst is said in full; the rest is a click away. */
function Needs({ desk }: { desk: Desk }) {
  const { needs } = desk;
  const [all, setAll] = useState(false);
  if (!needs.length) return null;
  const shown = all ? needs : needs.slice(0, 1);
  return (
    <section className="ap-needs" aria-label="Needs somebody">
      {shown.map((n) => (
        <Line key={n.id} need={n} desk={desk} />
      ))}
      {needs.length > 1 && (
        <button type="button" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? "Only the first" : `${needs.length - 1} more`}
        </button>
      )}
    </section>
  );
}
/** One thing that's wrong, with what helps. */
export function Line({ need, desk }: { need: Need; desk: Desk }) {
  const { app, rights, press } = desk;
  const deploys = app.deploys.value ?? [];
  return (
    <article data-bad={need.bad || undefined} role={need.bad ? "alert" : undefined}>
      <i />
      <div>
        <strong>{need.title}</strong>
        {need.text && <p>{need.text}</p>}
      </div>
      {need.alert && <Taker desk={desk} alert={need.alert} />}
      {need.buttons
        .filter((b) => {
          if (b.do === "logs" || b.do === "limit" || (b.do === "place" && !b.fix)) return true;
          if (b.do === "place" && b.fix === "admin") return rights.past;
          return rights.deploy && (rights.service || !(b.do === "size" || b.do === "keep" || (b.do === "put" && !b.own) || (b.do === "place" && b.fix === "service")));
        })
        .map((b) => {
          if (b.do === "limit") return <Limit key="limit" desk={desk} />;
          if (b.do === "size") return <SizeBack key="size" desk={desk} fix={{ ...b, main: true }} />;
          const to = b.do === "back" || b.do === "undo" ? deploys.find((d) => d.id === b.to) : undefined;
          if (to)
            return (
              <GoBack key={b.name} desk={desk} to={to} main={b.main} undo={b.do === "undo"}>
                {b.name}
              </GoBack>
            );
          return (
            <Button key={b.name} data-main={b.main ? "" : undefined} disabled={!!app.acting && b.do !== "logs" && b.do !== "place"} onClick={() => press(b)}>
              {app.acting === b.do ? "One moment…" : b.name}
            </Button>
          );
        })}
    </article>
  );
}

/** Who's on it, or the way to be. Either opens what was done to it before. */
export function Taker({ desk, alert }: { desk: Desk; alert: OpenAlert }) {
  const { rights, who, me, mine, go } = desk;
  const handle = useMyHandle();
  const by = alert.acked?.by;
  const open = () => go({ problem: alert.id });
  const may = rights.answer;
  if (!by) return <Button onClick={() => (may ? void mine(alert.id) : open())}>{may ? "Take it" : "What happened"}</Button>;
  const taker = takerOf(by, new Map(who(by).name ? [[by, who(by).name]] : []), me, handle);
  return (
    <button type="button" className="ap-line ap-taker" title="What happened" onClick={open}>
      {taker.who.kind === "person" && <Portrait name={taker.who.name} size={16} />}
      {taker.name} {taker.me ? "are" : "is"} on it
    </button>
  );
}

/** What's live and what it runs on, where the server keeps no numbers of before. */
function Now({ desk }: { desk: Desk }) {
  const { app, who, host } = desk;
  const env = app.env.value!;
  const service = app.service.value;
  const deploys = app.deploys.value;
  const now = useNow(30_000);
  const live = deploys?.find((d) => d.id === env.active?.id);
  if (!service || !deploys) return <div className="ap-now" aria-busy="true" />;
  const run = liveRun({ service, env, events: app.events.value ?? [], pending: app.pending.value }, live?.created_at ?? 0);
  const up = env.instances.filter((i) => i.state === "running").length;
  const most = Math.max(run.max_instances, run.min_instances, 1);
  const going = env.instances.reduce((n, i) => n + i.in_flight, 0);
  const asleep = env.state === "stopped" || env.state === "suspended";
  const down = env.state === "crashed" || !!env.crash_loop;
  const since = live && (live.finished_at ?? live.created_at);
  const facts: [string, string, string?][] = [];
  // The top row says that it sleeps. How long waking takes is what the last one took, where that was measured.
  if (!asleep) facts.push(["Running", String(up), most > 1 ? `of up to ${most}` : undefined]);
  else if (env.last_cold_start) facts.push(["Last woke in", `${(env.last_cold_start.ms / 1000).toFixed(1)} s`]);
  facts.push([most === 1 ? "Size" : "Each has", `${run.cpu} CPU`, memory(run.memory_mb)]);
  if (service.run.type === "web" && !asleep && !down) facts.push(["Answering now", String(going), going === 1 ? "request" : "requests"]);
  if (env.scaling && env.scaling.backlog !== null) facts.push(["Waiting", String(env.scaling.backlog), "to be worked on"]);
  return (
    <section className="ap-now">
      <div>
        <h2>{live ? titleOf(live, deploys).title : "An older deployment"}</h2>
        {live && (
          <div className="ap-line">
            <By who={who(live.person ?? live.actor)} />
            {sha(live.revision) && <code>{sha(live.revision)}</code>}
            <At ms={since!}>{down || env.paused ? `deployed ${ago(since!)}` : `live for ${span(now - since!)}`}</At>
          </div>
        )}
        {!env.url && host && <Command>{host}</Command>}
      </div>
      <dl>
        {facts.map(([name, value, more]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>
              {value} {more && <small>{more}</small>}
            </dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

/** Nothing answered here yet, and how that changes. */
function Nothing({ desk }: { desk: Desk }) {
  const { app, host, rights } = desk;
  const service = app.service.value!;
  const env = app.env.value!;
  const newest = app.deploys.value?.[0];
  const { source } = service;
  const written = source.kind === "upload" && !!source.function && rights.values;
  if (newest && under(newest))
    return (
      <section className="ap-now">
        <div>
          <h2>Its first deploy is on its way</h2>
          <p>{host ? `It answers at ${host} when it's done.` : "It starts when it's done."}</p>
        </div>
      </section>
    );
  return (
    <section className="ap-now">
      <div>
        <h2>Nothing is live in {envName(app.name)} yet</h2>
        <p>{written ? "Write its code here, then deploy it." : source.kind === "upload" ? (takesFolder(desk) ? "Its files come from your computer." : "Nobody sent its files yet.") : env.branch ? `A push to ${env.branch} deploys it, or do it now.` : "Deploy it when you're ready."}</p>
        {written ? (
          <Button data-main="" onClick={() => desk.visit("code")}>Open its code</Button>
        ) : takesFolder(desk) ? (
          <div className="ap-first">
            <FolderIn desk={desk} />
            {!desk.folder && (
              <>
                <p>Or run this in it.</p>
                <Command>{upCommand(service, app.name)}</Command>
              </>
            )}
          </div>
        ) : source.kind === "upload" ? null : (
          newest?.status !== "failed" && <DeployButton desk={desk}>Deploy it</DeployButton>
        )}
      </div>
    </section>
  );
}

/** What another environment already runs, one press from being live here. */
function Ahead({ desk }: { desk: Desk }) {
  const { app, project, who, visit } = desk;
  const may = useMay(project);
  const [service, env, here] = [app.service.value, app.env.value, app.deploys.value];
  // Somebody who just went back doesn't want the newer one.
  const from = app.name === PRODUCTION && env?.active && !env.held_after ? service?.environments.find((e) => e.name !== PRODUCTION && !e.ephemeral && e.active && (!e.active.revision || e.active.revision !== env.active!.revision)) : undefined;
  const there = useKnown<Deploy[]>(from ? deploysPath(app.id, from.name) : null, { every: 60_000, read: () => readDeploys(app.id, from!.name) }).value;
  const ahead = there && here ? aheadOf(there, here) : [];
  if (!from || !ahead.length) return null;
  const [newest] = ahead;
  const called = titleOf(newest, there!).title;
  const wrong = from.state === "crashed" || !!app.alerts.value?.some((a) => a.service === app.id && a.environment === from.name);
  return (
    <ul className="ap-deploys ap-ahead">
      <li>
        <div>
          <i className="ap-dot" />
          <button type="button" className="ap-what" onClick={() => visit("deployments", { env: from.name })}>
            <strong>
              {ahead.length === 1 ? `Only in ${envName(from.name)}: ${called}` : `${envName(from.name)} is ${ahead.length} changes ahead`}
            </strong>
          </button>
          <div className="ap-line">
            <By who={who(newest.person ?? newest.actor)} />
            {ahead.length > 1 && <span className="ap-newest">{called}</span>}
            <At ms={newest.created_at}>{ago(newest.created_at)}</At>
          </div>
          <span className="ap-went">{wrong && <b>It has a problem</b>}</span>
          <span className="ap-do">{!wrong && !promotionOf(service!, from.name, PRODUCTION, may).why && <Button onClick={() => openPromote({ from: from.name, app: app.id })}>Promote</Button>}</span>
        </div>
      </li>
    </ul>
  );
}

function Recent({ desk }: { desk: Desk }) {
  const { app, visit } = desk;
  const did = useEffectOf(desk);
  return (
    <section>
      <header className="ap-head">
        <h2>Deployments</h2>
        {!!app.deploys.value?.length && <button type="button" onClick={() => visit("deployments")}>All</button>}
      </header>
      <Ahead desk={desk} />
      <Heard of={app.deploys} what="its deployments">
        {(all) => (all.length ? <DeployRows desk={desk} deploys={all.slice(0, 6)} did={did} /> : <p className="ap-none">Each deploy stays here, so you can go back to one.</p>)}
      </Heard>
    </section>
  );
}

/** What it works with, and where its code is from. */
function Around({ desk }: { desk: Desk }) {
  const { app, project, open, rights, visit } = desk;
  const ws = useWorkspace();
  const { inventory } = ws;
  // A deploy that failed for one of them: which, as roll has it.
  const asked = useKnown<Link[]>(lostLink(app.deploys.value?.[0]?.error) ? `${svc(app.id)}/links` : null, { every: 60_000 }).value;
  const service = app.service.value;
  if (!service) return <section />;
  const placed = new Set(project.resources.map((r) => resourceKey(r)));
  const links = service.links ?? [];
  const { source } = service;
  const written = source.kind === "upload" && !!source.function && rights.values;
  const repo = source.kind === "repo" ? `repo:${source.repo}` : undefined;
  const branch = app.env.value?.branch;
  const folder = "root" in source && source.root;
  const remove = async ({ kind, ref }: (typeof links)[number]) => {
    if (await confirmAction(`Remove the link to the ${KIND_LABEL[kind]} that was deleted? ${service.name} runs without the variables it gave from its next deploy.`, { action: "Remove it", danger: true })) await app.act("unlink", "Couldn't remove it", () => appsApi.unlink(app.id, kind, ref));
  };
  return (
    <section>
      {links.length > 0 && (
        <>
          <header className="ap-head">
            <h2>Uses</h2>
          </header>
          <ul className="ap-uses">
            {links.map((l) => {
              const key = `${l.kind}:${l.ref}`;
              const view = inventory.get(key);
              const lost = asked?.find((a) => a.kind === l.kind && a.ref === l.ref && isLost(a));
              if (lost)
                return (
                  <li key={key} className="ap-gone">
                    <Face kind={l.kind} size={18} />
                    <div>
                      <strong>{lost.name ?? KIND_LABEL[l.kind]}</strong>
                      <em data-tone="missing">Not in this project</em>
                    </div>
                    <Button onClick={() => visit("variables")}>Show it</Button>
                  </li>
                );
              // Its list was read and it isn't there. In another project it may only be out of this person's sight.
              const gone = !view && ws.status === "ready" && missing(l, ws).state === "missing" && (desk.admin || placed.has(key));
              if (gone)
                return (
                  <li key={key} className="ap-gone">
                    <Face kind={l.kind} size={18} />
                    <div>
                      <strong>{KIND_LABEL[l.kind]}</strong>
                      <em data-tone="missing">Deleted</em>
                    </div>
                    {rights.service && (
                      <Button disabled={!!app.acting} onClick={() => void remove(l)}>
                        {app.acting === "unlink" ? "One moment…" : "Remove"}
                      </Button>
                    )}
                  </li>
                );
              return (
                <li key={key}>
                  <button type="button" disabled={!placed.has(key)} onClick={() => open(key)}>
                    <Face kind={l.kind} logo={view?.logo} size={18} />
                    <strong>{view?.name ?? KIND_LABEL[l.kind]}</strong>
                    {view && <span>{KIND_LABEL[l.kind]}</span>}
                    {view && view.state !== "online" && <em data-tone={view.state}>{view.stateLabel}</em>}
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      )}
      <header className="ap-head">
        <h2>Comes from</h2>
      </header>
      <ul className="ap-uses">
        <li>
          <button type="button" disabled={!written && (!repo || !placed.has(repo))} onClick={() => (written ? visit("code") : open(repo!))}>
            <Face kind={source.kind === "repo" || source.kind === "git" ? "repo" : "service"} size={18} />
            {folder ? (
              // Two apps of one repository differ by nothing else, so it's never cut.
              <div>
                <strong>{from({ ...service, source: { ...source, root: undefined } as Service["source"] })}</strong>
                <span>
                  {folder}
                  {branch && `, ${branch}`}
                </span>
              </div>
            ) : (
              <>
                <strong>{from(service)}</strong>
                {branch && <span>{branch}</span>}
              </>
            )}
          </button>
        </li>
      </ul>
    </section>
  );
}
