/** roll sqlite's control API (`/v1/sqlite`, crates/sqlite-control). The contract is docs/sqlite/http-api.md: change both together. */

import { apiHeaders, ApiError, apiUrl, call } from "./roll-api";
import { withSession } from "./code-token";
import { serverlessPath } from "./serverless-databases";
import { controlApi, type LoginAccess, type ServerlessDb, type ServerlessDetail, type ServerlessInfo, type SqlResult } from "./serverless-api";

export interface SqliteDb extends ServerlessDb {
  /** What libSQL's clients connect to. */
  url: string;
  /** The same address for a plain request. */
  http_url: string;
}
export type SqliteDetail = SqliteDb & ServerlessDetail & { tokens: number };
export interface SqliteToken {
  id: string;
  name: string;
  access: LoginAccess;
  /** Its last four characters. */
  hint: string;
  created_ms: number;
  expires_ms: number | null;
  last_used_ms: number | null;
}
/** The only answer with the token itself. */
export type NewSqliteToken = SqliteToken & { token: string };
export type SqliteMade = SqliteDb & { auth?: NewSqliteToken };
export interface SqliteInfo extends ServerlessInfo {
  sqlite_version: string;
  extensions: string[];
}
export interface SqliteResult extends SqlResult {
  changes: number;
  last_insert_rowid: string | null;
}
export interface SqliteSchema {
  tables: {
    name: string;
    kind: "table" | "view" | "virtual";
    sql: string;
    /** `primary_key`: its place in the key from 1, 0 for none. */
    columns: { name: string; type: string; not_null: boolean; default: string | null; primary_key: number; generated: boolean }[];
    indexes: { name: string; unique: boolean; partial: boolean; columns: (string | null)[]; sql: string | null }[];
    foreign_keys: { columns: string[]; table: string; references: (string | null)[]; on_update: string; on_delete: string }[];
  }[];
  triggers: { name: string; table: string; sql: string }[];
  /** More than 1,000 tables. */
  truncated: boolean;
}

const at = (id: string) => serverlessPath("sqlite", id);
/** A request whose body or answer is a file. */
async function file(method: string, path: string, body?: Blob, type?: string): Promise<Response> {
  const res = await fetch(apiUrl(path), withSession({ method, body, headers: { ...apiHeaders(), ...(type && { "content-type": type }) }, cache: "no-store" }));
  if (res.ok) return res;
  const said = (await res.json().catch(() => null)) as { error?: string; code?: string } | null;
  throw new ApiError(said?.error ?? `${res.status} ${res.statusText}`, res.status, said?.code, said);
}
export const sqliteApi = {
  ...controlApi<SqliteDb, SqliteDetail, SqliteMade, SqliteResult, SqliteSchema>("sqlite"),
  tokens: (id: string) => call<SqliteToken[]>("GET", `${at(id)}/tokens`),
  createToken: (id: string, token: { name?: string; access?: LoginAccess; expires_ms?: number | null }) => call<NewSqliteToken>("POST", `${at(id)}/tokens`, token),
  /** Refused from the next request on. */
  revokeToken: (id: string, token: string) => call<{ revoked: string }>("DELETE", `${at(id)}/tokens/${encodeURIComponent(token)}`),
  /** All of it, as a SQLite file or as SQL. */
  dump: (id: string, format: "sqlite" | "sql") => file("GET", `${at(id)}/dump?format=${format}`).then((r) => r.blob()),
  /** A SQLite file only goes into a database without tables; SQL text into any. All of it or nothing. */
  import: (id: string, from: Blob, format: "sqlite" | "sql") => file("POST", `${at(id)}/import`, from, format === "sql" ? "application/sql" : "application/vnd.sqlite3").then((r) => r.json() as Promise<{ size_bytes: number }>),
};
