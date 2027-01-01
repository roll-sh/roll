---
title: "roll ci"
description: "Every command for CI: runs, logs, usage, GitHub Actions on roll's machines and runners of your own."
---

The 21 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll ci runs

A repo's CI runs and decisions, newest first.

```text
roll ci runs [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo
- `--change <CHANGE>`: Only this change's (its number or chg_…)
- `--check <CHECK>`: Only this check's
- `--status <STATUS>`: queued, running, success, failure, skipped or cancelled
- `--stage <STAGE>`: change, queue, main, probe or look
- `--before <BEFORE>`: Runs numbered below this (the next page)
- `--limit <LIMIT>`: [default: 30]

## roll ci receipt

What was checked on a change and what wasn't: checks that ran, earlier passes that still hold, and changed files no check used.

```text
roll ci receipt [OPTIONS] <CHANGE>
```

- `<CHANGE>`: chg_… or owner/repo#number
- `--wait`: Until its checks end; exit 1 when one failed

## roll ci look

Look again at a change, for what its own tests can't say: the tests it edited or removed run as they were (`--old-tests`), or roll writes a few that pass before it and fail after (`--new-tests`). It's charged like a check and blocks nothing.

```text
roll ci look [OPTIONS] <--old-tests|--new-tests> <CHANGE>
```

- `<CHANGE>`: chg_… or owner/repo#number
- `--old-tests`
- `--new-tests`
- `--wait`: Until it ends; exit 1 when it found something

## roll ci init

The checks a repo without any could start from, read from its GitHub Actions jobs or its own project files. Prints a roll.toml; nothing changes unless `--open`.

```text
roll ci init [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo
- `--open`: Open it as a change, where the checks run once before it lands

## roll ci estimate

What CI saves here: of the last landings, how many needed each check. Nothing runs.

```text
roll ci estimate [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo

## roll ci show

One run: what it was for, the decision, how it ended, timings and cost.

```text
roll ci show [OPTIONS] <REPO> <RUN>
```

## roll ci logs

A run's whole output (secret values masked); `-f` follows a running one to its end.

```text
roll ci logs [OPTIONS] <REPO> <RUN>
```

- `-f, --follow`
- `--tail <TAIL>`: Only the last this many bytes

## roll ci cancel

Stop a change's run that's queued or running.

```text
roll ci cancel [OPTIONS] <REPO> <RUN>
```

## roll ci rerun

Run that run's check again on its change's head.

```text
roll ci rerun [OPTIONS] <REPO> <RUN>
```

## roll ci usage

What CI runs cost in a month: an owner's, or owner/repo's. Those who manage the owner.

```text
roll ci usage [OPTIONS] <OF>
```

- `<OF>`: An owner, or owner/repo
- `--month <MONTH>`: YYYY-MM (default: this UTC month)

## roll ci reset

Throw away what CI keeps for owner/repo (build outputs and caches of landed runs): the next checks start from the default branch's tree. Whoever manages the repo.

```text
roll ci reset [OPTIONS] <REPO>
```

## roll ci actions

GitHub Actions on roll's machines: whether an owner's GitHub organisations use them, what runs now, and what a size costs. A job goes there by saying `runs-on: roll`.

```text
roll ci actions [OPTIONS] <OWNER> [STATE]
```

- `<OWNER>`: The owner whose GitHub organisation it is
- `[STATE]`: Turn it on, or off again (jobs going end where they are) [possible values: on, off]
- `--org <ORG>`: The organisation's name on GitHub, when several are connected

## roll ci runner add

Register a runner for an owner and print its token, once (those who manage the owner).

```text
roll ci runner add [OPTIONS] <OWNER> <NAME>
```

- `<NAME>`: What to call it: letters, digits, dots, dashes, underscores

## roll ci runner list

An owner's runners: online or not, and the repos that enabled them.

```text
roll ci runner list [OPTIONS] <OWNER>
```

## roll ci runner revoke

Revoke a runner: its token and link stop at once, its passes stop counting, and what it was running is roll's to run again.

```text
roll ci runner revoke [OPTIONS] <OWNER> <RUNNER>
```

## roll ci runner show

The runners owner/repo's checks go to, what each may receive, and the fallback.

```text
roll ci runner show [OPTIONS] <REPO>
```

## roll ci runner enable

Let owner/repo's checks run on one of the owner's runners (the repo's managers). It gets none of the repo's secrets environments unless named here.

```text
roll ci runner enable [OPTIONS] <REPO> <RUNNER>
```

- `--env <ENVIRONMENT>`: A secrets environment this runner may receive for the repo's checks (repeat it)

## roll ci runner disable

Stop owner/repo's checks going to a runner: its passes there stop counting.

```text
roll ci runner disable [OPTIONS] <REPO> <RUNNER>
```

## roll ci runner fallback

Whether owner/repo's checks run on roll's own runner when none of its runners takes them (off: they wait for one).

```text
roll ci runner fallback [OPTIONS] <REPO> <STATE>
```

- `<STATE>`: [possible values: on, off]

## roll ci runner up

Run this machine's runner until it's stopped: it takes the owner's jobs over one outbound link and runs each in a hardened container of this machine's Docker. Linux and macOS.

```text
roll ci runner up [OPTIONS]
```

- `--token-file <FILE>`: A file holding the runner's token (what `roll ci runner add` printed); without it, the token comes from ROLL_CI_RUNNER_TOKEN
- `--slots <SLOTS>`: Jobs at once (roll leases it at most 16) [default: 2]
- `--state <DIR>`: Where jobs' trees go while they run (default: ~/.local/state/roll/ci-runner)
- `--no-watch`: Don't record which files each check used. A check runs a little faster, and roll can't skip it later when nothing it uses changed

## roll ci runner status

Which runner a token is, as roll answers it (without taking jobs).

```text
roll ci runner status [OPTIONS]
```

- `--token-file <FILE>`: A file holding the runner's token (what `roll ci runner add` printed); without it, the token comes from ROLL_CI_RUNNER_TOKEN
