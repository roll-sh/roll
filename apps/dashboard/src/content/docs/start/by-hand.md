---
title: Set up by hand
name: By hand
description: Install the roll command line on macOS, Linux or Windows, sign in through your browser and check that it works. Three commands.
---

You need the command line and an account. Both take about a minute.

## 1. Install the command line

On macOS and Linux:

```sh
{{install}}
```

It puts `roll` in `~/.local/bin` and needs no administrator password. Open a new terminal if `roll` isn't found.

On Windows, in PowerShell:

```powershell
irm https://roll.sh/install.ps1 | iex
```

It puts `roll` in `%LOCALAPPDATA%\Programs\roll`. Run the same command again to update roll later.

## 2. Sign in

```sh
roll login https://api.roll.sh
```

Your browser opens. Sign in with GitHub, Google or a code by email, choose what the command line may do and press Allow. If you don't have an account yet, this makes one.

Without a browser on the machine, for example over SSH, add `--no-browser`. It prints a code to enter on roll.sh in any browser.

## 3. Check it

```sh
roll token whoami
```

It prints who you're signed in as and what this login may do.

## Sign out

```sh
roll logout
```

This ends the login on roll, so a copy of it stops working too.

## On a server or in CI

Use a token and not a person's login. [Make a token](/docs/access/tokens) with only the rights the job needs, and set these two variables. Every `roll` command reads them.

```sh
export ROLL_API_URL=https://api.roll.sh
export ROLL_TOKEN=rlt_...
```

Add `--json` to a command when a script reads its answer.

## Next

[Deploy a folder](/docs/apps/deploy), or [run a command in a sandbox](/docs/sandboxes/one-command).
