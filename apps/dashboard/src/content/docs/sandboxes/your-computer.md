---
title: Connect your own computer
name: Your own computer
description: See and start the coding agents on your own computer from roll's dashboard, on macOS, Linux or Windows. One command, and it's free.
---

Connect a computer of yours, and you can start coding agents on it and follow them from the dashboard, next to the ones in sandboxes. It costs nothing. The agents use the Claude Code, Codex or other tools installed there, with their own logins.

## With one command

1. Open [Workspaces](/dashboard/agents) and press **Add**, then **Your computer**.
2. Copy the command it shows and run it in a terminal on that computer. It's good for 15 minutes.

The command installs roll, signs the computer in and keeps roll's agent running in the background, after a restart too. On Windows it sets this up in WSL, because the agent runs on Linux and macOS.

## By hand

With the [command line installed](/docs/start/by-hand):

```sh
roll agent login
roll agent service install
roll agent status
```

`login` prints a code to confirm in the dashboard. `service install` starts the agent now, at every login and after a crash. To run it only while a terminal is open, use this in place of `service install`:

```sh
roll agent up
```

## What roll sees

The computer opens one connection to roll, and nothing connects to it from outside. Your conversations with agents are copied to roll, so you can read them in the dashboard. Your logins for Claude, ChatGPT and others stay on the computer.

Anyone who may use the computer in the dashboard can run commands on it through an agent. In an organisation, connect only computers meant for that.

## Disconnect it

```sh
roll agent service uninstall
roll agent logout
```
