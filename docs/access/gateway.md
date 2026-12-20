# The gateway

roll's MCP server can sit in front of your other MCP servers (GitHub, Linear, your own). An agent
then holds one connection, and roll's tokens, approvals, rate limits and audit log apply to the
other servers' tools too. Each server behind roll is an **upstream**. Its tools are listed as
`<upstream>__<tool>`, such as `linear__create_issue`. Rules: [mcp.md, "Gateway"](../mcp.md#gateway).

In the dashboard: **MCP & access** → **Connect & tokens** → **MCP servers**.

## 1. Register it

A server roll knows (`github`, `linear`, `sentry`, `atlassian`, `notion`, `stripe`, `cloudflare`,
`supabase`):

```sh
roll mcp upstream add --from linear
```

Any server, with one credential shared by every caller:

```sh
roll mcp upstream add tracker https://mcp.example.com/mcp --credential-stdin < key.txt
```

Any server, where each person signs in with their own account:

```sh
roll mcp upstream add tracker https://mcp.example.com/mcp --auth oauth
```

Add `--project prj_…` to put it in a workspace project: its members reach it as their roles there
allow. In the dashboard: **MCP servers** → **Add a server**. Rules:
[mcp.md, "Upstreams"](../mcp.md#upstreams), ["Known servers"](../mcp.md#known-servers) and
["In a project"](../mcp.md#in-a-project).

## 2. Review its tools

No tool is offered to an agent until you pin it. Read what it lists, then pin:

```sh
roll mcp upstream show linear
roll mcp upstream review linear
```

`review` shows what it would pin and asks first. `--tool NAME` (repeat it) pins only those tools. A
tool whose definition has findings (hidden instructions, for example) is pinned only with
`--acknowledge NAME`. Rules: [mcp.md, "Pinned definitions"](../mcp.md#pinned-definitions) and
["Scanned before pinning"](../mcp.md#scanned-before-pinning).

## 3. Sign in to it (oauth upstreams)

Each person connects their own account, signed in to roll:

```sh
roll mcp upstream connect linear
```

It prints the page to open in your browser. A token can't start this. Rules:
[mcp.md, "A person's own sign-in"](../mcp.md#a-persons-own-sign-in).

### Your own, with no registering

A person connects their own Linear (or any server that takes their own sign-in) from their own
bot's card in chat, or the dashboard: `POST /v1/mcp/me/connections {"service": "linear"}` in their
session. With no upstream for it here, roll makes one for them alone, pinned as they sign in; only
they and their own bots, acting as them, use it. Rules:
[mcp.md, "A person's own connections"](../mcp.md#a-persons-own-connections).

## 4. Let a token use it

The product is `mcp` and the resource is the upstream's id (`mcpu_…`). A tool call is the action
the tool was pinned with (`read`, `write` or `delete`).

```sh
roll token create triage --product mcp --resource mcpu_… --allow read,write --ask delete
```

A rule can also name some of an upstream's tools. Check who reaches a tool with
`roll access who-can mcp mcpu_… write --index create_issue`. Rules:
[mcp.md, "What a rule can name"](../mcp.md#what-a-rule-can-name) and
[permissions.md, "An MCP upstream's tools"](../permissions.md#an-mcp-upstreams-tools).

## Tune it

| Step | Command | Rules |
| --- | --- | --- |
| Rename, describe, hide a tool, or decide it as a stricter action | `roll mcp upstream curate …` | [Curating](../mcp.md#curating) |
| Calls a minute | `roll mcp upstream limits …` | [Limits and health](../mcp.md#limits-and-health) |
| Ask your own endpoint before each call | `roll mcp upstream hook linear --url https://…` | [Hooks](../mcp.md#hooks) |
| Mask cards, IBANs, emails in answers | `roll mcp upstream mask linear --kinds card,iban` | [Sensitive data in the gateway](../mcp.md#sensitive-data-in-the-gateway) |
| Record its calls | `roll mcp upstream recordings linear --on` | [Recording an upstream's calls](../mcp.md#recording-an-upstreams-calls) |
| Who is connected; drop one person | `roll mcp upstream connections linear`, `roll mcp upstream drop linear usr_…` | [A person's own sign-in](../mcp.md#a-persons-own-sign-in) |
| Remove it | `roll mcp upstream remove linear` | [Upstreams](../mcp.md#upstreams) |

## Bring the servers your clients already use

```sh
roll mcp adopt --dry-run
roll mcp adopt
```

It registers the other servers in your clients' config files as upstreams, then puts roll in their
place. A credential found in a file moves only with `--move-credential NAME`. Rules:
[mcp.md, "Adopting other servers"](../mcp.md#adopting-other-servers).

## The gateway as a file

```sh
roll mcp export > gateway.json
roll mcp plan gateway.json
roll mcp apply gateway.json
```

Rules: [mcp.md, "As code"](../mcp.md#as-code).
