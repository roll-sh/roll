import type { MysqlDb, MysqlMade, MysqlSchema, MysqlUser } from "@/lib/mysql-api";
import type { ServerlessDb, SqlValue } from "@/lib/serverless-api";
import type { SqliteDb, SqliteMade, SqliteSchema, SqliteToken } from "@/lib/sqlite-api";

/**
 * roll sqlite's and roll mysql's control APIs in memory, as docs/sqlite/http-api.md and docs/mysql/http-api.md have
 * them. Rows aren't a database's: `answer` says what a statement gets. The pages' tests ask it, and so does the
 * local server screenshots are taken of (scripts/serverless-shots.mjs).
 */
export type Answered = { columns: string[]; rows: SqlValue[][]; changes?: number } | { error: string; code: string };
type Kind = "sqlite" | "mysql";
type Db = SqliteDb & MysqlDb & { schema: SqliteSchema & MysqlSchema; logins: (SqliteToken & MysqlUser)[] };
const DAY = 86_400_000;

/** Ids are never used again, also by another one: a page keeps what somebody chose by them. */
let n = 0;
export function serverlessFake({ now = Date.now, answer = () => ({ columns: ["1"], rows: [[1]] }) }: { now?: () => number; answer?: (sql: string, kind: Kind) => Answered } = {}) {
  const all: Record<Kind, Db[]> = { sqlite: [], mysql: [] };
  /** Every query, as it came. */
  const queries: { id: string; statements: string[]; read_only: boolean }[] = [];
  const add = (kind: Kind, over: Partial<Omit<Db, "schema">> & { name: string; schema?: Partial<SqliteSchema> | Partial<MysqlSchema> }) => {
    const id = over.id ?? `${kind === "sqlite" ? "sq" : "my"}-${String(++n).padStart(12, "k3v9x2m7p4qa")}`;
    const host = `${id}.${kind}.us-east-1.roll.sh`;
    const db = {
      region: "us-east-1",
      url: `libsql://${host}`,
      http_url: `https://${host}`,
      connection: { host, port: 3306, tls: true, schema: "app" },
      parent_id: null,
      parent_at_ms: null,
      history_days: 7,
      protected: false,
      size_bytes: 0,
      created_ms: now(),
      last_used_ms: null,
      deleted_ms: null,
      purge_ms: null,
      logins: [],
      ...over,
      id,
      schema: { tables: [], triggers: [], schemas: ["app"], truncated: false, ...over.schema },
    } as Db;
    all[kind].unshift(db);
    return db;
  };
  const shown = ({ schema: _, logins: __, url, http_url, connection, ...d }: Db, kind: Kind): ServerlessDb => ({ ...d, ...(kind === "sqlite" ? { url, http_url } : { connection }) }) as ServerlessDb;
  const login = (db: Db, name: string, access: SqliteToken["access"] = "full") => {
    const l = { id: `sqt_${++n}`, name, login: name, access, host: "%", can_log_in: true, hint: "x7Qa", created_ms: now(), password_ms: now(), expires_ms: null, last_used_ms: null };
    db.logins.unshift(l);
    return l;
  };
  /** What a new one answers: a token of roll sqlite's, or a user of roll mysql's. */
  const made = (db: Db, kind: Kind): SqliteMade | MysqlMade => {
    const l = login(db, kind === "sqlite" ? "" : "app");
    const secret = `rl${kind === "sqlite" ? "sq" : "my"}_secret${n}`;
    return { ...shown(db, kind), ...(kind === "sqlite" ? { auth: { ...l, token: secret } } : { user: { ...l, password: secret, url: `mysql://app:${secret}@${db.connection.host}:3306/app` } }) } as unknown as SqliteMade | MysqlMade;
  };
  const no = (status: number, code: string, error: string) => ({ status, body: { error, code } });

  /** One request; nothing where the path isn't theirs. */
  function ask(method: string, target: string, sent?: unknown): { status: number; body: unknown; headers?: Record<string, string> } | undefined {
    const url = new URL(target, "http://roll");
    const [, v, k, databases, id, what, one, more] = url.pathname.split("/").map(decodeURIComponent);
    if (v !== "v1" || (k !== "sqlite" && k !== "mysql")) return;
    const kind: Kind = k;
    const body = (sent ?? {}) as Record<string, never> & { name?: string; sql?: string; statements?: { sql: string }[]; read_only?: boolean; at_ms?: number; access?: SqliteToken["access"] };
    if (!databases)
      return {
        status: 200,
        body: {
          sqlite_version: "3.50.4",
          mysql_version: "8.4.13",
          extensions: ["fts5", "json"],
          region: "us-east-1",
          tls: true,
          defaults: { history_days: 7, schema: "app" },
          limits: { max_history_days: 30, recover_days: 7, max_database_bytes: 10 * 1024 ** 3, max_users: 100, max_answer_bytes: 10 << 20, max_statement_ms: 30_000 },
          pricing: { proposed: true, usd_per_gb_month: 0.25, usd_per_million_rows_read: 0.001, usd_per_million_rows_written: 1 },
        },
      };
    if (!id) {
      if (method === "POST") return { status: 201, body: made(add(kind, { name: body.name! }), kind) };
      const q = url.searchParams.get("q") ?? "";
      const limit = Number(url.searchParams.get("limit") ?? 100);
      const found = all[kind].filter((d) => (d.deleted_ms !== null) === (url.searchParams.get("deleted") === "true") && (d.name.includes(q) || d.id === q));
      const from = url.searchParams.has("after") ? found.findIndex((d) => d.id === url.searchParams.get("after")) + 1 : 0;
      const page = found.slice(from, from + limit);
      return { status: 200, body: page.map((d) => shown(d, kind)), headers: from + limit < found.length ? { "x-roll-next-after": page.at(-1)!.id } : undefined };
    }
    const db = all[kind].find((d) => d.id === id);
    if (!db) return no(404, "not_found", "no such database");
    const answers = () => shown(db, kind);
    if (!what) {
      if (method === "GET") return { status: 200, body: { ...answers(), restorable_from_ms: db.created_ms, branches: all[kind].filter((b) => b.parent_id === id && b.deleted_ms === null).length, ...(kind === "sqlite" ? { tokens: db.logins.length } : { users: db.logins }) } };
      if (method === "PATCH") Object.assign(db, body);
      if (method === "DELETE") Object.assign(db, { deleted_ms: now(), purge_ms: now() + 7 * DAY });
      return { status: 200, body: answers() };
    }
    if (what === "undelete") return db.deleted_ms === null ? no(409, "not_deleted", "the database isn't deleted") : (Object.assign(db, { deleted_ms: null, purge_ms: null }), { status: 200, body: answers() });
    if (db.deleted_ms !== null) return no(409, "deleted", "the database is deleted: undelete it first");
    switch (what) {
      case "branches":
        if (method === "GET") return { status: 200, body: all[kind].filter((b) => b.parent_id === id && b.deleted_ms === null).map((b) => shown(b, kind)) };
        return { status: 201, body: made(add(kind, { name: body.name ?? `${db.name}-branch`, parent_id: id, parent_at_ms: body.at_ms ?? now(), size_bytes: db.size_bytes, last_used_ms: null, schema: db.schema }), kind) };
      case "restore": {
        const before = add(kind, { name: `${db.name}-before-restore`, deleted_ms: now(), purge_ms: now() + 7 * DAY, size_bytes: db.size_bytes, schema: db.schema });
        return { status: 200, body: { database: answers(), restored_to_ms: body.at_ms, previous: before.id } };
      }
      case "tokens":
      case "users": {
        if (method === "GET") return { status: 200, body: db.logins };
        if (method === "DELETE") {
          db.logins = db.logins.filter((l) => l.id !== one && l.name !== one);
          return { status: 200, body: { [what === "tokens" ? "revoked" : "deleted"]: one } };
        }
        if (!more && what === "users" && db.logins.some((l) => l.name === body.name)) return no(409, "exists", `the database has a user ${body.name}`);
        const l = more ? db.logins.find((l) => l.name === one)! : login(db, body.name ?? "", body.access);
        const secret = `rl${kind === "sqlite" ? "sq" : "my"}_secret${++n}`;
        return { status: 201, body: { ...l, token: secret, password: secret } };
      }
      case "usage": {
        const count = Number(url.searchParams.get("days") ?? 30);
        const old = db.last_used_ms === null ? 0 : Math.min(count, Math.ceil((now() - db.created_ms) / DAY));
        const by_day = Array.from({ length: old }, (_, i) => ({ day: new Date(now() - (old - 1 - i) * DAY).toISOString().slice(0, 10), queries: 900 + ((i * 7919) % 700), rows_read: 41_000 + ((i * 104_729) % 38_000), rows_written: 210 + ((i * 1299) % 330) }));
        const sum = (key: "queries" | "rows_read" | "rows_written") => by_day.reduce((s, d) => s + d[key], 0);
        const cost = { storage_usd: ((db.size_bytes / 1e9) * 0.25 * old) / 30, rows_read_usd: sum("rows_read") * 1e-9, rows_written_usd: sum("rows_written") * 1e-6 };
        return { status: 200, body: { id, days: count, queries: sum("queries"), rows_read: sum("rows_read"), rows_written: sum("rows_written"), storage_bytes: db.size_bytes, by_day, cost: { ...cost, total_usd: cost.storage_usd + cost.rows_read_usd + cost.rows_written_usd } } };
      }
      case "schema":
        return { status: 200, body: db.schema };
      case "query": {
        const statements = body.statements?.map((s) => s.sql) ?? [body.sql!];
        queries.push({ id, statements, read_only: !!body.read_only });
        const results = [];
        for (const [i, sql] of statements.entries()) {
          const a = answer(sql, kind);
          if ("error" in a) return { status: 400, body: { error: a.error, code: "sql", sqlite_code: a.code, errno: Number(a.code), sqlstate: "", statement: i } };
          results.push({ columns: a.columns.map((name) => ({ name, type: null })), rows: a.rows, truncated: false, rows_read: a.rows.length, rows_written: a.changes ?? 0, changes: a.changes ?? 0, affected_rows: a.changes ?? 0, last_insert_rowid: null, last_insert_id: null, warnings: [] });
        }
        return { status: 200, body: { results, ms: 1.4 } };
      }
    }
    return no(404, "not_found", "no such route");
  }
  /** `fetch` for a test. */
  const fetched = async (input: string | URL | Request, init?: RequestInit) => {
    const said = ask(init?.method ?? "GET", String(input instanceof Request ? input.url : input), typeof init?.body === "string" ? JSON.parse(init.body) : undefined) ?? { status: 404, body: { error: "no route" } };
    return new Response(JSON.stringify(said.body), { status: said.status, headers: { "content-type": "application/json", ...("headers" in said ? said.headers : {}) } });
  };
  return { all, add, login, queries, ask, fetch: fetched };
}
