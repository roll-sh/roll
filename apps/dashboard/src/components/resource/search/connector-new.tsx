import { useEffect, useMemo, useRef, useState, type ClipboardEvent, type FormEvent, type ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { api, streams, type PgSchemaTable, type Project, type StreamInfo, type TopicSummary } from "@/lib/roll-api";
import { esJson, esReason, searchApi, type CrawlTest } from "@/lib/search-api";
import { useOpenCard } from "../open";
import { Choice, Folded, Pick } from "../settings";
import { Button } from "../states";
import { BEGINS, canTell, changedBy, choices, DAILY, EACH_MINUTE, free, HOURLY, isIndexName, lookedAt, partsOf, slug, wakesIt, type Connector } from "./connectors";
import { useIndexes, useSearch, why } from "./data";
import { gathered, type Held } from "./indexes";
import { PgTables } from "./pg-tables";
import { parsed } from "./requests";
import { forget, useTyped } from "./typed";

type New = { all: readonly Connector[]; made: (id: string) => Promise<void> };
const KINDS = [
  ["postgres", "A Postgres on roll", "A table, or what a query answers, without a password to copy"],
  ["stream", "A stream on roll", "Each record of a topic becomes a document"],
  ["site", "A website", "Its pages, by the links and the sitemap, to search them by their text"],
  ["database", "A Postgres somewhere else", "With its address and a login that can read"],
  ["bucket", "Files in a bucket", "The text of the files in S3, or in anything that speaks it"],
] as const;

/** Where a new one reads from, and then what it needs for that. */
export function NewConnector({ kind, choose, own, ...rest }: New & { kind: string; choose: (kind: string) => void; own: () => void }) {
  const { can } = useSearch();
  const all = KINDS.filter(([k]) => can.manage || k === "postgres");
  const one = all.find(([k]) => k === kind);
  if (!one)
    return (
      <div className="se-tools se-begins">
        <section>
          <h2>Where should it read?</h2>
          {all.map(([k, name, says]) => (
            <button key={k} onClick={() => choose(k)}>
              <strong>{name}</strong>
              <span>{says}</span>
              <ChevronRight />
            </button>
          ))}
          {can.manage && (
            <button onClick={own}>
              <strong>Something else</strong>
              <span>With Elastic&apos;s connectors, which you run yourself. Opens Console</span>
              <ChevronRight />
            </button>
          )}
        </section>
      </div>
    );
  const Form = { postgres: FromPostgres, stream: FromStream, site: FromSite, database: FromDatabase, bucket: FromBucket }[one[0]];
  return (
    <div className="se-feed">
      <div>
        <h2>{one[1]}</h2>
        <Form {...rest} />
      </div>
    </div>
  );
}

/** What they all end with: the index, whether it may be filled, and sending it. */
function useMaking({ all, made }: New, kind: string) {
  const { cluster: c } = useSearch();
  const indexes = useIndexes(c).value;
  const held = useMemo(() => (indexes ? gathered(indexes) : []), [indexes]);
  const [typed, type] = useTyped<string | undefined>(c.id, kind, "index", () => undefined);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const index = (from: string) => typed ?? free(slug(from), (n) => held.some((h) => h.name === BEGINS + n) || all.some((o) => o.index_name === BEGINS + n));
  /** `clears`: what it doesn't bring goes out of the index. */
  const send = async (from: string, clears: boolean, act: (index: string, id: string) => Promise<string>) => {
    const rest = index(from);
    const name = BEGINS + rest;
    if (!isIndexName(rest)) return say("The index's name has small letters, digits, dots, dashes and underscores, and begins with a letter or a digit.");
    const other = all.find((o) => o.index_name === name);
    if (other) return say(`${other.name || other.id} fills ${name} already, and an index takes one connector.`);
    work(true);
    say("");
    let there: Held | undefined;
    try {
      there = gathered(await searchApi.indices(c.id)).find((h) => h.name === name);
    } catch {
      say("Couldn't read which indexes are there, so nothing was begun. Try again.");
      return work(false);
    }
    // One that's closed doesn't say how many it has.
    const has = there?.parts.some((p) => p.docs === null) ? "" : there?.docs ? ` with ${formatCount(there.docs)} ${there.docs === 1 ? "document" : "documents"}` : undefined;
    if (clears && has !== undefined && !(await confirmAction(`Fill ${name}? It's there already${has}. Whatever this connector doesn't bring is deleted from it.`, { action: "Fill it anyway", danger: true }))) return work(false);
    try {
      const id = await act(name, free(rest, (n) => all.some((o) => o.id === n)));
      forget(c.id, kind);
      await made(id);
    } catch (e) {
      say(why(e));
      work(false);
    }
  };
  return { index, type, busy, wrong, say, send };
}
type Making = ReturnType<typeof useMaking>;

function Into({ from, making: m }: { from: string; making: Making }) {
  return (
    <label>
      Into the index
      <span className="ls-text se-into">
        <span>{BEGINS}</span>
        <input aria-label="Into the index" value={m.index(from)} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => m.type(e.target.value.toLowerCase())} />
      </span>
    </label>
  );
}
function Line({ name, children }: { name: ReactNode; children: ReactNode }) {
  return (
    <div className="se-set">
      <span>{name}</span>
      {children}
    </div>
  );
}
function Often({ service, kind, value, set, name = "Look for changes" }: { service: string; kind: "full" | "incremental"; value: string; set: (cron: string) => void; name?: string }) {
  return (
    <Line name={name}>
      <Pick label={name} value={value} options={kind === "full" ? [...choices(service, kind), ["", "Only by hand"]] : choices(service, kind)} onChange={set} />
    </Line>
  );
}
function Send({ making: { busy, wrong }, ready = true, name = "Start filling it" }: { making: Making; ready?: boolean; name?: string }) {
  return (
    <>
      {wrong && <p role="alert">{wrong}</p>}
      <div>
        <Button type="submit" data-main disabled={busy || !ready}>
          {busy ? "Setting it up" : name}
        </Button>
      </div>
    </>
  );
}
const on = (cron: string) => ({ enabled: true, interval: cron });

/** One through Elastic's own routes, and its first run. One that's refused half way doesn't stay. */
async function make(c: string, id: string, of: { name: string; index_name: string; service_type: string }, values: Record<string, unknown>, scheduling: Record<string, ReturnType<typeof on>>) {
  const path = `/_connector/${encodeURIComponent(id)}`;
  // Putting one that's there would replace it.
  const there = await searchApi.request(c, "GET", path);
  if (there.status >= 400 && there.status !== 404) throw new Error(esReason(parsed(there.body), there.status));
  if (there.status !== 404) throw new Error(`There's already a connector called ${id}. Give the index another name.`);
  await esJson(c, "PUT", path, { ...of, is_native: true });
  try {
    await esJson(c, "PUT", `${path}/_configuration`, { values });
    if (Object.keys(scheduling).length) await esJson(c, "PUT", `${path}/_scheduling`, { scheduling });
    await esJson(c, "POST", "/_connector/_sync_job", { id, job_type: "full", trigger_method: "on_demand" });
  } catch (e) {
    await esJson(c, "DELETE", `${path}?hard=true&delete_sync_jobs=true`).catch(() => {});
    throw e;
  }
  return id;
}

/** This project's first, then others somebody may read. */
function useNear<T extends { id: string; name: string }>(kind: string, read: () => Promise<T[]>) {
  const { project } = useOpenCard();
  const [all, set] = useState<T[]>();
  const [wrong, say] = useState("");
  const latest = useRef(read);
  useEffect(() => {
    let here = true;
    latest.current().then(
      (l) => here && set(l),
      (e) => here && say(why(e)),
    );
    return () => void (here = false);
  }, []);
  const own = (t: T) => Number(project.resources.some((r) => r.kind === kind && r.ref === t.id));
  return { all: all && [...all].sort((a, b) => own(b) - own(a) || a.name.localeCompare(b.name)), wrong };
}

function FromPostgres(props: New) {
  const { cluster: c } = useSearch();
  const m = useMaking(props, "postgres");
  const { all, wrong } = useNear<Project>("postgres", api.projects);
  const [chosen, choose] = useTyped(c.id, "postgres", "database", () => "");
  const [picked, branch] = useTyped(c.id, "postgres", "branch", () => "");
  const [by, set] = useTyped<"table" | "query">(c.id, "postgres", "by", () => "table");
  const [held, take] = useTyped<PgSchemaTable | undefined>(c.id, "postgres", "table", () => undefined);
  const [query, ask] = useTyped(c.id, "postgres", "query", () => "");
  const [key, tell] = useTyped(c.id, "postgres", "key", () => "");
  const [changed, see] = useTyped(c.id, "postgres", "changed", () => "");
  const [every, often] = useTyped(c.id, "postgres", "every", () => HOURLY);
  if (!all) return wrong ? <p role="alert">{wrong}</p> : <p>Looking for databases.</p>;
  if (!all.length) return <p>There&apos;s no Postgres on roll that you may read. Add one to the project first, or read one somewhere else.</p>;
  const db = all.find((p) => p.id === chosen) ?? all[0]!;
  const at = db.branches.find((b) => b.name === picked) ?? db.branches.find((b) => b.name === "main") ?? db.branches[0]!;
  // Of the database and branch it was chosen in, should that one be gone since.
  const table = db.id === chosen && at.name === picked ? held : undefined;
  const clear = () => (take(undefined), tell(""), see(""), m.say(""));
  const from = by === "table" ? (table?.name ?? "") : `${db.name}-query`;
  const keys = (table?.key.length ? table.key : key.split(",")).map((k) => k.trim()).filter(Boolean);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (m.busy) return;
    if (by === "table" ? !table : !query.trim()) return m.say(by === "table" ? "Choose a table." : "Write the query.");
    if (!keys.length) return m.say("Say which column tells the rows apart.");
    void m.send(from, true, async (index_name, id) => {
      const link = await searchApi.linkPostgres(c.id, {
        project: db.id,
        branch: at.name,
        ...(by === "table" ? { schema: table!.schema, table: table!.name } : { query: query.trim() }),
        ...((by === "query" || !table!.key.length) && { key_column: keys }),
        ...(changed.trim() && { incremental_column: changed.trim() }),
        index_name,
        id,
        name: by === "table" ? table!.name : `Query of ${db.name}`,
        interval: every,
        full_interval: DAILY,
      });
      return link.id;
    });
  };
  return (
    <form className="se-apps se-model" onSubmit={submit}>
      <Line name="Database">
        <Pick label="Database" value={db.id} options={all.map((p) => [p.id, p.name] as const)} onChange={(id) => (choose(id), branch(""), clear())} />
      </Line>
      {db.branches.length > 1 && (
        <Line name="Branch">
          <Pick label="Branch" value={at.name} options={db.branches.map((b) => [b.name, b.name] as const)} onChange={(b) => (branch(b), clear())} />
        </Line>
      )}
      <Choice label="What it reads" value={by} options={[["table", "A table"], ["query", "What a query answers"]]} onChange={(v) => (set(v), clear())} />
      {by === "table" ? (
        <>
          <Line name="Table">
            <PgTables key={at.id} endpoint={at.endpoint?.id} asleep={at.endpoint?.state !== "running"} value={table} pick={(t) => (choose(db.id), branch(at.name), take(t), tell(""), see(changedBy(t.columns)), m.say(""))} />
          </Line>
          {table && !table.key.length && (
            <Line name="Told apart by">
              <Pick label="The column that tells its rows apart" value={key} options={[...(key ? [] : [["", "Choose a column"] as const]), ...table.columns.map((l) => [l.name, l.name] as const)]} onChange={tell} />
            </Line>
          )}
          {table && !table.key.length && <p>It has no primary key, so choose a column that&apos;s different in every row and never empty.</p>}
          {table && (
            <Line name="Changed rows show by">
              <Pick label="The column that shows a row changed" value={changed} options={[...table.columns.filter(canTell).map((l) => [l.name, l.name] as const), ["", "Nothing"]]} onChange={see} />
            </Line>
          )}
          {table && <p>{changed ? `Only rows with a later ${changed} are read then.` : "Then every row is read each time. A column with the time of the last change makes that cheaper."}</p>}
        </>
      ) : (
        <>
          <label>
            Query
            <textarea className="ls-text se-code" rows={5} value={query} spellCheck={false} placeholder={"SELECT p.id, p.name, b.name AS brand\nFROM products p JOIN brands b ON b.id = p.brand_id"} onChange={(e) => (ask(e.target.value), m.say(""))} />
          </label>
          <label>
            <span>Told apart by</span>
            <input className="ls-text" value={key} placeholder="id" spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => tell(e.target.value)} />
            <small>A column of the answer that&apos;s different in every row and never empty. Several with a comma between them.</small>
          </label>
          <label>
            <span>
              Changed rows show by<small> if a column does</small>
            </span>
            <input className="ls-text" value={changed} placeholder="updated_at" spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => see(e.target.value)} />
          </label>
        </>
      )}
      <Into from={from} making={m} />
      <Often service="roll_postgres" kind="incremental" value={every} set={often} />
      <p>Each row becomes a document. {wakesIt("roll_postgres", every, c.idle_timeout_s)} Once a day everything is read, so what was deleted there goes here too.</p>
      <Send making={m} />
    </form>
  );
}

function FromStream(props: New) {
  const { cluster: c } = useSearch();
  const m = useMaking(props, "stream");
  const { all, wrong } = useNear<StreamInfo>("stream", streams.list);
  const [chosen, choose] = useTyped(c.id, "stream", "stream", () => "");
  const [topics, put] = useState<TopicSummary[]>();
  const [picked, take] = useTyped(c.id, "stream", "topic", () => "");
  const topic = topics?.some((t) => t.name === picked) ? picked : "";
  const [start, begin] = useTyped<"earliest" | "latest">(c.id, "stream", "start", () => "earliest");
  const [by, tell] = useTyped<"offset" | "key">(c.id, "stream", "by", () => "offset");
  const [every, often] = useTyped(c.id, "stream", "every", () => EACH_MINUTE);
  const s = all?.find((s) => s.id === chosen) ?? all?.[0];
  const say = m.say;
  useEffect(() => {
    if (!s?.id) return;
    let here = true;
    put(undefined);
    streams.get(s.id).then(
      (d) => here && put(d.topic_list.filter((t) => !t.name.startsWith("__"))),
      (e) => here && say(why(e)),
    );
    return () => void (here = false);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `say` is a setter
  }, [s?.id]);
  if (!all) return wrong ? <p role="alert">{wrong}</p> : <p>Looking for streams.</p>;
  if (!s) return <p>There&apos;s no stream on roll that you may read. Add one to the project first.</p>;
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (m.busy) return;
    if (!topic) return m.say("Choose a topic.");
    void m.send(topic, false, async (index_name, id) => (await searchApi.linkStream(c.id, { stream: s.id, topic, index_name, id, name: topic, start, id_from: by, interval: every })).id);
  };
  return (
    <form className="se-apps se-model" onSubmit={submit}>
      <Line name="Stream">
        <Pick label="Stream" value={s.id} options={all.map((x) => [x.id, x.name] as const)} onChange={(id) => (choose(id), take(""), m.say(""))} />
      </Line>
      <Line name="Topic">{topics?.length ? <Pick label="Topic" value={topic} options={[...(topic ? [] : [["", "Choose a topic"] as const]), ...topics.map((t) => [t.name, t.name] as const)]} onChange={(t) => (take(t), m.say(""))} /> : <small>{topics ? "It has no topic yet" : "Reading them"}</small>}</Line>
      <Choice label="Where it begins" value={start} options={[["earliest", "From the beginning"], ["latest", "Only what comes from now on"]]} onChange={begin} />
      <Choice label="What a document is" value={by} options={[["offset", "Every record is a document"], ["key", "The latest of each key"]]} onChange={tell} />
      {by === "key" && <p>A record without a value deletes its document, as in a compacted topic. Records without a key are put aside.</p>}
      <Into from={topic} making={m} />
      <Often service="roll_stream" kind="incremental" value={every} set={often} name="Look for new records" />
      <p>{`Records have to be JSON objects. Any other is kept in ${BEGINS}${m.index(topic) || "…"}-dead-letter, with why. ${wakesIt("roll_stream", every, c.idle_timeout_s)}`}</p>
      <Send making={m} />
    </form>
  );
}

function FromSite(props: New) {
  const { cluster: c } = useSearch();
  const m = useMaking(props, "site");
  const [url, type] = useTyped(c.id, "site", "url", () => "");
  const [busy, work] = useState(false);
  const [seen, see] = useState<{ url: string; test: CrawlTest }>();
  const [docs, sections] = useTyped(c.id, "site", "docs", () => false);
  const [every, often] = useTyped(c.id, "site", "every", () => "");
  const address = /^https?:\/\//i.test(url.trim()) ? url.trim() : `https://${url.trim()}`;
  let host = "";
  try {
    host = new URL(address).hostname;
  } catch {
    // Not one yet.
  }
  const looked = seen?.url === address ? seen.test : undefined;
  const found = looked && lookedAt(looked);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy || m.busy || !host) return;
    if (!found?.ok) {
      work(true);
      m.say("");
      try {
        see({ url: address, test: await searchApi.crawlTest(c.id, address) });
      } catch (e) {
        m.say(why(e));
      }
      return work(false);
    }
    await m.send(host, true, (index_name, id) => make(c.id, id, { name: host, index_name, service_type: "roll_web_crawler" }, { urls: address, ...(docs && { preset: "docs" }) }, every ? { full: on(every) } : {}));
  };
  return (
    <form className="se-apps se-model" onSubmit={submit}>
      <label>
        Its address
        <input className="ls-text" value={url} placeholder="docs.example.com" inputMode="url" autoFocus spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => (type(e.target.value), m.say(""))} />
      </label>
      {found && (
        <div className="se-looked" aria-live="polite">
          {found.ok ? (
            <>
              <strong>{looked!.document?.title || host}</strong>
              {looked!.document?.body && <p>{looked!.document.body.slice(0, 220)}</p>}
              <small>{[found.links, found.slow].filter(Boolean).join(". ")}</small>
            </>
          ) : (
            <p role="alert">{found.why}</p>
          )}
        </div>
      )}
      {found?.ok && (
        <>
          <Choice label="What a document is" value={docs ? "docs" : "pages"} options={[["pages", "Every page is a document"], ["docs", "Every section, for documentation"]]} onChange={(v) => sections(v === "docs")} />
          <Into from={host} making={m} />
          <Often service="roll_web_crawler" kind="full" value={every} set={often} name="Read it again" />
          <p>Until you show that the site is yours, roll reads 1,000 pages at most, one a second and up to 4 times a day. You can do that once it&apos;s started.</p>
        </>
      )}
      {found?.ok ? (
        <Send making={m} />
      ) : (
        <>
          {m.wrong && <p role="alert">{m.wrong}</p>}
          <div>
            <Button type="submit" data-main disabled={busy || !host}>
              {busy ? "Looking at it" : "Look at it"}
            </Button>
          </div>
          <p>roll opens that one page first. Nothing is stored.</p>
        </>
      )}
    </form>
  );
}

/** What was typed, without a password or a secret key: those are only ever in the form. */
type Open = Readonly<Record<string, string>>;
const openOf = (service: string, form: HTMLFormElement): Open => {
  const said = new FormData(form);
  return Object.fromEntries(ASKS[service]!.filter((a) => !a.secret).map((a) => [a.key, String(said.get(a.key) ?? "")]));
};

type Ask = { key: string; name: string; example?: string; hint?: string; value?: string; secret?: true; optional?: true };
const DATABASE: readonly Ask[] = [
  { key: "host", name: "Host", example: "db.example.com", hint: "Or paste a whole connection string here." },
  { key: "port", name: "Port", value: "5432" },
  { key: "database", name: "Database", example: "app" },
  { key: "username", name: "User", example: "reader", hint: "One that can only read is enough." },
  { key: "password", name: "Password", secret: true },
  { key: "schema", name: "Schema", value: "public" },
  { key: "tables", name: "Tables", value: "*", hint: "With a comma between them, or * for every table of the schema. Tables without a primary key are left out." },
  { key: "incremental_column", name: "Changed rows show by", example: "updated_at", hint: "A column every table has with the time of its last change. Without one, every row is read each time.", optional: true },
];
const BUCKET: readonly Ask[] = [
  { key: "buckets", name: "Buckets", example: "handbook", hint: "With a comma between them." },
  { key: "aws_access_key_id", name: "Access key" },
  { key: "aws_secret_access_key", name: "Secret key", secret: true },
  { key: "region", name: "Region", value: "us-east-1" },
  { key: "endpoint", name: "Endpoint", example: "https://s3.example.com", hint: "Only when it isn't Amazon's.", optional: true },
];
export const ASKS: Readonly<Record<string, readonly Ask[]>> = { postgresql: DATABASE, s3: BUCKET };
/** The fields a password is sent to. Changing one takes the password again. */
export const SENT_TO: Readonly<Record<string, readonly string[]>> = { postgresql: ["host", "port", "username", "database"], s3: ["endpoint", "region", "aws_access_key_id", "buckets"] };

/** What one outside roll needs, read from the form when it's sent. */
export function Fields({ service, has, typed }: { service: string; /** What it's set to, without its secrets. */ has?: (key: string) => string; /** What was typed into it before. */ typed?: Open }) {
  const paste = (e: ClipboardEvent<HTMLInputElement>) => {
    const parts = e.currentTarget.name === "host" && partsOf(e.clipboardData.getData("text"));
    const form = e.currentTarget.form;
    if (!parts || !form) return;
    e.preventDefault();
    for (const [k, v] of Object.entries(parts)) {
      const field = form.elements.namedItem(k);
      if (field instanceof HTMLInputElement && v) field.value = v;
    }
    // Set by hand it isn't said, and the index takes its name from one.
    e.currentTarget.dispatchEvent(new Event("input", { bubbles: true }));
  };
  return ASKS[service]!.map((a) => (
    <label key={a.key} data-short={a.key === "port" || undefined}>
      <span>
        {a.name}
        {(a.optional || (a.secret && has)) && <small>{a.secret ? " empty keeps the one it has" : " if you need it"}</small>}
      </span>
      <input name={a.key} className="ls-text" type={a.secret ? "password" : "text"} autoComplete={a.secret ? "new-password" : "off"} autoCapitalize="none" spellCheck={false} inputMode={a.key === "port" ? "numeric" : undefined} placeholder={a.example} defaultValue={a.secret ? undefined : (has?.(a.key) ?? typed?.[a.key] ?? a.value)} onPaste={paste} />
      {a.hint && <small>{a.hint}</small>}
    </label>
  ));
}
/** What was typed, or what's missing. */
export function said(service: string, form: FormData, keeps = false): { values: Record<string, unknown> } | { no: string } {
  const values: Record<string, unknown> = {};
  for (const a of ASKS[service]!) {
    const v = String(form.get(a.key) ?? "").trim();
    if (!v && a.secret && keeps) continue;
    if (!v && !a.optional) return { no: `${a.name} is missing.` };
    if (a.key === "port" && !(Number.isInteger(Number(v)) && Number(v) > 0 && Number(v) < 65536)) return { no: "The port is a number up to 65535." };
    values[a.key] = a.key === "port" ? Number(v) : v;
  }
  return { values };
}

function FromDatabase(props: New) {
  const { cluster: c } = useSearch();
  const m = useMaking(props, "database");
  const [typed, type] = useTyped<Open>(c.id, "database", "fields", () => ({}));
  const name = typed.database ?? "";
  const [every, often] = useTyped(c.id, "database", "every", () => HOURLY);
  const [checks, check] = useTyped(c.id, "database", "checks", () => true);
  const [signer, by] = useTyped(c.id, "database", "signer", () => "");
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (m.busy) return;
    const all = said("postgresql", new FormData(e.currentTarget));
    if ("no" in all) return m.say(all.no);
    const database = String(all.values.database);
    void m.send(name || database, true, (index_name, id) =>
      make(c.id, id, { name: database, index_name, service_type: "postgresql" }, { ...all.values, ssl_enabled: checks, ...(checks && signer.trim() && { ssl_ca: signer.trim() }) }, { incremental: on(every), full: on(DAILY) }),
    );
  };
  return (
    <form className="se-apps se-model" onSubmit={submit} onInput={(e) => (type(openOf("postgresql", e.currentTarget)), m.wrong && m.say(""))}>
      <Fields service="postgresql" typed={typed} />
      <Folded title="Its certificate" says={checks ? "Checked" : "Not checked"}>
        <div className="se-certificate">
          <Choice label="Its certificate" value={checks ? "yes" : "no"} options={[["yes", "Check it"], ["no", "Don't check it"]]} onChange={(v) => check(v === "yes")} />
          {checks ? (
            <label>
              <span>
                The authority that signed it<small> if it isn&apos;t a public one</small>
              </span>
              <textarea value={signer} onChange={(e) => by(e.target.value)} className="ls-text se-code" rows={4} spellCheck={false} placeholder="-----BEGIN CERTIFICATE-----" />
            </label>
          ) : (
            <p>Then somebody in between could read what&apos;s sent, also the password.</p>
          )}
        </div>
      </Folded>
      <Into from={name} making={m} />
      <Often service="postgresql" kind="incremental" value={every} set={often} />
      <p>{wakesIt("postgresql", every, c.idle_timeout_s)}</p>
      <p>roll reads it over the internet, so it has to be reachable from outside. The password is sealed, and nobody can read it again. Once a day everything is read, so what was deleted there goes here too.</p>
      <Send making={m} />
    </form>
  );
}

function FromBucket(props: New) {
  const { cluster: c } = useSearch();
  const m = useMaking(props, "bucket");
  const [typed, type] = useTyped<Open>(c.id, "bucket", "fields", () => ({}));
  const [every, often] = useTyped(c.id, "bucket", "every", () => HOURLY);
  const first = (typed.buckets ?? "").split(",")[0]!.trim();
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (m.busy) return;
    const all = said("s3", new FormData(e.currentTarget));
    if ("no" in all) return m.say(all.no);
    void m.send(first, true, (index_name, id) => make(c.id, id, { name: first, index_name, service_type: "s3" }, all.values, { incremental: on(every), full: on(DAILY) }));
  };
  return (
    <form className="se-apps se-model" onSubmit={submit} onInput={(e) => (type(openOf("s3", e.currentTarget)), m.wrong && m.say(""))}>
      <Fields service="s3" typed={typed} />
      <Into from={first} making={m} />
      <Often service="s3" kind="incremental" value={every} set={often} />
      <p>{wakesIt("s3", every, c.idle_timeout_s)}</p>
      <p>Text, Markdown, CSV, JSON, HTML and logs are read. Of any other file, and of one over 10 MB, only the name and size are kept. The secret key is sealed, and nobody can read it again.</p>
      <Send making={m} />
    </form>
  );
}
