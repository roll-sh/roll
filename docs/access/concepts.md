# Concepts

One name for each thing, as [permissions.md](../permissions.md) uses them. When a page says
"token", it means this page's token, and nothing else.

## Who acts

| Name | What it is | Where it comes from |
| --- | --- | --- |
| **operator token** | `ROLL_ADMIN_TOKEN`: everything. The person who runs roll. | rolld's environment |
| **session** | A signed-in person in the dashboard. Their project roles decide what it reaches. | signing in at `/signin` |
| **grant** | One row of rules, an expiry, an address list and a name. Every token and connection is one. | the builder, `roll token create`, the consent screen |
| **token** | A grant's secret, `rlt_…`. Shown once. Sent as `Authorization: Bearer`. | `roll token create`, **Connections** → **Make a key** |
| **connection** | An OAuth client's grant: its secrets are a one-hour access token (`rlo_…`) and a refresh token (`rlf_…`) that rotate. | a client signing in through the consent screen, or `roll login` |
| **machine client** | Automation with no person (CI, a scheduled agent) that trades its key or secret for an hour's token. | `roll token client create` |
| **workload** | A CI job that signs in with its own OIDC token, for minutes. | an identity's login |

Revoking a grant ends every secret it has at once, on every node.
Rules: [permissions.md, "Principals"](../permissions.md#principals) and
["The grant"](../permissions.md#the-grant).

A person's own token never reaches more than their session does now: remove them from a project and
their tokens stop there. Rules: [permissions.md, "Users' own tokens"](../permissions.md#users-own-tokens).

## What a rule says

A grant holds **rules**. A rule is **product × resources × actions**:

- **Product**: `workspace`, `postgres`, `redis`, `storage`, `streams`, `nosql`, `queues`, `tasks`,
  `code`, `agents`, `secrets`, `apps`, `previews`, `search`, `observability`, `access`, `mcp`, or
  every product.
- **Resources**: every resource of the product (`*`), the resources of a workspace project, or one
  resource by its product's id. It can be narrowed to environments, secrets' folders and keys, and
  hours of the day.
- **Actions**: `read`, `write`, `delete`, `reveal` (see a credential or a secret value), `deploy`
  (change production), `admin` (manage access and settings), `scan`. No action includes another:
  `write` doesn't include `read`.

Each action in a rule has an **effect**:

- **allow**: it runs.
- **ask**: it waits for a person to approve it ([Approvals](approvals.md)).

Anything no rule names is refused. A token made with `--ask-otherwise` asks instead.

Rules: [permissions.md, "Actions"](../permissions.md#actions),
["Resources"](../permissions.md#resources) and
["Ask for anything else"](../permissions.md#ask-for-anything-else).

## never: the policy's guardrails

A rule only allows or asks. To say "nobody does this", the operator adds an entry to the policy's
**never** list. It refuses everyone but the operator token, whatever their rules or role allow.
Rules: [permissions.md, "Guardrails"](../permissions.md#guardrails).

## Presets

A **preset** is a ready set of rules that the builder and the consent screen start from:
`read-only`, `agent` (the consent screen's default: reads and writes, asks before `delete`, `reveal`
and `deploy`), `project`, `development`, `previews`, `full`, and `developer` (`roll login` only).
`roll token presets` lists them. Rules: [permissions.md, "Presets"](../permissions.md#presets).

## One gate

Every request to roll, from the API, the CLI or MCP, goes through one gate that decides it from
the grant's rules. No surface can do more than another. Every decision goes in the
[audit log](audit.md). Rules: [permissions.md, "Evaluation"](../permissions.md#evaluation).

## Sessions and tokens

| | Session | Token or connection |
| --- | --- | --- |
| Who | a signed-in person | an agent, a CI job, a script, an MCP client |
| What decides | the person's project roles | the grant's rules (and, for a person's own token, their session too) |
| How it's sent | a cookie, with `X-Roll-CSRF` on writes | `Authorization: Bearer` (or `DPoP`) |
| More for a while | time-boxed elevation (`roll access request`) | an approval, or an access request (`roll token request`) |

Some things only a session does, such as accepting an invite or connecting to a gateway upstream.
A token gets `needs_session` there ([FAQ](faq.md#needs_session)). Rules:
[permissions.md, "People's sessions"](../permissions.md#peoples-sessions) and
["Time-boxed elevation for people"](../permissions.md#time-boxed-elevation-for-people).
