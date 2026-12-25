import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, Search, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { describe } from "@/components/apps/activity";
import { ofAudit } from "@/components/workspace/team/did";
import { said } from "@/components/workspace/team/said";
import { appsApi, type AppEvent, type DeployStatus } from "@/lib/apps-api";
import { noticeFailed } from "@/lib/notice";
import { ApiError } from "@/lib/roll-api";
import { useWorkspace } from "@/lib/workspace-store";
import { PlaceTools } from "../named";
import { Choice } from "../settings";
import { Button, Failed, Heard, Lost, Say, Wait } from "../states";
import { bareDeploy, type Deploy } from "./data";
import type { Desk } from "./desk";
import { OneDeploy } from "./deployment";
import { FolderIn, takesFolder, useDrop } from "./folder";
import { titleOf } from "./model";
import { Line } from "./overview";
import { At, By, Environments } from "./parts";
import { DeployRows } from "./rows";
import { dayOf, endedFor, envName, sentence, stamp } from "./words";

const PAGE = 100;
const states: [DeployStatus | "", string][] = [
  ["", "All"],
  ["failed", "Failed"],
  ["ready", "Waiting to go live"],
  ["inactive", "Were live"],
  ["canceled", "Stopped"],
];

export function Deployments({ desk }: { desk: Desk }) {
  const { app, asked, go } = desk;
  const [state, setState] = useState<DeployStatus | "">("");
  const [typed, type] = useState("");
  const all = asked.show === "all";
  const takes = !all && takesFolder(desk);
  const { over, area } = useDrop(desk);
  // Why the newest push isn't live, and the way to let it.
  const held = desk.needs.find((n) => n.id === "held");
  return (
    <div className="ap-page ap-deployments" data-over={(takes && over) || undefined} {...(takes && area)}>
      <PlaceTools of={<Environments desk={desk} />}>
        <div className="ap-over">
          {!all && (
            <Menu>
              <MenuTrigger className="ap-pick" data-on={state || undefined} aria-label="Which ones">
                {states.find(([s]) => s === state)![1]}
                <ChevronDown />
              </MenuTrigger>
              <MenuPopup align="start">
                {states.map(([s, name]) => (
                  <MenuItem key={s} onClick={() => setState(s)}>
                    {name}
                    {s === state && <Check className="ml-auto" />}
                  </MenuItem>
                ))}
              </MenuPopup>
            </Menu>
          )}
          {!all && (
            <label className="ap-find">
              <Search />
              <input
                value={typed}
                onChange={(e) => type(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key !== "Escape" || !typed) return;
                  e.preventDefault();
                  e.stopPropagation();
                  type("");
                }}
                placeholder="Find a change or commit"
                aria-label="Find a deployment"
                autoComplete="off"
                spellCheck={false}
              />
              {typed && (
                <button type="button" aria-label="Clear" onClick={() => type("")}>
                  <X />
                </button>
              )}
            </label>
          )}
          <Choice
            label="What to show"
            value={all ? "all" : "deploys"}
            options={[
              ["deploys", "Deployments"],
              ["all", "Everything"],
            ]}
            onChange={(v) => go({ show: v === "all" ? "all" : null, item: null })}
          />
        </div>
      </PlaceTools>
      {held && (
        <section className="ap-needs" aria-label="Needs somebody">
          <Line need={held} desk={desk} />
        </section>
      )}
      {all ? (
        <Everything desk={desk} />
      ) : (
        <>
          {takes && <FolderIn desk={desk} wide held={over} />}
          <Heard of={app.deploys} what="its deployments">
            {(first) => <List key={app.name} desk={desk} first={first} state={state} typed={typed.trim()} clear={() => (setState(""), type(""))} />}
          </Heard>
        </>
      )}
    </div>
  );
}

function List({ desk, first, state, typed, clear }: { desk: Desk; first: readonly Deploy[]; state: DeployStatus | ""; typed: string; clear: () => void }) {
  const { app, asked, go } = desk;
  const { id, name } = app;
  const open = asked.item;
  /** Beyond what's kept fresh: pages somebody asked for, and one an address names. */
  const [older, setOlder] = useState<Deploy[]>([]);
  const [ended, setEnded] = useState(first.length < PAGE);
  const [asking, setAsking] = useState(false);
  const [wrong, setWrong] = useState<Error>();
  const [lost, setLost] = useState<string>();
  const all = useMemo(() => {
    const by = new Map([...older, ...first].map((d) => [d.id, d]));
    return [...by.values()].sort((a, b) => b.created_at - a.created_at);
  }, [first, older]);

  const here = !open || all.some((d) => d.id === open);
  useEffect(() => {
    if (here || lost === open) return;
    let gone = false;
    appsApi.deployment(id, name, open!).then(
      (d) => !gone && setOlder((was) => [...was, bareDeploy(d)]),
      (e: Error) => !gone && (e instanceof ApiError && e.status === 404 ? setLost(open) : setWrong(e)),
    );
    return () => void (gone = true);
  }, [here, lost, open, id, name]);

  const narrowed = !!state || !!typed;
  const [found, setFound] = useState<Deploy[]>();
  useEffect(() => {
    if (!narrowed) return setFound(undefined);
    let gone = false;
    const t = setTimeout(
      () =>
        appsApi.deploys(id, name, undefined, { ...(state && { status: state }), ...(typed && { q: typed }) }).then(
          (d) => !gone && (setFound(d.map(bareDeploy)), setWrong(undefined)),
          (e: Error) => !gone && setWrong(e),
        ),
      180,
    );
    return () => {
      gone = true;
      clearTimeout(t);
    };
  }, [narrowed, state, typed, id, name, first]);

  // The oldest of the pages in a row: one that an address brought in stands apart from them.
  const last = useRef<number>(undefined);
  const earlier = useCallback(async () => {
    setAsking(true);
    setWrong(undefined);
    try {
      const page = await appsApi.deploys(id, name, last.current ?? first.at(-1)?.created_at);
      last.current = page.at(-1)?.created_at ?? last.current;
      setOlder((was) => [...was, ...page.map(bareDeploy)]);
      setEnded(page.length < PAGE);
    } catch (e) {
      setWrong(e as Error);
    }
    setAsking(false);
  }, [id, name, first]);

  // A link from somewhere else can lead to one far down.
  const list = useRef<HTMLDivElement>(null);
  const shown = narrowed ? found : all;
  const there = !!shown?.some((d) => d.id === open);
  useEffect(() => {
    if (there) list.current?.querySelector("[data-open]")?.scrollIntoView({ block: "nearest" });
  }, [there, open]);

  if (wrong && !shown) return <Failed what="them" error={wrong} />;
  if (!shown) return <Wait />;
  return (
    <div className="ap-history" ref={list}>
      {lost && lost === open && <Lost clear={() => go({ item: null }, true)}>{`That deployment isn't in ${envName(name)}.`}</Lost>}
      {shown.length ? (
        <DeployRows desk={desk} deploys={shown} among={all} open={open}>
          {(d) => <OneDeploy desk={desk} d={d} />}
        </DeployRows>
      ) : narrowed ? (
        <Say title="None of them match" action={<Button onClick={clear}>Show all</Button>} />
      ) : (
        <Say title={`Nothing was deployed to ${envName(name)} yet`}>Each deploy stays here, so you can go back to one.</Say>
      )}
      {!narrowed && !ended && (
        <Button disabled={asking} onClick={() => void earlier()}>
          {asking ? "One moment…" : "Earlier"}
        </Button>
      )}
      {wrong && <p className="ap-none">{wrong.message}</p>}
    </div>
  );
}

const EVENTS = 200;
/** Without the environment, which stands over the list. */
const here = (says: string, e: AppEvent) => says.replace(` in ${e.environment}`, "");
/** What roll did or saw, in the page's words. What's rare keeps the words of the audit log. */
function happened(e: AppEvent, deploys: readonly Deploy[]): string {
  const of = deploys.find((d) => d.id === e.deployment);
  const name = of ? `“${titleOf(of, deploys).title}”` : "A deployment";
  const why = (key: string) => (e.data[key] ? `: ${String(e.data[key])}` : "");
  switch (e.kind) {
    case "deploy.started":
      return `${name} started to build`;
    case "deploy.active":
      return `${name} went live`;
    case "deploy.ready":
      return `${name} is built and waits to go live`;
    case "deploy.failed":
      return `${name} failed${why("error")}`;
    case "instance.crashed":
      return endedFor(e.data.reason, "an instance ended by itself");
    case "crash_loop":
      return `It keeps crashing, ${String(e.data.crashes ?? "several")} times in 10 minutes`;
    case "scale.out":
    case "scale.in":
      return `${String(e.data.to)} instances instead of ${String(e.data.from)}${why("reason")}`;
    default:
      return sentence(here(describe(e), e));
  }
}
/** What somebody did, after their name: in the words the project's own history has for it. */
function did(e: AppEvent, cards: ReturnType<typeof useWorkspace>["inventory"]): string {
  const { line } = said(ofAudit(e), new Map(), cards);
  return line[0].toLowerCase() + line.slice(1);
}
/** All that happened to the service here, and who changed what. */
function Everything({ desk }: { desk: Desk }) {
  const { app, who } = desk;
  const [older, setOlder] = useState<AppEvent[]>([]);
  const [ended, setEnded] = useState(false);
  const [asking, setAsking] = useState(false);
  const { inventory } = useWorkspace();
  return (
    <Heard of={app.events} what="what happened">
      {(first) => {
        const read = [...first, ...older.filter((e) => e.seq < (first.at(-1)?.seq ?? Infinity))];
        const all = read.filter((e) => !e.environment || e.environment === app.name);
        if (!all.length) return <Say title="Nothing happened yet">Deploys, crashes and what people change are written down here.</Say>;
        return (
          <div className="ap-history">
            <ul className="ap-events">
              {all.map((e, i) => {
                const day = dayOf(e.at);
                const person = e.kind.startsWith("audit.");
                const whole = describe(e, true);
                return (
                  <li key={e.seq} data-tone={/failed|crash|^alert\.(?!resolved)|expired|spend\.limit/.test(e.kind) ? "bad" : undefined}>
                    {(!i || day !== dayOf(all[i - 1].at)) && <h3>{day}</h3>}
                    <div>
                      <At ms={e.at}>{stamp(e.at).split(", ").at(-1)}</At>
                      {person ? <By who={who(typeof e.data.actor === "string" ? e.data.actor : null)} /> : null}
                      <span title={e.kind.endsWith(whole) ? undefined : whole}>{person ? did(e, inventory) : happened(e, app.deploys.value ?? [])}</span>
                    </div>
                  </li>
                );
              })}
            </ul>
            {!ended && read.length >= EVENTS && (
              <Button
                disabled={asking}
                onClick={async () => {
                  setAsking(true);
                  try {
                    const page = await appsApi.activity(app.id, true, read.at(-1)!.seq);
                    setOlder((was) => [...was, ...page]);
                    setEnded(page.length < EVENTS);
                  } catch (e) {
                    noticeFailed("Couldn't load what happened earlier", e);
                  }
                  setAsking(false);
                }}
              >
                {asking ? "One moment…" : "Earlier"}
              </Button>
            )}
          </div>
        );
      }}
    </Heard>
  );
}
