# roll sqlite HTTP API

The contract between `crates/sqlite-control` and its clients: `apps/dashboard/src/lib/sqlite-api.ts`,
`roll sqlite` (`crates/roll-cli/src/sqlite.rs`) and the MCP tools. Change them together. The design
both databases share is [docs/databases/README.md](../databases/README.md).

- [Control API (`/v1/sqlite`)](#control-api-v1sqlite)
- [Shapes](#shapes)
- [SQL values](#sql-values)
- [Connecting: the data API](#connecting-the-data-api)
- [Who may do what](#who-may-do-what)

## Control API (`/v1/sqlite`)

- JSON bodies and answers. Errors are `{"error": string, "code": string}`; codes below.
  Moments are Unix milliseconds and their names end in `_ms`.
- A database is named by its **id** (`sq-` and 12 characters) in every path. Its `name` is a label:
  1–63 letters, digits, `-` or `_`, and two databases may have the same one.
- `POST /v1/sqlite/databases` takes the header `X-Roll-Project: prj_…` to put the database in a
  workspace project. A branch goes in its parent's project by itself.
- Lists page with `?limit=` (1–200, default 100) and `?after=`. A page with more after it answers
  `X-Roll-Next-After: <cursor>`. Page by the header, never by counting rows.
- **Nothing here wakes a database** except `query`, `schema`, `dump` and `import`. There is no
  on or off to show: an unused database has nothing running, and `last_used_ms` says when it last had.

| Code | Status | Meaning |
| --- | --- | --- |
| `invalid` | 400 | a field that doesn't parse or is out of range; `error` says which |
| `out_of_history` | 400 | a moment before `restorable_from_ms`, or in the future |
| `sql` | 400 | SQLite refused the SQL ([SqlError](#shapes)) |
| `forbidden` | 403 | the caller may not do this |
| `not_found` | 404 | no such database (or none the caller can see), token or deleted database |
| `deleted` | 409 | the database is deleted: undelete it first |
| `not_deleted` | 409 | undeleting a database that isn't deleted |
| `not_empty` | 409 | importing a SQLite file into a database that has tables |
| `limit_reached` | 409 | the account has as many databases, or stores as much, as its plan gives ([what an account may have](../databases/README.md#what-an-account-may-have)); `error` says which. Once it stores that much, a write is refused as `sql`, `SQLITE_FULL`. Once it stores far more than that with its history, nothing is written: `SQLITE_READONLY` |
| `spend_cap_reached` | 402 | making a database or a branch once the account reached its spend cap (never while there are no prices) |
| `too_large` | 413 | a body or an answer over its limit |
| `timeout` | 408 | the request's body took over 30 seconds to arrive: nothing ran |
| `busy` | 503 | the database is moving to another node, too many requests wait for it, or it can't be opened because object storage is away; nothing was done: `Retry-After` |
| `uncertain` | 500 | the request may have been done or not: object storage did not confirm it, or the database moved to another node meanwhile. Look before you send it again |

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/sqlite` | | `Info` |
| `GET /v1/sqlite/databases?q=&project=&deleted=&limit=&after=` | | `Database[]`, newest first. `q`: in the name, or an id. `project`: only that workspace project's. `deleted=true`: the deleted ones instead |
| `POST /v1/sqlite/databases` | `{ name: string, history_days?: number, protected?: boolean, token?: boolean /* default true */ }` | 201 `Database & { auth?: NewToken }`: with a full token unless `token` is false |
| `GET /v1/sqlite/databases/{id}` | | `DatabaseDetail` |
| `PATCH /v1/sqlite/databases/{id}` | `{ name?, history_days?, protected? }` | `Database` |
| `DELETE /v1/sqlite/databases/{id}` | | `Database` with `deleted_ms` and `purge_ms`. Its tokens stop working at once; it can be undeleted until `purge_ms` |
| `POST /v1/sqlite/databases/{id}/undelete` | | `Database`; its tokens work again |
| `DELETE /v1/sqlite/databases/{id}/trash` | | 204. For good, before its days are over: nobody can bring it back, and what it stored counts no more. Only a deleted database (409 `not_deleted`) |
| `GET /v1/sqlite/databases/{id}/branches` | | `Database[]`: made from it, newest first (at most 200) |
| `POST /v1/sqlite/databases/{id}/branches` | `{ name?: string /* default "<name>-branch" */, at_ms?: number /* default now */, token?: boolean /* default true */ }` | 201 as creating one. Nothing is copied, whatever its size |
| `POST /v1/sqlite/databases/{id}/restore` | `{ at_ms: number }` | `Restored`: the database is as it was then, at the same address, with the same tokens |
| `GET /v1/sqlite/databases/{id}/tokens` | | `Token[]`, newest first |
| `POST /v1/sqlite/databases/{id}/tokens` | `{ name?: string, access?: "full" \| "read_only" /* default full */, expires_ms?: number \| null }` | 201 `NewToken`: the only time the token is shown |
| `DELETE /v1/sqlite/databases/{id}/tokens/{token}` | `{token}` is a token's id | `{ "revoked": id }`: refused from the next request on |
| `GET /v1/sqlite/databases/{id}/usage?days=` | `days` 1–366, default 30 | `Usage` |
| `POST /v1/sqlite/databases/{id}/query` | `Query` | `QueryAnswer` |
| `GET /v1/sqlite/databases/{id}/schema` | | `Schema` |
| `GET /v1/sqlite/databases/{id}/dump?format=` | `sqlite` (default) or `sql` | the database, streamed: `application/vnd.sqlite3`, or `application/sql` |
| `POST /v1/sqlite/databases/{id}/import` | a SQLite file (`application/vnd.sqlite3`, into a database without tables only) or SQL text (`application/sql`) | `{ "size_bytes": number }`. All of it or nothing |

**Usage** counts every statement, those that fail and those that run out of time too. One whose client
leaves is stopped and counts what it had read and written, as the others do. Only one that doesn't stop, and whose process has to
be ended, counts its working time alone. A SQLite file that is dumped or imported counts 40
rows for each of its 4 KiB pages.

Creating a branch or a database is instant: a row, and one small object.

**Restoring** keeps what the database held before as a deleted database of its own, named
`<name>-before-restore`: undelete it within its days to look at it or go back.

**A database that was restored, or made as a branch of an earlier moment, is got ready in the background**: what was written shortly before
that moment is put in order once, which may take most of a minute when it was much. `restoring_ms` is set until then. Who uses it before
waits for that, and is answered 503 after thirty seconds, "the database is being restored; try again in a few seconds". A failure is tried again, less and less often, and `restoring_failed_ms` says when the
last one was.

## Shapes

TypeScript notation; `?` marks a field that may be absent, `| null` one that is present and null.

```ts
interface Info {
  sqlite_version: string;            // "3.50.4"
  extensions: string[];              // "fts5", "json", "rtree", "math", …
  region: string;
  tls: boolean;
  defaults: { history_days: number };
  limits: {
    max_history_days: number;        // 30
    recover_days: number;            // how long a deleted database can be undeleted: 7
    max_database_bytes: number;
    max_answer_bytes: number;        // one query's answer, and one row; less on a small node
    max_statement_ms: number;
  };
  pricing: Pricing | null;           // null: there are no prices yet, and nothing is charged
}

interface Pricing {
  usd_per_gb_month: number;          // stored, history included
  usd_per_million_rows_read: number;
  usd_per_million_rows_written: number;
}

interface Database {
  id: string;                        // "sq-k3v9x2m7p4qa"
  name: string;
  region: string;
  url: string;                       // DATABASE_URL: "libsql://sq-….sqlite.<region>.<domain>", or "http://127.0.0.1:56390"
  http_url: string;                  // the same address for curl and WebSocket-less clients: "https://…"
  parent_id: string | null;          // the database it's a branch of
  parent_at_ms: number | null;       // the moment of the parent it started from
  history_days: number;              // how far back it can be restored or branched, 0–30
  history_ms: number | null;         // how far back it goes now, if less: its account's databases store as much with their history as its plan gives
  restoring_ms: number | null;       // since when it's been got ready, after a restore or as a branch of an earlier moment; null: it is
  restoring_failed_ms: number | null; // when that last failed: it's tried again
  protected: boolean;                // only its project's admins change it
  size_bytes: number;                // its data when it was last used
  created_ms: number;
  last_used_ms: number | null;       // to about a minute; null: never
  deleted_ms: number | null;
  purge_ms: number | null;           // deleted: when it is gone for good
}

interface DatabaseDetail extends Database {
  restorable_from_ms: number | null; // null: its history couldn't be read just now
  shorter: { from_ms: number; history_ms: number } | null; // its history gets shorter then, to this: its account stores too much with it
  branches: number;
  tokens: number;
}

interface Token {
  id: string;                        // "sqt_…"
  name: string;
  access: "full" | "read_only";
  hint: string;                      // the token's last 4 characters
  created_ms: number;
  expires_ms: number | null;
  last_used_ms: number | null;       // to about an hour
}

interface NewToken extends Token {
  token: string;                     // DATABASE_AUTH_TOKEN: "rlsq_…"; shown once
}

interface Restored {
  database: Database;
  restored_to_ms: number;
  previous: string;                  // the id of the deleted database holding what it was before
}

interface Usage {
  id: string;
  days: number;
  queries: number;
  rows_read: number;                 // rows SQLite looked at, not only those returned
  rows_written: number;              // rows inserted, updated or deleted, and their index entries
  commits: number;                   // transactions that wrote
  wakes: number;                     // times it was opened from object storage
  work_ms: number;                   // working time: processor time that its clients' statements had, no waiting in it. Counted, not charged for
  storage_bytes: number;             // now: data and kept history. Not what it shares with its parent, until that is gone for good
  by_day: { day: string /* "2026-12-26", UTC */; queries: number; rows_read: number; rows_written: number; commits: number; wakes: number; work_ms: number }[]; // days without use are left out
  cost: { storage_usd: number; rows_read_usd: number; rows_written_usd: number; total_usd: number } | null; // null while there are no prices
  // What the account that pays for it has of roll sqlite, and may have. null: nothing limits it. Its data as it is now, without history.
  account: { plan: string | null; databases: number; max_databases: number; stored_bytes: number; max_stored_bytes: number;
             // With all history and the trash. Past `max_all_bytes` nothing new is made, and past `stops_at_bytes` nothing is written.
             // `stops_from_ms`: it is past that already and may write until then, as it could store more before. Otherwise null.
             // `plan`: null where every account has the same limits, and there's no other plan.
             all_bytes: number; max_all_bytes: number; stops_at_bytes: number; stops_from_ms: number | null } | null;
}

// One statement, or several as one transaction (all of them, or none).
type Query = (Statement | { statements: Statement[] /* 1–100 */ }) & {
  read_only?: boolean;               // SQLite itself refuses to write
};
interface Statement {
  sql: string;                       // one statement
  params?: Value[] | Record<string, Value>; // by position, or by name without its ":", "@" or "$"
}

interface QueryAnswer {
  results: Result[];                 // one for each statement, in order
  ms: number;
}
interface Result {
  columns: { name: string; type: string | null /* as declared */ }[];
  rows: Value[][];
  truncated: boolean;                // there were more rows than the answer holds
  rows_read: number;
  rows_written: number;
  changes: number;                   // rows the statement inserted, updated or deleted
  last_insert_rowid: string | null;
}

interface SqlError {
  error: string;                     // SQLite's own message: "UNIQUE constraint failed: users.email"
  code: "sql";
  sqlite_code: string;               // "SQLITE_CONSTRAINT_UNIQUE"
  statement: number;                 // which of the statements, from 0
}

interface Schema {
  tables: {
    name: string;
    kind: "table" | "view" | "virtual";
    sql: string;
    columns: { name: string; type: string; not_null: boolean; default: string | null; primary_key: number /* its place in the key from 1; 0: not in it */; generated: boolean }[];
    indexes: { name: string; unique: boolean; partial: boolean; columns: (string | null)[] /* null: an expression */; sql: string | null }[];
    foreign_keys: { columns: string[]; table: string; references: (string | null)[]; on_update: string; on_delete: string }[];
  }[];
  triggers: { name: string; table: string; sql: string }[];
  truncated: boolean;                // more than 1,000 tables
}
```

## SQL values

A value keeps its SQLite type, both ways:

| SQLite | JSON |
| --- | --- |
| NULL | `null` |
| INTEGER up to 2^53 | a number |
| a larger INTEGER | `{ "integer": "9223372036854775807" }` |
| REAL | a number (`{ "real": "inf" }` and `"-inf"` for the infinities) |
| TEXT | a string |
| BLOB | `{ "blob": "<base64>" }` |

`true` and `false` are taken as 1 and 0.

## Connecting: the data API

Every database has its own address, `url`, and any client of **libSQL** connects with that and a token:

```sh
DATABASE_URL=libsql://sq-k3v9x2m7p4qa.sqlite.us-east-1.roll.sh
DATABASE_AUTH_TOKEN=rlsq_…
```

```ts
import { createClient } from "@libsql/client";
const db = createClient({ url: process.env.DATABASE_URL!, authToken: process.env.DATABASE_AUTH_TOKEN });
await db.execute({ sql: "SELECT * FROM users WHERE id = ?", args: [1] });
```

```sh
curl https://sq-k3v9x2m7p4qa.sqlite.us-east-1.roll.sh/query \
  -H "Authorization: Bearer $DATABASE_AUTH_TOKEN" \
  -d '{"sql": "SELECT 1"}'
```

What Prisma, Go and the others each need, and which were tried, is in [clients.md](clients.md).

A batch's steps, and a pipeline's requests, each have a result or an error of their own. `NOT_RUN` means that this one wasn't
run and that something before it was committed, so only what failed may be sent again. A `sequence` ends at its first error, and
what its statements before that did is kept, as in SQLite's own shell.

The data API (`crates/sqlite-server`) is libSQL's Hrana protocol over HTTP (`/v2/pipeline`,
`/v3/pipeline`, `/v3/cursor`) and WebSocket (`/`), and plain JSON at `/query` and `/batch`. On one
node without the edge every database is at the same address and the token says which one it is.

Only a database's own tokens open its data API, never a roll token (`rlt_…`).

## Who may do what

The actions are roll-access's (docs/permissions.md). A member of a database's project
(docs/members.md) may do what Redis's table there says for the same action.

| Action | Routes |
| --- | --- |
| `read` | the lists, one database, its branches, token list, usage and schema; `query` with `read_only: true`; `dump` |
| `write` | create, branch, change, undelete, `import`; any other `query` |
| `delete` | delete, restore; a `query` that says `DROP` (with `write`); `import` of SQL text (with `write`) |
| `reveal` | make a token (one with full access needs `write` too). Creating a database or a branch answers its first token only to a caller who may `reveal` too: for another, `auth.token` is `"[redacted]"` |
| `admin` | delete for good; revoke a token; `protected` |
