import type { Look } from "@/lib/look";
import { nosqlDb } from "@/lib/nosql-databases";
import { none, numbersOf, type OrNone, type Series } from "../numbers";

/** What came in the last quarter of an hour, in seconds. */
const lately = 900;
/** One of a hundred, and more than a handful: a few of millions happen, and nobody has to see to them. */
const many = (failed: number, all: number) => failed >= 10 && failed >= all / 100;

/** How a database that's awake stands, from its numbers of the last hour. A server that keeps none doesn't know whether anything fails. */
export function lookOf(n: OrNone<Series>): Look {
  if (n === none) return { says: "Running", tone: "quiet" };
  const sum = (key: string, by = 1) => (n.series[key] ?? []).slice(-Math.ceil(lately / n.step_s)).reduce<number>((all, v) => all + (v ?? 0) * by, 0);
  const [reads, writes] = [sum("reads", n.step_s), sum("writes", n.step_s)];
  const [r, w, both] = [sum("read_errors"), sum("write_errors"), sum("errors")];
  // An older server counts both together.
  const what = (many(r, reads) && many(w, writes)) || many(both, reads + writes) ? "reads and writes" : many(r, reads) ? "reads" : many(w, writes) ? "writes" : undefined;
  return what ? { says: `Some ${what} fail`, tone: "bad" } : { says: "Running", tone: "good" };
}

/** For its card. Its numbers are roll's own: asking wakes nothing. */
export const read = async (ref: string) => lookOf(await numbersOf(nosqlDb(ref), { range: "1h" }));
