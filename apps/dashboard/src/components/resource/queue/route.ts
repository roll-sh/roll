import type { Binding, Exchange } from "@/lib/queues-api";

/** Whether a topic's pattern takes a key: `*` is one word, `#` any number of them. */
export function fits(pattern: string, key: string): boolean {
  const [p, k] = [pattern.split("."), key.split(".")];
  // Which numbers of the key's words the pattern can have used so far.
  let on = Array.from({ length: k.length + 1 }, (_, i) => i === 0);
  for (const word of p) {
    const next = on.map(() => false);
    for (let i = 0; i <= k.length; i++) {
      if (word === "#") next[i] = on[i] || (i > 0 && next[i - 1]);
      else if (i > 0) next[i] = on[i - 1] && (word === "*" || word === k[i - 1]);
    }
    on = next;
  }
  return on[k.length];
}
/** How an exchange chooses. One that waits first says it in its arguments. */
export const kindOf = (x: Pick<Exchange, "type" | "arguments">) => (x.type === "x-delayed-message" ? String(x.arguments["x-delayed-type"] ?? "direct") : x.type);
/** What a route is listed as. Only some kinds take everything where it has no key. */
export const keyOf = (b: Binding, x?: Pick<Exchange, "type" | "arguments">) => b.routing_key || (Object.keys(b.arguments).length ? "By headers" : x && ["fanout", "headers"].includes(kindOf(x)) ? "Everything" : "No key");
export const takes = (kind: string, b: Binding, key: string) => (kind === "fanout" ? true : kind === "topic" ? fits(b.routing_key, key) : kind === "direct" ? b.routing_key === key : false);

export type Lands = {
  queues: string[];
  /** The routes of the first exchange that take it. */
  by: Binding[];
  /** An exchange on the way goes by headers, so a key doesn't say it all. */
  unsure: boolean;
};
/** Where a message with this key ends up: through exchanges bound to one another, and to the one for what no route takes. */
export function lands(from: string, key: string, exchanges: readonly Exchange[], bindings: readonly Binding[]): Lands {
  const queues = new Set<string>();
  const seen = new Set<string>();
  let by: Binding[] = [];
  let unsure = false;
  const go = (name: string) => {
    if (seen.has(name)) return;
    seen.add(name);
    const x = exchanges.find((x) => x.name === name);
    if (!x) return;
    const kind = kindOf(x);
    if (kind === "headers") unsure = true;
    const hit = bindings.filter((b) => b.source === name && takes(kind, b, key));
    if (name === from) by = hit;
    for (const b of hit) {
      if (b.destination_type === "queue") queues.add(b.destination);
      else go(b.destination);
    }
    const other = x.arguments["alternate-exchange"];
    if (!hit.length && kind !== "headers" && typeof other === "string") go(other);
  };
  go(from);
  return { queues: [...queues], by, unsure };
}
/** Where a queue's failed messages go: a queue it names, or an exchange. Null: nowhere, they're deleted. */
export function failsTo(q: { dead_letter_exchange: string | null }, key: string | null, exchanges: readonly Exchange[], bindings: readonly Binding[]): { queues: string[]; exchange: string } | null {
  const x = q.dead_letter_exchange;
  if (x === null) return null;
  // Without a key of its own it keeps the one it came with, and no queue is called like that.
  if (x === "") return { exchange: "", queues: key ? [key] : [] };
  // Here any queue behind it may get some.
  return { exchange: x, queues: key === null ? [...new Set(bindings.filter((b) => b.source === x && b.destination_type === "queue").map((b) => b.destination))] : lands(x, key, exchanges, bindings).queues };
}
