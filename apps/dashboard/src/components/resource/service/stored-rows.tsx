import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { ArrowUpRight, ChevronDown, KeyRound, ListFilter, RefreshCw, SquareTerminal, Table2, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { appsApi, type BrowseFilter, type BrowseOp, type TemplateColumns, type TemplateField, type TemplateTable } from "@/lib/apps-api";
import { kindOf, MAX_FILTERS, opsFor, PAGE, takesValue } from "@/lib/apps-browse";
import { formatCount } from "@/lib/format-count";
import { Grid, type GridColumn, type GridItem, type GridRow, type GridSort } from "../grid";
import { beside, orderIn, orderOf } from "../order";
import { Button, Failed, Say, Wait } from "../states";
import type { Desk } from "./desk";
import { browseOf, calledIn, cellOf, inWords, keyOf, likeIt, opName, sayFilter, shownRows, typeOf, usualSort, WORDS, written, type Kind } from "./stored";
import { StoredList } from "./stored-list";
import { Coming, GetFile, isUp, NotUp, OneRow } from "./stored-parts";
import { refusalOf } from "./words";

/** Rows that are read one after the other. Past these a filter finds the others sooner. */
const MOST = 2000;
const CELL = 200;

/** What each column is. Names only, but a collection's can say something too, so they're kept here and nowhere else. */
function useFields({ app }: Desk, t: TemplateTable, up: boolean) {
  const [said, set] = useState<{ value?: TemplateColumns; error?: Error }>({});
  const read = useCallback(
    () =>
      appsApi.templateColumns(app.id, app.name, t.name, { database: t.database }).then(
        (value) => set({ value }),
        (error: Error) => set((was) => ({ ...was, error })),
      ),
    [app.id, app.name, t.name, t.database],
  );
  const have = !!said.value;
  useEffect(() => {
    if (up && !have) void read();
  }, [up, have, read]);
  return { ...said, again: read };
}

type Asked = { sort: readonly GridSort[]; filters: readonly BrowseFilter[] };
type Read = { of: Asked; columns: string[]; rows: GridRow[]; more: boolean };
/** Rows, some more each time the end is near. What they replace stays until they're here. */
function useRows({ app }: Desk, t: TemplateTable, asked: Asked | null, up: boolean) {
  const [read, set] = useState<Read>();
  const [error, fail] = useState<Error>();
  const [asking, ask] = useState(false);
  const turn = useRef(0);
  const get = useCallback(
    async (after?: Read) => {
      if (!asked) return;
      const now = ++turn.current;
      ask(true);
      fail(undefined);
      try {
        const from = after?.rows.length ?? 0;
        const said = await appsApi.templateQuery(app.id, app.name, { browse: browseOf(t, asked.sort, asked.filters, from) }, from ? 4 * PAGE : PAGE);
        if (now === turn.current) set({ of: asked, columns: said.columns, rows: [...(after?.rows ?? []), ...shownRows(said.rows)], more: said.cut !== null && said.rows.length > 0 });
      } catch (e) {
        if (now === turn.current) fail(e as Error);
      }
      if (now === turn.current) ask(false);
    },
    [app.id, app.name, t, asked],
  );
  const latest = useRef(get);
  latest.current = get;
  const have = read?.of === asked;
  useEffect(() => {
    if (up && asked && !have) void latest.current();
  }, [up, asked, have]);
  // What's on its way for something else is let go.
  useEffect(
    () => () => {
      turn.current++;
      ask(false);
    },
    [asked],
  );
  return { read, error, asking, again: () => void get(), more: () => void get(read) };
}

type Props = {
  desk: Desk;
  template: Kind;
  table: TemplateTable;
  tables: readonly TemplateTable[];
  cut: boolean;
  /** What somebody asked of its rows. Nothing until they did. */
  looked?: readonly BrowseFilter[];
  look: (filters: readonly BrowseFilter[]) => void;
  open: (t: TemplateTable, filters?: readonly BrowseFilter[]) => void;
  write: (query: string) => void;
  before: ReactNode;
};
/** One table: its columns, and its rows for somebody who pressed for them. */
export function StoredRows({ desk, template, table, tables, cut, looked, look, open, write, before }: Props) {
  const { asked, go } = desk;
  const words = WORDS[template];
  const up = isUp(desk);
  const called = calledIn(tables);
  const several = called(table) !== table.name;
  const [picking, choose] = useState(false);
  const fields = useFields(desk, table, up);
  const known = fields.value?.fields;
  const shows = !!looked && asked.show !== "columns";
  const usual = known ? usualSort(template, known, table.rows) : fields.error ? null : undefined;
  const about = useMemo(() => new Map((known ?? []).map((f) => [f.name, f])), [known]);
  const chosen = orderOf(asked.sort, (column) => about.has(column));
  const order = chosen.length ? chosen : usual === undefined ? undefined : usual ? [usual] : [];
  // The same order again is the same rows, however often the names are heard.
  const sort = useMemo(() => order, [order === undefined, orderIn(order ?? [])]); // eslint-disable-line react-hooks/exhaustive-deps
  const now = useMemo<Asked | null>(() => (looked && sort ? { sort, filters: looked } : null), [looked, sort]);
  const { read, error, asking, again, more } = useRows(desk, table, now, up && shows);
  const [row, openRow] = useState<number>();
  useEffect(() => openRow(undefined), [now]);

  /** The table a foreign key points at, where it's one of these. */
  const target = useCallback((f: TemplateField | undefined) => f?.references && tables.find((t) => t.name === f.references!.table && t.database === (f.references!.database ?? table.database)), [tables, table.database]);
  /** A collection's fields are those of its first documents, and the server sorts by no other. */
  const unnamed = known ? "The first 100 documents don't have it. Only a query can sort by it" : `Couldn't read what the ${words.columns.toLowerCase()} are`;
  const columns = useMemo(
    () =>
      // MySQL names no columns where it finds no rows.
      (read?.columns.length ? read.columns : read ? [...about.keys()] : []).map((name): GridColumn => {
        const f = about.get(name);
        const to = target(f);
        return { name, type: typeOf(f), key: f?.primary_key, to: to && called(to), unsorted: f ? (kindOf(f, template) === "json" ? "It has no order" : undefined) : unnamed };
      }),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `called` follows from the tables, which `target` has
    [read?.columns, about, target, template, unnamed],
  );
  const rows = useMemo(() => read?.rows.map((r) => r.map((v, i) => cellOf(about.get(read.columns[i]), v))), [read, about]);
  const filters = looked ?? [];
  const filter = (f: BrowseFilter) => look([...filters.filter((o) => o.column !== f.column || o.op !== f.op), f].slice(-MAX_FILTERS));
  const follow = (y: number, x: number) => {
    const f = about.get(read!.columns[x]);
    const to = target(f);
    if (to) open(to, [{ column: f!.references!.column, op: "eq", value: read!.rows[y][x]! }]);
  };
  const narrower = (y: number, x: number): GridItem[] => likeIt(about.get(read!.columns[x]), template, read!.rows[y][x]).map(({ name, filter: f }, i) => ({ name: inWords(name, words), icon: i ? X : ListFilter, run: () => filter(f) }));
  const count = rows?.length ?? 0;
  const says = (n: number) => `${formatCount(n)} ${n === 1 ? words.row : words.rows}`;
  const reset = () => {
    look([]);
    if (asked.sort) go({ sort: null }, true);
  };

  return (
    <>
      <div className="ns-bar">
        {before}
        <button type="button" className="rp-place" onClick={() => go({ table: null, sort: null, show: null })}>
          {words.all}
        </button>
        <span className="ns-slash">/</span>
        <Popover open={picking} onOpenChange={choose}>
          <PopoverTrigger className="rp-place ns-branch ns-table" aria-label={`${words.one} ${called(table)}`}>
            <Table2 />
            <span>{called(table)}</span>
            <ChevronDown />
          </PopoverTrigger>
          <PopoverPopup align="start" className="ns-pick ns-pick-table">
            <StoredList
              small
              template={template}
              tables={tables}
              value={table}
              pick={(t) => {
                choose(false);
                if (t !== table) open(t);
              }}
            />
          </PopoverPopup>
        </Popover>
        <div className="ns-two" role="group" aria-label="Show">
          <button
            type="button"
            aria-pressed={shows}
            onClick={() => {
              if (!looked) look([]);
              go({ show: null }, true);
            }}
          >
            {words.rows[0].toUpperCase() + words.rows.slice(1)}
          </button>
          <button type="button" aria-pressed={!shows} onClick={() => go({ show: "columns" }, true)}>
            {words.columns}
          </button>
        </div>
        <div className="ns-end">
          {shows && !!known?.length && <FilterButton template={template} fields={known} add={filter} />}
          <button type="button" className="rp-place" title="Write this as a query" aria-label="Write this as a query" onClick={() => write(written(template, table, several, sort ?? [], filters))}>
            <SquareTerminal />
            <span>Query</span>
          </button>
        </div>
      </div>
      {!shows ? (
        <Made desk={desk} words={words} fields={fields} tables={tables} open={(t) => go({ table: keyOf(t), sort: null, show: "columns" })} target={target} called={called} up={up} />
      ) : (
        <>
          {filters.length > 0 && (
            <div className="ns-looked">
              {filters.map((f, i) => {
                const { column, op, value } = sayFilter(f);
                return (
                  <button type="button" key={f.column + f.op} title="Take it off" onClick={() => look(filters.filter((_, k) => k !== i))}>
                    <b>{column}</b> {op} {value && <b>{value}</b>}
                    <X />
                  </button>
                );
              })}
            </div>
          )}
          <div className="ns-rowsof" data-asking={(asking && !!rows) || undefined}>
            {error && !asking ? (
              <Say title={`Couldn't read ${table.name}`} action={filters.length || asked.sort ? <Button onClick={reset}>{`Show every ${words.row}`}</Button> : <Button onClick={again}>Try again</Button>}>
                {refusalOf(error)}
              </Say>
            ) : !rows ? (
              up ? (
                <Coming columns={known?.length || 6} />
              ) : (
                <NotUp desk={desk} what={`The ${words.rows} of ${table.name}`} />
              )
            ) : (
              <Grid
                label={called(table)}
                columns={columns}
                rows={rows}
                cut={CELL}
                sort={sort}
                onSort={(column) => {
                  const was = sort?.find((s) => s.column === column);
                  const desc = !!was && !was.desc;
                  const same = usual?.column === column && usual.desc === desc;
                  go({ sort: same ? null : orderIn([{ column, desc }]) }, true);
                }}
                onBeside={(column) => {
                  // Nothing counts after a key, which no two rows share: it only stays first where somebody asked for that.
                  const alone = template === "mongodb" || (usual && about.get(usual.column)?.primary_key && known?.filter((f) => f.primary_key).length === 1);
                  const before = chosen.length || !usual || alone || usual.column === column ? chosen : [usual];
                  go({ sort: orderIn(beside(before, column)) }, true);
                }}
                current={row}
                open={openRow}
                follow={follow}
                items={narrower}
                end={read!.more && !asking && up && count < MOST ? more : undefined}
              >
                {!count && (
                  <p className="ns-norows">
                    {filters.length ? `No ${words.row} matches` : `No ${words.rows} yet`}
                    {filters.length > 0 && (
                      <button type="button" onClick={reset}>{`Show every ${words.row}`}</button>
                    )}
                  </p>
                )}
              </Grid>
            )}
            {rows && !error && row !== undefined && rows[row] && (
              <OneRow
                title={nameOf(table, words.row, columns, rows[row])}
                columns={columns}
                row={rows[row]}
                close={() => openRow(undefined)}
                follow={(x) => follow(row, x)}
                extra={(x) => {
                  const [like] = narrower(row, x);
                  return like && <button type="button" className="rp-place rp-more" title={like.name} aria-label={`${like.name}: ${columns[x].name}`} onClick={like.run}><ListFilter /></button>;
                }}
              />
            )}
          </div>
          <footer className="ns-foot">
            <span role="status">
              {!rows || error ? (asking ? "Reading" : "") : !read!.more ? says(count) : filters.length || table.rows === null || table.rows < count || cut ? `The first ${formatCount(count)}` : `${formatCount(count)} of about ${says(table.rows)}`}
            </span>
            {rows && read!.more && count >= MOST && <span>Filter to find the others</span>}
            <span className="ns-kept">{`It's recorded who opens ${words.rows}`}</span>
            {!!count && !error && <GetFile desk={desk} name={table.name} ask={() => ({ browse: browseOf(table, sort ?? [], filters, 0) })} />}
            <button type="button" className="rp-place rp-more" title={up ? "Read again" : "It isn't running"} aria-label="Read again" disabled={asking || !up || !now} onClick={() => (again(), void fields.again())}>
              <RefreshCw data-turning={asking || undefined} />
            </button>
          </footer>
        </>
      )}
    </>
  );
}
/** `orders 1042`, by its key where that's short enough to be a name. */
function nameOf(t: TemplateTable, row: string, columns: readonly GridColumn[], values: GridRow) {
  const key = columns.flatMap((c, i) => (c.key ? [values[i] ?? ""] : []));
  return key.length && key.join().length <= 48 ? `${t.name} ${key.join(", ")}` : `One ${row} of ${t.name}`;
}

type MadeProps = { desk: Desk; words: (typeof WORDS)[Kind]; fields: ReturnType<typeof useFields>; tables: readonly TemplateTable[]; open: (t: TemplateTable) => void; target: (f: TemplateField | undefined) => TemplateTable | undefined | null | false; called: (t: TemplateTable) => string; up: boolean };
/** What a table is made of. None of its rows. */
function Made({ desk, words, fields: { value, error, again }, open, target, called, up }: MadeProps) {
  if (!value) return <div className="ns-rowsof">{error ? <Failed what={`its ${words.columns.toLowerCase()}`} error={error} again={again} /> : up ? <Wait /> : <NotUp desk={desk} what={`Its ${words.columns.toLowerCase()}`} />}</div>;
  const all = value.fields ?? value.columns.map((name): TemplateField => ({ name, type: "", nullable: false, primary_key: false }));
  return (
    <div className="ns-made">
      <div>
        <table>
          <thead>
            <tr>
              <th scope="col">{words.columns.slice(0, -1)}</th>
              <th scope="col">Type</th>
              <th scope="col">
                <span className="sr-only">More</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {all.map((f) => {
              const to = target(f);
              return (
                <tr key={f.name}>
                  <td>
                    {f.name}
                    {f.primary_key && <KeyRound aria-label="Key" />}
                  </td>
                  <td>
                    <code>{f.type.replaceAll("|", " or ")}</code>
                  </td>
                  <td>
                    {to && (
                      <button type="button" className="ns-follow" onClick={() => open(to)}>
                        {called(to)}
                        <ArrowUpRight />
                      </button>
                    )}
                    {f.nullable && <span>{words.columns === "Fields" ? "Not in every one" : "Can be null"}</span>}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
        {!all.length && <p className="ns-why">{`Nothing is in it yet, so it has no ${words.columns.toLowerCase()}.`}</p>}
        {words.columns === "Fields" && !!all.length && <p className="ns-why">What its first 100 documents have.</p>}
        {value.cut && <p className="ns-why">{`The first ${formatCount(all.length)}.`}</p>}
      </div>
    </div>
  );
}

/** What a column of its kind can be asked for. */
function FilterButton({ template, fields, add }: { template: Kind; fields: readonly TemplateField[]; add: (f: BrowseFilter) => void }) {
  const [open, show] = useState(false);
  const [column, setColumn] = useState(fields[0].name);
  const field = fields.find((f) => f.name === column) ?? fields[0];
  const ops = opsFor(field, template);
  const [picked, setOp] = useState<BrowseOp>("eq");
  const op = ops.includes(picked) ? picked : ops[0];
  const [value, setValue] = useState("");
  const kind = kindOf(field, template);
  const choices = /^enum\((.*)\)$/.exec(field.type)?.[1].match(/'(?:[^']|'')*'/g)?.map((w) => w.slice(1, -1).replaceAll("''", "'"));
  const pick = choices && op !== "contains";
  const send = (e: FormEvent) => {
    e.preventDefault();
    add({ column: field.name, op, ...(takesValue(op) && { value: value || (pick ? choices[0] : "") }) });
    show(false);
    setValue("");
  };
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place" aria-label="Filter">
        <ListFilter />
        <span>Filter</span>
      </PopoverTrigger>
      <PopoverPopup align="end" className="sd-filter">
        <form onSubmit={send}>
          <select aria-label={WORDS[template].columns.slice(0, -1)} value={field.name} onChange={(e) => (setColumn(e.target.value), setValue(""))}>
            {fields.map((f) => (
              <option key={f.name}>{f.name}</option>
            ))}
          </select>
          <select aria-label="Condition" value={op} onChange={(e) => setOp(e.target.value as BrowseOp)}>
            {ops.map((o) => (
              <option key={o} value={o}>
                {opName(o)}
              </option>
            ))}
          </select>
          {takesValue(op) &&
            (pick ? (
              <select aria-label="Value" value={value || choices[0]} onChange={(e) => setValue(e.target.value)}>
                {choices.map((w) => (
                  <option key={w}>{w}</option>
                ))}
              </select>
            ) : (
              <input
                autoFocus
                key={kind}
                required={kind !== "text"}
                aria-label="Value"
                placeholder="Value"
                type={kind === "date" ? "date" : kind === "timestamp" ? "datetime-local" : "text"}
                inputMode={kind === "number" ? "decimal" : undefined}
                spellCheck={false}
                autoComplete="off"
                value={value}
                onChange={(e) => setValue(e.target.value)}
              />
            ))}
          <Button type="submit" data-main="">
            Filter
          </Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}
