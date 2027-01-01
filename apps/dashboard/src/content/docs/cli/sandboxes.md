---
title: "roll sandbox and roll agent"
description: "Every command for sandboxes, for the agents on your own computer and for automations."
---

The 41 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll sandbox run

Run one command on a new sandbox with this folder on it, then delete the sandbox: `roll sandbox run --get dist -- npm run build`.

```text
roll sandbox run [OPTIONS] -- <COMMAND>...
```

- `<COMMAND>...`: The command, after `--`. One argument is a shell line; several are run as they are
- `--dir <DIR>`: The folder to send. What .gitignore, .dockerignore and .rollignore leave out, .git, and .env files stay here [default: .]
- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several
- `--no-files`: Send no folder
- `--get <PATH>`: A file or folder to bring back, from the folder it ran in; again for more
- `--size <SIZE>`: Its size (`roll sandbox sizes`). Default: the first
- `--in <SANDBOX>`: Use this sandbox (name or id) instead of a new one, and leave it be: what an earlier run installed is still there
- `--rm`: Delete the new sandbox even when the command fails
- `-e, --env <NAME[=value]>`: A variable for the command: `NAME` takes its value from here (for a secret, so it isn't on a command line), `NAME=value` sets it. Again for more
- `--timeout <TIMEOUT>`: Stop it after this long: `90s`, `20m`, `3h` (at most 24h) [default: 1h]

## roll sandbox create

Make a sandbox that stays until nobody has used it for 3 days (--temporary: 30 idle minutes; --keep: for good).

```text
roll sandbox create [OPTIONS] [NAME]
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several
- `--size <SIZE>`
- `--delete-after <DELETE_AFTER>`: Delete it once nobody has used it this long: `12h`, `3d` [default: 3d]
- `--temporary`: Delete it once nothing has gone on there for 30 minutes (or --sleep-after), instead of putting it to sleep
- `--keep`: Keep it until someone deletes it
- `--sleep-after <SLEEP_AFTER>`: Put it to sleep after this long with nothing going on: `10m`, `2h` (at most a day). Asleep it costs next to nothing and wakes by itself

## roll sandbox exec

Run a command on a sandbox: its output here, its exit code this one's.

```text
roll sandbox exec [OPTIONS] <SANDBOX> -- <COMMAND>...
```

- `--cwd <CWD>`: The folder to run in (default: the home)
- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several
- `-d, --detach`: Start it and return: `roll sandbox logs` follows it
- `-e, --env <NAME[=value]>`: A variable for the command: `NAME` takes its value from here (for a secret, so it isn't on a command line), `NAME=value` sets it. Again for more
- `--timeout <TIMEOUT>`: Stop it after this long: `90s`, `20m`, `3h` (at most 24h) [default: 1h]

## roll sandbox ls

List the sandboxes.

```text
roll sandbox ls [OPTIONS]
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox sizes

The sizes there are, with their prices.

```text
roll sandbox sizes [OPTIONS]
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox runs

The commands run on a sandbox, newest first.

```text
roll sandbox runs [OPTIONS] <SANDBOX>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox logs

A command's output so far (-f: follow it to its end).

```text
roll sandbox logs [OPTIONS] <SANDBOX> [RUN]
```

- `[RUN]`: Which one (srn_…). Default: the newest
- `-f, --follow`
- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox kill

Stop a command, and what it started.

```text
roll sandbox kill [OPTIONS] <SANDBOX> <RUN>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox cp

Copy a file or folder into a folder there or here: `cp ./data box:~/app`, `cp box:~/app/dist .`.

```text
roll sandbox cp [OPTIONS] <FROM> <TO>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox stop

Put a sandbox to rest now: what runs on it ends, its files stay, and the next command starts it.

```text
roll sandbox stop [OPTIONS] <SANDBOX>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox start

Start a stopped sandbox.

```text
roll sandbox start [OPTIONS] <SANDBOX>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox update

Move a sandbox to roll's newest version: its files stay, what runs on it ends.

```text
roll sandbox update [OPTIONS] <SANDBOX>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox keep

Keep a temporary sandbox until someone deletes it.

```text
roll sandbox keep [OPTIONS] <SANDBOX>
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll sandbox rm

Delete sandboxes with everything on them.

```text
roll sandbox rm [OPTIONS] <SANDBOXES>...
```

- `--owner <OWNER>`: Whose sandboxes (your name or an organization's). Needed only when you have several

## roll agent login

Connect this machine to roll: shows a code to confirm in the dashboard.

```text
roll agent login [OPTIONS]
```

- `--name <NAME>`: What to call this machine (default: its hostname)
- `--machine-token <rlm_…>`: A machine token made in the dashboard ("Add machine"): saved as is, no code to confirm
- `--code <rli_…>`: A one-use install code from "Connect your computer" in the dashboard: exchanged once for this machine's token, no code to confirm. Good for 15 minutes

## roll agent up

Run the agent daemon here (providers, threads, terminals) and keep it connected to roll. Logs go to stderr; Ctrl-C stops it.

```text
roll agent up [OPTIONS]
```

## roll agent status

Show this machine's login and whether roll accepts it.

```text
roll agent status [OPTIONS]
```

## roll agent logout

Remove this machine from roll, forget its token and remove the background service.

```text
roll agent logout [OPTIONS]
```

## roll agent service install

Run `roll agent up` as a service of this user (macOS: a LaunchAgent; Linux: a systemd user unit), starting it now, at every login and after a crash. Again: updates and restarts it.

```text
roll agent service install [OPTIONS]
```

## roll agent service uninstall

Stop the service and remove it (this machine stays connected: `roll agent up` still works).

```text
roll agent service uninstall [OPTIONS]
```

## roll agent service status

Whether the service is installed and running, and where its logs are.

```text
roll agent service status [OPTIONS]
```

## roll agent automation list

List the owner's automations.

```text
roll agent automation --owner <OWNER> list [OPTIONS]
```

## roll agent automation get

Show one automation.

```text
roll agent automation --owner <OWNER> get [OPTIONS] <AUTOMATION>
```

## roll agent automation create

Create an automation from a JSON spec (a file, or `-` for stdin). A webhook trigger's secret is printed once.

```text
roll agent automation --owner <OWNER> create [OPTIONS] <SPEC>
```

## roll agent automation update

Replace an automation's definition with a JSON spec (a file, or `-`).

```text
roll agent automation --owner <OWNER> update [OPTIONS] <AUTOMATION> <SPEC>
```

- `--revision <REVISION>`: Only over this revision (409 if it changed)

## roll agent automation delete

Delete an automation (its runs going on are cancelled).

```text
roll agent automation --owner <OWNER> delete [OPTIONS] <AUTOMATION>
```

## roll agent automation enable

```text
roll agent automation --owner <OWNER> enable [OPTIONS] <AUTOMATION>
```

## roll agent automation disable

```text
roll agent automation --owner <OWNER> disable [OPTIONS] <AUTOMATION>
```

## roll agent automation run

Run an automation now.

```text
roll agent automation --owner <OWNER> run [OPTIONS] <AUTOMATION>
```

- `--input <INPUT>`: JSON for `event.data.input`
- `--data <DATA>`: A JSON object: the event's data as the automation's trigger sends it (`event.data.title`…), to run a code, agent or integration automation by hand
- `--key <KEY>`: The same key is the same run
- `--wait`: Wait until the run ends and exit 1 unless it succeeded

## roll agent automation runs

List runs, newest first.

```text
roll agent automation --owner <OWNER> runs [OPTIONS]
```

- `--automation <AUTOMATION>`: Only this automation's
- `--status <STATUS>`
- `--limit <LIMIT>`: [default: 20]

## roll agent automation show

A run's steps, their outputs and logs.

```text
roll agent automation --owner <OWNER> show [OPTIONS] <RUN>
```

## roll agent automation cancel

Cancel a run.

```text
roll agent automation --owner <OWNER> cancel [OPTIONS] <RUN>
```

## roll agent automation retry

Go on with a failed or cancelled run from the step that stopped it.

```text
roll agent automation --owner <OWNER> retry [OPTIONS] <RUN>
```

## roll agent automation set-secret

Set one of an automation's secrets (the value from stdin; never shown again).

```text
roll agent automation --owner <OWNER> set-secret [OPTIONS] <AUTOMATION> <NAME>
```

## roll agent automation remove-secret

Drop one of an automation's secrets.

```text
roll agent automation --owner <OWNER> remove-secret [OPTIONS] <AUTOMATION> <NAME>
```

## roll agent automation rotate-webhook-secret

A new inbound webhook secret (printed once; the old one stops working).

```text
roll agent automation --owner <OWNER> rotate-webhook-secret [OPTIONS] <AUTOMATION>
```

## roll agent automation catalog

Every trigger and step this server has.

```text
roll agent automation --owner <OWNER> catalog [OPTIONS]
```

## roll agent automation test

What an automation spec would do with an event, without doing it.

```text
roll agent automation --owner <OWNER> test [OPTIONS] <SPEC> <EVENT>
```

- `<EVENT>`: The event: {source, kind, data} as JSON (a file, or `-`)

## roll agent machine list

List the machines: each one's role, colour, tags and when a temporary one goes.

```text
roll agent machine --owner <OWNER> list [OPTIONS]
```

## roll agent machine update

Update a sandbox by machine name or id. Restarts the sandbox and gateway. Keeps home and disk volumes, discards memory and temporary files.

```text
roll agent machine --owner <OWNER> update [OPTIONS] <MACHINE>
```

## roll agent machine set

Set a machine's role, colour, tags or lifetime (by name or id).

```text
roll agent machine --owner <OWNER> set [OPTIONS] <MACHINE>
```

- `--role <ROLE>`: management, gateway, development, checks, temporary, or any other words (`none` clears it)
- `--color <COLOR>`: blue, sky, teal, green, lime, yellow, red, pink, violet or slate (`auto` clears it)
- `--tag <TAGS>`: A tag to filter by; again for more. Replaces its tags
- `--no-tags`: Clear its tags
- `--expires <EXPIRES>`: Make it temporary: `24h` or `3d` after it was last used, or a time (`2026-12-24T18:00:00Z`, `2026-12-24`)
- `--keep`: Keep it: it's no longer temporary
