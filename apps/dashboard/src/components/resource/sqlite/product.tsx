import { agoMs } from "@/lib/time";
import { ApiError } from "@/lib/roll-api";
import { scriptOf } from "@/lib/sql-console";
import { MOST_STATEMENTS, textOf } from "@/lib/serverless-api";
import { sqliteApi, type SqliteDb, type SqliteInfo, type SqliteSchema, type SqliteToken } from "@/lib/sqlite-api";
import type { Login, Product } from "../serverless/product";
import { Refused } from "../sql/dialect";
import { partsOf, type Whole } from "../sql/schema";
import { dateAt } from "../trace";
import { sqlite } from "./dialect";
import { Files } from "./files";

const login = (t: SqliteToken): Login => ({
  id: t.id,
  name: t.name || "No name",
  access: t.access,
  about: [`ends in ${t.hint}`, t.last_used_ms ? `used ${agoMs(t.last_used_ms)}` : "never used", t.expires_ms && `${t.expires_ms < Date.now() ? "ended" : "until"} ${dateAt(t.expires_ms / 1000)}`].filter(Boolean).join(", "),
});

/** What SQLite says no with. Its own code tells more than the number of an error would. */
function refused(e: unknown, from: number[]): unknown {
  const said = e instanceof ApiError && e.code === "sql" ? (e.body as { sqlite_code?: string; statement?: number } | undefined) : undefined;
  if (!said) return e;
  const { message } = e as ApiError;
  const what = said.sqlite_code?.startsWith("SQLITE_READONLY") ? "writes" : /^no such table/i.test(message) ? "table" : /^no such column|has no column named/i.test(message) ? "column" : undefined;
  return new Refused(message.charAt(0).toUpperCase() + message.slice(1), said.sqlite_code ?? "", what, from[said.statement ?? 0]);
}

export function tablesOf(schema: SqliteSchema): Whole[] {
  const key = (t: SqliteSchema["tables"][number]) => t.columns.filter((c) => c.primary_key > 0).sort((a, z) => a.primary_key - z.primary_key).map((c) => c.name);
  const keys = new Map(schema.tables.map((t) => [t.name.toLowerCase(), key(t)]));
  return schema.tables.map((t) => ({
    table: { id: t.name, schema: "", name: t.name, kind: t.kind === "view" ? "view" : "table", rows: null, columns: t.columns.map((c) => [c.name, c.type] as const), column_count: t.columns.length, key: key(t) },
    columns: t.columns.map((c) => ({ name: c.name, type: c.type, nullable: !c.not_null && !c.primary_key, made: c.generated, has_default: c.default !== null, default: c.default })),
    indexes: t.indexes.map((i) => ({ name: i.name, columns: i.columns, unique: i.unique, partial: i.partial, primary: false, ...(i.sql && { definition: i.sql.replace(/^[^(]*/, "") }) })),
    links: t.foreign_keys.map((f, n) => {
      // Without its columns named, a key leads to the other table's own.
      const to = keys.get(f.table.toLowerCase()) ?? [];
      return { name: `${t.name} ${n}`, schema: "", table: schema.tables.find((o) => o.name.toLowerCase() === f.table.toLowerCase())?.name ?? f.table, columns: f.columns, their_columns: f.references.map((r, i) => r ?? to[i] ?? "") };
    }),
  }));
}

const env = `process.env.DATABASE_URL`;
export const product: Product<SqliteDb> = {
  kind: "sqlite",
  name: "SQLite",
  dialect: sqlite,
  api: sqliteApi,
  version: (info) => `SQLite ${(info as SqliteInfo).sqlite_version}`,
  address: (db) => db.url,
  env: (db, { secret }) => `DATABASE_URL="${db.url}"\nDATABASE_AUTH_TOKEN="${secret}"`,
  tools: (db) => [
    { id: "ts", name: "TypeScript", code: `import { createClient } from "@libsql/client";\n\nconst db = createClient({\n  url: ${env}!,\n  authToken: process.env.DATABASE_AUTH_TOKEN,\n});\nconst { rows } = await db.execute("select 1");` },
    { id: "drizzle", name: "Drizzle", code: `import { drizzle } from "drizzle-orm/libsql";\n\nconst db = drizzle({\n  connection: {\n    url: ${env}!,\n    authToken: process.env.DATABASE_AUTH_TOKEN,\n  },\n});` },
    { id: "python", name: "Python", code: `import os\nimport libsql\n\ndb = libsql.connect(\n    database=os.environ["DATABASE_URL"],\n    auth_token=os.environ["DATABASE_AUTH_TOKEN"],\n)\nprint(db.execute("select 1").fetchall())` },
    { id: "go", name: "Go", code: `import (\n\t"database/sql"\n\t"os"\n\n\t_ "github.com/tursodatabase/libsql-client-go/libsql"\n)\n\ndb, err := sql.Open("libsql", os.Getenv("DATABASE_URL")+"?authToken="+os.Getenv("DATABASE_AUTH_TOKEN"))` },
    { id: "curl", name: "curl", code: `curl ${db.http_url}/query \\\n  -H "Authorization: Bearer $DATABASE_AUTH_TOKEN" \\\n  -H "Content-Type: application/json" \\\n  -d '{"sql": "select 1"}'` },
    { id: "cli", name: "roll CLI", code: `roll sqlite query ${db.id} "select 1"` },
  ],
  logins: {
    one: "token",
    secret: "token",
    list: (id) => sqliteApi.tokens(id).then((l) => l.map(login)),
    make: (id, name, access) => sqliteApi.createToken(id, { name, access }).then((t) => ({ ...login(t), secret: t.token })),
    remove: (id, { id: token }) => sqliteApi.revokeToken(id, token),
    removes: () => "Whatever uses it is refused from the next request on.",
    wrong: () => undefined,
  },
  tables: async (id) => {
    const schema = await sqliteApi.schema(id);
    const tables = tablesOf(schema).map((w) => w.table);
    return { tables, total: tables.length, cut: schema.truncated };
  },
  parts: async (id, table, words) => partsOf(tablesOf(await sqliteApi.schema(id)), table, words),
  run: async (id, sql, reads) => {
    const all = scriptOf(sql, "sqlite");
    if (all.length > MOST_STATEMENTS) throw new Error(`That's ${all.length} statements. One run takes up to ${MOST_STATEMENTS}: select some of them.`);
    try {
      const { results, ms } = await sqliteApi.query(id, all.map((s) => s.sql), reads);
      return { took_ms: ms, cut: results.some((r) => r.truncated), results: results.map((r) => ({ columns: r.columns.map((c) => c.name), rows: r.rows.map((row) => row.map(textOf)), affected: r.changes })) };
    } catch (e) {
      throw refused(e, all.map((s) => s.from));
    }
  },
  own: (db, kept) => ({ id: "file", title: "As a file", children: <Files key={db.id} db={db} kept={kept} /> }),
};
