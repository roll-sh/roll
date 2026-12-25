import { useCallback } from "react";
import type { SearchCluster } from "@/lib/search-api";
import { BranchPick } from "../nosql/branch-pick";
import { calledIn, inTree, isUndo, untilOf, useSearch } from "./data";

/** A branch by its name, or by what it's of where going back kept it: "main until Dec 23, 21:16". */
export function Named({ cluster: c }: { cluster: SearchCluster }) {
  const { all } = useSearch();
  if (c === all[0] || !isUndo(c)) return calledIn(all, c);
  const of = all.find((o) => o.id === c.parent_id);
  return (
    <>
      {of ? calledIn(all, of) : (c.parent_name ?? c.name)} <em>{`until ${untilOf(c.parent_at!, all)}`}</em>
    </>
  );
}

/** Which branch, and another one. */
export function BranchMenu({ value, pick }: { /** The page's own when left out. */ value?: SearchCluster; pick?: (c: SearchCluster) => void }) {
  const { cluster, all, pick: visit } = useSearch();
  const row = useCallback((c: SearchCluster, depth = 0) => ({ id: c.id, said: calledIn(all, c), shown: <Named cluster={c} />, depth, asleep: c.status.state === "asleep" }), [all]);
  const find = useCallback((term: string) => inTree(all, term).map((r) => row(r.cluster, r.depth)), [all, row]);
  return <BranchPick value={row(value ?? cluster)} count={all.length} find={find} pick={(id) => (pick ?? visit)(all.find((c) => c.id === id)!)} />;
}
