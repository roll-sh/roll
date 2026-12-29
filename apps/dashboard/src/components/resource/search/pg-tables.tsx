import { useEffect, useState } from "react";
import { Check, ChevronDown, Table2 } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { api, formatBytes, type PgSchemaTable } from "@/lib/roll-api";
import { NamedList } from "../nosql/named-list";
import { sleeping, tablesFor } from "../postgres/run";
import { why } from "./data";

type Some = Awaited<ReturnType<typeof tablesFor>>;
const full = (t: PgSchemaTable) => (t.schema === "public" ? t.name : `${t.schema}.${t.name}`);

/** Those with `term` in their name. It may have fallen asleep since the list was read. */
const called = (endpoint: string, term: string) =>
  api.schema(endpoint, term).catch(async (e) => {
    if (!sleeping(e)) throw e;
    // More tables than are known while it sleeps.
    await api.start(endpoint);
    return api.schema(endpoint, term);
  });

/** A database's tables, read once somebody opens the list. In one with more than the server lists, what's typed is looked for there. */
export function PgTables({ endpoint, asleep, value, pick }: { endpoint?: string; asleep: boolean; value?: PgSchemaTable; pick: (t: PgSchemaTable) => void }) {
  const [open, show] = useState(false);
  const [all, set] = useState<Some>();
  const [wrong, say] = useState("");
  const [asked, ask] = useState("");
  const [others, hear] = useState<{ of: string; tables: PgSchemaTable[]; total: number; wrong?: string }>();
  const more = !!all && all.total > all.tables.length;
  const read = () => {
    show(true);
    ask("");
    if (all || !endpoint) return;
    say("");
    tablesFor(endpoint).then(set, (e) => say(why(e)));
  };
  const heard = others?.of === asked ? others : undefined;
  useEffect(() => {
    if (!more || !asked || !endpoint || heard) return;
    let here = true;
    const id = setTimeout(() => {
      called(endpoint, asked).then(
        (l) => here && hear({ ...l, of: asked }),
        (e) => here && hear({ of: asked, tables: [], total: 0, wrong: why(e) }),
      );
    }, 180);
    return () => {
      here = false;
      clearTimeout(id);
    };
  }, [more, asked, endpoint, heard]);
  const listed = new Set(all?.tables.map((t) => t.id));
  const items = all && [...all.tables, ...(others?.tables ?? []).filter((t) => !listed.has(t.id))];
  const looks = more && !!asked && !heard;
  return (
    <Popover open={open} onOpenChange={(o) => (o ? read() : show(false))}>
      <PopoverTrigger type="button" className="ls-pick" aria-label="Table" title={asleep && !all ? "Opening the list wakes the database" : undefined}>
        {value ? full(value) : "Choose a table"}
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup align="end" className="ns-pick ns-pick-table">
        {items ? (
          <NamedList
            small
            items={items}
            id={(t) => t.id}
            named={(l, term) => {
              const has = term.trim().toLowerCase();
              return l.filter((t) => (has.includes(".") ? `${t.schema}.${t.name}` : full(t)).toLowerCase().includes(has));
            }}
            value={value?.id}
            pick={(t) => (pick(t), show(false))}
            label="Tables"
            finds={more ? `Find one of ${all.total.toLocaleString("en-US")} tables` : "Find a table"}
            none={looks ? "Looking for it" : heard?.wrong ? "" : items.length ? "No table has that name" : "No tables there yet"}
            total={asked ? heard?.total : all.total}
            typed={ask}
            measure={(t) => t.bytes ?? 0}
            row={(t) => (
              <>
                <Table2 />
                <span title={full(t)}>{full(t)}</span>
                <small>{t.id === value?.id ? <Check /> : t.bytes !== null && formatBytes(t.bytes)}</small>
              </>
            )}
          >
            {() =>
              heard?.wrong && (
                <p role="alert">
                  Couldn&apos;t look through all of them.{" "}
                  <button type="button" onClick={() => hear(undefined)}>
                    Try again
                  </button>
                </p>
              )
            }
          </NamedList>
        ) : (
          <p className="se-waits" role={wrong ? "alert" : "status"}>
            {wrong || (asleep ? "Waking the database to read its tables" : "Reading its tables")}
          </p>
        )}
      </PopoverPopup>
    </Popover>
  );
}
