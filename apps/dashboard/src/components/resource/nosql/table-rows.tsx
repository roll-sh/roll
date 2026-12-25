import { useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Copy, KeyRound, RefreshCw, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { formatCount } from "@/lib/format-count";
import { isCqlError, nosqlApi, type CqlRows } from "@/lib/nosql-api";
import { copyOrSay } from "@/lib/notice";
import { Beside } from "../beside";
import { Grid, type GridColumn, type GridItem, type GridRow } from "../grid";
import { Button, Say } from "../states";
import { Asleep } from "./bar";
import { useNosql, useRecorded, why } from "./data";
import { everyRow, lookup, partitionOf, typable, type Table } from "./tables";

/** What's looked for: a value for each part of the partition key. Nothing is every row. */
export type Looked = Readonly<Record<string, string>> | null;
const PAGE = 100;
const MOST = 2000;
export const CELL = 240;

type Read = { columns: CqlRows["columns"]; rows: GridRow[]; next: string | null; ms: number; warnings: string[] };
/** Rows by the page. They're kept while they're on screen and nowhere else. */
function useRows(cql: string | undefined, may: boolean) {
  const { db, again: heard } = useNosql();
  const [read, set] = useState<Read>();
  const [error, fail] = useState("");
  const [asking, ask] = useState(false);
  const turn = useRef(0);
  const get = useCallback(
    async (after?: Read) => {
      if (!cql) return;
      const now = ++turn.current;
      ask(true);
      fail("");
      try {
        const said = await nosqlApi.cql(db.id, { query: cql, page_size: PAGE, ...(after?.next && { page_state: after.next }) });
        if (now !== turn.current) return;
        if (isCqlError(said)) throw new Error(said.error);
        if (said.kind !== "rows") throw new Error("It answered without rows.");
        set({ columns: said.columns, rows: [...(after?.rows ?? []), ...said.rows], next: said.page_state, ms: said.elapsed_ms ?? 0, warnings: said.warnings ?? [] });
        void heard();
      } catch (e) {
        if (now === turn.current) fail(why(e));
      } finally {
        if (now === turn.current) ask(false);
      }
    },
    [db.id, cql, heard],
  );
  const [of, setOf] = useState(cql);
  if (of !== cql) {
    setOf(cql);
    set(undefined);
    fail("");
  }
  const latest = useRef(get);
  latest.current = get;
  const have = read !== undefined && of === cql;
  useEffect(() => {
    if (!may || !cql || have) return;
    void latest.current();
  }, [may, cql, have]);
  // What's on its way for something else, or for nobody, is let go.
  useEffect(
    () => () => {
      turn.current++;
      ask(false);
    },
    [cql],
  );
  return { read, error, asking, again: () => get(), more: () => get(read) };
}

/** A table's rows, for somebody who pressed for them. */
export function TableRows({ table: t, looked, look }: { table: Table; looked: Looked; look: (of: Looked) => void }) {
  const recorded = useRecorded();
  const { db } = useNosql();
  const asked = looked ? lookup(t, looked) : { cql: everyRow(t) };
  const cql = "cql" in asked ? asked.cql : undefined;
  // Asleep: what's on screen stays, and nothing wakes it but a click.
  const asleep = db.state !== "running";
  const { read, error, asking, again, more } = useRows(cql, !asleep);
  const [opened, open] = useState<{ columns: Read["columns"]; row: GridRow }>();
  // By what's asked, not by the table: its tables are read again whenever somebody comes back, and the row that's open stays open then.
  const [of, setOf] = useState(cql);
  if (of !== cql) {
    setOf(cql);
    open(undefined);
  }
  // Read again, it's the one with the same key, wherever it stands by now. Not among them any more, it stays as it was read.
  const y = useMemo(() => {
    if (!opened || !read) return -1;
    const keyOf = (columns: Read["columns"], row: GridRow) => JSON.stringify([...t.partition_key, ...t.clustering_key].map((k) => row[columns.findIndex((c) => c.name === k)]));
    const key = keyOf(opened.columns, opened.row);
    return read.rows.findIndex((r) => r === opened.row || keyOf(read.columns, r) === key);
  }, [opened, read, t]);
  const one = opened && read && y >= 0 ? { columns: read.columns, row: read.rows[y] } : opened;
  const columns = useMemo(() => read?.columns.map((c): GridColumn => ({ name: c.name, type: c.type, key: t.partition_key.includes(c.name) || t.clustering_key.includes(c.name) })), [read?.columns, t]);
  const keyed = t.partition_key.every((k) => typable(t.columns.find((c) => c.name === k)?.type ?? ""));
  const only = (columns: Read["columns"], row: GridRow) => look(Object.fromEntries(t.partition_key.map((k) => [k, row[columns.findIndex((c) => c.name === k)] ?? ""])));
  const count = read?.rows.length ?? 0;
  return (
    <>
      {looked && (
        <div className="ns-looked">
          <button title="Take it off" onClick={() => look(null)}>
            {t.partition_key.map((k, i) => (
              <span key={k}>
                {i > 0 && "and "}
                {k} is <b>{looked[k] || "empty"}</b>
              </span>
            ))}
            <X />
          </button>
        </div>
      )}
      <div className="ns-rowsof" data-asking={(asking && !!read) || undefined}>
        {error && !read ? (
          <Say
            title={`Couldn't read ${t.name}`}
            action={
              looked ? (
                <Button onClick={() => look(null)}>Show every row</Button>
              ) : (
                <Button disabled={asking} onClick={() => void again()}>
                  {asking ? "Trying…" : "Try again"}
                </Button>
              )
            }
          >
            {error}
          </Say>
        ) : !read ? (
          asleep && !asking ? (
            <Asleep>{`The rows of ${t.name} can be read while it's awake.`}</Asleep>
          ) : (
            <Coming columns={t.columns.length} />
          )
        ) : (
          <Grid
            label={t.full}
            columns={columns!}
            rows={read.rows}
            cut={CELL}
            current={y < 0 ? undefined : y}
            open={(y) => open({ columns: read.columns, row: read.rows[y] })}
            items={keyed && !looked ? (y): GridItem[] => [{ name: `Only this ${partitionOf(t)}`, icon: KeyRound, run: () => only(read.columns, read.rows[y]) }] : undefined}
            end={read.next && !asking && !error && !asleep && count < MOST ? () => void more() : undefined}
          >
            {!count && (
              <p className="ns-norows">
                {looked ? "Nothing is stored under it" : "No rows yet"}
                {looked && <button onClick={() => look(null)}>Show every row</button>}
              </p>
            )}
          </Grid>
        )}
        {read && one && <RowBeside table={t} columns={one.columns} row={one.row} only={keyed && !looked ? () => only(one.columns, one.row) : undefined} close={() => open(undefined)} />}
      </div>
      <footer className="ns-foot">
        <span role="status">{read ? (read.next ? `The first ${formatCount(count)}` : `${formatCount(count)} ${count === 1 ? "row" : "rows"}`) : error || (asleep && !asking) ? "" : "Reading"}</span>
        {read?.next && count >= MOST && <span>{keyed ? "Look one up to find the others" : "The others can be read in CQL"}</span>}
        {read && error && <span data-bad="">{error}</span>}
        {read?.warnings[0] && <span title={read.warnings.join("\n")}>{read.warnings[0]}</span>}
        <span className="ns-kept">{recorded && "It's recorded who opens rows"}</span>
        <button className="rp-place rp-more" title={asleep ? "Read again. Wakes it" : "Read again"} aria-label="Read again" disabled={asking} onClick={() => void again()}>
          <RefreshCw data-turning={asking || undefined} />
        </button>
      </footer>
    </>
  );
}

function RowBeside({ table: t, columns, row, only, close }: { table: Table; columns: CqlRows["columns"]; row: GridRow; only?: () => void; close: () => void }) {
  return (
    <WholeRow title={`${t.name} ${row[columns.findIndex((c) => c.name === t.partition_key[0])] ?? ""}`} columns={columns} row={row} close={close}>
      {only && (
        <button className="ns-follow ns-under" onClick={only}>
          Everything under this {partitionOf(t)}
        </button>
      )}
    </WholeRow>
  );
}

/** One row with every value whole. */
export function WholeRow({ title, columns, row, close, children }: { title: string; columns: readonly { name: string; type: string }[]; row: GridRow; close: () => void; children?: ReactNode }) {
  return (
    <Beside title={title} close={close}>
      <dl className="ns-row">
        {columns.map((c, i) => {
          const v = row[i];
          return (
            <div key={i}>
              <dt>
                {c.name} <small>{c.type}</small>
              </dt>
              <dd data-code={/[<]/.test(c.type) || undefined}>{v === null ? <i>null</i> : v === "" ? <i>empty</i> : v}</dd>
              {v !== null && (
                <button className="rp-place rp-more" title="Copy" aria-label={`Copy ${c.name}`} onClick={() => void copyOrSay(v)}>
                  <Copy />
                </button>
              )}
            </div>
          );
        })}
      </dl>
      {children}
    </Beside>
  );
}

/** Finds rows the way this database does: by their whole partition key. */
export function LookUp({ table: t, look }: { table: Table; look: (of: Looked) => void }) {
  const [open, show] = useState(false);
  const [typed, type] = useState<Record<string, string>>({});
  const [wrong, say] = useState("");
  const id = useId();
  const parts = t.partition_key.map((k) => ({ name: k, type: t.columns.find((c) => c.name === k)?.type ?? "" }));
  if (!parts.every((p) => typable(p.type))) return null;
  const send = (e: FormEvent) => {
    e.preventDefault();
    const empty = parts.find((p) => !typed[p.name]);
    const asked = lookup(t, typed);
    if (empty || "column" in asked) return say(empty?.name ?? ("column" in asked ? asked.column : ""));
    look(typed);
    show(false);
  };
  return (
    <Popover
      open={open}
      onOpenChange={(to) => {
        show(to);
        say("");
      }}
    >
      <PopoverTrigger className="rp-place" aria-label="Look one up">
        <KeyRound />
        <span>Look one up</span>
      </PopoverTrigger>
      <PopoverPopup align="end" className="ns-lookup">
        <form onSubmit={send}>
          {parts.map((p, i) => (
            <label key={p.name}>
              <span>
                {p.name} <small>{p.type}</small>
              </span>
              <input
                autoFocus={i === 0}
                spellCheck={false}
                autoComplete="off"
                aria-invalid={wrong === p.name || undefined}
                aria-describedby={wrong === p.name ? id : undefined}
                value={typed[p.name] ?? ""}
                onChange={(e) => {
                  type({ ...typed, [p.name]: e.target.value });
                  say("");
                }}
              />
              {wrong === p.name && <em id={id} role="alert">{typed[p.name] ? `That isn't a ${p.type}` : "Type a value"}</em>}
            </label>
          ))}
          <Button type="submit" data-main>
            Look it up
          </Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}

/** Its rows before they're here. */
const Coming = ({ columns }: { columns: number }) => (
  <div className="ns-coming" aria-busy="true" style={{ gridTemplateColumns: `repeat(${Math.min(8, columns)}, 1fr)` }}>
    {Array.from({ length: Math.min(8, columns) * 9 }, (_, i) => (
      <i key={i} style={{ width: `${34 + ((i * 37) % 48)}%` }} />
    ))}
  </div>
);
