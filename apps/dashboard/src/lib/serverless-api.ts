/** What roll sqlite's and roll mysql's control APIs have in common (docs/sqlite/http-api.md, docs/mysql/http-api.md). */

import type { MysqlMade } from "./mysql-api";
import { holdsPassword } from "./new-password";
import { call } from "./roll-api";
import { serverlessApi, serverlessPath, type ServerlessKind } from "./serverless-databases";
import type { SqliteMade } from "./sqlite-api";

/** Moments are Unix milliseconds. */
export interface ServerlessDb {
  id: string;
  /** A label: two may have the same one. */
  name: string;
  region: string;
  /** The database it's a branch of, and the moment of that one it started from. */
  parent_id: string | null;
  parent_at_ms: number | null;
  /** How far back it can be restored or branched, 0 to 30. */
  history_days: number;
  /** How far back it goes now, if less: its account stores as much with history as its plan gives. */
  history_ms?: number | null;
  /** Since when it's been got ready, after it was restored or made as a branch of an earlier moment. Null: it is. */
  restoring_ms?: number | null;
  /** When that last failed. It's tried again. */
  restoring_failed_ms?: number | null;
  /** Only its project's admins change it. */
  protected: boolean;
  /** Its data when it was last used. */
  size_bytes: number;
  created_ms: number;
  /** Not to the second. Null: never. */
  last_used_ms: number | null;
  deleted_ms: number | null;
  /** Deleted: when it's gone for good. */
  purge_ms: number | null;
}
export interface ServerlessDetail {
  /** Null: its history couldn't be read just now. */
  restorable_from_ms: number | null;
  /** When its history gets shorter, and to what: its account stores too much with it. */
  shorter?: { from_ms: number; history_ms: number } | null;
  branches: number;
}
export interface ServerlessPricing {
  usd_per_gb_month: number;
  usd_per_million_rows_read: number;
  usd_per_million_rows_written: number;
}
export interface ServerlessInfo {
  region: string;
  tls: boolean;
  defaults: { history_days: number };
  limits: { max_history_days: number; /** How long a deleted one can be brought back. */ recover_days: number; max_answer_bytes: number; max_statement_ms: number; /** Of one database: roll mysql's only. */ max_connections?: number };
  /** Null: nothing is charged yet. */
  pricing: ServerlessPricing | null;
}
export interface ServerlessUsage {
  id: string;
  days: number;
  queries: number;
  rows_read: number;
  rows_written: number;
  /** Transactions that wrote, and times it was opened from object storage. */
  commits: number;
  wakes: number;
  /** Processor time that its clients' statements had, no waiting in it. It has no price. */
  work_ms: number;
  storage_bytes: number;
  /** Days (UTC) without use are left out. */
  by_day: { day: string; queries: number; rows_read: number; rows_written: number; commits: number; wakes: number; work_ms: number }[];
  /** Null while there are no prices. */
  cost: { storage_usd: number; rows_read_usd: number; rows_written_usd: number; total_usd: number } | null;
  /** What the account that pays for it has of this product, and may have. Null: nothing limits it. */
  account: { /** Null: every account has the same limits, and there's no other plan. */ plan: string | null; databases: number; max_databases: number; stored_bytes: number; max_stored_bytes: number; /** With all history and the trash: past `max` nothing new is made, past `stops_at` nothing is written. */ all_bytes: number; max_all_bytes: number; stops_at_bytes: number; /** It is past that and may write until then: it could store more before. */ stops_from_ms: number | null } | null;
}
export interface Restored<Db> {
  database: Db;
  restored_to_ms: number;
  /** The deleted database that holds what it was before. */
  previous: string;
}
export type LoginAccess = "full" | "read_only";
export type ServerlessChange = { name?: string; history_days?: number; protected?: boolean };

/** A value keeps its type: what JSON can't hold is an object that says what it is. */
export type SqlValue = null | number | string | { integer: string } | { real: string } | { blob: string };
/** As the pages write one. Bytes are in hexadecimal, as `x'0aff'`, which both databases read. */
export function textOf(v: SqlValue): string | null {
  if (v === null || typeof v === "string") return v;
  if (typeof v === "number") return String(v);
  if ("integer" in v) return v.integer;
  if ("real" in v) return v.real;
  return `x'${Array.from(atob(v.blob), (c) => c.charCodeAt(0).toString(16).padStart(2, "0")).join("")}'`;
}
export interface SqlResult {
  columns: { name: string; type: string | null }[];
  rows: SqlValue[][];
  /** There were more rows than the answer holds. */
  truncated: boolean;
  rows_read: number;
  rows_written: number;
}
export interface SqlAnswer<R extends SqlResult> {
  results: R[];
  ms: number;
}
/** The most statements one query takes. */
export const MOST_STATEMENTS = 100;

/** What the server writes where this person may not see a password or a token. */
const REDACTED = "[redacted]";
/** The token or the password in the answer that made it, which is the only one that has it. */
const secretOf = (made: Partial<SqliteMade> & Partial<MysqlMade>) => {
  const secret = made.auth?.token ?? made.user?.password;
  return secret === REDACTED ? undefined : secret;
};
/** Makes one, and keeps what signs in to it for its page, which shows it once (lib/new-password.ts). */
async function holding<T extends { id: string }>(make: () => Promise<T>): Promise<T> {
  const hold = holdsPassword();
  const made = await make();
  hold(made.id, secretOf(made as Partial<SqliteMade> & Partial<MysqlMade>));
  return made;
}
type MadeOf = { sqlite: SqliteMade; mysql: MysqlMade };
/** Makes one. With `projectId`, in that workspace project (`X-Roll-Project`), as Redis' is. */
export const makeDatabase = <K extends ServerlessKind>(kind: K, name: string, projectId?: string) =>
  holding(() => call<MadeOf[K]>("POST", serverlessPath(kind), { name }, projectId ? { "x-roll-project": projectId } : undefined));

/** The calls both have, for one of them. */
export function controlApi<Db extends ServerlessDb, Detail extends Db & ServerlessDetail, Made extends Db, Result extends SqlResult, Schema>(kind: ServerlessKind) {
  const at = (id: string) => serverlessPath(kind, id);
  return {
    info: () => call<ServerlessInfo>("GET", `/v1/${kind}`),
    get: (id: string) => call<Detail>("GET", at(id)),
    update: (id: string, to: ServerlessChange) => call<Db>("PATCH", at(id), to),
    /** It can be brought back until `purge_ms`. */
    remove: (id: string) => call<Db>("DELETE", at(id)),
    undelete: (id: string) => call<Db>("POST", `${at(id)}/undelete`),
    /** Made from it, newest first. */
    branches: (id: string) => call<Db[]>("GET", `${at(id)}/branches`),
    branch: (id: string, name: string, at_ms?: number) => holding(() => call<Made>("POST", `${at(id)}/branches`, { name, ...(at_ms !== undefined && { at_ms }) })),
    restore: (id: string, at_ms: number) => call<Restored<Db>>("POST", `${at(id)}/restore`, { at_ms }),
    usage: (id: string, days?: number) => serverlessApi.usage(kind, id, days),
    schema: (id: string) => call<Schema>("GET", `${at(id)}/schema`),
    /** Several run as one transaction. `reads`: the database refuses to write. */
    query: (id: string, statements: readonly string[], reads: boolean) =>
      call<SqlAnswer<Result>>("POST", `${at(id)}/query`, { ...(statements.length === 1 ? { sql: statements[0] } : { statements: statements.map((sql) => ({ sql })) }), ...(reads && { read_only: true }) }),
  };
}
