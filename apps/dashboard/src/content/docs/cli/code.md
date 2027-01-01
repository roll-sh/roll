---
title: "roll clone, push, land and roll code"
description: "Every command for repositories on roll: working in a checkout, changes, the merge queue, reviews, releases and bots."
---

The 123 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll clone

Clone the default branch of a roll code repository (`owner/repo`), signed in as this CLI.

```text
roll clone [OPTIONS] <REPO> [DIR]
```

- `<REPO>`: owner/repo
- `[DIR]`: Where to (default: the repository's name)

## roll status

This checkout: its branch, how far it is from what's landed, what's uncommitted, and its change (state, checks, place in the merge queue).

```text
roll status [OPTIONS]
```

## roll commit

Commit: everything that changed (new files too), the paths given, or what's staged.

```text
roll commit [OPTIONS] --message <MESSAGE> [PATHS]...
```

- `[PATHS]...`: Only these paths (default: what's staged, else everything that changed)
- `-m, --message <MESSAGE>`
- `--author <AUTHOR>`: `Name <email>`

## roll push

Send this branch's commits: the default branch lands (even from a stale base), any other branch opens or revises its change. Exits 2 on a conflict.

```text
roll push [OPTIONS]
```

- `-f, --force`: Replace the branch on roll when it isn't an ancestor of this one (after a rebase): only if roll's is still what this checkout last fetched. Never the default branch

## roll pull

Fetch, then rebase this branch's commits onto what roll has, keeping uncommitted work.

```text
roll pull [OPTIONS]
```

## roll land

Land this branch's change, a change (`chg_…`, `owner/repo#N`), or files with no checkout (`-R owner/repo -m … files`). On a queue repo it queues. Exits 2 on a conflict.

```text
roll land [OPTIONS] [CHANGE | FILES]...
```

- `-R, --repo <REPO>`: Land files on this repository with no checkout: `-R owner/repo -m … files`
- `--base <BASE>`: Revision the edits were made against (ref, cs_… or git commit). Conflicts are detected against it, so pass what you read. `roll land` without it writes onto the head as it is
- `-m, --message <MESSAGE>`
- `--author <AUTHOR>`: `Name <email>`
- `--delete <PATH>`: Delete this repo path (repeatable)
- `--stdin-json`: Read a JSON files map (`{"path": {"content": …}}`) from stdin, or a whole request body (`{"base", "message", "files"}`)
- `--ref <TARGET>`: With -R: the ref to land on (default: the repository's default branch)
- `--bypass`: Land around the merge queue (admin token; recorded in the audit log)

## roll log

First-parent history: this checkout's (git's own), or `owner/repo[@rev] [path]` from roll.

```text
roll log [OPTIONS] [ARGS]...
```

- `[ARGS]...`: `owner/repo[@rev] [path]`, or in a checkout `[path]`
- `-R, --repo <REPO>`: Read this repository from roll: `-R owner/repo[@rev]`
- `-n, --limit <LIMIT>`

## roll show

A commit and its diff: this checkout's (git's own), or `owner/repo <changeset>` from roll.

```text
roll show [OPTIONS] [ARGS]...
```

- `[ARGS]...`: `owner/repo <changeset>`, or in a checkout a revision (default: HEAD; a `cs_…` is roll's)
- `-R, --repo <REPO>`: Read this repository from roll: `-R owner/repo`

## roll diff

What's changed in this checkout: `git diff`, with its arguments.

```text
roll diff [OPTIONS] [ARGS]...
```

- `[ARGS]...`: git diff's own arguments (`--staged`, a revision, `-- path`)

## roll change list

List changes.

```text
roll change list [OPTIONS] <REPO>
```

- `--state <STATE>`: open, queued, landed, conflict or closed

## roll change create

Open a change from an existing changeset or from files.

```text
roll change create [OPTIONS] --title <TITLE> <REPO> [FILES]...
```

- `[FILES]...`: Local files: `path` (same path in the repo) or `local=repo/path`
- `-t, --title <TITLE>`
- `--body <BODY>`
- `--changeset <CHANGESET>`
- `--work <WORK>`: Work item this change resolves (wi_… or its number)
- `--base <BASE>`: Revision the edits were made against (ref, cs_… or git commit). Conflicts are detected against it, so pass what you read. `roll land` without it writes onto the head as it is
- `-m, --message <MESSAGE>`
- `--author <AUTHOR>`: `Name <email>`
- `--delete <PATH>`: Delete this repo path (repeatable)
- `--stdin-json`: Read a JSON files map (`{"path": {"content": …}}`) from stdin, or a whole request body (`{"base", "message", "files"}`)

## roll change show

Show a change: state, checks, preview.

```text
roll change show [OPTIONS] <CHANGE>
```

## roll change revise

Push a new revision.

```text
roll change revise [OPTIONS] <CHANGE> [FILES]...
```

- `[FILES]...`: Local files: `path` (same path in the repo) or `local=repo/path`
- `--changeset <CHANGESET>`
- `--base <BASE>`: Revision the edits were made against (ref, cs_… or git commit). Conflicts are detected against it, so pass what you read. `roll land` without it writes onto the head as it is
- `-m, --message <MESSAGE>`
- `--author <AUTHOR>`: `Name <email>`
- `--delete <PATH>`: Delete this repo path (repeatable)
- `--stdin-json`: Read a JSON files map (`{"path": {"content": …}}`) from stdin, or a whole request body (`{"base", "message", "files"}`)

## roll change land

Land a change (on a queue repo: queue it). Exits 2 on conflict.

```text
roll change land [OPTIONS] <CHANGE>
```

- `--bypass`: Land around the merge queue (admin token; recorded in the audit log)

## roll change enqueue

Put a change in the merge queue.

```text
roll change enqueue [OPTIONS] <CHANGE>
```

- `--urgent`: Jump ahead of normal changes (still behind the batch being tested)

## roll change dequeue

Take a change out of the merge queue.

```text
roll change dequeue [OPTIONS] <CHANGE>
```

## roll change approve

Approve running an untrusted change's current head (checks, preview, queue).

```text
roll change approve [OPTIONS] <CHANGE>
```

## roll change draft

Mark a change as a draft: it can't be queued or landed.

```text
roll change draft [OPTIONS] <CHANGE>
```

## roll change ready

Mark a draft ready.

```text
roll change ready [OPTIONS] <CHANGE>
```

## roll change close

Close a change without landing it.

```text
roll change close [OPTIONS] <CHANGE>
```

## roll code owners

List owners (users and organisations), or create one.

```text
roll code owners [OPTIONS] [COMMAND]
```

## roll code owners create

Claim an owner name.

```text
roll code owners create [OPTIONS] <NAME>
```

- `--org`: An organisation
- `--user`: A user (the default)
- `--display-name <DISPLAY_NAME>`

## roll code name

Check whether an owner name is available.

```text
roll code name [OPTIONS] <NAME>
```

## roll code repos

List repositories.

```text
roll code repos [OPTIONS]
```

- `--owner <OWNER>`

## roll code create

Create a repository: natively on roll, or connected to GitHub (`--github`), another host through an owner's connection (`--host … --path …`), or any git remote (`--remote`).

```text
roll code create [OPTIONS] <REPO>
```

- `<REPO>`: owner/name
- `--private`
- `-d, --description <DESCRIPTION>`
- `--default-branch <DEFAULT_BRANCH>`
- `--github <GITHUB>`: Connect to this GitHub repository (owner/name) instead of creating it natively
- `--installation <INSTALLATION>`: GitHub App installation id that can see the repository
- `--host <HOST>`: Connect through this host connection (`hc_…`, `roll code hosts list`)
- `--path <PATH>`: The repository's path on the connection's host (`group/sub/project`)
- `--remote <REMOTE>`: Connect to any git remote over HTTPS (`https://git.example.com/acme/app.git`). A token, if it needs one, comes from `ROLL_HOST_TOKEN`, never the command line
- `--username <USERNAME>`: The remote's username, sent with `ROLL_HOST_TOKEN`

## roll code reconnect

Connect a repository to its host again: through another of the owner's connections (`--host`), the one it has, or, for a plain remote, with a new token from `ROLL_HOST_TOKEN`.

```text
roll code reconnect [OPTIONS] <REPO>
```

- `<REPO>`: owner/name
- `--host <HOST>`: The host connection (`hc_…`) to go through now
- `--username <USERNAME>`: A plain remote's username, sent with `ROLL_HOST_TOKEN`

## roll code hosts

The hosts roll code connects to (no subcommand), and an owner's connections to them.

```text
roll code hosts [OPTIONS] [COMMAND]
```

## roll code hosts list

An owner's connections and the repos connected through each (never their tokens).

```text
roll code hosts list [OPTIONS] <OWNER>
```

## roll code hosts add

Connect an owner to a host with a token of theirs, checked with the host first.

```text
roll code hosts add [OPTIONS] <OWNER> <KIND>
```

- `<KIND>`: gitlab, bitbucket, bitbucket-dc (Bitbucket Data Center), gitea or azure
- `--base-url <BASE_URL>`: The host's web address (default its public one; required for gitea, bitbucket-dc and azure)
- `--scheme <SCHEME>`: How the host takes the token, in its words (gitlab: access or oauth; bitbucket: access or api)
- `--username <USERNAME>`: The account's username or email, where the host needs one (bitbucket; bitbucket-dc: a personal token's username, for git)
- `--workspace <WORKSPACE>`: Bitbucket's workspace
- `--label <LABEL>`

## roll code hosts remove

Forget a connection: repos connected through it stay, disconnected.

```text
roll code hosts remove [OPTIONS] <OWNER> <ID>
```

## roll code hosts token

Replace a connection's token in place (one the host refused, or rotated): it must act as the same account, and its repos stay connected.

```text
roll code hosts token [OPTIONS] <OWNER> <ID>
```

- `--username <USERNAME>`: The account's username or email, where the host needs one (default: the connection's)
- `--scheme <SCHEME>`: How the host takes the token, in its words (default: the connection's)

## roll code hosts repos

What a connection reaches, for `roll code create --host`.

```text
roll code hosts repos [OPTIONS] <OWNER> <ID>
```

- `--search <SEARCH>`

## roll code repo

Show a repository: head, stats, clone URL, GitHub link.

```text
roll code repo [OPTIONS] <REPO>
```

## roll code rename

Rename a repository (the old name keeps redirecting).

```text
roll code rename [OPTIONS] <REPO> <NAME>
```

## roll code delete

Delete a repository and all its history.

```text
roll code delete [OPTIONS] <REPO>
```

- `-y, --yes`: Don't ask for confirmation

## roll code ls

List a directory: `owner/repo[@rev] [path]`.

```text
roll code ls [OPTIONS] <REPO> [PATH]
```

- `[PATH]`: [default: ""]

## roll code cat

Print a file: `owner/repo[@rev] path`.

```text
roll code cat [OPTIONS] <REPO> <PATH>
```

## roll code check

Report a check on a change: queued, running, success, failure, cancelled or skipped.

```text
roll code check [OPTIONS] <CHANGE> <NAME> <STATUS>
```

- `<CHANGE>`: chg_… or owner/repo#number
- `--url <URL>`
- `--summary <SUMMARY>`

## roll code work list

List work items.

```text
roll code work list [OPTIONS] <REPO>
```

- `--state <STATE>`: open, claimed, review, done or closed
- `--label <LABEL>`

## roll code work create

Create a work item.

```text
roll code work create [OPTIONS] <REPO> <TITLE>
```

- `--body <BODY>`
- `--label <LABELS>`: Label (repeatable)
- `-p, --priority <PRIORITY>`: 0 = P0 (most urgent) … 3

## roll code work claim

Claim the most urgent open item and hold a lease on it. Prints its id; exits 3 when there's no work, so `while id=$(roll code work claim …); do …; done` drains the queue.

```text
roll code work claim [OPTIONS] --agent <AGENT> <REPO>
```

- `--agent <AGENT>`
- `--label <LABELS>`: Only items with this label (repeatable)
- `--lease <LEASE>`: Lease length in seconds; renew with `heartbeat` [default: 600]

## roll code work show

Show a work item.

```text
roll code work show [OPTIONS] <ITEM>
```

## roll code work heartbeat

Renew the lease.

```text
roll code work heartbeat [OPTIONS] <ITEM>
```

- `--agent <AGENT>`

## roll code work release

Give the item back to the queue.

```text
roll code work release [OPTIONS] <ITEM>
```

- `--agent <AGENT>`

## roll code work complete

Mark the item done.

```text
roll code work complete [OPTIONS] <ITEM>
```

- `--agent <AGENT>`

## roll code watch

Follow a repository's events: one line per landing.

```text
roll code watch [OPTIONS] <REPO>
```

## roll code queue

The merge queue: show it (`--watch` to follow it), or pause and resume it.

```text
roll code queue [OPTIONS] [REPO]
```

- `[REPO]`: owner/repo
- `--watch`: Keep following the queue's events after showing it

## roll code queue pause

Stop starting new batches (the one being tested finishes).

```text
roll code queue pause [OPTIONS] <REPO>
```

## roll code queue resume

```text
roll code queue resume [OPTIONS] <REPO>
```

## roll code token create

Create a token for an owner (shown once). Use it as `ROLL_CODE_TOKEN` or as the git password.

```text
roll code token create [OPTIONS] <OWNER> <NAME>
```

## roll code token list

An owner's tokens: id, name, prefix, created and last used (never the secrets).

```text
roll code token list [OPTIONS] <OWNER>
```

## roll code token revoke

Revoke a token by id: it stops working at once (API, git, MCP).

```text
roll code token revoke [OPTIONS] <OWNER> <ID>
```

## roll code review

A change's reviews: status (default), approve, request-changes, comment, dismiss <review>, request <reviewer>.

```text
roll code review [OPTIONS] <CHANGE> [ACTION] [TARGET]
```

- `<CHANGE>`: chg_… or owner/repo#number
- `[ACTION]`: status (default), approve, request-changes, comment, dismiss <review>, request <reviewer>
- `[TARGET]`: The review to dismiss, or the reviewer to request (@name, agent:name, app:name, roll)
- `-m, --message <MESSAGE>`: The review's body (or the dismissal's reason)
- `--comment <COMMENTS>`: An inline comment: `path:line=text` or `path:start-end=text` (repeatable; `old:path:…` comments on the version the change replaces)
- `--required`: A requested review must be given before the change can land
- `--agent <AGENT>`
- `--ai`: Ask roll's own reviewer for a review now
- `--mode <MODE>`: With --ai: auto (default), standard, deep or max
- `--full`: With --ai: the whole change, not just what changed since roll's last review

## roll code release list

A repo's releases, newest first (drafts too, for its writers).

```text
roll code release list [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo

## roll code release view

One release (by tag, or `latest`) and its files.

```text
roll code release view [OPTIONS] <REPO> <TAG>
```

## roll code release create

Make a release of a tag, with files. A tag that doesn't exist is made at `--target` (the default branch) when the release is published.

```text
roll code release create [OPTIONS] <REPO> <TAG> [FILES]...
```

- `[FILES]...`: Files to upload to it. It's published only once they're all up
- `-t, --title <TITLE>`: The title (the tag when none)
- `-n, --notes <NOTES>`: The notes, in markdown
- `-F, --notes-file <NOTES_FILE>`: The notes from a file (`-` for stdin)
- `--target <TARGET>`: Where a new tag is made: a branch, tag or changeset
- `--draft`
- `--prerelease`
- `--generate-notes`: Notes as GitHub generates them (what landed since the previous release), after any given

## roll code release publish

Publish a draft release (its tag is made then, if it doesn't exist).

```text
roll code release publish [OPTIONS] <REPO> <TAG>
```

## roll code release upload

Upload files to a release (by tag).

```text
roll code release upload [OPTIONS] <REPO> <TAG> <FILES>...
```

- `--clobber`: Replace a file of the same name: the new one goes up first, then takes its place

## roll code release download

Download a release's files (all, or those `--pattern` matches; `*` is any run of characters), each checked against its SHA-256.

```text
roll code release download [OPTIONS] <REPO> [TAG]
```

- `[TAG]`: The release's tag (the latest when none)
- `-p, --pattern <PATTERN>`
- `-D, --dir <DIR>`: Where to save them [default: .]
- `--clobber`: Replace a file that's already there

## roll code release delete

Delete a release (its tag stays) and its files.

```text
roll code release delete [OPTIONS] <REPO> <TAG>
```

- `-y, --yes`: Don't ask for confirmation

## roll code release delete-file

Delete one file of a release.

```text
roll code release delete-file [OPTIONS] <REPO> <TAG> <NAME>
```

## roll code thread list

A change's threads.

```text
roll code thread list [OPTIONS] <CHANGE>
```

- `--open`: Only unresolved ones

## roll code thread open

Open a thread on lines of a file.

```text
roll code thread open [OPTIONS] --path <PATH> --line <LINE> --message <MESSAGE> <CHANGE>
```

- `--path <PATH>`
- `--line <LINE>`
- `--start-line <START_LINE>`
- `--side <SIDE>`: new (the change's version, default) or old
- `-m, --message <MESSAGE>`
- `--agent <AGENT>`

## roll code thread reply

Reply in a thread.

```text
roll code thread reply [OPTIONS] --message <MESSAGE> <THREAD>
```

- `-m, --message <MESSAGE>`
- `--agent <AGENT>`

## roll code thread resolve

```text
roll code thread resolve [OPTIONS] <THREAD>
```

- `--agent <AGENT>`

## roll code thread unresolve

```text
roll code thread unresolve [OPTIONS] <THREAD>
```

- `--agent <AGENT>`

## roll code thread apply

Apply a thread's ```suggestion: a new revision of the change.

```text
roll code thread apply [OPTIONS] <THREAD>
```

- `--comment <COMMENT>`: Which comment's suggestion (default: the latest)
- `--agent <AGENT>`

## roll code review-settings

A repository's review rules (`--set key=value` to change them).

```text
roll code review-settings [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo
- `--set <SET>`

## roll code review-apps list

An owner's review apps.

```text
roll code review-apps list [OPTIONS] <OWNER>
```

## roll code review-apps create

Register an app; prints its token and signing secret (shown once).

```text
roll code review-apps create [OPTIONS] --url <URL> <OWNER> <NAME>
```

- `--url <URL>`
- `--event <EVENTS>`: change.opened, change.revised, thread.comment, review.requested (repeatable)
- `--repo <REPOS>`: Only these repos (repeatable; default: all of the owner's)
- `--required`: Every change needs its review before it can land

## roll code review-apps show

```text
roll code review-apps show [OPTIONS] <APP>
```

## roll code review-apps update

```text
roll code review-apps update [OPTIONS] <APP>
```

- `--url <URL>`
- `--event <EVENTS>`
- `--repo <REPOS>`
- `--required <REQUIRED>`: [possible values: true, false]
- `--active <ACTIVE>`: [possible values: true, false]

## roll code review-apps delete

```text
roll code review-apps delete [OPTIONS] <APP>
```

## roll code review-apps rotate

New token and secret; the old ones stop working.

```text
roll code review-apps rotate [OPTIONS] <APP>
```

## roll code review-apps deliveries

Recent webhook deliveries.

```text
roll code review-apps deliveries [OPTIONS] <APP>
```

## roll code review-apps redeliver

```text
roll code review-apps redeliver [OPTIONS] <APP> <DELIVERY>
```

## roll code reviewer

roll's own reviewer for a repository: show it, or change its settings.

```text
roll code reviewer [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo
- `--enable`
- `--disable`
- `--mode <MODE>`: auto, standard, deep or max
- `--speed <SPEED>`: fast, balanced or thorough
- `--set <SET>`: Any other setting: `--set required=true`, `--set 'ignore=["*.lock"]'`

## roll code usage

What roll's reviewer cost an owner this month (or `--month YYYY-MM`).

```text
roll code usage [OPTIONS] <OWNER>
```

- `--month <MONTH>`

## roll code billing

An owner's monthly AI review cap: `--cap 50` (or `none`), `--on-cap pause|byok_fallback|standard_only`.

```text
roll code billing [OPTIONS] <OWNER>
```

- `--cap <CAP>`
- `--on-cap <ON_CAP>`

## roll code provider set

Use your own key for the owner's reviews (bring your own key).

```text
roll code provider set [OPTIONS] --api-key <API_KEY> <OWNER>
```

- `--provider <PROVIDER>`: anthropic (default) or openai_compatible [default: anthropic]
- `--base-url <BASE_URL>`: The endpoint (required for openai_compatible)
- `--model <MODEL>`
- `--secondary-model <SECONDARY_MODEL>`

## roll code provider show

The owner's provider (the key's last 4 characters only).

```text
roll code provider show [OPTIONS] <OWNER>
```

## roll code provider clear

Go back to roll's hosted reviewer.

```text
roll code provider clear [OPTIONS] <OWNER>
```

## roll code learnings list

What the team told roll's reviewer.

```text
roll code learnings list [OPTIONS] <REPO>
```

## roll code learnings add

Teach it something.

```text
roll code learnings add [OPTIONS] <REPO> <TEXT>
```

- `--path <PATH>`: Only for files matching this glob

## roll code learnings rm

Forget a learning.

```text
roll code learnings rm [OPTIONS] <REPO> <ID>
```

## roll code webhooks list

A repository's webhooks.

```text
roll code webhooks list [OPTIONS] <REPO>
```

## roll code webhooks create

Add a webhook. Prints the signing secret once when roll generates it.

```text
roll code webhooks create [OPTIONS] <REPO> <URL>
```

- `--event <EVENTS>`: Events (repeat, or `*` for all): landed, change, review, thread, check, queue, work, preview, push, budget, masking, comment. Default: landed
- `--secret <SECRET>`: Your own signing secret (16–200 characters) instead of a generated one
- `--inactive`: Create it paused

## roll code webhooks update

Change a webhook's URL, events, secret or whether it's active.

```text
roll code webhooks update [OPTIONS] <REPO> <ID>
```

- `--url <URL>`
- `--event <EVENTS>`
- `--secret <SECRET>`
- `--resume`
- `--pause`

## roll code webhooks delete

Remove a webhook.

```text
roll code webhooks delete [OPTIONS] <REPO> <ID>
```

## roll code webhooks ping

Send it a `ping`.

```text
roll code webhooks ping [OPTIONS] <REPO> <ID>
```

## roll code webhooks deliveries

Its last deliveries: event, state, attempts, last status and response.

```text
roll code webhooks deliveries [OPTIONS] <REPO> <ID>
```

## roll code webhooks redeliver

Send a delivery again.

```text
roll code webhooks redeliver [OPTIONS] <REPO> <ID> <DELIVERY>
```

## roll code bot list

An owner's bots: what each is doing and where it runs.

```text
roll code bot list [OPTIONS] <OWNER>
```

## roll code bot create

Make a bot (an org's admins; a person makes their own).

```text
roll code bot create [OPTIONS] <BOT>
```

- `<BOT>`: owner/handle
- `--name <NAME>`: The name people see (default: the handle)
- `--role <ROLE>`: One line on what it's for
- `--provider <PROVIDER>`: The agent CLI it runs: claude, codex… [default: claude]
- `--model <MODEL>`
- `--home <HOME>`: Where it runs: `sandbox`, `sandbox:<small|medium|large>` or `machine:<id>` [default: sandbox]
- `--repo <REPOS>`: Limit access to `owner/repo` (write) or `owner/repo:read`. Repeat. Defaults to Full access
- `--no-repos`: Start with no repositories
- `--instructions <INSTRUCTIONS>`: Its instructions
- `--instructions-file <INSTRUCTIONS_FILE>`: Its instructions from a file (`-` for stdin)
- `--members-only`: Only the owner's members see it (default: public)

## roll code bot show

A bot: its settings and access.

```text
roll code bot show [OPTIONS] <BOT>
```

- `<BOT>`: owner/handle

## roll code bot edit

Change a bot. `--repo` replaces its access with the repos given.

```text
roll code bot edit [OPTIONS] <BOT>
```

- `<BOT>`: owner/handle
- `--handle <HANDLE>`: A new handle
- `--name <NAME>`
- `--role <ROLE>`
- `--provider <PROVIDER>`
- `--model <MODEL>`
- `--home <HOME>`: `sandbox`, `sandbox:<size>` or `machine:<id>`
- `--repo <REPOS>`
- `--full-access`: Follow current and future repositories within each asker's permissions
- `--no-repos`: Remove access to all repositories
- `--allow <ALLOW>`: A bot that may summon it (`owner/handle`). Repeat; replaces the list
- `--public`
- `--members-only`

## roll code bot delete

Delete a bot: stops its sessions and revokes its tokens; its audit stays.

```text
roll code bot delete [OPTIONS] <BOT>
```

- `<BOT>`: owner/handle

## roll code bot ask

Ask a bot something: in your chat with it, or on a change or an issue (its open session there gets the message). Follows the turn until it ends and prints its answer.

```text
roll code bot ask [OPTIONS] <BOT> <MESSAGE>
```

- `<BOT>`: owner/handle
- `--change <CHANGE>`: A change: its id or `owner/repo#N`
- `--work <WORK>`: An issue: its id or `owner/repo#N`
- `--model <MODEL>`
- `--no-wait`: Print the session (or chat) and return without following the turn

## roll code bot sessions

A bot's work on changes and issues, newest first (your chat is `ask`'s).

```text
roll code bot sessions [OPTIONS] <BOT>
```

- `<BOT>`: owner/handle
- `--open`: Only the open ones

## roll code bot stop

Stop a session (or, with none, your chat): its running turn is interrupted, and it says what it kept.

```text
roll code bot stop [OPTIONS] <BOT> [SESSION]
```

- `<BOT>`: owner/handle
- `[SESSION]`: The session (`bss_…`); without one, your chat

## roll code bot estop

Emergency stop: every open session of a bot (`owner/handle`) or of all an owner's bots (`owner`) stops, and no new turn starts until it's off. Any member pulls it; only an admin turns it off (`--off`).

```text
roll code bot estop [OPTIONS] <TARGET>
```

- `<TARGET>`: owner/handle, or owner
- `--off`: Turn it off

## roll code bot instructions

A bot's instructions: prints them, or puts a new revision (`--edit` opens $EDITOR).

```text
roll code bot instructions [OPTIONS] <BOT>
```

- `<BOT>`: owner/handle
- `--edit`: Edit them in $EDITOR and save a new revision
- `--file <FILE>`: Save a new revision from a file (`-` for stdin)

## roll code bot memory

What a bot remembers, newest first; `rm` forgets one, `add` adds one.

```text
roll code bot memory [OPTIONS] <BOT> [COMMAND]
```

- `<BOT>`: owner/handle
- `--repo <REPO>`: Only this repo's (`owner/repo`)

## roll code bot memory rm

Forget one (`bmm_…`).

```text
roll code bot memory <BOT> rm [OPTIONS] <ID>
```

## roll code bot memory add

Add a note (its admins).

```text
roll code bot memory <BOT> add [OPTIONS] <TEXT>
```

- `--repo <REPO>`: The repo it's about (`owner/repo`); everywhere without

## roll code bot schedule

A bot's scheduled asks: its schedules by default. Each run is an unattended turn within the rights of the person who set it up, checked every time it runs.

```text
roll code bot schedule [OPTIONS] <BOT> [COMMAND]
```

- `<BOT>`: owner/handle

## roll code bot schedule add

Ask the bot `message` on a cron schedule (five fields, at least 15 minutes apart), e.g. `add "0 9 * * 1-5" "triage new issues"`.

```text
roll code bot schedule <BOT> add [OPTIONS] <CRON> <MESSAGE>
```

- `--timezone <TIMEZONE>`: An IANA timezone the cron reads in (default UTC)

## roll code bot schedule edit

Change one (`bsc_…`): you become the person it runs for.

```text
roll code bot schedule <BOT> edit [OPTIONS] <ID>
```

- `--cron <CRON>`
- `--message <MESSAGE>`
- `--timezone <TIMEZONE>`
- `--enabled <ENABLED>`: Turn it on (`true`) or off (`false`) [possible values: true, false]

## roll code bot schedule rm

Remove one (`bsc_…`).

```text
roll code bot schedule <BOT> rm [OPTIONS] <ID>
```

## roll code bot schedule run

Run one now (`bsc_…`): a turn in your chat with the bot; prints it.

```text
roll code bot schedule <BOT> run [OPTIONS] <ID>
```

## roll code bot settings

An owner's bot settings: how its bots pay, and its rules. `--set key=value` changes one (its admins), e.g. `--set default_credential=endpoint --set default_endpoint=ep`.

```text
roll code bot settings [OPTIONS] <OWNER>
```

- `--set <KEY=VALUE>`

## roll code bot pool

An org's pool of its members' subscriptions for its bots: its status by default.

```text
roll code bot pool [OPTIONS] <OWNER> [COMMAND]
```

## roll code bot pool status

The pool and its accounts (an admin sees every account, a member their own).

```text
roll code bot pool <OWNER> status [OPTIONS]
```

## roll code bot pool create

Set the pool up on one of the org's machines, whose config.toml names the proxy, or one of its sandboxes, whose image carries it (its admins).

```text
roll code bot pool <OWNER> create [OPTIONS] --machine <MACHINE>
```

- `--machine <MACHINE>`: The machine's id (a sandbox's machine too)

## roll code bot pool add

Add your own account (claude, codex or antigravity). Sign in at the link it prints, then paste the address the provider sends you to: it isn't shown, and it's sealed to the pool's machine before it leaves this one.

```text
roll code bot pool <OWNER> add [OPTIONS] <PROVIDER>
```

## roll code bot pool remove

Take an account out of the pool (`pac_…`): the pool's machine deletes its sign-in.

```text
roll code bot pool <OWNER> remove [OPTIONS] <ID>
```

## roll code bot pool cap

Lend at most `percent` of each of your account's windows to the pool (1 to 100).

```text
roll code bot pool <OWNER> cap [OPTIONS] <ID> <PERCENT>
```

## roll code status

Post a commit status for external CI (`roll code status <repo> <rev> success --context ci`), or show a commit's statuses (`roll code status <repo> <rev>`).

```text
roll code status [OPTIONS] <REPO> <REV> [STATE]
```

- `<REPO>`: owner/repo
- `<REV>`: A git commit, changeset or branch
- `[STATE]`: pending, success, failure or error; leave out to show the commit's statuses
- `--context <CONTEXT>`
- `--url <URL>`
- `--description <DESCRIPTION>`

## roll code blame

Who last changed each line of a file: `owner/repo[@rev] path`.

```text
roll code blame [OPTIONS] <REPO> <PATH>
```

## roll code jobs

roll's AI review jobs for a change, with their stage and progress.

```text
roll code jobs [OPTIONS] <CHANGE>
```

- `<CHANGE>`: chg_… or owner/repo#number

## roll code queued

What `roll land` and `roll change create` queued on a repo's host while roll was unreachable (each lands through roll, or opens its change, once roll is back).

```text
roll code queued [OPTIONS]
```

## roll code green

The default branch's newest commit where everything passed, and where new work starts: the head, or that commit while the branch is broken.

```text
roll code green [OPTIONS] <REPO>
```

- `<REPO>`: owner/repo
- `--start`: Print only the git commit to start from (`git switch -c fix $(roll code green acme/web --start)`)

## roll code search

Search a repository's code (default branch).

```text
roll code search [OPTIONS] <REPO> <QUERY>
```

- `<REPO>`: owner/repo, or owner/repo@rev to search a change's head or a branch
- `--regex`
- `--case`: Case-sensitive
- `--path <PATH>`: Only files matching this glob
- `-n, --limit <LIMIT>`: [default: 100]
- `--after <AFTER>`: Go on where an earlier search stopped (it says where)
