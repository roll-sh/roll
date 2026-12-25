import type { ReactNode } from "react";
import { appsApi, SERVICE_NAME } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import { showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { refreshInventory, workspace } from "@/lib/workspace-store";
import { undoDelete } from "../../workspace/settings/bring-back";
import { PlaceTools } from "../named";
import { useOpenCard } from "../open";
import { DeleteForGood, Line, Lines, Setting, SettingsPage, TextField, type Section } from "../settings";
import { Heard } from "../states";
import { dateAt } from "../trace";
import { AppsThatCan, KeysThatCan } from "../who-can";
import type { Desk } from "./desk";
import { listed, under } from "./model";
import { Environments } from "./parts";
import { GetsIn } from "./settings-access";
import { Away } from "./settings-away";
import { Build, Disk, Health, Source, Start } from "./settings-code";
import { Counts } from "./settings-counts";
import { Its } from "./settings-env";
import { Firewall } from "./settings-firewall";
import { Deploys, GoingLive, OnlyLook } from "./settings-live";
import { Network } from "./settings-net";
import { Visitors } from "./settings-out";
import { Password } from "./settings-password";
import { Copied, Is } from "./settings-parts";
import { useSettings, type Settings as S } from "./settings-save";
import { Size } from "./settings-size";
import { Work } from "./settings-work";
import { envName } from "./words";

export function Settings({ desk }: { desk: Desk }) {
  return (
    <div className="ap-settings">
      <PlaceTools of={<Environments desk={desk} />}>
        <Waits desk={desk} />
      </PlaceTools>
      <Heard of={desk.app.env} what="its settings">
        {(env) => <All key={env.name} desk={desk} />}
      </Heard>
    </div>
  );
}

/** What was changed and isn't live yet, with the button that makes it. */
function Waits({ desk }: { desk: Desk }) {
  const { app, needs, rights, press, visit } = desk;
  const newest = app.deploys.value?.[0];
  if (newest && under(newest))
    return (
      <button type="button" className="ap-waits" onClick={() => visit("deployments", { item: newest.id })}>
        <i className="ap-dot" data-tone="starting" />
        Deploying
      </button>
    );
  const need = needs.find((n) => n.id === "waits");
  if (!need) return null;
  return (
    <div className="ap-waits" role="status" data-felt={need.felt || undefined}>
      <strong>{need.title}</strong>
      {need.text && <span title={need.text}>{need.text}</span>}
      {rights.deploy &&
        need.buttons.map((b) => (
          <button type="button" key={b.name} className="ls-button" disabled={!!app.acting} onClick={() => press(b)}>
            {app.acting ? "One moment…" : `Deploy ${envName(app.name)}`}
          </button>
        ))}
    </div>
  );
}

function All({ desk }: { desk: Desk }) {
  const s = useSettings(desk);
  const { service, env, may, shared, kept } = s;
  const http = service.run.type === "web" && !service.run.tcp && !service.run.udp;
  /** What every environment runs with. In another one than Production it says so, as a change reaches both. */
  const everywhere = (id: string, title: string, children: ReactNode): Section => ({
    id,
    title,
    children: (
      <>
        {!shared && <p className="ap-only">The same in every environment, Production too.</p>}
        <OnlyLook s={s} shared />
        {children}
      </>
    ),
  });
  const here = (id: string, title: string, children: ReactNode): Section => ({
    id,
    title,
    children: (
      <>
        <OnlyLook s={s} shared={false} />
        {children}
      </>
    ),
  });
  const sections: Section[] = [
    everywhere("source", "Source", <Source s={s} />),
    ...(service.source.kind === "image" ? [] : [everywhere("build", "Build", <Build s={s} />)]),
    everywhere("start", "Start", <Start s={s} />),
    ...(service.run.type === "worker" || http ? [everywhere("work", "Work it gets", <Work s={s} />)] : []),
    ...(service.run.type === "cron" || service.run.udp ? [] : [everywhere("health", "Health", <Health s={s} />)]),
    ...(service.run.type === "cron" ? [] : [everywhere("counts", "Its own numbers", <Counts s={s} />)]),
    here("size", "Size", <Size s={s} />),
    ...(service.run.volume ? [everywhere("disk", "Disk", <Disk s={s} />)] : []),
    ...(service.template ? [here("password", "Password", <Password s={s} />)] : []),
    here("network", "Network", <Network s={s} />),
    here("deploys", "Deploys", <Deploys s={s} />),
    everywhere("live", "Going live", <GoingLive s={s} />),
    ...(http ? [here("access", "Who can open it", <GetsIn s={s} />)] : []),
    ...(service.run.type === "web" ? [here("firewall", "Firewall", <Firewall s={s} />)] : []),
    ...(http ? [here("visitors", "What visitors get", <Visitors s={s} />)] : []),
    here("environment", envName(env.name), <Its s={s} />),
    here("who", "Who can use it", <Who s={s} />),
    { id: "about", title: "About", children: <><About s={s} /><Away s={s} /></> },
    ...(may.manage ? [{ id: "delete", title: "Delete", last: true, children: <><DeleteHere s={s} /><Delete s={s} /></> }] : []),
  ];
  // What it is, how it runs, who gets what, and this environment. How it runs begins with the first of these three it has.
  const starts = [["health", "counts", "size"].find((id) => sections.some((x) => x.id === id)), "live", "environment"];
  return <SettingsPage key={env.name} sections={sections.map((x) => (starts.includes(x.id) ? { ...x, group: true } : x))} kept={kept} />;
}

function Who({ s: { env } }: { s: S }) {
  const where = envName(env.name);
  return (
    <>
      <AppsThatCan name="Apps that use it" />
      <KeysThatCan name={`Keys and agents that can deploy ${where}`} action="deploy" environment={env.name} />
      <KeysThatCan name={`Keys and agents that can see ${where}'s variables`} environment={env.name} />
    </>
  );
}

function About({ s }: { s: S }) {
  const { service, may } = s;
  return (
    <Setting name="Name" hint="Its variables and address stay as they are." control={may.service ? <TextField name="Name" value={service.name} wrong={(v) => (SERVICE_NAME.test(v) ? undefined : "Small letters, numbers and dashes, up to 32")} save={s.name} /> : <Is>{service.name}</Is>}>
      <Lines>
        <Line>
          <span>Made</span>
          <span className="ls-gap" />
          <b>{dateAt(service.created_at / 1000)}</b>
        </Line>
        <Line>
          <span>App</span>
          <span className="ls-gap" />
          <Copied text={service.id} />
        </Line>
      </Lines>
    </Setting>
  );
}

/** Only the environment that's chosen. Production goes with the app. */
function DeleteHere({ s: { service, env, desk } }: { s: S }) {
  if (env.name === PRODUCTION) return null;
  const own = env.domains.filter((d) => d.kind === "custom").map((d) => d.hostname);
  const copies = env.data?.branches.length;
  return (
    <DeleteForGood
      name={env.name}
      what="environment"
      says={`It stops, and its address, deployments, logs and variables go with it.${service.run.volume ? " So does its disk." : ""}${copies ? " Its copies of the data go too, unless another app here uses them." : ""}${own.length ? ` ${listed(own)} ${own.length === 1 ? "stops" : "stop"} answering.` : ""} Production isn't touched.`}
      done={async () => {
        await toDo(`Delete ${service.name}'s ${env.name}`, () => appsApi.removeEnvironment(service.id, env.name));
        desk.go({ env: null, item: null }, true);
        showNotice({ text: `${envName(env.name)} is gone. This is Production` });
        void desk.again();
        void refreshInventory().catch(() => {});
      }}
    />
  );
}

function Delete({ s: { service, env } }: { s: S }) {
  const { card, close, project, usedBy } = useOpenCard();
  const all = service.environments.map((e) => envName(e.name));
  const own = env.domains.filter((d) => d.kind === "custom").map((d) => d.hostname);
  const users = usedBy.map((u) => u.name);
  return (
    <DeleteForGood
      name={service.name}
      what="app"
      back="48 hours"
      says={
        <>
          It stops in {listed(all.length > 4 ? [...all.slice(0, 3), `${all.length - 3} more`] : all)}, and its deployments, logs and variables go with it.
          {service.run.volume && ` After 48 hours ${all.length > 1 ? "their disks are" : "its disk is"} deleted for good.`}
          {own.length > 0 && ` ${listed(own.length > 3 ? [...own.slice(0, 2), `${own.length - 2} more`] : own)} ${own.length === 1 ? "stops" : "stop"} answering.`}
          {users.length > 0 && ` ${listed(users)} ${users.length === 1 ? "uses" : "use"} it, and can't any more.`}
        </>
      }
      done={async () => {
        await toDo(`Delete ${service.name}`, () => appsApi.remove(service.id));
        const spot = project.resources.find((r) => r.kind === "service" && r.ref === card.ref);
        close();
        // The server took its card off the canvas.
        workspace.forget("service", card.ref);
        showNotice({ text: `Deleted ${service.name}. You can bring it back for 48 hours`, action: { label: "Bring it back", run: () => void undoDelete(service.id, service.name, project, spot) } });
      }}
    />
  );
}
