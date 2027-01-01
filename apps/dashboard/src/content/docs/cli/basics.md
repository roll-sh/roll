---
title: "roll: install, sign in and help"
description: "The options every roll command takes, and the commands that sign you in, set up your agents and complete commands in your shell."
---

Install the command line with `curl -fsSL https://roll.sh/install.sh | sh` on macOS and Linux, or `irm https://roll.sh/install.ps1 | iex` in PowerShell on Windows. Then run `roll login https://api.roll.sh`. [Set up by hand](/docs/start/by-hand) has the steps.

Add `--help` to any command for everything it can do. These pages are made from that help, and leave out products that aren't open yet.

## Options of every command

- `--json`: print the answer as JSON, for a script or an agent
- `--api <API>`: the address of roll's API. Without it a command uses your login's, which is `https://api.roll.sh`. The variable `ROLL_API_URL` does the same
- `--roll-token <ROLL_TOKEN>`: use this token and not your login. The variable `ROLL_TOKEN` does the same, and keeps the token out of the list of running programs
- `--help`: what the command does and all its options

## roll login

Sign this CLI in to roll through your browser: you choose what it may do, and commands use it when no token is set (`roll logout` ends it).

```text
roll login [OPTIONS] [URL]
```

- `[URL]`: The roll to sign in to (default: `ROLL_API_URL`, else your last login's). Commands then go to it when `ROLL_API_URL` isn't set
- `--scope <SCOPE>`: The preset the consent screen starts from (you choose what it may do there): developer (`roll run` reveals in environments that aren't protected; protected ones ask), read-only, agent, project, development, previews [default: developer]
- `--no-browser`: Don't open a browser here: show a code to enter on roll in any browser (over SSH, in a container). Over SSH it's the default
- `--email <ADDRESS>`: For an AI agent signing its person up: roll emails them a 6-digit code (it makes their account), and prints a link for someone who has an account. Finish with `--code` or `--wait`
- `--code <CODE>`: Finish `--email`: the code they read to you
- `--wait`: Finish `--email`: they opened the link and allowed it

## roll logout

Revoke this CLI's login and forget it.

```text
roll logout [OPTIONS]
```

## roll connect

Point this computer's coding tools (Claude Code, Codex, opencode) at an owner's model gateway with the key its Connect made: `roll connect` asks for it; `--undo` puts it all back.

```text
roll connect [OPTIONS]
```

- `--undo`: Put back what `roll connect` changed on this computer (what's been changed since is left)
- `--gateway <GATEWAY>`: Where roll's model gateways are [default: https://gateway.roll.sh]

## roll skill install

Put roll's skill where the agents installed here look for it (Claude Code, Codex, Cursor, VS Code), or bring it up to date. Run it again after updating roll.

```text
roll skill install [OPTIONS]
```

- `--dry-run`: Say what would change without changing it

## roll skill show

Print it, for an agent that keeps its skills elsewhere.

```text
roll skill show [OPTIONS]
```

## roll completions

Shell completions for every command and flag: `roll completions zsh > ~/.zfunc/_roll` (bash, zsh, fish, powershell, elvish), as `fly completion` and `railway completion`.

```text
roll completions [OPTIONS] <SHELL>
```

- `<SHELL>`: [possible values: bash, elvish, fish, powershell, zsh]
