import { useState } from "react";
import { Plus } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { Switch } from "@/components/agents/ui/switch";
import { setKnown } from "@/lib/known";
import type { Queue, QueueType } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Amount, Choice, Folded, Pick } from "../settings";
import { Button } from "../states";
import { Quiet, useDo } from "../stream/parts";
import { QueueField } from "./again";
import { at, queuesPath, useOpenHost, type Queues } from "./data";
import { TableField, tableOf, type Offer, type Table } from "./table";
import { day, keptFor } from "./words";

export const kinds: readonly (readonly [QueueType, string])[] = [
  ["quorum", "Quorum"],
  ["classic", "Classic"],
  ["stream", "Stream"],
];
const says: Record<QueueType, string> = {
  quorum: "Counts how often a message was tried, so one that keeps failing is set aside.",
  classic: "The plain kind. It can put urgent messages first, and it can be temporary.",
  stream: "Keeps messages after they were read, so many apps can each read all of them.",
};
const lengths = [0, 3_600_000, day, 7 * day, 14 * day, 30 * day];
/** The rest of what a queue can be told, for each kind. */
const offers: Record<QueueType, readonly Offer[]> = {
  quorum: [
    ["x-max-length: 10000", "At most so many messages"],
    ["x-max-length-bytes: 104857600", "At most so many bytes"],
    ["x-overflow: reject-publish", "Refuse new ones when it's full"],
    ["x-single-active-consumer: true", "One reader at a time"],
    ["x-expires: 1800000", "Delete it when it's unused"],
    ["x-dead-letter-strategy: at-least-once", "Never lose a failed one"],
  ],
  classic: [
    ["x-max-priority: 10", "Urgent ones first"],
    ["x-max-length: 10000", "At most so many messages"],
    ["x-max-length-bytes: 104857600", "At most so many bytes"],
    ["x-overflow: reject-publish", "Refuse new ones when it's full"],
    ["x-single-active-consumer: true", "One reader at a time"],
    ["x-expires: 1800000", "Delete it when it's unused"],
  ],
  stream: [
    ["x-max-length-bytes: 1073741824", "At most so many bytes"],
    ["x-stream-max-segment-size-bytes: 500000000", "How large its files are"],
  ],
};

type Fails = "own" | "queue" | "nowhere";
type Asked = { name: string; type: QueueType; fails: Fails; to: string; tries: number | null; keeps: number; temporary: boolean; ends: boolean; more: Table };
/** What the server is asked to make: the queue, and first the one its failed messages go to. */
export function madeOf({ name, type, fails, to, tries, keeps, temporary, ends, more }: Asked) {
  const stream = type === "stream";
  const failed = stream || fails === "nowhere" ? "" : fails === "own" ? `${name}.failed` : to;
  const args: Table = {
    ...(failed && { "x-dead-letter-exchange": "", "x-dead-letter-routing-key": failed }),
    ...(type === "quorum" && tries && { "x-delivery-limit": tries }),
    ...(keeps > 0 && (stream ? { "x-max-age": keeps % day ? `${Math.round(keeps / 3_600_000)}h` : `${keeps / day}D` } : { "x-message-ttl": keeps })),
    ...more,
  };
  const first = failed && fails === "own" ? { name: failed, type, durable: true, auto_delete: false, arguments: {} } : null;
  return { first, queue: { name, type, durable: type !== "classic" || !temporary, auto_delete: type === "classic" && ends, arguments: args } };
}

export function NewQueue() {
  const [open, show] = useState(false);
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-button">
        <Plus />
        New queue
      </PopoverTrigger>
      <PopoverPopup align="start" className="fl-pop">
        <Form close={() => show(false)} />
      </PopoverPopup>
    </Popover>
  );
}
function Form({ close }: { close: () => void }) {
  const { id, host, queues } = useOpenHost();
  const { go } = usePageAddress();
  const [name, call_] = useState("");
  const [type, kind] = useState<QueueType>(kinds.some(([k]) => k === host.default_queue_type) ? (host.default_queue_type as QueueType) : "quorum");
  const [fails, sends] = useState<Fails>("own");
  const [to, pick] = useState("");
  const [tries, count] = useState<number | null>(null);
  const [keeps, keep] = useState(0);
  const [temporary, passes] = useState(false);
  const [ends, end] = useState(false);
  const [more, say] = useState("");
  const { busy, wrong, run } = useDo();
  const { table, wrong: not } = tableOf(more);
  const list = queues.value?.list ?? [];
  const taken = list.some((q) => q.name === name);
  const own = `${name || "its name"}.failed`;
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void run("make", "It wasn't made", async () => {
          const { first, queue } = madeOf({ name, type, fails, to, tries, keeps, temporary, ends, more: table });
          const make = (body: object) => call<Queue>("POST", `${at(id)}/queues`, body);
          const made = [...(first && !list.some((q) => q.name === first.name) ? [await make(first)] : []), await make(queue)];
          setKnown<Queues>(queuesPath(id), (was) => ({ ...was, list: [...was.list.filter((q) => !made.some((m) => m.name === q.name)), ...made] }));
          close();
          go({ place: "queues", item: name, show: null });
          void queues.again();
        });
      }}
    >
      <label className="fl-field">
        <span>Name</span>
        <input className="ls-text" autoFocus value={name} onChange={(e) => call_(e.target.value.trim())} placeholder="order.email" autoComplete="off" spellCheck={false} aria-invalid={taken} aria-describedby={taken ? "fl-queue-taken" : undefined} />
        {taken && (
          <small id="fl-queue-taken" data-bad="">
            There&apos;s a queue called that already
          </small>
        )}
      </label>
      <div className="fl-field">
        <span>Kind</span>
        <Choice label="Kind" value={type} options={kinds} onChange={kind} />
        <small>{says[type]}</small>
      </div>
      {type !== "stream" && (
        <div className="fl-field">
          <span>When a message fails</span>
          <Pick
            label="When a message fails"
            value={fails}
            options={[
              ["own", `Set it aside in ${own}`],
              ["queue", "Send it to another queue"],
              ["nowhere", "Delete it"],
            ]}
            onChange={sends}
          />
          {fails === "queue" && <QueueField value={to} set={pick} label="Which queue" />}
        </div>
      )}
      {type === "quorum" && (
        <div className="fl-switch">
          <span>Tries before that</span>
          <Amount label="Tries before it fails" value={tries} unit={tries === 1 ? "time" : "times"} none="20 times" onChange={(v) => count(v && Math.round(v))} />
        </div>
      )}
      <div className="fl-switch">
        <span>Messages are kept</span>
        <Pick plain label="How long messages are kept" value={keeps} options={lengths.map((n) => [n, n ? keptFor(n) : type === "stream" ? "Forever" : "Until they're read"] as const)} onChange={keep} />
      </div>
      <Folded title="More">
        <div className="fl-fields">
          {type === "classic" && (
            <>
              <div className="fl-switch">
                <span>Gone when the server restarts</span>
                <Switch checked={temporary} onCheckedChange={passes} aria-label="Gone when the server restarts" />
              </div>
              <div className="fl-switch">
                <span>Gone when its last reader leaves</span>
                <Switch checked={ends} onCheckedChange={end} aria-label="Gone when its last reader leaves" />
              </div>
            </>
          )}
          <TableField name="Arguments" hint="An app that makes this queue itself has to ask for exactly the same, or it's refused." value={more} set={say} offers={offers[type]} placeholder="x-max-length: 10000" />
        </div>
      </Folded>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <Button type="submit" data-main="" disabled={!name || taken || !!not || (type !== "stream" && fails === "queue" && !to) || !!busy}>
        {busy ? "Making it…" : "Make the queue"}
      </Button>
    </form>
  );
}
