import { useDeferredValue, useEffect, useId, useState } from "react";
import type { Repo } from "@/lib/code-api";
import { useLeaveGuard } from "@/lib/drafts";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import type { NewSync, Sync, SyncKind, SyncPreview } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { Choice, Pick as Choose } from "../settings";
import { Chips, Typed } from "../values";
import { pathOf, read, useApi, useFolder } from "./data";
import { Input } from "./let-in";
import { freeName, keyWrong } from "./links";
import { Firsts, Title } from "./line";
import { MarkOf } from "./marks";
import type { Room } from "./several";
import { Once } from "./sync-trust";
import { askedFor, asksOf, eitherOf, goesTo, kindName, markOf, tookOf, type Ask } from "./syncs";
import { listed, many } from "./words";
import { useWrite } from "./write";

type Made = Sync & { signing_secret?: string };
const NEW = "\n";
const START = "Names there start with";
const lists = (typed: string) => typed.split(/[\s,]+/).filter(Boolean);
const wrongPrefix = (v: string) => (v && !/^[A-Za-z0-9_]{1,64}$/.test(v) ? "Letters, digits and _, 64 at most" : undefined);
const wrongTemplate = (v: string) => (v && (v.length > 128 || v.split("{{key}}").length !== 2) ? "It needs {{key}} in it, once" : undefined);

/** A new one, or one that's there: where they go, how it signs in there, and what goes. */
export function Sending({ room, kind, kinds, editing, from, back, done }: { room: Room; kind: SyncKind; kinds: readonly SyncKind[]; editing?: Sync; /** One that can't go on, made again. */ from?: Sync; back: () => void; done: (s: Made) => void }) {
  const { of, project } = room;
  const api = useApi(project.id);
  const { write } = useWrite(project.id, of);
  const name = kindName(kind.kind, kinds);
  const old = editing ?? from;
  const [env, setEnv] = useState(old?.environment ?? (of.envs.find((e) => e.protected) ?? of.envs.at(-1))?.slug ?? "");
  const [path, setPath] = useState(old?.path ?? "/");
  useFolder(of, path);
  const [took, take] = useState(() => tookOf(kind.kind, old?.target));
  const [v, set] = useState<Record<string, string>>(() => Object.fromEntries(asksOf(kind).map((a) => [a.id, from ? wasOnce(from, a.id) : was(editing, a.id) || (editing ? "" : (a.start ?? ""))])));
  /** Which secret holds what it signs in with, by field; NEW for one that's typed here. */
  const [held, hold] = useState<Record<string, string>>({});
  const [fresh, setFresh] = useState<Record<string, string>>({});
  /** What that one is called here, where somebody named it. */
  const [called, call] = useState<Record<string, string>>({});
  const [some, setSome] = useState<readonly string[] | null>(old?.keys ?? null);
  const [prefix, setPrefix] = useState(old?.prefix ?? "");
  const [template, setTemplate] = useState(old?.template ?? "");
  const [keep, setKeep] = useState(!!old?.keep_removed);
  const [more, setMore] = useState(false);
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState("");
  const [waits, setWaits] = useState("");
  const either = eitherOf(kind.kind);
  // Dependabot has no environments of its own.
  const asks = askedFor(kind, took).filter((a) => kind.kind !== "github" || a.id !== "environment" || v.secrets !== "dependabot");
  // Some have a place of their own for how names start there.
  const starts = asks.some((a) => a.label === START);
  /** It only hears that something changed, so nothing is renamed or deleted there. */
  const hook = !kind.values;
  const here = of.secrets.filter((s) => s.path === path && s.cells[env]);
  // Only a value of its own counts there: one that comes from elsewhere is somebody else's to change.
  const own = here.filter((s) => s.cells[env]?.source === "own" && !s.cells[env]?.reference);
  const holder = (a: Ask) => held[a.id] ?? (v[a.id] && own.some((s) => s.key === v[a.id]) ? v[a.id] : own.some((s) => s.key === a.placeholder) ? a.placeholder : NEW);
  // Whatever has the name there, also from somewhere else: a new one never takes its place.
  const taken = here.map((s) => s.key);
  const nameFor = (a: Ask) => (holder(a) === NEW ? (called[a.id] ?? freeName(a.placeholder, taken)) : holder(a));
  const badName = (a: Ask) => (!a.key || holder(a) !== NEW ? undefined : taken.includes(nameFor(a)) ? "There's one with that name already" : keyWrong(nameFor(a), []));
  const needs = (a: Ask) => !a.free && (a.key ? holder(a) === NEW && !fresh[a.id]?.trim() : !v[a.id]?.trim());
  const uses = (a: Ask) => (a.key ? holder(a) !== NEW ? (!a.free || !!held[a.id] || !!v[a.id]) : !!fresh[a.id]?.trim() : !!v[a.id]?.trim());
  const signs = asks.filter((a) => a.key && uses(a)).map(nameFor);
  const cert = kind.certificate;
  const certs = here.filter((s) => ["pki", "public_cert"].includes(s.cells[env]?.link?.kind ?? ""));
  const names = (cert ? certs : here).map((s) => s.key).filter((k) => !signs.includes(k));
  const chosen = some?.filter((k) => names.includes(k) || old?.keys?.includes(k)) ?? null;
  const missing = asks.some((a) => needs(a) || (uses(a) && badName(a))) || (cert ? chosen?.length !== 1 : chosen?.length === 0) || !!wrongPrefix(prefix) || !!wrongTemplate(template);
  const target = Object.fromEntries(asks.filter(uses).map((a) => [a.id, a.key ? nameFor(a) : v[a.id].trim()]));
  const draft: NewSync = { environment: env, path, kind: kind.kind, target, ...(chosen && { keys: [...chosen] }), ...(!cert && { ...(prefix && { prefix }), ...(template && { template }), ...(keep && { keep_removed: true }) }) };
  const change = () => (setWrong(""), setWaits(""));
  // What waits for somebody's yes is there already.
  useLeaveGuard(!waits && asks.some((a) => a.key && holder(a) === NEW && !!fresh[a.id]));
  // The server shows a URL by its host only, and keeps its own as long as that isn't changed.
  const masked = !!editing && Object.values(v).some((x) => x.endsWith("/…"));

  const send = async () => {
    setTried(true);
    if (busy) return;
    if (missing) {
      if (wrongPrefix(prefix) || wrongTemplate(template)) setMore(true);
      return;
    }
    setBusy(true);
    try {
      const typed = asks.filter((a) => a.key && uses(a) && holder(a) === NEW);
      if (typed.length) {
        const names = listed(typed.map(nameFor));
        const how = await write([{ env, path, ops: typed.map((a) => ({ op: "set", key: nameFor(a), value: fresh[a.id].trim(), if_version: 0 })) }], { done: `Saved ${names}`, failed: `Couldn't save ${names}`, message: `for ${name}` });
        if (how === "asked") setWaits(`${names} needs somebody's approval in ${of.envs.find((e) => e.slug === env)?.name ?? env} first. Start this once it's there.`);
        if (how !== "done") return setBusy(false);
        hold((o) => ({ ...o, ...Object.fromEntries(typed.map((a) => [a.id, nameFor(a)])) }));
        setFresh({});
      }
      const { target, keys, prefix: p, template: t, keep_removed } = draft;
      const made: Made = await toDo(editing ? `Change what's sent to ${goesTo(editing)}` : `Send them to ${goesTo(draft as Sync)}`, () => (editing ? api.editSync(editing.id, { target, keys, prefix: p, template: t, keep_removed }) : api.createSync(draft)));
      showNotice({ text: editing ? "Changed. It's sent again now" : `Sending to ${goesTo(made)}` });
      done(made);
    } catch (e) {
      setWrong(`Couldn't ${editing ? "change" : "start"} it: ${e instanceof Error ? e.message : String(e)}`);
    }
    setBusy(false);
  };

  const field = (a: Ask, i: number) => {
    const bad = tried && needs(a) ? "Has to be filled in" : undefined;
    if (a.key) return <Holder key={a.id} a={a} at={holder(a)} own={own.map((s) => s.key)} pick={(k) => (hold((o) => ({ ...o, [a.id]: k })), change())} typed={fresh[a.id] ?? ""} type={(x) => (setFresh((o) => ({ ...o, [a.id]: x })), change())} name={nameFor(a)} call={(x) => (call((o) => ({ ...o, [a.id]: x })), change())} there={taken.includes(a.placeholder)} wrong={badName(a)} bad={bad} />;
    if (a.id === "role") return <Role key={a.id} a={a} project={project.id} value={v[a.id]} set={(x) => (set((o) => ({ ...o, [a.id]: x })), change())} bad={bad} />;
    if (kind.kind === "github" && a.id === "repo" && !editing) return <Repository key={a.id} a={a} of={project} value={v[a.id]} set={(x) => (set((o) => ({ ...o, [a.id]: x })), change())} bad={bad} />;
    const put = (x: string) => (set((o) => ({ ...o, [a.id]: x })), change());
    if (a.options)
      return (
        <div className="sk-asks-for" key={a.id}>
          <span>{a.label}</span>
          {a.many ? <Chips label={a.label} of={a.options.map(([slug, name]) => ({ slug, name }))} on={lists(v[a.id])} set={(x) => put(x.join(", "))} /> : a.options.length > 3 ? <Choose label={a.label} value={v[a.id] || a.start!} options={a.options} onChange={put} /> : <Choice label={a.label} value={v[a.id] || a.start!} options={a.options} onChange={put} />}
          {bad && <small data-bad="">{bad}</small>}
        </div>
      );
    return <Input key={a.id} field={from && a.id === "url" ? { ...a, placeholder: was(from, a.id) } : a} value={v[a.id]} set={put} auto={i === 0} shown={bad} />;
  };
  const plain = asks.filter((a) => !a.more);
  const rare = asks.filter((a) => a.more);
  const signing = new Set(either?.of.flatMap((o) => o.asks));
  // How it signs in stands together, after where it goes.
  const first = plain.filter((a) => !a.key && !signing.has(a.id));
  const then = plain.filter((a) => a.key || signing.has(a.id));
  const says = either?.of.find((o) => o.id === took)?.hint;
  return (
    <form
      className="sk-letting sk-sending"
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        back();
      }}
    >
      {!old && (
        <>
          <Title mark={<MarkOf mark={markOf(kind.kind)} size={20} />} from="New sync" back={back}>
            {cert && !/Certificate/.test(name) ? `${name}, a certificate` : name}
          </Title>
          <Firsts>
          {of.folders.length > 0 && <Choose label="Folder" value={path} options={[["/", "Not in a folder"], ...of.folders.map((f) => [f, f.slice(1)] as const)]} onChange={(f) => (setPath(f), setSome(null), change())} />}
          <Choose label="Environment" value={env} options={of.envs.map((e) => [e.slug, e.name] as const)} onChange={(e) => (setEnv(e), change())} />
          </Firsts>
        </>
      )}
      {first.map(field)}
      {either && <Two either={either} took={took} take={take} />}
      {says && <p className="sk-note sk-inset">{says}</p>}
      {then.map((a, i) => field(a, first.length + i))}
      {took === "none" && !editing && <Once kind={kind.kind} project={project} />}
      {cert ? (
        <div className="sk-asks-for">
          <span>Certificate</span>
          {names.length ? <Choose label="Certificate" value={chosen?.[0] ?? ""} options={[...(chosen?.[0] ? [] : [["", "Choose one"] as const]), ...names.map((k) => [k, k] as const)]} onChange={(k) => setSome(k ? [k] : null)} /> : <small className="sk-first-col">None in this folder yet. It has to be one roll makes</small>}
          {tried && names.length > 0 && chosen?.length !== 1 && <small data-bad="">Choose one</small>}
        </div>
      ) : (
        <What label={hook ? "Hears of" : "Sends"} names={names} some={chosen} set={(k) => (setSome(k), change())} bad={tried && chosen?.length === 0} />
      )}
      {more && (
        <>
          {rare.map((a) => field(a, 1))}
          {!cert && !hook && (
            <>
              {(!starts || prefix) && <Input field={{ id: "prefix", label: starts ? "And then with" : START, placeholder: "Nothing added" }} value={prefix} set={setPrefix} shown={wrongPrefix(prefix)} />}
              <Input field={{ id: "template", label: "Or are written as", placeholder: "{{ENVIRONMENT}}__{{key}}" }} value={template} set={setTemplate} shown={wrongTemplate(template)} />
              <div className="sk-asks-for">
                <span>One deleted here</span>
                <Choice label="One deleted here" value={keep ? "stays" : "goes"} options={[["goes", "Is deleted there"], ["stays", "Stays there"]]} onChange={(x) => setKeep(x === "stays")} />
              </div>
            </>
          )}
        </>
      )}
      {!missing && !masked && <Before project={project.id} draft={draft} fresh={asks.filter((a) => a.key && holder(a) === NEW).map(nameFor)} cert={cert} />}
      <div className="sk-letting-end">
        <button className="ls-button" disabled={busy || (cert && !names.length)}>
          {busy ? (editing ? "Saving…" : "Starting…") : editing ? "Save and send" : from ? "Make it again" : "Start sending"}
        </button>
        {old && (
          <button type="button" className="ls-button" data-quiet onClick={back}>
            Cancel
          </button>
        )}
        {!more && (rare.length > 0 || (!cert && !hook)) && (
          <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
            More
          </button>
        )}
      </div>
      {waits && (
        <p className="sk-note sk-inset" role="status">
          {waits}
        </p>
      )}
      {wrong && (
        <p className="sk-bad" role="alert">
          {wrong}
        </p>
      )}
    </form>
  );
}
const was = (s: Sync | undefined, id: string) => {
  const v = s?.target?.[id];
  return Array.isArray(v) ? v.join(", ") : v == null ? "" : String(v);
};
/** Of a URL the server shows only the host: enough where that's all of it, not for a hook with a secret in its path. */
const wasOnce = (s: Sync, id: string) => was(s, id).replace(id === "url" ? /^.*\/…$/ : /\/…$/, "");

function Two({ either, took, take }: { either: NonNullable<ReturnType<typeof eitherOf>>; took?: string; take: (id: string) => void }) {
  return (
    <div className="sk-asks-for">
      <span>{either.label}</span>
      <Choice label={either.label} value={took ?? either.of[0].id} options={either.of.map((o) => [o.id, o.name] as const)} onChange={take} />
    </div>
  );
}

/** What it signs in with: a secret that's here already, or one that's typed now and kept here. */
function Holder({ a, at, own, pick, typed, type, name, call, there, wrong, bad }: { a: Ask; at: string; own: readonly string[]; pick: (key: string) => void; typed: string; type: (v: string) => void; /** What a new one is called here. */ name: string; call: (name: string) => void; /** The name it usually has is another one's. */ there: boolean; wrong?: string; bad?: string }) {
  const id = useId();
  const fresh = at === NEW && (!a.free || !!typed);
  const known = own.length > 0;
  return (
    <div className="sk-asks-for sk-holder">
      <span>{a.label}</span>
      <div>
        {at === NEW && <Typed value={typed} set={type} label={a.label} placeholder={a.free ? "Only if it has one" : "Paste it"} />}
        {known && <Choose label={`${a.label}, from`} value={at} options={[[NEW, at === NEW ? "New" : "A new one"], ...own.map((k) => [k, k] as const)]} onChange={pick} />}
      </div>
      {(bad || a.hint) && <small data-bad={bad ? "" : undefined}>{bad ?? a.hint}</small>}
      {fresh && (
        <small className="sk-called">
          <label htmlFor={id}>Kept here as</label>
          <input id={id} value={name} size={Math.max(8, name.length)} spellCheck={false} autoComplete="off" autoCapitalize="off" aria-invalid={!!wrong || undefined} aria-describedby={wrong || there ? id + "-why" : undefined} onChange={(e) => call(e.target.value.trim())} />
          {(wrong || there) && (
            <span id={id + "-why"} role={wrong ? "alert" : undefined} data-bad={wrong ? "" : undefined}>
              {wrong ?? `There's a ${a.placeholder} already, and it stays as it is`}
            </span>
          )}
          {!wrong && own.includes(a.placeholder) && (
            <button type="button" className="sk-link" onClick={() => pick(a.placeholder)}>
              Use {a.placeholder}
            </button>
          )}
        </small>
      )}
    </div>
  );
}

/** Only a repository on this canvas takes them, by what GitHub calls it. */
function Repository({ a, of, value, set, bad }: { a: Ask; of: Room["project"]; value: string; set: (v: string) => void; bad?: string }) {
  const here = of.resources.filter((r) => r.kind === "repo").map((r) => r.ref);
  const all = useKnown<string[]>(`github-of:${here.join()}`, {
    read: async () => (await Promise.all(here.map((r) => callQuiet<Repo>(`/v1/code/repos/${r.split("/").map(encodeURIComponent).join("/")}`).catch(() => null)))).flatMap((r) => (r?.github ? [`${r.github.owner}/${r.github.repo}`] : [])),
  }).value;
  const only = all?.length === 1 ? all[0] : "";
  useEffect(() => {
    if (only && !value) set(only);
  });
  if (!all?.length) return <Input field={{ ...a, hint: all ? "None on this project's canvas is connected to GitHub yet" : a.hint }} value={value} set={set} auto shown={bad} />;
  return (
    <div className="sk-asks-for">
      <span>{a.label}</span>
      <Choose label={a.label} value={value} options={[...(value ? [] : [["", "Choose one"] as const]), ...all.map((r) => [r, r] as const)]} onChange={set} />
      {bad && <small data-bad="">{bad}</small>}
    </div>
  );
}

/** One of the project's AWS roles, by name. */
function Role({ a, project, value, set, bad }: { a: Ask; project: string; value: string; set: (v: string) => void; bad?: string }) {
  const path = `${pathOf(project)}/aws-roles`;
  const roles = useKnown<{ name: string }[]>(path, { read: () => read(path) }).value ?? [];
  const { link } = usePageAddress();
  if (!roles.length)
    return (
      <>
        <Input field={a} value={value} set={set} shown={bad} />
        <div className="sk-asks-for">
          {/* In a tab of its own: what's filled in here stays. */}
          <a className="sk-link sk-first-col" href={link({ place: "sources", item: "new-aws" })} target="_blank" rel="noreferrer">
            Add an AWS role first
          </a>
        </div>
      </>
    );
  return (
    <div className="sk-asks-for">
      <span>{a.label}</span>
      <Choose label={a.label} value={value} options={[...(value ? [] : [["", "Choose one"] as const]), ...roles.map((r) => [r.name, r.name] as const)]} onChange={set} />
      {bad && <small data-bad="">{bad}</small>}
    </div>
  );
}

function What({ label, names, some, set, bad }: { label: string; names: readonly string[]; some: readonly string[] | null; set: (keys: string[] | null) => void; bad?: boolean }) {
  const [query, setQuery] = useState("");
  const shown = names.filter((k) => k.toLowerCase().includes(query.trim().toLowerCase()));
  return (
    <div className="sk-asks-for sk-what">
      <span>{label}</span>
      <Choice label={label} value={some ? "some" : "all"} options={[["all", names.length ? `Everything, ${many(names.length, "name")}` : "Everything"], ["some", some?.length ? `${some.length} of them` : "Some"]]} onChange={(x) => set(x === "all" ? null : [])} />
      {some && (
        <div>
          {names.length > 12 && <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Find" aria-label="Find a name" spellCheck={false} autoComplete="off" />}
          <ul>
            {shown.map((k) => (
              <li key={k}>
                <label>
                  <input type="checkbox" checked={some.includes(k)} onChange={(e) => set(e.target.checked ? names.filter((x) => x === k || some.includes(x)) : some.filter((x) => x !== k))} />
                  <code>{k}</code>
                </label>
              </li>
            ))}
          </ul>
        </div>
      )}
      {bad ? <small data-bad="">Tick at least one</small> : !some && names.length > 0 && <small>And whatever is added here later</small>}
    </div>
  );
}

/** What the server says would go, before anything does. Names only. */
function Before({ project, draft, fresh, cert }: { project: string; draft: NewSync; fresh: readonly string[]; cert: boolean }) {
  const api = useApi(project);
  const now = useDeferredValue(JSON.stringify(draft));
  const [heard, setHeard] = useState<{ of: string; is?: SyncPreview; error?: string }>();
  useEffect(() => {
    let live = true;
    const t = setTimeout(() => {
      api.previewSync(JSON.parse(now) as NewSync).then(
        (is) => live && setHeard({ of: now, is }),
        (e) => live && setHeard({ of: now, error: e instanceof Error ? e.message : String(e) }),
      );
    }, 400);
    return () => ((live = false), clearTimeout(t));
  }, [api, now]);
  if (!heard) return null;
  if (heard.error) return <p className="sk-bad sk-inset" role="status">{heard.error}</p>;
  const { names, missing_credentials, unknown_keys } = heard.is!;
  const missing = missing_credentials.filter((k) => !fresh.includes(k));
  const renamed = !cert && (draft.prefix || draft.template) && names.length > 0;
  if (!renamed && !missing.length && !unknown_keys.length) return null;
  return (
    <div className="sk-inset" role="status">
      {renamed && (
        <p className="sk-note">
          Called <code>{names[0]}</code> there{names.length > 1 && ", and so on"}
        </p>
      )}
      {missing.length > 0 && <p className="sk-bad">{`${listed(missing)} ${missing.length === 1 ? "isn't" : "aren't"} set here, so it couldn't sign in`}</p>}
      {unknown_keys.length > 0 && <p className="sk-bad">{`${listed(unknown_keys)} ${unknown_keys.length === 1 ? "isn't" : "aren't"} here any more`}</p>}
    </div>
  );
}
