import { useDeferredValue, useState, type ReactNode } from "react";
import { Plus } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useLeaveGuard } from "@/lib/drafts";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { ROLL_API } from "@/lib/roll-api";
import type { Gateway, Sync } from "@/lib/secrets-api";
import { send } from "@/lib/secrets-call";
import { usePageAddress } from "../address";
import { Outline } from "../outline";
import { AskAdmins } from "../people";
import { CopyText, Fact, Fold, Typed, Unread } from "../values";
import { Empty } from "./empty";
import { Code } from "./connect";
import { asksOf, connections, itsName, families, findKind, groups, kindOf, kinds, live, standing, usesOf, type Connection, type Kind, type Known, type Standing, type Uses, type Values } from "./connections";
import { idOf, pathOf, read, type Sent } from "./data";
import { Once, useIdentities } from "./let-in";
import { Firsts, Title } from "./line";
import { Row } from "./machines";
import { MarkOf } from "./marks";
import type { Room } from "./several";
import { SourceForm } from "./source-form";
import { Find } from "./syncs-place";
import { goesTo } from "./syncs";
import { useWho } from "./who";
import { first, listed, many, notAll, when } from "./words";
import { GoneWith, useShownOnce } from "../here";

const allPath = (project: string) => `${pathOf(project)}#sources`;
export const useSources = (project: string) =>
  useKnown<Known>(allPath(project), {
    every: 30_000,
    read: async () => Object.fromEntries(await Promise.all(families.map(async (f) => [f, await read(`${pathOf(project)}/${f}`)] as const))) as Known,
  });
/** What the server shows of a new one only once. */
export type Shown = { id: string; is: string; /** What a gateway was said to reach, for the line that starts it. */ allow?: string };

/** Where values can come from without anybody typing them: databases, clouds and services roll makes keys at. */
export function Sources({ of, project, can }: Room) {
  const { asked, go } = usePageAddress();
  const heard = useSources(project.id);
  const syncs = useKnown<Sent>(`${pathOf(project.id)}/syncs`, { read: () => read(`${pathOf(project.id)}/syncs`) }).value?.syncs;
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).toLowerCase();
  const [shown, show] = useShownOnce<Shown>("its key");
  // Only here, never in the address: a form that waits for another source has a password in it.
  const [waits, wait] = useState<{ kind: string; so: Values }>();
  // Where one stood when it was first seen: one that's put right doesn't jump away from under the hand.
  const [stood] = useState(() => new Map<string, number>());
  const all = heard.value ? connections(heard.value) : [];
  const adding = can.manage && asked.item?.startsWith("new") ? asked.item.slice(4) : undefined;
  // The one that's open says it itself.
  useLeaveGuard(!!waits && waits.kind !== adding && !!kindOf(waits.kind)?.asks.some((a) => a.secret && waits.so[a.id]));
  const again = async () => (of.changed(), await heard.again());
  if (!heard.value) return heard.error ? <div className="sk-log sk-let"><Unread what="where values come from" error={heard.error} again={heard.again} /></div> : <Outline />;
  const kind = adding && kindOf(adding);
  if (kind)
    return (
      <div className="sk-log sk-let sk-syncs">
        <SourceForm
          key={kind.id}
          project={project.id}
          kind={kind}
          all={all}
          was={waits?.kind === kind.id ? waits.so : waits && kind.id === "aws" ? { name: "", role_arn: "", trust: waits.kind === "aws-user" ? "external_id" : "oidc" } : undefined}
          from={(waits && waits.kind !== kind.id && kindOf(waits.kind)?.name) || "New source"}
          back={() => {
            if (waits?.kind === kind.id) wait(undefined);
            go({ item: waits && waits.kind !== kind.id ? `new-${waits.kind}` : "new" }, true);
          }}
          add={(id, so) => (wait({ kind: kind.id, so }), go({ item: `new-${id}` }))}
          done={(id, once, allow) => {
            if (once) show({ id, is: once, allow }, { name: `The new source ${kind.name}`, unseen: kind.id === "gateway" ? "its key" : "its signing secret", end: () => send("DELETE", `${pathOf(project.id)}/${kind.at}/${encodeURIComponent(id)}`).then(again) });
            void again();
            const next = waits && waits.kind !== kind.id ? kindOf(waits.kind)?.asks.find((a) => a.of === (kind.id === "gateway" ? "gateway" : "role")) : undefined;
            wait(next && { ...waits!, so: { ...waits!.so, [next.id]: id } });
            // A gateway's key is shown once, so that comes first.
            go({ item: next && kind.id !== "gateway" ? `new-${waits!.kind}` : id }, true);
          }}
        />
      </div>
    );
  if (adding !== undefined) return <Which pick={(id) => go({ item: `new-${id}` })} close={() => go({ item: null }, true)} />;
  const rank = (c: Connection) => {
    if (!stood.has(c.id)) stood.set(c.id, standing(c, all).bad ? 0 : 1);
    return stood.get(c.id)!;
  };
  const list = all
    .filter((c) => typed.split(/\s+/).every((q) => `${c.name} ${c.kind.name} ${c.to}`.toLowerCase().includes(q)))
    .sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name) || a.at - b.at);
  // A finding knows its name only.
  const opened = all.find((c) => c.id === asked.item) ?? list.find((c) => c.name === asked.item);
  const on = waits && kindOf(waits.kind);
  const adds = on ? (
    <button className="sk-button sk-outline" onClick={() => go({ item: `new-${on.id}` })}>
      Go on with {on.name}
    </button>
  ) : (
    <button className="sk-button sk-outline" onClick={() => go({ item: "new" })}>
      <Plus />
      Add a source
    </button>
  );
  return (
    <div className="sk-log sk-let sk-syncs">
      {all.length > 0 && (
        <Firsts>
          {all.length > 6 && <Find value={query} set={setQuery} label="Find a source" />}
          {can.manage && adds}
        </Firsts>
      )}
      {!all.length && (
        <Empty
          says="No sources yet"
          more={
            <>
              roll can replace a database's password or a service's key by itself, once it may sign in there. {!can.manage && <>Only an admin can add one. <AskAdmins /></>}
            </>
          }
        >
          {can.manage && adds}
        </Empty>
      )}
      {list.map((c) => {
        const now = standing(c, all);
        const uses = usesOf(c, all, of.secrets, syncs ?? [], goesTo);
        const open = opened === c;
        return (
          <Row key={c.id} open={open} toggle={() => go({ item: open ? null : c.id }, true)} mark={<MarkOf mark={c.kind.mark} />} name={c.name} says={now.says} bad={now.bad} small={now.small ?? c.kind.name} where={c.to} last={of.half && !uses.secrets.length && !uses.others.length ? "" : used(c, uses)}>
            <Opened room={{ of, project, can }} c={c} all={all} now={now} uses={uses} again={again} once={shown?.id === c.id ? shown : undefined} show={show} />
          </Row>
        );
      })}
      {typed && all.length > 0 && !list.length && <p className="sk-none">Nothing by that name</p>}
    </div>
  );
}
function used(c: Connection, { secrets, others }: Uses) {
  if (!secrets.length && !others.length) return c.kind.id === "gateway" ? "Leads nowhere yet" : "Not used yet";
  if (!secrets.length) return others.length === 1 ? `For ${others[0].name}` : `For ${others.length} others`;
  return secrets.length === 1 ? secrets[0].key : many(secrets.length, "secret");
}

/** Every sort of source there is. */
function Which({ pick, close }: { pick: (id: string) => void; close: () => void }) {
  const [query, setQuery] = useState("");
  const found = kinds.filter((k) => findKind(k, query));
  return (
    <div
      className="sk-log sk-let sk-to"
      onKeyDown={(e) => {
        if (e.key === "Enter" && found.length && e.target instanceof HTMLInputElement) return pick(found[0].id);
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <Title>New source</Title>
      <Firsts>
        <Find value={query} set={setQuery} label="Find a source" auto />
      </Firsts>
      {groups.map((g) => {
        const these = found.filter((k) => k.group === g);
        return (
          these.length > 0 && (
            <section key={g}>
              <h2>{g}</h2>
              <div>
                {these.map((k) => (
                  <button key={k.id} onClick={() => pick(k.id)}>
                    <MarkOf mark={k.mark} size={18} />
                    {k.name}
                  </button>
                ))}
              </div>
            </section>
          )
        );
      })}
      {!found.length && <p className="sk-none">Nothing by that name. Your own endpoint can make values for anything</p>}
    </div>
  );
}

function Opened({ room, c, all, now, uses, again, once, show }: { room: Room; c: Connection; all: readonly Connection[]; now: Standing; uses: Uses; again: () => Promise<void>; once?: Shown; show: ReturnType<typeof useShownOnce<Shown>>[1] }) {
  const { of, project, can } = room;
  const { go } = usePageAddress();
  const who = useWho();
  const [doing, setDoing] = useState<"change" | "renew" | undefined>();
  const [busy, setBusy] = useState(false);
  const { kind } = c;
  const path = `${pathOf(project.id)}/${kind.at}/${encodeURIComponent(c.id)}`;
  const run = async (say: string, act: () => Promise<unknown>, done: string) => {
    setBusy(true);
    try {
      await toDo(say, act);
      showNotice({ text: done });
    } catch (e) {
      noticeFailed(`Couldn't ${say.charAt(0).toLowerCase()}${say.slice(1)}`, e);
    }
    await again();
    setBusy(false);
  };
  const taken = uses.secrets.length > 0 || uses.others.some((o) => o.place === "connections");
  const remove = async () => {
    const syncs = uses.others.filter((o) => o.place === "syncs").map((o) => o.name);
    const lost = syncs.length ? ` Sending to ${listed(syncs)} stops, it signs in with this.` : kind.id === "gateway" ? " It's cut off at once." : " roll forgets how to sign in there. Nothing changes on the other side.";
    if (!(await confirmAction(`Delete ${c.name}?${lost}`, { action: "Delete", danger: true }))) return;
    await run(`Delete ${c.name}`, async () => (await send("DELETE", path), go({ item: null }, true)), `${c.name} is deleted`);
  };
  const ownPassword = async () => {
    if (!(await confirmAction(`Let roll choose the password it signs in to ${c.name} with? Afterwards only roll knows it, so anything else that uses that login stops.`, { action: "Choose a new one", danger: false }))) return;
    await run(`Replace the password of ${c.name}`, () => send("POST", `${path}/rotate-admin`), `Only roll knows the password for ${c.name} now`);
  };
  const newSigning = async () => {
    if (!(await confirmAction(`Make a new signing secret for ${c.name}? The old one stops at once, so put the new one there right after.`, { action: "Make a new one", danger: false }))) return;
    await run(`Make a new signing secret for ${c.name}`, async () => show({ id: c.id, is: (await send<{ secret: string }>("POST", `${path}/rotate-secret`)).secret }), "The new signing secret is ready to copy");
  };
  if (doing === "change")
    return (
      <SourceForm
        project={project.id}
        kind={kind}
        all={all}
        editing={c}
        back={() => setDoing(undefined)}
        done={() => {
          setDoing(undefined);
          void again();
        }}
      />
    );
  const facts = kind.asks.flatMap((a): [string, ReactNode][] => {
    if (a.secret || a.id === "name" || a.id.startsWith("_") || a.lines && a.id.startsWith("ca") || a.id === "gateway") return [];
    const [at, inside] = a.id.split(".");
    const v = inside ? (c.raw[at] as Record<string, unknown> | undefined)?.[inside] : c.raw[at];
    if (v === "https://api.github.com") return [];
    if (a.id === "credential_expires_at") return v ? [["Its key ends", when(v as number)]] : [];
    if (v === undefined || v === null || v === "" || String(v).replace(/^https:\/\//, "") === c.to || (Array.isArray(v) && !v.length)) return [];
    if (a.of === "role") return [[a.label, all.find((x) => x.id === v)?.name ?? String(v)]];
    const says = Array.isArray(v) ? listed(v.map(String)) : typeof v === "object" ? listed(Object.entries(v).map(([k, x]) => `${k}: ${String(x)}`)) : typeof v === "boolean" ? (v ? "yes" : "") : String(v);
    return says === c.to ? [] : [[a.label, a.options?.find(([o]) => o === says)?.[1] ?? says]];
  });
  const through = c.gateway && all.find((x) => x.id === c.gateway);
  const gateway = kind.id === "gateway" ? (c.raw as unknown as Gateway) : undefined;
  return (
    <>
      {once && <GoneWith drop={() => show((m) => (m?.id === c.id ? undefined : m))} />}
      {once && (gateway ? <Once copy={startLine(c, { key: once.is, allow: once.allow })}>Run this inside your network. Its key is in it, and isn't shown again.</Once> : <Once copy={once.is}>It signs what it asks with this. Put it there now, it isn't shown again.</Once>)}
      {now.fix === "gateway" && through && (
        <p className="sk-stopped">
          roll reaches it through{" "}
          <button className="sk-link" onClick={() => go({ item: through.id }, true)}>
            {through.name}
          </button>
          , which has to run first. Keys that are out stay good until then, none is replaced.
        </p>
      )}
      {now.fix === "namespaces" && <p className="sk-stopped">Whoever may add a secret here can ask for any service account in the cluster. Say which namespaces it may use.</p>}
      {gateway && !live(c) && !once && <Start c={c} project={project.id} manage={can.manage} />}
      {can.manage && (doing === "renew" || now.fix === "renew") && kind.renew && <Renewing c={c} path={path} done={async () => (setDoing(undefined), await again())} close={doing === "renew" ? () => setDoing(undefined) : undefined} />}
      <div className="sk-facts">
        <Fact name={gateway ? "Leads to" : uses.secrets.length || !uses.others.length ? "Gives" : "Used by"}>
          <b className="sk-gives">
            {uses.secrets.map((s) => (
              <button key={s.id} className="sk-link" title={s.path === "/" ? undefined : s.path.slice(1)} onClick={() => go({ place: null, item: idOf(s.path, s.key), env: s.envs[0] })}>
                <code>{s.key}</code>
              </button>
            ))}
            {uses.others.map((o) => (
              <button key={o.id} className="sk-link" onClick={() => go({ place: o.place === "syncs" ? "syncs" : "sources", item: o.id }, o.place !== "syncs")}>
                {o.name}
              </button>
            ))}
            {!taken && !uses.others.length && (of.half ? notAll : "Nothing yet")}
          </b>
        </Fact>
        {facts.map(([name, v]) => (
          <Fact key={name} name={name}>
            <b>{v}</b>
          </Fact>
        ))}
        {through && (
          <Fact name="Reached through">
            <b>{through.name}</b>
          </Fact>
        )}
        {gateway && gateway.status.allow.length > 0 && (
          <Fact name="It may reach">
            <b>{listed(gateway.status.allow)}</b>
          </Fact>
        )}
        {gateway?.status.version && (
          <Fact name="It runs">
            <b>roll {gateway.status.version}</b>
          </Fact>
        )}
        <Fact name="Added by">
          <b>
            {first(who(c.by))}, {when(c.at)}
          </b>
        </Fact>
        <div className="sk-fact">
          <span>Its id</span>
          <span className="sk-its-id">
            <code>{c.id}</code>
            <CopyText text={c.id} label="Copy its id" />
          </span>
        </div>
      </div>
      {gateway && live(c) && (
        <Fold title="How to start it">
          <Code>{startLine(c)}</Code>
        </Fold>
      )}
      {!can.manage && now.bad && (
        <p className="sk-note">
          Only an admin can put it right. <AskAdmins />
        </p>
      )}
      {can.manage && (
        <div className="sk-actions">
          {now.fix === "namespaces" && (
            <button className="sk-button sk-outline" onClick={() => setDoing("change")}>
              Set its namespaces
            </button>
          )}
          {kind.renew && doing !== "renew" && now.fix !== "renew" && (
            <button className="sk-button sk-outline" onClick={() => setDoing("renew")}>
              Replace {itsName(kind.renew.says)}
            </button>
          )}
          {asksOf(kind, true).length > 0 && now.fix !== "namespaces" && (
            <button className={kind.renew ? "sk-button" : "sk-button sk-outline"} onClick={() => setDoing("change")}>
              Change it
            </button>
          )}
          {kind.at === "outside-databases" && (
            <button className="sk-button" disabled={busy} onClick={() => void ownPassword()}>
              Let roll choose its password
            </button>
          )}
          {kind.id === "endpoint" && (
            <button className="sk-button" disabled={busy} onClick={() => void newSigning()}>
              New signing secret
            </button>
          )}
          {!taken && !of.half && (
            <button className="sk-button" data-danger disabled={busy} onClick={() => void remove()}>
              Delete
            </button>
          )}
        </div>
      )}
      {can.manage && taken && <p className="sk-note">It can be deleted once nothing uses it.</p>}
    </>
  );
}

/** How a gateway is started. Without its key, or its identity, a place for it. */
function startLine(c: Connection, { key = "…", allow, identity }: { key?: string; allow?: string; identity?: string } = {}) {
  const { status, token_id } = c.raw as unknown as Gateway;
  const reach = status.allow.length ? status.allow : (allow || "10.0.0.0/8:5432").split(/[\s,]+/).filter(Boolean);
  const run = `roll --url ${ROLL_API} secrets gateways up --gateway ${c.id}`;
  const may = reach.map((r) => ` \\\n  --allow ${/[*[\]]/.test(r) ? `'${r}'` : r}`).join("");
  return token_id || key !== "…" ? `ROLL_GATEWAY_TOKEN=${key} ${run}${may}` : `${run} \\\n  --identity ${identity ?? "idn_…"} --oidc-token-file …${may}`;
}
function Start({ c, project, manage }: { c: Connection; project: string; manage: boolean }) {
  const { go } = usePageAddress();
  const own = !(c.raw as unknown as Gateway).token_id;
  const who = useIdentities(project, manage && own).value?.find((i) => i.gateway === c.id);
  return (
    <section className="sk-trusts">
      <h3>Run this inside your network</h3>
      <Code>{startLine(c, { identity: who?.id })}</Code>
      {own ? (
        !who &&
        manage && (
          <p className="sk-note">
            It signs in as itself, and nothing is let in for it yet.{" "}
            <button className="sk-link" onClick={() => go({ place: "machines", item: null })}>
              Machines and CI
            </button>
          </p>
        )
      ) : (
        <p className="sk-note">Its key was shown when it was added. If it's lost, add another gateway and delete this one.</p>
      )}
    </section>
  );
}

/** Another key in place of the one it has. roll tries it before it keeps it. */
function Renewing({ c, path, done, close }: { c: Connection; path: string; done: () => Promise<void>; close?: () => void }) {
  const { id, says, placeholder, lines } = c.kind.renew!;
  const [v, set] = useState("");
  const [ends, setEnds] = useState("");
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const dated = c.kind.at === "saas";
  useLeaveGuard(!!v);
  const save = async () => {
    if (!v.trim() || busy) return;
    setBusy(true);
    setWrong("");
    try {
      await toDo(`Sign in to ${c.name} with another key`, () => send("PATCH", path, { [id]: v.trim(), ...(dated && { credential_expires_at: ends ? Date.parse(`${ends}T00:00:00Z`) : null }) }));
      showNotice({ text: `roll signs in to ${c.name} with the new one` });
      set("");
      await done();
    } catch (e) {
      setWrong(`It wasn't taken, the old one stays: ${e instanceof Error ? e.message : String(e)}`);
      setBusy(false);
    }
  };
  return (
    <form
      className="sk-renew"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !close) return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <div className="sk-token">
        <Typed value={v} set={(x) => (set(x), setWrong(""))} label={says} placeholder={`New: ${placeholder && placeholder !== "Paste it" ? placeholder : says.replace(/^Its /, "").toLowerCase()}`} enter={lines ? undefined : () => void save()} auto={!!close} />
        {dated && (
          <label className="sk-ends" title="When it ends, if it does">
            Ends
            <input type="date" value={ends} onChange={(e) => setEnds(e.target.value)} />
          </label>
        )}
        <button className="ls-button" disabled={!v.trim() || busy}>
          {busy ? "Trying it…" : "Try it and save"}
        </button>
        {close && (
          <button type="button" className="ls-button" data-quiet onClick={close}>
            Cancel
          </button>
        )}
      </div>
      {wrong && (
        <p className="sk-bad" role="alert">
          {wrong}
        </p>
      )}
    </form>
  );
}
