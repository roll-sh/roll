import { useEffect, useRef, useState } from "react";
import { Check, Copy } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { copySecret } from "@/lib/clipboard";
import { unlessHeld } from "@/lib/held-key";
import { setKnown, useKnown } from "@/lib/known";
import { appsApi, type EnvironmentSummary } from "@/lib/apps-api";
import { ApiError, call, callQuiet } from "@/lib/roll-api";
import type { ApiKey, App, AppElsewhere, SigningKeys } from "@/lib/tasks-api";
import { tasksServersApi, type TasksServer } from "@/lib/tasks-servers";
import { useViewer } from "@/lib/viewer";
import type { RoleRules } from "@/lib/workspace-api";
import { workspace } from "@/lib/workspace-store";
import { useCovered } from "../covered";
import { reworded } from "../doing";
import { useOpenCard, type User } from "../open";
import { pastStop } from "../service/stopped";
import { AskAdmins } from "../people";
import { Protecting } from "../protecting";
import { AddLine, DeleteForGood, Line, Lines, Setting, SettingsPage, TextField, useKept } from "../settings";
import { Button, Heard } from "../states";
import { money } from "../spend";
import { useCopied } from "../top-row";
import { AppsThatCan, KeysThatCan, useReach, useRolesCount, WhoCan } from "../who-can";
import { change, contentsOf, useAbout, useApps, useCost, useKeys, useQueues, useSigned, useTasks, useWorkers, type Key, type Source } from "./data";
import { Ways, whereOf } from "./first";
import { LimitAsk, type Limit } from "./limit";
import { nameOf, type Answer } from "./opened";
import { Held, useOpened } from "./run";
import { dated, keyOf, oftenOf, since, whyOf } from "./words";
import { useCopies, useShownOnce } from "../here";

type Kept = ReturnType<typeof useKept>;
const because = (e: unknown) => {
  throw reworded(e, whyOf(e));
};
export function Settings() {
  const { base } = useTasks();
  const { card, can, close } = useOpenCard();
  const { services, others } = useConnected(can.manage ? base : null);
  const about = useAbout(card.ref);
  // The one a roll comes with is the operator's: it has no name of its own and is never deleted.
  const own = card.ref !== "default";
  // Until a role in the project counts here, and it's known to, protecting it changes nothing for anybody.
  const counts = useRolesCount();
  const viewer = useViewer();
  const all = useKept();
  // Whatever isn't saved says why in Tasks' words.
  const kept: Kept = { ...all, save: (run, how) => all.save(() => run().catch(because), how && { ...how, undo: how.undo && (() => how.undo!().catch(because)) }) };
  // The machines are the operator's.
  const operator = viewer.status === "signed_in" && viewer.admin;
  return (
    <SettingsPage
      kept={kept}
      sections={[
        { id: "apps", title: "Apps", children: <Apps kept={kept} /> },
        ...(can.manage
          ? [
              {
                id: "keys",
                title: "API keys",
                children: (
                  <>
                    <Keys kept={kept} />
                    <ServiceKeys kept={kept} />
                  </>
                ),
              },
              { id: "signing", title: "Signing keys", children: <Signing kept={kept} /> },
            ]
          : []),
        {
          id: "connect",
          title: "Connect",
          children: (
            <Setting name="From your code" hint={<span className="tk-at">Everything is at {whereOf(base)}</span>}>
              <Ways />
            </Setting>
          ),
        },
        {
          id: "who",
          title: "Who can use it",
          children: (
            <>
              {own && counts && <Heard of={about} what="whether it's protected">{(server) => <Protected kept={kept} server={server} />}</Heard>}
              <WhoCan name="See what runs and messages hold" others="its functions, when they ran and how it went" />
              <AppsThatCan more={others} />
              {counts && <KeysThatCan />}
              {counts === false && <p className="tk-quiet">Whoever has one of its API keys can too, and so can a token of roll&apos;s that reads Tasks.</p>}
            </>
          ),
        },
        ...(operator ? [{
              id: "workers",
              title: "Running it",
              children: (
                <>
                  <Workers />
                  <Costs />
                </>
              ),
            }] : []),
        ...(own ? [{ id: "about", title: "About", children: <Heard of={about} what="its name">{(server) => <About kept={kept} server={server} />}</Heard> }] : []),
        ...(own && can.manage
          ? [
              {
                id: "delete",
                title: "Delete",
                last: true,
                children: (
                  <DeleteForGood
                    name={card.name}
                    what="Tasks"
                    says={`Its functions stop, runs that aren't over end where they are, and its schedules, messages, keys and history go with it.${services.length ? ` ${listed(services.map((u) => u.name))} ${services.length === 1 ? "connects" : "connect"} to it, and can't any more.` : ""}`}
                    done={async () => {
                      await tasksServersApi.remove(card.ref).catch(because);
                      close();
                      // roll took its card off the canvas with it.
                      workspace.forget("tasks", card.ref);
                    }}
                  />
                ),
              },
            ]
          : []),
      ]}
    />
  );
}

/** Whether developers work with it as they do with what isn't production. */
function Protected({ kept, server }: { kept: Kept; server: TasksServer }) {
  const { base } = useTasks();
  const { can, usedBy } = useOpenCard();
  const { name } = server;
  const held = useKeys(can.manage ? base : null).value?.filter(ofService) ?? [];
  const services = [...new Set(held.map((k) => keyOf(k.name, usedBy).service ?? k.name))];
  // Its own list below, and the keys': one answer.
  const who = useReach("reveal");
  const set = (to: boolean) => change(server, { protected: to }, who.again);
  const [asking, ask] = useState(false);
  return (
    <>
      <Setting
        name="Protected"
        hint={
          <>
            {server.protected ? "Only admins see what its runs and messages hold, and run or change anything here. " : "Developers see what its runs and messages hold, and run and change things here too. "}
            {server.protected && !can.manage && <AskAdmins />}
            {server.protected && services.length > 0 && `${new Intl.ListFormat("en-US").format(services)} still ${services.length === 1 ? "uses" : "use"} it with ${services.length === 1 ? "its" : "their"} own key${services.length === 1 ? "" : "s"}.`}
          </>
        }
        control={
          <Switch
            checked={server.protected}
            disabled={!can.manage}
            aria-label="Protected"
            onCheckedChange={async (v) => {
              if (v) return ask(true);
              if (!(await confirmAction(`Open ${name} to developers? They see what its runs and messages hold, and can run, pause and change things in it.`, { action: "Open it", danger: false }))) return;
              void kept.save(() => set(false), { say: `Developers can work with ${name} now`, undo: () => set(true) });
            }}
          />
        }
      />
      <Protecting of={{ kind: "tasks", ref: server.id, name }} open={asking} close={() => ask(false)} protect={() => void kept.save(() => set(true), { say: `Only admins work with ${name} now`, undo: () => set(false) })} />
    </>
  );
}

function About({ kept, server }: { kept: Kept; server: TasksServer }) {
  const { can } = useOpenCard();
  const { id, name, created_at } = server;
  const [copied, copy] = useCopied();
  const named = (to: string) => change(server, { name: to }, async () => {});
  return (
    <Setting
      name={can.change && "Name"}
      hint={can.change && "Your code reaches it by its address, which stays the same."}
      control={can.change && <TextField name="Name" words value={name} wrong={(v) => (v.trim() && v.length <= 64 ? undefined : "A name is 1 to 64 characters.")} save={(to) => void kept.save(() => named(to), { say: `It's called ${to} now`, undo: () => named(name) })} />}
    >
      <Lines>
        {created_at && (
          <Line>
            <span>Made</span>
            <span className="ls-gap" />
            <b>{dated(created_at)}</b>
          </Line>
        )}
        <Line>
          <span>Id</span>
          <span className="ls-gap" />
          <button type="button" className="ls-copy tk-id" title="Copy" aria-label={copied ? "Copied" : `Copy ${id}`} onClick={() => copy(id)}>
            {copied ? <Check /> : <Copy />}
            {id}
          </button>
        </Line>
      </Lines>
    </Setting>
  );
}

const listed = (all: readonly string[]) => new Intl.ListFormat("en-US").format(all);
const bare = (url: string) => url.replace(/^https?:\/\//, "");
const fns = (n: number) => `${n} ${n === 1 ? "function" : "functions"}`;
const elsewhereOf = (e: unknown) => (e instanceof ApiError && (e.body as AppElsewhere | undefined)?.code === "app_elsewhere" ? (e.body as AppElsewhere) : undefined);
/** A copy of an app says the same id, and adding it would take the place of the one people use. So: where that is, and what it would lose. */
export function moves({ id, from, to, functions, schedules }: AppElsewhere) {
  const some = (all: string[]) => listed(all.length > 5 ? [...all.slice(0, 4), `${all.length - 4} more`] : all);
  const goes = [
    schedules.length && `${schedules.length === 1 ? "This schedule goes" : `These ${schedules.length} schedules go`}: ${some(schedules.map((s) => `${s.function} (${oftenOf(s.cron, s.tz).replace(/^./, (c) => c.toLowerCase())})`))}.`,
    functions.length && `It doesn't have ${some(functions)}, so ${functions.length === 1 ? "that stops, and its" : "those stop, and their"} runs that aren't over fail.`,
  ].filter(Boolean);
  const where = from === to ? `${id} is at another path of ${bare(from)} today. Move it?` : `${id} is at ${bare(from)} today. Move it to ${bare(to)}?`;
  return `${where} Its functions run there from then on. ${goes.length ? goes.join(" ") : "Nothing it does now goes."} If this is a copy, for staging, give it another appId in its code, or a Tasks server of its own.`;
}
/** Where its functions live: roll asks each address what's there. */
function Apps({ kept }: { kept: Kept }) {
  const { base, functions, schedules } = useTasks();
  const { can } = useOpenCard();
  const apps = useApps(base);
  const [busy, set] = useState<string>();
  const heard = () => Promise.all([apps.again(), functions.again(), schedules.again()]);
  const sync = async (key: string, app: { url: string; move?: boolean } | { id: string }, say: (a: App) => string): Promise<void | false> => {
    set(key);
    let said = "";
    let elsewhere: AppElsewhere | undefined;
    await kept.save(
      async () => {
        const got = await call<App>("POST", `${base}/apps`, app).catch((e) => {
          elsewhere = elsewhereOf(e);
          if (!elsewhere) throw e;
        });
        if (!got) return;
        said = say(got);
        await heard();
      },
      { say: () => said },
    );
    set(undefined);
    // A yes that was refused leaves the address too, to change or to add again.
    if (!elsewhere) return "move" in app && !said ? false : undefined;
    kept.done();
    if (!("url" in app)) return;
    if (!(await confirmAction(moves(elsewhere), { action: "Move it", danger: elsewhere.schedules.length + elsewhere.functions.length > 0 }))) return false;
    return sync(key, { url: app.url, move: true }, (a) => `${a.id} is at ${bare(elsewhere!.to)} now`);
  };
  const again = (a: Source) => sync(a.id, { id: a.id }, () => "Read again");
  const remove = async (a: Source) => {
    if (!(await confirmAction(`Remove ${a.id}? Its ${fns(a.functions)} ${a.functions === 1 ? "stops" : "stop"}, runs that aren't over are canceled, and schedules its code asked for go. Adding its address again brings back what's in it, not the runs.`, { action: "Remove it" }))) return;
    void kept.save(
      async () => {
        await call("DELETE", `${base}/apps/${encodeURIComponent(a.id)}`);
        await heard();
      },
      { say: `${a.id} was removed` },
    );
  };
  return (
    <Setting name="Where your functions live" hint="roll asks each address which functions it has, and calls them there.">
      <Heard of={apps} what="its apps">
        {(all) => (
          <Lines>
            {all.map((a) => (
              <Line key={a.id} remove={can.manage ? () => void remove(a) : undefined} label={`Remove ${a.id}`}>
                <b>{a.id}</b>
                <span data-wide title={a.url}>
                  {bare(a.url)}
                </span>
                <span className="ls-gap" />
                <span className="ls-less">
                  {a.sdk && `${a.sdk}, `}
                  {fns(a.functions)}, read {since(a.synced_at)}
                </span>
                {can.change && (
                  <button className="ls-button" disabled={busy === a.id} onClick={() => void again(a)}>
                    {busy === a.id ? "Reading…" : "Read again"}
                  </button>
                )}
              </Line>
            ))}
            {!all.length && (
              <Line>
                <span>None yet</span>
              </Line>
            )}
          </Lines>
        )}
      </Heard>
      {!!apps.value?.length && can.contents && (
        <div className="tk-whole">
          <Held says="Show the whole addresses" open={() => Promise.all(apps.value!.map(async ({ id }) => [id, (await contentsOf(`${base}/apps/${encodeURIComponent(id)}`, async () => (await callQuiet<App[]>(`${base}/apps`)).find((a) => a.id === id)))?.url] as const))}>
            <p className="tk-quiet">What&apos;s after the host can be a key.</p>
          </Held>
        </div>
      )}
      {can.change && can.contents && (
        <AddLine hint="https://my-app.example.com/api/tasks" check={(v) => (/^https?:\/\/[^/\s]/.test(v) ? undefined : "An address starts with https:// or http://")} add={(url) => sync("", { url, move: false }, (a) => `${a.id} is in, with ${fns(a.functions.length)}`)}>
          {busy === "" ? "Reading it…" : "Add an app"}
        </AddLine>
      )}
    </Setting>
  );
}

/** Made by connecting a service: a full one, until services got smaller keys. */
/** A server from before keys said so only has it in the name. */
const ofService = (k: Key) => k.kind === "service" || !!k.service || !!keyOf(k.name, []).service;
const usedWhen = (k: Key) => (k.last_used_at ? `Used ${since(k.last_used_at)}` : `Never used, made ${dated(k.created_at)}`);
async function dropKey(base: string, id: string) {
  await call("DELETE", `${base}/api-keys/${encodeURIComponent(id)}`);
  setKnown<Key[]>(`${base}/api-keys`, (all) => all.filter((x) => x.id !== id));
}
/** `name`: what it's called here. */
async function revoke(kept: Kept, base: string, k: Key, name: string) {
  if (!(await confirmAction(`Revoke ${name}? ${k.last_used_at ? `It was used ${since(k.last_used_at)}. ` : ""}Whatever uses it is refused from then on, and it can't be brought back.`, { action: "Revoke it" }))) return;
  void kept.save(
    async () => {
      await dropKey(base, k.id);
    },
    { say: `${name.replace(/^./, (c) => (name === k.name ? c : c.toUpperCase()))} was revoked` },
  );
}
/** Those the project's services have, each made when it was connected. */
function ServiceKeys({ kept }: { kept: Kept }) {
  const { base, schedules } = useTasks();
  const { card, usedBy } = useOpenCard();
  const { services } = useConnected(base);
  const keys = useKeys(base);
  const queues = useQueues(base, 30_000);
  // Until this roll opens Tasks to a project's people, a service gets a full key each time.
  const small = useKnown<RoleRules>("/v1/workspace/roles").value?.products.includes("tasks");
  const [busy, set] = useState<string>();
  const [asked, ask] = useState<{ of: Limit; open: boolean }>();
  const all = keys.value?.filter(ofService);
  if (!all?.length) return null;
  const limit = async (service: string, name: string) => {
    // Theirs or a person's: nothing says, so from then on no service changes them.
    const left = [
      ...(schedules.value ?? []).filter((s) => !s.by && !s.own).map((s) => ({ what: "Schedule", name: s.label ?? s.cron })),
      ...(queues.value ?? []).filter((q) => !q.by && !q.name.startsWith("fn:")).map((q) => ({ what: "Queue", name: q.name })),
    ];
    const yes = await new Promise<boolean>((answer) => ask({ of: { name, left, answer }, open: true }));
    ask((a) => a && { ...a, open: false });
    if (!yes) return;
    set(service);
    let waits = "";
    await kept.save(
      async () => {
        const { waiting } = await appsApi.rotateLink(service, "tasks", card.ref);
        if (waiting.length) waits = `. In ${listed(waiting)} it keeps the full one until its next deploy`;
        await keys.again();
      },
      { say: () => `${name}'s key is limited now${waits}` },
    );
    set(undefined);
  };
  return (
    <Setting
      name="Keys your services have"
      hint={`Each was made when the service was connected. ${all.some((k) => k.kind === "service") ? `With it the service sends, runs, takes from queues, and keeps its own functions, queues and schedules. It can listen to every event sent to ${card.name} and take from its other queues too, but opens nothing else that's stored, can't change the server, and only hears how its own functions' runs end. One that looks after everybody's failed runs needs a key from the list above.` : "It's a full key, like the ones above."}${small && all.some((k) => k.kind === "service") && all.some((k) => k.kind !== "service") ? " A full key can do what the ones above can." : ""}`}
    >
      <Lines>
        {all.map((k) => {
          const name = keyOf(k.name, services).service ?? k.name;
          return (
            <Line key={k.id} remove={() => void revoke(kept, base, k, `the key of ${name}`)} label={`Revoke the key of ${name}`}>
              <b data-wide>{name}</b>
              <code>{k.prefix}…</code>
              <span className="ls-gap" />
              <span className="ls-less">{small && k.kind !== "service" ? "Full key" : usedWhen(k)}</span>
              {small && k.kind !== "service" && k.service && usedBy.some((s) => s.id === k.service) && (
                <button className="ls-button" disabled={!!busy} onClick={() => void limit(k.service!, name)}>
                  {busy === k.service ? "Deploying…" : "Limit it"}
                </button>
              )}
            </Line>
          );
        })}
      </Lines>
      {asked && <LimitAsk {...asked} gone={() => ask(undefined)} />}
    </Setting>
  );
}

function Keys({ kept }: { kept: Kept }) {
  const { base } = useTasks();
  const keys = useKeys(base);
  const [made, show] = useShownOnce<{ name: string; token: string }>("the new key");
  const add = (name: string) =>
    kept.save(
      async () => {
        const { id, token } = await call<ApiKey & { token: string }>("POST", `${base}/api-keys`, { name });
        show({ name, token }, { name: `The key ${name}`, end: () => dropKey(base, id) });
        await keys.again();
      },
      { say: `${name} was made` },
    );
  return (
    <Setting name="For code that starts things here" hint="It goes in ROLL_TASKS_TOKEN.">
      <Heard of={keys} what="its keys">
        {(all) => (
          <Lines>
            {all.filter((k) => !ofService(k)).map((k) => (
              <Line key={k.id} remove={() => void revoke(kept, base, k, k.name)} label={`Revoke ${k.name}`}>
                <b data-wide>{k.name}</b>
                <code>{k.prefix}…</code>
                <span className="ls-gap" />
                <span className="ls-less">{usedWhen(k)}</span>
              </Line>
            ))}
            {all.every(ofService) && (
              <Line>
                <span>None yet</span>
              </Line>
            )}
          </Lines>
        )}
      </Heard>
      {made && <Once name={made.name} value={made.token} done={() => show(undefined)} />}
      <AddLine hint="What it's for, as production" check={(v) => (keys.value?.some((k) => k.name === v) ? "There is one with that name." : undefined)} add={(name) => void add(name)}>
        New key
      </AddLine>
    </Setting>
  );
}
function Once({ name, value, done }: { name: string; value: string; done: () => void }) {
  const [copied, set] = useState(false);
  const here = useRef<HTMLDivElement>(null);
  useEffect(() => void here.current!.scrollIntoView({ block: "nearest" }), []);
  return (
    <div className="tk-once" role="status" ref={here}>
      <p>
        <b>{name}</b> It&apos;s only shown now.
      </p>
      <div className="tk-code">
        <pre>{value}</pre>
        <Button onClick={() => void copySecret(value).then(() => set(true), () => {})}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </Button>
        <Button onClick={done}>Done</Button>
      </div>
    </div>
  );
}

type Connected = Pick<User, "id" | "name">;
/**
 * The services connected here, also another project's: each has a key named after it. One that can't be read
 * goes by its id. `unread`: nothing says which there are.
 */
function useConnected(base: string | null) {
  const { usedBy } = useOpenCard();
  const keys = useKeys(base);
  const ids = [...new Set(keys.value?.flatMap((k) => k.service ?? keyOf(k.name, []).service ?? []))].filter((id) => !usedBy.some((s) => s.id === id)).sort();
  const named = useKnown<Connected[]>(ids.length ? `${base}/api-keys?of=${ids}` : null, {
    every: 30_000,
    read: () => Promise.all(ids.map((id) => appsApi.service(id).then(({ name }) => ({ id, name }), () => ({ id, name: id })))),
  });
  const others = named.value ?? ids.map((id) => ({ id, name: id }));
  return {
    services: [...usedBy, ...others],
    /** Those the project's canvas doesn't show. */
    others,
    unread: !keys.value,
    ready: !!(keys.value || keys.error) && (!ids.length || !!(named.value || named.error)),
  };
}

/** The live deployments of the services here from before a moment: the last change of the keys, so they don't have the new ones. */
type Behind = Connected & { envs: EnvironmentSummary[]; going: boolean };
/** `unseen`: gone, or in a project this person can't open, so nothing says which keys they have. */
type Deployed = { late: Behind[]; unseen: readonly Connected[] };
const goes = ["queued", "building", "deploying"];
const useBehind = (base: string, services: readonly Connected[], before: number | undefined) =>
  useKnown<Deployed>(before && services.length ? `${base}/stats?behind=${before},${services.map((s) => s.id)}` : null, {
    every: 5000,
    read: async () => {
      const all = await Promise.all(
        services.map(async (s) => {
          const environments = await appsApi.service(s.id).then((it) => it.environments, (e) => {
            if (e instanceof ApiError && (e.status === 404 || e.status === 403)) return undefined;
            throw e;
          });
          return { s, envs: environments?.filter((e) => !e.ephemeral && e.active && e.active.created_at < before!) };
        }),
      );
      return {
        late: all.flatMap(({ s, envs }) => (envs?.length ? { ...s, envs, going: envs.some((e) => goes.includes(e.latest?.status ?? "")) } : [])),
        unseen: all.flatMap(({ s, envs }) => (envs ? [] : s)),
      };
    },
  });

/** What an app checks a call with, to know that it's roll that calls. Reading them goes on record, so they're only asked for with Show or Copy. */
function Signing({ kept }: { kept: Kept }) {
  const { base } = useTasks();
  const { usedBy } = useOpenCard();
  const { services, unread, ready } = useConnected(base);
  const path = `${base}/keys`;
  const [shown, show] = useState<{ which: keyof SigningKeys; key: string }>();
  useCovered(shown, () => show(undefined));
  const asked = useOpened(() => show(undefined));
  const copy = useCopies();
  const [copied, mark] = useState<string>();
  const [why, ask] = useState(false);
  const signed = useSigned(base);
  const { made, runs, again = false } = signed.value ?? {};
  /** When they were changed here, for a server that doesn't keep it. */
  const [here, changedHere] = useState<number>();
  const changed = signed.value?.changed ?? here;
  /** Not known to have changed yet: a service that wasn't deployed for long may only have the first. */
  const first = !!made && !changed;
  const viewer = useViewer();
  /** Somebody else changed them while this was open: who, and `null` when nothing says. */
  const [other, meanwhile] = useState<string | null>();
  const before = changed ?? (made && runs);
  const behind = useBehind(base, services, before);
  const { late = [], unseen = [] } = behind.value ?? {};
  const lateNames = listed(late.map((s) => s.name));
  const settled = ready && !(before && services.length && !behind.value && !behind.error);
  const seen = behind.value ? services.filter((s) => !unseen.some((u) => u.id === s.id)) : [];
  const keysNow = first ? "both keys" : "the new keys";
  /** Why a change may lock out a service that nothing here shows. */
  const unsure = !made || !settled
    ? ""
    : unread || (services.length > 0 && !behind.value)
    ? `roll couldn't check whether every service that's connected has ${keysNow}.`
    : unseen.length === 1
    ? `You can't open ${unseen[0]!.name}, so roll can't say whether it has ${keysNow}. If it's still there, somebody in its project can tell you.`
    : unseen.length
    ? `You can't open ${listed(unseen.map((s) => s.name))}, so roll can't say whether they have ${keysNow}. If they're still there, somebody in their projects can tell you.`
    : "";
  /** Such a server gives a service only the current one, so after a change each refuses its calls until it's deployed. */
  const cut = made ? [] : services;
  const all = !made && unread;
  const cuts = all || cut.length > 0;
  const cutNames = all ? "every service that's connected" : listed(cut.map((s) => s.name));
  const one = all || cut.length === 1;
  const read = async (which: "current" | "next") => (await callQuiet<SigningKeys>(path))[which];
  const reveal = (which: "current" | "next") => {
    const theirs = asked();
    void read(which).then((key) => theirs() && show({ which, key }), (e) => theirs() && kept.keep(`Couldn't read it. ${whyOf(e)}`));
  };
  /** `twice`: whoever knew both knows the current one after a change, so there's one more once the apps have the new ones. */
  const change = async (twice: boolean) => {
    // Whoever has neither of the two there are now has none after another change.
    const breaks = late.length > 0 || cuts;
    const question = !made
      ? `Change the signing keys? ${cuts ? `${all ? "Every service that's connected" : cutNames} ${one ? "refuses" : "refuse"} roll's calls from then on, until ${one ? "it's" : "they're"} deployed again. ` : ""}An app that ${cuts ? "runs elsewhere and " : ""}only has the current key refuses roll's calls until it has both new ones. If somebody else has the keys, change them a second time once your apps have the new ones.`
      : first && breaks
      ? `Change them now? ${lateNames} may only have the current one, and then ${late.length === 1 ? "refuses" : "refuse"} roll's calls until ${late.length === 1 ? "it's" : "they're"} deployed.`
      : breaks
      ? `Change them now? ${lateNames} ${late.length === 1 ? "hasn't" : "haven't"} been deployed since the last change, and ${late.length === 1 ? "refuses" : "refuse"} roll's calls until ${late.length === 1 ? "it is" : "they are"}.`
      : `Change the signing keys${again ? " again" : ""}? The next one becomes the current one, and there's a new next one. An app that only has the current one refuses roll's calls until it has both new ones.`;
    if (!(await confirmAction(`${question}${unsure && ` ${unsure}`} This can't be undone.`, { action: "Change them", danger: breaks || !!unsure }))) return;
    ask(false);
    meanwhile(undefined);
    let taken = false;
    await kept.save(
      async () => {
        // Which ones it's about: a second change by somebody else would lock out every app in between.
        await call("POST", `${path}/rotate`, { again: twice, after: made }).catch((e) => {
          taken = e instanceof ApiError && e.status === 409;
          if (!taken) throw e;
        });
        show(undefined);
        if (!made) changedHere(Date.now());
        await signed.again();
      },
      { say: cuts ? `The signing keys were changed. Deploy ${cutNames} now` : twice ? "Changed the first time" : "The signing keys were changed" },
    );
    if (!taken) return;
    kept.done();
    const last = await callQuiet<Answer>(`${base}/opened?limit=50`).then((a) => a.rows.find((r) => r.how === "rotate" && !r.refused && r.at >= (made ?? 0))).catch(() => undefined);
    meanwhile(last ? nameOf(last.by, usedBy, viewer) : null);
  };
  const deploy = async (s: Behind) => {
    for (const env of s.envs) {
      const past = await pastStop(env, { past: true });
      if (past === undefined) return;
      await kept.save(() => appsApi.redeploy(s.id, env.name, { message: "New signing keys of Tasks" }, past), { say: `${s.name} is being deployed` });
    }
    await behind.again();
  };
  const rows = late.map((s) => (
    <Line key={s.id}>
      <b>{s.name}</b>
      <span>{first ? s.envs.length > 1 && listed(s.envs.map((e) => e.name)) : s.envs.length > 1 ? `${listed(s.envs.map((e) => e.name))} have the old keys` : "Has the old keys"}</span>
      <span className="ls-gap" />
      <button className="ls-button" disabled={s.going} onClick={() => void deploy(s)}>
        {s.going ? "Deploying…" : "Deploy"}
      </button>
    </Line>
  ));
  return (
    <Setting
      name="How your apps know it's roll"
      hint="Every call is signed with both, so an app that has both keeps working while they change."
      control={
        !again &&
        !why && (
          // Only a server that keeps when they changed can lead through a second time.
          <button className="ls-button" disabled={!settled || (!signed.value && !signed.error)} onClick={() => (made ? ask(true) : void change(false))}>
            Change them
          </button>
        )
      }
    >
      {other !== undefined && (
        <p className="tk-other tk-none" role="status">
          {other ?? "Somebody"} changed them {made ? since(made) : "just now"}, so they weren&apos;t changed again.
        </p>
      )}
      {why && !again && (
        <div className="tk-why" role="group" aria-label="Why do they change?" onKeyDown={unlessHeld}>
          <p>Why do they change?</p>
          <button className="ls-button" disabled={!settled} onClick={() => void change(true)}>
            Somebody left
          </button>
          <button className="ls-button" disabled={!settled} onClick={() => void change(true)}>
            One leaked
          </button>
          <button className="ls-button" disabled={!settled} onClick={() => void change(false)}>
            Just to have new ones
          </button>
          <button className="ls-button" data-quiet="" autoFocus onClick={() => ask(false)}>
            Cancel
          </button>
        </div>
      )}
      {why && first && late.length > 0 && (
        <div className="tk-task">
          <p>
            Deploy {lateNames} first. {late.length === 1 ? "It" : "They"} may only have the current key, and would refuse roll&apos;s calls after the change.
          </p>
          <Lines>{rows}</Lines>
        </div>
      )}
      {again && (
        <div className="tk-task" role="group" aria-label="Changing the signing keys">
          <p>Whoever had the old keys can still call your apps as if they were roll. It takes two changes to end that.</p>
          <ol>
            <li data-done="">Changed the first time {since(changed!)}</li>
            <li data-done={seen.length > 0 && !late.length && !unsure ? "" : undefined}>
              {late.length ? `Deploy ${lateNames}, then come back` : seen.length ? `${listed(seen.map((s) => s.name))} ${seen.length === 1 ? "has" : "have"} the new keys` : "Give your apps both new keys, then come back"}
              {late.length > 0 && <Lines>{rows}</Lines>}
              {unsure && <small>{unsure}</small>}
              {services.length > 0 && <small>An app that runs elsewhere gets both by hand.</small>}
            </li>
            <li>
              Change them the second time
              <button className="ls-button" disabled={!settled} onClick={() => void change(false)}>
                Change them again
              </button>
            </li>
            <li>Deploy your apps once more. From then on the old keys open nothing</li>
          </ol>
        </div>
      )}
      {!again && !first && late.length > 0 && (
        <div className="tk-task">
          <p>
            The keys were changed {since(changed!)}.{" "}
            {cut.length > 0
              ? `${lateNames} ${late.length === 1 ? "refuses" : "refuse"} roll's calls until ${late.length === 1 ? "it's" : "they're"} deployed.`
              : `Deploy ${lateNames} so that ${late.length === 1 ? "it has" : "they have"} the new ones and no longer ${late.length === 1 ? "takes" : "take"} calls signed with an old one.`}
          </p>
          <Lines>{rows}</Lines>
          {!made && <small>This list is only here until you leave or reload the page.</small>}
        </div>
      )}
      <Lines>
        {(["current", "next"] as const).map((which) => (
          <Line key={which}>
            <b>{which === "current" ? "Current" : "Next"}</b>
            <code data-wide>{shown?.which === which ? shown.key : "••••••••••••••••"}</code>
            <span className="ls-gap" />
            <button className="ls-button" onClick={() => (shown?.which === which ? show(undefined) : reveal(which))}>
              {shown?.which === which ? "Hide" : "Show"}
            </button>
            <button className="ls-button" onClick={() => void copy(read(which)).then((did) => did && mark(which), (e) => kept.keep(`Not copied. ${whyOf(e)}`))}>
              {copied === which ? "Copied" : "Copy"}
            </button>
          </Line>
        ))}
      </Lines>
      <p className="tk-quiet tk-none">In your code they are ROLL_TASKS_SIGNING_KEY and ROLL_TASKS_SIGNING_KEY_NEXT. {services.length > 0 && `A service that's connected gets ${made ? "them" : "the current one"} when it's deployed.`}</p>
      <p className="tk-quiet tk-none">
        @roll/tasks checks every call. Without it, any{" "}
        <a href="https://www.standardwebhooks.com/" target="_blank" rel="noreferrer">
          Standard Webhooks
        </a>{" "}
        library does: the headers are webhook-id, webhook-timestamp and webhook-signature. Refuse a call that's more than 5 minutes old.
      </p>
    </Setting>
  );
}

/** An estimate, not a bill: this one's own share, and the servers every one here shares. */
function Costs() {
  const { base } = useTasks();
  const cost = useCost(base);
  return (
    <Setting name="What it costs to run" hint="This one's share at AWS's list prices. What's always on is there once, for every Tasks here. Only you see it, as this roll's operator.">
      <Heard of={cost} what="what it costs">
        {(c) => (
          <Lines>
            {c.items.map((i) => (
              <Line key={i.name}>
                <span data-wide>{i.name}</span>
                <span className="ls-gap" />
                <span>{money(i.usd)} in {c.days} days</span>
              </Line>
            ))}
            <Line>
              <b data-wide>As it goes now</b>
              <span className="ls-gap" />
              <span>{money(c.month)} a month</span>
            </Line>
            <Line>
              <span data-wide>A million messages</span>
              <span className="ls-gap" />
              <span>{money(c.million)}</span>
            </Line>
            {c.always > 0 && (
              <Line>
                <span data-wide>Always on: {c.what}</span>
                <span className="ls-gap" />
                <span>{money(c.always)} a month</span>
              </Line>
            )}
          </Lines>
        )}
      </Heard>
    </Setting>
  );
}

function Workers() {
  const { base } = useTasks();
  const nodes = useWorkers(base);
  return (
    <Setting name="The servers that do the work" hint="Only you see them, as this roll's operator.">
      <Heard of={nodes} what="its workers">
        {(all) => (
          <Lines>
            {all.map((n) => {
              const up = Date.now() - n.seen_at < 60_000;
              return (
                <Line key={n.id}>
                  <b data-wide>{n.id}</b>
                  <span className="ls-gap" />
                  <span>{up ? `${n.inflight ? `${n.inflight} on the way` : "Idle"}, up since ${dated(n.started_at)}` : `Last heard from ${since(n.seen_at)}`}</span>
                </Line>
              );
            })}
            {!all.length && (
              <Line>
                <span>None answers now</span>
              </Line>
            )}
          </Lines>
        )}
      </Heard>
    </Setting>
  );
}
