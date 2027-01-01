---
title: Set up with your coding agent
name: With your agent
description: Paste one sentence into Claude Code, Codex, Cursor or another coding agent. It installs roll, signs you in and can deploy the project you have open.
---

Paste this into your coding agent, in the folder of the project you want to run:

```text
{{prompt}}
```

The agent reads [the instructions at that address](/SKILL.md) and does the rest. It works in any agent that can run commands on your computer, such as Claude Code, Codex or Cursor.

## What the agent does

1. It installs the `roll` command line in `~/.local/bin`. That needs no administrator password.
2. It asks which email address to use for roll.
3. It signs in with that address. If you're new, roll emails you a 6-digit code and you read it to the agent, which makes your account. If you have an account, you open a link and press Allow.
4. It looks at the project you're in, suggests what fits and waits for your yes before it deploys anything.

Reading the code to your agent makes your account and means you agree to [roll's terms](/legal/terms). The code and the link work for 10 minutes.

## If roll says you're on the list

roll is in beta, and an account waits until someone lets it in. The agent tells you when that's the case. roll emails you when you can come in. Ask the agent again then, with the same address.

## Let your next sessions know roll too

Run this once. It puts roll's instructions where the coding agents on your computer look for skills, so a new session knows how to use roll without the sentence above.

```sh
roll skill install
```

Run it again after you update the command line.

## If your agent can't run commands

An assistant that lives in a web page or an app can connect to roll's MCP server. [Connect your agent](/docs/access/connect) has the address and the steps for each client.

## What the agent may do

An agent that signs in through the command line acts as you, with what you allow in the page where you press Allow. You can see everything it did, narrow what it may do or end it at [Connections](/dashboard/access) in the dashboard. [Approvals](/docs/access/approvals) explains how to make it ask before it deletes or deploys.
