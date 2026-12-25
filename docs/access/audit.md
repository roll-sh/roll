# The audit log

Every request made with a token, every MCP tool call, and every change to access goes in one log,
with the decision (allow, ask or deny) and the rule that decided it. Rules:
[permissions.md, "Audit"](../permissions.md#audit).

In the dashboard: **Connections** → **Everything they did**.

## Read it

```sh
roll access audit
roll access audit --token tok_… --since 2026-12-01
roll access audit --connection conn_…
roll access audit --decision deny --product postgres
roll access audit --resource prj_… --action delete
```

Filters: `--token`, `--connection` (one agent session's calls), `--user`, `--source` (`mcp`,
`api`, `session`, `product`, `access`, `accounts` or `gateway`), `--product`, `--decision`,
`--resource`, `--action`, `--since`, `--before`, `--limit` (50 by default).

## Export it

```sh
roll access audit --format csv --since 2026-11-01 > audit.csv
roll access audit --format jsonl > audit.jsonl
```

## Check nobody edited it

roll chains each row to the one before it and signs digests of the chain. Check them:

```sh
roll access audit verify
```

To check an export on another machine, with keys you saved away from roll:

```sh
roll --json access audit digests > keys.json
roll access audit verify --save audit.jsonl
roll access audit verify --file audit.jsonl --jwks keys.json
```

Rules: [permissions.md, "Tamper evidence"](../permissions.md#tamper-evidence).

## Stream it to a SIEM

```sh
roll access sinks add https://siem.example.com/roll
roll access sinks add --otlp https://collector.example.com/v1/logs --header Authorization
roll access sinks
```

The first prints a signing secret, once. With `--otlp`, a bare `--header NAME` reads its value from
stdin. `roll access sinks` lists the sinks and how their last batches went; `retry`, `skip` and
`rm` act on one. In the dashboard: **Everything they did** → **Send the log to your own
tool**. Rules:
[permissions.md, "Audit sinks"](../permissions.md#audit-sinks).

## The old names

`roll mcp audit` and `roll mcp sinks` still work, with the same flags.
