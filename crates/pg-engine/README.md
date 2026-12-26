# pg-engine

A database engine in Rust that speaks PostgreSQL's wire protocol and SQL and aims to behave as PostgreSQL 18.6 does, on a log-structured store.

**It is not ready for production, and no roll product uses it yet.** roll Postgres runs PostgreSQL itself. Known to be open:

- permission checks that PostgreSQL makes and the engine doesn't yet, so don't let roles you don't trust share a server;
- cases in which an index can be damaged or miss rows.

Don't keep data in it that you can't lose.

[DESIGN.md](DESIGN.md) describes how it works, [HANDOFF.md](HANDOFF.md) what was done and what is open, and [BENCH.md](BENCH.md) the measurements. Its notices are in [THIRD_PARTY_NOTICES.md](https://github.com/roll-sh/roll/blob/main/THIRD_PARTY_NOTICES.md).
