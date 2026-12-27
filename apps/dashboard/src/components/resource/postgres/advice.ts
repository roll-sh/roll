import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import type { GridRow } from "../grid";
import { dateAt } from "../trace";
import { calledOf, word } from "./dialect";

/**
 * What would make a database faster, smaller or safer, from Postgres' catalogs and what it counted. No React.
 * The SQL brings facts and this file judges them. Nothing a table's author wrote comes along: an index's
 * condition can hold a value, so two of them are only told apart by a number.
 */

/** Tables that are looked at, the largest first. */
export const MOST = 1000;
/**
 * One statement that only reads, on Postgres 14 to 18. Sizes and conditions wait for whoever changes a table, so
 * one that's held right now isn't asked for them. What this role may not read is null.
 */
export const ADVICE = `with held as materialized (
  select l.relation from pg_catalog.pg_locks l
  where l.locktype = 'relation' and l.mode = 'AccessExclusiveLock'
    and l.database = (select d.oid from pg_catalog.pg_database d where d.datname = pg_catalog.current_database())
), every as materialized (
  select c.oid, n.nspname, c.relname, c.relkind, c.relispartition, c.relpages, c.reltuples, c.reloptions
  from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  where c.relkind in ('r', 'm') and c.relpersistence <> 't' and n.nspname <> 'information_schema' and n.nspname !~ '^pg_'
    and not exists (select from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.objid = c.oid and d.deptype = 'e')
), mine as materialized (
  select e.*, exists (select from held h where h.relation = e.oid) as held from every e order by e.relpages desc, e.oid limit ${MOST}
), idx as materialized (
  select i.*, c.relname, c.relam, c.relispartition,
    m.held or exists (select from held h where h.relation = c.oid) as held,
    case when i.indpred is null then 0 else pg_catalog.dense_rank() over (partition by i.indrelid order by case when m.held then i.indpred::pg_catalog.text else pg_catalog.pg_get_expr(i.indpred, i.indrelid) end) end as part,
    case when i.indexprs is null then 0 else pg_catalog.dense_rank() over (partition by i.indrelid order by case when m.held then i.indexprs::pg_catalog.text else pg_catalog.pg_get_expr(i.indexprs, i.indrelid) end) end as worked,
    m.held or pg_catalog.pg_get_expr(i.indpred, i.indrelid) = (select '(' || pg_catalog.quote_ident(a.attname) || ' IS NOT NULL)' from pg_catalog.pg_attribute a where a.attrelid = i.indrelid and a.attnum = i.indkey[0]) as filled
  from mine m join pg_catalog.pg_index i on i.indrelid = m.oid join pg_catalog.pg_class c on c.oid = i.indexrelid
), counters as materialized (
  select d.objid as counter, d.refobjid as tab, d.refobjsubid as num from pg_catalog.pg_depend d
  where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.deptype in ('a', 'i') and d.refobjsubid > 0
  union
  select d.refobjid, a.adrelid, a.adnum from pg_catalog.pg_depend d join pg_catalog.pg_attrdef a on a.oid = d.objid
  where d.classid = 'pg_catalog.pg_attrdef'::pg_catalog.regclass and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass
)
select 'about' as kind, pg_catalog.json_build_object(
  'now', extract(epoch from pg_catalog.now()),
  'since', (select extract(epoch from greatest(d.stats_reset, (select b.stats_reset from pg_catalog.pg_stat_bgwriter b))) from pg_catalog.pg_stat_database d where d.datname = pg_catalog.current_database()),
  'total', (select pg_catalog.count(*) from every)
)::pg_catalog.text as fact
union all
select 'table', pg_catalog.json_build_object(
  'schema', m.nspname, 'name', m.relname, 'view', m.relkind = 'm', 'partition', m.relispartition,
  'rows', case when m.reltuples >= 0 then m.reltuples::pg_catalog.int8 else pg_catalog.pg_stat_get_live_tuples(m.oid) end,
  'bytes', case when not m.held then pg_catalog.pg_table_size(m.oid) end,
  'live', pg_catalog.pg_stat_get_live_tuples(m.oid), 'dead', pg_catalog.pg_stat_get_dead_tuples(m.oid),
  'uses', pg_catalog.pg_stat_get_numscans(m.oid) + pg_catalog.pg_stat_get_tuples_inserted(m.oid) + pg_catalog.pg_stat_get_tuples_updated(m.oid) + pg_catalog.pg_stat_get_tuples_deleted(m.oid),
  'cleaned', extract(epoch from greatest(pg_catalog.pg_stat_get_last_vacuum_time(m.oid), pg_catalog.pg_stat_get_last_autovacuum_time(m.oid))),
  'off', exists (select from pg_catalog.pg_options_to_table(m.reloptions) o where o.option_name = 'autovacuum_enabled' and not o.option_value::pg_catalog.bool),
  'key', exists (select from pg_catalog.pg_index i where i.indrelid = m.oid and i.indisprimary),
  'id', exists (select from pg_catalog.pg_attribute a where a.attrelid = m.oid and a.attname = 'id' and a.attnum > 0 and not a.attisdropped),
  'indexes', coalesce((select pg_catalog.json_agg(pg_catalog.json_build_object(
      'name', i.relname, 'method', (select a.amname from pg_catalog.pg_am a where a.oid = i.relam),
      'bytes', case when not i.held then pg_catalog.pg_relation_size(i.indexrelid) end, 'reads', pg_catalog.pg_stat_get_numscans(i.indexrelid),
      'unique', i.indisunique, 'ready', i.indisvalid and i.indisready and i.indislive, 'partition', i.relispartition,
      'pinned', i.indisprimary or i.indisexclusion or i.indisreplident or i.indisclustered or exists (select from pg_catalog.pg_constraint k where k.conindid = i.indexrelid),
      'part', i.part, 'filled', coalesce(i.filled, false), 'worked', i.worked,
      'keys', (select pg_catalog.json_agg(pg_catalog.json_build_array(a.attname, i.indclass[n - 1]::pg_catalog.text, i.indcollation[n - 1]::pg_catalog.text, i.indoption[n - 1], coalesce(a.attnotnull, false)) order by n)
        from pg_catalog.generate_series(1, i.indnkeyatts::pg_catalog.int4) n left join pg_catalog.pg_attribute a on a.attrelid = m.oid and a.attnum = i.indkey[n - 1] and a.attnum <> 0),
      'also', coalesce((select pg_catalog.json_agg(a.attname) from pg_catalog.generate_series(i.indnkeyatts::pg_catalog.int4 + 1, i.indnatts::pg_catalog.int4) n join pg_catalog.pg_attribute a on a.attrelid = m.oid and a.attnum = i.indkey[n - 1]), '[]'::pg_catalog.json)
    ) order by i.indexrelid) from idx i where i.indrelid = m.oid), '[]'::pg_catalog.json),
  'links', coalesce((select pg_catalog.json_agg(pg_catalog.json_build_object(
      'schema', n.nspname, 'name', t.relname,
      'columns', (select pg_catalog.json_agg(a.attname order by k.n) from pg_catalog.unnest(f.conkey) with ordinality k(num, n) join pg_catalog.pg_attribute a on a.attrelid = m.oid and a.attnum = k.num)
    ) order by f.oid) from pg_catalog.pg_constraint f join pg_catalog.pg_class t on t.oid = f.confrelid join pg_catalog.pg_namespace n on n.oid = t.relnamespace
      where f.conrelid = m.oid and f.contype = 'f' and f.conparentid = 0), '[]'::pg_catalog.json)
)::pg_catalog.text from mine m
union all
(select 'counter', pg_catalog.json_build_object(
  'schema', m.nspname, 'name', m.relname, 'column', a.attname, 'type', y.typname,
  'counter', pg_catalog.json_build_object('schema', n.nspname, 'name', s.relname, 'type', w.typname),
  'most', q.seqmax::pg_catalog.text,
  'last', case when pg_catalog.has_sequence_privilege(q.seqrelid, 'SELECT, USAGE') then pg_catalog.pg_sequence_last_value(q.seqrelid)::pg_catalog.text end,
  'unread', not pg_catalog.has_sequence_privilege(q.seqrelid, 'SELECT, USAGE')
)::pg_catalog.text
from counters c join mine m on m.oid = c.tab join pg_catalog.pg_sequence q on q.seqrelid = c.counter
  join pg_catalog.pg_class s on s.oid = q.seqrelid join pg_catalog.pg_namespace n on n.oid = s.relnamespace
  join pg_catalog.pg_attribute a on a.attrelid = c.tab and a.attnum = c.num join pg_catalog.pg_type y on y.oid = a.atttypid join pg_catalog.pg_type w on w.oid = q.seqtypid
where q.seqincrement > 0 and not q.seqcycle
order by m.relpages desc, m.oid limit 900)`;

type Name = { schema: string; name: string };
/** One of an index's columns: its name (null for what's worked out), how it compares and sorts, and whether it's never null. */
type Key = readonly [name: string | null, compares: string, collation: string, sorts: number, filled: boolean];
export type Index = {
  name: string;
  method: string;
  /** Null while something holds it. */
  bytes: number | null;
  reads: number;
  unique: boolean;
  /** Postgres uses it: one whose making failed halfway isn't. */
  ready: boolean;
  /** Belongs to the index of a table in partitions, and can't go alone. */
  partition: boolean;
  /** Something stands on it: a constraint, another table's link, replication. */
  pinned: boolean;
  /** Which condition of its table's indexes it has, 0 for none. The same number is the same condition. */
  part: number;
  /** That condition only leaves out rows without a value in its first column. */
  filled: boolean;
  /** The same for what it works out, as `lower(email)`. */
  worked: number;
  keys: readonly Key[];
  /** Columns that only come along. */
  also: readonly string[];
};
type Link = Name & { columns: readonly string[] };
export type Facts = Name & {
  view: boolean;
  partition: boolean;
  rows: number;
  bytes: number | null;
  live: number;
  dead: number;
  /** How often it was read whole, and rows written, since it counts. */
  uses: number;
  /** When its dead rows were last cleaned away (unix seconds). */
  cleaned: number | null;
  /** Cleaning up by itself is turned off for it. */
  off: boolean;
  key: boolean;
  /** Has a column that's called `id`. */
  id: boolean;
  indexes: readonly Index[];
  links: readonly Link[];
};
/** What gives a column its numbers. */
export type Counter = Name & { column: string; type: string; counter: Name & { type: string }; most: string; last: string | null; unread: boolean };
export type Found = { now: number; /** Since when Postgres counts what's used (unix seconds). */ since: number | null; total: number; tables: readonly Facts[]; counters: readonly Counter[] };

export function foundIn(rows: readonly GridRow[]): Found {
  const of = <T>(kind: string) => rows.flatMap(([k, fact]) => (k === kind && fact ? [JSON.parse(fact) as T] : []));
  const [about] = of<Pick<Found, "now" | "since" | "total">>("about");
  if (!about) throw new Error("The database didn't say what's in it.");
  return { ...about, tables: of("table"), counters: of("counter") };
}

/** In the order they matter, but for what comes first when it's nearly too late. */
const KINDS = ["ends", "link", "dead", "off", "same", "unread", "key"] as const;
export type Kind = (typeof KINDS)[number];
export type Item = {
  id: string;
  table: Name;
  /** What's wrong, after the table's name: "has no index on customer_id". */
  says: string;
  /** What that costs. */
  why: string;
  /** What it's about inside a group, where that isn't the table alone: an index, a column. */
  part?: string;
  figure: string;
  /** Of what the figure is a part of, 0 to 1. */
  share?: number;
  bytes: number;
  /** One statement, as Postgres takes `concurrently` only by itself. */
  fix: string;
  urgent?: boolean;
};
export type Advice = { kind: Kind; good: "Faster" | "Smaller" | "Safer"; items: readonly Item[]; /** Said once for all of them, where there are many. */ all?: { says: string; why: string; figure: string } };

const DAY = 86_400;
/** An index is only called unused once Postgres has counted for this long. */
const WAIT = 7 * DAY;
const MB = 1024 ** 2;
/** What a table must have for a missing index to be felt. */
const large = (t: Facts) => t.rows > 10_000 || (t.bytes ?? 0) > 8 * MB;
/** A table nobody works with says nothing about its indexes, as on a branch that was only made to look. */
const used = (t: Facts) => t.uses + t.indexes.reduce((n, i) => n + i.reads, 0) >= 100;

const nameOf = (n: Name) => `${word(n.schema)}.${word(n.name)}`;
/** The same in a note over a statement: a name with a new line in it would end the note, and what follows would run. */
const noted = (n: Name) => calledOf(n).replace(/\s+/g, " ");
const lists = new Intl.ListFormat("en-US");
const bytesOf = (all: readonly { bytes: number | null }[]) => all.reduce((n, i) => n + (i.bytes ?? 0), 0);

/** Rows of one value of the link's columns are found by this index. */
const finds = (i: Index, { columns }: Link) =>
  i.ready && (i.method === "btree" || (i.method === "hash" && columns.length === 1)) && (!i.part || (i.filled && columns.length === 1)) && i.keys.length >= columns.length && i.keys.slice(0, columns.length).every(([name]) => name !== null && columns.includes(name));

/** Whatever `a` is used for, `b` does as well. */
export function covers(b: Index, a: Index): boolean {
  if (a === b || !a.ready || !b.ready || a.method !== b.method || a.part !== b.part) return false;
  const same = a.keys.length === b.keys.length;
  // Only a tree finds by its first columns alone.
  if (!same && (a.method !== "btree" || a.keys.length > b.keys.length)) return false;
  // What's worked out has no name to compare, so it's the same only where all of it is.
  if ((a.worked || b.worked) && !(same && a.worked === b.worked)) return false;
  if (!a.keys.every((k, n) => k.slice(0, 4).every((v, at) => v === b.keys[n][at]))) return false;
  // One that keeps values apart is only replaced by one that keeps the very same ones apart.
  if (a.unique && !(b.unique && same)) return false;
  const held = new Set([...b.keys.map(([name]) => name), ...b.also]);
  return a.also.every((name) => held.has(name));
}

/** Those of a table's that another one makes needless, each with the one that stays. */
function needless(indexes: readonly Index[]): Map<Index, Index> {
  const found = new Map<Index, Index>();
  // The shortest go first. Of two that are the same, the one that's read less, then the newer.
  const order = indexes.map((i, at) => ({ i, at })).sort((a, z) => a.i.keys.length - z.i.keys.length || a.i.reads - z.i.reads || z.at - a.at);
  for (const { i } of order) {
    if (i.pinned || i.partition) continue;
    const stays = indexes.find((b) => !found.has(b) && covers(b, i));
    if (stays) found.set(i, stays);
  }
  for (const [i, by] of found) {
    let last = by;
    while (found.has(last)) last = found.get(last)!;
    found.set(i, last);
  }
  return found;
}

const LIMITS: Readonly<Record<string, number>> = { int2: 32_767, int4: 2_147_483_647, int8: Number("9223372036854775807") };
/** How much of a column's numbers are gone, and at which it ends. */
export function spentOf(c: Counter) {
  const most = Math.min(Number(c.most), LIMITS[c.type] ?? Infinity);
  return { most, share: c.last === null ? 0 : Number(c.last) / most };
}
/** Makes room for more. Only a column that's too small itself is written anew. */
function roomFor(c: Counter, t: Facts | undefined) {
  if (c.type !== "int2" && c.type !== "int4") {
    const counter = nameOf(c.counter);
    return c.counter.type === "int8" ? `alter sequence ${counter} no maxvalue;` : `alter sequence ${counter} as bigint;`;
  }
  return [
    `-- Nobody can use ${noted(c)} until all its rows are written anew${t?.rows ? ` (${formatCount(t.rows)})` : ""}.`,
    "-- Columns that point to it need the same change. Try it on a branch first.",
    `alter table ${nameOf(c)} alter column ${word(c.column)} type bigint;`,
    ...(c.counter.type === "int8" ? [] : [`alter sequence ${nameOf(c.counter)} as bigint;`]),
  ].join("\n");
}
/** A name nothing in the table's schema has yet. Postgres takes 63 bytes. */
function newIndex(t: Facts, columns: readonly string[], taken: ReadonlySet<string>) {
  const base = [t.name, ...columns].join("_");
  for (let n = 1; ; n++) {
    const end = `_idx${n > 1 ? n : ""}`;
    let start = base;
    while (new TextEncoder().encode(start + end).length > 63) start = start.slice(0, -1);
    if (!taken.has(`${t.schema}.${start + end}`)) return start + end;
  }
}
function keyFor(t: Facts) {
  const table = nameOf(t);
  const plain = t.indexes.filter((i) => i.unique && i.ready && i.method === "btree" && !i.part && !i.worked && i.keys.every(([name, , , sorts, filled]) => name !== null && sorts === 0 && filled));
  const free = plain.find((i) => !i.pinned && !i.also.length);
  if (free) return `alter table ${table} add primary key using index ${word(free.name)};`;
  const called = noted(t);
  const by = plain[0]?.keys.map(([name]) => name!) ?? (t.id ? ["id"] : null);
  if (by) return `-- Nobody can use ${called} while its index is made.${plain.length ? "" : " It fails where two rows share an id, or one has none."}\nalter table ${table} add primary key (${by.map(word).join(", ")});`;
  return `-- Nobody can use ${called} until the new column is in all its rows.\nalter table ${table} add column id bigint generated always as identity primary key;`;
}

/** Said of all of them at once, from so many on. */
const many = (kind: Kind) => (kind === "unread" ? 2 : 4);

export type Judged = {
  advice: readonly Advice[];
  /** What it all takes, in bytes: rows, indexes, and those nothing needs. */
  size: { rows: number; indexes: number; needless: number };
  /** From when on it can be said which indexes nothing uses, while that's too soon (unix seconds). */
  later: number | null;
  looked: { tables: number; indexes: number; counters: number };
};
/** All of it, the most important first. */
export function judge({ now, since, tables, counters }: Found): Judged {
  const found: Record<Kind, Item[]> = { ends: [], link: [], dead: [], off: [], same: [], unread: [], key: [] };
  const taken = new Set(tables.flatMap((t) => [`${t.schema}.${t.name}`, ...t.indexes.map((i) => `${t.schema}.${i.name}`)]));
  const known = since !== null && now - since >= WAIT;
  let waits = false;

  for (const t of tables) {
    const table = { schema: t.schema, name: t.name };
    const [id, called] = [nameOf(t), calledOf(t)];
    const drop = (i: Index) => `drop index concurrently ${nameOf({ schema: t.schema, name: i.name })};`;

    // What nothing has read. A link's own index stays: without it that would be the next thing to fix.
    const idle = t.indexes.filter((i) => i.reads === 0 && i.ready && !i.unique && !i.pinned && !i.partition && (i.bytes ?? 0) > MB && used(t) && !t.links.some((l) => finds(i, l)));
    if (!known && idle.length) waits = true;
    const unread = new Set(known ? idle : []);
    // One that goes for another reason is no reason for the other to go.
    const twice = needless(t.indexes.filter((i) => !unread.has(i)));
    for (const i of unread)
      found.unread.push({ id: `unread ${id} ${i.name}`, table, says: "has an index nothing uses", why: `Nothing has read ${i.name} since ${dateAt(since!)}. Every write still updates it.`, part: i.name, figure: formatBytes(i.bytes), bytes: i.bytes ?? 0, fix: `-- Nothing has read it since ${dateAt(since!)}. One that was made after that looks the same, so check that it isn't new.\n${drop(i)}` });
    for (const [i, by] of twice)
      found.same.push({ id: `same ${id} ${i.name}`, table, says: "has an index it doesn't need", why: `${by.name} finds everything that ${i.name} does.`, part: i.name, figure: formatBytes(i.bytes), bytes: i.bytes ?? 0, fix: drop(i) });

    if (!t.view && !t.partition) {
      const said = new Set<string>();
      for (const l of t.links) {
        const columns = lists.format(l.columns);
        if (!large(t) || said.has(columns) || t.indexes.some((i) => finds(i, l))) continue;
        said.add(columns);
        const name = newIndex(t, l.columns, taken);
        taken.add(`${t.schema}.${name}`);
        found.link.push({
          id: `link ${id} ${columns}`,
          table,
          says: `has no index on ${columns}`,
          why: `Finding its rows by ${columns}, or deleting from ${calledOf(l)}, reads ${t.rows ? `all ${formatCount(t.rows)} of them` : "the whole table"}.`,
          part: columns,
          figure: t.bytes === null ? "" : formatBytes(t.bytes),
          bytes: t.bytes ?? 0,
          fix: `create index concurrently ${word(name)} on ${id} (${l.columns.map(word).join(", ")});`,
        });
      }
      if (!t.key) found.key.push({ id: `key ${id}`, table, says: "has no primary key", why: "Nothing tells its rows apart, so one of them can't be changed or copied by itself.", figure: `${formatCount(t.rows)} ${t.rows === 1 ? "row" : "rows"}`, bytes: t.bytes ?? 0, fix: keyFor(t) });
    }

    const share = t.dead / (t.dead + t.live || 1);
    const full = t.dead > 10_000 && share >= 0.25;
    if (t.off && (full || large(t)))
      found.off.push({ id: `off ${id}`, table, says: "isn't cleaned up by itself", why: `That's turned off for it${full ? `, and it holds ${formatCount(t.dead)} rows that were deleted or replaced` : ", so rows that are deleted or replaced stay on the disk"}.`, figure: full ? `${Math.round(share * 100)}%` : formatBytes(t.bytes), share: full ? share : undefined, bytes: t.bytes ?? 0, fix: `alter table ${id} reset (autovacuum_enabled);` });
    else if (full)
      found.dead.push({ id: `dead ${id}`, table, says: `holds ${formatCount(t.dead)} rows that were deleted or replaced`, why: `They make ${called} slower to read. ${t.cleaned ? `Postgres last cleaned up on ${dateAt(t.cleaned)}.` : "Postgres hasn't cleaned up yet."}`, figure: `${Math.round(share * 100)}%`, share, bytes: t.bytes ?? 0, fix: `vacuum (analyze) ${id};` });
  }

  const seen = counters.filter((c) => !c.unread);
  const said = new Set<string>();
  for (const { c, most, share } of seen.map((c) => ({ c, ...spentOf(c) })).sort((a, z) => z.share - a.share)) {
    const counter = nameOf(c.counter);
    if (share < 0.6 || said.has(counter)) continue;
    said.add(counter);
    const t = tables.find((t) => t.schema === c.schema && t.name === c.name);
    found.ends.push({
      id: `ends ${counter}`,
      table: { schema: c.schema, name: c.name },
      says: `has used ${Math.floor(share * 100)}% of the numbers its ${c.column} can have`,
      why: `After ${most.toLocaleString("en-US")} it takes no new rows.`,
      part: c.column,
      figure: `${Math.floor(share * 100)}%`,
      share: Math.min(1, share),
      bytes: t?.bytes ?? 0,
      fix: roomFor(c, t),
      urgent: share >= 0.85,
    });
  }

  const good = { ends: "Safer", link: "Faster", dead: "Faster", off: "Faster", same: "Smaller", unread: "Smaller", key: "Safer" } as const;
  const words = (kind: Kind, n: number): { says: string; why: string } =>
    ({
      ends: { says: `${n} tables are running out of numbers for their rows`, why: "After the last one a table takes no new rows." },
      link: { says: `${n} columns that point to another table have no index`, why: "Finding rows by one of them reads the whole table." },
      dead: { says: `${n} tables hold rows that were deleted or replaced`, why: "They make those tables slower to read." },
      off: { says: `${n} tables aren't cleaned up by themselves`, why: "That's turned off for them, so rows that are deleted or replaced stay on the disk." },
      same: { says: `${n} indexes do what another one does already`, why: "Every write updates both." },
      unread: { says: `${n} indexes nothing uses`, why: `Nothing has read them since ${since === null ? "" : dateAt(since)}. Every write still updates them.` },
      key: { says: `${n} tables have no primary key`, why: "Nothing tells their rows apart, so one of them can't be changed or copied by itself." },
    })[kind];
  const advice = KINDS.flatMap((kind): Advice[] => {
    const items = found[kind].sort((a, z) => Number(!!z.urgent) - Number(!!a.urgent) || (z.share ?? 0) - (a.share ?? 0) || z.bytes - a.bytes);
    if (!items.length) return [];
    const freed = kind === "same" || kind === "unread";
    return items.length < many(kind) ? items.map((i) => ({ kind, good: good[kind], items: [i] })) : [{ kind, good: good[kind], items, all: { ...words(kind, items.length), figure: freed ? formatBytes(bytesOf(items)) : "" } }];
  });
  // Ids that end soon are first. Those with time left come after what's slow now.
  const rank = (a: Advice) => (a.kind === "ends" ? (a.items[0].urgent ? 0 : 2) : a.kind === "link" ? 1 : 3);
  const indexes = tables.flatMap((t) => t.indexes);
  const [rows, all, idle] = [bytesOf(tables), bytesOf(indexes), bytesOf([...found.same, ...found.unread])];
  return {
    advice: advice.sort((a, z) => rank(a) - rank(z)),
    size: { rows, indexes: all - idle, needless: idle },
    later: waits && since !== null ? since + WAIT : null,
    looked: { tables: tables.length, indexes: indexes.length, counters: new Set(seen.map((c) => nameOf(c.counter))).size },
  };
}
