import { inside, plainStatements, type Dialect } from "../sql/dialect";

/** SQLite's own SQL, from its documentation (sqlite.org/lang.html). */
const KEYS =
  "select from where and or not null is in like glob between exists case when then else end as on using join left right inner full outer cross natural group by having order asc desc nulls first last limit offset union intersect except all distinct with recursive insert into values update set delete returning conflict do nothing replace create table index unique view trigger virtual temp temporary if primary key references foreign constraint check default generated always stored autoincrement strict without rowid alter add column rename to drop cascade restrict begin commit rollback savepoint release transaction immediate explain query plan pragma vacuum analyze reindex attach detach collate cast filter over partition window rows range true false indexed match".split(
    " ",
  );
const FUNCTIONS =
  "count sum total avg min max coalesce ifnull nullif iif lower upper length substr instr trim replace round abs random hex quote typeof printf group_concat string_agg date time datetime julianday strftime unixepoch json json_extract json_each json_object json_array json_group_array json_group_object row_number rank changes last_insert_rowid".split(" ");
const keys: ReadonlySet<string> = new Set(KEYS);

const ident = (name: string) => `"${name.replaceAll('"', '""')}"`;
const text = (s: string) => `'${s.replaceAll("'", "''")}'`;
const contains = (c: string, value: string) => `${c} like ${text(inside(value))} escape '\\'`;
/** A column of no type compares a number with a text as they are, so what looks like a number is one there. */
const literal = (value: string, type = "") => ((!type && /^-?\d+(\.\d+)?$/.test(value)) || (/^(blob)?$/i.test(type) && /^x'([\da-f]{2})*'$/i.test(value)) ? value : text(value));

/** Those that only tell something. Any other can change a setting, or the file. */
const TELLS = /^pragma\s+(\w+\s*\.\s*)?(table_(info|xinfo|list)|index_(info|xinfo|list)|foreign_key_(list|check)|integrity_check|quick_check|(database|function|module|pragma|collation|compile_options)(_list)?|(user_version|schema_version|page_count|page_size|encoding|freelist_count|application_id)\s*$)/i;
function onlyReads(sql: string) {
  const all = plainStatements(sql, "sqlite");
  return all.length > 0 && all.every((s) => /^\(*(select|values|explain)\b/i.test(s) || (/^with\b/i.test(s) && !/\b(insert|update|delete|replace\s+into)\b/i.test(s)) || TELLS.test(s));
}

export const sqlite: Dialect = {
  name: "SQLite",
  syntax: "sqlite",
  keys,
  functions: FUNCTIONS,
  home: "",
  anyCase: true,
  ident,
  word: (name) => (/^[a-z_]\w*$/i.test(name) && !keys.has(name.toLowerCase()) ? name : ident(name)),
  bare: (name) => (/^["`]/.test(name) ? name.slice(1, -1).replaceAll(name[0].repeat(2), name[0]) : name.startsWith("[") ? name.slice(1, -1) : name),
  literal,
  // Any value can be bytes, whatever its column says.
  cell: (c, _type, most) => `case typeof(${c}) when 'blob' then 'x''' || lower(hex(substr(${c}, 1, ${most >> 1}))) || '''' else substr(${c}, 1, ${most}) end`,
  contains,
  differs: (c, value, type) => `${c} is not ${literal(value, type)}`,
  anywhere: (_row, columns, value) => `(${columns.map((c) => contains(c, value)).join(" or ")})`,
  gets: (sql) => `Default ${sql}`,
  onlyReads,
  lost: (message) =>
    /incomplete input/i.test(message) ? "end" : (/near "([^"]+)"/.exec(message) ?? /no such (?:table|column|function): ([^\s]+)/i.exec(message) ?? /has no column named (\S+)/i.exec(message))?.[1],
  first: "create table products (\n  id integer primary key,\n  name text not null,\n  created_at text not null default current_timestamp\n);",
};
