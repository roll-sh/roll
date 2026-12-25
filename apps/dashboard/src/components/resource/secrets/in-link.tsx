import { useState } from "react";
import { ChevronRight } from "lucide-react";
import { Connecting } from "@/components/loading";
import { useKnown } from "@/lib/known";
import type { Link, LinkMode, LinkTarget } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { AccessPick, useMayGive } from "../link-access";
import { Pick } from "../settings";
import { Chips, Origin, Unread, useNamed } from "../values";
import { itsOwn } from "./came";
import { marks } from "./certs-form";
import { kinds } from "./connections";
import { idOf, pathOf, read, useSuggestions, versionOf } from "./data";
import { alsoAsks, gives, keyWrong, logins, modeOf, optionsOf, saidOf } from "./links";
import { MarkOf } from "./marks";
import { Why } from "./takes";
import { InForm, Labelled, Text, type In } from "./ways-in";
import { listed, many } from "./words";
import { useWrite } from "./write";

/** Certificates have a form of their own, where they're made. */
const certs: Record<string, "web" | "ca" | "ssh"> = { public_cert: "web", pki: "ca", ssh: "ssh" };
const idOfTarget = (t: LinkTarget) => `${t.kind}:${t.ref}`;

function MarkFor({ kind }: { kind: string }) {
  const mark = certs[kind] ? marks[certs[kind]] : kinds.find((k) => k.link === kind)?.mark;
  return mark ? <MarkOf mark={mark} size={18} /> : <Origin kind={kind} size={18} />;
}

/** A value that comes from something else, and stays right when that changes. */
export function FromResource(at: In) {
  const { project } = at;
  const { asked, go } = usePageAddress();
  const path = `${pathOf(project.id)}/links`;
  // Names and fields of what's on the canvas and in Sources, no value: open to every member and in no log.
  const heard = useKnown<LinkTarget[]>(path, { every: 120_000, read: () => read(path) });
  const offers = useSuggestions(project.id, true).value ?? [];
  const fresh = (t: LinkTarget) => offers.some((o) => o.kind === t.kind && o.ref === t.ref);
  const used = (t: LinkTarget) => {
    const n = at.of.secrets.filter((s) => Object.values(s.cells).some((c) => c?.link?.kind === t.kind && c.link.ref === t.ref)).length;
    return n ? `gives ${many(n, "secret")}` : "";
  };
  if (!heard.value) return <div className="sk-scroll">{heard.error ? <Unread what="what gives values here" error={heard.error} again={heard.again} /> : <Connecting shape="lines" label="Looking at the canvas" />}</div>;
  // What no secret comes from yet is what somebody's here for.
  const all = [...heard.value].filter((t) => t.fields.length).sort((a, b) => Number(!!certs[a.kind]) - Number(!!certs[b.kind]) || Number(fresh(b)) - Number(fresh(a)));
  const open = asked.from ?? (all.length === 1 && !certs[all[0].kind] ? idOfTarget(all[0]) : undefined);
  return (
    <div className="sk-scroll sk-linkable">
      {all.length > 0 ? (
        <div className="sk-ways">
          {all.map((t) => {
            const id = idOfTarget(t);
            const cert = !!certs[t.kind];
            return (
              <div key={id}>
                <button type="button" aria-expanded={cert ? undefined : open === id} onClick={() => (cert ? go({ add: null, from: null, place: "keys", item: t.ref }) : go({ from: open === id ? "none" : id }, true))}>
                  <MarkFor kind={t.kind} />
                  <span title={t.name}>{t.name}</span>
                  {!cert && open !== id && <small>{used(t)}</small>}
                  <ChevronRight />
                </button>
                {open === id && !cert && <Give key={id} {...at} t={t} />}
              </div>
            );
          })}
        </div>
      ) : (
        <p className="sk-note">Nothing on {project.name}'s canvas gives a value yet. A database, a bucket or a queue there does.</p>
      )}
      <button type="button" className="sk-button sk-more" onClick={() => go({ add: null, from: null, place: "sources", item: "new" })}>
        Connect one from outside roll
      </button>
    </div>
  );
}

const says: Record<LinkMode, string> = { managed: "One of its own", dynamic: "A new one for each reader", live: "The one it has" };

function Give({ of, project, path, back, close, t }: In & { t: LinkTarget }) {
  const { write, busy, nameOf } = useWrite(project.id, of);
  const named = useNamed();
  const { asked } = usePageAddress();
  const all = logins(t.fields);
  const may = useMayGive(project, t.ref);
  const [login, setLogin] = useState<LinkMode | undefined>(all[0]);
  const given = gives(t.fields, login);
  const [ticked, tick] = useState<readonly string[]>([]);
  const [names, setNames] = useState<Record<string, string>>({});
  const [said, say] = useState<Record<string, string>>({});
  // A login is given to nothing nobody asked for: only to the environment they came from.
  const [into, setInto] = useState<string[]>(() => of.mine.map((e) => e.slug).filter((e) => e === asked.env || of.mine.length === 1));
  const [why, setWhy] = useState("");
  const [tried, setTried] = useState(false);

  const on = ticked.filter((f) => given.some((g) => g.field === f));
  const cellOf = (key: string, env: string) => of.secrets.find((s) => s.id === idOf(path, key))?.cells[env];
  const other = (key: string) => into.some((env) => cellOf(key, env)?.source === "own" && cellOf(key, env)?.link?.ref !== t.ref);
  // A second database doesn't take the first one's name.
  const before = given.some((f) => on.includes(f.field) && other(f.suggest)) ? t.name.toUpperCase().replace(/[^A-Z0-9]+/g, "_").replace(/^(?=\d)/, "_") + "_" : "";
  const nameFor = (f: { field: string; suggest: string }) => names[f.field] ?? before + f.suggest;
  const those = given.filter((f) => on.includes(f.field));
  const wrongName = (f: (typeof given)[number]) => keyWrong(nameFor(f), those.filter((x) => x !== f).map(nameFor));
  const takes = those.filter((f) => other(nameFor(f)));
  /** Linked to it already: saving gives it another login. */
  const again = those.filter((f) => modeOf(f, login) !== "live" && !takes.includes(f) && into.some((env) => cellOf(nameFor(f), env)?.link?.ref === t.ref));
  /** What's there, where it's saved again. A bucket's that adds and deletes files stays so unless it's changed here. */
  const there = again.flatMap((f) => into.map((env) => cellOf(nameFor(f), env)?.link).filter((l) => l?.ref === t.ref));
  const writes = t.kind === "bucket" && there.length > 0 && there.length === again.length * into.length && there.every((l) => l?.options?.permission !== "read");
  const told = writes ? { permission: "write", ...said } : t.kind === "bucket" && !may.write ? { ...said, permission: "read" } : said;
  const also = alsoAsks(t.kind, those.some((f) => modeOf(f, login) !== "live") ? login ?? modeOf(those[0]) : undefined, on, told);
  const v = saidOf(also, told);
  const ready = !busy && into.length > 0 && those.length > 0 && !those.some(wrongName);

  const save = async () => {
    setTried(true);
    if (!ready || also.some((a) => a.wrong?.(v[a.id]))) return;
    const options = optionsOf(also, told);
    const link = (f: (typeof given)[number]): Link => {
      const mode = modeOf(f, login);
      // The options are about the login roll makes; what's only read has none, but the cluster its address is for.
      const its = mode === "live" ? (v.cluster ? { cluster: v.cluster } : undefined) : options;
      return { kind: t.kind, ref: t.ref, field: f.field, mode, ...(its && { options: its }) };
    };
    const what = t.name || named(t);
    const done = await write(
      into.map((env) => ({ env, path, ops: those.map((f) => ({ op: "set" as const, key: nameFor(f), link: link(f), if_version: versionOf(cellOf(nameFor(f), env)) })) })),
      { done: `${listed(those.map(nameFor))} ${those.length > 1 ? "come" : "comes"} from ${what} in ${listed(into.map(nameOf))}`, failed: `Couldn't link ${what}`, message: why.trim() || `linked ${what}` },
    );
    if (done) close();
  };
  return (
    <InForm back={back} save={save} inside>
      {(going) => (
        <>
          <ul className="sk-pasted sk-gives-as">
            {given.map((f) => {
              const yes = on.includes(f.field);
              const wrong = yes ? wrongName(f) : undefined;
              return (
                <li key={f.field} data-off={!yes || undefined}>
                  <input type="checkbox" checked={yes} aria-label={f.label} onChange={() => tick(yes ? on.filter((x) => x !== f.field) : [...on, f.field])} />
                  <input value={nameFor(f)} aria-label={`Name for: ${f.label}`} aria-invalid={!!wrong || undefined} aria-describedby={wrong ? "sk-gives-bad" : undefined} spellCheck={false} autoComplete="off" autoCapitalize="off" onFocus={() => !yes && tick([...on, f.field])} onChange={(e) => setNames({ ...names, [f.field]: e.target.value.trim() })} />
                  <span title={f.label}>{f.label}</span>
                </li>
              );
            })}
          </ul>
          {those.some(wrongName) && (
            <p className="sk-bad" id="sk-gives-bad" role="status">
              {wrongName(those.find(wrongName)!)}
            </p>
          )}
          {all.length > 1 && (
            <Labelled label={itsOwn(t) === "own key" ? "Key" : "Login"}>
              <Pick label="Login" value={login!} options={all.map((m) => [m, says[m]] as const)} onChange={setLogin} />
            </Labelled>
          )}
          {also.map((a) =>
            t.kind === "bucket" && a.id === "permission" ? (
              <Labelled key={a.id} label={a.label}>
                <AccessPick value={v.permission === "write" ? "write" : "read"} set={(x) => say({ ...said, permission: x })} may={may.write || writes} project={project} who="a secret" />
              </Labelled>
            ) : a.options ? (
              <Labelled key={a.id} label={a.label}>
                <Pick label={a.label} value={v[a.id]} options={a.options} onChange={(x) => say({ ...said, [a.id]: x })} />
              </Labelled>
            ) : (
              <Text key={a.id} label={a.label} value={said[a.id] ?? ""} set={(x) => say({ ...said, [a.id]: x })} placeholder={a.placeholder} hint={a.hint} lines={a.lines} wrong={tried || said[a.id] ? a.wrong?.(v[a.id]) : undefined} />
            ),
          )}
          <Labelled label="In">
            <Chips label="Environments" of={of.mine} on={into} set={setInto} />
          </Labelled>
          {!into.length && <p className="sk-note" role="status">Choose where it goes.</p>}
          <Why envs={of.mine} into={into} value={why} set={setWhy} />
          {takes.length > 0 && <p className="sk-note">{listed(takes.map(nameFor))} {takes.length > 1 ? "are" : "is"} there already. This takes {takes.length > 1 ? "their" : "its"} place, and {takes.length > 1 ? "their" : "its"} history stays.</p>}
          {again.length > 0 && <p className="sk-note">{listed(again.map(nameFor))} {again.length > 1 ? "come" : "comes"} from it already. This gives {again.length > 1 ? "them" : "it"} a new login{t.kind === "bucket" && v.permission === "read" && there.some((l) => l?.options?.permission !== "read") ? " that only reads files" : ""}.</p>}
          <div className="sk-actions">
            <button className="sk-button sk-primary" disabled={!ready}>
              {busy || going ? "Linking…" : `Link ${those.length > 1 ? many(those.length, "secret") : "it"}`}
            </button>
          </div>
        </>
      )}
    </InForm>
  );
}
