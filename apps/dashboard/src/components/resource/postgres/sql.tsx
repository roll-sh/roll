import { useCallback, useMemo, type ReactNode } from "react";
import { api } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { Bar } from "../sql/bar";
import { Console } from "../sql/console";
import { SqlHere, type SqlHost } from "../sql/host";
import { Tables as Browser } from "../sql/tables-place";
import { Say } from "../states";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { branchPath, isProtected, useDb } from "./data";
import { postgres } from "./dialect";
import { tablesAt, useCompute, useReach } from "./read";
import { counted, look, run, sleeping, stop } from "./run";
import { shortType } from "./tables";
import { span } from "./words";

/** A branch's compute, for the console and the table browser. */
function Here({ children }: { children: ReactNode }) {
  const { card } = useOpenCard();
  const { db, branch, slept, write, written, again } = useDb();
  const { id, asleep, person } = useCompute();
  // Rows are read again when this changes, which isn't each time the database is heard of.
  const rows = useCallback((sql: string) => look(id!, sql, person), [id, person]);
  const host = useMemo((): SqlHost | null => {
    if (!id) return null;
    /** One that fell asleep since says so, and is shown as asleep from then on. */
    const asked = <T,>(answer: Promise<T>) =>
      answer.catch((e) => {
        if (sleeping(e)) slept(branch);
        throw e;
      });
    return {
      dialect: postgres,
      id: db.id,
      path: branchPath(card.ref, branch.id),
      at: { id: branch.id, name: branch.name },
      asleep,
      menu: <BranchMenu />,
      Asleep,
      sleeping,
      kept: true,
      tables: (name) =>
        asked(tablesAt(id, name)).then((all) => {
          // Kept from before it fell asleep, which wasn't known here yet.
          if (all.asOf !== undefined && branch.endpoint?.state === "running") slept(branch);
          return all;
        }),
      parts: (t, words) => {
        const read = api.schemaTable(id, t.id, words);
        return (words ? read : asked(read)).then((p) => ({ ...p, columns: p.columns.map((c) => ({ ...c, type: shortType(c.type) })) }));
      },
      look: rows,
      run: (sql, how) => run(id, sql, how),
      stop: (mark) => stop(id, mark),
      count: (sql) => counted(id, sql),
      write,
      written,
      again,
    };
  }, [card.ref, db.id, branch, slept, id, asleep, rows, write, written, again]);
  return <SqlHere value={host}>{children}</SqlHere>;
}

export function Tables() {
  const { branch } = useDb();
  if (!branch.endpoint) return <Say title="Nothing to read it with">{`${branch.name} has no compute.`}</Say>;
  return (
    <Here>
      <Browser />
    </Here>
  );
}

export function Sql() {
  const { db, branch } = useDb();
  const { value: reach } = useReach();
  const { go } = usePageAddress();
  if (!branch.endpoint)
    return (
      <div className="pg-place">
        <Bar>
          <BranchMenu />
        </Bar>
        <Say title="Nothing to run it on">{`${branch.name} has no compute.`}</Say>
      </div>
    );
  return (
    <Here>
      {/* A branch without its first backup has nothing to go back to. */}
      <Console guarded={isProtected(db, branch)} back={reach && (reach.start ? span(reach.retention_s) : null)} running={() => go({ place: "queries", item: null })} />
    </Here>
  );
}
