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
   counts, the host freezes the runner and reads its processes and execs through the Engine API
   (see [Trust](#trust)), and an exec reads the cgroup's counters. If a process runs outside every
   live check's tree, or the runner hit its memory or process limit, the check may not be
   reported as it ended (see [Lost jobs](#lost-jobs)).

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

How changes are found: **nothing a job can write is believed** (see [Trust](#trust) for where
each rule lives). roll keeps each slot's changeset, the time its last sync started, and its
prunes on the host. They are persisted under `<home>/code/runners` for a restarted node. Every
sync runs in the job's own exec, before the job starts:

1. It takes a new stamp first.
2. It lists every entry of the slot with its ctime, which no job can set back.
3. The host flags whatever changed since its own stamp from the last sync.
4. Changed files the slot tracks are hashed in the runner and compared with the changeset's
   bytes. A file that's byte for byte the same keeps its mtime, so builds stay incremental.
5. Everything else that changed is written again or removed.

This catches a job that edits a tracked file and backdates it, or writes into a neighbouring
slot while it's idle, or a write that lands while a sync is running: the next sync of that slot
sees it. Ignored directories the repo doesn't track are skipped by later scans, but only when no
`.gitignore` in the tree re-includes anything (`!build`).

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

Each claim below names the one function that enforces it, so it can be checked there.

**What runs where**

- **Code from outside the repo never reaches a runner or a cache.** That's a fork's pull request
  (`trusted: false`), run only after a writer's `approve-run`, one head at a time. A tree holding
  such code always gets a single-use container with no cache. That covers the fork's own head,
  and a merge queue batch, bisect step or baseline that includes it. The caller says so on the
  tree (`code_control::Tree::trusted`); nothing infers it.
  - Set in `Code::test_at` (`queue.rs`: `trusted(n)` over the batch's members) and in
    `Service::check_change`.
  - Obeyed in `CheckRunner::run` (`pooled` is `None` unless `tree.trusted`).
- **Two stages share nothing.** A runner and its cache belong to one stage. Nothing a change's
  check writes, in `target/` or in the cache, can reach what decides a landing.
  - `change`: a change's checks on its head.
  - `landing`: merge queue batch tips, their baselines and bisects, post-merge runs on the
    default branch, and finding the culprit of a red one.
  - Enforced by `pool::Key::stage` (part of the key in `Pool::step`) and by
    `pool::docker::cache_volume` (the cache's name holds the stage).
- **Within a stage, a repo's writers share.** Checks of one key share ignored files, the cache,
  and the runner while they run. A repo's writers can therefore influence each other's
  change-stage checks through that shared state, as on any persistent CI runner. Tracked files
  are always exactly the changeset's (below). `fresh = true` shares nothing: `CheckRunner::run`
  sends such a check to `CheckRunner::alone`.

  ```toml
  [checks.release]
  image = "rust:1"
  run = "./release-dry-run.sh"
  fresh = true
  ```

- **Secrets.** The roll secrets environment is part of a runner's key (`pool::Key::secrets`). A
  check with secrets shares a runner only with checks of the same repo, stage, image and
  environment. Values reach the check by name, in the environment of the `docker exec` that
  starts it, never on a command line (`pool::docker::exec`, `--env NAME`). They are masked in its
  output (`runner::mask`).
- **The dependency cache is not per secrets environment.** It is per repo and stage
  (`pool::docker::cache_volume`), so a check without secrets shares it with checks of the same
  repo and stage that have them. That adds no exposure:
  - A change-stage check's own `roll.toml` can already name any environment that isn't
    protected, and get its values outright.
  - Protected environments never reach checks at all (`SecretEnv::for_repo` refuses them).

  A check that must not share a cache with anything says `fresh = true`.

**What "this slot is exactly the changeset" rests on**

- **The host holds the slot's state, never the runner.** Changeset, stamp and prunes are in
  `pool::docker::Slot`, persisted by `DockerRunners::persist` (one writer at a time, through its
  own temporary file). Nothing is read back from a file in the container.
- **The stamp is taken before anything is looked at.** It's the first thing the job's exec does
  (`RUN` in `pool/docker.rs`). Whatever is written in the slot after that, by anyone, has a ctime
  at least as new, and the next sync flags it (`sync::Scan::flag`). A sync that can't take its
  stamp is refused before any job starts; only the second exec, a fresh copy, starts the job.
- **The scan is read strictly on the host.** Every entry is listed with no filtering in the
  runner (`RUN`: `find -print0 | xargs`). The listing comes in counted batches: kernel fields per
  line, then the names ending in NUL. `sync::parse_scan` rejects all of the following, and the
  slot is copied fresh:
  - a count that doesn't match,
  - a line that doesn't parse,
  - a name with a control character (a newline included) or that isn't a plain relative path,
  - a scan that failed or was cut off.
- **A changed file is kept only when it's byte for byte the changeset's.** The runner hashes it
  and the host compares the hash with the store's bytes (`sync::hash_candidates`, then
  `sync::delta`'s `same`). Anything else that changed is written again or removed (`sync::delta`,
  `sync::sort_untracked`).
- **Name prunes only when nothing re-includes.** A directory name skipped everywhere
  (`node_modules`) comes from the root `.gitignore`. It's dropped when any `.gitignore` in the
  tree has a `!` (`sync::root_prunes`).
- **Syncs never write outside their slot.** Every directory on the way is checked to be a real
  directory before anything is removed or written (`Plan::set_checks`, `RUN`'s check list). Tar
  entries replace what they overwrite.

**What "this runner is clean" rests on**

- **The host looks at every runner after every job, before the job's result counts.** It freezes
  the runner (`docker pause`, a few milliseconds) and reads, through the Engine API, its processes
  as host pid and parent pid only, plus each exec's host pid (`DockerRunners::verify`; the client
  is `engine.rs`). A frozen runner can't fork or exit while it's read, so a process that forks
  and exits continuously is still in the snapshot. Names never enter it.
- **A process is accounted for only in two ways** (`pool::docker::strays`):
  - it's the runner's own init or the shell under it, recorded when the runner started
    (`DockerRunners::note_own`);
  - it descends, by parent pid, from the exec of a job the host holds live (its token in the
    exec's arguments), or of one of roll's own scripts.

  Anything else — a process orphaned under the init, a parent not in the listing, a job's exec
  still running after its end, an answer that doesn't parse as numbers — and the runner is lost.
- **A lost runner takes its stage with it.** Every runner of that repo and stage is removed, and
  their cache is dropped, since a stray may have written it (`Pool::drop_stage`). Their checks
  end as lost and run again alone.
- **The in-container kill is only the first try.** At a job's end, and on a timeout, its tree is
  stopped and killed from inside, with parents read from `/proc/<pid>/status` (`TREE` in
  `pool/docker.rs`). A kill that fails ends the job unclean (exit 214, no end line), and a
  timeout's kill that isn't confirmed loses the runner. That holds on the normal path
  (`Pool::run`) and when a caller drops a run (`Held::drop`). Neither makes a result count: only
  `verify` does.

**Hardening.** Runners and roll CI's single-use check containers get the following
(`docker::Hardening::args`):

- an init,
- no new privileges,
- a process limit,
- memory without swap and a CPU limit,
- gVisor's `runsc` when Docker has it (`ROLL_CODE_RUNNER_RUNTIME`),
- a bridge network of their own (`roll-code-checks`) with traffic between its containers off,
- only the capabilities a check needs:
  - kept: `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `SETUID`, `SETGID` and `KILL`. Package
    managers running as root need them: `apt-get` switches user, and `apk` and `dpkg` `chown`.
  - dropped: the rest of Docker's default set, which CI never needs (`NET_RAW`, `MKNOD`,
    `SYS_CHROOT`, `SETFCAP`, `SETPCAP`, `AUDIT_WRITE`, `NET_BIND_SERVICE`).

`ROLL_CODE_RUNNER_CAPS` replaces the kept list (`none` keeps nothing). roll previews' seed runs
and preview jobs start through the same code with the flags they always had (`Job::hardened`
false).

Warm runners need Docker's local socket. Without it, every check gets a container of its own.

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
starts, syncs by kind, files synced, after-job looks and their time), as `Code::checkout_counts`
does for work trees.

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

On ai-server, 2026-12-05 at 08:00: 36 cores shared with other tenants, load 44–59 during the run.
Docker 29.9 with runc (no gVisor), image `busybox:1.37`, a repo of 200 small files, debug build.
Everything in [Trust](#trust) is on:

- Every warm sync takes its stamp first, lists the whole slot and hashes what changed.
- Every warm run waits for the host's after-job look at its runner before its result counts.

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
| first output (n = 10 each) | 561 ms (486–693) | 105 ms (99–296) |
| 20 checks (n = 3 each) | 20.6 s (20.5–20.6) | 7.0 s (5.5–7.8) |

What the warm run's checks cost:

| | median or mean (min–max) |
|---|---|
| warm sync: stamp, full listing, hashes of what changed, answer, start (n = 71) | 106 ms median (78–345) |
| after-job look: freeze, processes and execs through the Engine API, unfreeze, counters (n = 71) | 178 ms mean |

The 70 warm runs synced 71 files in all: one changed file each, plus the first run's copy of the
200-file tree. Taking the stamp before the scan costs nothing measurable here: it's the same one
file and one `stat` the sync took after its writes before. What it changes is the next sync, which
hashes the files the last one wrote. Here that's one file a sync: one `sha1sum` process, a millisecond or two.

The after-job look is on the way to every warm result. About 100 ms of it is the one `docker exec`
that reads the cgroup's counters. Through the Engine API, as the rest of the look already is,
it's the next step down, along with the job's own exec (as roll apps' `runtime/engine.rs` does).

Earlier runs, before the review's changes, at higher load: 874 → 314 ms and 34.9 → 10.4 s (load
50–62), then 612 → 120 ms and 38.6 → 8.2 s (load 45–51). Load moves times by 2–4× between runs on
this machine. Compare the arms within one run, not runs with each other.
