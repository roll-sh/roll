# pg-engine

A database engine in Rust that speaks PostgreSQL's wire protocol and SQL and aims to behave as PostgreSQL 18.6 does, on a log-structured store.

**It is not ready for production, and no roll product uses it yet.** roll Postgres runs PostgreSQL itself. Known to be open:

- permission checks that PostgreSQL makes and the engine doesn't yet, so don't let roles you don't trust share a server;
- cases in which an index can be damaged or miss rows.

Don't keep data in it that you can't lose.

## On main

It is developed on the branch `docs/postgres-architecture-strategy` and comes to `main` from time to time. The copy on main leaves out two parts, because of the licences PostgreSQL's own code for them comes under, until they are written anew:

- the genetic query optimizer (`geqo`): joins of 12 and more relations are planned by the exhaustive search, which can take long. `statement_timeout` and a cancel end it;
- direct conversions between `BIG5` and `EUC_TW` or `MULE_INTERNAL`: they fail with 0A000. `BIG5` to and from `UTF8` works.

The golden tests `a361_join_search` and `encoding_convert` need them and are skipped there.

[DESIGN.md](DESIGN.md) describes how it works, [HANDOFF.md](HANDOFF.md) what was done and what is open, and [BENCH.md](BENCH.md) the measurements. Its notices are in [THIRD_PARTY_NOTICES.md](https://github.com/roll-sh/roll/blob/main/THIRD_PARTY_NOTICES.md).
