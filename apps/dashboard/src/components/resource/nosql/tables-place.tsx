import { useMemo, useState, type ReactNode } from "react";
import { ChevronDown, SquareTerminal, Table2 } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import type { NosqlSchema, SchemaKeyspace } from "@/lib/nosql-api";
import { useDraft } from "@/lib/drafts";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { Pick } from "../settings";
import { Button, Heard, Lost, Say } from "../states";
import { Asleep, Bar } from "./bar";
import { BranchMenu } from "./branch-menu";
import { CopyButton } from "../copy";
import { calledIn, useNosql, useSchema } from "./data";
import { TableList } from "./table-list";
import { TableMade } from "./table-made";
import { LookUp, TableRows, type Looked } from "./table-rows";
import { everyRow, inOrder, lookup, replication, tablesOf, type Order, type Table } from "./tables";
import "./tables.css";

const ORDERS: readonly (readonly [Order, string])[] = [["size", "Largest first"], ["busiest", "Busiest first"], ["name", "By name"]];
export const firstTable = (datacenter: string) => `CREATE KEYSPACE app\n  WITH replication = {'class': 'NetworkTopologyStrategy', '${datacenter}': 3};\n\nCREATE TABLE app.items (\n  id uuid PRIMARY KEY,\n  name text,\n  made_at timestamp\n);`;

/** A branch's tables. Names and sizes first, then what one is made of; rows only on a press, never because of a link. */
export function Tables() {
  const { db, all, write } = useNosql();
  const { asked, go } = usePageAddress();
  const { can } = useOpenCard();
  const schema = useSchema(db);
  if (!schema.value && db.state !== "running")
    return (
      <Shell>
        <Asleep>Its tables can be read while it&apos;s awake.</Asleep>
      </Shell>
    );
  return (
    <Heard of={schema} what="its tables">
      {(s) => {
        const every = tablesOf(s, true);
        const table = every.find((t) => t.full === asked.table);
        if (table) return <One key={db.id + table.full} table={table} tables={table.keyspace.system ? every : every.filter((t) => !t.keyspace.system)} schema={s} />;
        const lost = asked.table && <Lost clear={() => go({ table: null }, true)}>{`${calledIn(all, db)} has no such table. These are the ones it has.`}</Lost>;
        if (s.keyspaces.some((k) => !k.system)) return <All schema={s} tables={every} lost={lost} />;
        return (
          <Shell>
            {lost}
            <Say title="No tables yet" action={can.contents && can.change && <Button data-main onClick={() => write(firstTable(db.datacenter))}>Make one in CQL</Button>}>
              They show up here once your code or a migration makes them.
            </Say>
          </Shell>
        );
      }}
    </Heard>
  );
}

/** Before a table is open: which branch, and what's in it. */
const Shell = ({ controls, children }: { controls?: ReactNode; children: ReactNode }) => (
  <div className="ns-place">
    <Bar>
      <BranchMenu />
      {controls}
    </Bar>
    {children}
  </div>
);

function All({ schema, tables, lost }: { schema: NosqlSchema; tables: readonly Table[]; lost: ReactNode }) {
  const { go } = usePageAddress();
  const [by, order] = useDraft<Order>("nosql:order", () => "size");
  const [keyspace, only] = useState("");
  const spaces = useMemo(() => [...schema.keyspaces].sort((a, b) => Number(a.system) - Number(b.system) || a.name.localeCompare(b.name)), [schema]);
  const own = spaces.filter((k) => !k.system);
  const one = spaces.find((k) => k.name === keyspace);
  const shown = useMemo(() => inOrder(tables.filter((t) => (keyspace === " " ? t.keyspace.system : keyspace ? t.keyspace.name === keyspace : !t.keyspace.system)), by), [tables, keyspace, by]);
  return (
    <Shell
      controls={
        <div className="ns-end">
          <Pick plain label="Keyspace" value={keyspace} onChange={only} options={[["", own.length === 1 ? own[0].name : "Every keyspace"], ...(own.length > 1 ? own.map((k) => [k.name, k.name] as const) : []), [" ", "The database's own"]]} />
          <Pick plain label="Order" value={by} onChange={order} options={ORDERS} />
          {schema.describe && <CopyButton text={schema.describe} label="Copy schema" className="rp-place" />}
        </div>
      }
    >
      {lost}
      {(one ?? (own.length === 1 && !keyspace)) && <Kept of={one ?? own[0]} />}
      <TableList key={keyspace} tables={shown} by={by} pick={(t) => go({ table: t.full })}>
        {(has) => <Others spaces={keyspace === " " ? spaces.filter((k) => k.system) : one ? [one] : own} has={has} />}
      </TableList>
    </Shell>
  );
}

/** How a keyspace keeps what's in it. */
const Kept = ({ of: k }: { of: SchemaKeyspace }) => (
  <p className="ns-space">{[`Replication ${replication(k)}`, `Durable writes ${k.durable_writes ? "on" : "off"}`, k.tablets === null ? "" : `Tablets ${k.tablets ? "on" : "off"}`].filter(Boolean).join(" · ")}</p>
);

/** Types and functions somebody made, found by the same words. */
function Others({ spaces, has }: { spaces: readonly SchemaKeyspace[]; has: string }) {
  const said = (args: string[], back: string) => `(${args.join(", ")}) → ${back}`;
  const all = spaces.flatMap((k) => [
    ...k.types.map((t) => ({ kind: "Type", name: `${k.name}.${t.name}`, says: t.fields.map((f) => `${f.name} ${f.type}`).join(", ") })),
    ...k.functions.map((f) => ({ kind: `Function in ${f.language}`, name: `${k.name}.${f.name}`, says: said(f.argument_types, f.return_type) })),
    ...k.aggregates.map((a) => ({ kind: "Aggregate", name: `${k.name}.${a.name}`, says: said(a.argument_types, a.return_type) })),
  ]);
  const found = all.filter((o) => !has || `${o.name} ${o.says}`.toLowerCase().includes(has));
  if (!found.length) return null;
  return (
    <section className="ns-others" data-other="">
      <h3>Types and functions</h3>
      {found.slice(0, 100).map((o) => (
        <div key={o.kind + o.name + o.says}>
          <span>{o.name}</span>
          <code title={o.says}>{o.says}</code>
          <small>{o.kind}</small>
        </div>
      ))}
    </section>
  );
}

function One({ table, tables, schema }: { table: Table; tables: readonly Table[]; schema: NosqlSchema }) {
  const { write } = useNosql();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const [picking, choose] = useState(false);
  /** Somebody pressed for its rows. It isn't in the address: a link never opens them. */
  const [rows, show] = useState(false);
  const [looked, look] = useState<Looked>(null);
  const listed = useMemo(() => inOrder(tables, "size"), [tables]);
  const asked = looked && lookup(table, looked);
  return (
    <div className="ns-place">
      <Bar>
        <BranchMenu />
        <button className="rp-place" onClick={() => go({ table: null })}>
          Tables
        </button>
        <span className="ns-slash">/</span>
        <Popover open={picking} onOpenChange={choose}>
          <PopoverTrigger className="rp-place ns-table" aria-label={"Table " + table.full}>
            <Table2 />
            <span>{table.full}</span>
            <ChevronDown />
          </PopoverTrigger>
          <PopoverPopup align="start" className="ns-pick ns-pick-table">
            <TableList
              small
              tables={listed}
              value={table}
              pick={(t) => {
                choose(false);
                go({ table: t.full });
              }}
            />
          </PopoverPopup>
        </Popover>
        {can.contents && (
          <div className="ns-two" role="group" aria-label="Show">
            <button aria-pressed={!rows} onClick={() => show(false)}>
              Columns
            </button>
            <button aria-pressed={rows} onClick={() => show(true)}>
              Rows
            </button>
          </div>
        )}
        <div className="ns-end">
          {rows && <LookUp table={table} look={look} />}
          {can.contents && (
            <button className="rp-place" title="Write this in CQL" onClick={() => write(`${asked && "cql" in asked ? asked.cql : everyRow(table)} LIMIT 100;`, table.keyspace.name)}>
              <SquareTerminal />
              <span>CQL</span>
            </button>
          )}
        </div>
      </Bar>
      {rows && can.contents ? <TableRows table={table} looked={looked} look={look} /> : <TableMade table={table} schema={schema} open={(full) => tables.some((t) => t.full === full) && go({ table: full })} />}
    </div>
  );
}
