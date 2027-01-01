# roll mysql HTTP API

The contract between `crates/mysql-control` and its clients: `apps/dashboard/src/lib/mysql-api.ts`,
`roll mysql` (`crates/roll-cli/src/mysql.rs`) and the MCP tools. Change them together. The design
both databases share is [docs/databases/README.md](../databases/README.md). It follows
[roll sqlite's](../sqlite/http-api.md) wherever the two can be the same.

- [Control API (`/v1/mysql`)](#control-api-v1mysql)
- [Shapes](#shapes)
- [SQL values](#sql-values)
- [Connecting](#connecting)
- [Who may do what](#who-may-do-what)

## Control API (`/v1/mysql`)

- JSON bodies and answers. Errors are `{"error": string, "code": string}`; codes below.
  Moments are Unix milliseconds and their names end in `_ms`.
- **A database here is what MySQL calls a server**: it has users, and holds any number of MySQL's own
  databases (`CREATE DATABASE`), called *schemas* in this API. A new one has the schema `app`.
- A database is named by its **id** (`my-` and 12 characters) in every path. Its `name` is a label:
  1–63 letters, digits, `-` or `_`, and two databases may have the same one.
- `POST /v1/mysql/databases` takes the header `X-Roll-Project: prj_…` to put the database in a
  workspace project. A branch goes in its parent's project by itself.
- Lists page with `?limit=` (1–200, default 100) and `?after=`. A page with more after it answers
  `X-Roll-Next-After: <cursor>`. Page by the header, never by counting rows.
- **Nothing here wakes a database** except `query` and `schema`. There is no on or off to show: an
  unused database has nothing running, and `last_used_ms` says when it last had.
- **A `query` whose client goes away is stopped**, as a statement of a MySQL connection is: what
  it hasn't committed is rolled back. A commit that is on its way goes on, so a client that lost its
  connection has to look before it sends a change again.

| Code | Status | Meaning |
| --- | --- | --- |
| `invalid` | 400 | a field that doesn't parse or is out of range; `error` says which |
| `out_of_history` | 400 | a moment before `restorable_from_ms`, or in the future |
| `sql` | 400 | MySQL refused the SQL ([SqlError](#shapes)) |
| `forbidden` | 403 | the caller may not do this |
| `not_found` | 404 | no such database (or none the caller can see) or user |
| `deleted` | 409 | the database is deleted: undelete it first |
| `not_deleted` | 409 | undeleting a database that isn't deleted |
| `exists` | 409 | the database has a user of that name |
| `limit_reached` | 409 | the account has as many databases, or stores as much, as its plan gives ([what an account may have](../databases/README.md#what-an-account-may-have)); `error` says which. Once it stores that much, a write is refused as `sql`, 1114. Once it stores far more than that with its history, nothing is written: 1290 |
| `spend_cap_reached` | 402 | making a database or a branch once the account reached its spend cap (never while there are no prices) |
| `too_large` | 413 | a body or an answer over its limit |
| `timeout` | 408 | the request's body took over 30 seconds to arrive: nothing ran |
| `busy` | 503 | the database is moving to another node, too many requests wait for it, or it can't be opened because object storage is away; nothing was done: `Retry-After` |
| `uncertain` | 500 | the request may have been done or not: object storage did not confirm it, or the database moved to another node meanwhile. Look before you send it again |

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/mysql` | | `Info` |
| `GET /v1/mysql/databases?q=&project=&deleted=&limit=&after=` | | `Database[]`, newest first. `q`: in the name, or an id. `project`: only that workspace project's. `deleted=true`: the deleted ones instead |
| `POST /v1/mysql/databases` | `{ name: string, history_days?: number, protected?: boolean }` | 201 `Database & { user: NewUser }`: its first user, `app`, with full access |
| `GET /v1/mysql/databases/{id}` | | `DatabaseDetail` |
| `PATCH /v1/mysql/databases/{id}` | `{ name?, history_days?, protected? }` | `Database` |
| `DELETE /v1/mysql/databases/{id}` | | `Database` with `deleted_ms` and `purge_ms`. Its connections close; it can be undeleted until `purge_ms` |
| `POST /v1/mysql/databases/{id}/undelete` | | `Database`; its users' passwords work again |
| `DELETE /v1/mysql/databases/{id}/trash` | | 204. For good, before its days are over: nobody can bring it back, and what it stored counts no more. Only a deleted database (409 `not_deleted`) |
| `GET /v1/mysql/databases/{id}/branches` | | `Database[]`: made from it, newest first (at most 200) |
| `POST /v1/mysql/databases/{id}/branches` | `{ name?: string /* default "<name>-branch" */, at_ms?: number /* default now */ }` | 201 as creating one: a branch has a user `app` with a password of its own, and none of its parent's users. Nothing is copied, whatever its size |
| `POST /v1/mysql/databases/{id}/restore` | `{ at_ms: number }` | `Restored`: the database is as it was then, at the same address, with today's users. Its connections close |
| `GET /v1/mysql/databases/{id}/users` | | `User[]`, by name |
| `POST /v1/mysql/databases/{id}/users` | `{ name: string, access?: "full" \| "read_only" /* default full */ }` | 201 `NewUser`: the only time its password is shown |
| `POST /v1/mysql/databases/{id}/users/{user}/password` | | `NewUser` with a new password. The old one is refused, and connections opened with it close |
| `DELETE /v1/mysql/databases/{id}/users/{user}` | | `{ "deleted": name }`; its connections close |
| `GET /v1/mysql/databases/{id}/usage?days=` | `days` 1–366, default 30 | `Usage` |
| `POST /v1/mysql/databases/{id}/query` | `Query` | `QueryAnswer` |
| `GET /v1/mysql/databases/{id}/schema?schema=` | one schema, or all | `Schema` |

**Users** are made here or in SQL (`CREATE USER`, `GRANT`, `DROP USER`…; docs/databases/mysql-users.md), and
both kinds are in the list. One made here has `full` or `read_only` access, and what GRANT and REVOKE change
of it; its name, password and end are only changed here. One made in SQL is called `name@host` in paths
(`report@%25`) and may do what it was granted; here it can get a new password and be deleted, which drops it
in the database. A name made here is 1–32 letters, digits, `-` or `_`, and not `roll`, which is what requests
over this API run as. Passwords made here are always roll's own random ones
(`rlmy_…`), and roll keeps only what is needed to check one, so a lost password is replaced, never
read.

**Whoever fills a database can be thrown out here.** A user with all of its memory or connections in use keeps others made in SQL
from running anything (error 1041) and from logging in (1040). Deleting them or giving them a new password over this API, the
dashboard or `roll mysql` works all the same, and ends their connections; `DROP USER` and `ALTER USER` do too. For the users made
here some connections and a little memory are kept, so that they can still log in for that (docs/databases/mysql-users.md, "What
differs from MySQL").

**Restoring** keeps what the database held before as a deleted database of its own, named
`<name>-before-restore`: undelete it within its days to look at it or go back.

**A database that was restored, or made as a branch of an earlier moment, is got ready in the background**: what was written shortly before
that moment is put in order once, which may take most of a minute when it was much. `restoring_ms` is set until then. Who uses it before
waits for that, and is refused after eight seconds with error 1105, "The database is being restored just now: try again", a query over HTTP with 503 after thirty. A failure is tried again, less and less often, and `restoring_failed_ms` says when the
last one was.

## Shapes

TypeScript notation; `?` marks a field that may be absent, `| null` one that is present and null.

```ts
interface Info {
  mysql_version: string;             // what a client is told: "8.4.13"
  region: string;
  tls: boolean;
  defaults: { history_days: number; schema: string /* "app" */ };
  limits: {
    max_history_days: number;        // 30
    recover_days: number;            // how long a deleted database can be undeleted: 7
    max_users: number;               // of one database
    max_answer_bytes: number;        // one query's answer over this API
    max_statement_ms: number;        // over this API, one query's statements together
    max_connections: number;         // of one database
  };
  pricing: Pricing | null;           // roll sqlite's shape. null: there are no prices yet, and nothing is charged
}

interface Connection {
  host: string;                      // "my-….mysql.<region>.<domain>", or "127.0.0.1"
  port: number;                      // 3306
  tls: boolean;
  schema: string;                    // "app"
}

interface Database {
  id: string;                        // "my-k3v9x2m7p4qa"
  name: string;
  region: string;
  connection: Connection;
  parent_id: string | null;
  parent_at_ms: number | null;
  history_days: number;
  history_ms: number | null;         // how far back it goes now, if less: its account's databases store as much with their history as its plan gives
  restoring_ms: number | null;       // since when it's been got ready, after a restore or as a branch of an earlier moment; null: it is
  restoring_failed_ms: number | null; // when that last failed: it's tried again
  protected: boolean;
  size_bytes: number;                // its data when it was last used
  created_ms: number;
  last_used_ms: number | null;       // to about a minute; null: never
  deleted_ms: number | null;
  purge_ms: number | null;
}

interface DatabaseDetail extends Database {
  restorable_from_ms: number | null; // null: its history couldn't be read just now
  shorter: { from_ms: number; history_ms: number } | null; // its history gets shorter then, to this: its account stores too much with it
  branches: number;
  users: User[];
}

interface User {
  name: string;                      // "app"; "report@10.%" for one made in SQL
  login: string;                     // what a client gives as the user: "app" where the host names the database, else "app.my-…"
  access: "full" | "read_only" | null; // null: made in SQL, it may do what it was granted
  host: string;                      // where it may connect from; "%": anywhere
  can_log_in: boolean;               // false: made in SQL without a password, or locked
  created_ms: number;
  password_ms: number;               // when its password was made
}

interface NewUser extends User {
  password: string;                  // "rlmy_…"; shown once
  url: string;                       // DATABASE_URL: "mysql://app:rlmy_…@my-….mysql.<region>.<domain>:3306/app"
}

interface Restored { database: Database; restored_to_ms: number; previous: string }

interface Usage {                    // as roll sqlite's
  id: string;
  days: number;
  queries: number;
  rows_read: number;
  rows_written: number;
  commits: number;                   // transactions that wrote
  wakes: number;                     // times it was opened from object storage
  work_ms: number;                   // working time: processor time that its clients' statements had, no waiting in it. Counted, not charged for
  storage_bytes: number;             // now: data and kept history. Not what it shares with its parent, until that is gone for good
  by_day: { day: string; queries: number; rows_read: number; rows_written: number; commits: number; wakes: number; work_ms: number }[];
  cost: { storage_usd: number; rows_read_usd: number; rows_written_usd: number; total_usd: number } | null; // null while there are no prices
  // What the account that pays for it has of roll mysql, and may have. null: nothing limits it. Its data as it is now, without history.
  account: { plan: string | null; databases: number; max_databases: number; stored_bytes: number; max_stored_bytes: number;
             // With all history and the trash. Past `max_all_bytes` nothing new is made, and past `stops_at_bytes` nothing is written.
             // `stops_from_ms`: it is past that already and may write until then, as it could store more before. Otherwise null.
             // `plan`: null where every account has the same limits, and there's no other plan.
             all_bytes: number; max_all_bytes: number; stops_at_bytes: number; stops_from_ms: number | null } | null;
}

// One statement, or several as one transaction. MySQL commits before and after a statement that
// changes the schema (CREATE, ALTER, DROP), here too.
type Query = (Statement | { statements: Statement[] /* 1–100 */ }) & {
  schema?: string;                   // the current database (USE); default "app"
  read_only?: boolean;               // the engine refuses to write
};
interface Statement { sql: string; params?: Value[] /* for its "?"s: 65,535 at most */ }

// An answer over 64 KB breaks off when nothing of it is read for 30 s, or after 30 s and 4 s for each megabyte in all.
interface QueryAnswer { results: Result[]; ms: number }
interface Result {
  columns: { name: string; type: string /* "bigint unsigned", "varchar(255)", "json" */ }[];
  rows: Value[][];
  truncated: boolean;                // there were more rows than the answer holds
  rows_read: number;
  rows_written: number;
  affected_rows: number;
  last_insert_id: string | null;
  warnings: { level: "Note" | "Warning" | "Error"; errno: number; message: string }[];
}

interface SqlError {
  error: string;                     // MySQL's own message: "Duplicate entry 'a@b.c' for key 'users.email'"
  code: "sql";
  errno: number;                     // 1062
  sqlstate: string;                  // "23000"
  statement: number;                 // which of the statements, from 0
}

interface Schema {
  schemas: string[];                 // every one the database holds, MySQL's own left out
  tables: {
    schema: string;
    name: string;
    kind: "table" | "view";
    sql: string;                     // SHOW CREATE
    comment: string;
    columns: { name: string; type: string; nullable: boolean; default: string | null; extra: string /* "auto_increment" */; key: "PRI" | "UNI" | "MUL" | ""; comment: string }[];
    indexes: { name: string; unique: boolean; type: string /* "BTREE", "FULLTEXT" */; columns: (string | null)[] /* null: an expression */ }[];
    foreign_keys: { name: string; columns: string[]; schema: string; table: string; references: string[]; on_update: string; on_delete: string }[];
  }[];
  truncated: boolean;                // more than 1,000 tables, or 8 MB of CREATE statements (then `sql` is "" for the rest)
}
```

## SQL values

| MySQL | JSON |
| --- | --- |
| NULL | `null` |
| integers up to 2^53, FLOAT, DOUBLE | a number |
| a larger integer | `{ "integer": "18446744073709551615" }` |
| DECIMAL | a string, every digit kept: `"19.90"` |
| CHAR, VARCHAR, TEXT, ENUM, SET | a string |
| DATE, TIME, DATETIME, TIMESTAMP | a string as MySQL writes it: `"2026-12-26 09:30:00.000000"` |
| JSON | a string holding the JSON |
| BINARY, VARBINARY, BLOB, BIT, GEOMETRY | `{ "blob": "<base64>" }` |

`true` and `false` are taken as 1 and 0.

## Connecting

Any MySQL client or driver, over TLS:

```sh
DATABASE_URL=mysql://app:rlmy_…@my-k3v9x2m7p4qa.mysql.us-east-1.roll.sh:3306/app
mysql -h my-k3v9x2m7p4qa.mysql.us-east-1.roll.sh -u app -p --ssl-mode=VERIFY_IDENTITY app
```

The host names the database through TLS's server name. A client that sends none gives the user as
`app.my-k3v9x2m7p4qa`; that works everywhere, and is the only way on one node without the edge
(`login` in `User` and `url` already have the right one).

An idle connection stays open and costs nothing: the database sleeps under it, and the next query
wakes it.

`SHOW PROCESSLIST` and `KILL` know the database's connections on the server it is on now. When a
database moves to another server, its idle connections stay where they are until they send something,
and then follow it. Until then they aren't in the list, and `KILL` with such an id says
`Unknown thread id` (1094) and why.

What limits a connection:

- A connection that sends nothing for `wait_timeout` closes: 8 hours unless set. One that holds
  something meanwhile (a transaction, `LOCK TABLES`, `GET_LOCK`) closes after a day at most, however
  much more that is set to.
- A client that falls silent in the middle of a packet is let go after `net_read_timeout`: 30 seconds unless set.
  One that goes on sending, however slowly, has two minutes (`net_read_timeout` if that is more), and a second more
  for every 16 KB.
- When a client closes its connection, or only its sending half, the statement it runs usually ends within a second and is
  rolled back.
- A client that vanished without closing its connection is noticed within about two and a half minutes, and its locks and its
  transaction go with it: also when an answer was on its way to it. One that vanished in the middle of a long answer
  may take a few minutes, or `net_write_timeout` if that is less. A client that is there and reads slowly has all of
  `net_write_timeout`.
- The connections of a database share up to 192 MB (less on small servers and small plans, never under 32 MB)
  for what they keep between and
  during statements: a statement's text and all that is made of it, user variables, prepared statements,
  parameters sent ahead, changes that aren't committed, names of locks. All databases of an account share
  a part of the server too. What doesn't fit is refused with error 1041, and the connection goes on.
  **A statement whose own text finds no room is the exception:** if it's longer than 64 KB and still finds none after 10 seconds, its
  connection ends. Its client may read error 1041 or only that the connection was lost, as it was still sending. The
  statement hasn't run: connect and send it again, in smaller parts if it can be split.
  Parameters sent ahead (`COM_STMT_SEND_LONG_DATA`) don't wait for others to finish: when memory is short, the
  execute answers 1041. Send them again and execute again. An
  `INSERT` of very many rows takes much more than its text: send a few megabytes at a time, as
  `mysqldump` does.
- When a database moves to another server while a statement runs, the statement may end with error 1053 and
  the connection closes. Connect again. A change that wasn't acknowledged may be stored or not.

## Who may do what

The actions are roll-access's (docs/permissions.md). A member of a database's project
(docs/members.md) may do what Redis's table there says for the same action.

| Action | Routes |
| --- | --- |
| `read` | the lists, one database, its branches, users, usage and schema; `query` with `read_only: true` |
| `write` | create, branch, change, undelete; any other `query` |
| `delete` | delete, restore; a `query` that says `DROP`, `TRUNCATE`, `PREPARE`, `EXECUTE` or `CALL`, or has a comment MySQL runs (`/*!`): with `write`, as it may write too |
| `admin`, beside the query's own | users and privileges in SQL (`CREATE USER`, `ALTER USER`, `GRANT`…): the engine refuses them (1227) in a `query` of a caller without it, also inside a stored program |
| `reveal` | make a user (one with full access needs `write` too). Creating a database or a branch answers its user's password only to a caller who may `reveal` too: for another, `user.password` is `"[redacted]"`, and so is the password in `user.url` |
| `admin` | delete for good; a new password for a user, delete a user; `protected` |

**`reveal` and `write` together are full rights inside a database.** Whoever has both can make a user with full access and log in
as them, and in SQL that user drops tables and makes other users, which the API asks `delete` and `admin` for. A developer has
both on a database that isn't protected (docs/members.md). To keep somebody to less, give them a user with `read_only` access, or
`write` without `reveal`.
