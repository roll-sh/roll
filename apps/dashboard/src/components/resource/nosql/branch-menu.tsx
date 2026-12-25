import { useCallback } from "react";
import type { NosqlDb } from "@/lib/nosql-api";
import { BranchPick } from "./branch-pick";
import { calledIn, inTree, keptFrom, keptName, untilOf, useNosql } from "./data";

/** A branch by its name, or by what it's of where going back kept it: "carts until Dec 23, 21:16". */
export function Named({ db: d }: { db: NosqlDb }) {
  const { all } = useNosql();
  const kept = keptFrom(d.name);
  if (!kept) return calledIn(all, d);
  const of = all.find((o) => keptName(o.name, kept.at) === d.name);
  return (
    <>
      {of ? calledIn(all, of) : kept.of} <em>{`until ${untilOf(kept.at, all)}`}</em>
    </>
  );
}

/** Which branch, and another one. */
export function BranchMenu({ value, pick }: { /** The page's own when left out. */ value?: NosqlDb; pick?: (d: NosqlDb) => void }) {
  const { db, all, pick: visit } = useNosql();
  const row = useCallback((d: NosqlDb, depth = 0) => ({ id: d.id, said: calledIn(all, d), shown: <Named db={d} />, depth, asleep: d.state === "idle", closed: d.state === "closed" }), [all]);
  const find = useCallback((term: string) => inTree(all, term).map((r) => row(r.db, r.depth)), [all, row]);
  return <BranchPick value={row(value ?? db)} count={all.length} find={find} pick={(id) => (pick ?? visit)(all.find((d) => d.id === id)!)} />;
}
