---
title: Connect your coding agent over MCP
name: Connect an agent
description: Add roll's MCP server to Claude Code, Claude, Cursor, VS Code or Codex. One address, a sign-in in your browser, and no key to copy.
---

roll's MCP server is at this address:

```text
{{mcp}}
```

You sign in through your browser and choose what the agent may do. There's no key to copy. `tools=search` gives the agent a few tools with which it finds the others, so roll's hundreds of tools don't fill its memory.

If your agent can run commands, it may not need this: [the command line](/docs/start/with-your-agent) does the same things.

## All of them at once

```sh
roll mcp install
```

This adds roll to Claude Code, Cursor, VS Code and Codex, whichever of them it finds on your computer. Each then asks you to sign in. `--dry-run` shows what it would change, and `--client cursor` limits it to one.

## Claude Code

```sh
claude mcp add --transport http roll '{{mcp}}'
```

Start `claude`, type `/mcp`, choose roll and sign in.

## Claude on the web and on your desktop

Open **Settings**, then **Connectors**, and press **Add custom connector**. Name it roll and paste the address above. Claude opens roll's sign-in page.

## Cursor

Put this in `~/.cursor/mcp.json`, next to the servers you have:

```json
{
  "mcpServers": {
    "roll": {
      "url": "{{mcp}}"
    }
  }
}
```

## VS Code

Put this in `.mcp.json` at the top of your workspace, or in `~/.copilot/mcp-config.json` for all of them:

```json
{
  "mcpServers": {
    "roll": {
      "type": "http",
      "url": "{{mcp}}"
    }
  }
}
```

## Codex

Put this in `~/.codex/config.toml`:

```toml
[mcp_servers.roll]
url = "{{mcp}}"
```

Then sign in:

```sh
codex mcp login roll
```

## Any other client

It needs to speak MCP over HTTP ("streamable HTTP") and sign in with OAuth. Give it the address above. For a client that can't open a browser, make a [token](/docs/access/tokens) and have it printed in the right form:

```sh
roll mcp config json --with-token rlt_...
```

## Give it fewer tools

- `roll mcp install --readonly` adds only the tools that read
- `roll mcp install --toolsets apps,secrets` adds only these products'
- `roll mcp install --lockdown` keeps text written by people outside your team, such as issues on a public repository, away from the agent

## See or end a connection

Every connected agent is on [Connections](/dashboard/access) with what it did. End it there, or make it ask before it does certain things. [Approvals](/docs/access/approvals) explains how.
