import { useState } from "react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { setKnown } from "@/lib/known";
import type { Exchange, Policy, Queue } from "@/lib/queues-api";
import { call, formatBytes } from "@/lib/roll-api";
import { AddButton, Amount, Folded, Line, Lines, Pick, Setting, type useKept } from "../settings";
import { Button, Heard } from "../states";
import { Quiet, useDo, useMay } from "../stream/parts";
import { QueueField } from "./again";
import { all as root, rulesPath, saveRule, useExchanges, useOpenHost, useRules } from "./data";
import { TableField, tableOf, textOf, type Offer, type Table } from "./table";
import { patternOf } from "./pattern";
import { day, keptFor, many } from "./words";

type Kept = ReturnType<typeof useKept>;
const applies = [
  ["queues", "Queues of every kind"],
  ["classic_queues", "Classic queues"],
  ["quorum_queues", "Quorum queues"],
  ["streams", "Streams"],
  ["exchanges", "Exchanges"],
  ["all", "Queues and exchanges"],
] as const;
type Applies = (typeof applies)[number][0];
const offers: readonly Offer[] = [
  ["max-length-bytes: 1073741824", "At most so many bytes"],
  ["expires: 3600000", "Delete a queue when it's unused"],
  ["max-age: 7D", "Streams: how long"],
  ["stream-max-segment-size-bytes: 500000000", "Streams: how large its files are"],
  ["alternate-exchange: unrouted", "Exchanges: where what no route takes goes"],
  ["queue-leader-locator: balanced", "Spread them over the servers"],
  ["federation-upstream-set: all", "Federate from other servers"],
];
const kindOf = (apply: string) => ({ classic_queues: "classic", quorum_queues: "quorum", streams: "stream" })[apply];
/** One that isn't known here counts as fitting: what's asked with it is whether a rule could delete something. */
export function fits(q: Pick<Queue, "name" | "type">, pattern: string, apply: string) {
  return (!kindOf(apply) || q.type === kindOf(apply)) && (patternOf(pattern)?.test?.(q.name) ?? true);
}
/** How many it's about right now. Null: the pattern can't be read. Nothing: that isn't known here. */
export function fitting(pattern: string, apply: string, queues: readonly Pick<Queue, "name" | "type">[], exchanges: readonly Pick<Exchange, "name">[]) {
  const is = patternOf(pattern);
  if (!is) return null;
  const { test } = is;
  if (!test) return;
  const q = apply === "exchanges" ? [] : queues.filter((q) => !kindOf(apply) || q.type === kindOf(apply)).map((q) => test(q.name));
  const x = apply === "exchanges" || apply === "all" ? exchanges.filter((x) => x.name).map((x) => test(x.name)) : [];
  if (q.includes(undefined) || x.includes(undefined)) return;
  return { queues: q.filter(Boolean).length, exchanges: x.filter(Boolean).length };
}
const unknown = "roll can't show what this matches";
const said = (n: ReturnType<typeof fitting>) => (n ? [n.queues || !n.exchanges ? many(n.queues, "queue") : "", n.exchanges ? many(n.exchanges, "exchange") : ""].filter(Boolean).join(" and ") : "");
/** What a rule does, in words where there are some. */
export function doesOf(d: Table): string {
  const to = d["dead-letter-exchange"] === "" ? d["dead-letter-routing-key"] : d["dead-letter-exchange"];
  const full = d["overflow"];
  // It's there to keep another rule away, as the one for a queue with failed messages.
  if (full === "drop-head" && Object.keys(d).length === 1) return "The same as without a rule";
  const known = [
    d["message-ttl"] !== undefined && `kept for ${keptFor(Number(d["message-ttl"]))}`,
    d["delivery-limit"] !== undefined && (Number(d["delivery-limit"]) < 0 ? "any number of tries" : many(Number(d["delivery-limit"]), "try", "tries")),
    to !== undefined && `failed ones go to ${String(to)}`,
    d["max-length"] !== undefined && `at most ${many(Number(d["max-length"]), "message")}`,
    d["max-length-bytes"] !== undefined && `at most ${formatBytes(Number(d["max-length-bytes"]))}`,
    full !== undefined && (full === "drop-head" ? "the oldest go when it's full" : "new ones are refused when it's full"),
  ].filter(Boolean);
  const rest = Object.keys(d).filter((k) => !["message-ttl", "delivery-limit", "dead-letter-exchange", "dead-letter-routing-key", "max-length", "max-length-bytes", "overflow"].includes(k));
  return [...known, ...rest].join(", ").replace(/^[a-z]/, (c) => c.toUpperCase());
}

export function Rules({ kept }: { kept: Kept }) {
  const { id, host, queues, awake } = useOpenHost();
  const may = useMay();
  const heard = useRules(host);
  const exchanges = useExchanges(id, awake);
  const remove = async (p: Policy) => {
    if (!(await confirmAction(`Delete the rule ${p.name}? What it set is gone from its queues at once.`, { action: "Delete the rule", danger: true }))) return;
    void kept.save(
      async () => {
        await call("DELETE", `${root}/policies/${encodeURIComponent(id)}/${encodeURIComponent(p.name)}`);
        setKnown<Policy[]>(rulesPath(host), (l) => l.filter((o) => o.name !== p.name || o.operator));
        void queues.again();
      },
      { say: `${p.name} was deleted` },
    );
  };
  return (
    <Heard of={heard} what="its rules">
      {(list) => (
        <Setting hint="A rule sets something for every queue whose name fits, also for those made later. Of several that fit, the one with the highest priority counts.">
          <Lines>
            {[...list]
              .sort((a, b) => Number(a.operator) - Number(b.operator) || b.priority - a.priority || a.name.localeCompare(b.name))
              .map((p) => (
                <Line key={`${p.operator} ${p.name}`} remove={p.operator || !may.manage ? undefined : () => void remove(p)} label={`Delete ${p.name}`}>
                  <b>{p.name}</b>
                  <span data-wide>{doesOf(p.definition)}</span>
                  <span className="ls-gap" />
                  {queues.value && <span className="ls-less">{said(fitting(p.pattern, p.apply_to, queues.value.list, exchanges.value ?? [])) || unknown}</span>}
                  {p.operator ? <span className="ls-less">Set by the server</span> : may.manage && <Change rule={p} list={list} kept={kept} />}
                </Line>
              ))}
            {!list.length && (
              <Line>
                <span>None yet</span>
              </Line>
            )}
          </Lines>
          {may.manage && <Change list={list} kept={kept} />}
        </Setting>
      )}
    </Heard>
  );
}

function Change({ rule, list, kept }: { rule?: Policy; list: readonly Policy[]; kept: Kept }) {
  const [open, show] = useState(false);
  return (
    <Popover open={open} onOpenChange={show}>
      {rule ? (
        <PopoverTrigger className="ls-pick" data-plain aria-label={`Change ${rule.name}`}>
          Change
        </PopoverTrigger>
      ) : (
        <PopoverTrigger render={<AddButton onClick={() => {}}>New rule</AddButton>} />
      )}
      <PopoverPopup align={rule ? "end" : "start"} className="fl-pop">
        <Form rule={rule} list={list} kept={kept} close={() => show(false)} />
      </PopoverPopup>
    </Popover>
  );
}
const fulls = [
  ["reject-publish", "New ones are refused"],
  ["drop-head", "The oldest go"],
] as const;
const lengths = [0, 3_600_000, day, 7 * day, 14 * day, 30 * day];
function Form({ rule, list, kept, close }: { rule?: Policy; list: readonly Policy[]; kept: Kept; close: () => void }) {
  const { id, host, queues, awake } = useOpenHost();
  const exchanges = useExchanges(id, awake);
  const { ["message-ttl"]: ttl, ["delivery-limit"]: limit, ["max-length"]: length, overflow, ...others } = rule?.definition ?? {};
  // Only what goes straight to a queue has a field. Another exchange stays as it was written.
  const straight = others["dead-letter-exchange"] === "" && typeof others["dead-letter-routing-key"] === "string";
  const { ["dead-letter-exchange"]: _x, ["dead-letter-routing-key"]: _k, ...rest } = others;
  const [name, call_] = useState(rule?.name ?? "");
  const [pattern, fit] = useState(rule?.pattern ?? "");
  const [apply, to] = useState<Applies>((rule?.apply_to as Applies) ?? "queues");
  const [keeps, keep] = useState(Number(ttl ?? 0));
  const [tries, count] = useState(limit === undefined ? null : Number(limit));
  const [most, cap] = useState(length === undefined ? null : Number(length));
  const [full, when] = useState(String(overflow ?? (length !== undefined || others["max-length-bytes"] !== undefined ? "drop-head" : "reject-publish")));
  const [failed, fail] = useState(straight ? String(others["dead-letter-routing-key"]) : "");
  const [text, say] = useState(textOf(straight ? rest : others));
  const [first, rank] = useState(rule?.priority ?? 0);
  const { busy, wrong, run } = useDo();
  const { table, wrong: not } = tableOf(text);
  const n = pattern ? fitting(pattern, apply, queues.value?.list ?? [], exchanges.value ?? []) : undefined;
  const taken = !rule && list.some((p) => !p.operator && p.name === name);
  const size = Number(table["max-length-bytes"] ?? 0);
  // A stream always lets the oldest go.
  const ends = (!!most || size > 0) && apply !== "streams";
  const definition: Table = { ...(keeps > 0 && { "message-ttl": keeps }), ...(tries && { "delivery-limit": tries }), ...(most && { "max-length": most }), ...((ends || overflow !== undefined) && { overflow: full }), ...(failed && { "dead-letter-exchange": "", "dead-letter-routing-key": failed }), ...table };
  const queue = apply !== "exchanges";
  const oldest = apply === "streams" || (table.overflow ?? full) === "drop-head";
  /** What it deletes as soon as it's saved. */
  const about = (queue && n && queues.value?.list.filter((q) => fits(q, pattern, apply))) || [];
  const saves = (q: Queue) => q.dead_letter_exchange !== null || definition["dead-letter-exchange"] !== undefined;
  const go = !about.length || !about.some(saves) ? "are deleted" : about.every(saves) ? "go to where its failed messages go" : "are deleted, or go to where its failed messages go if it has that";
  const drops = [
    oldest && most && (length === undefined || overflow === "reject-publish" || most < Number(length)) && `Of a queue with more than ${most.toLocaleString("en-US")} messages, the oldest ${go}.`,
    oldest && size && (rule?.definition["max-length-bytes"] === undefined || overflow === "reject-publish" || size < Number(rule.definition["max-length-bytes"])) && `Of a queue with more than ${formatBytes(size)}, the oldest ${go}.`,
    keeps && (ttl === undefined || keeps < Number(ttl)) && `Messages that waited longer in a queue than ${keptFor(keeps)} ${go}.`,
  ].filter(Boolean);
  const loses = [...drops, drops.length && go !== "go to where its failed messages go" && "What's deleted can't be brought back."].filter(Boolean).join(" ");
  const save = async () => {
    if (loses && !(await confirmAction(`${rule ? "Save" : "Make"} the rule ${name}? ${loses}`, { action: rule ? "Save the rule" : "Make the rule", danger: true }))) return;
    void run("save", "Not saved", async () => {
      await saveRule(host, name, { pattern, apply_to: apply, definition, priority: first }, !rule);
      kept.keep(rule ? `${name} was changed` : `${name} was made`);
      close();
      void queues.again();
    });
  };
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      {!rule && (
        <label className="fl-field">
          <span>Name</span>
          <input className="ls-text" autoFocus value={name} onChange={(e) => call_(e.target.value.trim())} placeholder="reports" autoComplete="off" spellCheck={false} aria-invalid={taken} aria-describedby={taken ? "fl-rule-taken" : undefined} />
          {taken && <small id="fl-rule-taken" data-bad="">There&apos;s a rule called that already</small>}
        </label>
      )}
      <div className="fl-field">
        <span>For</span>
        <Pick label="What it's for" value={apply} options={applies} onChange={to} />
        <input className="ls-text" aria-label="Whose name fits" value={pattern} onChange={(e) => fit(e.target.value)} placeholder="^report\." autoComplete="off" spellCheck={false} aria-invalid={n === null} aria-describedby="fl-rule-fits" />
        <small id="fl-rule-fits" data-bad={n === null ? "" : undefined}>{n === null ? "This pattern can't be read" : n ? `Fits ${said(n)} now` : pattern ? unknown : "A pattern for their names: ^report\\. is all that start with report."}</small>
      </div>
      {queue && (
        <>
          <div className="fl-switch">
            <span>Messages are kept</span>
            <Pick plain label="How long messages are kept" value={keeps} options={[...new Set([...lengths, keeps])].sort((a, b) => a - b).map((l) => [l, l ? keptFor(l) : "As the queue says"] as const)} onChange={keep} />
          </div>
          <div className="fl-switch">
            <span>Tries, on a quorum queue</span>
            <Amount label="Tries" value={tries && tries < 0 ? null : tries} unit={tries === 1 ? "time" : "times"} none={tries && tries < 0 ? "No limit" : "As it is"} onChange={(v) => count(v && Math.round(v))} />
          </div>
          <div className="fl-switch">
            <span>Messages at most</span>
            <Amount label="At most" value={most} unit={most === 1 ? "message" : "messages"} none="As it is" onChange={(v) => cap(v && Math.round(v))} />
          </div>
          {ends && table.overflow === undefined && (
            <div className="fl-switch">
              <span>When it&apos;s full</span>
              <Pick plain label="When it's full" value={full} options={[...fulls, ...(fulls.some(([v]) => v === full) ? [] : [[full, "New ones are refused, and kept as failed"] as const])]} onChange={when} />
            </div>
          )}
          <div className="fl-field">
            <span>Failed messages go to</span>
            <QueueField value={failed} set={fail} label="A queue, or as the queue says" />
          </div>
        </>
      )}
      <Folded title="More">
        <div className="fl-fields">
          <div className="fl-switch">
            <span>Priority over other rules</span>
            <Amount label="Priority" value={first || null} unit="" none="0" onChange={(v) => rank(Math.round(v ?? 0))} />
          </div>
          <TableField name="Anything else" value={text} set={say} offers={offers} placeholder="max-length-bytes: 1073741824" />
        </div>
      </Folded>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <Button type="submit" data-main="" disabled={!name || taken || !pattern || n === null || !!not || !Object.keys(definition).length || !!busy}>
        {busy ? "Saving…" : rule ? "Save" : "Make the rule"}
      </Button>
    </form>
  );
}
