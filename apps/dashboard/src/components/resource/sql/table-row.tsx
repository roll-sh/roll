import { useEffect, useMemo, useState } from "react";
import { ArrowUpRight, Copy, ListFilter } from "lucide-react";
import { copyOrSay } from "@/lib/notice";
import { Beside } from "../beside";
import type { GridRow } from "../grid";
import { useSql, type Link, type Parts } from "./host";
import { calledOf, CELL, rowSql, type Filter, type Table } from "./tables";

/** JSON on lines of its own, and anything else as it is. */
function laidOut(value: string, type: string) {
  if (!/^jsonb?$/i.test(type)) return value;
  try {
    return JSON.stringify(JSON.parse(value), null, 2);
  } catch {
    return value;
  }
}

type Props = {
  table: Table;
  row: GridRow;
  detail?: Parts;
  close: () => void;
  filter: (f: Filter) => void;
  /** Opens the rows of another table that belong to this one. */
  follow: (link: Link, values: readonly string[]) => void;
};
/** One row with every value whole. What its cells left out is read now, for this one row. */
export function RowBeside({ table, row, detail, close, filter, follow }: Props) {
  const { dialect, look, again } = useSql();
  const names = useMemo(() => table.columns.map(([name]) => name), [table]);
  const key = table.key.map((k) => row[names.indexOf(k)]);
  const named = key.length > 0 && key.every((k) => k !== null && k.length <= CELL);
  const cut = row.some((v) => v !== null && v.length > CELL);
  const [whole, set] = useState<{ row: GridRow; values?: GridRow; failed?: string }>({ row });
  useEffect(() => {
    set({ row });
    if (!cut || !named) return;
    let gone = false;
    look(rowSql(dialect, table, key as string[]))
      .then(([values]) => !gone && set({ row, values, failed: values ? undefined : "This row was deleted since." }))
      .catch((e: Error) => !gone && set({ row, failed: e.message }))
      .finally(() => void again());
    return () => {
      gone = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `key` follows from the row
  }, [row, cut, named, table, dialect, look, again]);
  const values = (whole.row === row && whole.values) || row;
  const at = (columns: readonly string[]) => columns.map((c) => row[names.indexOf(c)]);
  const theirs = (detail?.referenced_by ?? []).filter((l) => at(l.columns).every((v) => v !== null));
  return (
    <Beside title={named ? `${table.name} ${key.join(", ")}` : `One of ${table.name}`} close={close}>
      <dl className="pg-row">
        {table.columns.map(([name, type], i) => {
          const v = values[i];
          const link = detail?.references.find((l) => l.columns.length === 1 && l.columns[0] === name);
          const half = v !== null && values === row && v.length > CELL;
          return (
            <div key={name}>
              <dt>
                {name} <small>{type}</small>
              </dt>
              <dd data-code={/^jsonb?$/i.test(type) || undefined}>
                {v === null ? (
                  <i>null</i>
                ) : v === "" ? (
                  <i>empty</i>
                ) : link ? (
                  <button className="pg-follow" title={`Open in ${calledOf(dialect, { schema: link.schema, name: link.table })}`} onClick={() => follow(link, [v])}>
                    {v}
                    <ArrowUpRight />
                  </button>
                ) : (
                  laidOut(half ? v.slice(0, CELL) + "…" : v, type)
                )}
                {half && whole.failed && <small role="status">{whole.failed}</small>}
                {half && !named && <small>Cut here. This table has no key to read the rest by.</small>}
              </dd>
              <span>
                {v !== null && (
                  <button className="pg-small" title="Copy" aria-label={`Copy ${name}`} onClick={() => void copyOrSay(v)}>
                    <Copy />
                  </button>
                )}
                {!half && (v?.length ?? 0) <= CELL && (
                  <button className="pg-small" title="Only rows with this" aria-label={`Only rows with this ${name}`} onClick={() => filter({ column: name, op: v === null ? "is null" : "=", value: v ?? "" })}>
                    <ListFilter />
                  </button>
                )}
              </span>
            </div>
          );
        })}
      </dl>
      {theirs.length > 0 && (
        <div className="pg-theirs">
          <h3>Rows that point here</h3>
          {theirs.map((l) => (
            <button key={l.schema + l.table + l.name} className="pg-follow" onClick={() => follow(l, at(l.columns) as string[])}>
              {calledOf(dialect, { schema: l.schema, name: l.table })}
              <small>{l.their_columns.join(", ")}</small>
              <ArrowUpRight />
            </button>
          ))}
          {detail!.referenced_by_count > detail!.referenced_by.length && <small>{`And ${detail!.referenced_by_count - detail!.referenced_by.length} more tables`}</small>}
        </div>
      )}
    </Beside>
  );
}
