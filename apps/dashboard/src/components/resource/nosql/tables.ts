import { formatCount } from "@/lib/format-count";
import type { NosqlSchema, SchemaKeyspace, SchemaTable, SchemaView } from "@/lib/nosql-api";
import { qualified, quoteIdent, selectAll, splitStatements, stripComments } from "@/lib/nosql-cql";

/** A table or a view, where it is, and what it takes. */
export type Table = SchemaTable & { keyspace: SchemaKeyspace; view?: Pick<SchemaView, "base_table" | "where_clause">; bytes: number; full: string };

/** On disk and still in memory: what's stored in it, wherever that is. */
const bytesOf = (t: SchemaTable) => (t.stats?.live_bytes ?? 0) + (t.stats?.memtable_bytes ?? 0);
const from = (keyspace: SchemaKeyspace, t: SchemaTable | SchemaView): Table => ({
  ...t,
  keyspace,
  bytes: bytesOf(t),
  full: `${keyspace.name}.${t.name}`,
  view: "base_table" in t ? { base_table: t.base_table, where_clause: t.where_clause } : undefined,
});
/** Every table and view, the database's own ones only when asked for. */
export const tablesOf = (schema: NosqlSchema, system = false): Table[] => schema.keyspaces.filter((k) => system || !k.system).flatMap((k) => [...k.tables, ...k.views].map((t) => from(k, t)));

export type Order = "size" | "busiest" | "name";
const work = (t: Table) => (t.stats?.reads ?? 0) + (t.stats?.writes ?? 0);
export const inOrder = (tables: readonly Table[], by: Order) =>
  [...tables].sort((a, b) => (by === "size" ? b.bytes - a.bytes : by === "busiest" ? work(b) - work(a) : 0) || a.full.localeCompare(b.full));
export const largest = (tables: readonly Table[]) => inOrder(tables, "size");
export { work };

/** Those a word is in: by their own name first, then by a column's. */
export function named(tables: readonly Table[], term: string) {
  const has = term.trim().toLowerCase();
  if (!has) return tables;
  const own = new Set(tables.filter((t) => t.full.toLowerCase().includes(has)));
  return [...own, ...tables.filter((t) => !own.has(t) && t.columns.some((c) => c.name.toLowerCase().includes(has)))];
}

/** One partition of a table is one of these: "cart", "customer and day". */
export const partitionOf = (t: SchemaTable) => t.partition_key.map((k) => k.replace(/_id$/, "")).join(" and ");
/** How many it has. The server adds up what each of its files holds and what's in memory, so one that's in two of them is counted twice. */
export const partitionsOf = (t: SchemaTable) => t.stats && (t.stats.partitions === 1 ? "1 partition" : `${t.stats.partitions ? "about " : ""}${formatCount(t.stats.partitions)} partitions`);

const WRITTEN: Record<string, RegExp> = {
  uuid: /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i,
  whole: /^-?\d+$/,
  number: /^-?\d+(\.\d+)?(e[+-]?\d+)?$/i,
  "yes or no": /^(true|false)$/i,
  bytes: /^0x([0-9a-f]{2})*$/i,
};
const KINDS: Record<string, string> = { uuid: "uuid", timeuuid: "uuid", tinyint: "whole", smallint: "whole", int: "whole", bigint: "whole", varint: "whole", decimal: "number", float: "number", double: "number", boolean: "yes or no", blob: "bytes" };
const QUOTED = /^(ascii|text|varchar|inet|date|time|timestamp)$/;
/** Whether a value of this type can be typed by itself: not a list, a map or a type of one's own. */
export const typable = (type: string) => type in KINDS || QUOTED.test(type);
/** What somebody typed, as CQL has it; undefined where it can't be one of these. It's what keeps a value from being read as CQL. */
export function literal(type: string, typed: string): string | undefined {
  const kind = KINDS[type];
  if (kind) return WRITTEN[kind].test(typed.trim()) ? typed.trim() : undefined;
  if (!QUOTED.test(type) || (!typed && !/^(ascii|text|varchar)$/.test(type))) return undefined;
  // It's shown to the microsecond, and taken to the millisecond.
  const value = type === "timestamp" ? typed.trim().replace(/(\.\d{3})\d+/, "$1") : typed;
  return `'${value.replace(/'/g, "''")}'`;
}

/** Everything under one partition key, or what's wrong with what was typed for a part of it. */
export function lookup(t: Table, typed: Readonly<Record<string, string>>): { cql: string } | { column: string } {
  const parts: string[] = [];
  for (const column of t.partition_key) {
    const value = literal(t.columns.find((c) => c.name === column)?.type ?? "", typed[column] ?? "");
    if (value === undefined) return { column };
    parts.push(`${quoteIdent(column)} = ${value}`);
  }
  return { cql: `${everyRow(t)} WHERE ${parts.join(" AND ")}` };
}
export const everyRow = (t: Table) => selectAll(t.keyspace.name, t.name);

/** The CQL that makes it and its indexes, out of the whole schema's. Nothing where the database didn't write it down. */
export function madeBy(describe: string | null, keyspace: string, name: string) {
  if (!describe) return undefined;
  const full = qualified(keyspace, name).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const makes = new RegExp(String.raw`^CREATE\s+(?:(?:TABLE|MATERIALIZED\s+VIEW|TYPE)\s+(?:IF\s+NOT\s+EXISTS\s+)?|(?:CUSTOM\s+)?INDEX\s+(?:\S+\s+)?ON\s+)${full}(?=[\s(])`, "i");
  const all = splitStatements(describe).filter((s) => makes.test(stripComments(s).trim()));
  return all.length ? all.map((s) => `${s};`).join("\n\n") : undefined;
}

/** How often its keyspace says each row is kept, and where: "datacenter1: 3". */
export function replication(k: SchemaKeyspace) {
  const { class: kind = "", ...each } = k.replication;
  if (/Local/.test(kind)) return "local";
  if (/Simple/.test(kind)) return each.replication_factor ?? "1";
  return Object.entries(each).map((e) => e.join(": ")).join(", ") || kind.split(".").at(-1)!;
}
/** `SizeTieredCompactionStrategy` is "Size tiered". */
export const short = (name: string | undefined) => {
  const words = (name ?? "").split(".").at(-1)!.replace(/(CompactionStrategy|Compressor)$/, "");
  return /[a-z][A-Z]/.test(words) ? words.replace(/([a-z])([A-Z])/g, (_, a, b) => `${a} ${b.toLowerCase()}`) : words;
};
