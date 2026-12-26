import { memo, useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Check, ChevronRight, Eye, Search, Table2 } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { useSql, type Tables } from "./host";
import { useNamed } from "./read";
import { calledOf, HELD, type Table } from "./tables";

type Props = { of: Tables; /** The open one. */ value?: Table; pick: (t: Table) => void; /** In a menu: names and rows only. */ small?: boolean };

/** What was typed, once somebody stops for a moment. */
function usePaused(typed: string) {
  const [paused, set] = useState(typed);
  useEffect(() => {
    const id = setTimeout(() => set(typed), 180);
    return () => clearTimeout(id);
  }, [typed]);
  return paused;
}

/** A thousand of them can be there, so only the two the cursor leaves and enters are drawn again. */
const Row = memo(function Row({ t, i, home, counter, at, open, asked, share, small, move, pick }: { t: Table; i: number; /** The schema that goes unsaid. */ home: string; /** Whose count its rows are. */ counter: string; at: boolean; open: boolean; asked: string; share: number; small?: boolean; move: (i: number) => void; pick: (t: Table) => void }) {
  const holds = (c: string) => Number(c.toLowerCase().includes(asked));
  const columns = small ? [] : asked ? [...t.columns].sort((a, b) => holds(b[0]) - holds(a[0])) : t.columns;
  const Icon = t.kind === "view" ? Eye : Table2;
  return (
    <button role="option" aria-selected={open} data-cursor={at} onPointerMove={at ? undefined : () => move(i)} onClick={() => pick(t)}>
      <Icon />
      <span>
        {t.schema !== home && <i>{t.schema}.</i>}
        {t.name}
      </span>
      {!small && <small className="pg-columns">{columns.slice(0, 30).map(([c]) => c).join(", ")}</small>}
      <small title={t.rows === null ? undefined : `About, as ${counter} last counted`}>{t.kind === "view" ? "View" : t.rows === null ? "" : `${formatCount(t.rows)}${small ? "" : t.rows === 1 ? " row" : " rows"}`}</small>
      {!small && (
        <>
          <em>{t.bytes !== undefined && <i style={{ transform: `scaleX(${share})` }} />}</em>
          {t.bytes === null ? <small title={HELD}>Locked</small> : <small>{t.bytes ? formatBytes(t.bytes) : ""}</small>}
          <ChevronRight />
        </>
      )}
      {small && open && <Check />}
    </button>
  );
});

/** A database's tables, by size, or found by a part of a name. Never one of their rows. */
export function TableList({ of: { tables, total, cut }, value, pick, small }: Props) {
  const [term, find] = useState("");
  const [cursor, move] = useState(() => Math.max(0, tables.findIndex((t) => t.id === value?.id)));
  const list = useRef<HTMLDivElement>(null);
  const asked = term.trim().toLowerCase();
  // It has more than the list does, so the database is asked for those too.
  const more = total > tables.length;
  const { asleep, dialect } = useSql();
  const paused = usePaused(asked);
  const others = useNamed(more && paused ? paused : null);
  const looks = more && !!asked && !asleep && (paused !== asked || (!others.value && !others.error));
  const found = useMemo(() => {
    if (!asked) return tables;
    const listed = new Set(tables.map((t) => t.id));
    const [named, holding]: Table[][] = [[], []];
    for (const t of [...tables, ...(others.value?.tables ?? []).filter((t) => !listed.has(t.id))]) {
      if ((asked.includes(".") ? `${t.schema}.${t.name}` : calledOf(dialect, t)).toLowerCase().includes(asked)) named.push(t);
      // A column's name finds its tables too, after those that are called so.
      else if (t.columns.some(([c]) => c.toLowerCase().includes(asked))) holding.push(t);
    }
    return [...named, ...holding];
  }, [tables, others.value, asked, dialect]);
  /** The database tells neither how many rows a table has nor how large it is. */
  const uncounted = tables.every((t) => t.rows === null && t.bytes === undefined);
  const most = tables.reduce((n, t) => Math.max(n, t.bytes ?? 0), 1);
  useEffect(() => {
    list.current?.children[cursor]?.scrollIntoView({ block: "nearest" });
  }, [cursor]);
  const latest = useRef(pick);
  latest.current = pick;
  const picked = useCallback((t: Table) => latest.current(t), []);
  const keys = (e: KeyboardEvent) => {
    const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (by) move((i) => Math.max(0, Math.min(found.length - 1, i + by)));
    else if (e.key === "Enter" && found[cursor]) pick(found[cursor]);
    else return;
    e.preventDefault();
  };
  const field = (small || tables.length > 6) && (
    <label className="pg-find">
      <Search />
      <input
        autoFocus={small || matchMedia("(pointer: fine)").matches}
        aria-label="Find a table"
        placeholder={more ? `Find one of ${total.toLocaleString("en-US")} tables` : small ? "Find a table" : "Find a table or a column"}
        value={term}
        onChange={(e) => {
          find(e.target.value);
          move(0);
        }}
      />
    </label>
  );
  return (
    <div className={small ? "pg-tablepick" : "pg-tables"} data-uncounted={uncounted || undefined} onKeyDown={keys}>
      {field}
      <div ref={list} role="listbox" aria-label="Tables" tabIndex={field ? undefined : 0}>
        {found.map((t, i) => (
          <Row key={t.id} t={t} i={i} home={dialect.home} counter={dialect.name} at={i === cursor} open={t.id === value?.id} asked={asked} share={Math.min(1, (t.bytes ?? 0) / most)} small={small} move={move} pick={picked} />
        ))}
      </div>
      {!found.length && !looks && !others.error && !(more && asleep) && <p>No table{more ? "" : " or column"} has that name</p>}
      {more && !asked && <p className="pg-most">{`The largest ${tables.length.toLocaleString("en-US")} of ${total.toLocaleString("en-US")}`}</p>}
      {more && asked && asleep && <p className="pg-most">{`Only the largest ${tables.length.toLocaleString("en-US")} can be found while it's asleep`}</p>}
      {cut && <p className="pg-most">{`Only the first ${tables.length.toLocaleString("en-US")} are here. SQL reaches the others.`}</p>}
      {others.error && !looks && (
        <p className="pg-most">
          Couldn&apos;t look through all of them.{" "}
          <button className="pg-follow" onClick={() => void others.again()}>
            Try again
          </button>
        </p>
      )}
      {!!others.value && !looks && others.value.total > others.value.tables.length && <p className="pg-most">{`${others.value.total.toLocaleString("en-US")} have that in their name. Type more of it.`}</p>}
    </div>
  );
}
