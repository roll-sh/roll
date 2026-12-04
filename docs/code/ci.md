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
- the check's image,
- the roll secrets environment the check gets (`secrets = "…"`), if any.

Checks with the same key share runners. Checks with different keys never do. Only the repo's own
heads run in runners (see [Trust](#trust)), so a key always belongs to code the repo's writers
pushed.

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
3. **Release.** Whatever the check left running is ended. The slot is scanned for what the check
   changed. A check that passed is reported before the scan. Its slot stays taken until the scan
   ends.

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
  `Store::checkout_delta` uses), plus whatever the last check in the slot changed.
- **What the repo ignores.** Files covered by the repo's own `.gitignore` files (`target/`,
  `node_modules/`, `dist/`) stay, so builds are incremental. Ignore patterns are matched with
  roll's glob table (`code_control::review::pattern`), never a recursive `**`.
- **The dependency cache.** It is mounted at `/roll-cache`, with the package managers' variables
  pointing into it (`npm_config_cache`, `CARGO_HOME`, `GOMODCACHE`…; `CACHE_ENV`). There is one
  cache per repo, shared by the repo's runners.

**Never kept**:

- **Every other untracked file.** Files that are neither tracked nor ignored are removed before
  the next check runs.
- **Processes.** When a check ends, everything it started is ended with it. A job's processes
  are a tree under its own init (a child subreaper), so a daemon that double-forks stays in that
  tree.
- **A scan roll is unsure of.** If roll can't read a scan (for example, a name with a newline, or
  more output than a scan should have), or a directory on the way is a symlink or a file, the
  slot is emptied and copied fresh.

How changes are found: after each check, a scan lists what changed in the slot since its sync, by
ctime. A job can't set ctime back. The scan also lists every entry of each directory that
changed, so a deleted tracked file shows up as missing. Ignored directories the repo doesn't
track are skipped by later scans.

A full copy is made in three cases:

- the slot is new,
- its last sync didn't finish, so it can't say which changeset it holds,
- a `.gitignore` changed, since what stays may then have changed anywhere.

A full copy rewrites every tracked file but still keeps ignored outputs. Only a fresh copy (a
doubt) empties the slot.

Syncs never write outside their slot. Before anything is removed or written, every directory on
its way is checked to be a real directory, never a symlink. Tar entries replace what they
overwrite instead of writing through it. Pushed trees are hostile: their contents come from
`Store::materialize` / `checkout_delta` (for whole trees, a work tree from `Code::checkout`,
leased only while it's read) or from the store's blobs.

**What sharing means for trust.** Checks of one key share ignored files, the cache and the
runner's processes while they run. A check of one change can therefore affect what a later check
of the same repo sees in ignored files and the cache. This is the same trust GitHub Actions
caches give a branch's writers. A check that must start clean says `fresh = true`.

## Trust

- **A head from outside the repo** (a fork's pull request, `trusted: false`) runs only after a
  writer's `approve-run`, one head at a time, as before. It always gets a single-use container
  of its own: no runner, no cache, no tree anyone else uses.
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

- **Hardening.** Runners and single-use check containers are hardened as the agents' Docker
  sandboxes are:
  - an init,
  - no new privileges,
  - every capability dropped (`ROLL_CODE_RUNNER_CAP_ADD` adds some back),
  - a process limit,
  - memory without swap and a CPU limit,
  - gVisor's `runsc` when Docker has it (`ROLL_CODE_RUNNER_RUNTIME`),
  - a bridge network of their own (`roll-code-checks`) with traffic between its containers off.

  An image that needs root's usual capabilities to install packages at check time (`apt-get`)
  needs them added back, or a prebuilt image.

**Lost jobs.** A runner can be killed, or run out of memory. When that happens, the kernel kills
some process in the runner, not necessarily one of the check that used too much. Every check
that ended badly in that window is **lost**, never green. Each lost check runs once more, alone,
in a single-use container sized to what it asked for. The summary says so (`its runner ran out
of memory; ran again in a container of its own`), and the second run's result tells whose memory
it was. A runner that went away is removed.

**Timeouts.** A check's timeout ends that check's whole process tree and nothing else in the
runner. Everything in the tree is stopped first, until no new process appears, then killed.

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
  home). It stops them, which ends whatever they ran, and keeps them asleep. Each slot records the
  changeset its last sync wrote and when, so its first check after a restart is still a delta: a
  scan finds what changed since. A slot caught mid-sync records nothing and gets a full sync.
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
| `ROLL_CODE_RUNNER_CAP_ADD` | none | capabilities added back to check containers (`CHOWN,SETUID,SETGID`) |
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
slot (syncing its tree first); stop one job; release a slot. The next wave puts the same pool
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

On ai-server, 2026-12-04: 36 cores shared with other tenants, load 50–62 during the run. Docker
29.9 with runc (no gVisor), image `busybox:1.37`, a repo of 200 small files, debug build.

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
| first output (n = 10 each) | 874 ms (572–1833) | 314 ms (120–1237) |
| 20 checks (n = 3 each) | 34.9 s (26.3–36.9) | 10.4 s (5.9–11.8) |

The 70 warm runs synced 71 files in all: one changed file each, plus the first run's copy of the
200-file tree.

On a loaded host, most of a warm start is the `docker` CLI: about 150–250 ms per call at this
load against about 70 ms for the same exec through the Engine API socket. A warm run makes one
call to sync and start, and one more to scan after it. Moving the exec onto the socket (as roll
apps' `runtime/engine.rs` does) is the next step down. Spread is wide on this machine: the
foreign load moved run times by 3–4× between neighbouring runs of the same arm.
