# Access and MCP: getting started

This is your first hour with roll's access control and its MCP server. Each step is one command or
one place in the dashboard. The rules behind each step are in the contracts:
[permissions.md](../permissions.md) (tokens, approvals, audit) and [mcp.md](../mcp.md) (the MCP
server and its gateway). These pages only link to them.

The other guides:

- [Concepts](concepts.md): grants, tokens, connections, rules, sessions. Read it if a word below is new.
- [Connect clients](connect-clients.md): Claude Code, Cursor, VS Code and the others.
- [Tokens](tokens.md): make, check, narrow, rotate and revoke them.
- [Approvals](approvals.md): actions that ask a person first.
- [The gateway](gateway.md): other MCP servers behind roll.
- [The audit log](audit.md): what happened, and where it streams.
- [Reach and what-if](reach-and-what-if.md): who can do something, and what a change would do.
- [FAQ: refusals](faq.md): each refusal you can meet, what it means and the fix.

## Before you start

You need a roll to talk to: roll cloud (`https://api.roll.sh`) or a local `rolld`
(`http://127.0.0.1:7070`). Install the `roll` CLI. In the dashboard, everything below is on the
**Connections** page (`/dashboard/access`), with **Everything they did** (the audit log) and **What you
allowed** (approvals) linked under the list.

## 1. Sign in

1. Open the dashboard and sign in at `/signin`. On a new roll, the operator first invites you:
   `roll accounts invite you@example.com` ([accounts.md, "Invite"](../accounts.md#invite)).
2. Sign the CLI in through your browser:

   ```sh
   roll login
   ```

   The consent screen opens. Choose what the CLI may do, then **Allow**. Over SSH, or with
   `--no-browser`, it shows a code to enter at `/oauth/device` instead.
3. Check which credential the CLI uses:

   ```sh
   roll token whoami
   ```

Rules: [permissions.md, "Signing the CLI in"](../permissions.md#signing-the-cli-in).

## 2. Connect your agents

```sh
roll mcp install
```

This adds roll's server to each client it finds on this machine (Claude Code, Cursor, VS Code,
Codex), with OAuth, so no token is written to a file. Add `--dry-run` to see the changes first.
Each client then opens roll's consent screen the first time it connects.

In the dashboard: **Connections** → **Set it up by hand**, then pick your client's tab.

Every client starts in search mode (`?tools=search`). Details and other clients:
[Connect clients](connect-clients.md).

## 3. Make a read-only token

For a CI job or a script that only reads:

```sh
roll token create ci-reader --preset read-only --expires 30d
```

The token is shown once. Give it to the job as `ROLL_TOKEN`. In the dashboard: **Connections** →
**Make a key**, then the **Read only** preset.

See its rules, expiry and last use:

```sh
roll token show tok_…
```

Rules: [permissions.md, "Presets"](../permissions.md#presets). More: [Tokens](tokens.md).

## 4. Ask before deploys

Make a token that may change an app but asks you before each deploy:

```sh
roll token create deployer --product apps --allow read,write --ask deploy --expires 30d
```

When the token deploys, the request waits for you. Approve it under **Connections**, or:

```sh
roll mcp approvals
roll mcp approve apr_…
```

Rules: [permissions.md, "Approvals"](../permissions.md#approvals). More: [Approvals](approvals.md).

## 5. Put another MCP server behind roll

Register an upstream server, then review its tools. No tool is offered to an agent until you pin
it:

```sh
roll mcp upstream add --from linear
roll mcp upstream review linear
roll mcp upstream connect linear
```

The last command is for an upstream that signs each person in (`oauth`): it prints where you sign
in. In the dashboard: **Connections** → **MCP servers and machines** → **Add a server**.

Rules: [mcp.md, "Gateway"](../mcp.md#gateway). More: [The gateway](gateway.md).

## 6. Read the audit log

```sh
roll access audit --limit 20
roll access audit --token tok_…
```

In the dashboard: **Connections** → **Everything they did**. Check that nobody edited the log:

```sh
roll access audit verify
```

Rules: [permissions.md, "Audit"](../permissions.md#audit). More: [The audit log](audit.md).

## 7. Who can, and what if

Who can delete a database (every token, connection and person whose rules reach it):

```sh
roll access who-can postgres prj_… delete
```

What a change to a token's rules would have done to the last week's requests (nothing changes):

```sh
roll access simulate --token tok_… --rules rules.json
```

Rules: [permissions.md, "Who can do X"](../permissions.md#who-can-do-x) and
["What would change"](../permissions.md#what-would-change). More:
[Reach and what-if](reach-and-what-if.md).

## When something is refused

Each refusal says what it needed and, where a person can allow it, a link. The [FAQ](faq.md) lists
each refusal with its fix.

## The CLI

`roll access` is the CLI's one home for reading and changing access: `who-can`, `simulate`,
`audit`, `sinks` and `policy`, with elevation (`request`, `elevations`, `end`). Tokens are
`roll token …`; clients, approvals and the gateway are `roll mcp …`. The old names
(`roll token who-can`, `roll token policy`, `roll mcp audit`, `roll mcp sinks`) still work.
Rules: [permissions.md, "One CLI home"](../permissions.md#one-cli-home).
