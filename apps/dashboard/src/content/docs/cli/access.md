---
title: "roll token, roll mcp and roll access"
description: "Every command for tokens, the MCP server, approvals, and who may do what."
---

The 28 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll token create

Create a scoped token from a preset, rules of your own, or both. The token is shown once.

```text
roll token create [OPTIONS] <NAME>
```

- `<NAME>`: A name you'll recognise it by ("ci", "cursor on my laptop")
- `--preset <PRESET>`: Start from a preset: read-only, agent, project, development, previews, full
- `--product <PRODUCT>`: Products a rule of your own covers (default: every product)
- `--project <PROJECT>`: Workspace projects it covers (with --preset project/development, the project it's for)
- `--resource <RESOURCE>`: Resources it covers, by their product's id
- `--env <ENVIRONMENTS>`: Only resources in these environments
- `--key <KEYS>`: Secrets rules only: only these keys (repeatable), never the folder as a whole
- `--allow <ALLOW>`: Actions allowed: read, write, delete, reveal, deploy, admin
- `--ask <ASK>`: Actions that wait for your approval each time
- `--expires <EXPIRES>`: Lifetime: 30d, 12h, 90m, or never (default 30d); from its start with --starts [default: 30d]
- `--starts <STARTS>`: It works only from this far on (2h, 1d): refused until then
- `--ip <IP_ALLOW>`: Addresses it may be used from (CIDRs), repeatable
- `--rate <RATE>`: Requests a minute it may make (per node; over it, 429 with Retry-After)
- `--ask-otherwise`: What the rules don't allow asks you instead of being refused

## roll token list

List tokens and OAuth connections, newest first. roll token list --product secrets --resource prj_x4k9… (the ones made for it) roll token list --workloads (workloads' tokens for minutes) roll token list --pending (people's, waiting for an admin).

```text
roll token list [OPTIONS]
```

- `--product <PRODUCT>`: Only tokens with a rule on this product by name
- `--resource <RESOURCE>`: With --product: only those whose rule names this resource (an id or project)
- `--workloads`: Workload tokens instead (a CI job's, for minutes)
- `--pending`: Only people's tokens waiting for an admin's approval (the policy's approve_people)
- `--search <SEARCH>`: Only those whose name, id or hint holds this
- `--user <USER>`: Only this person's (usr_…)
- `--status <STATUS>`: live, suspended, revoked or expired; several joined by commas
- `--hint <HINT>`: Only the token with this hint (rlt_…a1b2, as lists show it)
- `--limit <LIMIT>`: Rows a page (500 unless given, at most 1000)
- `--all`: Every page, not only the first
- `--after <AFTER>`: The page after this one (the cursor a page ends with)

## roll token show

Show a token's rules, expiry and last use.

```text
roll token show [OPTIONS] <ID>
```

## roll token tools

What an agent connected with a token is offered over MCP: its tools (those that change things marked), prompts, and what the list costs an agent's context.

```text
roll token tools [OPTIONS] <ID>
```

## roll token revoke

Revoke a token or connection: every request with it fails from now on.

```text
roll token revoke [OPTIONS] <ID>
```

## roll token suspend

Stop a token now, keeping everything: refused (401 suspended) until it's resumed. An admin's, or its owner's or sponsor's.

```text
roll token suspend [OPTIONS] <ID>
```

- `--note <NOTE>`: Why, for whoever resumes it

## roll token resume

Let a suspended token work again (an admin; its owner or sponsor for a person's suspension, its sponsor after a missed review).

```text
roll token resume [OPTIONS] <ID>
```

## roll token rotate

A new secret for a token, with the same rules; the old one stops working at once.

```text
roll token rotate [OPTIONS] <ID>
```

- `--keep-old <KEEP_OLD>`: The old secret keeps working this long (1h, 2d; at most 7d) while deployments switch

## roll token edit

Change a token: its name, expiry, addresses, or (with --preset/--allow/--ask) its rules.

```text
roll token edit [OPTIONS] <ID>
```

- `--name <NAME>`: A new name
- `--preset <PRESET>`: Start from a preset: read-only, agent, project, development, previews, full
- `--product <PRODUCT>`: Products a rule of your own covers (default: every product)
- `--project <PROJECT>`: Workspace projects it covers (with --preset project/development, the project it's for)
- `--resource <RESOURCE>`: Resources it covers, by their product's id
- `--env <ENVIRONMENTS>`: Only resources in these environments
- `--key <KEYS>`: Secrets rules only: only these keys (repeatable), never the folder as a whole
- `--allow <ALLOW>`: Actions allowed: read, write, delete, reveal, deploy, admin
- `--ask <ASK>`: Actions that wait for your approval each time
- `--expires <EXPIRES>`: A new lifetime from now: 30d, 12h, 90m, or never
- `--ip <IP_ALLOW>`: New addresses it may be used from (replaces the list; `--ip none` clears it)
- `--rate <RATE>`: Requests a minute it may make (`none` takes the limit off)
- `--ask-otherwise <ASK_OTHERWISE>`: Whether what the rules don't allow asks you instead of being refused [possible values: true, false]

## roll token tighten

Its rules narrowed to the actions and resources its requests used (never wider); `--apply` makes them its rules.

```text
roll token tighten [OPTIONS] <ID>
```

- `--days <DAYS>`: Days of activity to go by (1-90) [default: 30]
- `--apply`

## roll token take-back

Take back what an approval allowed a token for a while (`roll token show` lists them).

```text
roll token take-back [OPTIONS] <ID> <APPROVAL>
```

## roll token request

Ask a person, with the token you're using (ROLL_TOKEN), for one more rule for a while, saying why; `--wait` waits for the decision.

```text
roll token request [OPTIONS] --product <PRODUCT> --allow <ALLOW> --reason <REASON>
```

- `--product <PRODUCT>`
- `--allow <ALLOW>`: One action: read, write, delete, reveal, deploy or admin
- `--resource <RESOURCE>`: One resource (every resource of the product when left out)
- `--environment <ENVIRONMENT>`
- `--for <FOR>`: 15m, 1h, 8h or 1d [default: 1h]
- `--reason <REASON>`: Why: the person deciding reads it
- `--wait`: Wait (up to 10 minutes) until a person decides

## roll token checkup

Which tokens need attention and why (admin over everything, never expiring, unused, narrower than their rules, roaming), each with its fix.

```text
roll token checkup [OPTIONS]
```

## roll token test

Run a file of assertions about what tokens may do (YAML): each test names a token (`self`, a `tok_…` id, or rules under `tokens:` nobody made yet), a request and the decision expected (allow, ask or deny). roll decides each without running it; any that differs exits 1, so a change that grants too much fails in CI.

```text
roll token test [OPTIONS] <FILE>
```

- `<FILE>`: The file of tests

## roll token whoami

Which credential this CLI uses and where it came from (`ROLL_TOKEN`, `ROLL_ADMIN_TOKEN`, `roll login`), what it may do, and any other credential set that loses to it.

```text
roll token whoami [OPTIONS]
```

## roll token narrow

A narrower child of the token you use (ROLL_TOKEN or `roll login`) for a sub-agent: rules within its own, for an hour at most and never past it (RFC 8693 token exchange). The child token goes to stdout, once; revoking yours revokes it.

```text
roll token narrow [OPTIONS] --rules <RULES>
```

- `--rules <RULES>`: The child's rules: a file, or the JSON itself (a list of rules, as `roll token show --json` prints them)
- `--minutes <MINUTES>`: How long it lives (1-60; at most what's left of yours)
- `--name <NAME>`: Its name (default: yours, narrowed)

## roll token presets

The products, actions and presets the builder offers.

```text
roll token presets [OPTIONS]
```

## roll mcp config

The config that connects an MCP client to roll's server (OAuth by default).

```text
roll mcp config [OPTIONS] [CLIENT]
```

- `[CLIENT]`: [default: claude-code] [possible values: claude-code, cursor, vscode, claude-desktop, codex, json]
- `--with-token <WITH_TOKEN>`: Use this scoped token instead of OAuth
- `--toolsets <TOOLSETS>`: Only these products' tools (comma separated, e.g. postgres,code), or an area of one (apps.observe, secrets.security: `GET /v1/mcp/toolsets` lists them)
- `--readonly`: Only tools that read are listed and run, whatever the token allows
- `--lockdown`: What people who can't push to a repo wrote never reaches the agent
- `--search`: A search tool and two run tools instead of every tool (the default for every client)
- `--all-tools`: Every tool instead of search mode (a client with a tool limit is warned)

## roll mcp plugin

Write roll as an Agent Plugin (agent-plugins.org 1.0): plugin.json, mcp.json (roll's server over OAuth; no token is written) and the skills this connection is offered, read from the server. Hosts that load plugins (Codex, Cursor, Copilot, Claude Code) take the folder.

```text
roll mcp plugin [OPTIONS]
```

- `--out <OUT>`: Where to write it (a new or empty folder) [default: roll-plugin]
- `--toolsets <TOOLSETS>`: Only these products' tools, or an area of one (as for `roll mcp config`)
- `--readonly`: Only tools that read are listed and run
- `--lockdown`: What people who can't push to a repo wrote never reaches the agent
- `--all-tools`: Every tool instead of search mode, the default for every host

## roll mcp install

Add roll's server to the agents installed here (Claude Code, Cursor, VS Code, Codex), each with OAuth (it asks you to sign in; no token is written). Merges, never replaces: a server already named roll is left alone.

```text
roll mcp install [OPTIONS]
```

- `--client <CLIENTS>`: Only these clients (default: every one found here) [possible values: claude-code, cursor, vscode, claude-desktop, codex, json]
- `--dry-run`: Say what would change without changing it
- `--toolsets <TOOLSETS>`: Only these products' tools, or an area of one (as for `roll mcp config`)
- `--readonly`: Only tools that read are listed and run
- `--lockdown`: What people who can't push to a repo wrote never reaches the agent
- `--all-tools`: Every tool instead of search mode, the default for every client

## roll mcp approvals

Requests waiting for your approval (--all: decided ones too).

```text
roll mcp approvals [OPTIONS]
```

- `--all`

## roll mcp approve

Approve a request: it runs. Prints the whole request first, then asks.

```text
roll mcp approve [OPTIONS] <ID>
```

- `--yes`: Don't ask: print the request, then approve it
- `--remember <REMEMBER>`: Also allow the same action on the same resource without asking: 1h, 8h, 1d, 7d, 30d or always [possible values: 1h, 8h, 1d, 7d, 30d, always]

## roll mcp deny

Deny a request.

```text
roll mcp deny [OPTIONS] <ID>
```

- `--reason <REASON>`: Told to the agent

## roll mcp notify

Where approvals are also posted: a Slack or Discord channel through roll code's chat ops (`--install chi_… --channel C… --approver U…`), `--off`, or nothing to show it.

```text
roll mcp notify [OPTIONS]
```

- `--install <INSTALL>`
- `--channel <CHANNEL>`
- `--approver <APPROVER>`: A chat user id (Slack `U…`, a Discord user id) who may decide there; repeat it for more.
- `--off`

## roll access request

Ask for a role on a project for a while, with a reason. Asking takes your session: this opens the dashboard's request sheet filled in. With --wait, it then waits (with your login) until it starts or is denied. roll access request -p shop --role admin --env production --for 1h --reason "rotate the leaked key" --wait.

```text
roll access request [OPTIONS] --reason <REASON>
```

- `-p, --project <PROJECT>`
- `--role <ROLE>`: developer or admin [default: admin]
- `--env <ENV>`: One environment (none: every environment)
- `--for <LENGTH>`: 15m, 1h, 4h, 8h or 1d (within the project's policy) [default: 1h]
- `--reason <REASON>`: Why: the approvers read it
- `--wait`: Wait until it starts or is denied (at most a day)

## roll access elevations

Your elevations, and those you may decide (state: pending, active, ended, denied, expired).

```text
roll access elevations [OPTIONS]
```

- `-p, --project <PROJECT>`
- `--mine`: Only your own
- `--state <STATE>`

## roll access end

End an elevation now (or withdraw one still waiting).

```text
roll access end [OPTIONS] <ID>
```

- `--why <WHY>`

## roll access who-can

Who can do an action on a resource: every token, connection, machine client, enterprise app, workload and person whose rules reach it (allow, or ask), with the rule or the project role that gives it. An admin's; anyone else sees only their own.

```text
roll access who-can [OPTIONS] <PRODUCT> <RESOURCE> <ACTION>
```

- `<RESOURCE>`: The product's own id (`owner/repo` for code, `queue:emails` for tasks)
- `<ACTION>`: read, write, delete, reveal, deploy, admin or scan
- `--index <INDEX>`: Part of it: search's indices, secrets' encryption keys, an MCP upstream's tools
- `--environment <ENVIRONMENT>`: The environment (secrets', apps')
