# Connect clients

roll's MCP server is `/v1/mcp` on your roll's API: `https://api.roll.sh/v1/mcp` on roll cloud,
`http://127.0.0.1:7070/v1/mcp` for a local `rolld`. The commands below fill in your address.

## Search mode is the default

Every config below uses `?tools=search`: a few tools that find and run the others, about 2k tokens
of the agent's context, not the whole list (more than VS Code's and Cursor's tool limits). Add
`--all-tools` to a `roll mcp` command for the whole list. Rules:
[mcp.md, "Search mode"](../mcp.md#search-mode).
Either way the agent finds roll's workflows (ship a service, debug a failing one, try a migration
on a branch) with `roll_find_tools` and reads their steps itself, not only as slash commands:
[mcp.md, "Prompts"](../mcp.md#prompts).

## Every client on this machine at once

```sh
roll mcp install --dry-run
roll mcp install
```

It finds Claude Code, Cursor, VS Code and Codex, and adds roll to each with OAuth. It merges: a
server already named `roll` is left alone. `--client cursor` (repeat it) picks some. For Claude
Code it also adds the rule in [Claude Code](#claude-code) to `~/.claude/settings.json`.

## Agents that use the terminal

```sh
roll skill install
```

It puts roll's skill (what's at https://roll.sh/SKILL.md) in `~/.claude/skills` for Claude Code and
in `~/.agents/skills` for Codex, Cursor and VS Code, so their sessions know roll's commands and when
to use a sandbox. Run it again after updating roll. It leaves another skill called `roll` alone.
`roll skill show` prints it.

## One client

`roll mcp config <client>` prints that client's config. `<client>` is `claude-code` (the default),
`cursor`, `vscode`, `claude-desktop`, `codex` or `json`.

In the dashboard: **Connections** → **Set it up by hand**, then the
client's tab. Cursor and VS Code have one-click install links there.

### Claude Code

```sh
roll mcp config claude-code
```

It prints the `claude mcp add --transport http roll '…/v1/mcp?tools=search'` line to run. Claude
Code then opens roll's consent screen.

Search mode runs tools through three run tools: `roll_run_read` (reads), `roll_run` (changes that
can be undone) and `roll_run_destructive` (deletes, deploys, reveals and access or settings
changes). Claude Code's permissions go by tool name, so "always allow" for `roll_run` never covers
a delete or a deploy. To make Claude Code ask before every destructive run, even when you allow
the whole server, add this to `~/.claude/settings.json` and keep your own rules:

```json
{ "permissions": { "ask": ["mcp__roll__roll_run_destructive"] } }
```

`roll mcp install` and `roll mcp adopt` merge it in for you. `roll mcp policy export --for
claude-code` puts it in the managed settings for every user. The rules:
[mcp.md, "Search mode"](../mcp.md#search-mode).

### Cursor

```sh
roll mcp config cursor
```

Put the printed JSON in `~/.cursor/mcp.json`, or use **Add to Cursor** on the connect panel.

### VS Code

```sh
roll mcp config vscode
```

Put the printed JSON where it says, or use **Install in VS Code** on the connect panel.

### Claude Desktop and Claude.ai

```sh
roll mcp config claude-desktop
```

Or: Settings → Connectors → Add custom connector, with the URL `…/v1/mcp?tools=search`.

### Codex

```sh
roll mcp config codex
```

Put the printed lines in `~/.codex/config.toml`, then run `codex mcp login roll` to sign in.

### Others

`roll mcp config json` prints the generic `mcpServers` JSON. Any client that speaks Streamable HTTP
and OAuth can connect by the URL alone. `roll mcp plugin --out roll-plugin` writes roll as an Agent
Plugin, for hosts that load plugins.

## The consent screen

The first time a client connects, roll's consent screen opens in your browser. It names the client.
Choose a preset, narrow it if you like, then **Allow**. The client gets a connection
([Concepts](concepts.md)). Rules: [mcp.md, "With OAuth"](../mcp.md#with-oauth-claude-code-claudeai-cursor-vs-code-).

## With a token instead of OAuth

For a client that can only send a header, or a headless agent:

```sh
roll token create cursor-laptop --preset agent --expires 30d
roll mcp config cursor --with-token rlt_…
```

The token is then in the client's config file. Prefer OAuth where the client supports it. Rules:
[mcp.md, "With a scoped token"](../mcp.md#with-a-scoped-token).

## Narrow what a connection offers

These flags work on `roll mcp config`, `install` and `plugin`, and as checkboxes on the connect
panel. They narrow; the token's rules still decide each call.

| Flag | URL | What it does | Rules |
| --- | --- | --- | --- |
| `--toolsets postgres,code` | `?toolsets=…` | only these products' tools | [Toolsets](../mcp.md#toolsets) |
| `--readonly` | `?readonly=1` | only tools that read | [Read-only](../mcp.md#read-only) |
| `--lockdown` | `?lockdown=1` | text from people who can't push to a repo never reaches the agent | [Lockdown](../mcp.md#lockdown) |

`?metadata=1` (no flag) leaves out every tool that reads stored data:
[Metadata only](../mcp.md#metadata-only).

## Bring your other MCP servers too

```sh
roll mcp adopt --dry-run
```

It lists the other MCP servers in your clients' config files, which it would register as roll's
gateway upstreams before putting roll in their place. See [The gateway](gateway.md).

## Hold clients to roll alone

An admin can deploy managed settings that let a client connect only to roll:

```sh
roll mcp policy export --for claude-code
```

`--for` is `claude-code`, `copilot` or `vscode`. Rules:
[mcp.md, "Holding clients to roll"](../mcp.md#holding-clients-to-roll).
