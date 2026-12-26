import { useRef, useState } from "react";
import { useLeaveGuard } from "@/lib/drafts";
import { showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { send } from "@/lib/secrets-call";
import { Choice, Pick as Choose } from "../settings";
import { Typed } from "../values";
import { Code } from "./connect";
import { asksOf, bodyOf, live, neither, wrong, type Asked, type Connection, type Kind, type Values } from "./connections";
import { pathOf } from "./data";
import { Input } from "./let-in";
import { Title } from "./line";
import { MarkOf } from "./marks";
import { useIssuer } from "./sync-trust";
import { listed } from "./words";

const NONE = "";
/** An address with a password in it, which never stands where it can be read. */
const HAS_LOGIN = /\b[a-z][a-z0-9+.-]*:\/\/[^\s/@]*:[^\s@]+@/i;
/** What one that's there has, as it's typed. */
function had(c: Connection, a: Asked): string {
  const v = c.raw[a.id];
  if (a.secret || v === undefined || v === null) return "";
  if (a.as === "date") return new Date(v as number).toISOString().slice(0, 10);
  return Array.isArray(v) ? v.join(a.as === "lines" ? "\n" : ", ") : typeof v === "boolean" ? (v ? "yes" : "") : String(v);
}

/** A new source, or what can be changed of one: roll signs in there before it keeps anything. */
export function SourceForm({ project, kind, all, editing, from, back, add, done, was }: { project: string; kind: Kind; all: readonly Connection[]; editing?: Connection; /** What `back` goes to. */ from?: string; back: () => void; /** To another form, for what this one needs first; this one comes back as it was. */ add?: (kind: string, so: Values) => void; was?: Values; done: (id: string, once?: string, allow?: string) => void }) {
  const asks = asksOf(kind, !!editing).filter((a) => !(editing && a.id === "ca" && kind.at !== "outside-databases"));
  const [v, setV] = useState<Values>(() => was ?? Object.fromEntries(asks.map((a) => [a.id, editing ? had(editing, a) : (a.start ?? "")])));
  const [start] = useState(v);
  useLeaveGuard(asks.some((a) => a.secret && !!v[a.id]));
  const [more, setMore] = useState(false);
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState("");
  /** Where a pasted login was taken out of, and where it went. */
  const [took, setTook] = useState<{ from: string; says: string; /** Going on in this one leaves it said. */ on: string }>();
  const form = useRef<HTMLFormElement>(null);
  const issuer = useIssuer();
  const alone = !editing && neither(kind, v);
  const bad = (a: Asked) => wrong(a, v[a.id] ?? "") ?? (alone && kind.either!.includes(a.id) ? `Fill in this, or ${listed(kind.either!.filter((x) => x !== a.id).map((x) => `"${kind.asks.find((y) => y.id === x)!.label}"`))}` : undefined);
  const set = (id: string) => (x: string) => {
    setFailed("");
    setTook((o) => (o?.on === id ? o : undefined));
    const ask = asks.find((a) => a.id === id);
    if (!ask?.secret && HAS_LOGIN.test(x)) {
      const to = asks.find((a) => a.id === "url" && a.secret);
      setTook({ from: id, on: to?.id ?? id, says: to ? `Moved to "${to.label}": it has a password in it` : "That had a password in it, so it isn't kept here" });
      // Somebody typing it goes on where it is now.
      if (to) form.current?.querySelector<HTMLElement>(`textarea[aria-label="${to.label}"]`)?.focus();
      return setV((o) => ({ ...o, [id]: "", ...(to && { [to.id]: x.trim() }) }));
    }
    setV((o) => ({ ...o, [id]: x }));
  };

  const save = async () => {
    setTried(true);
    if (busy) return;
    const first = asks.find(bad);
    if (first) return void (first.more && setMore(true));
    const changed = editing ? asks.filter((a) => v[a.id] !== start[a.id]) : asks;
    if (editing && !changed.length) return back();
    setBusy(true);
    try {
      const body = bodyOf(kind, v, changed, !!editing);
      const path = `${pathOf(project)}/${kind.at}`;
      const made = await toDo(editing ? `Change ${editing.name}` : `Add ${v.name.trim()}`, () => send<{ id?: string; secret?: string; token?: string; gateway?: { id: string } }>(editing ? "PATCH" : "POST", editing ? `${path}/${encodeURIComponent(editing.id)}` : path, body));
      showNotice({ text: editing ? `${v.name?.trim() || editing.name} is changed` : kind.id === "gateway" ? `${v.name.trim()} is added. Start it now` : `${v.name.trim()} is added, and roll can sign in there` });
      done(made.gateway?.id ?? made.id ?? editing!.id, made.token ?? made.secret, v._allow);
    } catch (e) {
      setFailed(`Couldn't ${editing ? "change" : "add"} it: ${e instanceof Error ? e.message : String(e)}`);
    }
    setBusy(false);
  };

  const field = (a: Asked, i: number) => {
    const shown = tried ? bad(a) : undefined;
    const value = v[a.id] ?? "";
    const hint = editing && a.id === "credential_expires_at" ? "roll says so two weeks before" : a.hint;
    const small = (shown || hint) && <small data-bad={shown ? "" : undefined}>{shown ?? hint}</small>;
    if (a.of) {
      const these = all.filter((c) => (a.of === "gateway" ? c.kind.id === "gateway" : c.kind.id === "aws" && (kind.id !== "aws-user" || c.raw.trust === "external_id")));
      const says = a.of === "gateway" ? "The internet" : "Choose one";
      return (
        <div className="sk-asks-for" key={a.id}>
          <span>{a.label}</span>
          <div className="sk-choose">
            {(these.length > 0 || a.of === "gateway") && <Choose label={a.label} value={value} options={[...(a.of === "gateway" || !value ? [[NONE, says] as const] : []), ...these.map((c) => [c.id, a.of === "gateway" && !live(c) ? `${c.name}, offline` : c.name] as const)]} onChange={set(a.id)} />}
            {add && !these.length && (
              <button type="button" className="sk-link" onClick={() => add(a.of === "gateway" ? "gateway" : "aws", v)}>
                {a.of === "gateway" ? "It has no public address?" : kind.id === "aws-user" ? "Add an AWS role that trusts roll's AWS role first" : "Add an AWS role first"}
              </button>
            )}
          </div>
          {small}
        </div>
      );
    }
    if (a.options)
      return (
        <div className="sk-asks-for" key={a.id}>
          <span>{a.label}</span>
          {a.options.length > 3 ? <Choose label={a.label} value={value} options={a.options} onChange={set(a.id)} /> : <Choice label={a.label} value={value} options={a.options} onChange={set(a.id)} />}
          {small}
        </div>
      );
    if (a.secret)
      return (
        <div className="sk-asks-for sk-holder" key={a.id}>
          <span>{a.label}</span>
          <div>
            <Typed value={value} set={set(a.id)} label={a.label} placeholder={a.placeholder} auto={i === 0} />
          </div>
          {small}
        </div>
      );
    if (a.as === "date")
      return (
        <div className="sk-asks-for" key={a.id}>
          <span>{a.label}</span>
          <input type="date" value={value} onChange={(e) => set(a.id)(e.target.value)} aria-label={a.label} />
          {small}
        </div>
      );
    return <Input key={a.id} field={a} value={value} set={set(a.id)} auto={i === 0} shown={took?.from === a.id ? took.says : shown} />;
  };
  const rare = asks.filter((a) => a.more);
  // The cloud asks roll's issuer who's there, so it has to be on the web.
  const first = (!editing || v.role_arn !== start.role_arn || v.trust !== start.trust) && issuer ? kind.first?.(v, { issuer, project }) : undefined;
  const far = first && v.trust !== "external_id" && !/^https:\/\/(?!localhost|127\.|\[)/.test(issuer!);
  return (
    <form
      ref={form}
      className="sk-letting sk-sending"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        back();
      }}
    >
      {!editing && (
        <>
          <Title mark={<MarkOf mark={kind.mark} size={20} />} from={from} back={back}>
            {kind.name}
          </Title>
          <p className="sk-does">{kind.does}</p>
        </>
      )}
      {asks.filter((a) => !a.more).map(field)}
      {more && rare.map((a) => field(a, 1))}
      {first && (
        <section className="sk-trusts">
          <h3>{first.says}</h3>
          {first.run && <Code>{first.run}</Code>}
          {first.note && <p className="sk-note">{first.note}</p>}
          {far && <p className="sk-bad">{`${kind.name} can't reach this server at ${issuer}. It needs a public address with https first`}</p>}
        </section>
      )}
      <div className="sk-letting-end">
        <button className="ls-button" disabled={busy}>
          {busy ? (kind.at === "gateways" || kind.at === "rotators" ? "Saving…" : "Signing in there…") : editing ? "Save" : "Add it"}
        </button>
        {editing && (
          <button type="button" className="ls-button" data-quiet onClick={back}>
            Cancel
          </button>
        )}
        {!more && rare.length > 0 && (
          <button type="button" className="ls-button" data-quiet onClick={() => setMore(true)}>
            More
          </button>
        )}
      </div>
      {failed && (
        <p className="sk-bad" role="alert">
          {failed}
        </p>
      )}
    </form>
  );
}
