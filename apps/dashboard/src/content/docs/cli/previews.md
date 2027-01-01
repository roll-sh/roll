---
title: "roll preview"
description: "Every command for preview environments: make one, open it, share it, read its logs and delete it."
---

The 42 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll preview list

List previews, newest first.

```text
roll preview list [OPTIONS]
```

- `-p, --project <PROJECT>`: A workspace project (id or name)
- `--state <STATE>`: Only previews in this state (ready, sleeping, failed, …)
- `--notes [<NOTES>]`: Only previews with open notes on their pages (`--notes unanswered`: with notes nobody has answered) [possible values: open, unanswered]

## roll preview show

Show a preview: services and their URLs, data branches, cost.

```text
roll preview show [OPTIONS] <PREVIEW>
```

## roll preview create

Preview a branch (or a change) of one of the project's repos.

```text
roll preview create [OPTIONS] --project <PROJECT> --repo <REPO>
```

- `-p, --project <PROJECT>`
- `-r, --repo <REPO>`: `owner/name`
- `-b, --branch <BRANCH>`
- `--change <CHANGE>`: A change id (`chg_…`)
- `--page <PAGE>`: The page it's about (`/checkout`; `/` for none): where `roll preview open` and the pull request's link land, and the page its screenshots take first. Also sets it on the preview the branch or change already has
- `--wait`: Then wait until it's ready (as `roll preview wait`)
- `--timeout <TIMEOUT>`: With --wait: give up after this many seconds (exit 1) [default: 600]

## roll preview up

Preview this checkout's working tree as it is, uncommitted changes included (what `.gitignore` leaves out stays out): it's committed on the side (your index, HEAD, branches and files are left alone), pushed to `preview/<you>/<name>` in roll code with this CLI's credentials (forced: a run again moves that branch, and only that branch), then that branch's preview is made (or reused), waited for, and its URL printed.

```text
roll preview up [OPTIONS]
```

- `-p, --project <PROJECT>`: A workspace project (id or name); default: the one project the repo is on
- `-r, --repo <REPO>`: `owner/name`; default: the repo a remote of this checkout points at (its roll clone URL)
- `-n, --name <NAME>`: The branch's last part; default: the checked-out branch's name, or `local`
- `--no-wait`: Don't wait until it's ready: print the preview as it is now
- `--timeout <TIMEOUT>`: Give up waiting after this many seconds (exit 1) [default: 600]
- `--force`: Push untracked files over 50 MB, or named like a secret (`.env`, `.env.local`, a private key), too (refused without it)

## roll preview down

Delete what `roll preview up` made: the preview of `preview/<you>/<name>` and that branch.

```text
roll preview down [OPTIONS]
```

- `-n, --name <NAME>`: As `up`'s: default, the checked-out branch's name, or `local`
- `-r, --repo <REPO>`: `owner/name`; default: as `up` finds it

## roll preview wait

Wait until a preview is ready, then print its first service's URL (or --service's), for a CI step to test against: exit 1 if it fails, is deleted or isn't ready within --timeout. `--change chg_…` waits for that change's preview, which may not exist yet.

```text
roll preview wait [OPTIONS] [PREVIEW]
```

- `[PREVIEW]`: A preview id (`pv_…`), or nothing with --change
- `--change <CHANGE>`
- `-s, --service <SERVICE>`
- `--timeout <TIMEOUT>`: [default: 600]

## roll preview rm

Delete a preview: its services, its secrets environment and its data branches.

```text
roll preview rm [OPTIONS] <PREVIEW>
```

## roll preview sleep

Stop its services now (the next request wakes them).

```text
roll preview sleep [OPTIONS] <PREVIEW>
```

## roll preview wake

Start its services now.

```text
roll preview wake [OPTIONS] <PREVIEW>
```

## roll preview refresh

Redeploy whatever isn't at the revision it should run.

```text
roll preview refresh [OPTIONS] <PREVIEW>
```

## roll preview start-push

Start an earlier push it no longer keeps again (`show`'s "gone" ones): kept in place of the oldest kept push of its service, its link starting it on the next request. At most once a minute a preview.

```text
roll preview start-push [OPTIONS] <PREVIEW> <REVISION>
```

- `<REVISION>`: The push's revision (`cs_…`, as `show` lists it)
- `--service <SERVICE>`: Which service's push, when several went at that revision

## roll preview keep

Keep it past its TTL for a while (7 days unless --hours; at most 720); --release lets its rules decide again. A landed or closed change still ends it.

```text
roll preview keep [OPTIONS] <PREVIEW>
```

- `--hours <HOURS>`: [default: 168]
- `--release`

## roll preview accept

Accept how a change's pages look at its latest screenshot (the `roll/visual` status, `github.visual_review`): every page, --page one of `checks.pages`, or --first the first page only. A push asks again about the pages it changes.

```text
roll preview accept [OPTIONS] <PREVIEW>
```

- `--page <PAGE>`
- `--first`
- `--group <GROUP>`: Every page changed the same way (`visual_review.pages[].group`)

## roll preview refuse

Refuse how a change's pages look at its latest screenshot (Chromatic's Deny): every page, --page one, --first the first page, or --group those changed the same way. Its visual review fails until a new push, or until someone accepts them.

```text
roll preview refuse [OPTIONS] <PREVIEW>
```

- `--reason <REASON>`: Why (one line, 200 characters at most) [default: ""]
- `--page <PAGE>`
- `--first`
- `--group <GROUP>`

## roll preview screenshot

Save its screenshot (a PNG) to --out: the first page, --page another of `checks.pages`, --phone at a phone's width, --base the default branch's it was compared with, --previous the one before, or --diff base|previous where it differs from those.

```text
roll preview screenshot [OPTIONS] --out <OUT> <PREVIEW>
```

- `-o, --out <OUT>`
- `--page <PAGE>`
- `--phone`
- `--base`
- `--previous`
- `--diff <DIFF>`: [possible values: base, previous]

## roll preview share

A link for someone outside the team, open for --hours (24 unless said; at most 720); the link is printed once. --label says who it's for; with --notes its visitors may leave notes on the pages (as guests, with a name). --list shows them, --revoke ends one.

```text
roll preview share [OPTIONS] <PREVIEW>
```

- `--hours <HOURS>`: [default: 24]
- `--label <LABEL>`: [default: ""]
- `--notes`
- `--list`
- `--revoke <REVOKE>`

## roll preview webhook

A URL into a private preview for a webhook (Stripe's, GitHub's): requests to exactly PATH of its first service get past its privacy, its token in the URL's query, for the preview's life. Printed once. --label says what it's for; --list shows them, --revoke ends one.

```text
roll preview webhook [OPTIONS] <PREVIEW> [PATH]
```

- `--label <LABEL>`: [default: ""]
- `--list`
- `--revoke <REVOKE>`

## roll preview env

Its own variables, over the project's `env`: list them, set `NAME=value`, or --unset NAME. Its services redeploy with them.

```text
roll preview env [OPTIONS] <PREVIEW> [SET]...
```

- `[SET]...`: `NAME=value` to set
- `--unset <UNSET>`

## roll preview connect

Each data branch's connection, as its services get it (its own credentials, never the parent's): `NAME=value` lines per branch, or --kind postgres for that kind's only, e.g. `psql "$(roll preview connect pv_… --kind postgres | sed -n 's/^DATABASE_URL=//p')"`.

```text
roll preview connect [OPTIONS] <PREVIEW>
```

- `--kind <KIND>`

## roll preview mail

The mail its services sent, caught by roll and never delivered: who it was for and its subject, or --read <mail> one message as it was sent.

```text
roll preview mail [OPTIONS] <PREVIEW>
```

- `--read <READ>`

## roll preview notes

The notes left on its pages that nobody has resolved, or --resolve <note> one of them (the page's button stops listing it). --project <project> instead of a preview: the open notes across the project's previews, newest first, each with its preview.

```text
roll preview notes [OPTIONS] [PREVIEW]
```

- `-p, --project <PROJECT>`: A workspace project (id or name): its previews' open notes
- `--unanswered`: With --project: only the notes nobody has answered
- `--resolve <RESOLVE>`
- `--work <WORK>`: Make the note a work item on the change's repo (once; prints its number)
- `--post <POST>`: Leave a note on its page (`-`: read it from stdin). Prints the note's id
- `--page <PAGE>`: With --post: the page the note is about (default `/`)
- `--reply <NOTE> <TEXT>`: Answer a note: --reply <note> <text> (`-`: read the text from stdin)

## roll preview points

Its restore points (its Postgres data saved, to put back later): --save [label] one now, --restore <point> to put the data back as that point left it, --delete <point>.

```text
roll preview points [OPTIONS] <PREVIEW>
```

- `--save [<SAVE>]`
- `--restore <RESTORE>`
- `--delete <DELETE>`

## roll preview rehearse

Rehearse the change's release (migrations) on its Postgres parents as they are now: fresh branches, masked as the rules say, the release run on them, then deleted. Its next converge does it; `show` says how it went.

```text
roll preview rehearse [OPTIONS] <PREVIEW>
```

## roll preview replay

Replay the change's preview's recent GETs (its and main's request logs) against main's preview, and say which answered differently: another status, or JSON fields gone.

```text
roll preview replay [OPTIONS] <PREVIEW>
```

## roll preview reset

Re-branch its data from the parents (every resource, or the ones named).

```text
roll preview reset [OPTIONS] <PREVIEW>
```

- `--resource <RESOURCES>`: `<kind>:<parent>`, e.g. `postgres:prj_abc` (repeat for several)

## roll preview logs

A service's log.

```text
roll preview logs [OPTIONS] <PREVIEW>
```

- `-s, --service <SERVICE>`
- `-n, --lines <LINES>`: [default: 200]
- `-f, --follow`: Keep printing new lines (every 2 s) until interrupted

## roll preview activity

What happened to a preview, newest first.

```text
roll preview activity [OPTIONS] <PREVIEW>
```

## roll preview requests

Its latest requests through roll, newest first: status, method, path (never the query), time to headers. `--errors`: 4xx and 5xx only.

```text
roll preview requests [OPTIONS] <PREVIEW>
```

- `--errors`

## roll preview settings

A project's preview rules: show them, or change them with --set.

```text
roll preview settings [OPTIONS] <PROJECT>
```

- `--set <SET>`: `key=value`, dotted for nested keys (`enabled=true`, `secrets.base=staging`, `branches=["feat/*"]`, `notes=required`: open notes keep a change from landing); values are JSON, or a string.

## roll preview usage

What a project's previews cost.

```text
roll preview usage [OPTIONS] <PROJECT>
```

## roll preview visitors

Who opened a sign-in (`access: team`) preview lately, latest first.

```text
roll preview visitors [OPTIONS] <PREVIEW>
```

## roll preview masks

Columns and fields in a project's branched data that look like personal data and aren't masked, each with a rule that can't fail the masking; `--apply` adds them all to the project's masks.

```text
roll preview masks [OPTIONS] <PROJECT>
```

- `--apply`

## roll preview subset

What a subset of one of a project's Postgres databases would keep under its rules, from the database's statistics alone (never its rows): each table's rows kept (`whole`: all of them), the total against the 10,000,000-row cap, and whether it's likely past the cap or the 15-minute deadline.

```text
roll preview subset [OPTIONS] <PROJECT> <RESOURCE>
```

- `<RESOURCE>`: The database, `postgres:<ref>` or its ref
- `--estimate`
- `--rules <RULES>`

## roll preview errors

A preview's errors, grouped (stack traces joined, the same error counted once), newest first, masked as its logs are. `--minutes`: how far back (default 60, up to 1440).

```text
roll preview errors [OPTIONS] <PREVIEW>
```

- `--minutes <MINUTES>`: [default: 60]

## roll preview metrics

What a preview's running services use right now: cores of CPU, resident memory against what each runs with.

```text
roll preview metrics [OPTIONS] <PREVIEW>
```

## roll preview traces

Its recent traces (the project's `traces: true`: its services' OpenTelemetry spans), newest first; `--trace <id>` one trace's spans.

```text
roll preview traces [OPTIONS] <PREVIEW>
```

- `--minutes <MINUTES>`: [default: 60]
- `--trace <TRACE>`
- `--routes`: Each route's time (p50, p95) against main's preview's same route, the slower ones first

## roll preview hooks

A project's deploy hooks (a secret URL a headless CMS calls on publish to build the previews of some branches again): lists them; `--add NAME` makes one (its URL printed once), `--rm HOOK` deletes one.

```text
roll preview hooks [OPTIONS] <PROJECT>
```

- `--add <ADD>`
- `--branches <BRANCHES>`: With --add: branch globs (default every branch)
- `--rm <RM>`

## roll preview bypass

The secret CI sends (header `x-roll-preview-bypass`) to reach a project's private previews: shows whether there is one, `--rotate` makes a new one (printed once), `--off` removes it.

```text
roll preview bypass [OPTIONS] <PROJECT>
```

- `--rotate`
- `--off`

## roll preview fetch

Read a page of a service through roll (no link or share needed): its status, a few headers and its text, masked: `roll preview fetch pv_… /checkout`.

```text
roll preview fetch [OPTIONS] <PREVIEW> <PATH>
```

- `-s, --service <SERVICE>`
- `--head`: Only its status and headers

## roll preview try

Drive a service's page in a browser through roll, as an agent does (roll MCP's `previews_try`): the steps follow the path, each a verb and its words (`click <selector>`, `type <selector> <text>`, `choose <selector> <n>`, `press <key>`, `wait <ms>`; 10 at most), and it prints the page's status, what went wrong and its text after them; --out saves its picture.

```text
roll preview try [OPTIONS] <PREVIEW> <PATH> [STEPS]...
```

- `-s, --service <SERVICE>`
- `-o, --out <OUT>`

## roll preview swap

Swap a service for a process on this machine (Signadot's local sandboxes, Telepresence): the preview's requests for it, its visitors' and its other services', come here to 127.0.0.1:<port> until Ctrl-C: `roll preview swap pv_… 3000 --service web`.

```text
roll preview swap [OPTIONS] <PREVIEW> <PORT>
```

- `-s, --service <SERVICE>`

## roll preview open

Print a service's link (with its access token when the preview is private); `--browser` opens it. The first service's lands on the page the change is about, when someone said one (`@roll preview open /checkout`, a `Preview:` line in its description, `--page`).

```text
roll preview open [OPTIONS] <PREVIEW>
```

- `-s, --service <SERVICE>`
- `--browser`
