import { useId, useMemo, useState } from "react";
import { Plus } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { setKnown } from "@/lib/known";
import type { Binding } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Choice, DeleteForGood, Folded, Pick } from "../settings";
import { Button, Heard, Say } from "../states";
import { Fact, Find, Folds, Quiet, Split, To, useDo, useMay, useWide, type Row } from "../stream/parts";
import { Back } from "../stream/topics";
import { QueueField } from "./again";
import { at, exchangesPath, useBindings, useExchanges, useOpenHost, type Exchange } from "./data";
import { keyOf, kindOf, lands, takes } from "./route";
import { Send } from "./send";
import { TableField, tableOf } from "./table";
import { listOf, many, rate } from "./words";

/** How each kind of exchange chooses, for people who don't know its name. */
const kinds = {
  topic: ["Pattern", "To the queues whose pattern fits its key"],
  direct: ["Exact key", "To the queues with exactly its key"],
  fanout: ["Everything", "To every queue, whatever its key"],
  headers: ["Headers", "To the queues whose headers fit"],
  "x-delayed-message": ["After a delay", "It waits first, then goes on"],
} as const;
type Kind = keyof typeof kinds;
const isKind = (s: string): s is Kind => s in kinds;
const kindName = (x: Exchange) => (isKind(x.type) ? kinds[x.type][0] : x.type);
/** RabbitMQ makes these in every host. */
const builtIn = (x: Exchange) => x.name === "" || x.name.startsWith("amq.");
/** The address has no word for the one without a name. */
const plain = "(default)";
const titled = (name: string) => name || "Without an exchange";
const bindingsPath = (id: string) => `${at(id)}/bindings`;
const same = (a: Binding, b: Binding) => a.source === b.source && a.destination === b.destination && a.destination_type === b.destination_type && a.routing_key === b.routing_key && JSON.stringify(a.arguments) === JSON.stringify(b.arguments);

export function Routing() {
  const { id, awake } = useOpenHost();
  const exchanges = useExchanges(id, awake);
  return <Heard of={exchanges} what="its exchanges">{(all) => <List all={all} />}</Heard>;
}

function List({ all }: { all: readonly Exchange[] }) {
  const { asked, go } = usePageAddress();
  const may = useMay();
  const wide = useWide();
  const [term, find] = useState("");
  const word = term.trim().toLowerCase();
  const every = asked.show === "all";
  const own = all.filter((x) => !builtIn(x) || (x.name && x.bindings > 0));
  const shown = every || asked.item === plain ? all : own;
  const rows = useMemo(
    () => shown.filter((x) => x.name.toLowerCase().includes(word)).map((x): Row => ({ id: x.name || plain, name: titled(x.name), under: x.name ? `${kindName(x)}, ${many(x.bindings, "route")}` : "Straight to a queue, by its name", end: x.rates.publish_in ? `${rate(x.rates.publish_in)} / sec` : "" })),
    [shown, word],
  );
  const open = asked.item ?? (wide ? rows[0]?.id : undefined);
  const it = all.find((x) => (x.name || plain) === open);
  const toggle = (
    <button className="rp-place" aria-pressed={every} onClick={() => go({ show: every ? null : "all", item: null }, true)}>
      {every ? "Hide the built-in ones" : `Show ${all.length - own.length} built-in ones`}
    </button>
  );
  if (!shown.length)
    return (
      <Say title="Messages go straight to their queues" action={may.change ? <NewExchange /> : toggle}>
        An exchange sends one message to several queues, by its key.
      </Say>
    );
  return (
    <Split
      what="Exchanges"
      rows={rows}
      at={open}
      head={
        <>
          <Find value={term} set={find} label="Find by name" />
          {may.change && <NewExchange />}
          <div className="fl-narrow">{toggle}</div>
        </>
      }
      none={<Quiet>No exchange is called {term.trim()}.</Quiet>}
    >
      {open && (it ? <One key={open} x={it} all={all} /> : <Quiet>There&apos;s no exchange called {open} any more.</Quiet>)}
    </Split>
  );
}

function One({ x, all }: { x: Exchange; all: readonly Exchange[] }) {
  const { id, awake } = useOpenHost();
  const { go } = usePageAddress();
  const may = useMay();
  const heard = useBindings(id, awake);
  const exchanges = useExchanges(id, awake);
  const other = x.arguments["alternate-exchange"];
  const kind = kindOf(x);
  const more = Object.entries(x.arguments).filter(([k]) => k !== "alternate-exchange" && k !== "x-delayed-type");
  return (
    <>
      <Back>All exchanges</Back>
      <header className="fl-one-head">
        <h2>{titled(x.name)}</h2>
        {may.change && x.name && !x.internal && <Send exchange={x.name} />}
      </header>
      <p className="fl-says">{x.name ? `${isKind(x.type) ? kinds[x.type][1] : `An exchange of the kind ${x.type}`}${x.type === "x-delayed-message" && isKind(kind) ? ` ${kinds[kind][1].toLowerCase()}` : ""}.` : "A message sent without an exchange goes to the queue that's called like its key."}</p>
      <dl className="fl-figures">
        <Fact name="In / sec">{rate(x.rates.publish_in)}</Fact>
        <Fact name="Out / sec">{rate(x.rates.publish_out)}</Fact>
        {x.name && <Fact name="Routes">{formatCount(x.bindings)}</Fact>}
      </dl>
      {x.name && <Heard of={heard} what="its routes">{(b) => <Routes x={x} all={all} bindings={b} again={() => Promise.all([heard.again(), exchanges.again()]).then(() => {})} />}</Heard>}
      {x.name && (
        <Folds>
          <Folded title="How it's made" says={kindName(x)}>
            <dl className="fl-facts">
              <Fact name="Kind">{x.type}</Fact>
              {x.type === "x-delayed-message" && <Fact name="After the delay">{kind}</Fact>}
              <Fact name="What no route takes">{typeof other === "string" ? <To change={{ place: "routing", item: other }}>Goes to {other}</To> : "Is dropped"}</Fact>
              {x.policy && (
                <Fact name="Rule">
                  <To change={{ place: "settings", item: "rules" }}>{x.policy}</To>
                </Fact>
              )}
              <Fact name="Kept when the server restarts">{x.durable ? "Yes" : "No"}</Fact>
              {x.auto_delete && <Fact name="Gone with its last route">Yes</Fact>}
              {x.internal && <Fact name="Apps can send to it">No, only other exchanges</Fact>}
              {more.map(([k, v]) => (
                <Fact key={k} name={k}>
                  <code>{JSON.stringify(v)}</code>
                </Fact>
              ))}
            </dl>
          </Folded>
          {may.remove && !builtIn(x) && (
            <Folded title="Delete">
              <DeleteForGood
                name={x.name}
                what="exchange"
                says="Its routes go with it, and sending to it fails from then on. The queues and their messages stay."
                done={async () => {
                  await call("DELETE", `${at(id)}/exchanges/${encodeURIComponent(x.name)}`);
                  go({ item: null }, true);
                  setKnown<Exchange[]>(exchangesPath(id), (l) => l.filter((o) => o.name !== x.name));
                  void exchanges.again();
                }}
              />
            </Folded>
          )}
        </Folds>
      )}
    </>
  );
}

/** As many as fit on a screen as a picture. More of them are a list to look through. */
const drawn = 14;
function Routes({ x, all, bindings, again }: { x: Exchange; all: readonly Exchange[]; bindings: readonly Binding[]; again: () => Promise<void> }) {
  const may = useMay();
  const kind = kindOf(x);
  const own = useMemo(() => bindings.filter((b) => b.source === x.name), [bindings, x.name]);
  const byKey = kind === "topic" || kind === "direct";
  const [key, ask] = useState("");
  const [to, pick] = useState("");
  const said = useId();
  const hit = useMemo(() => (key && byKey ? lands(x.name, key, all, bindings) : null), [key, byKey, x.name, all, bindings]);
  const keys = [...new Set(own.map((b) => b.routing_key))];
  const ends = [...new Set(own.map((b) => b.destination))];
  const few = byKey && keys.length <= drawn && ends.length <= drawn;
  const lit = (b: Binding) => (to ? b.destination === to : !!key && takes(kind, b, key));
  return (
    <section>
      <div className="fl-title">
        <h3>Where messages go</h3>
        {may.change && <NewRoute from={x.name} again={again} />}
      </div>
      {!own.length ? (
        <Quiet>It has no route yet, so {typeof x.arguments["alternate-exchange"] === "string" ? `everything sent to it goes to ${x.arguments["alternate-exchange"]}` : "what's sent to it is dropped"}.</Quiet>
      ) : (
        <>
          {byKey && (
            <div className="fl-try">
              <label>
                <span>A message sent as</span>
                <input
                  className="ls-text"
                  value={key}
                  onChange={(e) => {
                    ask(e.target.value.trim());
                    pick("");
                  }}
                  placeholder={(keys.find((k) => k && !/[*#]/.test(k)) ?? "order.paid") + ""}
                  autoComplete="off"
                  spellCheck={false}
                  aria-describedby={said}
                />
              </label>
              <p id={said} role="status">
                {to ? (
                  <>
                    <b>{to}</b> gets {many(own.filter(lit).length, "key")}
                  </>
                ) : hit ? (
                  hit.queues.length ? (
                    <>
                      lands in <b>{listOf(hit.queues, 1).replace(" and ", hit.queues.length === 1 ? " " : " and ")}</b>
                    </>
                  ) : hit.unsure ? (
                    "goes on by its headers"
                  ) : (
                    "fits no route, so it's dropped"
                  )
                ) : (
                  "Type a key, or press one to see where it goes"
                )}
              </p>
            </div>
          )}
          {few && (
            <Picture
              keys={keys}
              ends={ends}
              own={own}
              lit={lit}
              any={!!key || !!to}
              press={(k) => {
                ask(k === key ? "" : k);
                pick("");
              }}
              pick={(q) => {
                pick(q === to ? "" : q);
                ask("");
              }}
            />
          )}
          {few ? (
            <Folded title="All routes" says={own.length}>
              <Lines x={x} list={own} again={again} />
            </Folded>
          ) : (
            <Lines x={x} list={own} again={again} finds />
          )}
        </>
      )}
    </section>
  );
}

type Drawing = { keys: string[]; ends: string[]; own: readonly Binding[]; lit: (b: Binding) => boolean; any: boolean; press: (key: string) => void; pick: (to: string) => void };
/** Every key on the left, every queue on the right, and what connects them. Counted in rows: how tall one is, the styles say. */
function Picture({ keys, ends, own, lit, any, press, pick }: Drawing) {
  const high = Math.max(keys.length, ends.length);
  const [left, right] = [(high - keys.length) / 2, (high - ends.length) / 2];
  const hit = own.filter(lit);
  const curve = (b: Binding) => {
    const [y, z] = [left + keys.indexOf(b.routing_key) + 0.5, right + ends.indexOf(b.destination) + 0.5];
    return `M0 ${y}C45 ${y} 55 ${z} 100 ${z}`;
  };
  const pad = (n: number) => ({ paddingTop: `calc(var(--tall) * ${n})` });
  return (
    <div className="fl-routes" data-any={any || undefined}>
      <div style={pad(left)}>
        {keys.map((k) => (
          <button key={k} data-on={hit.some((b) => b.routing_key === k) || undefined} onClick={() => press(k)}>
            <code>{k || "No key"}</code>
          </button>
        ))}
      </div>
      <svg viewBox={`0 0 100 ${high}`} style={{ height: `calc(var(--tall) * ${high})` }} preserveAspectRatio="none" aria-hidden>
        {[...own].sort((a, b) => Number(lit(a)) - Number(lit(b))).map((b, i) => (
          <path key={i} d={curve(b)} data-on={lit(b) || undefined} vectorEffect="non-scaling-stroke" />
        ))}
      </svg>
      <div style={pad(right)}>
        {ends.map((q) => (
          <button key={q} data-on={hit.some((b) => b.destination === q) || undefined} onClick={() => pick(q)}>
            <span>{q}</span>
          </button>
        ))}
      </div>
    </div>
  );
}

const page = 60;
function Lines({ x, list, again, finds }: { x: Exchange; list: readonly Binding[]; again: () => Promise<void>; finds?: boolean }) {
  const may = useMay();
  const unbind = useUnbind(again);
  const [term, find] = useState("");
  const [n, more] = useState(page);
  const word = term.trim().toLowerCase();
  const found = word ? list.filter((b) => `${b.routing_key} ${b.destination}`.toLowerCase().includes(word)) : list;
  return (
    <>
      {finds && list.length > 8 && (
        <div className="fl-bar">
          <Find value={term} set={find} label={`Find in ${many(list.length, "route")}`} />
        </div>
      )}
      <ul className="fl-lines">
        {found.slice(0, n).map((b) => (
          <li key={`${b.routing_key} ${b.destination_type} ${b.destination} ${JSON.stringify(b.arguments)}`}>
            <div>
              <strong>{keyOf(b, x)}</strong>
              <span>
                to <To change={b.destination_type === "queue" ? { place: "queues", item: b.destination } : { place: "routing", item: b.destination }}>{b.destination}</To>
                {b.destination_type === "exchange" && ", an exchange"}
                {Object.keys(b.arguments).length > 0 && `, ${Object.entries(b.arguments).map(([k, v]) => (k === "x-match" ? `${v} of them` : `${k} = ${v}`)).join(", ")}`}
              </span>
              {may.remove && (
                <button className="rp-place fl-off" onClick={() => void unbind.run(b)}>
                  Remove
                </button>
              )}
            </div>
          </li>
        ))}
      </ul>
      {!found.length && <Quiet>No route has that in it.</Quiet>}
      {found.length > n && (
        <button className="rp-place fl-rest" onClick={() => more(n + page)}>
          {many(found.length - n, "more route")}
        </button>
      )}
      {unbind.wrong && <Quiet bad>{unbind.wrong}</Quiet>}
    </>
  );
}

/** Takes a route away, once it's sure. */
export function useUnbind(again: () => Promise<void>) {
  const { id } = useOpenHost();
  const { wrong, run } = useDo();
  return {
    wrong,
    run: async (b: Binding) => {
      if (!(await confirmAction(`Stop sending ${b.routing_key || "messages"} from ${b.source} to ${b.destination}? New ones don't arrive there from then on. What's there stays.`, { action: "Remove the route", danger: true }))) return;
      await run("off", "The route is still there", async () => {
        await call("DELETE", `${at(id)}/bindings`, b);
        setKnown<Binding[]>(bindingsPath(id), (l) => l.filter((o) => !same(o, b)));
        await again();
      });
    },
  };
}

/** A route from an exchange to a queue. The end it's opened at is given, the other is asked for. */
export function NewRoute({ from, to, again }: { from?: string; to?: string; again: () => Promise<void> }) {
  const [open, show] = useState(false);
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place">
        <Plus />
        New route
      </PopoverTrigger>
      <PopoverPopup align="end" className="fl-pop">
        <RouteForm from={from} to={to} again={again} close={() => show(false)} />
      </PopoverPopup>
    </Popover>
  );
}
function RouteForm({ from, to, again, close }: { from?: string; to?: string; again: () => Promise<void>; close: () => void }) {
  const { id, awake } = useOpenHost();
  const exchanges = useExchanges(id, awake);
  const all = exchanges.value?.filter((x) => x.name) ?? [];
  const [picked, start] = useState(from);
  const [type, goes] = useState<Binding["destination_type"]>("queue");
  const [end, set] = useState(to ?? "");
  const [key, name] = useState("");
  const [match, mode] = useState<"all" | "any">("all");
  const [text, say] = useState("");
  const { busy, wrong, run } = useDo();
  // The one that has most of them, else the first.
  const source = picked ?? [...all].sort((a, b) => Number(builtIn(a)) - Number(builtIn(b)) || b.bindings - a.bindings)[0]?.name ?? "";
  const x = all.find((x) => x.name === source);
  const kind = x ? kindOf(x) : "topic";
  const { table, wrong: not } = tableOf(text);
  const args = kind === "headers" ? { "x-match": match, ...table } : table;
  const add = () =>
    run("add", "It wasn't added", async () => {
      const b: Binding = { source, destination: end, destination_type: type, routing_key: kind === "fanout" || kind === "headers" ? "" : key, arguments: args };
      await call("POST", `${at(id)}/bindings`, b);
      setKnown<Binding[]>(bindingsPath(id), (l) => [...l.filter((o) => !same(o, b)), b]);
      close();
      await again();
    });
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void add();
      }}
    >
      {!from && (
        <div className="fl-field">
          <span>From</span>
          <Pick label="Exchange" value={source} options={all.map((x) => [x.name, x.name] as const)} onChange={start} />
        </div>
      )}
      {(kind === "topic" || kind === "direct") && (
        <label className="fl-field">
          <span>Messages sent as</span>
          <input className="ls-text" autoFocus value={key} onChange={(e) => name(e.target.value.trim())} placeholder={kind === "topic" ? "order.*" : "order.paid"} autoComplete="off" spellCheck={false} />
          {kind === "topic" && <small>* stands for one word between dots, # for any number of them.{!key && " Left empty, it takes only those sent as nothing."}</small>}
        </label>
      )}
      {kind === "headers" && (
        <>
          <TableField name="With these headers" value={text} set={say} placeholder="country: hu" />
          <Choice
            label="How many of them"
            value={match}
            options={[
              ["all", "All of them"],
              ["any", "Any of them"],
            ]}
            onChange={mode}
          />
        </>
      )}
      {!to && (
        <div className="fl-field">
          <span>Go to</span>
          <Choice
            label="Go to"
            value={type}
            options={[
              ["queue", "A queue"],
              ["exchange", "An exchange"],
            ]}
            onChange={(t) => {
              goes(t);
              set("");
            }}
          />
          {type === "queue" ? <QueueField value={end} set={set} label="Which queue" /> : <Pick label="Which exchange" value={end || "Choose one"} options={all.filter((o) => o.name !== source).map((o) => [o.name, o.name] as const)} onChange={set} />}
        </div>
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <Button type="submit" data-main="" disabled={!source || !end || !!not || !!busy}>
        {busy ? "Adding…" : "Add the route"}
      </Button>
    </form>
  );
}

function NewExchange() {
  const [open, show] = useState(false);
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-button">
        <Plus />
        New exchange
      </PopoverTrigger>
      <PopoverPopup align="start" className="fl-pop">
        <ExchangeForm close={() => show(false)} />
      </PopoverPopup>
    </Popover>
  );
}
function ExchangeForm({ close }: { close: () => void }) {
  const { id, awake } = useOpenHost();
  const { go } = usePageAddress();
  const exchanges = useExchanges(id, awake);
  const all = exchanges.value ?? [];
  const [name, call_] = useState("");
  const [type, kind] = useState<Kind>("topic");
  const [then, after] = useState<Exclude<Kind, "x-delayed-message">>("direct");
  const [other, spill] = useState("");
  const [flags, flag] = useState({ temporary: false, ends: false, internal: false });
  const { busy, wrong, run } = useDo();
  const taken = !!name && all.some((x) => x.name === name);
  const make = () =>
    run("make", "It wasn't made", async () => {
      const made = { name, type, durable: !flags.temporary, auto_delete: flags.ends, internal: flags.internal, arguments: { ...(other && { "alternate-exchange": other }), ...(type === "x-delayed-message" && { "x-delayed-type": then }) } };
      await call("POST", exchangesPath(id), made);
      setKnown<Exchange[]>(exchangesPath(id), (l) => [...l.filter((x) => x.name !== name), { ...made, vhost: id, bindings: 0, rates: { publish_in: 0, publish_out: 0 } }]);
      close();
      go({ place: "routing", item: name });
      void exchanges.again();
    });
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void make();
      }}
    >
      <label className="fl-field">
        <span>Name</span>
        <input className="ls-text" autoFocus value={name} onChange={(e) => call_(e.target.value.trim())} placeholder="shop" autoComplete="off" spellCheck={false} aria-invalid={taken} aria-describedby={taken ? "fl-exchange-taken" : undefined} />
        {taken && (
          <small id="fl-exchange-taken" data-bad="">
            There&apos;s an exchange called that already
          </small>
        )}
      </label>
      <div className="fl-field">
        <span>Where a message goes</span>
        <Pick label="Where a message goes" value={type} options={(Object.keys(kinds) as Kind[]).map((k) => [k, kinds[k][1]] as const)} onChange={kind} />
        {type === "x-delayed-message" && <Pick label="After the delay" value={then} options={(["direct", "topic", "fanout", "headers"] as const).map((k) => [k, kinds[k][1]] as const)} onChange={after} />}
        {type === "x-delayed-message" && <small>How long it waits is in the message, as the header x-delay in milliseconds. Not dependable yet: a message can arrive more than once or not at all.</small>}
      </div>
      <div className="fl-field">
        <span>What no route takes</span>
        <Pick label="What no route takes" value={other} options={[["", "Drop it"] as const, ...all.filter((x) => x.name && x.name !== name && !x.name.startsWith("amq.")).map((x) => [x.name, `Send it to ${x.name}`] as const)]} onChange={spill} />
      </div>
      <Folded title="More">
        <div className="fl-fields">
          {(
            [
              ["temporary", "Gone when the server restarts"],
              ["ends", "Gone with its last route"],
              ["internal", "Only other exchanges may send to it"],
            ] as const
          ).map(([k, words]) => (
            <div className="fl-switch" key={k}>
              <span>{words}</span>
              <Switch checked={flags[k]} onCheckedChange={(v) => flag({ ...flags, [k]: v })} aria-label={words} />
            </div>
          ))}
        </div>
      </Folded>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <Button type="submit" data-main="" disabled={!name || taken || !!busy}>
        {busy ? "Making it…" : "Make the exchange"}
      </Button>
    </form>
  );
}
