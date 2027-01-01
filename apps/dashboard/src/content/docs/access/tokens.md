---
title: Make a token for a script or a server
name: Tokens
description: Create an API token that reaches only what a job needs, for a limited time, and use it with the command line, the HTTP API or MCP.
---

A token lets a program act on roll without a person signing in. Give it only the rights its job needs.

```sh
roll token create nightly-report --preset read-only --expires 30d
```

The token starts with `rlt_` and is shown once. Without `--expires` it also lasts 30 days.

## Use it

```sh
export ROLL_API_URL=https://api.roll.sh
export ROLL_TOKEN=rlt_...
roll apps list
```

Over HTTP, send it as `Authorization: Bearer rlt_...`. [The HTTP API](/docs/reference/http-api) has an example.

## Start from a preset

| Preset | What it may do |
| --- | --- |
| `read-only` | See everything, change nothing |
| `agent` | Read and write everywhere. Deleting, revealing and deploying ask you first |
| `project` | Read and write in one project. Name it with `--project` |
| `development` | Everything in development environments, and nothing in production |
| `previews` | Only previews |
| `full` | Everything you may do |

## Or say exactly what

This token may deploy the apps of one project and do nothing else:

```sh
roll token create deploy-shop --product apps --project shop --allow read --allow deploy
```

- `--ask` takes the actions that wait for your approval
- `--env staging` keeps it to one environment
- `--ip 203.0.113.7/32` lets it be used from that address only
- `--rate 60` allows 60 requests a minute

[The kinds of action](/docs/access/approvals#the-kinds-of-action) explains the names.

## In CI, you may not need one

GitHub Actions and GitLab can log in to your secrets [without a stored token](/docs/secrets/ci).

## Look after them

```sh
roll token list
roll token checkup
roll token rotate tok_123
roll token revoke tok_123
```

`checkup` names the tokens that never expire, aren't used or may do more than they ever did. `rotate` makes a new secret for the same rules. `revoke` ends one at once.

If a token is pushed to a repository on roll, roll finds it there and revokes it.
