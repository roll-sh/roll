import { useMemo, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { setKnown } from "@/lib/known";
import type { Consumer } from "@/lib/queues-api";
import { call, formatBytes } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { DeleteForGood, Folded, Pick, Setting } from "../settings";
import { Button, Heard, Say } from "../states";
import { Fact, Find, Folds, One, Quiet, Split, To, upper, useDo, useMay, useWide, type Row } from "../stream/parts";
import { Back } from "../stream/topics";
import { Again } from "./again";
import { Aside, useMakeFor } from "./aside";
import { holdsFailed, queueAt, queuesPath, useBindings, useConnections, useExchanges, useLately, useOpenHost, useQueue, type Queues as All, type Whole } from "./data";
import { LastMinutes } from "./lately";
import { Messages } from "./messages";
import { NewQueue } from "./new-queue";
import { NoReader } from "./reader";
import { failsTo, keyOf } from "./route";
import { NewRoute, useUnbind } from "./routing";
import { Send } from "./send";
import { failedFrom, keptFor, listOf, many, nameOfClient, ranked, rate, standing, type Stands } from "./words";

const which = {
  all: ["All", () => true],
  stuck: ["Need somebody", (r) => !!r.how.bad],
  failed: ["Failed messages", (r) => holdsFailed(r.q) && r.q.messages_ready > 0],
  dead: ["Take failed messages", (r) => r.q.is_dlq],
  waiting: ["With messages", (r) => r.q.messages > 0],
  unread: ["Without a reader", (r) => !r.q.consumers],
  quorum: ["Quorum", (r) => r.q.type === "quorum"],
  classic: ["Classic", (r) => r.q.type === "classic"],
  stream: ["Streams", (r) => r.q.type === "stream"],
} satisfies Record<string, [string, (r: Stands) => boolean]>;
type Which = keyof typeof which;
const orders = {
  first: ["What needs you first", () => 0],
  full: ["Fullest first", (a, b) => b.q.messages - a.q.messages],
  busy: ["Busiest first", (a, b) => b.q.rates.publish + b.q.rates.deliver - a.q.rates.publish - a.q.rates.deliver],
  name: ["By name", (a, b) => a.q.name.localeCompare(b.q.name)],
} satisfies Record<string, [string, (a: Stands, b: Stands) => number]>;
type Order = keyof typeof orders;
const isWhich = (s: string | undefined): s is Which => !!s && Object.hasOwn(which, s);
const isOrder = (s: string | undefined): s is Order => !!s && Object.hasOwn(orders, s);

export function Queues() {
  const { queues } = useOpenHost();
  return <Heard of={queues} what="its queues">{(all) => <List all={all} />}</Heard>;
}

function List({ all }: { all: All }) {
  const { asked, go } = usePageAddress();
  const may = useMay();
  const wide = useWide();
  const [term, find] = useState("");
  const word = term.trim().toLowerCase();
  const show = isWhich(asked.show) ? asked.show : "all";
  const order = isOrder(asked.sort) ? asked.sort : "first";
  const stands = useMemo(() => ranked(all), [all]);
  const counts = useMemo(() => Object.fromEntries(Object.entries(which).map(([k, [, is]]) => [k, stands.filter(is).length])) as Record<Which, number>, [stands]);
  const rows = useMemo(
    () =>
      stands
        .filter((r) => which[show][1](r) && r.q.name.toLowerCase().includes(word))
        .sort(orders[order][1])
        .map(({ q, how }): Row => ({ id: q.name, name: q.name, under: how.says, end: q.type === "stream" ? `${formatCount(q.messages_ready)} kept` : q.messages_ready ? formatCount(q.messages_ready) : "", bad: how.bad })),
    [stands, show, order, word],
  );
  const open = asked.item ?? (wide ? rows[0]?.id : undefined);
  if (!all.list.length)
    return (
      <Say title="There are no queues yet" action={may.change && <NewQueue />}>
        An app that connects makes the ones it needs.
      </Say>
    );
  return (
    <Split
      what="Queues"
      rows={rows}
      at={open}
      head={
        <>
          <Find value={term} set={find} label={`Find in ${many(all.list.length, "queue")}`} />
          {may.change && <NewQueue />}
          <div className="fl-narrow">
            <Pick plain label="Which queues" value={show} options={(Object.keys(which) as Which[]).filter((k) => counts[k] || k === show).map((k) => [k, k === "all" ? "All queues" : `${which[k][0]} ${counts[k]}`] as const)} onChange={(v) => go({ show: v === "all" ? null : v, item: null }, true)} />
            <Pick plain label="Order" value={order} options={(Object.keys(orders) as Order[]).map((k) => [k, orders[k][0]] as const)} onChange={(v) => go({ sort: v === "first" ? null : v }, true)} />
          </div>
        </>
      }
      none={<Quiet>{word ? `No queue is called ${term.trim()}.` : "There's none of these."}</Quiet>}
    >
      {open && <OneQueue key={open} name={open} />}
    </Split>
  );
}

function OneQueue({ name }: { name: string }) {
  const { id } = useOpenHost();
  const heard = useQueue(id, name);
  return <One what="queue" name={name} of={heard}>{(q) => <Opened q={q} again={heard.again} />}</One>;
}

function Opened({ q, again }: { q: Whole; again: () => Promise<void> }) {
  const { id, queues, awake } = useOpenHost();
  const lately = useLately(id, q.name);
  const bindings = useBindings(id, awake);
  const may = useMay();
  const points = lately.value ?? queues.value?.lately[q.name];
  const how = standing(q, points);
  const stream = q.type === "stream";
  const from = holdsFailed(q) ? failedFrom(q.name, queues.value?.list ?? [], bindings.value) : [];
  return (
    <>
      <Back>All queues</Back>
      <header className="fl-one-head">
        <h2>{q.name}</h2>
        <div className="fl-does">
          {holdsFailed(q) && <Again q={q} heard={again} />}
          {may.change && <Send queue={q.name} />}
        </div>
      </header>
      <p className="fl-says" data-bad={how.bad ? "" : undefined}>
        {from.length && q.messages_ready ? `Couldn't be worked on in ${listOf(from)}` : how.says}.
      </p>
      {how.bad && (q.consumers ? <Quiet>They&apos;re connected and don&apos;t finish what they were given. Their logs say why.</Quiet> : <NoReader />)}
      <dl className="fl-figures">
        <Fact name={stream ? "Kept" : "Waiting"}>{formatCount(q.messages_ready)}</Fact>
        {!stream && <Fact name="Being worked on">{formatCount(q.messages_unacked)}</Fact>}
        <Fact name="Readers">{q.consumers ? formatCount(q.consumers) : "None"}</Fact>
        <Fact name="Stored">{formatBytes(Math.max(q.stored_bytes ?? 0, q.bytes))}</Fact>
      </dl>
      {!!points?.length && (
        <section>
          <div className="fl-title">
            <h3>Last 5 minutes</h3>
            {points.length > 50 && !points.some((p) => p.publish) && <span className="fl-quiet">Nothing came in</span>}
          </div>
          <LastMinutes points={points} stream={stream} />
        </section>
      )}
      <ReadBy q={q} />
      <Gets q={q} again={again} />
      {!stream && <Fails q={q} again={again} />}
      <Messages queue={q.name} waits={q.messages_ready} stream={stream} />
      <Folds>
        <Folded title="How it's made" says={upper(q.type)}>
          <Made q={q} />
        </Folded>
        {may.remove && (
          <Folded title={stream ? "Delete" : "Empty or delete"}>
            <Remove q={q} again={again} />
          </Folded>
        )}
      </Folds>
    </>
  );
}

const few = 12;
function ReadBy({ q }: { q: Whole }) {
  const { host } = useOpenHost();
  const conns = useConnections(host);
  const [all, show] = useState(false);
  const list = all ? q.consumer_details : q.consumer_details.slice(0, few);
  const says = (c: Consumer) =>
    [c.prefetch ? `${c.prefetch} at a time` : "As many as there are", !c.ack_required && "doesn't say when it's done", c.exclusive && "only it may read", c.priority && `priority ${c.priority}`, !c.active && "waits its turn"].filter(Boolean).join(", ");
  return (
    <section>
      <div className="fl-title">
        <h3>Read by</h3>
      </div>
      {list.length ? (
        <ul className="fl-lines">
          {list.map((c) => {
            const by = conns.value?.find((x) => x.id === c.connection);
            return (
              <li key={`${c.channel} ${c.consumer_tag}`}>
                <To change={{ place: "connections", item: String(c.connection) }} title={c.consumer_tag}>
                  <strong>{by ? nameOfClient(by) : c.consumer_tag}</strong>
                  <span>{by && c.consumer_tag}</span>
                  <em>{says(c)}</em>
                </To>
              </li>
            );
          })}
        </ul>
      ) : (
        <Quiet>{q.is_dlq ? "Nobody. Failed messages wait here until somebody sends them again." : "Nobody is connected to it."}</Quiet>
      )}
      {q.consumer_details.length > few && (
        <button className="rp-place fl-rest" onClick={() => show(!all)}>
          {all ? "Show fewer" : `${q.consumer_details.length - few} more`}
        </button>
      )}
    </section>
  );
}

/** What's routed to it. Its own name is always one. */
function Gets({ q, again }: { q: Whole; again: () => Promise<void> }) {
  const { id, awake } = useOpenHost();
  const may = useMay();
  const unbind = useUnbind(again);
  const exchanges = useExchanges(id, awake).value;
  const [all, show] = useState(false);
  const own = q.bindings.filter((b) => b.source);
  const list = all ? own : own.slice(0, few);
  return (
    <section>
      <div className="fl-title">
        <h3>Gets</h3>
        {may.change && <NewRoute to={q.name} again={again} />}
      </div>
      {list.length > 0 && (
        <ul className="fl-lines">
          {list.map((b) => (
            <li key={`${b.source} ${b.routing_key} ${JSON.stringify(b.arguments)}`}>
              <div>
                <strong>{keyOf(b, exchanges?.find((x) => x.name === b.source))}</strong>
                <span>
                  from <To change={{ place: "routing", item: b.source }}>{b.source}</To>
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
      )}
      {own.length > few && (
        <button className="rp-place fl-rest" onClick={() => show(!all)}>
          {all ? "Show fewer" : `${own.length - few} more`}
        </button>
      )}
      {unbind.wrong && <Quiet bad>{unbind.wrong}</Quiet>}
      <Quiet>{own.length ? "And whatever is sent straight to its name." : "Only what's sent straight to its name. No exchange has a route to it."}</Quiet>
    </section>
  );
}

/** What becomes of a message that can't be worked on. */
function Fails({ q, again }: { q: Whole; again: () => Promise<void> }) {
  const { id, queues, awake } = useOpenHost();
  const may = useMay();
  const { make, after } = useMakeFor(q, again);
  const { busy, wrong, run } = useDo();
  const bindings = useBindings(id, awake);
  const exchanges = useExchanges(id, awake);
  const e = q.effective;
  const to = failsTo(q, e?.dead_letter_routing_key ?? null, exchanges.value ?? [], bindings.value ?? []);
  const there = to?.queues.map((name) => ({ name, q: queues.value?.list.find((x) => x.name === name) })) ?? [];
  if (to && !to.queues.length && to.exchange && !bindings.value) return null;
  const tries = e?.delivery_limit;
  const flow = e?.overflow.replace(/[^a-z]/g, "");
  const cases = [
    "its app refuses it",
    tries && `it was tried ${many(tries, "time")}`,
    e?.message_ttl != null && `it waited for ${keptFor(e.message_ttl)}`,
    (e?.max_length != null || e?.max_length_bytes != null) && flow !== "rejectpublish" && "the queue is full",
  ].filter(Boolean);
  const when = `When ${cases.slice(0, -1).join(", ")}${cases.length > 1 ? " or " : ""}${cases.at(-1)}`;
  return (
    <section>
      <div className="fl-title">
        <h3>When a message fails</h3>
        {!to && !q.is_dlq && <Aside q={q} again={again} />}
      </div>
      {there.length ? (
        <>
          <ul className="fl-lines">
            {there.map(({ name, q }) => (
              <li key={name}>
                {q || !queues.value ? (
                  <To change={{ place: "queues", item: name }}>
                    <strong>{name}</strong>
                    <span>{to!.exchange && `through ${to!.exchange}`}</span>
                    <em>{q && (q.messages_ready ? `${formatCount(q.messages_ready)} there` : "Empty")}</em>
                  </To>
                ) : (
                  <div>
                    <strong>{name}</strong>
                    <span data-bad="">Not there, so they&apos;re lost</span>
                    {may.change && (
                      <button className="rp-place fl-off" disabled={!!busy} onClick={() => void run("make", "It wasn't made", () => make(name).then(after))}>
                        {busy ? "Making it…" : "Make it"}
                      </button>
                    )}
                  </div>
                )}
              </li>
            ))}
          </ul>
          <Quiet>{when}.</Quiet>
          {wrong && <Quiet bad>{wrong}</Quiet>}
        </>
      ) : (
        <Quiet>
          {when}, it&apos;s deleted. {!to ? (
            "This queue has no other to put it in."
          ) : to.exchange ? (
            <>
              {to.exchange} has no queue for it. <To change={{ place: "routing", item: to.exchange }}>Give it a route</To>
            </>
          ) : (
            "No queue is called like its key."
          )}
        </Quiet>
      )}
    </section>
  );
}

const flows: Record<string, string> = { drophead: "The oldest goes", rejectpublish: "New ones are refused", rejectpublishdlx: "New ones are refused and count as failed" };
const yes = (v: boolean) => (v ? "Yes" : "No");
function Made({ q }: { q: Whole }) {
  const e = q.effective;
  const own = Object.entries(q.arguments).filter(([k]) => k !== "x-queue-type");
  return (
    <dl className="fl-facts">
      <Fact name="Kind">{upper(q.type)}</Fact>
      {q.policy && (
        <Fact name="Rule">
          <To change={{ place: "settings", item: "rules" }}>{q.policy}</To>
        </Fact>
      )}
      {e?.message_ttl != null && <Fact name="A message is kept">{keptFor(e.message_ttl)}</Fact>}
      {e?.max_length != null && <Fact name="At most">{many(e.max_length, "message")}</Fact>}
      {e?.max_length_bytes != null && <Fact name="At most stored">{formatBytes(e.max_length_bytes)}</Fact>}
      {(e?.max_length != null || e?.max_length_bytes != null) && <Fact name="When it's full">{flows[e.overflow.replace(/[^a-z]/g, "")] ?? e.overflow}</Fact>}
      {e?.expires != null && <Fact name="Deleted when unused for">{keptFor(e.expires)}</Fact>}
      {e?.max_priority != null && <Fact name="Priorities">0 to {e.max_priority}</Fact>}
      {e?.single_active_consumer && <Fact name="Readers">One at a time</Fact>}
      <Fact name="Kept when the server restarts">{yes(q.durable)}</Fact>
      {q.auto_delete && <Fact name="Gone when its last reader leaves">Yes</Fact>}
      {q.exclusive && <Fact name="Only for one connection">Yes, and gone with it</Fact>}
      {q.first_offset !== undefined && q.next_offset !== undefined && (
        <Fact name="Offsets">
          {q.first_offset.toLocaleString("en-US")} to {q.next_offset.toLocaleString("en-US")}
        </Fact>
      )}
      {q.type !== "stream" && <Fact name="Failed so far">{formatCount(q.dead_lettered)}</Fact>}
      {q.type !== "stream" && <Fact name="Given out again">{q.rates.redeliver ? `${rate(q.rates.redeliver)} a second` : "None right now"}</Fact>}
      {own.map(([k, v]) => (
        <Fact key={k} name={k}>
          <code>{typeof v === "string" ? v || '""' : JSON.stringify(v)}</code>
        </Fact>
      ))}
    </dl>
  );
}

function Remove({ q, again }: { q: Whole; again: () => Promise<void> }) {
  const { id, queues } = useOpenHost();
  const { go } = usePageAddress();
  const { busy, wrong, run } = useDo();
  const [done, say] = useState("");
  const n = q.messages_ready;
  const uses = queues.value ? failedFrom(q.name, queues.value.list) : [];
  const empty = async () => {
    if (!(await confirmAction(`Delete ${n === 1 ? "the one message" : `all ${n.toLocaleString("en-US")} messages`} waiting in ${q.name}? Those that are being worked on stay. It can't be undone.`, { action: "Delete them", danger: true }))) return;
    void run("empty", "Nothing was deleted", async () => {
      const { purged } = await call<{ purged: number }>("POST", `${queueAt(id, q.name)}/purge`);
      say(`${many(purged, "message")} deleted.`);
      await Promise.all([again(), queues.again()]);
    });
  };
  return (
    <div className="fl-rules">
      {q.type !== "stream" && (
        <Setting
          name="Empty it"
          hint={n ? `Deletes the ${n === 1 ? "message" : `${formatCount(n)} messages`} waiting. The queue stays.` : "Nothing waits in it."}
          control={
            <Button disabled={!n || !!busy} onClick={() => void empty()}>
              {busy ? "Deleting…" : "Delete its messages"}
            </Button>
          }
        />
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
      {done && !wrong && <p className="fl-quiet" role="status">{done}</p>}
      <DeleteForGood
        name={q.name}
        what="queue"
        says={`Its messages and its routes go.${uses.length ? ` Failed messages of ${listOf(uses)} are lost from then on.` : ""}`}
        done={async () => {
          await call("DELETE", queueAt(id, q.name));
          go({ item: null }, true);
          setKnown<All>(queuesPath(id), (was) => ({ ...was, list: was.list.filter((o) => o.name !== q.name) }));
          void queues.again();
        }}
      />
    </div>
  );
}
