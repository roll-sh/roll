# FAQ: refusals

Each refusal below is quoted as roll sends it; `<…>` stands for the part that changes. An HTTP
refusal is JSON with `error` (the text) and `code`. The CLI prints the text. An agent gets both in
its tool result. Find the `code`, then the fix.

A refusal from the gate often says more than its text:

- `needs`: the product, action and resource it needed.
- `widen`: the token's own page with that one rule proposed. Open it and choose **Allow**,
  **Ask me each time** or **Not now**. Nothing widens until a person chooses.
- `request`: what the token itself may ask for, for a while (`roll token request`).

Rules: [permissions.md, "When a token is refused"](../permissions.md#when-a-token-is-refused).

## No credential, or the wrong one

### `unauthorized`

> this API needs a token: Authorization: Bearer <ROLL_ADMIN_TOKEN>

The request had no credential. Run `roll login`, or set `ROLL_TOKEN` to a token. Check what the CLI
sends with `roll token whoami`.

### `invalid_token`

| Text | Fix |
| --- | --- |
| the token isn't valid: it was revoked, expired, or never existed | Make a new token, or `roll login` again. `roll token show tok_…` says when it was revoked or expired (an admin who cut you off says why there: [Cutting a person off](../permissions.md#cutting-a-person-off)). |
| this token is for roll's MCP server (/v1/mcp) only: call the API with a token made for it | A client's OAuth token works on `/v1/mcp` only. Use a scoped token (`roll token create`) for the API. |
| roll's policy doesn't let this client connect: an admin lists the clients that may (Connections, Rules for your team, Apps that may connect) | An admin adds the client under **Rules for your team**, "Apps that may connect". |

An MCP client that gets `invalid_token` signs in again by itself.

### `client_changed`

> this connection is held: its client changed since its person consented (<what changed>). They approve it to keep it, or deny it to revoke it, at <url>

The client's name, address or key changed after you allowed it. Open the link and approve or deny.
Rules: [permissions.md, "When a client changes"](../permissions.md#when-a-client-changes).

### `suspended`

> this token is suspended: it's refused until someone resumes it (its page, or roll token resume)

Someone stopped it, or it missed an access review. `roll token resume tok_…` (an admin, its owner or
its sponsor), or **Resume** on its page. Rules:
[permissions.md, "Suspending a grant"](../permissions.md#suspending-a-grant).

### `not_yet_valid`

> this token works from <time>

It was made with `--starts`. Wait, or `roll token edit` it.

### `pending_approval`

> this token waits for an admin's approval

A person's token past the policy's `approve_people` waits for an admin: `roll token approve tok_…`,
or the token's row on **Connections**. Rules:
[permissions.md, "Users' own tokens"](../permissions.md#users-own-tokens).

### `rotated_secret`

> this secret was rotated: it works until its grace ends, but can't manage tokens (use the new one)

Switch to the secret `roll token rotate` printed.

### `ip_not_allowed`

> this token can't be used from <address>

The token has an address list. `roll token edit tok_… --ip <cidr>` (`--ip none` clears it).

### `invalid_dpop_proof`

The token is bound to a key and the request didn't prove it holds the key (for example `send one
DPoP header`). Use the client that holds the key; a copy of the token alone opens nothing. Rules:
[permissions.md, "DPoP: tokens bound to a key"](../permissions.md#dpop-tokens-bound-to-a-key).

## Not allowed

### `forbidden`

| Text | Fix |
| --- | --- |
| this token can't <action> <product> <resource> | Open the `widen` link, or `roll token edit`, or ask for it a while: `roll token request`. |
| this token can't <action> <what>, but it may read there: send it read-only (<how>) | Send it as a read, for example `roll db sql --read-only`. Don't widen the token. |
| … with these arguments (<what missed>) | The rule reaches the tool only within a constraint set; the call's arguments are outside it. |
| your role in project <project> can't <action> <what> there | Ask for more for a while: `roll access request -p <project> --role <role> --for 1h --reason "…"`. The CLI prints this line for you. |
| your roles can't <action> <what> | An admin of the project changes your role (`roll projects members set-role`). |
| roll's policy asks a person first when an agent does this, and <route> never asks: refused | The policy's `agents_ask` covers this call and this route can't wait for a person. Do it yourself, outside the agent. |
| refused after its approval, as the gate decides it now: <why> | It was approved, but the token changed while it waited. Ask again. |

Rules: [permissions.md, "Evaluation"](../permissions.md#evaluation) and
["Time-boxed elevation for people"](../permissions.md#time-boxed-elevation-for-people).

### `operator_only`

| Text | Fix |
| --- | --- |
| your account can use roll code, agents, projects, secrets, previews and search; this API is for roll's admins for now | Ask an admin. |
| a user's token reaches what their account does: roll code, agents, their projects (with their secrets, previews, databases and services) and their search clusters | A person's token never reaches more than they do. Ask an admin. |
| <METHOD> <route> is the operator's: no token can call it | Only the operator token. |

Rules: [permissions.md, "People's sessions"](../permissions.md#peoples-sessions).

### `policy_never`

> roll's policy refuses this for everyone, whatever their token or role allows (guardrail never[<n>], <entry>)<: reason>

A guardrail. Only the operator token passes. To change it, an admin edits the policy's `never` list
and checks first with `roll access simulate --policy`. Rules:
[permissions.md, "Guardrails"](../permissions.md#guardrails).

### `flow_guard`

> refused by roll's flow guard: this token read outside text (<…>) and private data (<…>) in the last hour; this call sends data out (<…>). roll's policy refuses such calls (flow_guard: refuse)

An agent that read text from outside roll and private data tried to send data out. A product's
data counts as both (`postgres_query, data from the user's systems`): anyone may have written a
row. The same reason comes with an approval when the policy asks (the default) rather than
refuses. Start a new
agent session, or have a person do it. Rules: [mcp.md, "Flow guard"](../mcp.md#flow-guard).

> refused by roll's flow guard: this token read outside text (<…>) in the last hour, and this call needs delete (<…>), one of the policy's flow_guard_acts. roll's policy refuses such calls (flow_guard: refuse)

An agent that read text from outside roll tried a delete (or another action the policy's
`flow_guard_acts` lists), which outside text could have told it to do. Same remedies.

### `needs_session`

> <what> needs your signed-in session

Some things only a person signed in does, never a token. Open the `url` in the answer in your
browser. Through MCP, the text ends with that page and "Tell the user; it's theirs to do there".

### `over_quota`

> this token is <over its quota>

The rule's quota is spent for now. Wait for the window to end, or change the rule. Rules:
[permissions.md, "Quotas"](../permissions.md#quotas).

### `rate_limited` (429)

> this token may make <n> requests a minute: try again in <s> s

Wait `Retry-After` seconds, or `roll token edit tok_… --rate <n>`. Rules:
[permissions.md, "Rate limits"](../permissions.md#rate-limits).

### `not_pinned` (404)

> no such tool is pinned for this upstream: an operator reviews its tools first (POST /v1/mcp/upstreams/{id}/review)

`roll mcp upstream review <upstream>` ([The gateway](gateway.md)).

### `unfilterable`, `too_large`

> this answer can't be checked for this token

> the answer was too large to check

roll couldn't check the answer for what this token may see, so it didn't pass it on. Ask for less
(a page, a filter), or use a token that may see all of it.

## Making or changing a token

The token policy holds every token made or changed from when it's set ([permissions.md, "Managing
grants"](../permissions.md#managing-grants) and ["Caps per person"](../permissions.md#caps-per-person)).

### `conflict` (409)

> roll's policy: a person holds at most <n> live tokens and connections, and you have <m>: revoke ones you don't use first (on the Connections page, or with roll token revoke <id>)

Your tokens and connections are at the policy's `max_tokens_per_person`. Revoke ones you don't use:
the checkup names the least recently used (`roll token checkup`). Without that setting, roll's own
cap says:

> a person has at most 100 live tokens and connections: revoke some first

### `bad_request` (400)

> roll's policy: a token makes at most <n> requests a minute; set rate_per_minute to <n> or less

The policy's `max_rate_per_minute`. Give the token a rate: `roll token create … --rate <n>`, or
`roll token edit tok_… --rate <n>` before you change or rotate an older one.

> roll's policy: a token lives at most <n> days; set expires_at

> roll's policy: every token expires; set expires_at

The policy's `max_days` or `require_expiry`. Give the token an expiry (`--expires 30d`).

## Approvals

### `approval_pending`

> waiting for a person to approve this request: <url>. Send it again with X-Roll-Approval: <apr_…> to wait more, or run it once approved

Not an error: a person decides. Approve it at the link, on **Connections**, or `roll mcp approve
apr_…`. The CLI waits and sends it again by itself. Over MCP, the tool answers
`{"status": "approval_pending", …}` and the agent calls it again. See [Approvals](approvals.md).

### `denied`

> a person denied this request<: reason>

Read the reason. Change what you asked, then ask again.

### `approval_used`, `approval_expired`, `approval_mismatch`

> <apr_…> was already used

> the approval is <state>: send the request again to ask again

> <apr_…> was asked for another request

> <apr_…> was asked for <tool> with other arguments: make that same call again, or ask for a new approval

An approval runs exactly one request, once. Send the request again; it asks again. A flow guard's
approval is bound to an MCP call, its tool and arguments: make the very same call, or send this one
without the approval to ask for a new one.

### `would_ask`

> this would ask a person, and roll's own work for a connection never does

Work roll does for a connection by itself (an event delivery, for example) never waits for a
person. Allow the action on the token, or do it yourself.

## Signed in, but refused

| `code` | Text | Fix |
| --- | --- | --- |
| `csrf` | this request needs the X-Roll-CSRF header from GET /v1/accounts/session | A script using a session cookie: send the header. The dashboard does. |
| `network` | your company lets roll be used only from its own networks, and this one isn't on its list | Use your company's network. |
| `second_factor_required` | your company requires a second factor: set up an authenticator app or a passkey on your account page first | Set one up on your account page. |
| `passkey_required` | your company requires a passkey: add one on your account page and confirm it's you with it (or sign in with it) | Add a passkey on your account page. |
| `person_gone` | this person can't sign in to roll any more | The account was disabled. Ask an admin. |
| `unavailable` (503) | sessions are unavailable; try again | Try again. |

## A local rolld without ROLL_ADMIN_TOKEN

| Answer | Fix |
| --- | --- |
| 421: this rolld runs without ROLL_ADMIN_TOKEN, so it answers only requests to localhost, 127.0.0.1, [::1] or a name under .localhost. … | Open it on `localhost`, or set `ROLL_DASHBOARD_ORIGIN` to the URL you open it at, or set `ROLL_ADMIN_TOKEN`. |
| 403 `cross_origin`: this rolld runs without ROLL_ADMIN_TOKEN, so it answers only local pages | The same. |

## In an MCP client

These come back as a tool result with `isError`, not an HTTP error.

| Text | Fix |
| --- | --- |
| <tool> isn't read-only, and this connection is (?readonly=1): connect without it to change things | Connect without `--readonly` ([Read-only](../mcp.md#read-only)). |
| <tool> isn't read-only, and roll's policy holds every agent connection to reading (mcp_read_only): tell the user | The operator turned on `mcp_read_only` ([Read-only](../mcp.md#read-only)). Do it yourself, or ask the operator. |
| not allowed: … is a person's own act: this token has no person behind it. Tell the user; … | `not_a_person`: the token was made by the operator, and a comment, reaction, star, follow or release watch is a person's. Do it yourself, or connect with your own token. |
| not allowed: refused by roll's flow guard: … The hold ends an hour after the read (<time>) | On `/v1/code/mcp`: the agent read outside text and private data, then tried to send data out. Do it yourself, wait until that time, or connect the agent through `/v1/mcp` with a scoped token, where you can approve it ([Flow guard](../mcp.md#flow-guard)). |
| refused by roll's flow guard: … it lasts as long as this conversation, until they press Start fresh in the chat | A roll bot read outside text in this chat, and what it tried would act on it. Do it yourself, or press Start fresh in the chat and ask again ([Flow guard](../code/mcp.md#flow-guard)). |
| <tool> answers stored data (rows, values, objects, logs), and this connection is metadata only (?metadata=1): … | Connect without `?metadata=1` ([Metadata only](../mcp.md#metadata-only)). |
| <tool> isn't on this connection (it picks its tools with tools= or drops some with exclude_tools=): connect with it listed | Connect with that product in `--toolsets`, or without toolsets ([Toolsets](../mcp.md#toolsets)). |
| <tool> changes things: run it with roll_run | Search mode: the agent called `roll_run_read` for a tool that changes things. It calls `roll_run` instead. |
| <tool> deletes, deploys, reveals a secret or changes access or settings: run it with roll_run_destructive | Search mode: the agent called `roll_run_read` or `roll_run` for a destructive, deploy, reveal or admin tool. It calls `roll_run_destructive` instead, which your client can ask you about by name. |
| unknown tool "<name>" | The tool doesn't exist or this connection can't see it. In search mode, `roll_find_tools` finds it. |
| <argument> must be a string (got a number: 1) | The agent sent a value of the wrong type; it calls again with the type the tool's schema says. |
| not found: … Find it by name with roll_find (query: "<id>") | The id doesn't exist or this token can't see it: `roll_find` finds a resource by name, part of its id or a pasted dashboard link. |
| an upstream MCP server asks the person to open a page before this tool can go on: open it, then call the tool again | Open the page the client shows. |
| at most <n> subscriptions open at once per token on this node: close one first | Close an event subscription. |

A refused call also carries a `_meta` envelope saying whether a person can approve it
([mcp.md, "Protocol"](../mcp.md#protocol)).

## In the CLI

| Text | Fix |
| --- | --- |
| no credential for <api>: run `roll login`, or set ROLL_TOKEN | `roll login`, or set `ROLL_TOKEN`. |
| your roll login for <api> ended (<why>): run `roll login` | `roll login` again. |
| you're signed in to <n> rolls (<urls>): set ROLL_API_URL to the one this command is for, or run `roll login <url>` to make it the one commands use | Pick one: `ROLL_API_URL=…`, or `roll login <url>`. |
| <api> says it's <issuer>: sign in to that address (ROLL_API_URL=<issuer>) | Point the CLI at the address the server names. |
| <api>'s <what> endpoint is elsewhere (<url>): not signing in | The server sent the CLI to another origin. Check `ROLL_API_URL`. |
| <base> is plain http:// to another machine: roll's token would cross the network in the clear. Use https://, or --insecure-http (ROLL_INSECURE_HTTP=1) on a network you trust | Use `https://`. |
| no one entered the code in time: run `roll login` again | Run `roll login` again and enter the code within ten minutes. |
| no answer from the browser in 10 minutes: run `roll login` again | Run `roll login` again, or `roll login --no-browser`. |
| not signed in: it was refused | You chose **Deny** on the consent screen, or an admin refused the login. |
| no one approved <apr_…> in its 10 minutes (<url>): run this again, and approve the new request on roll (or `roll mcp approvals`) | Run the command again, then approve. |
| roll token narrow narrows the token you use (ROLL_TOKEN, or `roll login`); the operator's token isn't one: make a token with `roll token create` | Run it with a token, not the operator's. |

Rules for the CLI's sign-in: [permissions.md, "Signing the CLI in"](../permissions.md#signing-the-cli-in).
