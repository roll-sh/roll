# Reach and what-if

Two questions before you change access: who can do this now, and what would my change do.

## Who can do something

```sh
roll access who-can postgres prj_… delete
roll access who-can secrets prj_… reveal --environment production
roll access who-can mcp mcpu_… write --index create_issue
```

It lists every token, connection, machine client, enterprise app, workload and person whose rules
reach that action on that resource, with `allow` or `ask` and the rule or project role that gives
it. `resource` is the product's own id (`owner/repo` for code). An admin sees everyone; anyone else
sees only their own. In the dashboard: the **Who can…** panel under **Connections** →
**Rules for your team** (the operator's). Rules:
[permissions.md, "Who can do X"](../permissions.md#who-can-do-x).

## Which rule decided a request

Each audit row names the rule that allowed or asked it. Read it with `roll access audit`
([The audit log](audit.md)). Rules: [permissions.md, "Audit"](../permissions.md#audit), "Which rule decided".

## What a change would do

`roll access simulate` replays the last days' requests against a change and lists each request
whose decision would differ. It changes nothing.

A token's new rules (a JSON file holding a list of rules, shaped as the `rules` that
`roll --json token show tok_…` prints):

```sh
roll access simulate --token tok_… --rules rules.json --days 14
```

A policy change (any of `never`, `agents_ask`, `flow_guard` and `unusual`):

```sh
roll access simulate --policy policy.json
roll access simulate --policy policy.json --replace
```

A policy file's lists are added to the policy's; with `--replace` they replace them, which is how
you check a removal. In the dashboard: a token's editor has a **What would change** panel, and
every policy save shows **Save this policy change?** with what it would change first. Rules:
[permissions.md, "What would change"](../permissions.md#what-would-change).

## Assertions in CI

Write what tokens may and may not do as tests, and run them on every change:

```sh
roll token test access-tests.yaml
```

Any test whose decision differs exits 1. Rules:
[permissions.md, "Testing access as code"](../permissions.md#testing-access-as-code).

## Narrow what's too wide

| Step | Command |
| --- | --- |
| Tokens that need attention | `roll token checkup` |
| A token's rules narrowed to what it used | `roll token tighten tok_…` |
| Nobody, ever (a guardrail) | the policy's `never`, under **Rules for your team** ([Guardrails](../permissions.md#guardrails)) |
