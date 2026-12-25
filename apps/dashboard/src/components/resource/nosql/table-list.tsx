import type { ReactNode } from "react";
import { Check, ChevronRight, Eye, Table2 } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { NamedList } from "./named-list";
import { named, partitionOf, partitionsOf, work, type Order, type Table } from "./tables";

type Props = { tables: readonly Table[]; /** The open one. */ value?: Table; pick: (t: Table) => void; /** What they're in the order of. */ by?: Order; /** In a menu: names and sizes only. */ small?: boolean; /** Under the last one. */ children?: (term: string) => ReactNode };
const id = (t: Table) => t.full;

/** Tables by name, key and size, found by a part of a name. Never one of their rows. */
export function TableList({ tables, value, pick, by = "size", small, children }: Props) {
  const measure = by === "busiest" ? work : (t: Table) => t.bytes;
  return (
    <NamedList
      items={tables}
      id={id}
      named={named}
      value={value?.full}
      pick={pick}
      label="Tables"
      finds="Find a table"
      hint="Find a table or a column"
      none={tables.length ? "No table or column has that name" : "No tables here"}
      small={small}
      measure={measure}
      row={(t, has, most) => {
        const Icon = t.view ? Eye : Table2;
        const columns = has ? [...t.columns].sort((a, b) => Number(b.name.toLowerCase().includes(has)) - Number(a.name.toLowerCase().includes(has))) : t.columns;
        return (
          <>
            <Icon />
            <span title={t.full}>
              <i>{t.keyspace.name}.</i>
              {t.name}
            </span>
            {small ? (
              <small>{t.full === value?.full ? <Check /> : formatBytes(t.bytes)}</small>
            ) : (
              <>
                <small className="ns-columns">{columns.map((c) => c.name).join(", ")}</small>
                {by === "busiest" ? (
                  <small title="Reads and writes since it last woke">{t.stats && `${formatCount(work(t))} requests`}</small>
                ) : (
                  <small title={`One partition is one ${partitionOf(t)}: everything stored under it`}>{partitionsOf(t)}</small>
                )}
                <em>
                  <i style={{ transform: `scaleX(${measure(t) / most})` }} />
                </em>
                <small>{formatBytes(t.bytes)}</small>
                <ChevronRight />
              </>
            )}
          </>
        );
      }}
    >
      {children}
    </NamedList>
  );
}
