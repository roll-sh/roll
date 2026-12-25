import { ArrowUpRight, KeyRound } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { ApiError, formatBytes } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { useCompute, useDetail, type Definitions } from "./read";
import { calledOf, HELD, shortType, type Table } from "./tables";

/** What a table is made of: its columns, its indexes and what points at it. None of its rows. */
export function TableColumns({ table, definitions, open }: { table: Table; definitions: Definitions; open: (called: string) => void }) {
  const { can } = useOpenCard();
  const { value: known, error, again } = useDetail(table);
  const { asleep } = useCompute();
  const detail = definitions.value ?? known;
  const about = new Map(detail?.columns.map((c) => [c.name, c]));
  return (
    <div className="pg-made">
      <div>
        {/* The roles by name: on a phone its rows aren't laid out as a table's. */}
        <table role="table">
          <thead role="rowgroup">
            <tr role="row">
              <th role="columnheader">Column</th>
              <th role="columnheader">Type</th>
              <th role="columnheader">
                <span className="sr-only">More</span>
              </th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            {table.columns.map(([name, type]) => {
              const c = about.get(name);
              const link = detail?.references.find((l) => l.columns.includes(name));
              const key = table.key.includes(name);
              return (
                <tr key={name} role="row">
                  <td role="cell">
                    {name}
                    {key && <KeyRound aria-label="Key" />}
                  </td>
                  <td role="cell">
                    <code>{type}</code>
                  </td>
                  <td role="cell">
                    {link && (
                      <button className="pg-follow" onClick={() => open(calledOf({ schema: link.schema, name: link.table }))}>
                        {calledOf({ schema: link.schema, name: link.table })}
                        <ArrowUpRight />
                      </button>
                    )}
                    {c?.made ? <span>Made by the database</span> : c?.default ? <span title={c.default}>{plainDefault(c.default)}</span> : c?.has_default ? <span>Has a default</span> : null}
                    {c?.nullable && <span>Can be null</span>}
                    {c?.labels && <span title={c.labels.join(", ") + others(c.label_count, c.labels)}>{c.labels.join(", ") + others(c.label_count, c.labels)}</span>}
                    {c?.comment && <span title={c.comment}>{c.comment}</span>}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
        {table.columns.length < table.column_count && <p className="pg-why">{`The first ${table.columns.length} of ${table.column_count} columns`}</p>}
        {/* Without them it would look like a table that has none. */}
        {!detail && (asleep || error) && (
          <p className="pg-why">
            {asleep ? "Its indexes and links can be read while its compute runs." : error instanceof ApiError && error.code === "busy" ? "The database is busy, so its indexes and links couldn't be read." : "Couldn't read its indexes and links."}{" "}
            {!asleep && (
              <button className="pg-follow" onClick={() => void again()}>
                Try again
              </button>
            )}
          </p>
        )}
        {can.contents && known && !definitions.value && (
          <button className="pg-follow pg-words" disabled={definitions.asking} onClick={definitions.ask}>
            {definitions.asking ? "Reading them" : definitions.error ? "Couldn't read them. Try again" : "Show defaults, enum values and comments"}
          </button>
        )}
        {!can.contents && (
          <p className="pg-why">
            You can&apos;t open its rows. <AskAdmins />
          </p>
        )}
        {!!detail?.indexes.length && (
          <section>
            <h3>Indexes</h3>
            {detail.indexes.map((i) => (
              <p key={i.name} title={i.definition}>
                <span>{i.name}</span>
                <code>{i.definition?.replace(/^.*? USING (btree )?/, "") ?? `(${i.columns.map((c) => c ?? "an expression").join(", ")})`}</code>
                {i.partial && !i.definition && <small>Some rows</small>}
                {i.unique && <small>{i.primary ? "Key" : "Unique"}</small>}
                {i.bytes === null ? <small title={HELD}>Locked</small> : <small>{formatBytes(i.bytes)}</small>}
              </p>
            ))}
            {detail.index_count > detail.indexes.length && <p className="pg-rest">{`${formatCount(detail.index_count - detail.indexes.length)} more`}</p>}
          </section>
        )}
        {!!detail?.referenced_by.length && (
          <section>
            <h3>Points here</h3>
            {detail.referenced_by.map((l) => (
              <p key={l.schema + l.table + l.name}>
                <button className="pg-follow" onClick={() => open(calledOf({ schema: l.schema, name: l.table }))}>
                  {calledOf({ schema: l.schema, name: l.table })}
                  <ArrowUpRight />
                </button>
                <code>{l.their_columns.join(", ")}</code>
              </p>
            ))}
            {detail.referenced_by_count > detail.referenced_by.length && <p className="pg-rest">{`${formatCount(detail.referenced_by_count - detail.referenced_by.length)} more`}</p>}
          </section>
        )}
      </div>
    </div>
  );
}
/** How many there are besides these. */
const others = (count: number | null | undefined, of: readonly unknown[]) => (count && count > of.length ? ` and ${formatCount(count - of.length)} more` : "");
/** `'new'::public.order_status` is `'new'`. */
const plainDefault = (sql: string) => (/^nextval\(/.test(sql) ? "Counts up" : `Default ${shortType(sql.replace(/^('(?:[^']|'')*')::[\w ."]+$/, "$1"))}`);
