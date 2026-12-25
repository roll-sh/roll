import { useId, useRef, useState, type ReactNode } from "react";
import { ChevronRight, DatabaseZap, Download } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { EVERY_OPTIONS, nosqlApi, type NosqlImport } from "@/lib/nosql-api";
import { DIALECT_LABEL } from "@/lib/nosql-databases";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { Choice, Folded, Pick } from "../settings";
import { Button, Heard, Lost } from "../states";
import { BranchMenu } from "./branch-menu";
import { CopyButton } from "../copy";
import { calledIn, inFull, inWords, pathOf, useNosql, why } from "./data";
import { failedOf, going, nowhere, partsOf, placeOf, sourceOf, spacesOf, warned, type From } from "./imports";
import { when } from "./moment";
import "./imports.css";

const often = (s: number | null) => (s ? `every ${inWords(s).replace(/^1 /, "")}` : "once");
const Icon = ({ of }: { of: string }) => (/^cql/.test(of) ? <DatabaseZap /> : <Download />);

/** Rows from another cluster or a backup, into the branch the page is about. */
export function Imports() {
  const { db, all, again } = useNosql();
  const { asked, go } = usePageAddress();
  const [busy, set] = useState(false);
  /** What one that failed was given, for another try. */
  const [before, retry] = useState<NosqlImport | null>(null);
  const heard = useKnown<NosqlImport[]>(`${pathOf(db.id)}/imports`, { every: busy ? 2000 : 30_000, read: () => nosqlApi.imports(db.id) });
  const list = heard.value && [...heard.value].sort((a, b) => b.created_at - a.created_at);
  const now = !!list?.some(going);
  if (now !== busy) set(now);
  const name = calledIn(all, db);
  const making = asked.item === "new";
  const one = list?.find((i) => i.id === asked.item);
  const form = making && !db.read_only && !!list;
  return (
    <div className="ns-place">
      <PlaceTools of={<BranchMenu />}>
        {!!list?.length && !db.read_only && (
          <Button data-main disabled={making || now} title={now ? "One at a time" : undefined} onClick={() => (retry(null), go({ item: "new" }, true))}>
            <Download />
            Import
          </Button>
        )}
      </PlaceTools>
      {asked.item && !making && !one && list && <Lost clear={() => go({ item: null }, true)}>{`${name} has no such import.`}</Lost>}
      <div className="ns-split">
        <div className="ns-branches ns-imports" data-narrow={form || !!one || undefined}>
          <Heard of={heard} what="its imports">
            {() => (
              <>
                {list!.map((i) => (
                  <Row key={i.id} of={i} open={i === one} onOpen={() => go({ item: i === one ? null : i.id }, true)} />
                ))}
                {db.read_only && (
                  <p>
                    {name} is read only, so nothing can be imported into it. <button onClick={() => go({ place: "settings", item: "writing" })}>Change that in Settings</button>
                  </p>
                )}
                {!list!.length && (
                  <div className="ns-sources">
                    <p>
                      Tables and rows from a {DIALECT_LABEL[db.dialect]} you already run, or from its backups. When each row was written and when it goes come along. {db.dialect === "scylla" ? "Cassandra's go into a Cassandra database." : "ScyllaDB's go into a ScyllaDB database."}
                    </p>
                    <dl>
                      <dt>A running cluster</dt>
                      <dd>roll reads it with a user that may only read, and changes nothing there.</dd>
                      <dt>A backup</dt>
                      <dd>From nodetool snapshot, ScyllaDB Manager or Medusa, in a bucket. The cluster can be gone.</dd>
                      <dt>It&apos;s on roll already</dt>
                      <dd>
                        Then there&apos;s nothing to import: <button onClick={() => go({ place: "branches" })}>make a branch of it</button>.
                      </dd>
                    </dl>
                    {!db.read_only && (
                      <Button data-main disabled={making} onClick={() => go({ item: "new" }, true)}>
                        <Download />
                        Import into {name}
                      </Button>
                    )}
                  </div>
                )}
              </>
            )}
          </Heard>
        </div>
        {form ? (
          <New
            key={db.id}
            before={before}
            close={() => go({ item: null }, true)}
            done={async (id) => {
              await heard.again();
              void again();
              go({ item: id }, true);
            }}
          />
        ) : (
          one && <One key={one.id} of={one} again={now || db.read_only ? undefined : () => (retry(one), go({ item: "new" }, true))} close={() => go({ item: null }, true)} />
        )}
      </div>
    </div>
  );
}

const Part = ({ of: i }: { of: NosqlImport }) => (
  <span className="ns-part" role="progressbar" aria-valuemin={0} aria-valuemax={i.tables_total} aria-valuenow={i.tables_done} aria-label="Tables that are here">
    <i style={{ transform: `scaleX(${i.tables_total ? Math.min(1, i.tables_done / i.tables_total) : 0})` }} />
  </span>
);
const state = (i: NosqlImport) =>
  i.state === "queued" ? "Starting" : i.state === "running" ? (i.tables_total ? `${i.tables_done} of ${i.tables_total} tables` : "Reading its tables") : i.state === "failed" ? "Failed" : warned(i) ? "Done, with warnings" : "Done";

function Row({ of: i, open, onOpen }: { of: NosqlImport; open: boolean; onOpen: () => void }) {
  return (
    <button aria-expanded={open} onClick={onOpen}>
      <Icon of={i.from} />
      <span>
        <strong>{placeOf(i.from)}</strong>
        {i.state === "failed" ? <small data-bad="">{failedOf(i.error ?? "", i.from).says}</small> : going(i) ? <Part of={i} /> : <small>{`${i.keyspaces.length ? i.keyspaces.join(", ") : "Every keyspace"} · ${often(i.every)}`}</small>}
      </span>
      <small className="ns-from">{going(i) ? `${formatCount(i.rows)} rows so far` : i.next_run_at ? `Next ${when(i.next_run_at)}` : `${formatCount(i.rows)} rows, ${when(i.finished_at ?? i.created_at)}`}</small>
      <small className="ns-state" data-on={(i.state === "done" && !i.error) || undefined} data-busy={going(i) || undefined} data-bad={i.state === "failed" || undefined}>
        {state(i)}
      </small>
      <ChevronRight />
    </button>
  );
}

function One({ of: i, again, close }: { of: NosqlImport; again?: () => void; close: () => void }) {
  const failed = failedOf(i.error ?? "", i.from);
  const facts: (readonly [string, ReactNode])[] = [
    ["From", <code key="from">{i.from}</code>],
    ["Keyspaces", i.keyspaces.length ? i.keyspaces.join(", ") : "All of them"],
    ["Runs", often(i.every).replace(/^./, (c) => c.toUpperCase())],
    ["Tables", i.tables_total > 0 && `${i.tables_done} of ${i.tables_total}`],
    ["Rows", formatCount(i.rows)],
    ["Started", i.started_at && when(i.started_at)],
    ["Finished", i.finished_at && `${when(i.finished_at)}${i.started_at && i.finished_at - i.started_at >= 60 ? `, after ${inWords(i.finished_at - i.started_at)}` : ""}`],
    ["Next", i.next_run_at && when(i.next_run_at)],
    ["So far", i.runs > 1 && `${i.runs} runs`],
    ["Id", <code key="id">{i.id}</code>],
  ];
  return (
    <Beside title={placeOf(i.from)} close={close}>
      {going(i) && (
        <p className="ns-runs" role="status">
          {state(i)}
          <Part of={i} />
        </p>
      )}
      {i.error && (
        <p className="ns-reason" data-bad={i.state === "failed" || undefined} role={i.state === "failed" ? "alert" : undefined}>
          {failed.says}
          {failed.raw && <small>{failed.raw}</small>}
        </p>
      )}
      {i.state === "failed" && again && <Button onClick={again}>Try again</Button>}
      <dl className="ns-facts">
        {facts.map(
          ([k, v]) =>
            v && (
              <div key={k}>
                <dt>{k}</dt>
                <dd>{v}</dd>
              </div>
            ),
        )}
      </dl>
    </Beside>
  );
}

const EVERY = EVERY_OPTIONS.map((o) => [o.value, o.label] as const);
/** What's typed stays in here: there's a password in it. */
function New({ before, close, done }: { before: NosqlImport | null; close: () => void; done: (id: string) => Promise<void> }) {
  const { db, all } = useNosql();
  const [from, set] = useState<From>(() => ({ ...nowhere, ...(before && partsOf(before.from)), password: "" }));
  const [spaces, name] = useState(() => before?.keyspaces.join(", ") ?? "");
  const [every, repeat] = useState<number>(before?.every ?? 0);
  const [wrong, say] = useState<{ part?: string; why: string } | null>(null);
  const [starting, start] = useState(false);
  const form = useRef<HTMLDivElement>(null);
  const said = useId();
  const into = calledIn(all, db);
  const change = (next: Partial<From>) => (set((was) => ({ ...was, ...next })), say(null));
  const submit = async () => {
    if (starting) return;
    const source = sourceOf(from);
    if ("why" in source) return say(source), form.current!.querySelector<HTMLElement>(`[name=${source.part}]`)?.focus();
    const keyspaces = spacesOf(spaces);
    if (
      every &&
      !(await confirmAction(`Import into ${inFull(all, db)}${db.id === all[0].id ? "," : ""} ${often(every)}? Each run empties the tables it brings before it fills them again, so what's written to them on ${into} in between is gone. Once it's set, only deleting ${into} ends it.`, { action: "Import", danger: true }))
    )
      return;
    start(true);
    say(null);
    try {
      const made = await nosqlApi.startImport(db.id, { from: source.from, ...(keyspaces.length && { keyspaces }), ...(every && { every }) });
      await done(made.id);
    } catch (e) {
      say({ why: why(e) });
      start(false);
    }
  };
  const field = (part: "address" | "user" | "password" | "tag" | "region" | "endpoint", label: string, hint: string) => (
    <label>
      {label}
      <input
        name={part}
        type={part === "password" ? "password" : "text"}
        className="ls-text"
        placeholder={hint}
        value={from[part]}
        autoComplete={part === "password" ? "new-password" : "off"}
        autoCapitalize="off"
        spellCheck={false}
        aria-invalid={wrong?.part === part}
        aria-describedby={wrong?.part === part ? said : undefined}
        onChange={(e) => change((part === "address" && partsOf(e.target.value)) || { [part]: e.target.value })}
        onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), void submit())}
      />
    </label>
  );
  const cluster = from.kind === "cluster";
  return (
    <Beside title={`Import into ${into}`} close={close}>
      <div className="ns-new ns-import" ref={form}>
        <Choice label="From" value={from.kind} onChange={(kind) => change({ kind, address: "" })} options={[["cluster", "A running cluster"], ["backup", "A backup"]]} />
        {cluster ? (
          <>
            {field("address", "Address", "db.example.com:9042")}
            <div className="ns-both">
              {field("user", "User", "reader")}
              {field("password", "Password", "")}
            </div>
            <p>A user that may only read is enough. Columns that are hidden from it arrive as ****, and stay that way. roll has to be able to reach the address.</p>
            <div>
              <span>Encrypted</span>
              <Choice label="Encrypted" value={from.tls ? "yes" : "no"} onChange={(v) => change({ tls: v === "yes" })} options={[["no", "No"], ["yes", "Yes, with TLS"]]} />
            </div>
          </>
        ) : (
          <>
            {field("address", "Bucket and folder", "my-backups/cassandra")}
            <p>The newest snapshot in it is taken. roll&apos;s server has to be allowed to read the bucket.</p>
            <Folded title="Another snapshot, region or store">
              <div className="ns-new">
                {field("tag", "Snapshot", "The newest")}
                {field("region", "Region", "us-east-1")}
                {field("endpoint", "Endpoint, when it isn't AWS", "https://storage.example.com")}
              </div>
            </Folded>
          </>
        )}
        <label>
          Keyspaces
          <input className="ls-text" placeholder="All of them, or shop, events" value={spaces} spellCheck={false} autoCapitalize="off" onChange={(e) => (name(e.target.value), say(null))} onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), void submit())} />
        </label>
        <div>
          <span>Runs</span>
          <Pick label="How often it runs" value={every} onChange={repeat} options={EVERY} />
        </div>
        <p>{every ? "Each run empties the tables it brings, and fills them again." : `Tables that are missing are made. Where ${into} has the same row already, the newer one stays.`}</p>
        {before && cluster && from.user && !from.password && <p>Its password has to be typed again.</p>}
        {wrong && (
          <p id={said} role="alert" data-bad="">
            {wrong.why}
          </p>
        )}
        <Button data-main disabled={starting} onClick={() => void submit()}>
          {starting ? "Starting" : db.state === "idle" ? `Wake ${into} and import` : "Import"}
        </Button>
        <Folded title="From a terminal">
          <Command name={db.name} from={from} spaces={spacesOf(spaces)} every={every} />
        </Folded>
      </div>
    </Beside>
  );
}

/** The same with the CLI. The password never stands in it: whoever runs it puts it there. */
function Command({ name, from, spaces, every }: { name: string; from: From; spaces: string[]; every: number }) {
  const made = sourceOf({ ...from, password: from.user ? "PASSWORD" : "" });
  const url = "from" in made ? made.from : from.kind === "cluster" ? "cql://USER:PASSWORD@db.example.com:9042" : "s3://my-backups/cassandra";
  const text = [`roll nosql import ${name}`, `--from '${url}'`, spaces.length && `--keyspaces ${spaces.join(",")}`, every && `--every ${every % 86_400 ? `${every / 3600}h` : `${every / 86_400}d`}`].filter(Boolean).join(" ");
  return (
    <div className="ns-code">
      <pre>{text}</pre>
      <div>
        <CopyButton text={text} label="Copy" />
      </div>
    </div>
  );
}
