# pg-engine

A database engine in Rust that speaks PostgreSQL's wire protocol and SQL and aims to behave as PostgreSQL 18.6 does, on a log-structured store.

**It is not ready for production.** roll Postgres runs PostgreSQL itself, and this engine only where a deployment asks for it (`ROLL_PG_ENGINE`). Known to be open:

- permission checks that PostgreSQL makes and the engine doesn't yet, so don't let roles you don't trust share a server;
- cases in which an index can be damaged or miss rows.

Left out here until it is written anew, since its origin doesn't fit this repository's licence: the genetic search for joins of 12 and more relations. They are planned by the full search, which can take long; a cancel or `statement_timeout` ends it. The golden `a361_join_search` is skipped for that reason.

Don't keep data in it that you can't lose.

[DESIGN.md](DESIGN.md) describes how it works and [HANDOFF.md](HANDOFF.md) what was done and what is open. The log of measurements (BENCH.md) stays on the engine's branch. Its notices are in [THIRD_PARTY_NOTICES.md](https://github.com/roll-sh/roll/blob/main/THIRD_PARTY_NOTICES.md).

## A data directory of an older build

- A newer build upgrades each database at its first login, before anybody gets in. The log says what it rebuilds and what it left
  as it was, and why. There is no way back to the older build after that: keep a copy, or a dump, until you are sure.
- `tools/damaged-tables.sql`, run in each database, names what older builds let in and PostgreSQL wouldn't, with the way to mend it.
- Before you drop an extension or rely on a dump, run `tools/extension-members.sql` in each database, as a superuser. Older builds could
  record an object of yours as an extension's: it then goes with `DROP EXTENSION`, and `pg_dump` leaves it out, a table's rows too. The
  script only reads, names such objects and gives the statement that lets each one go. Make a new dump afterwards.
- A dump that stops at `ADD CONSTRAINT` with `data type point has no default operator class for access method "btree"`: older builds took a
  PRIMARY KEY or UNIQUE on such a type (point, box, xml and others), PostgreSQL and newer builds don't. The table goes on working where it
  is and its rows load, but the constraint has to be replaced: `EXCLUDE USING gist (col WITH ~=)` for a point, box, circle or polygon,
  else a unique index on `(col::text)`.

## Limits

- A unique index by a btree operator class of your own (`CREATE OPERATOR CLASS .. USING btree` with your own comparison function) reads the
  whole table for each row written, unless the index's first column has one of PostgreSQL's classes. It suits small tables only.
