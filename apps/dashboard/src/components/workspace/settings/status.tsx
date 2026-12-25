import { useEffect, useRef, useState } from "react";
import { ArrowRight, ArrowUpRight } from "lucide-react";
import { appsApi, type Environment, type Service, type StatusPage } from "@/lib/apps-api";
import { saving, setKnown, useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import type { Address } from "../../resource/address";
import { Setting } from "../../resource/settings";
import { hearing } from "../../resource/service/settings-save";
import { Is, Text, Unread } from "../../resource/service/settings-parts";
import type { May } from "../may";
import { Incidents } from "./incidents";
import { OwnDomain } from "./own-domain";
import { Asks, CopyText, names, orNone, Several, useSeen, type Of } from "./parts";
import { few, some } from "./words";

type Item = StatusPage["items"][number];
const production = "production";
const keyOf = ({ service, environment = production, check, heartbeat }: Item) => JSON.stringify([service, environment, check ?? null, heartbeat ?? null]);
type Checked = readonly { item: Item; name: string }[];
/** What an item is called on the page (`shown` in crates/apps-control/src/status_page.rs). */
const called = (services: readonly Service[], { service, environment = production, check, heartbeat }: Item) =>
  `${services.find((s) => s.id === service)?.name ?? "A deleted app"}${environment === production ? "" : ` (${environment})`} · ${check ?? heartbeat}`;
/** All that can be on the page: a preview never is. Only an environment itself says what's checked in it, so they're asked, a few at once. */
export async function readChecked(services: readonly Service[], ask: (service: string, environment: string) => Promise<Environment> = appsApi.environment): Promise<Checked> {
  const all = services.flatMap((s) => s.environments.filter((e) => !e.ephemeral).map((e) => ({ service: s.id, environment: e.name })));
  const items: Item[] = [];
  for (let i = 0; i < all.length; i += 8)
    for (const { at, env } of await Promise.all(all.slice(i, i + 8).map(async (at) => ({ at, env: await ask(at.service, at.environment) }))))
      items.push(...(env.checks ?? []).map((c) => ({ ...at, check: c.name })), ...(env.heartbeats ?? []).map((h) => ({ ...at, heartbeat: h.name })));
  return items.map((item) => ({ item, name: called(services, item) }));
}

/** Where each app's checks are made. A project with more apps than a few has the words alone. */
function ToChecks({ services, address }: { services: readonly Service[]; address: Address }) {
  return (
    services.length < 5 && (
      <span className="ps-to">
        {services.map((s) => (
          <button key={s.id} type="button" className="ls-button" onClick={() => address.open(`service:${s.id}`, { place: "alerts", item: "checks" })}>
            {services.length === 1 ? "Add a check" : s.name}
            <ArrowRight />
          </button>
        ))}
      </span>
    )
  );
}

/** The page anybody can open, with what works and what doesn't. */
export function Status({ project, may, kept, address, services = [], rights }: Of & { address: Address; services?: readonly Service[]; rights?: May }) {
  const path = `/v1/apps/projects/${encodeURIComponent(project.id)}/status-page`;
  const heard = useKnown<StatusPage | null>(path, { read: () => appsApi.statusPage(project.id).catch(orNone) });
  const here = useRef<HTMLDivElement>(null);
  const seen = useSeen(here);
  const [asks, ask] = useState<boolean>();
  const checked = useKnown<Checked>(`/v1/apps/projects/${encodeURIComponent(project.id)}/checked`, { read: () => readChecked(services), still: !seen && !asks });
  /** What was pressed is gone then: its link has the focus, or the button that makes it again. */
  const [fresh, turned] = useState<"made" | "down">();
  const there = !!heard.value;
  useEffect(() => {
    if (there && fresh === "made") here.current!.querySelector<HTMLElement>(".ps-open")!.focus({ preventScroll: true });
  }, [there, fresh]);
  const page = heard.value;
  const all = checked.value;
  if (page === undefined) return heard.error ? <Unread name="A page for everybody" again={() => void heard.again()} /> : <Setting name="A page for everybody" />;
  const empty = all?.length === 0 && `Nothing is checked yet, so ${page ? "there's nothing on it" : "it would be empty"}. An app's checks are made under its Alerts.`;

  const down = async () => {
    await saving(path, () => toDo("Take the status page down", () => appsApi.deleteStatusPage(project.id)));
    setKnown<StatusPage | null>(path, () => null);
  };
  if (!page)
    return (
      <div ref={here}>
        <Setting
          name="A page for everybody"
          hint={may ? empty || "Anybody can see on it what works and what doesn't: the names of your checks and heartbeats, and nothing else." : "There's none. An admin can make it."}
          control={
            may &&
            !asks && (
              <button type="button" className="ls-button" autoFocus={fresh === "down" || asks === false} onClick={() => ask(true)}>
                Make it…
              </button>
            )
          }
        >
          {may &&
            (asks ? (
              <Asks
                label="Make the status page"
                rows={[
                  ["Anybody can read", !all ? (checked.error ? "The names of all your checks and heartbeats. They couldn't be read just now." : "…") : all.length ? `${few(all.map((a) => a.name), 12)}. For each, whether it works.` : "Nothing yet. Nothing is checked."],
                  ["Checked later", "It's on the page too, until you choose what is."],
                  ["Where", "At an address of its own, which roll makes. Whoever has it needs no account."],
                ]}
                verb="Make it"
                close={() => ask(false)}
                run={async () => {
                  const now = await saving(path, () => toDo("Make the status page", () => appsApi.putStatusPage(project.id, { title: `${project.name} status` })));
                  turned("made");
                  ask(undefined);
                  setKnown<StatusPage | null>(path, () => now);
                  kept.keep("Anybody can open it now", () => void kept.save(down, { say: "Nobody can open it any more" }));
                }}
              />
            ) : (
              empty && <ToChecks services={services} address={address} />
            ))}
        </Setting>
      </div>
    );

  /** Sent whole. One that's been taken down meanwhile isn't made again by it. */
  const change = (to: Partial<Pick<StatusPage, "title" | "items">>, say?: string) => {
    const was = Object.fromEntries(Object.keys(to).map((k) => [k, page[k as keyof typeof to]])) as typeof to;
    const put = (x: typeof to) => setKnown<StatusPage | null>(path, (now) => now && { ...now, ...x });
    const go = async (x: typeof to) => {
      put(x);
      const now = await saving(path, () =>
        toDo("Change the status page", async () => {
          const { title, items } = await appsApi.statusPage(project.id);
          return appsApi.putStatusPage(project.id, { title, items, ...x });
        }),
      );
      setKnown<StatusPage | null>(path, () => now);
    };
    void kept.save(() => go(to), { say, undo: () => go(was), back: () => put(was), refused: hearing() });
  };
  const writes = rights?.arranges ?? may;
  const host = page.url.replace(/^https?:\/\//, "");
  const on = page.items.map(keyOf);
  // Until they're all known, those that were picked still have a name.
  const of = (all ?? page.items.map((item) => ({ item, name: called(services, item) }))).map((a) => [keyOf(a.item), a.name] as const);
  return (
    <div ref={here}>
      <Setting
        name="Its address"
        hint="Anybody can open it, without signing in."
        control={
          <>
            <CopyText text={page.url} shown={host} what="its address" />
            <a className="ls-button ps-open" href={page.url} target="_blank" rel="noreferrer">
              Open
              <ArrowUpRight />
            </a>
          </>
        }
      />
      <Incidents project={project} kept={kept} path={path} writes={writes} />
      <Setting
        name="What's on it"
        hint={empty || (checked.error && !all ? "What's checked couldn't be read." : all && !on.length ? `Anybody can read these names: ${few(all.map((a) => a.name))}.` : "Anybody can read their names.")}
        control={
          !empty &&
          (checked.error && !all ? (
            <button type="button" className="ls-button" onClick={() => void checked.again()}>
              Try again
            </button>
          ) : may && all ? (
            <Several
              label="What's on the status page"
              every="Everything that's checked"
              of={of}
              on={on}
              says={(now) => names(now, of, "Everything that's checked")}
              save={(keys) => change({ items: all.filter((a) => keys.includes(keyOf(a.item))).map((a) => a.item) })}
            />
          ) : (
            <Is>{names(on, of, "Everything that's checked")}</Is>
          ))
        }
      >
        {may && empty && <ToChecks services={services} address={address} />}
      </Setting>
      <Text name="Its title" may={may} value={page.title} none="Status" words wrong={(v) => (v.length > 80 ? "That's too long for a title" : undefined)} save={(title) => change({ title: title ?? "Status" })} />
      <OwnDomain
        kept={kept}
        path={`${path}/domain`}
        api={{ read: () => appsApi.statusDomain(project.id), set: (h) => appsApi.setStatusDomain(project.id, h), verify: () => appsApi.verifyStatusDomain(project.id), remove: () => appsApi.removeStatusDomain(project.id) }}
        may={writes}
        takes={rights?.on("project", "delete") ?? may}
        name="A domain of yours"
        hint={`The page answers there besides ${host}.`}
        example="status.example.com"
        works="The page answers there too."
        loses={`The page answers only at ${host} then.`}
      />
      {may && (
        <Setting
          name="Take it down"
          hint={!asks && "Nobody can open it then."}
          control={
            !asks && (
              <button type="button" className="ls-button" onClick={() => ask(true)}>
                Take it down
              </button>
            )
          }
        >
          {asks && (
            <Asks
              label="Take the status page down"
              rows={[
                ["Stops", `${host} answers nobody any more, nor does a domain of your own it has.`],
                ["Deleted", "The incidents on it. A page made again gets another address."],
                ["Stays", all?.length ? `${some(all.length, "check")} and what ${all.length === 1 ? "it" : "they"} found.` : null],
              ]}
              verb="Take it down"
              ends
              close={() => ask(false)}
              run={async () => {
                turned("down");
                await down();
                ask(undefined);
                kept.keep("The status page is down");
              }}
            />
          )}
        </Setting>
      )}
    </div>
  );
}
