import { useEffect, useMemo, useState, type FormEvent } from "react";
import { ChevronDown, ListFilter, RefreshCw, Search, SquareTerminal, Table2, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Grid, type GridColumn, type GridItem } from "../grid";
import { useOpenCard } from "../open";
import { beside, orderIn, orderOf } from "../order";
import { Button, Heard, Lost, Say } from "../states";
import { momentAt } from "../trace";
import { Bar } from "./bar";
import { useSql, type Link, type Tables as All } from "./host";
import { useDefinitions, useDetail, useNamed, useRows, useTables, type Definitions } from "./read";
import { TableColumns } from "./table-columns";
import { TableList } from "./table-list";
import { RowBeside } from "./table-row";
import { calledOf, CELL, columnsOf, OPS, rowsSql, SORTABLE, usualSort, writtenSql, type Filter, type Op, type Table } from "./tables";

/** What somebody asked of a table. It isn't in the address, which would carry what they looked for. */
type Looked = { term: string; filters: readonly Filter[] };
const everything: Looked = { term: "", filters: [] };

/** A branch's tables. Names and sizes first; rows only of a table somebody opens, never because of a link. */
export function Tables() {
  const { at, asleep, Asleep, write, dialect } = useSql();
  const tables = useTables();
  const { asked, go } = usePageAddress();
  const { can } = useOpenCard();
  /** The tables whose rows somebody asked for, by what they're called. */
  const [looked, look] = useState<Readonly<Record<string, Looked>>>({});
  const all = tables.value;
  const listed = all?.tables.find((t) => calledOf(dialect, t) === asked.table);
  // Past where the list ends, one is asked for by its name.
  const past = all && !listed && all.total > all.tables.length ? asked.table : undefined;
  const others = useNamed(past ?? null);
  if (Asleep && (all ? past && !others.value && others.needsWake : tables.needsWake))
    return (
      <Shell>
        <Asleep>{all ? `${past} can be read once it's awake.` : "Its tables can be read once it's awake."}</Asleep>
      </Shell>
    );
  const open = (called: string, of?: Looked) => {
    if (can.contents) look((was) => ({ ...was, [called]: of ?? was[called] ?? everything }));
    // Its columns are known while it sleeps. Its rows wake it, once somebody asks for those.
    go({ table: called, sort: null, view: asleep && !of ? "columns" : null });
  };
  if (!all || (past && !others.value))
    return (
      <Shell>
        <Heard of={all ? others : tables} what={past ?? "its tables"}>
          {() => null}
        </Heard>
      </Shell>
    );
  const table = listed ?? others.value?.tables.find((t) => calledOf(dialect, t) === past);
  if (table) {
    const called = calledOf(dialect, table);
    return <One key={table.id} listed={table} all={all} looked={looked[called]} look={(of) => look((was) => ({ ...was, [called]: of }))} open={open} again={listed ? tables.again : others.again} />;
  }
  return (
    <Shell>
      {asked.table && <Lost clear={() => go({ table: null, sort: null, view: null }, true)}>{`${at.name} has no such table.${all.total > all.tables.length ? "" : " These are the ones it has."}`}</Lost>}
      {all.total ? (
        <>
          <TableList of={all} pick={(t) => open(calledOf(dialect, t))} />
          {asleep && all.asOf !== undefined && <p className="pg-asof">{`${at.name} is asleep. These are its tables as of ${momentAt(all.asOf)}.`}</p>}
        </>
      ) : (
        <Say title="No tables yet" action={can.contents && <Button data-main onClick={() => write(dialect.first)}>Create one in SQL</Button>}>
          {`They show up here once your code or a migration makes them in ${at.name}.`}
        </Say>
      )}
    </Shell>
  );
}

/** Before a table is open: which branch, and what's in it. */
function Shell({ children }: { children: React.ReactNode }) {
  const { menu } = useSql();
  return (
    <div className="pg-place">
      <Bar>{menu}</Bar>
      {children}
    </div>
  );
}

const MOST = 1000;
type One = { listed: Table; all: All; looked?: Looked; look: (of: Looked) => void; open: (called: string, of?: Looked) => void; again: () => Promise<void> };
function One({ listed, all, looked, look, open, again }: One) {
  const { at, asleep, Asleep, write, menu, dialect } = useSql();
  const { asked, go } = usePageAddress();
  const { value: detail, error: unread } = useDetail(listed);
  // The list has only the first of a wide one's columns. Its rows wait for the rest.
  const wide = listed.column_count > listed.columns.length;
  const table = useMemo(() => (wide && detail ? { ...listed, columns: columnsOf(detail.columns) } : listed), [wide, listed, detail]);
  const definitions = useDefinitions(listed);
  const { can } = useOpenCard();
  const [picking, choose] = useState(false);
  const rowsShown = !!looked && asked.view !== "columns";
  const { term, filters } = looked ?? everything;
  const sort = orderOf(asked.sort, (column) => table.columns.some(([name]) => name === column));
  const usual = useMemo(() => usualSort(table), [table]);
  const order = sort.length || !usual ? sort : [usual];
  const large = (table.rows ?? 0) > SORTABLE;

  const [typed, type] = useState(term);
  useEffect(() => type(term), [term]);
  useEffect(() => {
    if (typed === term || !looked) return;
    const id = setTimeout(() => look({ ...looked, term: typed }), 280);
    return () => clearTimeout(id);
  }, [typed, term, looked, look]);

  const [limit, setLimit] = useState(100);
  const by = orderIn(sort);
  // Its tables are read again whenever somebody comes back: the row that's open stays open then.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `by` is the whole of `sort`
  const view = useMemo(() => ({ term, filters, sort }), [term, filters, by]);
  const [viewed, setViewed] = useState(view);
  const [row, openRow] = useState<number>();
  if (viewed !== view) {
    setViewed(view);
    setLimit(100);
    openRow(undefined);
  }
  // Asleep: what's on screen stays, and nothing wakes it but a click.
  const [held, hold] = useState(asleep);
  if (!asleep && held) hold(false);
  const read = useRows(looked && !(held && asleep) && (!wide || detail || unread) ? rowsSql(dialect, table, view, limit + 1) : null);
  const rows = useMemo(() => read.rows?.slice(0, limit), [read.rows, limit]);
  const more = (read.rows?.length ?? 0) > limit;

  const indexed = useMemo(() => new Set([table.key[0], ...(detail?.indexes ?? []).map((i) => i.columns[0])]), [table, detail]);
  const columns = useMemo(
    () =>
      table.columns.map(([name, type]): GridColumn => {
        const link = detail?.references.find((l) => l.columns.length === 1 && l.columns[0] === name);
        return {
          name,
          type,
          key: table.key.includes(name),
          to: link && calledOf(dialect, { schema: link.schema, name: link.table }),
          unsorted: large && !indexed.has(name) ? "Without an index it takes too long to sort by this" : dialect.orderless?.test(type) ? "It has no order" : undefined,
        };
      }),
    [table, detail, indexed, large, dialect],
  );

  const filter = (f: Filter) => look({ term, filters: [...filters.filter((o) => o.column !== f.column || o.op !== f.op), f] });
  /** One can lead to a partition, which is no table of its own here. */
  const has = (called: string) => all.total > all.tables.length || all.tables.some((t) => calledOf(dialect, t) === called);
  const visit = (link: Link, values: readonly string[]) => {
    const called = calledOf(dialect, { schema: link.schema, name: link.table });
    if (has(called)) open(called, { term: "", filters: link.their_columns.map((column, i) => ({ column, op: "=", value: values[i] })) });
  };
  const items = (y: number, x: number): GridItem[] => {
    const [name] = table.columns[x];
    const v = rows![y][x];
    if (v !== null && v.length > CELL) return [];
    return [
      { name: "Only rows with this", icon: ListFilter, run: () => filter({ column: name, op: v === null ? "is null" : "=", value: v ?? "" }) },
      { name: "Rows without this", icon: X, run: () => filter({ column: name, op: v === null ? "is not null" : "≠", value: v ?? "" }) },
    ];
  };
  const narrowed = filters.length > 0 || !!term;
  const total = table.rows;
  const count = rows?.length ?? 0;

  return (
    <div className="pg-place">
      <Bar>
        {menu}
        <button className="rp-place pg-up" onClick={() => go({ table: null, sort: null, view: null })}>
          Tables
        </button>
        <span className="pg-slash">/</span>
        <Popover open={picking} onOpenChange={choose}>
          <PopoverTrigger className="rp-place pg-branch pg-table" aria-label={"Table " + calledOf(dialect, table)}>
            <Table2 />
            <span>{calledOf(dialect, table)}</span>
            <ChevronDown />
          </PopoverTrigger>
          <PopoverPopup align="start" className="pg-pick pg-pick-table">
            <TableList
              small
              of={all}
              value={listed}
              pick={(t) => {
                choose(false);
                if (t.id !== listed.id) open(calledOf(dialect, t));
              }}
            />
          </PopoverPopup>
        </Popover>
        {can.contents && <div className="pg-two" role="group" aria-label="Show">
          <button
            aria-pressed={rowsShown}
            onClick={() => {
              if (!looked) look(everything);
              go({ view: null }, true);
            }}
          >
            Rows
          </button>
          <button aria-pressed={!rowsShown} onClick={() => go({ view: "columns" }, true)}>
            Columns
          </button>
        </div>}
        {rowsShown && (
          <>
            <label className="pg-search">
              <Search />
              <input
                aria-label="Search rows"
                placeholder="Search rows"
                value={typed}
                onChange={(e) => type(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key !== "Escape" || !typed) return;
                  e.preventDefault();
                  type("");
                }}
              />
            </label>
            <FilterButton columns={columns} definitions={definitions} add={filter} />
          </>
        )}
        {can.contents && <button className="rp-place" title="Write this in SQL" aria-label="Write this in SQL" onClick={() => write(writtenSql(dialect, table, view))}>
          <SquareTerminal />
          <span>SQL</span>
        </button>}
      </Bar>
      {!rowsShown ? (
        <TableColumns
          table={table}
          definitions={definitions}
          open={(called) => {
            // From its columns to another's, so no row is shown on the way.
            if (has(called)) go({ table: called, sort: null, view: "columns" });
          }}
        />
      ) : (
        <>
          {filters.length > 0 && (
            <div className="pg-filters">
              {filters.map((f, i) => (
                <button key={f.column + f.op} title="Take it off" onClick={() => look({ term, filters: filters.filter((_, k) => k !== i) })}>
                  <b>{f.column}</b> {f.op} {!f.op.startsWith("is") && <b>{f.value === "" ? "nothing" : f.value}</b>}
                  <X />
                </button>
              ))}
            </div>
          )}
          <div className="pg-rows" data-asking={(read.asking && !!rows) || undefined}>
            {read.error ? (
              <Say
                title={`Couldn't read ${table.name}`}
                action={
                  narrowed ? (
                    <Button onClick={() => look(everything)}>Show every row</Button>
                  ) : (
                    <Button disabled={read.asking} onClick={() => void read.again()}>
                      {read.asking ? "Trying…" : "Try again"}
                    </Button>
                  )
                }
              >
                {tooLong(read.error)}
              </Say>
            ) : !rows ? (
              held && asleep && Asleep ? (
                <Asleep>{`The rows of ${table.name} can be read once it's awake.`}</Asleep>
              ) : (
                <Coming columns={table.columns.length} />
              )
            ) : (
              <Grid
                label={calledOf(dialect, table)}
                columns={columns}
                rows={rows}
                cut={CELL}
                sort={order}
                onSort={(column) => {
                  const now = order.find((s) => s.column === column);
                  const desc = !!now && !now.desc;
                  go({ sort: desc && column === usual?.column ? null : orderIn([{ column, desc }]) }, true);
                }}
                // A large one is only sorted by what has an index, and one with both columns in this order is rare.
                onBeside={
                  large
                    ? undefined
                    : (column) => {
                        // Nothing counts after a key, which no two rows share: it only stays first where somebody asked for that.
                        const before = order.filter((s) => sort.length > 0 || (s.column !== column && (table.key.length > 1 || s.column !== table.key[0])));
                        go({ sort: orderIn(beside(before, column)) }, true);
                      }
                }
                current={row}
                open={openRow}
                follow={(y, x) => {
                  const link = detail?.references.find((l) => l.columns.length === 1 && l.columns[0] === table.columns[x][0]);
                  if (link) visit(link, [rows[y][x]!]);
                }}
                items={items}
                end={more && !read.asking && limit < MOST ? () => setLimit(limit === 100 ? 300 : MOST) : undefined}
              >
                {!count && (
                  <p className="pg-norows">
                    {narrowed ? "No row matches" : "No rows yet"}
                    {narrowed && <button onClick={() => look(everything)}>Show every row</button>}
                  </p>
                )}
              </Grid>
            )}
            {rows && row !== undefined && rows[row] && <RowBeside table={table} row={rows[row]} detail={detail} close={() => openRow(undefined)} filter={filter} follow={visit} />}
          </div>
          <footer className="pg-foot">
            <span role="status">
              {!rows
                ? read.error || (held && asleep)
                  ? ""
                  : "Reading"
                : !more
                  ? `${formatCount(count)} ${count === 1 ? "row" : "rows"}`
                  : narrowed || total === null || total < count
                    ? `The first ${formatCount(count)}`
                    : `${formatCount(count)} of about ${formatCount(total)} rows`}
            </span>
            {more && limit >= MOST && <span>Filter to find the others</span>}
            {rows && table.columns.length < table.column_count && <span>{`The first ${table.columns.length} of ${table.column_count} columns`}</span>}
            <span className="pg-size">{table.bytes ? formatBytes(table.bytes) : ""}</span>
            <button
              className="pg-small"
              title={asleep ? `Read again. Wakes ${at.name}` : "Read again"}
              aria-label="Read again"
              disabled={read.asking}
              onClick={() => {
                hold(false);
                void read.again();
                if (!asleep) void again();
              }}
            >
              <RefreshCw data-turning={read.asking || undefined} />
            </button>
          </footer>
        </>
      )}
    </div>
  );
}

const tooLong = (e: Error) => (/ran past \d+ ms/.test(e.message) ? "It took more than 20 seconds, so it was stopped. A filter on a column with an index is faster." : e.message);

/** Its rows before they're here. */
const Coming = ({ columns }: { columns: number }) => (
  <div className="pg-coming" aria-busy="true" style={{ gridTemplateColumns: `repeat(${Math.min(8, columns)}, 1fr)` }}>
    {Array.from({ length: Math.min(8, columns) * 9 }, (_, i) => (
      <i key={i} style={{ width: `${34 + ((i * 37) % 48)}%` }} />
    ))}
  </div>
);

function FilterButton({ columns, definitions, add }: { columns: readonly GridColumn[]; definitions: Definitions; add: (f: Filter) => void }) {
  const { dialect } = useSql();
  const [open, show] = useState(false);
  const [column, setColumn] = useState(columns[0]?.name ?? "");
  const [op, setOp] = useState<Op>("=");
  const [value, setValue] = useState("");
  const { value: whole, ask } = definitions;
  const choices = whole?.columns.find((c) => c.name === column)?.labels;
  const picks = open && !!dialect.ownType?.(columns.find((c) => c.name === column)?.type ?? "");
  useEffect(() => {
    if (picks) ask();
  }, [picks, ask]);
  const says = !op.startsWith("is");
  const send = (e: FormEvent) => {
    e.preventDefault();
    add({ column, op, value: says ? value || (choices?.[0] ?? "") : "" });
    show(false);
    setValue("");
  };
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place" aria-label="Filter">
        <ListFilter />
        <span>Filter</span>
      </PopoverTrigger>
      <PopoverPopup align="end" className="pg-filterform">
        <form onSubmit={send}>
          <select aria-label="Column" value={column} onChange={(e) => (setColumn(e.target.value), setValue(""))}>
            {columns.map((c) => (
              <option key={c.name}>{c.name}</option>
            ))}
          </select>
          <select aria-label="Condition" value={op} onChange={(e) => setOp(e.target.value as Op)}>
            {OPS.map((o) => (
              <option key={o}>{o}</option>
            ))}
          </select>
          {says &&
            (choices && op !== "contains" ? (
              <select aria-label="Value" value={value || choices[0]} onChange={(e) => setValue(e.target.value)}>
                {choices.map((w) => (
                  <option key={w}>{w}</option>
                ))}
              </select>
            ) : (
              <input autoFocus aria-label="Value" placeholder="Value" spellCheck={false} autoComplete="off" value={value} onChange={(e) => setValue(e.target.value)} />
            ))}
          <Button type="submit" data-main>
            Filter
          </Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}
