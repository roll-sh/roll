import type { Tables } from "../sql/host";
import { calledOf } from "./dialect";

/**
 * Tables and columns (as "orders.note") that only one of two branches has. Null when a list is cut off:
 * what's missing from it may well be there.
 */
export function differs(here: Tables, there: Tables): { only: string[]; lacks: string[] } | null {
  const cut = ({ tables, total }: Tables) => total > tables.length || tables.some((t) => t.column_count > t.columns.length);
  if (cut(here) || cut(there)) return null;
  const has = ({ tables }: Tables) => new Map(tables.map((t) => [calledOf(t), t.columns.map(([name]) => name)] as const));
  const past = (a: ReturnType<typeof has>, b: ReturnType<typeof has>) =>
    [...a].flatMap(([table, columns]) => {
      const other = b.get(table);
      return other ? columns.filter((c) => !other.includes(c)).map((c) => `${table}.${c}`) : [table];
    });
  const [mine, theirs] = [has(here), has(there)];
  return { only: past(mine, theirs), lacks: past(theirs, mine) };
}
