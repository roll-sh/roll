import { useLayoutEffect, useState } from "react";
import { Eye, EyeOff, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { hostPort, snippet, type Driver, type NosqlDb } from "@/lib/nosql-api";
import { useDraft } from "@/lib/drafts";
import { useCovered } from "../covered";
import { useStill } from "../here";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { BranchMenu } from "./branch-menu";
import { CopyButton } from "../copy";
import { accessOf, useNosql, why } from "./data";

const tools = ["node", "python", "java", "go", "rust", "cqlsh", "env", "all"] as const;
type Tool = (typeof tools)[number];
const NAME: Record<Tool, string> = { node: "Node.js", python: "Python", java: "Java", go: "Go", rust: "Rust", cqlsh: "cqlsh", env: ".env", all: "Addresses" };
const HIDDEN = "••••••••";

/** Named as each driver's own settings are, so a person can put them in. */
export function envOf(d: NosqlDb, password: string) {
  const [host, port] = hostPort(d);
  return [`CASSANDRA_HOST=${host}`, `CASSANDRA_PORT=${port}`, `CASSANDRA_DATACENTER=${d.datacenter}`, `CASSANDRA_USERNAME=${d.credentials.username}`, `CASSANDRA_PASSWORD="${password}"`, ...(d.tls ? ["CASSANDRA_SSL=true"] : [])].join("\n");
}
const written = (d: NosqlDb, tool: Exclude<Tool, "all">, password: string) => (tool === "env" ? envOf(d, password) : snippet(d, tool as Driver, password).trimEnd());

/** What's asked for is only for the branch and the tool that are still chosen when it comes: a copy is thrown away otherwise. */
type Of = { db: NosqlDb; now: <T>(value: Promise<T>) => Promise<T> };

/** How code signs in to it. The password is asked for when it's shown or copied, and forgotten when this closes. */
function Code({ db, now, tool }: Of & { tool: Exclude<Tool, "all"> }) {
  const { can } = useOpenCard();
  const [password, set] = useState("");
  useCovered(password, () => set(""));
  const [failed, fail] = useState("");
  const [asking, ask] = useState(false);
  const still = useStill(db.id);
  useLayoutEffect(() => {
    set("");
    fail("");
  }, [db.id]);
  if (!can.contents) {
    const text = written(db, tool, "<password>");
    return (
      <div className="ns-code">
        <pre tabIndex={0}>{text}</pre>
        <div>
          <p data-calm="">
            Its password isn&apos;t yours to see. <AskAdmins />
          </p>
          <CopyButton label="Copy" text={text} />
        </div>
      </div>
    );
  }
  return (
    <div className="ns-code">
      <pre tabIndex={0}>{written(db, tool, password || HIDDEN)}</pre>
      <div>
        {failed && <p role="alert">{failed}</p>}
        <button
          className="rp-place"
          disabled={asking}
          onClick={async () => {
            if (password) return set("");
            ask(true);
            await accessOf(db.id).then(
              (d) => still(db.id) && (set(d.credentials.password), fail("")),
              (e) => still(db.id) && fail(why(e)),
            );
            ask(false);
          }}
        >
          {password ? <EyeOff /> : <Eye />}
          {password ? "Hide password" : "Show password"}
        </button>
        <CopyButton label="Copy" of={`${db.id} ${tool}`} secret={() => now(accessOf(db.id)).then((d) => (fail(""), written(d, tool, d.credentials.password)))} refused={fail} />
      </div>
    </div>
  );
}

/** Each thing it's reached by, for a client that asks for them one by one. */
function Addresses({ db, now }: Of) {
  const { can } = useOpenCard();
  const [failed, fail] = useState("");
  useLayoutEffect(() => fail(""), [db.id]);
  const e = db.endpoints;
  const hidden = can.contents ? HIDDEN : null;
  const rows: [string, string | null, (() => Promise<string>)?][] = [
    ["User", db.credentials.username],
    ["Password", hidden, () => now(accessOf(db.id)).then((d) => d.credentials.password)],
    ["Drivers", e.cql],
    ["Drivers, straight to a shard", e.cql_shard_aware],
    ["DynamoDB clients", e.alternator],
    ["nodetool", e.rest],
    ["Data API token", hidden, () => now(accessOf(db.id)).then((d) => d.http_token)],
    ["Datacenter", db.datacenter],
    ["Rack", db.rack],
    ["Name to check in TLS", db.tls ? db.server_name : null],
    // Where a client can't send the name, the user says which database it is.
    ["User without TLS names", db.tls ? `${db.credentials.role}@${db.id}` : null],
  ];
  return (
    <div className="ns-addresses">
      <dl>
        {rows.map(
          ([name, value, secret]) =>
            value && (
              <div key={name}>
                <dt>{name}</dt>
                <dd>{value}</dd>
                <CopyButton what={`Copy: ${name}`} of={db.id} text={value} secret={secret} refused={fail} />
              </div>
            ),
        )}
      </dl>
      {failed && <p role="alert">{failed}</p>}
    </div>
  );
}

function Ways({ db }: { db: NosqlDb }) {
  const { card } = useOpenCard();
  // The language somebody chose is the one they want the next time.
  const [tool, pick] = useDraft<Tool>(`nosql-connect:${card.ref}`, () => "node");
  const of = `${db.id} ${tool}`;
  const still = useStill(of);
  const now: Of["now"] = async (value) => {
    const came = await value;
    if (!still(of)) throw new Error("Something else was chosen meanwhile.");
    return came;
  };
  return (
    <>
      <div className="ns-tools" role="group" aria-label="Language">
        {tools.map((t) => (
          <button key={t} className="rp-place" aria-pressed={t === tool} onClick={() => pick(t)}>
            {NAME[t]}
          </button>
        ))}
      </div>
      {tool === "all" ? <Addresses db={db} now={now} /> : <Code db={db} now={now} tool={tool} />}
    </>
  );
}

function Inside() {
  const { card } = useOpenCard();
  const { db, all } = useNosql();
  const [own, choose] = useState<string>();
  const to = all.find((d) => d.id === own) ?? db;
  return (
    <div className="ns-connect">
      <header>
        <PopoverTitle render={<h2 />}>Connect to {card.name}</PopoverTitle>
        {all.length > 1 && <BranchMenu value={to} pick={(d) => choose(d.id)} />}
        <PopoverClose className="rp-place" aria-label="Close">
          <X />
        </PopoverClose>
      </header>
      <Ways db={to} />
    </div>
  );
}

export function Connect() {
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10}>
        <Inside />
      </PopoverPopup>
    </Popover>
  );
}

/** Nobody has connected to it yet, so connecting is what the page is about. */
export function First() {
  const { card } = useOpenCard();
  const { db } = useNosql();
  return (
    <section className="ns-first" aria-label="Connect">
      <h2>Connect to {card.name}</h2>
      <Ways db={db} />
      <p role="status">
        <i />
        Waiting for the first connection
      </p>
    </section>
  );
}
