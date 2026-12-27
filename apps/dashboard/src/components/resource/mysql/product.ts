import { agoMs } from "@/lib/time";
import { mysqlApi, type MysqlDb, type MysqlInfo, type MysqlSchema, type MysqlUser } from "@/lib/mysql-api";
import { ApiError } from "@/lib/roll-api";
import { scriptOf } from "@/lib/sql-console";
import { MOST_STATEMENTS, textOf } from "@/lib/serverless-api";
import type { Login, Product } from "../serverless/product";
import { Refused } from "../sql/dialect";
import { partsOf, type Whole } from "../sql/schema";
import { mysql } from "./dialect";

const login = (u: MysqlUser): Login => ({ id: u.name, name: u.name, access: u.access, user: u.login, about: `password from ${agoMs(u.password_ms)}` });

/** By MySQL's own numbers (the reference manual, "Server Error Message Reference"): it may only read (1290, 1792, 1836), no such table (1146), no such column (1054). */
const WHAT: Readonly<Record<number, Refused["what"]>> = { 1290: "writes", 1792: "writes", 1836: "writes", 1146: "table", 1054: "column" };
function refused(e: unknown, from: number[]): unknown {
  const said = e instanceof ApiError && e.code === "sql" ? (e.body as { errno?: number; sqlstate?: string; statement?: number } | undefined) : undefined;
  if (!said) return e;
  const { message } = e as ApiError;
  return new Refused(message.charAt(0).toUpperCase() + message.slice(1), said.errno ? `Error ${said.errno}` : "", WHAT[said.errno ?? 0], from[said.statement ?? 0]);
}

/** The words an `enum('new','paid')` allows. */
const wordsOf = (type: string) => (/^(enum|set)\(/i.test(type) ? [...type.matchAll(/'((?:[^']|'')*)'/g)].map(([, w]) => w.replaceAll("''", "'")) : null);
const nameOf = (t: { schema: string; name: string }) => `${t.schema}.${t.name}`;
export function tablesOf(schema: MysqlSchema): Whole[] {
  return schema.tables.map((t) => {
    // Its primary key is an index like the others, and says the order of its columns.
    const key = (t.indexes.find((i) => i.name === "PRIMARY")?.columns ?? t.columns.filter((c) => c.key === "PRI").map((c) => c.name)).filter((c) => c !== null);
    return {
      table: { id: nameOf(t), schema: t.schema, name: t.name, kind: t.kind, rows: null, columns: t.columns.map((c) => [c.name, c.type] as const), column_count: t.columns.length, key },
      columns: t.columns.map((c) => {
        const counts = /auto_increment/i.test(c.extra);
        const labels = wordsOf(c.type);
        return { name: c.name, type: c.type, nullable: c.nullable, made: /generated/i.test(c.extra) && !/default_generated/i.test(c.extra), has_default: counts || c.default !== null, default: counts ? "auto_increment" : c.default, comment: c.comment || null, labels, label_count: labels?.length ?? null };
      }),
      indexes: t.indexes.map((i) => ({ name: i.name, columns: i.columns, unique: i.unique, partial: false, primary: i.name === "PRIMARY" })),
      links: t.foreign_keys.map((f) => ({ name: f.name, schema: f.schema, table: f.table, columns: f.columns, their_columns: f.references })),
    };
  });
}

export const urlOf = ({ connection: c }: Pick<MysqlDb, "connection">, user: string, password: string) => `mysql://${encodeURIComponent(user)}:${password}@${c.host}:${c.port}/${c.schema}`;
/** The user it comes with, as a client gives it: where the host alone doesn't say which database it is, the user does. */
const first = (db: MysqlDb) => (db.connection.host.startsWith(db.id) ? "app" : `app.${db.id}`);

export const product: Product<MysqlDb> = {
  kind: "mysql",
  name: "MySQL",
  dialect: mysql,
  api: mysqlApi,
  version: (info) => `As MySQL ${(info as MysqlInfo).mysql_version}`,
  address: ({ connection: c }) => `${c.host}:${c.port}`,
  env: (db, { user, secret }) => `DATABASE_URL="${urlOf(db, user ?? first(db), secret)}"`,
  user: first,
  tools: (db) => {
    const { host, port, tls, schema } = db.connection;
    return [
      { id: "mysql", name: "mysql", code: `mysql -h ${host} -P ${port} -u ${first(db)} -p${tls ? " --ssl-mode=VERIFY_IDENTITY" : ""} ${schema}` },
      { id: "node", name: "Node.js", code: `import mysql from "mysql2/promise";\n\nconst db = mysql.createPool({\n  uri: process.env.DATABASE_URL,${tls ? "\n  ssl: {}," : ""}\n});\nconst [rows] = await db.query("select 1");` },
      { id: "drizzle", name: "Drizzle", code: `import { drizzle } from "drizzle-orm/mysql2";\nimport mysql from "mysql2/promise";\n\nconst db = drizzle(mysql.createPool({\n  uri: process.env.DATABASE_URL,${tls ? "\n  ssl: {}," : ""}\n}));` },
      { id: "prisma", name: "Prisma", code: `datasource db {\n  provider = "mysql"\n  url      = env("DATABASE_URL")\n}` },
      { id: "python", name: "Python", code: `import os\nfrom urllib.parse import urlparse\nimport mysql.connector\n\nurl = urlparse(os.environ["DATABASE_URL"])\ndb = mysql.connector.connect(\n    host=url.hostname,\n    port=url.port,\n    user=url.username,\n    password=url.password,\n    database=url.path[1:],\n)` },
      { id: "cli", name: "roll CLI", code: `roll mysql query ${db.id} "select 1"` },
    ];
  },
  logins: {
    one: "user",
    secret: "password",
    list: (id) => mysqlApi.users(id).then((l) => l.map(login)),
    make: (id, name, access) => mysqlApi.createUser(id, { name, access }).then((u) => ({ ...login(u), secret: u.password })),
    remove: (id, { id: user }) => mysqlApi.removeUser(id, user),
    removes: () => "Its connections are closed, and whatever uses it can't connect any more.",
    renew: (id, { id: user }) => mysqlApi.newPassword(id, user).then((u) => ({ ...login(u), secret: u.password })),
    wrong: (name) => (/^[A-Za-z0-9_-]{1,32}$/.test(name) ? undefined : "Letters, numbers, - and _, at most 32."),
  },
  tables: async (id) => {
    const schema = await mysqlApi.schema(id);
    const tables = tablesOf(schema).map((w) => w.table);
    return { tables, total: tables.length, cut: schema.truncated };
  },
  parts: async (id, table, words) => partsOf(tablesOf(await mysqlApi.schema(id)), table, words),
  run: async (id, sql, reads) => {
    const all = scriptOf(sql, "mysql");
    if (all.length > MOST_STATEMENTS) throw new Error(`That's ${all.length} statements. One run takes up to ${MOST_STATEMENTS}: select some of them.`);
    try {
      const { results, ms } = await mysqlApi.query(id, all.map((s) => s.sql), reads);
      const notices = results.flatMap((r) => r.warnings.map((w) => `${w.level} ${w.errno}: ${w.message}`));
      return { took_ms: ms, cut: results.some((r) => r.truncated), notices: [...new Set(notices)].slice(0, 20), results: results.map((r) => ({ columns: r.columns.map((c) => c.name), rows: r.rows.map((row) => row.map(textOf)), affected: r.affected_rows })) };
    } catch (e) {
      throw refused(e, all.map((s) => s.from));
    }
  },
};
