---
title: Run Claude Code or Codex in a sandbox
name: Claude Code and Codex
description: Give a coding agent its own computer on roll, from the dashboard or a script. Sign in with your own subscription or an API key.
---

Every sandbox has Claude Code and Codex installed. You can talk to them from the dashboard, or start one from a script and read its answer.

## From the dashboard

1. Open [Workspaces](/dashboard/agents) and press **Add**, then **Rent a sandbox**. It's ready in about a minute.
2. Press **Set up model access** once. roll makes a small sandbox called `model-access` that holds your accounts, and every agent uses it from then on. Connect your Claude or ChatGPT subscription there, or an API key.
3. Start an agent on the sandbox, say which repository or folder it works in, and write what it should do.

You can close the browser. The agent goes on, and you see its questions and its changes when you come back.

The requests to the AI company go out from the `model-access` sandbox. Whether your subscription may be used like that is between you and that company, so check its terms. [The gateway](/docs/more/gateway) has the details.

## From a script, with Claude Code

```sh
roll sandbox create fix
roll sandbox exec fix -- "git clone https://github.com/acme/shop"
export ANTHROPIC_API_KEY=sk-ant-...
roll sandbox exec fix --cwd shop -e ANTHROPIC_API_KEY -- claude -p "Fix the failing test" --allowedTools "Read,Edit,Bash"
roll sandbox exec fix --cwd shop -- git diff
```

`claude -p` takes one task, works on it and prints the answer. `--allowedTools` says what it may do without asking, because nobody is there to answer. The key is passed from your shell to that one command.

## From a script, with Codex

```sh
export CODEX_API_KEY=sk-...
roll sandbox exec fix --cwd shop -e CODEX_API_KEY -- codex exec --sandbox danger-full-access "Fix the failing test"
```

`danger-full-access` turns off Codex's own sandbox. Here it only reaches the files and the network of the roll sandbox, and not your computer.

## Get the work out

Push it from the sandbox, or copy it back:

```sh
roll sandbox exec fix --cwd shop -- "git diff > /tmp/fix.patch"
roll sandbox cp fix:/tmp/fix.patch .
```

## Keep it safe

An agent in a sandbox can do everything there, and it can use the network. Give it a key you can revoke, and a token for your repository that reaches only that repository. Don't put production passwords on it.

## Let your own agent use sandboxes

The other way around works too. Your agent on your computer can send its builds and tests to a sandbox. `roll skill install` teaches it how. [Set up with your coding agent](/docs/start/with-your-agent) explains it.
