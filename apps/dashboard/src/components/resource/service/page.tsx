import { Suspense, useMemo, useRef, type ReactNode } from "react";
import { ArchiveRestore, ArrowUpFromLine, ExternalLink, Globe, Moon, Pause, Play, Plus, Rocket, RotateCcw, RotateCw, Search, SquareTerminal, Sun } from "lucide-react";
import { onDemand } from "@/components/on-demand";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { ResourcePage } from "../head";
import { Outline } from "../outline";
import type { Action, KindPage, PageProps } from "../page";
import { Heard, Lost } from "../states";
import { Alerts } from "./alerts";
import { Backups } from "./backups";
import { goingOn } from "./backups-model";
import { Code } from "./code-place";
import { serviceAhead } from "./data";
import { DeployButton } from "./deploy";
import { Deployments } from "./deployments";
import { useDesk } from "./desk";
import { Domains } from "./domains";
import { Numbers } from "./figures-place";
import { Forms } from "./forms";
import { Jobs } from "./jobs";
import { Logs } from "./logs";
import { comingOf } from "./model";
import { Overview } from "./overview";
import { placeOf } from "./rights";
import { Settings } from "./settings";
import { Shell } from "./shell";
import { waysOf } from "./shell-open";
import { Data, linkedTo, Queries } from "./stored-place";
import { Variables } from "./variables";
import "./service.css";

/** What's wrong with an app and what was done to it before, as the canvas shows it beside the cards. */
const ProblemPanel = onDemand(() => import("@/components/workspace/team/problem-panel").then((m) => m.default));

function Page({ card, project, can }: PageProps) {
  const desk = useDesk(card, project, can);
  const { app, act, press, rights, look, host, promote } = desk;
  const promotes = !!promote;
  const up = useRef(promote);
  up.current = promote;
  const { asked, go } = usePageAddress();
  const env = app.env.value;
  const find = useRef<HTMLInputElement>(null);
  const vars = asked.place === "variables";
  const opens = rights.inside && !!env && !!app.service.value && waysOf(app.service.value, env, app.deploys.value ?? []).length > 0;
  const next = comingOf(app.pending.value?.code);
  const coming = next && next.name + next.is;
  const type = app.service.value?.run.type;
  const web = type === "web";
  const source = app.service.value?.source;
  // Only a function's code is written here, and only a disk is backed up. An address that asks for either waits until it's known what this is.
  const isCode = source ? source.kind === "upload" && !!source.function : asked.place === "code";
  // What a database made from a template holds is here; a roll Postgres has a page of its own, and only the queries kept with this service are here.
  const isDatabase = app.service.value ? !!app.service.value.template : asked.place === "data";
  const queries = app.service.value ? !isDatabase && linkedTo(desk).length > 0 : asked.place === "queries";
  const disk = app.service.value ? !!app.service.value.run.volume : asked.place === "backups";
  // The state speaks of the newest deployment while that's on its way: a press opens its log.
  const newest = app.service.value?.environments.find((e) => e.name === app.name)?.latest;
  const building = newest && (newest.status === "building" || newest.status === "deploying") ? newest : undefined;
  const forms = !!app.forms.value?.length || (asked.place === "forms" && (app.site || !app.deploys.value));

  const actions = useMemo(() => {
    const all: Action[] = [];
    if (env?.url && env.active) all.push({ id: "visit", name: "Open it", icon: ExternalLink, letter: "v", also: "visit url browser", run: () => void window.open(env.url!, "_blank", "noreferrer") });
    if (vars) all.push({ id: "find", name: "Find a variable", icon: Search, letter: "/", shown: false, run: () => find.current?.focus() });
    // It goes to the button. Pressing that is what opens one.
    if (opens) all.push({ id: "shell", name: "Open a shell", icon: SquareTerminal, also: "terminal ssh console exec", shown: false, run: () => go({ place: "shell", add: "one" }) });
    if (promotes) all.push({ id: "promote", name: "Promote to Production", icon: ArrowUpFromLine, also: "release staging live ship", run: () => up.current?.() });
    if (!env || !rights.deploy) return all;
    all.push({ id: "variable", name: "Add a variable", icon: Plus, letter: vars ? "n" : undefined, also: "new env paste", shown: false, run: () => go({ place: "variables", add: "one", item: null }) });
    const going = goingOn(env.volume_work);
    if (disk && env.active && !going) all.push({ id: "backup", name: "Back up its files", icon: ArchiveRestore, also: "volume disk snapshot copy", shown: false, run: () => void act.backUp() });
    if (disk && env.active && !going && can.in({ name: env.name }).manage) all.push({ id: "restore", name: "Restore its files", icon: RotateCcw, also: "volume disk backup back", shown: false, run: () => go({ place: "backups", item: null }) });
    if (web) all.push({ id: "domain", name: "Add a domain", icon: Globe, also: "address hostname dns", shown: false, run: () => go({ place: "domains", add: "one", item: null }) });
    if (env.active) {
      if (rights.run) all.push({ id: "job", name: "Run a command", icon: Play, also: "job task once seed migrate", shown: false, run: () => go({ place: "jobs", add: "one", item: null, run: null }) });
      all.push({ id: "again", name: next ? `Deploy it again, with ${next.name} (${next.is})` : "Deploy it again", icon: Rocket, also: "redeploy", run: () => void act.again() });
      if (env.state === "running") all.push({ id: "restart", name: "Restart", icon: RotateCw, run: () => void act.restart() }, { id: "sleep", name: "Put to sleep", icon: Moon, also: "stop", run: () => void act.sleep() });
      else if (type === "cron") all.push({ id: "run", name: "Run it now", icon: Play, letter: "r", also: "start cron", run: () => press({ do: "run" }) });
      else if (!env.paused && going !== "restore") all.push({ id: "wake", name: "Wake it", icon: Sun, also: "start", run: () => void act.wake() });
    }
    all.push(env.paused ? { id: "resume", name: "Resume", icon: Play, run: () => press({ do: "resume" }) } : { id: "pause", name: "Pause", icon: Pause, also: "stop", run: () => void act.pause() });
    return all;
  }, [env, opens, can, promotes, coming, rights.deploy, rights.run, act, press, vars, web, type, disk, go]);

  const at = (place: ReactNode) => (
    <Heard of={app.service} what="this service" waiting={<Outline />}>
      {() => place}
    </Heard>
  );
  return (
    <ResourcePage
      name={app.service.value?.name}
      logo={desk.logo}
      where={host}
      state={look.state}
      tone={look.tone}
      note={look.note}
      actions={actions}
      // Before its first deploy the overview has the button, beside what it's for. In Code it's the place's own.
      main={!!app.deploys.value?.length && !(isCode && asked.place === "code") && <DeployButton desk={desk} />}
      notice={!app.there && <Lost clear={() => go({ env: null }, true)}>{`This service has no ${asked.env} environment.`}</Lost>}
      onState={building ? () => desk.visit("logs", { show: "build", item: building.id, only: null, end: null, instance: null, find: null }) : desk.needs[0]?.id === "crash" ? () => desk.press(desk.needs[0].buttons.find((b) => b.do === "logs")!) : undefined}
      places={{ overview: at(<Overview desk={desk} />), data: isDatabase ? at(<Data desk={desk} />) : undefined, queries: queries ? at(<Queries desk={desk} />) : undefined, logs: at(<Logs desk={desk} />), variables: at(<Variables desk={desk} find={find} />), deployments: at(<Deployments desk={desk} />), numbers: at(<Numbers desk={desk} />), alerts: at(<Alerts desk={desk} />), code: isCode ? at(<Code desk={desk} />) : undefined, jobs: at(<Jobs desk={desk} />), shell: at(<Shell desk={desk} />), backups: disk ? at(<Backups desk={desk} />) : undefined, forms: forms ? at(<Forms desk={desk} />) : undefined, domains: at(<Domains desk={desk} />), settings: at(<Settings desk={desk} />) }}
      environment={placeOf(env)}
      beside={
        !!asked.problem && (
          <Beside title="What happened" close={() => go({ problem: null }, true)}>
            <div className="tw-column ap-problem">
              <Suspense>
                <ProblemPanel page project={project} card={"service:" + card.ref} alert={asked.problem} show={(alert) => go({ problem: alert })} close={() => go({ problem: null }, true)} />
              </Suspense>
            </div>
          </Beside>
        )
      }
    />
  );
}

export default { Page, before: serviceAhead } satisfies KindPage;
