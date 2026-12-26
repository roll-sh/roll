import { inside, plainStatements, type Dialect } from "../sql/dialect";

/** MySQL 8.4's own SQL, from its reference manual (dev.mysql.com/doc/refman/8.4/en). */
const KEYS =
  "select from where and or xor not null is in like regexp between exists case when then else end as on using join left right inner outer cross straight_join natural group by having order asc desc limit offset union intersect except all distinct with recursive insert ignore into values update set delete replace duplicate create table index unique fulltext spatial key view trigger procedure function event if primary references foreign constraint check default generated always stored virtual auto_increment unsigned zerofill comment engine charset collate alter add column modify change rename to drop cascade restrict truncate begin start transaction commit rollback savepoint release explain analyze format describe show databases tables columns use lock unlock read write grant revoke true false div mod interval cast convert binary over partition window rows range for of call database schema".split(
    " ",
  );
const FUNCTIONS =
  "count sum avg min max now curdate current_timestamp date date_add date_sub datediff date_format year month day unix_timestamp from_unixtime coalesce ifnull nullif lower upper length char_length concat concat_ws substring locate trim round floor ceil abs rand group_concat json_extract json_object json_array json_arrayagg json_objectagg json_unquote row_number rank uuid last_insert_id greatest least".split(" ");
const keys: ReadonlySet<string> = new Set(KEYS);

const ident = (name: string) => `\`${name.replaceAll("`", "``")}\``;
const text = (s: string) => `'${s.replaceAll("\\", "\\\\").replaceAll("'", "''")}'`;
const BYTES = /^((var)?binary|(tiny|medium|long)?blob|geometry|point|linestring|polygon|multi\w+|geomcollection)\b/i;
const contains = (c: string, value: string) => `cast(${c} as char) like ${text(inside(value))}`;
const literal = (value: string, type = "") => (BYTES.test(type) && /^x'([\da-f]{2})*'$/i.test(value) ? value : text(value));

function onlyReads(sql: string) {
  // What's in `/*! … */` runs, and nothing here looks into it.
  if (/\/\*!/.test(sql)) return false;
  const all = plainStatements(sql, "mysql");
  return all.length > 0 && all.every((s) => /^\(*(select|values|table|with|show|describe|desc|explain|use)\b/i.test(s) && (/^(show|desc|describe)\b/i.test(s) || (/^explain\b/i.test(s) && !/^explain\s+analyze\b/i.test(s)) || !/\b(insert|update|delete|into|replace\s+into)\b/i.test(s)));
}

export const mysql: Dialect = {
  name: "MySQL",
  syntax: "mysql",
  keys,
  functions: FUNCTIONS,
  // The database a client starts in. The others go by their name, as in `shop.orders`.
  home: "app",
  anyCase: true,
  ident,
  word: (name) => (/^[a-z_]\w*$/i.test(name) && !keys.has(name.toLowerCase()) ? name : ident(name)),
  bare: (name) => (name.startsWith("`") ? name.slice(1, -1).replaceAll("``", "`") : name),
  literal,
  cell: (c, type, most) => (BYTES.test(type) ? `concat('x''', lower(hex(left(${c}, ${most >> 1}))), '''')` : /^bit\b/i.test(type) ? `cast(${c} + 0 as char)` : `left(cast(${c} as char), ${most})`),
  contains,
  differs: (c, value, type) => `not (${c} <=> ${literal(value, type)})`,
  anywhere: (_row, columns, value) => `(${columns.map((c) => contains(c, value)).join(" or ")})`,
  gets: (written) => (/^auto_increment$/i.test(written) ? "Counts up" : `Default ${written}`),
  orderless: /^(json|geometry|point|linestring|polygon|multi\w+|geomcollection)\b/i,
  onlyReads,
  lost: (message) => {
    const near = /near '([^]*)' at line/i.exec(message);
    if (near) return near[1].trim() ? (/^[`'"]?([^\s`'"(),;.]+)/.exec(near[1].trim())?.[1] ?? undefined) : "end";
    return (/unknown (?:column|table|database) '([^']+)'/i.exec(message) ?? /table '([^']+)' doesn't exist/i.exec(message))?.[1];
  },
  first: "create table products (\n  id bigint unsigned not null auto_increment primary key,\n  name varchar(200) not null,\n  created_at timestamp not null default current_timestamp\n);",
};
