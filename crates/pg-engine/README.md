# pg-engine

A database engine in Rust that speaks PostgreSQL's wire protocol and SQL and aims to behave as PostgreSQL 18.6 does, on a log-structured store.

**It is not ready for production, and no roll product uses it yet.** roll Postgres runs PostgreSQL itself. Known to be open:

- permission checks that PostgreSQL makes and the engine doesn't yet, so don't let roles you don't trust share a server;
- cases in which an index can be damaged or miss rows.

Left out here until it is written anew, since its origin doesn't fit this repository's licence: the genetic search for joins of 12 and more relations. They are planned by the full search, which can take long; a cancel or `statement_timeout` ends it. The golden `a361_join_search` is skipped for that reason.

Don't keep data in it that you can't lose.

[DESIGN.md](DESIGN.md) describes how it works and [HANDOFF.md](HANDOFF.md) what was done and what is open. The log of measurements (BENCH.md) stays on the engine's branch. Its notices are in [THIRD_PARTY_NOTICES.md](https://github.com/roll-sh/roll/blob/main/THIRD_PARTY_NOTICES.md).
