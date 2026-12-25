import type { Look } from "@/lib/look";
import { hosted, queues, type Queues } from "./data";
import { ranked } from "./words";

/** How a host stands, from its queues: what nobody reads, then what grows. */
export function lookOf(all: Queues): Look {
  const by = ranked(all);
  const bad = by.filter((r) => r.how.bad);
  const at = (r: (typeof by)[number]) => ({ place: "queues", item: r.q.name });
  if (bad.length > 1) return { says: `${bad.length} queues are stuck`, short: `${bad.length} queues stuck`, tone: "bad", many: bad.length, at: at(bad[0]) };
  if (bad.length) {
    const { name, consumers } = bad[0].q;
    return { says: consumers ? `${name} is stuck` : `Nobody reads ${name}`, short: "1 queue stuck", tone: "bad", many: 1, at: at(bad[0]) };
  }
  const grows = by.filter((r) => r.how.grows);
  if (grows.length) return { says: grows.length > 1 ? `${grows.length} queues are growing` : `${grows[0].q.name} is growing`, short: grows.length > 1 ? `${grows.length} queues growing` : "1 queue growing", tone: "quiet", many: grows.length, at: at(grows[0]) };
  return { says: "Running", tone: "good" };
}

/** For its card. Asking a host that sleeps for its queues wakes it, and the list a card is drawn from can be minutes old: so whether it's awake is asked first. */
export async function read(ref: string) {
  const host = await hosted(ref);
  return host.sleeping ? undefined : lookOf(await queues(host, true));
}
