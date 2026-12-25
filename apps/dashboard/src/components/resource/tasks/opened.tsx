import { useKnown } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { useViewer, type Viewer } from "@/lib/viewer";
import type { Change } from "../address";
import { useOpenCard } from "../open";
import { Heard } from "../states";
import { usePages, useTasks, type List } from "./data";
import { To } from "./overview";
import { Older } from "./runs";
import { keyOf, whenExactly } from "./words";

/** Who opened something, as the server wrote it down: never what was in it. */
export type Row = { id: string; at: number; count: number; how: string; item: string | null; refused: boolean; by: { kind: string; name: string | null } };
export type Answer = {
  rows: Row[];
  next: string | null;
  items_hidden: boolean;
  /** What runs, messages, events and schedules are known by, by their `item`: a run's function, a message's queue. Nothing once they aren't kept any more. */
  names?: Readonly<Record<string, string | null>>;
};
/** With what it's called, where that isn't its id. */
type Named = Row & { called?: string | null };

/** What a way in did to what it says, as done and as asked for, by the last word of its route. */
const did: Readonly<Record<string, readonly [string, string]>> = {
  contents: ["opened", "open"],
  pull: ["took messages from", "take messages from"],
  cancel: ["canceled runs, by what they hold, of", "cancel runs, by what they hold, of"],
  topics: ["set the addresses of", "set the addresses of"],
  endpoints: ["added an address to", "add an address to"],
  apps: ["added an app", "add an app"],
  keys: ["saw the signing keys", "see the signing keys"],
  rotate: ["made new signing keys", "make new signing keys"],
  "api-keys": ["made an API key", "make an API key"],
};
/** Those that are about one thing, which is only said to who may open it. */
const ofOne: Readonly<Record<string, string>> = { contents: "something", pull: "a queue", cancel: "a function", topics: "a topic", endpoints: "a topic" };

const named: Readonly<Record<string, (name: string) => string>> = {
  runs: (name) => `a run of ${name}`,
  messages: (name) => `a message for ${name.replace(/^https?:\/\//, "")}`,
  events: (name) => `an event, ${name}`,
  schedules: (name) => `the schedule ${name.replace(/^https?:\/\//, "")}`,
};

/** What it's about, and where that is: "messages/msg_1", "topics/orders". */
function thing(how: string, item: string | null, called?: string | null): { says: string; at?: Change; /** Its id, where that says nothing by itself. */ id?: string } {
  const cut = item?.indexOf("/") ?? -1;
  if (!item || cut < 0) return { says: ofOne[how] ?? "" };
  const [kind, name] = [item.slice(0, cut), item.slice(cut + 1)];
  switch (kind) {
    case "runs":
    case "messages":
    case "events":
    case "schedules":
      if (called === null) return { says: `${kind === "events" ? "an" : "a"} ${kind.slice(0, -1)} that's no longer kept`, id: name };
      return { says: called ? named[kind](called) : `${kind === "events" ? "an" : "a"} ${kind.slice(0, -1)}`, at: { place: kind, item: name }, id: name };
    case "functions":
      return { says: name, at: { place: "functions", item: name } };
    case "queues":
      return { says: name, at: { place: "messages", queue: name } };
    case "topics":
      return { says: how === "contents" ? `the addresses of ${name}` : name };
    case "apps":
      return { says: `the address of app ${name}` };
    default:
      return { says: item };
  }
}

/** A person or a roll key by name. One of the server's own keys says that it is one, or whose. */
export function nameOf({ kind, name }: Row["by"], services: Parameters<typeof keyOf>[1], viewer: Viewer) {
  if (kind === "person" && name && viewer.status === "signed_in" && name === viewer.handle) return "You";
  if (!name) return kind === "person" ? "Somebody" : "A key";
  if (kind !== "key") return name;
  const key = keyOf(name, services);
  return key.service ? `The service ${key.service}` : `The key ${key.name}`;
}
function Who({ how, item, called, count, refused, by, at }: Named) {
  const [done, asked] = did[how] ?? ["opened", "open"];
  const of = thing(how, item, called);
  const { usedBy } = useOpenCard();
  const viewer = useViewer();
  return (
    <li className="tk-run tk-line tk-who">
      <strong>{nameOf(by, usedBy, viewer)}</strong>
      <span>
        {how === "many" ? (refused ? "was refused more" : "opened more") : refused ? `wasn't allowed to ${asked} ` : `${done} `}
        {how !== "many" && 
          (of.at ? (
            <To change={of.at} title={of.id}>
              {of.says}
            </To>
          ) : (
            <span title={of.id}>{of.says}</span>
          ))}
        {count > 1 && `, ${count.toLocaleString("en-US")} times`}
      </span>
      <time>{whenExactly(at)}</time>
    </li>
  );
}

type Listed = List<Named> & { hidden: boolean };
const readOpened = (base: string, cursor?: string) =>
  callQuiet<Answer>(`${base}/opened?limit=50${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`).then((a): Listed => ({ list: a.rows.map((r) => ({ ...r, called: r.item ? a.names?.[r.item] : undefined })), more: a.next, hidden: a.items_hidden }));
/** Whether this server keeps that list. Undefined until it has said: an error says neither. */
export function useKeepsOpened(base: string) {
  const { value, error } = useKnown<Listed>(`${base}/opened`, { every: 60_000, read: () => readOpened(base) });
  if (error instanceof ApiError && error.status === 404) return false;
  return value ? true : undefined;
}
/** Everybody who opened what this server holds in the last 90 days: data, whole addresses, keys. */
export function Opened() {
  const { base } = useTasks();
  const read = (cursor?: string) => readOpened(base, cursor);
  const first = useKnown<Listed>(`${base}/opened`, { every: 30_000, read: () => read() });
  const { list, older } = usePages(`${base}/opened`, first, read);
  return (
    <div className="tk">
      <div className="tk-top">
        <h2>Opened contents</h2>
      </div>
      <Heard of={first} what="who opened something">
        {() =>
          list.length ? (
            <>
              <ul className="tk-runs">
                {list.map((r) => (
                  <Who key={r.id} {...r} />
                ))}
              </ul>
              {first.value?.hidden && <p className="tk-quiet tk-end">Which ones it was is only shown to people who may open them.</p>}
              <Older ask={older} says="Kept for 90 days." />
            </>
          ) : (
            <p className="tk-quiet tk-none">Nobody opened data, whole addresses or keys in the last 90 days.</p>
          )
        }
      </Heard>
    </div>
  );
}
