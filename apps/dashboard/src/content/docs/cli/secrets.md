---
title: "roll run and roll secrets"
description: "The commands for secrets and environments: set, read, compare, promote, import, share, tokens and history."
---

The 79 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll run

Run a command with an environment's secrets in its environment, without writing files: `roll run -p shop -e production -- npm start`.

```text
roll run [OPTIONS] <COMMAND>...
```

- `<COMMAND>...`: The command and its arguments
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--allow-unresolved`: Run even if a key doesn't resolve (it's left unset)
- `--override`: Replace variables already set in this shell (default: the shell's value wins)
- `--totp-codes`: Add `<KEY>_CODE` beside each TOTP key: its one-time code when the values were read. It expires with its step (30 s by default), so it suits a command that logs in right away
- `--watch`: Restart the command when the environment changes (checked every `--interval` seconds)
- `--interval <INTERVAL>`: [default: 5]
- `--keep-leases`: With --watch: leave dynamic credentials' leases to end with their TTL. By default a restart revokes the ones it replaced, and the end of the command revokes the last ones
- `--mask`: Mask values in both of the command's streams, wherever they go (also `ROLL_MASK=1`, for a pod, a unit or Jenkins, whose step log is a file).
- `--no-mask`: Never mask values in what the command prints
- `--keep-roll-credentials`: Pass roll's own credentials (ROLL_ADMIN_TOKEN, ROLL_TOKEN and the like) on to the command.
- `--allow <NAME>`: Set this variable even though its name steers this machine's programs (`PATH`, `NODE_OPTIONS`, `LD_PRELOAD`, `GIT_*`, `*_OPTS`, …; repeatable, any case): you trust whoever may write the environment's values with it.
- `--env-file <FILE>`: A dotenv file whose entries join the environment's (and win over them): plain values as written, `roll://ENV/KEY` references resolved
- `--fallback <FALLBACK>`: Keep the values in this file too, encrypted (with the token or login, or ROLL_FALLBACK_KEY), and start from it when roll can't be reached (never when it refuses). `roll secrets setup --fallback` remembers one for a directory
- `--no-fallback`: No fallback this run, whatever --fallback, ROLL_FALLBACK or the directory's setup say
- `--fallback-max-age <FALLBACK_MAX_AGE>`: How old a fallback may be and still be used: 72h, 30m, 7d [default: 7d]

## roll secrets setup

Remember the project, environment and folder for this directory (and the ones under it), so `roll run -- <cmd>` needs no flags here. With no flags in a terminal: approve what the repo's roll.toml `[secrets]` suggests, or pick from the projects and environments you can see.

```text
roll secrets setup [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--show`: Show what applies here
- `--clear`: Forget this directory's setup (and its approval of the repo's table)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--approve`: Approve the nearest roll.toml's `[secrets]` for its directory, as it is now (a changed table asks again)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--create`: Create the project `-p` names when there's none (a terminal asks instead)
- `--fallback [<FILE>]`: `roll run` here keeps a fallback for outages without being asked (as `--fallback FILE` does; `roll run --no-fallback` skips it once): in FILE, else a file of this directory's in your config. Alone, it's added to this directory's setup

## roll secrets ls

List a folder's secrets (values masked; `--reveal` to show them).

```text
roll secrets ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--reveal`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets get

Print a secret's value (references resolved; `--raw` for the stored text). One that doesn't resolve is an error, with nothing on stdout.

```text
roll secrets get [OPTIONS] <KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--raw`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets set

Set secrets: `KEY=VALUE…`, or one `KEY` with the value on stdin.

```text
roll secrets set [OPTIONS] <PAIRS>...
```

- `--comment <COMMENT>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--tag <TAGS>`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--personal`: A value of your own that replaces the shared one for you only, wherever you read as yourself: here after `roll login`, and in the dashboard. A token in `ROLL_TOKEN` (`rlt_…`) isn't a person and can't set one
- `--generate [<LENGTH>]`: Make each KEY a fresh random value, made here: what the key's password policy asks if it has one (`roll secrets required`), else LENGTH (default 48) letters and digits: `roll secrets set SESSION_SECRET --generate`
- `--request`: Open a change request instead of writing (protected environments)
- `-m, --message <MESSAGE>`
- `--expires <WHEN>`: When the value stops working outside roll: a date (2027-03-31), RFC 3339, how long from now (90d), or `never`. Insights flag it and reminders announce it two weeks ahead

## roll secrets rm

Delete secrets.

```text
roll secrets rm [OPTIONS] <KEYS>...
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--request`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets edit

Edit the folder as a `.env` file in `$EDITOR`; saving applies what changed as one change (removed keys are deleted). Linked keys aren't in the file.

```text
roll secrets edit [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--request`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets import

Import a `.env` or JSON file (`-` for stdin) as one change. JSON is an object of `KEY: value` or an array of `{key, value}` (Infisical's and Doppler's exports).

```text
roll secrets import [OPTIONS] [FILE]
```

- `[FILE]`: A .env or JSON file (`-`: stdin); or `--from` another manager
- `--from <FROM>`: Read it from another manager, signed in as you are there. From its API with your token in its usual variable: doppler (`DOPPLER_TOKEN`), vault (`VAULT_ADDR`, `VAULT_TOKEN`), infisical (`INFISICAL_TOKEN`).
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--source <SOURCE>`: What to read there: doppler `project/config`, vault `mount/path` (KV v2), infisical `workspace-id/environment[/path]`, aws a name prefix (`prod/app/`), aws-parameter-store and akeyless a path (`/prod/app`), 1password `VAULT` or `VAULT/ITEM`, bitwarden a project id, gcp `PROJECT[/PREFIX]`, azure a vault's name.
- `--map <MAP>`: Several environments at once: `dev=development,prd=production` reads `<source>/dev` into development, and so on (one change each). With `--all-environments`, where the ones named go instead of the roll environment of their own name
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--all-environments`: Doppler and Infisical: every environment (Doppler config) the project lists, each into its `--map` entry or the roll environment of its own name (`dev_api` → `dev-api`)
- `--create-environments`: Create the roll environments a Doppler or Infisical import goes into that don't exist (without it, a missing one stops the import before anything is written)
- `--recursive`: Vault and Infisical: every folder under the path, each into its own folder (`app/db` → `/db`), one change per folder
- `--overwrite`: Replace keys that exist (default: only add new ones)
- `--request`
- `--dry-run`: Print the folders and keys it would import (never a value), and import nothing
- `--check`: Check the copy after an import: read the source as an import would and compare it with the environment by fingerprint, writing nothing.
- `--sensitive`: Tag what the source keeps secret `sensitive` (for good: no person or token reads it back): Parameter Store's SecureStrings, 1Password's concealed fields, every value of the other managers

## roll secrets export

Print the resolved values: dotenv, json, shell, yaml, docker (`--env-file`) or kubernetes (a Secret manifest). shell and dotenv leave out a name that steers this machine's programs, as `roll run` does.

```text
roll secrets export [OPTIONS]
```

- `--format <FORMAT>`: [default: dotenv]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--name <NAME>`: kubernetes: the Secret's name (default: the environment's)
- `--namespace <NAMESPACE>`: kubernetes: its namespace
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--change <SEQ>`: The folder's own values as they were after this change (as written then)
- `--at <TIME>`: ...or at this time (RFC 3339, unix seconds, or how long ago: 2h)
- `--allow <NAME>`: shell and dotenv: print this value although its name steers this machine's programs (`PATH`, `NODE_OPTIONS`…, as `roll run --allow`); repeat it

## roll secrets render

Fill `${KEY}` in a config file (`-`: stdin) from the environment; a key that isn't set fails. `\${KEY}` stays as written. Prints it, or writes `--out` (0600).

```text
roll secrets render [OPTIONS] <FILE>
```

- `--out <OUT>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--watch`: Keep running: write `--out` again when the environment changes (checked every `--interval` seconds), renewing dynamic credentials' leases meanwhile
- `--interval <INTERVAL>`: [default: 5]
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--exec <COMMAND>`: With --watch: a command run (through `sh -c`) after each new file, such as a reload

## roll secrets check

The keys a template (`.env.example`) names that the environment doesn't have, without reading a value; fails when one is missing (`--strict`: also when it has keys the template doesn't name).

```text
roll secrets check [OPTIONS] [TEMPLATE]
```

- `[TEMPLATE]`: [default: .env.example]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--strict`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets scan

Look for this project's values in files (a directory is walked; `--staged`: what `git commit` would record, for a pre-commit hook). Says where, never the value; fails if found.

```text
roll secrets scan [OPTIONS] [PATHS]...
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--staged`
- `--allow-unstored`: With `--staged`: commit credentials roll secrets doesn't hold anyway
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--store <[KEY=]FILE:LINE>`: Move one credential roll secrets doesn't hold into the environment as a new key (default: a name from its variable or kind) and print what to replace it with
- `--pre-receive`: A git server's pre-receive hook: read `old new ref` lines on stdin and refuse a push whose new commits add a value of the project. A scan-only token (`tokens create --scan-only`) is enough.
- `--budget <DURATION>`: With --pre-receive: how long it may take (`4s`, `1500ms`; default 4s, inside GitHub Enterprise Server's 5 s)
- `--fail-open`: With --pre-receive: let a push through when the scan can't finish (the budget ran out, the push is too big, roll didn't answer). Default: refuse it. A value found is always refused
- `--breakglass-unrecorded`: With --pre-receive: let a breakglass push through when roll can't be reached to record it (it then goes through unrecorded). Default: refuse it

## roll secrets doctor

Check this machine's setup: the token and who it is, this directory's project and environment, the folder's keys against `.env.example`, staged files for values. Fails if a check does.

```text
roll secrets doctor [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets find

Where a key is set, in every project you can read (`STRIPE_*` for a prefix). Never values.

```text
roll secrets find [OPTIONS] <KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets mount

Serve the environment's values as a named pipe at a path (`.env`) for tools that only read a file: each read gets the current values, and nothing is on disk.

```text
roll secrets mount [OPTIONS] <PATH>
```

- `<PATH>`: Where the pipe goes: usually `.env`. It mustn't exist, unless it's a pipe a mount that has ended left behind
- `--format <FORMAT>`: What each read gets [default: dotenv] [possible values: dotenv, json]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--ttl <TTL>`: How long a read is answered from memory after roll last confirmed the folder (its digest's long poll confirms it every 25 s while roll answers): seconds, or 30s, 5m, 1h. 0 asks roll at every read.
- `--allow <NAME>`: Serve a name that steers this machine's programs (`NODE_OPTIONS`, `LD_PRELOAD`…) in the dotenv format anyway; repeatable.
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets agent

Serve the environment's values to apps on this machine from 127.0.0.1, cached and kept current, as the Lambda extension does.

```text
roll secrets agent [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--port <PORT>`: The port on 127.0.0.1 (the agent never listens anywhere else). 2773 is the Lambda extension's; 0 picks a free one and prints it [default: 2773]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--token-file <FILE>`: The file holding what requests send in `X-Roll-Token`; made with a random value (0600; on Windows, this user and the Administrators) when it doesn't exist.
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--prefetch <ENV:PATH>`: Folders read before the agent answers: `production:/,staging:/api`
- `--ttl <TTL>`: How long a folder is answered from memory after roll last confirmed it (its digest's long poll confirms it every 25 s while roll answers): seconds, or 30s, 5m, 1h. 0 turns the cache off [default: 300]
- `--cache-size <CACHE_SIZE>`: How many folders are kept; past it, the one read longest ago goes. 0: no cap [default: 1000]
- `--fallback <FILE>`: Also keep every folder's last good read in this file, encrypted as `roll run --fallback` keeps its (with the token or login, or ROLL_FALLBACK_KEY), and answer from it while roll can't be reached, even started then (never when roll refuses).
- `--fallback-max-age <FALLBACK_MAX_AGE>`: How old a folder in the fallback may be and still be answered: 72h, 30m, 7d [default: 7d]
- `--write <FILE>`: Also write the agent's own folder (`-e`, `--path`) to this file whole, for an app that reads only a file, and write it again (a new file renamed over it, 0600) each time the folder changes.
- `--write-format <WRITE_FORMAT>`: `--write`'s format: dotenv (quoted as every `.env` roll writes; names that steer programs, `NODE_OPTIONS`, `LD_PRELOAD`…, are left out) or json. Default: json for a `.json` file, else dotenv [possible values: dotenv, json]
- `--render <TEMPLATE=OUT>`: Also render the template `TEMPLATE` to the file `OUT`, as `--template` renders `--write`'s (its tags, and `{{ range . }}{{ .Key }}={{ .Value | shell }}{{ end }}` over every key, or `{{ range folder "ENV" "/PATH" }}` over another folder's).
- `--on-render <COMMAND>`: Run this command after the agent replaced a file it writes with something else, once a burst of changes has been still for 2 s (at most 10 s after it began).
- `--cert <CA:NAMES=DIR>`: Keep a certificate from one of the project's CAs in `DIR`: `CA:NAMES=DIR`, the CA's name (or `ca_…` id), the names it's for (DNS names or IP addresses, comma-separated, within the CA's policy) and the directory.
- `--cert-lifetime <DURATION>`: How long each `--cert`'s certificate lives: 5m to the CA's longest (24h, 7d). Default: the CA's (30 days, or less if the CA allows less)
- `--once`: Write every `--write`, `--render` and `--cert` file once, then exit: 0 once all are written, else 1 (a refusal, a key that doesn't resolve, no answer from roll).
- `--file-group <GID>`: Unix: the group (a number) the files the agent writes belong to, the token file it makes and `--write`'s, and which may read them (`--file-mode`, 0640 with a group): for apps that run as other users with this group, as the containers of a Kubernetes pod with an `fsGroup`.
- `--file-mode <MODE>`: Unix: those files' mode, 0600 (the default), 0640 (the default with `--file-group`), 0400 or 0440: never writable by another, never readable by everyone
- `--health`: Ask the agent running on `--port` whether it's ready (its `/health`) and exit 0 when it answers 200 (ok, or degraded: answering while roll is unreachable, said on stderr), else 1: an exec probe, such as a Kubernetes sidecar's startup probe (the kubelet's own probes can't reach the pod's 127.0.0.1).
- `--install-service`: Windows: install the agent as a service that starts with the machine, with these flags, as its own account (`NT SERVICE\<name>`), logged in with this command's `ROLL_TOKEN` or `ROLL_IDENTITY`, its files under `%ProgramData%\roll\agent`.
- `--uninstall-service`: Windows: stop and remove the service, and its login
- `--service-name <NAME>`: The Windows service's name [default: roll-secrets-agent]
- `--token-reader <ACCOUNT>`: With `--install-service`: an account that may read the token file besides the Administrators and the service (the app's: `IIS AppPool\shop`, `.\shop`). Repeatable

## roll secrets envs ls

```text
roll secrets envs ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs add

Add an environment; with `--base`, an ephemeral one that inherits it.

```text
roll secrets envs add [OPTIONS] <SLUG>
```

- `--name <NAME>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--base <BASE>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--ttl <TTL>`: How long an ephemeral environment lives: 30m, 12h, 7d
- `--label <LABELS>`: `key=value` labels (ephemeral environments; delete by label with `rm --label`)

## roll secrets envs rename

Rename an environment; references to it are rewritten.

```text
roll secrets envs rename [OPTIONS] <FROM> <TO>
```

- `--name <NAME>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs rm

Delete an environment (`--label k=v`: every ephemeral one with that label). A standard one is kept for the recovery window (`envs recover`); first it says what it would break.

```text
roll secrets envs rm [OPTIONS] [SLUG]
```

- `--label <LABEL>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--yes`: Confirm deleting an environment that's protected or that something reads
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs recover

Bring back a deleted environment within its recovery window.

```text
roll secrets envs recover [OPTIONS] <SLUG>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs order

Put the standard environments in this order.

```text
roll secrets envs order [OPTIONS] [SLUGS]...
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs protect

Writes need a change request with this many approvals: to the whole environment, or with --folder to that folder and the ones under it.

```text
roll secrets envs protect [OPTIONS] <SLUG>
```

- `--approvals <APPROVALS>`: [default: 1]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--folder <FOLDER>`: Only this folder (a change policy of its own; the rest of the environment as before)
- `--approver <APPROVERS>`: Who may approve (repeatable; default anyone who may, other than the author). `role:admin` is admins and owners: a role or higher
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--approval-ttl-days <APPROVAL_TTL_DAYS>`: How long an approval counts, in days (1–30; 7 by default): an older one doesn't when the request is applied. Kept as it is when not given
- `--bypasser <BYPASSERS>`: Who alone may apply without approval (repeatable: usr_…, group:<id>, role:owner; the whole environment only). Not given: kept as it is (by default, its admins)
- `--step-up`: A signed-in session needs a recent sign-in to reveal here, back it up, bypass, purge or delete (step-up; the whole environment only). Not given: kept as it is
- `--no-step-up`: Stop asking for a recent sign-in here
- `--reveal-approval`: Each reveal a person makes here waits on another person's approval (`roll secrets reveal-requests`; the whole environment only). Not given: kept as it is
- `--no-reveal-approval`: Stop asking for approved reveals here
- `--lasting-days <LASTING_DAYS>`: Where reveals wait on approval: each lasting approval lasts this many days (1–365), then its maker renews it (`envs renew-lasting`). Not given: kept as it is
- `--no-lasting-days`: Lasting approvals last until what they were for is removed
- `--unused-after-days <UNUSED_AFTER_DAYS>`: Flag lasting access with no use for this many days (1–365; 30 by default). Not given: kept as it is

## roll secrets envs unprotect

```text
roll secrets envs unprotect [OPTIONS] <SLUG>
```

- `--folder <FOLDER>`: Only this folder's change policy
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs lasting-access

What reads an environment as people (syncs, identities, hosts, shares, gateways), with the lasting approval each was made under, or none: made before approved reveals were turned on, its last use and when its approval ends (its standing admins'; anyone else who reads the environment sees what reads as them).

```text
roll secrets envs lasting-access [OPTIONS] <SLUG>
```

- `--mine`: Only what reads as you: what you renew before it ends
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets envs renew-lasting

Renew one row of `lasting-access` where its lasting approvals end (`--lasting-days`): ask for a new lasting approval for it first (`reveal-requests open --lasting` with the row's `lasting`), which this spends.

```text
roll secrets envs renew-lasting [OPTIONS] <SLUG> <REGISTRATION> <ID>
```

- `<REGISTRATION>`: The row's `lasting.registration` (sync, identity, hosts, export, gateway, backup, preview, value-reference, import, base)
- `<ID>`: The row's `id`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets history

The environment's changes, or one key's versions.

```text
roll secrets history [OPTIONS] [KEY]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets diff

Compare two environments' folder (values never shown).

```text
roll secrets diff [OPTIONS]
```

- `--from <FROM>`: The environment to compare from (`--from staging --to production`)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--to <TO>`: The environment to compare with
- `--all`: Also list the keys that match
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--file <FILE>`: A local copy (`.env` or JSON) against this environment: the keys it adds, changes and lacks, by name (values compared on the server by fingerprint, never printed)

## roll secrets promote

Copy keys from one environment to another (default: every key that differs, except those that differ by design: the target's own linked credentials, links, and names that say credential or address). Lists what it adds and overwrites, then asks.

```text
roll secrets promote [OPTIONS] --from <FROM> --to <TO> [KEYS]...
```

- `--from <FROM>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--to <TO>`
- `--all`: With no keys: every key that differs, those that differ by design too
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--dry-run`: Only list what it would add and overwrite (fingerprints, never values)
- `--yes`: Promote without asking (needed where there's no terminal to ask on)

## roll secrets rollback

Bring the environment back to a change (`--to 12`) or a time (`--at 2h`, RFC 3339).

```text
roll secrets rollback [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--to <TO>`
- `--at <AT>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests

Change requests: list (the default), approve, reject, apply, close.

```text
roll secrets requests [OPTIONS] [COMMAND]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests ls

```text
roll secrets requests ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--state <STATE>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests approve

```text
roll secrets requests approve [OPTIONS] <ID>
```

- `--comment <COMMENT>`: [default: ""]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests reject

```text
roll secrets requests reject [OPTIONS] <ID>
```

- `--comment <COMMENT>`: [default: ""]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests apply

Apply an approved request (`--bypass --reason …`: without approvals, as an admin; the reason is audited).

```text
roll secrets requests apply [OPTIONS] <ID>
```

- `--bypass`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--reason <REASON>`: Why it can't wait for an approval (with --bypass): goes in the audit log
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests close

```text
roll secrets requests close [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets requests reopen

Ask the reviewers again after a reject (its author; someone else's, a standing admin signed in): every review is dropped, approvals too, so each approver decides again.

```text
roll secrets requests reopen [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reveal-requests

Reveal requests, where an environment makes people's reveals wait on another person's approval: list (the default), open, approve, deny.

```text
roll secrets reveal-requests [OPTIONS] [COMMAND]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reveal-requests ls

```text
roll secrets reveal-requests ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--state <STATE>`: open, approved, denied, used or expired
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reveal-requests open

Ask to reveal these keys of the folder (`--path`), or with none every key in it and under it (what `roll run` reads). Good for one reveal, within an hour of its approval. With `--lasting`: lasting access for one registration (a sync, a bound reference, an identity's rule…), good for making exactly that one, once.

```text
roll secrets reveal-requests open [OPTIONS] --reason <REASON> [KEYS]...
```

- `--lasting <JSON>`: The `lasting` of a `lasting_approval_required` answer, as JSON, as it was given
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--reason <REASON>`: Why, for whoever approves it
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reveal-requests approve

```text
roll secrets reveal-requests approve [OPTIONS] <ID>
```

- `--note <NOTE>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reveal-requests deny

```text
roll secrets reveal-requests deny [OPTIONS] <ID>
```

- `--note <NOTE>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reveal-requests withdraw

Take an approval back before it's used (whoever may approve it, signed in).

```text
roll secrets reveal-requests withdraw [OPTIONS] <ID>
```

- `--note <NOTE>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets expire

Date when keys' values stop working outside roll (a vendor's key, a certificate), keeping the values: `roll secrets expire STRIPE_KEY --on 2027-03-31` (or `90d`, or `never`).

```text
roll secrets expire [OPTIONS] --on <WHEN> <KEYS>...
```

- `--on <WHEN>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--request`
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets required ls

```text
roll secrets required ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets required add

Require a key (in a folder), optionally typed: `add PORT --type port`.

```text
roll secrets required add [OPTIONS] <KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--path <PATH>`: [default: /]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--type <KIND>`: url, int, port, bool, json, email or totp (a TOTP seed: `roll secrets totp KEY`)
- `--pattern <PATTERN>`: A regular expression the whole value must match
- `--comment <COMMENT>`: [default: ""]
- `--owner <OWNER>`: Who supplies it (a person or team): health and the daily notice name them
- `--password-length <N>`: A password policy's length (8–256): values must be at least this long, and `set KEY --generate` makes this many characters
- `--classes <CLASSES>`: The policy's character classes, one of each required and nothing else: lower, upper, digit, symbol (default lower,upper,digit)
- `--symbols <SYMBOLS>`: Which characters `symbol` means (default !#%&*+-=?^_~)

## roll secrets required rm

```text
roll secrets required rm [OPTIONS] <KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--path <PATH>`: [default: /]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)

## roll secrets tokens

Tokens for CI and services on this project (roll-access's `rlt_…`): list (the default), create, revoke.

```text
roll secrets tokens [OPTIONS] [COMMAND]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets tokens ls

```text
roll secrets tokens ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets tokens create

Create a token; it's printed once. It reaches the environments named with `--for-env`, else this command's own (`-e`, `ROLL_ENV` or the directory's setup) unless that one is protected, and expires in 90 days.

```text
roll secrets tokens create [OPTIONS] <NAME>
```

- `--for-env <ENVS>`: Environments it reaches (repeatable). A protected one is reached only when named here
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--all-environments`: Every environment, protected ones and ones made later included
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--for-path <PATHS>`: Folders it reaches (default: all)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--key <KEYS>`: Only this key of those folders (repeatable; default: every key): it reads, lists and writes these alone
- `--action <ACTIONS>`: read, reveal, write, delete, admin, scan (default: read and reveal)
- `--scan-only`: A scanner's token (a pre-receive hook's): only `scan`, which asks whether text holds a value and never sees one, in every environment unless `--for-env` names some
- `--sign-ca <CA>`: A certificate signer's token (`agent --cert`): it signs CSRs under this CA (its name or id; repeatable) in the environments it reaches, and reads or writes no value
- `--ttl-days <TTL_DAYS>`: Days until it expires (default: 90)
- `--no-expiry`: It never expires (a warning says so)
- `--allow-ip <ALLOW_IPS>`: Only from this address or CIDR (repeatable)

## roll secrets tokens revoke

```text
roll secrets tokens revoke [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets identities ls

```text
roll secrets identities ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets identities add

Let workloads whose OIDC tokens match log in. For GitHub Actions: `add deploy --github acme/web --claim ref=refs/heads/main --for-env production`. For machines on AWS: `add web --aws arn:aws:iam::123456789012:role/web --for-env production`.

```text
roll secrets identities add [OPTIONS] <NAME>
```

- `--machine`: Machines with no platform identity (bare metal, on premises): each logs in with a bootstrap token made for it once, then a machine credential that replaces itself
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--github <GITHUB>`: A GitHub repo (`owner/name`): GitHub Actions' issuer, and every workflow of the repo (narrow with `--claim`)
- `--aws <ARN>`: An AWS role or user (`arn:aws:iam::<account>:role/<name>`, any of its sessions; or `arn:aws:sts::<account>:assumed-role/<role>/<session prefix>*`): machines log in with a signed GetCallerIdentity, checked by STS
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--issuer <ISSUER>`: The token's issuer (`iss`), for any other OIDC provider
- `--subject <SUBJECT>`: The token's `sub`, or a pattern of it with `*`
- `--audience <AUDIENCE>`: The token's audience (`aud`; default: this server's URL, which the CLI also asks GitHub Actions for)
- `--claim <CLAIMS>`: Another claim that must match, `name=value` (`*` for any run of characters)
- `--for-env <ENVS>`
- `--for-path <PATHS>`
- `--action <ACTIONS>`: read, reveal, write, delete, admin (default: read and reveal)
- `--ttl-minutes <TTL_MINUTES>`: How long a login's token lasts, 5–60 minutes (default 15)
- `--allow-ip <ALLOW_IPS>`: Only log in (and use the token) from this address or CIDR (repeatable)
- `--jwks <FILE>`: The issuer's keys (a JWKS file, `-` for stdin), for an issuer roll can't reach: a cluster's own (`kubectl get --raw /openid/v1/jwks`). Then the issuer is never fetched
- `--gateway <GATEWAY>`: Log a gateway in (gw_…) instead of reading secrets: its tokens open that gateway's link only (no --for-env, --for-path or --action)
- `--sign-ca <CA>`: A login kept for certificates (`agent --cert`, the injector's `cert.NAME`): it signs CSRs under this CA (its name or id; repeatable) and reads or writes no value. `--for-env` narrows where it signs; no --for-path or --action

## roll secrets identities keys

Replace an identity's pinned keys (the cluster rotated its signing key); its id stays.

```text
roll secrets identities keys [OPTIONS] --jwks <FILE> <ID>
```

- `--jwks <FILE>`: The JWKS file (`-` for stdin): `kubectl get --raw /openid/v1/jwks`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets identities bootstrap

A bootstrap token for one machine of a machine identity (printed once): single-use, it lives minutes. On the machine, `ROLL_IDENTITY=ID ROLL_BOOTSTRAP_TOKEN=…` and `roll secrets agent` or `roll run` exchange it for a machine credential they keep and replace.

```text
roll secrets identities bootstrap [OPTIONS] <ID>
```

- `--minutes <MINUTES>`: How long it may wait to be exchanged, 1–60 minutes (default 10)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--allow-ip <ALLOW_IPS>`: Only from this address or CIDR (repeatable): it and the machine's credentials
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--credential-hours <CREDENTIAL_HOURS>`: How long each machine credential lives, 1–720 hours (default 24); the machine replaces it at half that
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets identities rm

Delete an identity; the tokens it gave out stop working.

```text
roll secrets identities rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets reach

Who and what can read this folder's values (or one key's): tokens and identities that reach it, untrusted code, syncs, shares and imports, and who read it in 30 days. A project admin's.

```text
roll secrets reach [OPTIONS] [KEY]
```

- `--cut-off`: Cut off everything listed (asks first unless --yes)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--why <WHY>`: Why (the incident): on every revoked token and in the audit log
- `--freeze`: With --cut-off: also freeze the folder (reads answer 423 to all but its admins)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--yes`: Don't ask before cutting off
- `--unfreeze`: Lift the folder's freeze

## roll secrets share

Hand a value to someone outside roll: a link that opens once (or `--views`) and expires. The value is encrypted here; the key is only in the link.

```text
roll secrets share [OPTIONS] [KEY]
```

- `[KEY]`: A secret of the environment (default: the value on stdin)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--views <VIEWS>`: [default: 1]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--ttl <TTL>`: How long the link lives: 30m, 12h, 7d [default: 24h]
- `--note <NOTE>`: What it is, for whoever opens it (never the value) [default: ""]
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets shares

The project's one-time shares (`--revoke ID` to revoke one).

```text
roll secrets shares [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--revoke <REVOKE>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets open

Open a share's link (or `<id>#<key>`) and print its value; it counts as one of its opens.

```text
roll secrets open [OPTIONS] <LINK>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets request

Ask someone outside roll to send values in: prints a link where they paste them, sealed in their browser; they land in this folder as a change (a change request where it needs approval). No keys: list the project's requests. `roll secrets requests` is change requests.

```text
roll secrets request [OPTIONS] [KEYS]...
```

- `[KEYS]...`: The keys to ask for
- `--note <NOTE>`: What to send and why, shown on the page (never a value) [default: ""]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--expires <EXPIRES>`: How long the link lives: 30m, 12h, 7d (at most 30d) [default: 7d]
- `--answers <ANSWERS>`: How many times it may be answered (each answer is a change) [default: 1]
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--cancel <CANCEL>`: Cancel a request instead (its link stops working)

## roll secrets imports ls

```text
roll secrets imports ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets imports add

Import `ENV` or `ENV:/folder` (after this folder's own keys, before its base).

```text
roll secrets imports add [OPTIONS] <FROM>
```

- `--from-project <FROM_PROJECT>`: A folder another project shares with this one (`roll secrets exports add` there)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets imports rm

```text
roll secrets imports rm [OPTIONS] <FROM>
```

- `--from-project <FROM_PROJECT>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets exports ls

```text
roll secrets exports ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets exports add

Share this folder with a project (an id); its admin then imports it.

```text
roll secrets exports add [OPTIONS] <PROJECT>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets exports rm

```text
roll secrets exports rm [OPTIONS] <PROJECT>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets health

Every finding in every environment, worst first: leaked, expired, missing, exposed, weak, expiring, stale, unread. Fails on an open one at `--fail-on`'s level or worse (serious: leaked, decoy used, expired, missing, exposed, in the browser); dismissed ones never fail.

```text
roll secrets health [OPTIONS]
```

- `--all`: Every project you can read, not only this one
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--code`: Also the keys no repository on the project's canvas mentions (roll code's search)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--fail-on <LEVEL>`: Fail on an open finding at this level or worse: critical (leaked, decoy used), serious (the default; also expired, missing, exposed, in the browser), warning (any), or never.
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets dismiss

Say a finding on Health isn't to fix, with a reason (audited): it stays listed, marked dismissed, and stops counting. A leak's holds for the value that leaked. `--reopen` takes it back. `--env` and `--path` name the finding's environment and folder (no `--env`: one of the project's own, such as a public repository's).

```text
roll secrets dismiss [OPTIONS] <ISSUE> <KEY>
```

- `<ISSUE>`: The finding's issue, as `roll secrets health` lists it (leaked, exposed, stale…)
- `<KEY>`: Its key (what health lists in the key column)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--reason <REASON>`: revoked (revoked where it was issued), false_positive, used_in_tests or wont_fix [possible values: revoked, false_positive, used_in_tests, wont_fix]
- `--comment <COMMENT>`: Why, in a line, for the audit log [default: ""]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--reopen`: Take a dismissal back: the finding counts again

## roll secrets insights

When each key was last read and changed, and which are stale or unused.

```text
roll secrets insights [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--unused`: Only keys not read in the last 90 days
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets events

What happened that someone acts on, in order (never values): a leaked value, a failing rotation or sync, a request waiting. `--follow` keeps reading as more happen.

```text
roll secrets events [OPTIONS]
```

- `--kinds <KINDS>`: Only these kinds, comma-separated (`secret.leaked,request.*`)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--env <ENV>`: Only this environment's
- `--after <AFTER>`: After this cursor (an earlier line's seq); from the start without it, from now with `--follow`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--follow`

## roll secrets audit

Who read and changed what (never values). `audit verify` checks it wasn't tampered with.

```text
roll secrets audit [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--key <KEY>`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--actor <ACTOR>`
- `--limit <LIMIT>`: [default: 50]
- `--format <FORMAT>`: Export instead: `csv` or `jsonl` (up to 10,000 rows)

## roll secrets audit verify

Walk the audit log's hash chain and check roll's signed digests: where it breaks, if it does (an edited row, a gap, rows cut from either end).

```text
roll secrets audit verify [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--since <SINCE>`: Only from the last digest before this time (RFC 3339 or a date)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--file <FILE>`: Check an export (`audit --format jsonl`) of the project (`-p`) on this machine instead, with nothing but roll's public keys
- `--jwks <JWKS>`: roll's digest keys, as saved earlier from `/v1/secrets/audit/jwks` and kept apart from roll: keys fetched from the server being checked would vouch for themselves.
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--allow-unsigned-tail`: With `--file`: exit 0 even when the last rows aren't signed by a digest yet. They're still reported as unsigned: the file alone can't vouch for them (compare a sink's copy)

## roll secrets audit key rotate

A new digest key signs now. With `--now --retire KID` (a key that may have leaked): KID is pulled too, its digests vouch for nothing again, and every project's log is signed under the new key at once.

```text
roll secrets audit key rotate [OPTIONS]
```

- `--now`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--retire <KID>`: The kid to pull
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets recover

Deleted projects whose secrets are still recoverable, or bring one back with its workspace project (its name or `prj_…` id).

```text
roll secrets recover [OPTIONS] [PROJECT]
```

- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets purge

Destroy the older values of a key for good (after a leak and a rotation). Says how many and asks for the environment's name first, unless --yes.

```text
roll secrets purge [OPTIONS] <KEY>
```

- `--before <BEFORE>`: Only versions before this one (default: every version but the current one)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--yes`: Don't ask (needed where there's no terminal to ask on)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets retention

How long old values are kept: a number of days, or `forever`. Shortening it asks for the project's name first, unless --yes: the next sweep destroys everything older.

```text
roll secrets retention [OPTIONS] <DAYS>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--yes`: Don't ask (needed where there's no terminal to ask on)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets leaks

What a leaked managed key does ("When a value leaks"): `managed` rotates it at once, with no grace; `off` reports it, with a Rotate button. With no argument, the current setting. Setting it is an admin's.

```text
roll secrets leaks [OPTIONS] [ROTATE]
```

- `[ROTATE]`: [possible values: managed, off]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets validity-checks

Whether credentials found in code (`roll secrets scan`, roll code's notices) are checked with their providers (GitHub, Stripe, Slack, OpenAI, Anthropic; roll's own tokens looked up; an AWS key's account read from its id): `on` or `off`. An admin's; it contacts each credential's provider.

```text
roll secrets validity-checks [OPTIONS] <STATE>
```

- `<STATE>`: [possible values: on, off]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
