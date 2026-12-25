import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Check, ChevronRight, Eye, Mails, Search, Table2 } from "lucide-react";
import type { TemplateTable } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { calledIn, keyOf, WORDS, type Kind } from "./stored";

type Props = { template: Kind; tables: readonly TemplateTable[]; /** The open one. */ value?: TemplateTable; /** Left out where nothing in them can be opened. */ pick?: (t: TemplateTable) => void; /** In a menu. */ small?: boolean };

/** What a database holds, by name, and about how much is in each. Never what's in one. */
export function StoredList({ template, tables, value, pick, small }: Props) {
  const words = WORDS[template];
  const [term, find] = useState("");
  const [cursor, move] = useState(() => Math.max(0, value ? tables.indexOf(value) : 0));
  const list = useRef<HTMLDivElement>(null);
  const called = useMemo(() => calledIn(tables), [tables]);
  const found = useMemo(() => {
    const asked = term.trim().toLowerCase();
    return asked ? tables.filter((t) => called(t).toLowerCase().includes(asked)) : tables;
  }, [tables, term, called]);
  // By size where the server says it: a table of few long rows is the big one.
  const sized = tables.some((t) => typeof t.bytes === "number");
  const much = (t: TemplateTable) => (sized ? t.bytes : t.rows) ?? null;
  const most = tables.reduce((n, t) => Math.max(n, much(t) ?? 0), 1);
  useEffect(() => {
    list.current?.children[cursor]?.scrollIntoView({ block: "nearest" });
  }, [cursor]);
  const keys = (e: KeyboardEvent) => {
    const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (by) move((i) => Math.max(0, Math.min(found.length - 1, i + by)));
    else if (e.key === "Enter" && found[cursor] && pick) pick(found[cursor]);
    else return;
    e.preventDefault();
  };
  const field = (small ? tables.length > 6 : tables.length > 8) && (
    <label className="ns-find">
      <Search />
      <input
        autoFocus={small || matchMedia("(pointer: fine)").matches}
        aria-label={`Find a ${words.one}`}
        placeholder={`Find a ${words.one}`}
        value={term}
        onChange={(e) => {
          find(e.target.value);
          move(0);
        }}
      />
    </label>
  );
  const Icon = template === "rabbitmq" ? Mails : Table2;
  const about = (t: TemplateTable) =>
    [t.rows !== null && template !== "rabbitmq" && "About, as the database last counted", typeof t.bytes === "number" && `${formatBytes(t.bytes)}${template === "rabbitmq" ? "" : " with its indexes"}`].filter(Boolean).join(". ") || undefined;
  const rows = (t: TemplateTable) => {
    const several = t.database !== tables[0].database || tables.at(-1)!.database !== tables[0].database;
    const inside = (
      <>
        {t.kind === "view" ? <Eye /> : <Icon />}
        <span>
          {several && <i>{t.database}.</i>}
          {t.name}
        </span>
        {!small && <em>{much(t) !== null && <i style={{ transform: `scaleX(${much(t)! / most})` }} />}</em>}
        <small title={about(t)}>{t.rows === null ? (/view/.test(t.kind) ? "View" : "Not counted") : `${formatCount(t.rows)}${small ? "" : ` ${t.rows === 1 ? words.row : words.rows}`}`}</small>
      </>
    );
    return inside;
  };
  return (
    <div className={small ? "ns-tablepick" : "ns-tables sd-list"} onKeyDown={pick && keys}>
      {field}
      {pick ? (
        <div className="ns-all" ref={list} role="listbox" aria-label={words.all} tabIndex={field ? undefined : 0}>
          {found.map((t, i) => (
            <button key={keyOf(t)} role="option" aria-selected={t === value} data-cursor={i === cursor} onPointerMove={() => i !== cursor && move(i)} onClick={() => pick(t)}>
              {rows(t)}
              {small ? t === value && <Check /> : <ChevronRight />}
            </button>
          ))}
        </div>
      ) : (
        <ul className="ns-all" ref={list as never} aria-label={words.all}>
          {found.map((t) => (
            <li key={keyOf(t)}>{rows(t)}</li>
          ))}
        </ul>
      )}
      {!found.length && <p>{`No ${words.one} has that name`}</p>}
    </div>
  );
}
