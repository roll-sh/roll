# roll CI: runners

Checks run in **runners**: long-lived sandboxes kept warm for a repo, where each check starts as
a process instead of getting a container of its own. A check that used to pull, create, copy the
whole tree, run and remove a container now leases a slot in a running runner, gets only the
files that changed, and starts at once. Several checks share a runner. Build outputs and
dependency caches stay between them, so builds are incremental.

This page covers the runner half of roll CI: where checks run, what they share and what they
never share. The code is `crates/code-preview/src/pool/` (the pool and its Docker backend) and
`crates/code-preview/src/runner.rs` (the checks runner on top).

## What a runner is

A runner is one long-lived container on the repo's owner node, kept for one **key**:

- the repo,
- the **stage**: a change's checks, or what decides a landing (see [Trust](#trust)),
- the check's image,
- the roll secrets environment the check gets (`secrets = "…"`), if any.

Checks with the same key share runners. Checks with different keys never do. Only trees that are
all the repo's own run in runners (see [Trust](#trust)).

Inside, a runner runs nothing but a shell waiting on its input. Each check is a `docker exec`
into it. What roll needs inside the user's image comes from a read-only volume at `/roll/tools`
(a static busybox), and Docker's init starts each check, so nothing but `sh` is assumed in the
image.

## How checks share one

A runner has **slots**: work trees at `/workspace/0`, `/workspace/1`, … Each running check has
one, so up to eight checks run in one runner at once (`ROLL_CODE_RUNNER_SLOTS`). A slot keeps
its tree between checks. A check prefers the slot that last ran the same check, for its build
outputs.

Checks are **packed** by what they ask for. Each check's `cpus` and `memory` (`roll.toml`,
default 1 CPU and 1 GiB) count against its runner's size (default 4 CPUs and 8 GiB, or the
check's own size when it asks for more). A check goes to a running runner of its key with room.
If none has room, it wakes an asleep runner of its key or starts a new one. The node's bound
(`ROLL_CODE_NODE_CPUS`, `ROLL_CODE_NODE_MEMORY_MB`) caps all awake runners and single-use
containers together. To make room, idle runners go to sleep, least recently used first. When
nothing can make room, the check waits its turn.

Running a check in a slot:

1. **Sync.** The slot's tree is moved to the check's changeset (below), in the same round trip
   that starts the check.
2. **Run.** The check runs as `sh -c <run>` in its slot. Its output streams into its summary.
3. **Release.** Whatever the check left running is ended. Then, before the check's result
   counts, a second exec reads the runner from the kernel's side (`/proc` and the cgroup's
   counters). If a process runs outside every live check's tree, or the runner hit its memory or
   process limit, the check may not be reported as it ended (see [Lost jobs](#lost-jobs)).

A check's summary says how it ran: `passed in 12.0s, warm, 3 files synced`. Possible notes:

- `warm`: the runner was already running.
- `woke its runner`: the runner was asleep and was started again.
- `new runner`: a runner was made for this check.
- `nothing to sync`, `N files synced`, `N files synced in full`, `N files copied`: what the sync
  did.

The result carries its timings for metering: time queued, syncing and running, and time to the
first output (`code_control::Timings`).

## What is kept between jobs, and what never is

**Kept** in a slot:

- **Tracked files.** They end up exactly as the changeset has them. The next sync writes only
  what changed between the slot's changeset and the new one (the store's diff, as
  `Store::checkout_delta` uses), plus whatever changed in the slot since its last sync.
- **What the repo ignores.** Files covered by the repo's own `.gitignore` files (`target/`,
  `node_modules/`, `dist/`) stay, so builds are incremental. Ignore patterns are matched with
  roll's glob table (`code_control::review::pattern`), never a recursive `**`.
- **The dependency cache.** It is mounted at `/roll-cache`, with the package managers' variables
  pointing into it (`npm_config_cache`, `CARGO_HOME`, `GOMODCACHE`…; `CACHE_ENV`). There is one
  cache per repo and stage, shared by the repo's runners of that stage.

**Never kept**:

- **Every other untracked file.** Files that are neither tracked nor ignored are removed before
  the next check runs.
- **Processes.** When a check ends, everything it started is ended with it. A job's processes
  are a tree under its own init (a child subreaper), so a daemon that double-forks stays in that
  tree.
- **A scan roll is unsure of.** If roll can't read a scan (for example, a name with a newline, or
  more output than a scan should have), or a directory on the way is a symlink or a file, the
  slot is emptied and copied fresh.

How changes are found: **nothing a job can write is believed.** roll keeps each slot's
changeset, the time its last sync ended, its prunes and its job's process on the host, never in
the runner. It persists them under `<home>/code/runners` for a restarted node. Every sync starts
with a scan, in the same exec, for what changed in the slot since that time, by ctime. A job
can't set ctime back. So a job that edits a tracked file and backdates it, or writes into a
neighbouring slot while it's idle, is caught by the next sync of that slot. The scan also lists
every entry of each directory that changed, so a deleted tracked file shows up as missing.
Ignored directories the repo doesn't track are skipped by later scans.

A full copy is made in three cases:

- the slot is new,
- roll holds nothing for it (its last sync didn't finish, or the node lost its state),
- a `.gitignore` changed, since what stays may then have changed anywhere.

A full copy rewrites every tracked file but still keeps ignored outputs. Only a fresh copy (a
doubt) empties the slot.

Syncs never write outside their slot. Before anything is removed or written, every directory on
its way is checked to be a real directory, never a symlink. Tar entries replace what they
overwrite instead of writing through it. Pushed trees are hostile: their contents come from
`Store::materialize` / `checkout_delta` (for whole trees, a work tree from `Code::checkout`,
leased only while it's read) or from the store's blobs.

## Trust

- **Two stages.** A runner and its cache belong to one stage, and nothing crosses between them:
  - `change`: a change's checks on its head, before anything decided it may land.
  - `landing`: everything that decides or guards the default branch. That covers merge queue
    batch tips, their baselines and bisects, post-merge runs on the default branch, and finding
    the culprit of a red one.

  A landing runner and its cache are only ever written by trees the repo's own landing rules
  admitted. A file a change's check left in `target/`, or put in the cache, can never make a
  landing's check pass.
- **Within a stage, writers share.** Checks of one key share ignored files, the cache, and the
  runner while they run. So a repo's writers can influence each other's change-stage checks
  through that shared state, the same way they can on any persistent CI runner (GitHub Actions'
  caches give a branch's writers the same trust). Tracked files are always exactly the
  changeset's. A check that must share nothing at all says `fresh = true`.
- **Code from outside the repo** runs only after a writer's `approve-run`, one head at a time, as
  before. That's a fork's pull request (`trusted: false`). Any tree holding such code always gets
  a single-use container of its own: no runner, no cache, no tree anyone else uses. That covers
  the fork's own head, and a merge queue batch, bisect step or baseline that includes it. The
  caller says so on the tree it hands the runner (`code_control::Tree::trusted`); nothing infers
  it.
- **Secrets.** A check that names `secrets` shares runners only with checks of the same repo and
  the same environment: the environment is part of the key. Values reach the check by name, in
  the environment of the `docker exec` that starts it, never on a command line. They are masked
  in its output.
- **`fresh = true`.** A check that sets it gets a container of its own every run, as before
  runners existed:

  ```toml
  [checks.release]
  image = "rust:1"
  run = "./release-dry-run.sh"
  fresh = true
  ```

- **Hardening.** Runners and roll CI's single-use check containers get:
  - an init,
  - no new privileges,
  - a process limit,
  - memory without swap and a CPU limit,
  - gVisor's `runsc` when Docker has it (`ROLL_CODE_RUNNER_RUNTIME`),
  - a bridge network of their own (`roll-code-checks`) with traffic between its containers off,
  - only the capabilities a check needs. They keep `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`,
    `SETUID`, `SETGID` and `KILL`: package managers running as root need them (`apt-get`
    switches user, `apk` and `dpkg` `chown`). They drop the rest of Docker's default set, which
    CI never needs: `NET_RAW`, `MKNOD`, `SYS_CHROOT`, `SETFCAP`, `SETPCAP`, `AUDIT_WRITE` and
    `NET_BIND_SERVICE`.

  `ROLL_CODE_RUNNER_CAPS` replaces the kept list (`none` keeps nothing). roll previews' seed runs
  start through the same code with the flags they always had.

## Lost jobs

A check is **lost** in any of these cases, and is never reported green or red:

- Its runner was killed or went away.
- Its runner hit its memory or process limit while the check ran, and the check failed. The
  kernel kills or refuses some process in the runner, not necessarily one of the check that
  caused it. A neighbour's fork bomb is not this check's failure.
- A process runs in the runner outside every live check's tree: something escaped its job.
- The check took down what supervised it, or its timeout's kill couldn't be confirmed.

Each lost check runs once more, alone, in a single-use container sized to what it asked for. The
summary says so (`its runner hit its memory or process limit; ran again in a container of its
own`), and the second run's result shows whose doing it was. A runner that went away, was
escaped into, or lost a check's supervisor is removed. Its other checks end as lost and run again
alone too.

## Timeouts

A check's timeout ends that check's whole process tree and nothing else in the runner. The tree is
the one under the check's init. roll keeps that init's pid and start time on the host. Everything
in the tree is stopped first, until no new process appears, then killed.

## Lifecycle

- **Starting.** The first check of a key on a node starts a runner. Its image is pulled if
  needed.
- **Asleep.** A runner with no checks sleeps after `ROLL_CODE_RUNNER_IDLE_S` (default 5 minutes).
  An asleep runner is stopped, but its disk is kept, so its slots' trees and build outputs are
  still there. Waking it is a `docker start`. A runner also sleeps early when the node needs room
  for another.
- **Removed.** A runner is removed in three cases:
  - it slept longer than `ROLL_CODE_RUNNER_KEEP_S` (default a day),
  - the node keeps more than `ROLL_CODE_RUNNERS` (default 64), least recently used first,
  - its repo is deleted or moves to another node. The repo's cache goes with it.
- **After a restart.** The node adopts the runners its previous process left (labelled with its
  home). It stops them, which ends whatever they ran, and keeps them asleep. What it kept about
  each slot (`<home>/code/runners`) makes the slot's first check after a restart a delta: a scan
  finds what changed since that slot's last sync. A slot it holds nothing for gets a full sync.
- **Disk.** At most every five minutes, a runner's slots and its cache are measured after a check.
  Past `ROLL_CODE_RUNNER_DISK_MB`, its least recently used idle slots are emptied, then its
  cache (when nothing of its repo and stage is running). Both are logged.
- **On the owner only.** A repo's runners live only on the node that owns the repo. Checks run
  there (`Code::owns_repo`). When a node loses a repo, it removes the repo's runners.

The pool exposes counters (`Pool::counts`: runners made, woken, slept, removed, lost jobs, warm
starts, syncs by kind, files synced), as `Code::checkout_counts` does for work trees.

## Limits and settings

| Setting | Default | What it does |
|---|---|---|
| `ROLL_CODE_RUNNER_CPUS` | `4` | a runner's CPUs, unless one check asks for more |
| `ROLL_CODE_RUNNER_MEMORY_MB` | `8192` | a runner's memory |
| `ROLL_CODE_NODE_CPUS` | the host's CPUs | the most all awake runners and single-use containers use together |
| `ROLL_CODE_NODE_MEMORY_MB` | half the host's memory | the same for memory, leaving the rest to Postgres computes, previews and roll |
| `ROLL_CODE_RUNNER_SLOTS` | `8` | slots (checks at once) per runner |
| `ROLL_CODE_RUNNERS` | `64` | runners kept on a node, awake or asleep |
| `ROLL_CODE_RUNNER_IDLE_S` | `300` | how long a runner with no checks stays awake |
| `ROLL_CODE_RUNNER_KEEP_S` | `86400` | how long an asleep runner is kept |
| `ROLL_CODE_RUNNER_RUNTIME` | `auto` | `auto` (`runsc` when Docker has it), `default`, or a runtime's name |
| `ROLL_CODE_RUNNER_CAPS` | `CHOWN,DAC_OVERRIDE,FOWNER,FSETID,SETUID,SETGID,KILL` | the capabilities check containers keep (`none`: none) |
| `ROLL_CODE_RUNNER_DISK_MB` | `20480` | the most a runner's slots and its cache hold on disk before the least recently used go |
| `ROLL_CODE_RUNNER_CONCURRENCY` | `2` | on Fargate only: checks at once from one node (each its own task) |

Why these defaults:

- **4 CPUs and 8 GiB per runner.** That fits four default checks (1 CPU and 1 GiB each), or one
  build with a few linters beside it. That is about what one repo's checks of one head want. It
  is small enough that one repo's runner doesn't take a node.
- **The host's CPUs and half its memory for the node.** CPU is shared fairly by the kernel, so
  the whole host is offered. Memory is where a node gets hurt, so half stays for everything else.

## On the fleet

`ROLL_CODE_RUNNER=fargate` keeps one Fargate task per check run in this change.

The pool is written against `code_preview::pool::Backend`, which says nothing about Docker:
create, wake, sleep and remove a runner; adopt what a previous process left; start a job in a
slot (syncing its tree first); stop one job; release a slot (what became of the runner); measure
and trim its disk. The next wave puts the same pool
on:

- **Fargate**, as long-lived tasks that run a job-pulling agent,
- **agent37 sandboxes**,
- **customers' own machines** through the same agent.

There, the sync's rules (`pool/sync.rs`: what changed, what's ignored, when to doubt) stay the
same. The agent fetches the files itself instead of roll pushing a tar.

Not done yet:

- runner time metered per owner (the timings are there),
- full logs with a live stream,
- the runs API, MCP tools, `roll ci …` and the dashboard.

## Measured

On ai-server, 2026-12-04 at 23:05: 36 cores shared with other tenants, load 45–51 during the run.
Docker 29.9 with runc (no gVisor), image `busybox:1.37`, a repo of 200 small files, debug build.
Every warm sync starts with a scan of its slot, and every warm run waits for the after-job look
at its runner before its result counts (see [Trust](#trust)).

Method: `cargo test -p code-preview --test docker measure_cold_and_warm -- --ignored --nocapture`
(`MEASURE_ROUNDS=10`). It runs one check (`echo hi`) two ways:

- **cold**: `fresh = true`, a container of its own: create, copy the tree, start, remove. This is
  how every check ran before runners.
- **warm**: in a runner. The first warm run makes the runner and isn't counted.

Every run is on a new changeset that changes one file, so each warm run syncs a delta. The two
arms take turns:

- **first output**: from asking for the run to the check's first output line. 10 rounds, the arm
  that goes first alternating.
- **20 checks**: total time for 20 checks on 20 successive changesets, one after another. Blocks
  of 20 alternate cold, warm, warm, cold, cold, warm. Each total includes landing its 20
  changesets, the same in both arms.

| | cold: median (min–max) | warm: median (min–max) |
|---|---|---|
| first output (n = 10 each) | 612 ms (518–780) | 120 ms (100–221) |
| 20 checks (n = 3 each) | 38.6 s (28.0–43.9) | 8.2 s (6.8–10.8) |

The 70 warm runs synced 71 files in all: one changed file each, plus the first run's copy of the
200-file tree.

An earlier run (before the scan moved into every sync and the after-job look became blocking) at
load 50–62 measured 874 → 314 ms and 34.9 → 10.4 s. The two runs differ more by the machine's
foreign load than by those changes. Load moved times by 3–4× between neighbouring runs of one arm.

On a loaded host, most of a warm start is the `docker` CLI: about 150–250 ms per call at load 70+,
against about 70 ms for the same exec through the Engine API socket. A warm run makes one call
to scan, sync and start, and one more to look at the runner after the job. Moving the exec onto
the socket (as roll apps' `runtime/engine.rs` does) is the next step down.
