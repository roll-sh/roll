import { useState } from "react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { setKnown } from "@/lib/known";
import type { Policy, Queue } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { Pick as OneOf } from "../settings";
import { Button } from "../states";
import { firstFree } from "../stream/connect";
import { Quiet, useDo, useMay } from "../stream/parts";
import { QueueField } from "./again";
import { at, queuesPath, saveRule, useOpenHost, useRules, type Queues } from "./data";
import { patternOf } from "./pattern";
import { fits } from "./rules";

/** The pattern for this one queue. */
const only = (name: string) => `^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`;

/**
 * The rule that sends a queue's failed messages to another one. A queue takes only one rule, the first that
 * fits: so what its own one says goes along, and that one stays as it is for the others it's for.
 */
export function asideRule(q: Pick<Queue, "name" | "policy">, to: string, rules: readonly Policy[]) {
  const sends = { "dead-letter-exchange": "", "dead-letter-routing-key": to };
  const pattern = only(q.name);
  const own = rules.filter((p) => !p.operator);
  const was = own.find((p) => p.name === q.policy);
  if (was?.pattern === pattern) return { name: was.name, isNew: false, rule: { pattern, apply_to: was.apply_to, priority: was.priority, definition: { ...was.definition, ...sends } } };
  // Only an exchange has this one.
  const { "alternate-exchange": _, ...rest } = was?.definition ?? {};
  return { name: firstFree(`${q.name}.failed`, own.map((p) => p.name)), isNew: true, from: was?.name, rule: { pattern, apply_to: "queues" as const, priority: was ? was.priority + 1 : 0, definition: { ...rest, ...sends } } };
}

const deletes = ["message-ttl", "expires", "max-length", "max-length-bytes"];
/**
 * A rule for many queues can also be for the one that takes the failed messages, and delete them there: after
 * two seconds, say. Then that queue gets a rule of its own, without what deletes. The server's own rules stay.
 */
export function keepRule(to: Pick<Queue, "name" | "type">, rules: readonly Policy[]) {
  const over = rules.filter((p) => p.apply_to !== "exchanges" && fits(to, p.pattern, p.apply_to));
  const cuts = (p?: Policy) => !!p && deletes.some((k) => p.definition[k] !== undefined);
  const stays = over.find((p) => p.operator && cuts(p))?.name;
  const own = over.filter((p) => !p.operator).sort((a, b) => b.priority - a.priority || (a.name < b.name ? -1 : 1));
  // The first that fits counts. One above it may not fit, where that isn't known here.
  const sure = own.findIndex((p) => patternOf(p.pattern)?.test?.(to.name));
  const from = own.slice(0, sure < 0 ? undefined : sure + 1).find(cuts);
  if (!from) return { stays };
  const leaves = [...deletes, "overflow", "alternate-exchange", "dead-letter-exchange", "dead-letter-routing-key", "dead-letter-strategy"];
  const rest = Object.fromEntries(Object.entries(from.definition).filter(([k]) => !leaves.includes(k)));
  return {
    stays,
    from: from.name,
    name: firstFree(`${to.name}.kept`, rules.filter((p) => !p.operator).map((p) => p.name)),
    // A rule has to say something. This is what a queue does without one.
    rule: { pattern: only(to.name), apply_to: "queues" as const, priority: own[0]!.priority + 1, definition: Object.keys(rest).length ? rest : { overflow: "drop-head" } },
  };
}

/** Makes a queue that isn't there yet, of the same kind as the one whose failed messages it takes. */
export function useMakeFor(q: Queue, again: () => Promise<void>) {
  const { id, queues } = useOpenHost();
  const make = async (name: string) => {
    if (queues.value?.list.some((o) => o.name === name)) return;
    const made = await call<Queue>("POST", `${at(id)}/queues`, { name, type: q.type, durable: true, auto_delete: false, arguments: {} });
    setKnown<Queues>(queuesPath(id), (was) => ({ ...was, list: [...was.list.filter((o) => o.name !== name), made] }));
  };
  const after = () => Promise.all([again(), queues.again()]);
  return { make, after };
}

/** For a queue whose failed messages are deleted. */
export function Aside({ q, again }: { q: Queue; again: () => Promise<void> }) {
  const [open, show] = useState(false);
  const { host } = useOpenHost();
  const may = useMay();
  const rules = useRules(host);
  if (!may.change || !may.manage || !rules.value) return null;
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place">Keep failed messages</PopoverTrigger>
      <PopoverPopup align="end" className="fl-pop">
        <Form q={q} rules={rules.value} again={again} close={() => show(false)} />
      </PopoverPopup>
    </Popover>
  );
}
function Form({ q, rules, again, close }: { q: Queue; rules: readonly Policy[]; again: () => Promise<void>; close: () => void }) {
  const { host } = useOpenHost();
  const [where, pick] = useState<"own" | "queue">("own");
  const [queue, name] = useState("");
  const { busy, wrong, run } = useDo();
  const { make, after } = useMakeFor(q, again);
  const own = `${q.name}.failed`;
  const to = where === "own" ? own : queue;
  const { rule, name: called, isNew, from } = asideRule(q, to, rules);
  const keep = where === "own" ? keepRule({ name: own, type: q.type }, rules) : undefined;
  // Its own rule has all that this one said, so only a later change of it no longer comes here.
  const left = isNew ? from : undefined;
  const both = !!left && !!keep?.rule && keep.from === left;
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void run("keep", "It stays as it was", async () => {
          if (keep?.rule) await saveRule(host, keep.name, keep.rule, true);
          if (where === "own") await make(own);
          await saveRule(host, called, rule, isNew);
          await after();
          close();
        });
      }}
    >
      <div className="fl-field">
        <span>When a message fails</span>
        <OneOf
          label="When a message fails"
          value={where}
          options={[
            ["own", `Set it aside in ${own}`],
            ["queue", "Send it to another queue"],
          ]}
          onChange={pick}
        />
        {where === "queue" && <QueueField value={queue} set={name} not={q.name} label="Which queue" />}
        <small>
          {to && `Failed messages go to ${to}.`}
          {left && ` The rule "${left}" no longer applies to ${both ? "these two queues" : q.name}. ${both ? q.name : "It"} keeps its settings.`}
          {keep?.rule && !both && ` The rule "${keep.from}" doesn't apply there.`}
          {keep?.stays && ` The server's own rule "${keep.stays}" still deletes messages there.`}
        </small>
      </div>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <Button type="submit" data-main="" disabled={!to || !!busy}>
        {busy ? "Saving…" : "Save"}
      </Button>
    </form>
  );
}
