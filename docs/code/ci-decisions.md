# roll CI: deciding what runs

roll CI decides before it runs. Every check on every head gets one decision, and the reason is
recorded on the check:

| Decision | Status | When |
| --- | --- | --- |
| `run` | the run's own | Something the check reads changed, or nothing settled it. |
| `skipped` | `skipped` | Nothing under its `paths` changed. The only skip that counts as passed. |
| `blocked` | `skipped` | On a change's head, a check it `needs` didn't pass, so it didn't run. Never counts as passed (on GitHub it's `cancelled`). |
| `removed` | `skipped` | In a merge queue batch, a trusted change in that batch removed the check from `roll.toml`. |
| `reused` | `success` | A pass on the same inputs stands for it, or one whose run used no file that changed since ([proofs.md](proofs.md)). |
| `tested_tree` | `success` | This exact tree already passed it: the merge queue's batch, or a change's head. |
| `deferred` | `skipped` | History says it won't fail here, and a later stage runs it before (or right after) the tree lands. |

A `run` can also be `retried`: it failed, its history says it's flaky, and it ran once more.

The cheapest check is one that provably didn't need to run. Rules come first. A small history
model orders, retries and defers. Results are reused only when the inputs are provably the same.

This page is the design. [ci.md](ci.md) covers how checks run (runners, isolation, the pool).
The `roll.toml` keys are listed in [README.md](README.md#rolltoml).

## The rules

```toml
[checks.build]
image = "rust:1"
run = "cargo build"
paths = ["crates/**", "/Cargo.lock", "/Cargo.toml"]

[checks.test]
image = "rust:1"
run = "cargo test"
paths = ["crates/**", "/Cargo.lock", "/Cargo.toml"]
needs = ["build"]

[checks.e2e]
image = "node:22"
run = "pnpm e2e"
reuse = false        # reads the network: never take a pass from another run

[ci]
select = "auto"      # let history leave a check to a later stage (default "all")
reuse_hours = 24     # how long a pass may stand for another run (1-168)
strict = ["auth/**"] # a change touching these lands only once every check passed on it
second_look = "auto" # look again at risky changes by itself (default "ask")
```

`strict` and `second_look` are in [proofs.md](proofs.md#protected-paths).

- `paths`: what the check reads, as gitignore-style patterns (like `[preview] watch`). The check
  runs only when one of them changed. With no `paths`, it runs unless a pass still holds for every
  file its run used ([proofs.md](proofs.md)). A pattern without a
  `/` matches at any depth: `Cargo.lock` means every `Cargo.lock`, and `/Cargo.lock` means only the
  root one. `.` and `..` segments are refused (they name nothing a tree holds). A pattern whose fixed
  part isn't in the tree under test can never match: a typo like `scr/**`, the wrong case, or a
  file with the pattern going on below it (`README.md/**`). Its check counts as affected and runs,
  and its reason names the pattern, or says "its directory was removed by this change" when the
  base still had it. A typo after a wildcard (`crates/*/srcc/**`) can't be told apart from a
  pattern for files still to come, so roll doesn't guess when deciding. Instead, `GET …/ci` lists
  under `problems` every pattern that matches no file on the default branch's head. That list is
  worked out once per head, off the request threads, within a budget of 2,000,000 pattern-by-file
  matches; the answer says so if the budget cut it short. A `roll.toml` declares at most 32 checks.
- `needs`: checks that run first. On a change's head, if one of them doesn't pass, this check
  doesn't run (`blocked`), and that never counts as passed. Where a landing is decided (the merge
  queue, the default branch), `needs` only orders the checks: the dependent check still runs. A red
  `build` on main can't let a batch land with `test` never run. `needs` must not form a cycle.
- `reuse`: whether a pass on the same inputs may stand for a run. Default: `true`.

The rules are always read from `roll.toml` at the head of the default branch, never from the
change under test. This means a change can't loosen the rules it is checked against. Two more
rules make this safe:

- A change that edits `roll.toml` runs every check, with no skips and no reuse.
- A check that the default branch doesn't declare yet always runs.

What a check runs (`image`, `run`, `env` and the rest) still comes from the tree under test,
because that is what runs.

`preview = true` is part of what a check runs: it runs on the change's preview environment
([previews.md](../previews.md#your-own-tests-on-the-preview)), so it's read from the tree under
test too. Only a change's own head has a preview, which decides three things for such a check:

- The merge queue's run of a batch, the post-merge run of the default branch and a probe settle
  it as `skipped` ("it runs on a change's preview"), which counts as any skip does. A check
  named in `[queue] checks` should not be one: the queue wouldn't test it. A change that turns
  a check into one takes it out of the queue's run of its own batch, as a change that edits its
  `run` changes what the queue runs: `roll.toml` is reviewed as code is.
- No pass stands for it and none of its own is kept, whatever `reuse` says: the preview's data is
  an input that no key names. `paths` still skips it.
- It's never deferred (`select = "auto"`): no later stage would run it.

## Affected only

A check whose `paths` match nothing that changed is skipped. Its reason names the patterns and
the base, for example "skipped: nothing under crates/**, /Cargo.lock changed since its merge base
cs_4f1a…". What changed depends on the stage:

- **A change**: the paths it changes since its merge base with the default branch, the newest
  commit both have (after merging the default branch, what it merged). With no merge base within
  reach (5,000 of the branch's own commits), the changed set can't be known in full, and every
  check is affected.
- **The merge queue's batch**: the paths between the head the batch is built on and its tip. These
  are the union of every member's changes.
- **The default branch**: everything since the last head where this check passed. roll stores that
  head's inputs per check. When they're unchanged, the check is skipped: "nothing under crates/**
  changed since cs_…, where it passed on main". roll compares against the last pass, not the last
  run, so a check that is failing on main is never skipped.

A skipped check counts as passed for whatever requires it (`required_checks`,
`[queue] require_change_checks`), because the rule says its inputs are untouched. A deferred check
doesn't count as passed (see below).

## Never testing a tested tree

Every changeset has a git tree id, derived when it is created. A tree id hashes everything under
it: file names, modes and contents. Two changesets with the same root tree id have the same files,
byte for byte (SHA-1, as git: a collision would need a deliberately built pair of trees in one
repo).

Every clean pass on a trusted head is stored with the tree it ran on, and with its class:

- **landing**: from the merge queue (batch tips, bisects, baselines) or the default branch
  (post-merge runs, culprit finding).
- **change**: from a change's head.

What decides a landing reads only landing passes. That covers recording the default branch green
and letting a queue batch land. Nothing an unlanded change ran can count toward a landing, even
on an identical tree. A change's head may read passes of either class.

When the default branch lands a tree that already passed a check in a landing run, the post-merge
run takes that pass and doesn't run the check. The reason reads "passed on this exact tree at cs_…
(the merge queue's batch)". The main case is a merge queue batch: the queue tests the batch's tip,
then moves the default branch to that same changeset (`Store::advance`), so the post-merge run's
tree is the tested one. Before this change, every landed batch ran its checks again after landing.
That was one full redundant run per batch.

A change landed directly on a `post_merge` repo still runs its post-merge checks, even when its
head's tree passed them, because a change head's pass is the wrong class.

Checks the queue doesn't run (`[queue] checks` names fewer than every check) still run after
landing, unless something else settles them.

A head whose checks are all settled never reaches the runner. roll reads `roll.toml` from the
store, the tree ids of a few directories, and a handful of rows. On a queue repo, the post-merge
run of a landed batch costs no plan, sync or sandbox at all.

An error while deciding always means "run it", never "skip" or "reuse". A tree id that can't be
derived gives no identity, so there is no reuse, nothing is stored, and the tested-tree rule
doesn't apply. The same goes for paths that can't be read, or a pass lookup that fails. Likewise,
an empty or partial result is never a pass. A merge queue run that times out fails every check
that hadn't finished, and every required check it never got to ("ran out before it ran"). When
nothing at all failed by then, it adds a failing `timeout` check. On the default branch, anything that didn't pass, including a cancelled run, counts against
it.

The merge queue excuses a check that also fails on the batch's base, so that a red default branch
doesn't eject everyone. Only a check that actually ran counts here: roll decided to run it, and it
passed or failed. That excuse has strict limits:

- The tip's failure must have run, and so must the base's.
- A synthetic result never excuses and is never excused: a timeout, a plan or `roll.toml` failure,
  or "required but not declared".
- A base run that didn't finish excuses nothing, and it isn't kept as a baseline.

## What a batch must pass

The checks a batch must pass come from the default branch: `[queue] checks`, or else every check
that the default branch's `roll.toml` declares. They never come from the batch's tip. A batch whose
tip lacks a required check fails it, unless one of the batch's changes removed it as below.

### Removing checks

There are two kinds of required check, and only one of them can be removed by the change that
removes it:

- **Declared only.** A check that is required only because the default branch's `roll.toml`
  declares it may be removed by a trusted change. Deleting `roll.toml` altogether is this same
  case: every check it declared is removed. After that change lands nothing is declared, and the
  queue tests nothing, as on a default branch that never had the file. The batch may lack such a
  check when all three of these hold:
  - A trusted change in that batch removed it: the tip's `roll.toml` at that change against the
    one before it. Nothing is credited after a member whose `roll.toml` can't be read, or one from
    outside the repo. A fork's change can't remove a check.
  - No change in the batch still owes the check because it deferred it from its own head to the
    queue.
  - The batch shows it, while it tests, as `removed` with "removed by change #N".
- **Listed.** A check the owner named explicitly, in the repo's `required_checks` setting or in the
  default branch's `[queue] checks`, is not removable in the same change: a tip that lacks it fails
  the batch, and bisecting ejects the change that removed it, saying it's listed. It's delisted
  first, in a change of its own (`[queue] checks`) or in the repo's settings (`required_checks`);
  after that it's a declared-only check. That gives owners who want one a requirement no single
  change can drop.

A deferred check is owed by the change that deferred it. When the batch's tip no longer declares
it, because a batch-mate removed it, the queue first runs it for that change on the change's own
head, whatever the order of the two changes in the batch. That run is the change-stage run that
was deferred (class `change`, shown in the batch while it runs), never a landing pass. If it passes, the debt is paid and the
removal counts. If it fails, that change alone is ejected, and its message names the change that
removed the check. A required check that's missing for any other reason fails the batch, and its
summary names the change that removed it when one did.

While the default branch's `roll.toml` can't be used, the queue holds. That covers a store that
didn't answer (never kept, so the next look reads it again), a file roll can't read (a symlink,
over 64 KiB, not UTF-8; an executable file is fine), a file that doesn't parse, and a check table
the runner refuses. Every reader of `roll.toml` (the settings, CI's decisions, the runner's plan)
goes through one function, `Code::roll_toml_at`, so they agree on what a readable file is. While it holds, the queue tests nothing and
lands nothing against defaults. It shows the state `held` (in the API and its `queue` event, once
on entering and once on leaving), and each waiting change carries a `settings` blocker saying why.
It wakes on the repo's next landing, so it resumes by itself once a head with a readable
`roll.toml` arrives; an admin's audited bypass is how a fix to a broken `roll.toml` lands. No change
can put the default branch there through the queue: a batch's tip whose `roll.toml` would leave
the settings unusable (read with `Code::settings_at`, exactly as the default branch's will be)
fails the batch with a `roll.toml` check, and bisecting ejects the change that did it. The other readers
fail safe on the same error: with no rules, every check is undeclared on the default branch, so it
runs, and nothing is skipped, reused or deferred.

## What counts as a result

A result decides a landing (the merge queue lands a batch, or the default branch is recorded green)
only when it is one of these:

- a completed run of the check on that exact tree: roll decided to run it, and it passed or failed
  on its own; or
- one of three substitutes:
  - a skip proven by `paths`;
  - a `landing`-class pass for identical inputs;
  - the tested-tree rule.

Nothing else is a pass. That covers a timeout, a run roll couldn't do, a plan or `roll.toml`
failure, unreadable settings, an incomplete run, a deferred check, a blocked check, a missing check,
and an external report. None of these excuses a failure, and none is ever excused.

The rule lives in two functions in `model.rs`:

- `Check::satisfied` says what passes: a success, or a `skipped` whose decision is `skipped` (by
  `paths`) or `removed`.
- `Check::ran` says what is the tree's own answer, and so may excuse, be excused and blame a change
  (bisect, revert): a success or failure whose decision is `run` and not `errored`. An
  `unrunnable` check is the tree's answer: its `roll.toml` asked for what can't run.

### Producers

| Result | Status, decision | `satisfied` | `ran` | Made by |
| --- | --- | --- | --- | --- |
| A completed run | success or failure, `run` | if success | yes | `Code::ci_run` |
| A run roll couldn't do: the runner's `CouldntRun { cause: Roll }`, an `Err` from `run` or `plan`, a `Spec` outcome `ci::blame` downgrades (the default branch asks for the same), or a store that didn't answer inside `Code::ci_blame` or while reading the tip's settings | failure, `run` + `errored` | no | no | `Code::ci_run`, `Code::test_at` |
| A check its tree's `roll.toml` makes unrunnable (`CouldntRun(Cause::Spec)`: no such image, a secrets environment it may not have) | failure, `run` + `unrunnable` (never retried, learned from or kept) | no | yes | `Code::ci_run` |
| A flaky retry | the retry's, `run` + `retried` | if it passed | if the retry didn't error | `Code::ci_run` |
| A `paths` skip (also on main since its last pass) | skipped, `skipped` | yes | no | `Code::decide` |
| A reused pass, or the tested-tree rule | success, `reused` or `tested_tree` | yes | no | `Code::decide` |
| A deferred check | skipped, `deferred` | no | no | `Code::decide` |
| A check blocked by a failed need | skipped, `blocked` | no | no | `Code::ci_check` |
| The runner's own skip of a check its tree no longer declares | skipped, `run` | no | no | the runner's `run` |
| An owed check (deferred by a batch member, run on its own head) | as a completed run, class `change` | if success | if it ran; one that didn't is retried as roll's | `Code::step` with `Code::test_at` |
| Removed by a trusted batch member | skipped, `removed` | yes | no | `Code::test_at` with `Code::removed_by` |
| A plan or `roll.toml` failure | failure, no decision | no | no | the runner's plan |
| Required but not declared; the tip's settings unusable | failure, no decision | no | no | `Code::test_at` |
| Cut short by the queue's timeout | failure, its decision cleared | no | no | `Code::test_at` |
| A revision moved past it | cancelled | no | no | `Code::ci_run` |
| An external report (`POST …/checks`, statuses, GitHub) | any; never `runner`; its own row | only if success | no | `Code::report_check` |

### Consumers

| Decision | Reads | Enforced in |
| --- | --- | --- |
| A batch fails | every required check not `satisfied` | `TestResult::failed` |
| A failure is excused by the batch's base | `ran` on the tip and on the base, asked only for checks the tip failed, and run there afresh (`Under::base_now`: no skip, reuse or tested tree, since a check can start failing everywhere when a mutable image tag moves; a recorded green base is asked too). An answer lasts only for its batch (its tip and its bisecting steps); a batch tried again later asks again. A base where roll couldn't run the check, or whose run didn't finish, decides nothing and the batch is retried as roll's | `Code::regressions` (`Judged::BaseCouldntRun`) |
| The default branch is recorded green | a whole result, nothing failed and nothing excused, and every check passed on evidence about that tree: it ran, a pass on the same inputs, the tested-tree rule, or (post-merge) a skip since that check's own last pass on the default branch. A queue tip skipped by `paths` is green only when its base is the recorded green (a skip says only "like the base"); otherwise the batch lands and `last_green` stays | `Code::green` and `Code::land_members` (queue), `Service::after_main` (post-merge) |
| A culprit is bisected from | the recorded green head, each step run afresh (`Under::base_now`) | `Code::find_culprit` |
| A change may be queued | `satisfied` for what's required (a runner check first, an external one only without it) | `Code::base_blockers`, `Change::check` |
| A culprit is named, a revert opened | every failing check `ran`; every bisecting step complete | `Service::after_main`, `Code::find_culprit` |
| A post-merge run with a check roll couldn't do | the checks that `ran` and failed are reported and bisected; the head is never green; the one that couldn't run is retried | `Service::check_main` |
| A removal counts | a trusted member, a readable table, nothing owed, nothing untrusted or unreadable before it | `Code::removed_by` |
| A pass is stored | a completed run of a trusted head, not retried; under the owner's runner it ran on, when it ran on one (only while that runner is still enabled) | `Code::ci_run`, `Code::ci_keep_pass` |
| The default branch's last pass of a check | a completed, unretried pass on it, or a settled reused or tested-tree success there | `Code::ci_main_pass` (from `ci_run` and `ci_settled`) |
| History is written | a completed run of a trusted head | `Code::ci_learn` |
| A GitHub check run's conclusion | for roll's own checks, `success` or `skipped` only when `satisfied`; deferred is `action_required`; blocked or any other unsatisfied skip is `cancelled` (an outside report is mirrored as reported) | `github::checks` |
| Another host's commit status (GitLab, Gitea/Forgejo, Bitbucket, Azure DevOps) | `success` only when `satisfied`; deferred is `pending`, naming the stage that runs it; roll couldn't run it is `error`; anything else unsatisfied is `failure` | `ci::host_state` |

### Liveness

- **No change can hold the queue.** A batch's tip whose settings the default branch couldn't use
  fails the batch at the change that did it. An executable `roll.toml` is a readable one.
- **roll's own failures are retried, shown and never blamed on a change.** A run roll couldn't do,
  in a batch, a change's owed check, a bisecting step or the post-merge run, ejects nobody, lands
  nothing and opens no broken-main item. The batch goes back in line, or the post-merge run waits,
  and roll tries again (`ci_retry`: 5 tries, 5 s apart and doubling; a wake-up doesn't cut a wait
  short). The count belongs to the change at the front of the line and the check: changes queued
  or dequeued behind it don't restart it, a new front or another check does (a halved batch
  starts again at 1). The count only says when to compare; only fresh runs eject. Past the bound, a batch of more than one change is halved and the count starts again, so
  a failure the runner took for roll's but that really belongs to one change's tree ends up alone,
  and the changes before it land. A change alone past the bound is compared with the batch's base,
  the default branch's own tree and table: the same check runs there once, afresh (no skip,
  reuse or tested tree: an earlier pass says nothing about now).
  - If it **runs** on the base (it passes or fails there, as a run), the change's check runs once
    more, afresh too. Still unable to run there, the inability is the change's: the runner can't
    tell some of a change's own mistakes from roll's (a misspelled registry host fails DNS like an
    outage). Its check fails as "roll couldn't run <check> on this change, while it runs on
    <branch>", the change is ejected with the runner's words, and the queue goes on. Running now
    (the outage ended meanwhile), or roll unable even to ask: the change goes back in line and
    nobody is ejected.
  - If every check that couldn't run is one the default branch doesn't declare (the change adds
    or renames it), it can't be compared. While roll demonstrably runs checks (one of the base's
    own runs there afresh, now), making them runnable is the change's to do (as `ci::blame` holds
    for `Spec`), and the change is ejected saying "roll couldn't run <check>, which this change
    adds". Otherwise it's an outage, and the queue stalls like any other.
  - If it can't run on the base either, it's roll's (or the default branch's own table): the queue
    is `stalled`, ejects nothing, and probes every 2 minutes until a run works.

  The trouble ends only when a batch ends: it lands, a change is ejected, or nothing waits any
  more (the worker going idle, or the repo moving to another node, clears it too). Meanwhile:
  - the queue's state says `retrying` or `stalled`, with `trouble` (the check, the attempt, why, and
    the changes in the batch) in the API and the `queue` event;
  - each waiting change carries a `ci` blocker, which keeps nothing out of line;
  - `GET …/ci` lists it under `trouble` (for the queue and for the default branch).

  After a restart the default branch's head is checked again unless it was green (or already has
  an open broken-main item), as a node that takes a repo over does.

  When the stall is the default branch's own table (its check's image is gone, its secrets
  environment was removed), every batch stalls on it. The way out is a change that repairs the
  table: a check that passes on the tip needs no base, so the repair lands through the queue once
  it's at the front (put it in the `urgent` lane), or an admin bypass lands it (audited).

  Every state the queue can wait in, what it shows and the way out:

  | State | Shows | The way out |
  | --- | --- | --- |
  | `held` | a `settings` blocker on each waiting change: why the default branch's `roll.toml` can't be used | a head with a usable `roll.toml`: an admin bypass lands the fix (audited); the queue resumes on the landing |
  | `retrying` | `trouble`: the check, attempt n of N, why, the batch's changes; a `ci` blocker | none needed: it retries, halves the batch, compares a lone change with the base |
  | `stalled` | the same, past the bound, for one change whose check can't run on the base either | roll's side ending (it probes every 2 minutes and lands once a run works); or, when it's the default branch's own table, a repair through the `urgent` lane or an admin bypass; or dequeuing the change |
  | `paused` | `paused: true` | a writer resumes the queue (`POST …/queue/resume`) |

  A post-merge run roll couldn't do is `trouble` with scope `main` in `GET …/ci` (`retrying`, then
  `stalled`): it holds nothing, opens no broken-main item, and ends when a run works or a newer
  head lands.

  A check that can't run because of what its own `roll.toml` asks for (an image that doesn't
  exist, a registry that refuses it, a secrets environment it may not have) is the tree's failure
  instead: it fails, is never retried, and bisecting ejects the change that introduced it (in the
  queue) or names it for a revert (after a merge).

  The runner reports what it saw (`Cause::Spec` and what the failure was about); roll CI decides
  whose it is (`ci::blame`). The runner says `Image` for an image the registry refuses or
  doesn't have, one with no `sh` to start (exit 126/127) or without the user it names, on the
  cold path and the pool's alike; `Size` for more CPUs or memory than the pool's reservation can
  ever give one run; `Secrets` for an environment roll secrets refuses; `Table` for a `roll.toml`
  that doesn't load. `ci::blame` compares `image`, `cpus` and `memory`, `secrets`, or the whole
  table for those. A `Spec` outcome about a part of the check's table that the tree has exactly as
  the default branch has it is roll's instead: the tree didn't introduce it (an expired registry
  credential, an upstream image deleted, a secrets environment someone else removed), so it's
  retried and then pauses, as above. Only a part the tree changed, or a check the default branch
  doesn't have, is the tree's failure. The default branch's table is its head's for a change, the
  batch's base's in the queue, and its last green head's for its own run (`paths`, `needs` and
  `reuse` aren't compared: they change nothing the runner is asked for).

### Outside CI

A report from outside roll (`POST …/checks`, a host's commit status, a GitHub check run) is its own
row, keyed by its source. It never overwrites or satisfies roll's runner's check of the same name,
and its `skipped` passes nothing. Outside CI that filters by path reports a check it didn't need to
run as `success`, with a summary saying so.

## Reusing a result

A pass is stored under the identity of the check's inputs, and any later run with the same
identity takes it. The identity is a SHA-256 of:

1. The check's name, and its own `[checks.<name>]` table in the tree under test, with keys sorted.
   Changing its image, command, timeout or env changes the identity.
2. Its `paths` rule from the default branch.
3. For each pattern, the git id of the fixed directory or file the pattern sits under
   (`crates/**` → the tree `crates`, `/Cargo.lock` → that blob). A missing directory or file
   counts too.
4. The root tree id, if the check has no `paths` or one of its patterns can match anywhere
   (`*.md`, `Cargo.lock` without the leading `/`).

This is sound because every file a pattern can match lies under that pattern's fixed prefix, and a
directory's tree id changes whenever anything under it changes. If the ids match, the files the
check reads match. Finding the ids takes a few tree reads per pattern, which the store caches. roll
never reads the whole tree or scans history.

The identity is the check's table as written, not what it resolves to: a mutable image tag
(`rust:1`, `node:22`) that moves to a new image, or a secret value that changes in roll secrets,
doesn't change it. Such a pass stands until `reuse_hours` (24 by default) runs out. Pin images by
digest (`image = "rust@sha256:…"`) when that matters, or set `reuse = false` on the check. Where a
landing is decided against the default branch, the base is always run afresh (see "What counts as
a result"), so a moved tag never excuses or blames anyone there.

The root tree id comes from the head's derived git tree. A decision derives it only one step past
its parents (the work of the paths the head changes), and stores it as any derivation is stored,
next to the changeset itself; neither is removed later, a speculative batch tip's included, as for
every changeset the queue builds. A head whose parents were never derived (history landed but never
read over git) isn't walked back: it gets no identity, so nothing is reused or kept for it and its
checks run.

What the identity doesn't cover is the `paths` contract itself. A check that reads files outside
its `paths`, the network, or a moving image tag (`rust:1`) can pass on inputs that later fail.
Three things limit this:

- Passes expire after `[ci] reuse_hours` (default 24). Each check keeps its newest 256 passes of
  each class; older ones, and the passes of checks the default branch no longer declares, are
  pruned in the background, away from the run's path.
- Only passes are reused. Failures always run again.
- `reuse = false` opts a check out of reuse entirely. That includes the tested-tree rule, so the
  check runs after landing too.

Trust has limits as well:

- A pass is stored only from a trusted head: a change by someone with write access, a queue batch
  with no fork's change in it (its bisects and baselines included), or the default branch.
- A landing (the queue, the default branch) reads only landing passes, as above.
- An untrusted head (a fork's pull request, approved to run) neither reads nor writes passes,
  history or counters. It also gets no flaky retry, so its failures can't stop the retries of
  trusted runs.
- Passes never leave their repo.
- A pass that needed a flaky retry isn't stored.
- A pass carries where it ran: roll's own runner, or one of the owner's own runners
  ([ci-runners.md](ci-runners.md)). Reuse and the tested-tree rule take a pass only from a runner
  trusted at least as much as the run being decided: roll's passes stand for every run, a
  runner's only for runs that would go to that same runner (one enabled for the check's repo and
  environment; with two, neither's), so two runners never read each other's. The default
  branch's skip since its last pass follows the same rule. With the repo's runner fallback on, only
  roll's passes count (the run may land on roll's runner). Disabling or revoking a runner deletes
  its passes in the same write, and so does moving the repo to another owner. The decision names
  the runner (`from_runner`).

The decision names where the pass came from (`from`, the changeset, and `stage`), so a person can
look at that run.

### A run that's still going

A change's check whose inputs are being run for another head right now (an earlier push of the
same change, or another change with the same files) isn't started a second time. It waits for that
run and takes its pass as above. If that run doesn't pass, this one runs. It's the same rule as for
a finished pass: trusted heads only, `reuse` on, on the node that owns the repo.

A change's runs are for its newest head. Once a new push's checks are decided, what still runs for
the old head stops (`cancelled by a newer push`, charged for the time it ran), except a run whose
pass the new head waits for. Closing a change stops its runs too. A landed change's go on, because
the default branch has the same files.

## History

roll keeps a few running statistics for each check in each repo, counted from trusted runs only:

- `runs`, `failures`
- `flakes`: how often it failed and then passed on the same inputs, either on a retry or on a
  later run with the same identity
- `mean_ms`: an exponential average of its run time
- for each path prefix a change touched (a file's first two directories), how often it ran and
  failed

Counts are halved once a check passes 400 runs, so the statistics describe roughly its last 200
to 400 runs and old history fades. `GET /v1/code/repos/{owner}/{repo}/ci` shows them.

History never decides alone. Each use below is a fixed rule over these numbers, and its outcome
is written into the decision's reason.

### Ordering

Checks that run on a head are started in order of failures found per second: (failures + 1) /
(runs + 2), divided by the mean run time in seconds. A check with no history ranks as one that
fails half the time and takes a minute, so a new check isn't left last. A check that `needs`
another always waits for it.

### Retrying a flaky failure

When a check fails, roll runs it once more if its history says it's flaky:

- it failed and then passed on the same inputs at least twice, and
- that happened in at least a quarter of its failures.

Flakes are counted separately for change heads and for landings (the queue and the default
branch), and a retry while landing reads only the landing counts. A flaky change-head check can't
earn a retry that lets a batch through.

A retry that passes makes the check `success` with `retried: true`. Its summary begins "flaky: it
failed, then passed on a retry", followed by the reason, the retry's output tail and the first
run's. A retry that fails leaves the failure, marked as retried. A check is never retried twice.

A retry can't feed itself:

- Its own pass isn't counted as a flake.
- A pass that needed a retry is never reused and never recorded as the default branch's last pass.
- Retries are bounded. Once retries have hidden 3 failures of a check within 24 hours, it isn't
  retried any more until they age out. It shows as failing, with "flaky: 3 retries hid failures
  since …" in its summary.

### Deferring

Deferring is off unless the repo opts in with `[ci] select = "auto"`. On a change's head, a check
that would run is left to a later stage only if every condition below holds:

1. The change is trusted.
2. No rule requires the check of the change: it isn't in `required_checks`, and
   `[queue] require_change_checks` doesn't cover it.
3. A later stage will run it:
   - on a `queue` repo, the check is one of the batch's checks (`[queue] checks`, or every check),
     so the queue tests it before the tree lands;
   - on a `post_merge` repo, `[main] auto_revert = true`, so the post-merge run tests it right
     after landing, and a change that breaks it is bisected and reverted.
4. The history allows it. Read this decision tree top to bottom; the first match wins:

   1. Fewer than 50 runs → run (not enough history).
   2. It fails more than 2% of runs → run.
   3. The paths the change touches aren't known → run.
   4. A prefix the change touches has been seen with this check fewer than 5 times → run (new
      ground).
   5. With a prefix the change touches, it failed more than 2% of the time → run.
   6. Otherwise → defer.

A deferred check is `skipped`, with `decision.kind = "deferred"` and `stage` set to `queue` or
`main`. The reason gives the numbers, for example "deferred to the merge queue, which tests it
before it lands: it failed 1 of its last 212 runs, and changes under crates/code-store (0 of 37)
didn't fail it". When a check runs, its reason says which condition kept it from being deferred.

A deferred check never counts as passed. The merge queue and post-merge runs never defer anything,
so deferring can never be why an untested tree lands on a `queue` repo. The queue runs every batch
check on the tip. A check is skipped there only if its paths didn't change since the batch's base,
which is a tested head of the default branch, or reused if the same inputs passed.

## Model help

A model helps in two places where rules can't decide. Both run through roll's own model plumbing
(`Code::ask_model`). That means the owner's provider when they've set one, and otherwise the
server's within the owner's monthly cap, metered on their account (`ci_explain`, `ci_suggest`).
Both are bounded on the way in and on the way out. Model output is untrusted data: it informs
people, and it never decides what runs or lands.

- **Explaining a failure.** When a runner check fails on a trusted change, and the repo's reviewer
  is on (`PATCH …/reviewer {"enabled": true}`, the owner's switch for roll's model features), roll
  asks in the background for a diagnosis and puts it on the check as `diagnosis: {what, cause,
  look_at: [{path, why}], model}`. The model reads the check's `roll.toml` table, the output tail
  in the check's summary, and the change's diff since its merge base, up to 24 KiB. Files that
  don't fit are named, not cut silently. The answer is clipped to a sentence, a short cause and
  five places. It's kept only while the change is still at that head and the check still failed,
  and a new run of the check clears it. On GitHub it appears under the check run's text, marked as
  a model's read and set in a fenced block, so nothing in it can make a link or an image. A fork's change gets none, because its output is its author's text and its cost
  would be the owner's.
- **Suggesting rules.** `POST /v1/code/repos/{owner}/{repo}/ci/suggest` (writers; 422 while the
  repo's reviewer is off, the same switch as diagnoses) asks for `paths` for the default branch's
  checks that have none. The model gets each check's image and command,
  the path prefixes whose changes failed it (from its history), and an outline of the tree: the
  root and each top-level directory, 300 entries at most. roll keeps only patterns it accepts whose
  fixed part exists at the head. It writes them into `roll.toml` and returns the file as a change's
  `files`, after checking that the default branch would accept it. Nothing is applied: a person or
  an agent opens it as a change, where its checks run like any other.

## Where decisions show

- **On the check**: every runner check has `decision: {kind, reason, from?, stage?, retried?}` in
  the API (`Check` in [http-api.md](http-api.md)), in the `check` and `change` events, and in
  webhooks. A settled check's `summary` is its reason.
- **On GitHub**: a check run's title says what was decided ("test: skipped", "test: this tree
  already passed", "test: deferred to the merge queue"). A check that ran has its reason in the
  output's text. A change with more than 20 checks has one only for those that failed. A `blocked` check is reported as `cancelled`, because GitHub counts `skipped` as
  passing. One more, named `roll`, says all of them at once and carries the change's receipt. Make
  that the required one in a branch protection rule: a check roll didn't have to run never leaves a
  pull request waiting for it. It's `action_required` while a check is left for a later stage.
- **Counters**: `GET /v1/code/repos/{owner}/{repo}/ci` counts runs per repo since counting began:
  `ran`, and the runs avoided by each decision (`skipped`, `reused`, `tested_tree`, `deferred`),
  plus `retried`. `saved_ms` adds up each avoided run's average run time, so the saving is a
  number, not a claim. `saved_nanos` is that time at what the repo has paid for a run's, and null
  where it paid nothing.

Decisions are roll's own. `POST /v1/code/changes/{id}/checks` (external CI) can't set one, and a
check reported that way has none.

## Measured

The merge queue's throughput test (`code-control/tests/queue.rs::throughput_with_culprits`)
pushes 2,000 changes, about 2% of them culprits, with two checks: `ci`, which reads everything,
and `docs` (`paths = ["docs/**"]`), which no change touches. Both runs use the same test file and
the fake runner, on the commit before this change and with it (2026-12-04, a shared server at
load 50 to 120, so the times are only indicative):

| | landed | check runs | runs per landing | queue tests | time |
| --- | --- | --- | --- | --- | --- |
| before | 1,949 | 934 | 0.48 | 467 | 138 s |
| after | 1,949 | 425 | 0.22 | 425 | 106 s |

`docs` is skipped in every batch, and some bisect and baseline tests take a pass on a tree that was
already tested. The test has no post-merge runs. In a repo that has them, every landed batch also
ran each check once more before this change, and now runs none:
`code-preview/tests/service.rs::a_tree_the_queue_tested_isnt_run_again_after_landing` shows it.

## What's not here yet

- Suggestions read the tree's outline, not the code index's symbols and references
  (`crates/code-index`). The index would let a suggestion follow a check's imports across
  directories.
- Fail-fast across a head's checks: stopping the rest once a required one fails.
- A page for this in the dashboard. `GET …/ci` and each check's `decision` are what it would show.
