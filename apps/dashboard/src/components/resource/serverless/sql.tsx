import { useCallback, useMemo, type ReactNode } from "react";
import { onceInTime } from "../sql/count";
import { Console } from "../sql/console";
import { SqlHere, type SqlHost } from "../sql/host";
import { Tables as Browser } from "../sql/tables-place";
import { useOpenCard } from "../open";
import { BranchMenu } from "./branch-menu";
import { pathOf, usePage } from "./data";

/** The database that's open, for the console and the table browser. It has no sleep to wake it from: what's asked is answered. */
function Here({ children }: { children: ReactNode }) {
  const { product, db, root, write, written, again } = usePage();
  const { id, name } = db;
  // Rows are read again when this changes, which isn't each time the database is heard of.
  const look = useCallback((sql: string) => product.run(id, sql, true).then((out) => out.results[0]?.rows ?? []), [product, id]);
  const host = useMemo(
    (): SqlHost => ({
      dialect: product.dialect,
      id: root.id,
      path: pathOf(product, id),
      at: { id, name },
      asleep: false,
      menu: <BranchMenu />,
      tables: () => product.tables(id),
      parts: (t, words) => product.parts(id, t.id, words),
      look,
      run: (sql, { reads }) => product.run(id, sql, reads),
      // Its condition is somebody's own words: what would do more than read isn't run to count.
      count: async (sql) => (product.dialect.onlyReads(sql) ? onceInTime(look(sql).then((rows) => Number(rows[0]?.[0] ?? NaN))) : null),
      write,
      written,
      again,
    }),
    [product, id, name, root.id, look, write, written, again],
  );
  return <SqlHere value={host}>{children}</SqlHere>;
}
export const Tables = () => (
  <Here>
    <Browser />
  </Here>
);
export function Sql() {
  const { db } = usePage();
  const { can } = useOpenCard();
  return (
    <Here>
      <Console guarded={db.protected && can.contents} back={db.history_days ? days(db.history_days) : null} />
    </Here>
  );
}
export const days = (n: number) => (n === 1 ? "1 day" : `${n} days`);
