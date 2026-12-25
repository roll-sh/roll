import { useId, useState } from "react";
import { Eye, EyeOff, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { setKnown } from "@/lib/known";
import { streams, type Connect as Way } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { Button } from "../states";
import { at, dropKey, useOpenStream, type Stream } from "./data";
import { useMay } from "./parts";
import { whyOf } from "./words";
import { useShownOnce } from "../here";

const tools = ["address", "node", "python", "java", "env", "http"] as const;
type Tool = (typeof tools)[number];
const NAME: Record<Tool, string> = { address: "Address", node: "Node.js", python: "Python", java: "Java", env: ".env", http: "HTTP" };
type With = Pick<Way, "username" | "secret"> | null | undefined;

/** What each tool takes. Without a key, the places for its name and secret are named. */
export function written(tool: Tool, s: Pick<Stream, "bootstrap" | "security_protocol" | "http" | "topic_list">, key: With, shown = true) {
  const user = key?.username ?? "KEY_NAME";
  const secret = key ? (shown ? key.secret : "•".repeat(16)) : "KEY_SECRET";
  const tls = s.security_protocol.endsWith("_SSL");
  switch (tool) {
    case "address":
      return s.bootstrap;
    case "node":
      return `import { Kafka } from "kafkajs";\n\nconst kafka = new Kafka({\n  brokers: ["${s.bootstrap}"],\n  ssl: ${tls},\n  sasl: { mechanism: "scram-sha-256", username: "${user}", password: "${secret}" },\n});`;
    case "python":
      return `from confluent_kafka import Producer\n\nproducer = Producer({\n    "bootstrap.servers": "${s.bootstrap}",\n    "security.protocol": "${s.security_protocol}",\n    "sasl.mechanism": "SCRAM-SHA-256",\n    "sasl.username": "${user}",\n    "sasl.password": "${secret}",\n})`;
    case "java":
      return `bootstrap.servers=${s.bootstrap}\nsecurity.protocol=${s.security_protocol}\nsasl.mechanism=SCRAM-SHA-256\nsasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required username="${user}" password="${secret}";`;
    case "env":
      return `KAFKA_BROKERS=${s.bootstrap}\nKAFKA_USERNAME=${user}\nKAFKA_PASSWORD=${secret}`;
    case "http":
      return `curl -u '${user}:${secret}' \\\n  ${s.http}/topics/${encodeURIComponent(s.topic_list[0]?.name ?? "my-topic")}/records \\\n  -H 'content-type: application/json' \\\n  -d '{"value": {"hello": "roll"}}'`;
  }
}

/** Whoever makes a key or a login says what for. The name that's there can be kept. */
export function Make({ what, says, taken, check, make, wrong }: { /** "key" */ what: string; says: string; /** The names that are in use. */ taken: readonly string[]; /** What's wrong with a name, beside being in use. */ check?: (name: string) => string | undefined; make: (name: string) => Promise<void>; wrong: string }) {
  const { card, usedBy } = useOpenCard();
  const kept = firstFree(`${card.name}-${usedBy.length === 1 ? usedBy[0].name : "app"}`, taken);
  const [typed, type] = useState<string>();
  const [busy, work] = useState(false);
  const said = useId();
  const name = (typed ?? kept).trim();
  const not = !name ? "" : taken.includes(name) ? `There's a ${what} called that already` : (check?.(name) ?? "");
  return (
    <form
      className="fl-make"
      onSubmit={(e) => {
        e.preventDefault();
        work(true);
        void make(name).finally(() => work(false));
      }}
    >
      <p className="fl-quiet">{says}</p>
      <label className="fl-named">
        <span>Name</span>
        <input className="ls-text" value={typed ?? kept} onChange={(e) => type(e.target.value)} onFocus={(e) => e.target.select()} autoComplete="off" spellCheck={false} aria-invalid={!!not} aria-describedby={not || wrong ? said : undefined} />
      </label>
      <Button type="submit" disabled={busy || !name || !!not}>
        {busy ? "Making it…" : `Make a ${what}`}
      </Button>
      {(not || wrong) && (
        <p id={said} className="fl-quiet" role="alert" data-bad="">
          {not || wrong}
        </p>
      )}
    </form>
  );
}
/** "orders-app", and "orders-app-2" where that's in use. */
export function firstFree(name: string, taken: readonly string[]) {
  if (!taken.includes(name)) return name;
  let n = 2;
  while (taken.includes(`${name}-${n}`)) n++;
  return `${name}-${n}`;
}

/** The stream's address as each tool wants it, with a key that's made here. Its secret is in this component only, and gone with it. */
function Inside({ first }: { first?: Tool }) {
  const { id, stream } = useOpenStream();
  const may = useMay();
  const [tool, pick] = useState<Tool>(first ?? "address");
  const [key, set] = useShownOnce<NonNullable<With>>("the new key");
  const [shown, show] = useState(false);
  useCovered(shown, () => show(false));
  const [named, call_] = useState("");
  const [wrong, say] = useState("");
  const make = async (name: string) => {
    say("");
    try {
      const made = await streams.createKey(id, name);
      call_(made.label);
      set(made.connect, { name: `The key ${made.label}`, end: () => dropKey(id, made.username) });
      setKnown<Stream>(at(id), (s) => ({ ...s, keys: [...s.keys.filter((k) => k.username !== made.username), { username: made.username, label: made.label, created_at: made.created_at }] }));
      if (tool === "address") pick("node");
    } catch (e) {
      say(`No key was made. ${whyOf(e)}`);
    }
  };
  const whole = written(tool, stream, key);
  return (
    <>
      <div className="fl-tools" role="group" aria-label="Tool">
        {tools.map((t) => (
          <button key={t} className="rp-place" aria-pressed={t === tool} onClick={() => pick(t)}>
            {NAME[t]}
          </button>
        ))}
      </div>
      <div className="fl-code">
        <pre>{written(tool, stream, key, shown)}</pre>
        <div>
          {key && tool !== "address" && (
            <button className="rp-place" onClick={() => show(!shown)}>
              {shown ? <EyeOff /> : <Eye />}
              {shown ? "Hide secret" : "Show secret"}
            </button>
          )}
          {key && tool !== "address" ? <CopyButton secret={async () => whole} /> : <CopyButton text={whole} />}
        </div>
      </div>
      <div className="fl-key">
        {key ? (
          <p className="fl-quiet">
            The key {named} is in it. Its secret is shown only now, so copy it before you close this.
          </p>
        ) : may.keys ? (
          <Make what="key" says="An app signs in with a key. Its secret is shown once, here." taken={stream.keys.map((k) => k.label)} make={make} wrong={wrong} />
        ) : (
          may.known && (
            <p className="fl-quiet">
              An app signs in with a key, and admins make those. <AskAdmins />
            </p>
          )
        )}
      </div>
    </>
  );
}

export function Connect() {
  const { card } = useOpenCard();
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10}>
        <div className="fl-connect">
          <header>
            <PopoverTitle render={<h2 />}>Connect to {card.name}</PopoverTitle>
            <PopoverClose className="rp-place" aria-label="Close">
              <X />
            </PopoverClose>
          </header>
          <Inside />
        </div>
      </PopoverPopup>
    </Popover>
  );
}

/** Nothing has come in yet, so connecting is what the page is about. */
export function First() {
  const { card } = useOpenCard();
  const { stream } = useOpenStream();
  return (
    <section className="fl-first" aria-label="Connect">
      <h2>Send {card.name} its first message</h2>
      <Inside first="node" />
      <p className="fl-waiting" role="status">
        <i />
        {stream.settings.auto_create_topics ? "Waiting for the first message. It makes its topic by itself" : "Waiting for a topic. Make one under Topics"}
      </p>
    </section>
  );
}
