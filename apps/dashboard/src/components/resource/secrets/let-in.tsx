import { useId, useRef, useState, type ReactNode } from "react";
import { Check, Copy, KeyRound, Plus } from "lucide-react";
import { Connecting } from "@/components/loading";
import { copySecret } from "@/lib/clipboard";
import { useKnown } from "@/lib/known";
import { noticeFailed } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { ROLL_API } from "@/lib/roll-api";
import type { Action, Identity } from "@/lib/secrets-api";
import { agoMs } from "@/lib/time";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { Pick as Choose } from "../settings";
import { Chips, Unread } from "../values";
import { folderPath, folderWrong, pathOf, read, useApi, type Project } from "./data";
import { listed } from "./words";
import { done, madeOf, signs, starts, summary, wrongOf, type Field, type Sign, type SignId } from "./signs";
import { useShownOnce } from "../here";

export type Letting = Pick<PageProps, "project" | "can"> & { of: Project; env: string; path: string };

/** Everything that signs in as itself. Only admins may see them. */
export const identitiesPath = (project: string) => `${pathOf(project)}/identities`;
export const useIdentities = (project: string, may: boolean) => useKnown<Identity[]>(may ? identitiesPath(project) : null, { every: 30_000, read: () => read(identitiesPath(project)) });
const under = (folder: string, path: string) => folder === "/" || path === folder || path.startsWith(folder + "/");
/** Whether it gets what's in a folder of an environment. */
export const reaches = (i: Identity, env: string, path: string) => !i.disabled_at && !i.gateway && !i.sign_cas?.length && i.actions.includes("reveal") && (!i.environments || i.environments.includes(env)) && (!i.paths || i.paths.some((p) => under(p, path)));

export const may: readonly (readonly [Action, string])[] = [["read", "See names"], ["reveal", "Get values"], ["write", "Change them"], ["delete", "Delete them"]];
const KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;
const lists = (typed: string) => typed.split(/[\s,]+/).filter(Boolean);

export function Input({ field, value, set, auto, shown }: { field: Omit<Field, "wrong">; value: string; set: (v: string) => void; auto?: boolean; shown?: string }) {
  const id = useId();
  const more = shown ?? field.hint;
  const props = { id, value, autoFocus: auto, placeholder: field.placeholder, "aria-invalid": !!shown || undefined, "aria-describedby": more ? id + "-more" : undefined, autoComplete: "off", autoCapitalize: "off", spellCheck: false };
  return (
    <div className="sk-asks-for">
      <label htmlFor={id}>{field.label}</label>
      {field.lines ? <textarea {...props} rows={3} onChange={(e) => set(e.target.value)} /> : <input {...props} onChange={(e) => set(e.target.value)} />}
      {more && (
        <small id={id + "-more"} data-bad={shown ? "" : undefined}>
          {more}
        </small>
      )}
    </div>
  );
}

/** A key that's in no list afterwards: copied now or never. */
export function Once({ children, copy }: { children: ReactNode; copy: string }) {
  const [copied, set] = useState(false);
  return (
    <div className="sk-once" role="status">
      <p>{children}</p>
      <button className="ls-button" autoFocus onClick={() => void copySecret(copy).then(() => set(true), (e) => noticeFailed("Couldn't copy it", e))}>
        {copied ? <Check /> : <Copy />}
        {copied ? "Copied" : "Copy"}
      </button>
    </div>
  );
}

function Not({ children }: { children: string }) {
  return (
    <p className="sk-note">
      {children} <AskAdmins />
    </p>
  );
}

/** Which one signs in: one that's let in already, or another. */
export function LetIn({ sign, at, who, pick }: { sign: SignId; at: Letting; who?: Identity; pick: (i: Identity) => void }) {
  const s: Sign = signs[sign];
  const { can, project, env, path } = at;
  const all = useIdentities(project.id, can.manage);
  const [adding, setAdding] = useState(false);
  /** The button that opened the form has the focus again once it's closed. */
  const back = useRef(false);
  const close = () => ((back.current = true), setAdding(false));
  if (!can.manage) return <Not>Only an admin can let something in.</Not>;
  if (!all.value) return all.error ? <Unread what="who's let in" error={all.error} again={all.again} /> : <Connecting shape="lines" label="Reading who's let in" />;
  const here = all.value.filter((i) => s.mine(i) && reaches(i, env, path));
  const add = adding || !here.length;
  return (
    <>
      {here.length > 0 && (
        <div className="sk-in" role="radiogroup" aria-label={s.asks}>
          {here.map((i) => (
            <button key={i.id} role="radio" aria-checked={i.id === who?.id} onClick={() => (pick(i), setAdding(false))}>
              <i />
              <span title={summary(i)}>{i.kind === "machine" ? i.name : summary(i)}</span>
              <small>{i.last_used_at ? `Used ${agoMs(i.last_used_at)}` : "Never used"}</small>
            </button>
          ))}
        </div>
      )}
      {!add && who?.kind === "machine" && <ServerKey of={who} at={at} />}
      {add ? (
        <NewOne key={sign} s={s} at={at} close={here.length ? close : undefined} made={(i) => (void all.again(), pick(i), close())} />
      ) : (
        <button className="ls-add" autoFocus={back.current} onClick={() => setAdding(true)}>
          <Plus />
          Let another in
        </button>
      )}
    </>
  );
}

/** What it gets, and from where. It follows the environment and the folder over the steps until somebody says otherwise. */
function useReachOf(at: Letting) {
  const [envs, setEnvs] = useState<readonly string[] | null>(null);
  const [folders, setFolders] = useState<string | null>(null);
  const [actions, setActions] = useState<readonly string[]>(["read", "reveal"]);
  const [ips, setIps] = useState("");
  const environments = envs ?? [at.env];
  const typed = folders ?? (at.path === "/" ? "" : at.path.slice(1));
  const paths = lists(typed);
  const badPath = paths.map(folderWrong).find(Boolean);
  const from = lists(ips);
  return {
    ok: environments.length > 0 && !badPath && actions.length > 0,
    into: environments.length === 1 ? at.of.envs.find((e) => e.slug === environments[0])?.name : `${environments.length} environments`,
    asks: {
      environments: [...environments],
      ...(paths.length && { paths: paths.map(folderPath) }),
      actions: may.map(([a]) => a).filter((a) => actions.includes(a)),
      ...(from.length && { allowed_ips: from }),
    },
    where: (
      <>
        <div className="sk-asks-for">
          <span>Environments</span>
          <Chips label="Environments" of={at.of.envs} on={environments} set={setEnvs} />
        </div>
        <Input field={{ id: "folders", label: "Folders", placeholder: "Every folder", hint: "Several with a comma between" }} value={typed} set={setFolders} shown={badPath} />
      </>
    ),
    what: (
      <div className="sk-asks-for">
        <span>It may</span>
        <Chips label="It may" of={may.map(([slug, name]) => ({ slug, name }))} on={actions} set={setActions} />
      </div>
    ),
    from: <From value={ips} set={setIps} />,
  };
}
const From = ({ value, set }: { value: string; set: (v: string) => void }) => <Input field={{ id: "ips", label: "Only from", placeholder: "Any address", hint: "Addresses such as 198.51.100.0/24" }} value={value} set={set} />;

function NewOne({ s, at, close, made }: { s: Sign; at: Letting; close?: () => void; made: (i: Identity) => void }) {
  const api = useApi(at.project.id);
  const [v, set] = useState(() => starts(s));
  const [name, setName] = useState("");
  const reach = useReachOf(at);
  const [minutes, setMinutes] = useState(15);
  const [more, setMore] = useState(false);
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const put = (id: string) => (x: string) => (set((o) => ({ ...o, [id]: x })), setWrong(""));
  const ok = done(s, v) && reach.ok;
  const field = (f: Field, i: number) => <Input key={f.id} field={f} value={v[f.id]} set={put(f.id)} auto={!!close && i === 0} shown={wrongOf(f, v[f.id].trim()) ?? (tried && !f.free && !v[f.id].trim() ? "Has to be filled in" : undefined)} />;
  const send = async () => {
    setTried(true);
    if (!ok || busy) {
      if (s.fields.some((f) => f.more && wrongOf(f, v[f.id].trim())) || !reach.ok) setMore(true);
      return;
    }
    setBusy(true);
    try {
      const i = await toDo(`Let ${s.name(v)} in`, () =>
        api.createIdentity({
          ...madeOf(s, v, ROLL_API),
          name: (name.trim() || s.name(v)).slice(0, 64),
          ...reach.asks,
          ttl_minutes: minutes,
        }),
      );
      made(i);
    } catch (e) {
      setWrong(`Couldn't let it in: ${e instanceof Error ? e.message : String(e)}`);
    }
    setBusy(false);
  };
  return (
    <form
      className="sk-letting"
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !close) return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      {s.fields.filter((f) => !f.more).map(field)}
      {more && (
        <>
          <Input field={{ id: "name", label: "Name", placeholder: s.name(v) || "deploy" }} value={name} set={setName} auto />
          {reach.where}
          {reach.what}
          <div className="sk-asks-for">
            <span>Signed in for</span>
            <Choose label="Signed in for" value={minutes} options={[5, 15, 30, 60].map((m) => [m, `${m} minutes`] as const)} onChange={setMinutes} />
          </div>
          {reach.from}
          {s.fields.filter((f) => f.more).map((f) => field(f, 1))}
        </>
      )}
      <div className="sk-letting-end">
        <button className="ls-button" disabled={busy}>
          {busy ? "Letting it in…" : `Let it into ${reach.into}`}
        </button>
        {close && (
          <button type="button" className="ls-button" data-quiet onClick={close}>
            Cancel
          </button>
        )}
        {!more && (
          <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
            More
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

/** What a server proves itself with once. It keeps a login of its own after that. */
export function ServerKey({ of: i, at, made }: { of: Identity; at: Pick<Letting, "project">; made?: () => void }) {
  const api = useApi(at.project.id);
  const [key, setKey] = useShownOnce<{ secret: string; within: number; from: string[] }>("the server's key");
  const [more, setMore] = useState(false);
  const [minutes, setMinutes] = useState(10);
  const [hours, setHours] = useState(24);
  const [ips, setIps] = useState("");
  const [busy, setBusy] = useState(false);
  const make = async () => {
    setBusy(true);
    const from = lists(ips);
    try {
      const { secret } = await toDo(`Make a key for one of ${i.name}`, () => api.createBootstrap(i.id, { minutes, credential_hours: hours, ...(from.length && { allowed_ips: from }) }));
      setKey({ secret, within: minutes, from }, { name: `A key for one of ${i.name}`, works: `It works once, in the next ${minutes} minutes.` });
      made?.();
    } catch (e) {
      noticeFailed("Couldn't make a key", e);
    }
    setBusy(false);
  };
  return (
    <>
      {key && (
        <Once key={key.secret} copy={`ROLL_BOOTSTRAP_TOKEN=${key.secret}`}>
          Put this line in <code>/etc/roll/bootstrap.env</code> on one server. It lets in one server{key.from.length > 0 && ` from ${listed(key.from)}`}, within {key.within} minutes, and isn't shown again. Once roll has started there you can delete the file.
        </Once>
      )}
      {more && (
        <div className="sk-letting">
          <From value={ips} set={setIps} />
          <div className="sk-asks-for">
            <span>Used within</span>
            <Choose label="Used within" value={minutes} options={[5, 10, 30, 60].map((m) => [m, `${m} minutes`] as const)} onChange={setMinutes} />
          </div>
          <div className="sk-asks-for">
            <span>Its login ends after</span>
            <Choose label="Its login ends after" value={hours} options={[[1, "1 hour"], [8, "8 hours"], [24, "1 day"], [168, "7 days"], [720, "30 days"]]} onChange={setHours} />
          </div>
        </div>
      )}
      <div className="sk-adds">
        <button className="ls-add" disabled={busy} onClick={() => void make()}>
          <KeyRound />
          {key ? "A key for the next server" : "Make a key for one server"}
        </button>
        {!more && (
          <button className="ls-add" onClick={() => setMore(true)}>
            From where and how long
          </button>
        )}
      </div>
    </>
  );
}

const lasting: readonly (readonly [number, string])[] = [[30, "30 days"], [90, "90 days"], [365, "A year"], [0, "Until it's removed"]];
/** A key for what can't sign in as itself. `scan` is one that reads nothing: it says whether a text has a value in it. */
export function NewKey({ at, scan, called }: { at: Letting; scan?: boolean; called: string }) {
  const api = useApi(at.project.id);
  const [name, setName] = useState(called);
  const [days, setDays] = useState(90);
  const reach = useReachOf(at);
  const [only, setOnly] = useState("");
  const [more, setMore] = useState(false);
  const [key, setKey] = useShownOnce<string>("the new key");
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  if (!at.can.manage) return <Not>Only an admin can make a key.</Not>;
  const keys = lists(only);
  const badKey = keys.some((k) => !KEY.test(k)) ? "Names like STRIPE_KEY, with a comma between" : undefined;
  if (key)
    return (
      <Once copy={key}>
        Copy it now, it isn't shown again.
      </Once>
    );
  const make = async () => {
    if (busy) return;
    if (!name.trim()) return setWrong("It needs a name");
    if (!scan && (!reach.ok || badKey)) return;
    setBusy(true);
    try {
      const made = await toDo(`Make a key for ${name.trim()}`, () => api.createToken({ name: name.trim(), ...(scan ? { actions: ["scan"], ...(reach.asks.allowed_ips && { allowed_ips: reach.asks.allowed_ips }) } : { ...reach.asks, ...(keys.length && { only_keys: keys }) }), ...(days && { ttl_days: days }) }));
      setKey(made.token, { name: `The key ${name.trim()}`, end: () => api.revokeToken(made.id) });
    } catch (e) {
      setWrong(`Couldn't make it: ${e instanceof Error ? e.message : String(e)}`);
    }
    setBusy(false);
  };
  return (
    <form
      className="sk-letting"
      onSubmit={(e) => {
        e.preventDefault();
        void make();
      }}
    >
      <Input field={{ id: "name", label: "Name" }} value={name} set={(x) => (setName(x), setWrong(""))} shown={wrong || undefined} />
      <div className="sk-asks-for">
        <span>Works for</span>
        <Choose label="Works for" value={days} options={lasting} onChange={setDays} />
      </div>
      {more && (
        <>
          {!scan && reach.where}
          {!scan && <Input field={{ id: "only", label: "Only these secrets", placeholder: "Every one there" }} value={only} set={setOnly} shown={badKey} />}
          {!scan && reach.what}
          {reach.from}
        </>
      )}
      <div className="sk-letting-end">
        <button className="ls-button" disabled={busy}>
          {busy ? "Making it…" : scan ? "Make a key" : `Make a key for ${reach.into}`}
        </button>
        {!more && (
          <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
            More
          </button>
        )}
      </div>
    </form>
  );
}
