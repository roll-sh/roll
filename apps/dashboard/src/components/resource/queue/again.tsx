import { useId, useState } from "react";
import { RotateCcw } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { formatCount } from "@/lib/format-count";
import { setKnown } from "@/lib/known";
import type { Queue, Replayed } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { Amount, Pick } from "../settings";
import { Button } from "../states";
import { NotYours, Quiet, useDo, useMay } from "../stream/parts";
import { queueAt, queuesPath, useBindings, useOpenHost, type Queues } from "./data";
import { failedFrom, many } from "./words";

type Left = Replayed["left"][number];
type Target = { target_exchange?: string; target_routing_key?: string };
/** What was sent, what couldn't go, and what wasn't tried after that. */
export type Went = { went: number; stayed: number; untried: number; left: readonly Left[]; more: boolean; /** The queue went away in the middle. */ lost?: boolean };
/** The server sends about a hundred a second, and the button says how far it is after each call. */
const most = 200;

/** Sends failed messages again, a call at a time. It stops after one with some that can't go: tried twice, a message can arrive twice. */
export async function sendAgain(ask: (body: object) => Promise<Replayed>, n: number, target: Target, heard: (went: number) => void = () => {}): Promise<Went> {
  let went = 0;
  while (went < n) {
    const a = await ask({ count: Math.min(n - went, most), ...target });
    went += a.replayed;
    heard(went);
    if (a.skipped || a.stopped) return { went, stayed: a.skipped, untried: Math.max(0, n - went - a.skipped), left: a.left ?? [], more: !!a.left_more, lost: a.stopped === "unreachable" };
    if (!a.replayed) break;
  }
  return { went, stayed: 0, untried: 0, left: [], more: false };
}
const why: Record<Left["why"], (n: number, x: string | null) => string> = {
  no_origin: (n) => (n === 1 ? "1 doesn't say where it was first sent." : `${formatCount(n)} don't say where they were first sent.`),
  unroutable: (n, x) => `${has(n)} no queue to go to: ${x ? `nothing in ${x} takes ${n === 1 ? "its key" : "their keys"} now` : `the one ${n === 1 ? "it was" : "they were"} sent to is gone`}.`,
  no_exchange: (n, x) => `${has(n)} nowhere to go: the exchange ${x ?? (n === 1 ? "it came through" : "they came through")} is gone.`,
  unconfirmed: (n) => `${n === 1 ? "1 may have arrived: nobody confirmed it" : `${formatCount(n)} may have arrived: nobody confirmed them`} in time. Sent again, ${n === 1 ? "it" : "they"} can arrive twice.`,
  refused: (n) => `${n === 1 ? "1 was" : `${formatCount(n)} were`} refused by a queue.`,
};
const has = (n: number) => (n === 1 ? "1 has" : `${formatCount(n)} have`);
function reasons({ left, more, stayed, lost }: Went) {
  const groups = new Map<string, Left[]>();
  for (const l of left) groups.set(`${l.why} ${l.exchange}`, [...(groups.get(`${l.why} ${l.exchange}`) ?? []), l]);
  const some = more ? [`${formatCount(stayed)} couldn't go. These are the first ${left.length}.`] : stayed && !left.length ? [`${formatCount(stayed)} couldn't go.`] : [];
  return [...some, ...[...groups.values()].map((g) => why[g[0].why](g.length, g[0].exchange)), ...(lost ? ["Then the queue couldn't be reached any more."] : [])];
}

const first = "\0first";
const other = "\0other";
const exchange = "\0exchange";
/** The button on whatever holds failed messages. The second press sends them. */
export function Again({ q, say, heard }: { q: Queue; /** Where the button goes with its queue: hears what was done. */ say?: (done: string) => void; /** Its queue is open: reads it again. */ heard?: () => Promise<void> }) {
  const [open, show] = useState(false);
  const may = useMay();
  if (!may.change || (!q.messages_ready && !open)) return null;
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-button">
        <RotateCcw />
        Send again
      </PopoverTrigger>
      <PopoverPopup align="end" className="fl-pop">
        <Where q={q} say={say} heard={heard} close={() => show(false)} />
      </PopoverPopup>
    </Popover>
  );
}
function Where({ q, say: tell, heard, close }: { q: Queue; say?: (done: string) => void; heard?: () => Promise<void>; close: () => void }) {
  const { id, queues, awake } = useOpenHost();
  const bindings = useBindings(id, awake);
  const from = failedFrom(q.name, queues.value?.list ?? [], bindings.value);
  const [picked, pick] = useState<string>();
  const [queue, setQueue] = useState("");
  const [by, setBy] = useState({ exchange: "", key: "" });
  const [only, count] = useState<number | null>(null);
  const [so, say] = useState(0);
  const [went, end] = useState<Went>();
  const { busy, wrong, run } = useDo();
  // Anywhere but back takes them out of this queue for good, as emptying it does.
  const { remove } = useMay();
  // Back to the queue it failed in, and to no other that got it the first time and was done with it.
  const to = picked ?? (from.length === 1 ? from[0] : first);
  const target: Target | null = to === first ? {} : to === other ? (queue ? { target_exchange: "", target_routing_key: queue } : null) : to === exchange ? (by.exchange ? { target_exchange: by.exchange, target_routing_key: by.key } : null) : { target_exchange: "", target_routing_key: to };
  const n = Math.min(only ?? Infinity, q.messages_ready);
  const stuck = !!went?.stayed;
  const send = () =>
    run("send", "They weren't sent", async () => {
      say(0);
      const seqs = went?.left.length ? { seqs: went.left.map((l) => l.seq) } : {};
      const done = await sendAgain((body) => call<Replayed>("POST", `${queueAt(id, q.name)}/replay`, { ...body, ...seqs }), seqs.seqs?.length ?? (stuck ? went.stayed : n), target!, say);
      end({ ...done, went: done.went + (went?.went ?? 0) });
      if (!done.stayed) tell?.(`${many(done.went, "message")} sent again`);
      setKnown<Queues>(queuesPath(id), (was) => ({ ...was, list: was.list.map((o) => (o.name === q.name ? { ...o, messages: o.messages - done.went, messages_ready: Math.max(0, o.messages_ready - done.went) } : o)) }));
      // The same way again would only count as another try of those that stayed.
      if (done.stayed && remove) pick(other);
      void Promise.all([heard?.(), queues.again()]);
    });
  if (stuck && !remove)
    return (
      <div className="fl-pop-done" role="status">
        <div>
          <strong>{went.went ? `${many(went.went, "message")} sent again` : "None was sent"}</strong>
          {reasons(went).map((r) => (
            <Quiet key={r}>{r}</Quiet>
          ))}
          <NotYours>choose another queue</NotYours>
        </div>
        <Button onClick={close}>Done</Button>
      </div>
    );
  if (went && !went.stayed)
    return (
      <div className="fl-pop-done" role="status">
        <div>
          <strong>{went.went ? `${many(went.went, "message")} sent again` : "There was nothing left to send"}</strong>
          {went.lost && <Quiet bad>Then the queue couldn&apos;t be reached any more.</Quiet>}
          {q.messages_ready > 0 && <Quiet>{many(q.messages_ready, "message")} still here</Quiet>}
        </div>
        <Button onClick={close}>Done</Button>
      </div>
    );
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      {stuck ? (
        <div className="fl-field" role="status">
          <span>{went.went ? `${many(went.went, "message")} sent again` : "None was sent"}</span>
          {reasons(went).map((r) => (
            <small key={r}>{r}</small>
          ))}
          <small>
            {went.stayed === 1 ? "It's" : went.stayed === 2 ? "Both are" : `All ${formatCount(went.stayed)} are`} still here. Say where {went.stayed === 1 ? "it" : "they"} should go.
            {went.untried > 0 && ` ${many(went.untried, "other")} ${went.untried === 1 ? "wasn't" : "weren't"} tried yet.`}
          </small>
        </div>
      ) : null}
      <div className="fl-field">
        <span>{stuck ? "Send to" : "Back to"}</span>
        <Pick
          label="Where they go"
          value={to}
          options={[...from.slice(0, 8).map((f) => [f, f] as const), ...(stuck ? [] : [[first, "Where they were first sent"] as const]), ...(remove ? ([[other, from.length ? "Another queue" : "A queue"], [exchange, "An exchange"]] as const) : [])]}
          onChange={pick}
        />
        {to === first && <small>Each goes the way it was first sent, so every queue that got it then gets it again.</small>}
        {to === other && <QueueField value={queue} set={setQueue} not={q.name} />}
        {to === exchange && (
          <>
            <input className="ls-text" aria-label="Exchange" placeholder="Exchange" value={by.exchange} onChange={(e) => setBy({ ...by, exchange: e.target.value.trim() })} autoComplete="off" spellCheck={false} />
            <input className="ls-text" aria-label="Routing key" placeholder="Routing key" value={by.key} onChange={(e) => setBy({ ...by, key: e.target.value.trim() })} autoComplete="off" spellCheck={false} />
          </>
        )}
      </div>
      {!stuck && (
        <div className="fl-field">
          <span>How many</span>
          <Amount label="How many" value={only} unit={only === 1 ? "message" : "messages"} none={`All ${many(q.messages_ready, "message")}`} onChange={(v) => count(v && Math.round(v))} />
        </div>
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <Button type="submit" data-main="" disabled={!target || !!busy}>
        {busy ? (so ? `${formatCount(so)} sent…` : "Sending…") : stuck ? "Send them there" : `Send ${formatCount(n)} again`}
      </Button>
    </form>
  );
}

/** A queue by its name, out of hundreds. */
export function QueueField({ value, set, not, label = "Queue" }: { value: string; set: (v: string) => void; not?: string; label?: string }) {
  const { queues } = useOpenHost();
  const list = useId();
  return (
    <>
      <input className="ls-text" list={list} aria-label={label} placeholder={label} value={value} onChange={(e) => set(e.target.value.trim())} autoComplete="off" spellCheck={false} />
      <datalist id={list}>
        {queues.value?.list.filter((q) => q.name !== not).map((q) => <option key={q.name} value={q.name} />)}
      </datalist>
    </>
  );
}
