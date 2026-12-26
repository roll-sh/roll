# roll CI: what a pass proves

When code changes, roll runs only the tests that change could have broken, and says what it
checked and what it didn't.

You write nothing for this. A check needs no `paths`: roll sees which files its run used, and its
pass holds until one of them changes.

## What you see

Every change has a receipt, under its checks:

- **Ran**: the check ran on this change.
- **Still valid**: it passed before, and no file it uses has changed since. The run it passed in is
  one click away: when it ran, its output, and every file it used. "Rerun" runs it anyway.
- **Not checked**: files this change touches that no check used. Your tests can't have noticed what
  changed in them. This warns. It doesn't stop the change from landing.
- **roll can't say**: a check whose files roll didn't follow. While there is one, roll calls no file
  unchecked.

The same answer is `GET /v1/code/changes/{id}/receipt`, `get_change_receipt` for agents, and
`roll code ci receipt owner/repo#7 --wait` in a terminal, which waits for the checks to end.

It also says how risky the change looks, which of its tests it edited, and what its preview did
that `main`'s didn't. Those are below.

## When a pass holds

A run says four things about its tree: the files it read, the files it only looked at (does it
exist, how big is it), the directories it listed, and the names it looked for and didn't find. Its
pass holds for another tree when all four are the same there:

| The other tree | The pass |
| --- | --- |
| changes or removes a file it read or looked at | doesn't hold |
| adds a file at a name it looked for | doesn't hold |
| adds a file to, or removes one from, a directory it listed | doesn't hold |
| changes anything else | holds |

The reason names the file: "src/a.ts changed since it passed in run 41".

The check's table in `roll.toml` has to be the same too, and the rules of
[ci-decisions.md](ci-decisions.md) stay as they are:

- a change to `roll.toml` runs every check;
- what decides a landing takes only a landing's pass, never one from a change's own head;
- a fork's code neither uses a pass nor leaves one;
- a pass lasts `[ci] reuse_hours` (24 by default);
- `reuse = false` turns this off for a check.

Comparing two trees costs the files that differ between them, never the size of the repo.

## When it can't hold

Two kinds of run prove nothing, and their checks run every time. The receipt says which and why.

- **It used the network.** The answer may be different tomorrow. If that was only installing
  packages, put the install in `setup`, which may use the network:

  ```toml
  [checks.test]
  image = "node:22"
  setup = "npm ci"
  run = "npm test"
  ```

  `setup` runs first, in the same container. If it fails, the check fails. The files it reads count
  like the run's. Connections inside the container (a test server on localhost) are not the network.
- **roll couldn't follow all of it**: more than 200,000 files, a kernel without what the watcher
  needs, a program that shares files in a way it can't see, or (on Fargate) an image that doesn't
  run as root: following it would stop `sudo` from working, so roll lets it run unfollowed.

What roll doesn't see, as before: an image tag that moves (`node:22`), a secret whose value changed,
the time of day, and randomness. Pin the image by digest, or set `reuse = false`, where that matters.
Files the tree doesn't track (`node_modules`, `target`) are the check's kept state
([ci.md](ci.md#the-blessed-state)): a pass is as good as a warm run on that state would be.

## How often roll is wrong

roll checks itself. One in 50 checks that would be "still valid" runs anyway. roll pays for it
(`free_kind: "audit"`). If it fails, the answer was wrong: roll counts it, and every pass of that
check stops holding. The receipt shows both numbers for the repo. A flaky check that fails there
counts as roll being wrong, so the number errs against roll.

When someone asks for a check again and it fails, its passes stop holding too.

## Green

`green` is the newest commit of the default branch where everything passed. It only moves forward.

While an open `broken-main` item says the branch is broken, new work starts at green instead of the
head: an agent's worktree, and whoever asks `GET …/green` (`get_green`, `roll code green --start`).
One bad landing then stops nobody else. git serves it read-only as `refs/green/<branch>`, and a
`green` event says when it moved. A production deploy waits for its commit's checks
([apps](../apps/README.md)), so a broken head never reaches customers.

## Protected paths

`[ci] strict = ["auth/**", "billing/**"]` names paths where nothing is left to a later stage: a
change that touches one lands only once every declared check passed on that very change. The list is
read from the default branch, and `roll.toml` protects itself once there is a list.

## Risk

Each change gets a level, low, medium or high, and the reasons for it. They are facts, the same every
time, and no model is asked: a protected path, tests removed or edited, files no check uses, a
database migration, changed dependencies, a file a revert put back lately, a place where changes often
fail. It blocks nothing. It says where a second look is worth its cost.

## A second look

A change's author wrote its tests too, so its own checks can't say everything. Two more questions can
be asked of a change, from its page, `roll code ci look`, or the `second_look` tool:

- **Old tests.** The tests the change edits or removes, as they were before, on its new code. When one
  fails, the change altered something a test used to hold.
- **New tests.** A model writes up to three small tests for what the diff may have broken. It never
  sees the change's title or description. A test counts only if it passes three times on the code
  before the change and fails three times after it. A second reading then says whether the change meant
  that. You see the test, both runs and the reason, and say if it was right.

Neither blocks a landing. They run as the repo's own checks do, without its secrets, and are charged
as runs. New tests also need the repo's model features on.

`[ci] second_look = "auto"` asks by itself once a change's checks pass: nothing for a low risk, old
tests for a medium one, both for a high one. The default is `"ask"`. When fewer than half of the
findings people judged lately were right (six at least), roll stops writing tests by itself there.

## The preview against main's

Where [roll previews](../previews.md) are on, the receipt compares the change's preview with `main`'s:
errors only it has, and routes that got slower. For a change whose risk isn't low, roll also asks both
for the requests they served lately and lists the ones answered differently, once per head
(`replay_auto` turns it off). This works for a repo with no tests at all.

## The estimate

`GET …/ci/estimate` (`roll code ci estimate`, `estimate_ci_savings`, the CI page) says what this would
have saved you already. It takes the last 200 landings, and for each check the files its last pass
used, and counts the landings that changed one of them. Nothing runs. A check roll hasn't watched pass
yet isn't guessed at: it's shown as not known and left out of the totals. One passing run is enough,
on any change, so you can see your number before you switch.

It is an estimate: it holds today's file list against older landings, and a check may have used other
files then.

## How it's seen

`crates/ci-watch` is a small static Linux program (22 KB) that starts the check inside its container.
It installs a seccomp filter whose notifications tell it about each call that names a file or opens
a connection, and lets the call go on. It needs no capability and no change to the image, and it
works for any language, because it sees the kernel's calls. It writes one report, which roll reads
only after the check passed. A report that's cut short proves nothing.

It watches trusted code only:

- on roll's own Docker runner, always (`ROLL_CODE_RUNNER_WATCH=0` turns it off for a node);
- on Fargate, when the stack turns it on (`ChecksWatched`, off by default until it has been seen
  working on AWS). The report comes back through the task's guard
  ([docs/cloud/README.md](../cloud/README.md), "Isolated work");
- on [your own runners](ci-runners.md), unless you start one with `--no-watch`. What it records
  stands only for runs that go to that same runner.

A check that isn't watched goes by `paths`, and the receipt says roll didn't follow it.

Checked against `strace` on five workloads (vitest, tsc, a shell script with find and grep, git
status, npm): no file read, and no missing name looked for, was absent from the report.

### What watching costs

About 1.7 µs for each call that names a file. On a Mac's Docker with 18 CPUs:

| Workload | Slower by |
| --- | --- |
| `tsc` | about 3% |
| vitest, 60 trivial test files (about 100,000 calls, almost no work between them) | 15 to 40% on 2 to 4 CPUs |

The second is the worst case measured, on a machine that was busy with other work.

## Where it's kept

`ci_proofs`: one row a passing watched run, its lists compressed (4 MiB at most), the newest 32 of a
check for changes and 32 for landings. `crates/code-control/src/ci/proof.rs` decides;
`receipt.rs` answers. Beside it: `green.rs`, `strict.rs`, `risk.rs`, `look.rs` (`ci_looks`,
`ci_look_verdicts`), `estimate.rs` and `starter.rs`.
