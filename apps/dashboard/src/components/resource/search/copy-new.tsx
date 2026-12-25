import { useEffect, useId, useMemo, useRef, useState, type FormEvent } from "react";
import { ChevronRight } from "lucide-react";
import { ApiError, formatBytes } from "@/lib/roll-api";
import { formatCount } from "@/lib/format-count";
import { defaultDest, displayHost, isSaas, migrateApi, plainHttpWarning, sourceFrom, sourceProblem, type AuthKind, type MigrateInspect, type MigrateStarted, type SourceForm, type SourceKind } from "@/lib/search-migrate";
import { indexNameProblem } from "@/lib/search-import";
import { Choice, Folded } from "../settings";
import { Button } from "../states";
import { Becomes, Runs } from "./copy-runs";
import { beginRun, findRun, plainly, useRun } from "./copying";
import { useSearch, why } from "./data";
import "./ask.css";
import "./tools.css";
import "./models.css";
import "./connectors.css";
import "./filling.css";
import { forget, useTyped } from "./typed";

export const FROM: Record<SourceKind, { name: string; says: string; address: string; key: string }> = {
  elasticsearch: { name: "Elasticsearch", says: "Elastic Cloud, or one you run yourself", address: "https://my-deployment.es.us-east-1.aws.elastic.cloud", key: "The encoded key. It needs monitor on the cluster, and read and view_index_metadata on the indexes." },
  opensearch: { name: "OpenSearch", says: "Amazon's service, or one you run yourself", address: "https://search-my-domain.us-east-1.es.amazonaws.com", key: "The encoded key, if it takes keys." },
  algolia: { name: "Algolia", says: "With its settings, synonyms and rules", address: "", key: "The admin key, or one with listIndexes, browse and settings. It's under Settings, API Keys." },
  typesense: { name: "Typesense", says: "Its collections, with synonyms and overrides", address: "https://xyz.a1.typesense.net", key: "An admin key, or one with collections:get, documents:export, synonyms:get and overrides:get." },
  meilisearch: { name: "Meilisearch", says: "With its settings and synonyms", address: "https://ms-1234.meilisearch.io", key: "The master key, or one with indexes.get, documents.get, settings.get and stats.get. Leave it empty if the server has none." },
};
const KINDS = Object.keys(FROM) as SourceKind[];
export const isKind = (v: string | undefined): v is SourceKind => !!v && Object.hasOwn(FROM, v);
const LOGIN: readonly (readonly [AuthKind, string])[] = [["api_key", "With a key"], ["basic", "With a password"], ["none", "Without a login"]];
/** As many as the server takes at a time. */
const MOST = 100;
/** As many as are drawn. The rest are found by their name. */
const DRAWN = 200;
const many = (n: number, one: string, more = `${one}s`) => `${formatCount(n)} ${n === 1 ? one : more}`;
const refused = (e: unknown) => (e instanceof ApiError && e.status === 403 ? "Only an admin of this cluster can copy into it." : why(e));

/** Indexes from another service. roll's servers read them there, never the browser. */
export function FromElsewhere({ kind, choose, taken, open }: { kind?: string; choose: (kind: SourceKind | null) => void; taken: readonly string[]; open: (index: string) => void }) {
  const { cluster: c } = useSearch();
  const run = useRun(c.id);
  const awake = c.status.state === "loaded";
  // Copies go on without the page, so those from before are shown again.
  useEffect(() => {
    if (awake) findRun(c.id).catch(() => {});
  }, [c.id, awake]);
  if (run) return <Runs run={run} taken={taken} open={open} more={() => choose(null)} />;
  if (isKind(kind)) return <From key={kind} kind={kind} taken={taken} />;
  return (
    <div className="se-tools se-begins">
      <section>
        <h2>Where are they now?</h2>
        {KINDS.map((k) => (
          <button key={k} onClick={() => choose(k)}>
            <strong>{FROM[k].name}</strong>
            <span>{FROM[k].says}</span>
            <ChevronRight />
          </button>
        ))}
      </section>
    </div>
  );
}

type Picks = Record<string, string>;
function From({ kind, taken }: { kind: SourceKind; taken: readonly string[] }) {
  const { cluster: c } = useSearch();
  const [form, set] = useTyped<SourceForm>(c.id, `copy ${kind}`, "all", () => ({ kind, host: "", appId: "", auth: "api_key", apiKey: "", username: "", password: "" }), (f) => ({ ...f, apiKey: "", password: "" }));
  const [there, list] = useState<MigrateInspect>();
  /** Each that was chosen, and what it's called here. */
  const [picks, pick] = useState<Picks>({});
  const [fast, limit] = useState({ rps: "", size: "" });
  const [plans, plan] = useState<MigrateStarted[]>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const doing = async (act: () => Promise<unknown>) => {
    if (busy) return;
    work(true);
    say("");
    try {
      await act();
    } catch (e) {
      say(refused(e));
    }
    work(false);
  };
  const look = () =>
    doing(async () => {
      list(await migrateApi.inspect(c.id, sourceFrom(form)));
      pick({});
    });
  const options = () => ({ source: sourceFrom(form), ...(fast.rps.trim() && { requests_per_second: Number(fast.rps) }), ...(fast.size.trim() && { size: Number(fast.size) }) });
  const indices = Object.entries(picks).map(([index, dest]) => ({ index, dest: dest.trim() }));
  const start = () =>
    doing(async () => {
      const o = options();
      const { indices: rows } = await migrateApi.start(c.id, { ...o, indices });
      // The login isn't kept with it.
      beginRun(c.id, { form: { ...form, apiKey: "", password: "" }, from: plainly(there!.remote.host), size: o.size, rows }, o);
      forget(c.id, `copy ${kind}`);
    });
  const send = () => (isSaas(kind) ? doing(async () => plan((await migrateApi.start(c.id, { source: sourceFrom(form), ...(fast.size.trim() && { size: Number(fast.size) }), indices, dry_run: true })).indices)) : start());
  const shared = { busy, wrong, say };
  return (
    <div className="se-feed">
      <div>
        {plans ? (
          <Plans {...shared} plans={plans} back={() => (plan(undefined), say(""))} start={() => void start()} />
        ) : there ? (
          <Choose {...shared} kind={kind} there={there} picks={picks} pick={pick} fast={fast} limit={limit} taken={taken} back={() => (list(undefined), say(""))} send={() => void send()} />
        ) : (
          <Login {...shared} kind={kind} form={form} set={(to) => (set({ ...form, ...to }), say(""))} look={() => void look()} />
        )}
      </div>
    </div>
  );
}
type Shared = { busy: boolean; wrong: string; say: (s: string) => void };

function Login({ kind, form, set, look, busy, wrong, say }: Shared & { kind: SourceKind; form: SourceForm; set: (to: Partial<SourceForm>) => void; look: () => void }) {
  const { name, address, key } = FROM[kind];
  const plain = plainHttpWarning(form);
  const send = (e: FormEvent) => {
    e.preventDefault();
    const not = sourceProblem(form);
    if (kind !== "algolia" && !form.host.trim()) say("It needs an address.");
    else if (not) say(not);
    else look();
  };
  const word = { spellCheck: false, autoCapitalize: "none", autoComplete: "off" } as const;
  return (
    <>
      <header>
        <div>
          <h2>{`From ${name}`}</h2>
          <p>{isSaas(kind) ? "What it knows about your search comes along as far as roll has the same. You see what doesn't before anything is copied." : "Copies its indexes, with their fields and settings. Nothing changes there."}</p>
        </div>
      </header>
      <form className="se-apps se-model" onSubmit={send}>
        {kind === "algolia" ? (
          <label>
            Application ID
            <input autoFocus className="ls-text" {...word} value={form.appId} placeholder="B1G2GM9NG0" onChange={(e) => set({ appId: e.target.value })} />
          </label>
        ) : (
          <label>
            Its address
            <input autoFocus className="ls-text" {...word} inputMode="url" value={form.host} placeholder={address} onChange={(e) => set({ host: e.target.value })} />
            {form.host.trim() && !sourceProblem({ ...form, auth: "none", apiKey: "x" }) && <small>{`roll calls ${displayHost(form.host)}. It has to be reachable from the internet.`}</small>}
          </label>
        )}
        {plain && <p role="alert">This address isn&apos;t encrypted, so the key could be read on its way. Use https:// if the server has it.</p>}
        {!isSaas(kind) && <Choice label="How to log in there" value={form.auth} options={LOGIN} onChange={(auth) => set({ auth })} />}
        {form.auth === "api_key" && (
          <label>
            Key
            <input className="ls-text" type="password" {...word} value={form.apiKey} onChange={(e) => set({ apiKey: e.target.value })} />
            <small>{key}</small>
          </label>
        )}
        {form.auth === "basic" && (
          <>
            <label>
              Name
              <input className="ls-text" {...word} value={form.username} placeholder="elastic" onChange={(e) => set({ username: e.target.value })} />
            </label>
            <label>
              Password
              <input className="ls-text" type="password" autoComplete="off" value={form.password} onChange={(e) => set({ password: e.target.value })} />
            </label>
          </>
        )}
        <p>It&apos;s only used for this copy. roll doesn&apos;t keep it.</p>
        {wrong && <p role="alert">{wrong}</p>}
        <div>
          <Button type="submit" data-main disabled={busy}>
            {busy ? "Looking" : "Show its indexes"}
          </Button>
        </div>
      </form>
    </>
  );
}

type Fast = { rps: string; size: string };
function Choose({ kind, there, picks, pick, fast, limit, taken, back, send, busy, wrong, say }: Shared & { kind: SourceKind; there: MigrateInspect; picks: Picks; pick: (p: Picks) => void; fast: Fast; limit: (f: Fast) => void; taken: readonly string[]; back: () => void; send: () => void }) {
  const [term, find] = useState("");
  const id = useId();
  const have = useMemo(() => new Set(taken), [taken]);
  const all = there.indices;
  const shown = useMemo(() => {
    const t = term.trim().toLowerCase();
    return t ? all.filter((i) => i.index.toLowerCase().includes(t) || i.aliases.some((a) => a.toLowerCase().includes(t))) : all;
  }, [all, term]);
  const chosen = all.filter((i) => i.index in picks);
  const dests = Object.values(picks).map((d) => d.trim());
  const problem = (index: string) => {
    const dest = picks[index]!.trim();
    if (!dest) return "It needs a name.";
    if (have.has(dest)) return `There's already something called ${dest} here.`;
    return indexNameProblem(dest) ?? (dests.filter((d) => d === dest).length > 1 ? "Two can't have the same name." : "");
  };
  const to = (index: string) => defaultDest(index, new Set([...have, ...dests]));
  const press = (index: string) => {
    say("");
    const { [index]: was, ...rest } = picks;
    pick(was === undefined ? { ...picks, [index]: to(index) } : rest);
  };
  const free = shown.filter((i) => !(i.index in picks));
  const everything = () => {
    say("");
    const next = { ...picks };
    const names = new Set([...have, ...dests]);
    for (const i of free.slice(0, MOST - chosen.length)) names.add((next[i.index] = defaultDest(i.index, names)));
    pick(next);
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!chosen.length) return say("Choose at least one.");
    if (chosen.length > MOST) return say(`${MOST} at a time are the most. Copy the rest after these.`);
    const off = chosen.find((i) => problem(i.index));
    if (off) return say(`${off.index}: ${problem(off.index)}`);
    if (fast.rps.trim() && !(Number(fast.rps) > 0)) return say("How many documents in a second has to be a number above 0.");
    const size = Number(fast.size);
    if (fast.size.trim() && !(Number.isInteger(size) && size >= 1 && size <= 10_000)) return say("Between 1 and 10,000 documents are read at once.");
    send();
  };
  const { host, version, distribution } = there.remote;
  const docs = chosen.reduce((n, i) => n + (i.docs ?? 0), 0);
  const size = chosen.reduce((n, i) => n + (i.size_bytes ?? 0), 0);
  return (
    <>
      <header>
        <div>
          <h2>What to copy</h2>
          <p>{`${plainly(host)}, ${FROM[kind].name}${version && distribution ? ` ${version}` : ""}`}</p>
        </div>
        <div>
          <Button onClick={back}>Another address</Button>
        </div>
      </header>
      {!all.length ? (
        <p>There&apos;s no index there that could be copied.</p>
      ) : (
        <form className="se-apps se-model" onSubmit={submit}>
          {(all.length > 8 || free.length > 1) && (
            <div className="se-pickers">
              {all.length > 8 && <input className="ls-text" data-words="" aria-label="Find an index" placeholder={`Find one of ${formatCount(all.length)}`} value={term} onChange={(e) => find(e.target.value)} onKeyDown={(e) => e.key === "Enter" && e.preventDefault()} />}
              {free.length > 0 && chosen.length < MOST && (
                <button type="button" className="rp-place" onClick={everything}>
                  {free.length + chosen.length > MOST ? `Choose the first ${MOST}` : term.trim() ? `Choose these ${free.length}` : "Choose all"}
                </button>
              )}
              {chosen.length > 0 && (
                <button type="button" className="rp-place" onClick={() => (pick({}), say(""))}>
                  Choose none
                </button>
              )}
            </div>
          )}
          <ul className="se-picks">
            {shown.slice(0, DRAWN).map((i, n) => {
              const on = i.index in picks;
              const not = on && problem(i.index);
              const others = i.aliases.filter((a) => !i.aliases_on_roll.includes(a));
              const more = i.aliases_more ?? 0;
              return (
                <li key={i.index} data-on={on || undefined}>
                  <label>
                    <input type="checkbox" checked={on} onChange={() => press(i.index)} />
                    <span>
                      <strong title={i.index}>{i.index}</strong>
                      {i.replica_of && <small>{`${i.replica_of} in another order. It comes along with that one`}</small>}
                      {others.length > 0 && <small title={others.join(", ")}>{`Also called ${others.join(", ")}${more ? ` and ${formatCount(more)} more` : ""}`}</small>}
                      {i.aliases_on_roll.length > 0 && <small>{`${i.aliases_on_roll.join(", ")} leads to something else here, so that name isn't brought`}</small>}
                    </span>
                    <span>{i.docs === null ? "" : many(i.docs, "document")}</span>
                    <span>{i.size_bytes === null ? "" : formatBytes(i.size_bytes)}</span>
                  </label>
                  {on && (
                    <div>
                      <span>Here it&apos;s called</span>
                      <input className="ls-text" aria-label={`What ${i.index} is called here`} aria-invalid={!!not} aria-describedby={not ? `${id}-${n}` : undefined} spellCheck={false} autoCapitalize="none" autoComplete="off" value={picks[i.index]} onChange={(e) => (say(""), pick({ ...picks, [i.index]: e.target.value }))} />
                      {not && (
                        <small id={`${id}-${n}`} data-bad="">
                          {not}
                        </small>
                      )}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
          {!shown.length && <p>{`None is called ${term.trim()}.`}</p>}
          {shown.length > DRAWN && <p>{`${many(shown.length - DRAWN, "more isn't", "more aren't")} shown. Find them by their name.`}</p>}
          {!!there.more_indices && <p>{`It has ${formatCount(there.more_indices)} more than roll lists. Ask with a login that sees fewer.`}</p>}
          {there.data_streams.length > 0 && <p>{`${there.data_streams.slice(0, 3).join(", ")}${there.data_streams.length > 3 ? ` and ${formatCount(there.data_streams.length - 3 + (there.more_data_streams ?? 0))} more` : ""} can't be copied here, since ${there.data_streams.length === 1 ? "it's a data stream" : "they're data streams"}. In Console, a _reindex into one does it.`}</p>}
          <Folded title="How fast" says={fast.rps.trim() ? `${fast.rps.trim()} documents a second` : "As fast as it answers"}>
            <div className="se-fast">
              <label>
                Documents a second, for each index
                <input className="ls-text" inputMode="decimal" value={fast.rps} placeholder="No limit" onChange={(e) => (say(""), limit({ ...fast, rps: e.target.value }))} />
              </label>
              <label>
                Documents read at once
                <input className="ls-text" inputMode="numeric" value={fast.size} placeholder="1000" onChange={(e) => (say(""), limit({ ...fast, size: e.target.value }))} />
                <small>Fewer if they&apos;re very large.</small>
              </label>
            </div>
          </Folded>
          {wrong && <p role="alert">{wrong}</p>}
          <div className="se-sends">
            <Button type="submit" data-main disabled={busy}>
              {busy ? (isSaas(kind) ? "Reading them" : "Starting") : isSaas(kind) ? "See what comes along" : chosen.length > 1 ? `Copy ${chosen.length} indexes` : "Copy it"}
            </Button>
            {chosen.length > 0 && <span>{`${many(docs, "document")}${size ? `, ${formatBytes(size)}` : ""}`}</span>}
          </div>
        </form>
      )}
    </>
  );
}

function Plans({ plans, back, start, busy, wrong }: Shared & { plans: MigrateStarted[]; back: () => void; start: () => void }) {
  const head = useRef<HTMLHeadingElement>(null);
  useEffect(() => head.current?.focus(), []);
  const ready = plans.filter((p) => !p.error).length;
  return (
    <>
      <header>
        <div>
          <h2 ref={head} tabIndex={-1}>
            What comes along
          </h2>
          <p>Nothing is made yet.</p>
        </div>
      </header>
      <ul className="se-runs">
        {plans.map((p) => (
          <li key={p.index}>
            <h3>
              {p.dest}
              {p.dest !== p.index && <small>{`from ${p.index}`}</small>}
            </h3>
            {p.error && <p role="alert">{why(new Error(p.error))}</p>}
            {p.restart && <p>It was copied before. Copying again replaces each document that&apos;s there by its id.</p>}
            {p.plan && <Becomes plan={p.plan} />}
          </li>
        ))}
      </ul>
      {wrong && <p role="alert">{wrong}</p>}
      <div className="se-does">
        <Button data-main disabled={busy || !ready} onClick={start}>
          {busy ? "Starting" : ready > 1 ? `Copy ${ready} indexes` : "Copy it"}
        </Button>
        <Button disabled={busy} onClick={back}>
          Back
        </Button>
      </div>
    </>
  );
}
