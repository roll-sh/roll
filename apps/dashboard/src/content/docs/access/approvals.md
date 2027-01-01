---
title: What an agent may do, and when it asks you
name: Rights and approvals
description: The six kinds of action on roll, how to let an agent do some of them and make it ask for others, and how to answer when it asks.
---

Each agent, token and command line has rules about what it may do. For each kind of action, a rule allows it, makes it ask you first, or leaves it out. What no rule names is refused.

## The kinds of action

| Action | What it covers |
| --- | --- |
| `read` | Looking at things: lists, logs, settings |
| `write` | Making and changing things |
| `delete` | Deleting things |
| `reveal` | Seeing passwords, keys and the values of secrets |
| `deploy` | Changing what runs in production |
| `admin` | Managing who may do what |

## Choose when you connect

When an agent signs in, roll's page asks what it may do. Full access is the quickest. To be asked before the risky things, choose **Ask first** for deleting, revealing and deploying.

You can change it later on [Connections](/dashboard/access), without connecting again.

## What happens when it has to ask

The agent's request stops, and the agent gets a link to show you. You see exactly what it wants to do, and approve it or not. If you say yes, it runs once. A request waits 10 minutes and then ends.

In the dashboard, requests are on [Approvals](/dashboard/access/approvals). From a terminal:

```sh
roll mcp approvals
roll mcp approve apr_123
roll mcp deny apr_123 --reason "Use staging for this"
```

To stop being asked about the same thing for a while, approve it with `--remember 1h`. It also takes `8h`, `1d`, `7d`, `30d` and `always`, and holds for the same action on the same thing.

## What a program sees

A request over HTTP that has to wait is answered with status 403 and this:

```json
{
  "error": "…",
  "code": "approval_pending",
  "approval": "apr_123"
}
```

Show the person the link in the answer, and send the same request again once they've approved it. The code `denied` means they said no, and `forbidden` that no rule allows it at all.

## Claude Code asks too

Claude Code can ask you before roll's tools delete or deploy anything, whatever the rules on roll say. Put this in `~/.claude/settings.json`:

```json
{
  "permissions": {
    "ask": ["mcp__roll__roll_run_destructive"]
  }
}
```

## When an agent needs more for a while

With the token it uses, it can ask for one more right for a limited time:

```sh
roll token request --product apps --allow deploy --for 1h --reason "Ship the fix" --wait
```

You get the question and decide.
