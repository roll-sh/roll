# roll CI: where checks run

Every check runs in a **container of its own**, made for the run and removed when it ends. What
makes a check fast is not a container kept warm but a **blessed state** kept per repo: the
default branch head's tracked tree, written by roll, plus the build outputs and the dependency
cache of passing runs of landed trees. A run of a change starts on it, sees only the files its
changeset changes on top, and builds incrementally. Whatever it writes is thrown away. Only a
landed tree's passing run can add to the blessed state, and only through roll.

This page covers the runner half of roll CI: where checks run, what they share and what they
never share. The code is `crates/code-preview/src/pool/` (the pool, the layers roll writes and
the Docker backend) and `crates/code-preview/src/runner.rs` (the checks runner on top).

## A run

1. **Room.** The run waits for room on the node: its `cpus` and `memory` (`roll.toml`, default 1
   CPU and 1 GiB) against the node's bound (`ROLL_CODE_NODE_CPUS`, `ROLL_CODE_NODE_MEMORY_MB`).
   Runs are packed by what they ask for; there are no slots.
2. **Image.** The check's image is pulled if it isn't on the node.
   Everything that refuses a check without its secrets (its size, its image) is decided here,
   before any secret is read (`Pool::admit`). Only then are the values of its `secrets`
   environment read, for a run about to start: a check waiting for room holds none, so an
   environment made protected or unlinked meanwhile, or a value rotated, isn't missed, and no
   audit row is written for a check that never ran (`CheckRunner::run`). On the CLI and Fargate
   paths a check takes its slot first too; its size and image are checked when its container is
   prepared, after its secrets, as before.
3. **Workspace.** Warm: roll writes the difference between the blessed state's head and the
   run's changeset into a new, empty writable layer of the run's own (below). Cold: the whole
   tree is copied into the run's container.
4. **Run.** A container of the check's image, hardened ([Hardening](#hardening)), runs
   `sh -c <run>` in `/workspace`. Its output streams into its log and summary.
5. **End.** Its output is read to its end ([ci-runs.md](ci-runs.md#logs), "Read to its end"),
   then the container is removed, with every process it started. A warm run's writable layer
   is thrown away, unless the run is promoted ([Promotion](#promotion)).

A check's summary says how it ran: `passed in 12.0s, warm, 3 paths written`, or
`passed in 14.1s, cold: fresh = true`. The result carries its timings for metering: time
queued, preparing (`sync`) and running, and time to the first output (`code_control::Timings`),
and what its size costs where it ran (`Timings::billing`). Every run is a record with its whole
output, and its cost: [ci-runs.md](ci-runs.md).

## Starting without a roll.toml

A repo that declares no checks gets a suggestion, on its CI page, from `roll code ci init` or the
`suggest_ci_checks` tool. roll reads its GitHub Actions workflows first (their jobs are commands its
people chose), and without one it can run, its manifests: `package.json`, `Cargo.toml`, `go.mod`,
`pyproject.toml` and others. No model is asked.

Nothing runs and nothing is changed until someone opens the suggestion as a change. Its checks run
there first, so you see them work before they land. What roll can't run as it is (a job that needs
services, another operating system) is listed with the reason, never dropped silently.

## The blessed state

One blessed state is kept per **key**: the repo, the check, the check's image and the roll
secrets environment it gets (`pool::Key`). Another image or environment is another key, so a
change of image starts from scratch.

A blessed state is a **generation**: an immutable stack of layers, oldest first
(`pool::Generation`).

- The first generation of a key is the default head's tracked tree, written by roll from the
  store (`layers::base`).
- Each promotion adds two layers on top: what a passing landed run wrote, and a fixup roll writes
  (below). The result is the next generation.
- Generations are never changed. A run holds the generation it started on until it ends; runs
  that start at once share one. A layer is removed once no generation holds it
  (`pool::LayerRef`'s drop, then `Pool::collect`).
- A generation past `max_layers` (16) is **flattened** in the background into one layer of what
  it shows (`Pool::flatten`), and replaces it only if nothing moved the state meanwhile. The
  kernel takes a run's layers as one mount option string of at most a page, which bounds how
  many a run can stack (`Backend::max_lowers`); flattening keeps far below it.

### How a run sees it

Through a layered file system. With Docker that's overlayfs, through `local` volumes of type
`overlay` (`pool/docker.rs`). Both `/workspace` and `/roll-cache` (the package managers' cache,
with `npm_config_cache`, `CARGO_HOME`, `GOMODCACHE`… pointing into it; `CACHE_ENV`) are:

- the generation's layers, read-only, below,
- a writable layer of the run's own, new and empty, on top.

Before the container exists, roll writes `delta(generation head → the run's changeset)` into the
run's writable layer (`layers::delta`, from the store's diff, O(change)): the files that differ,
and a **whiteout** for each one deleted, which hides it in the layers below. Nothing is scanned,
stamped or hashed: the run's workspace is the generation plus what roll wrote, and the
generation is exact by construction ([Promotion](#promotion)).

Everything the job writes lands in its writable layer: edits to tracked files, untracked files,
build outputs, cache entries. The layers below never change. When the run ends, its layer is
removed, unless it's promoted.

Every overlay mount's options are pinned (`pool::docker::MOUNT_OPTIONS`), never left to the
host's module defaults, because what a layer holds depends on them:

- `redirect_dir=nofollow`: a job that renames a directory from the layers below gets it copied
  up whole into its own layer. With `redirect_dir=on` the layer would hold only an empty
  directory with a redirect, which a listing can't see: `mv src moved` would leave `moved/`'s
  files out of the fixup, and `rm -rf lib && mv src lib` would put `src`'s files under a tracked
  `lib/`, both carried into the next generation.
- `metacopy=off`: a changed file's data is always in the layer that changed it, never a pointer
  to a layer below.
- `index=off`: nothing ties a layer to the inodes of the stack it was made on, so it can sit under
  later runs and be flattened.

The probe ([Fallback](#cold-runs)) reads them back from the kernel: the mount's line in
`/proc/self/mountinfo`, which shows an option only when it differs from the overlay module's
default, and the module's defaults for the rest (`/sys/module/overlay/parameters`). So
`metacopy` and `index` are in force when the mount says `off` or their parameters are `N`, and
`redirect_dir=nofollow` when the mount says so or both `redirect_dir` and `redirect_always_follow`
are `N` (the kernel's default is then `nofollow`, and the mount line leaves it out). A node whose
kernel ignores or rewrites them runs cold, and says why.

### Promotion

A run's writable layer becomes part of the next generation only when all of these hold
(`Pool::try_promote`):

- It's a landed tree's run: the landing stage (a queue batch's tip, a post-merge run of the
  default branch, a baseline or bisect step) and trusted ([Trust](#trust)).
- It passed.
- Its tree is the default branch's head, or becomes it. A queue batch's run waits while the head
  is still where it was when the run started; once anything else lands, or after ten minutes, it
  is passed over.
- The blessed state is still the generation it ran on.
- No promotion of the key happened within `ROLL_CODE_RUNNER_PROMOTE_S` (default 60 s).

Then roll lists the run's writable layer (strictly: anything it can't read, and nothing is
promoted; `layers::parse_listing`) and writes a **fixup** layer from the store on top of it
(`layers::fixup`), O(what the job wrote + the change):

- every tracked path the job's layer holds (an edit, a file where a directory was) is written
  again from the new head;
- every tracked path the job's layer hid (a whiteout, or a directory it removed and made again,
  read from the run's merged view) comes back;
- every untracked entry the new head's ignore rules don't cover is whited out;
- every tracked directory the job's layer holds is written again as `0755`, root's (a job's
  `chmod 000 src` doesn't survive).

Bounds keep a promotion from filling the node, and a run that passes one is not promoted
(logged, counted in `PoolCounts::too_big`, and said on the run: `not kept for the next runs: …`):

- **Apparent size** (`ROLL_CODE_RUNNER_PROMOTE_MAX_MB`, default 8 GiB): what the run's layer,
  workspace and cache, would take written out, a sparse file counted whole
  (`Backend::upper_usage`). A 1 TiB sparse file is a few KiB on disk but would be written whole
  by a flatten. A Rust `target/` past 8 GiB isn't kept either: raise this with
  `ROLL_CODE_RUNNER_DISK_MB`.
- **Entries** (`ROLL_CODE_RUNNER_PROMOTE_MAX_ENTRIES`, default 600,000): files, directories and
  links in the run's layer, workspace and cache together. A cache of millions of empty files has
  no bytes to speak of, but every one is an inode, and inodes run out before bytes do.
- **The listing** (64 MiB, about 600,000 paths at 100 bytes each): a `node_modules` or `target/`
  with more entries than that isn't promoted. Such a repo's runs stay warm on the tracked tree and
  the last state that was kept, but rebuild what they'd otherwise have kept each time.

Empty untracked directories a job made can remain (git doesn't track directories); every file in
them that the rules don't cover is whited out.

So the next generation holds exactly the new head's tracked files, plus the ignored outputs and
the cache the run wrote. Ignore patterns are matched with roll's glob table
(`code_control::review::pattern`), never a recursive `**`.

**A `.gitignore` change** changes what an output is everywhere, so:

- a run whose changeset changes a `.gitignore` relative to the generation runs cold;
- once the default head has moved past a `.gitignore` change, the key's blessed state starts
  again from the head's tracked tree (`Pool::warm`, `Pool::base`).

## Cold runs

A run is cold, with the whole tree copied into its own container and nothing kept, when:

- its tree holds code from outside the repo ([Trust](#trust)),
- its check says `fresh = true`,
- its changeset changes a `.gitignore`,
- the repo has no default branch head yet,
- layered volumes can't be made on the node (below).

```toml
[checks.release]
image = "rust:1"
run = "./release-dry-run.sh"
fresh = true
```

**Fallback.** When the pool starts, it pulls the helper's image (`Backend::prefetch`), and makes
nothing else: a process that never runs a check leaves nothing on the host (adopting after a
restart, and the disk look, make nothing either where there's no store yet). The first warm run
probes, with the mount options runs get (`DockerBackend::ready`): an overlay volume over a layer, a whiteout the helper
makes in it hiding a file below, a container's write landing in the writable layer, and a
directory it renames copied up whole, and the options it was mounted with. If any of that fails,
roll logs why (the probe's exit says which step: an overlay that doesn't behave, `redirect_dir`
or `metacopy`/`index` not in force, or Docker's own error) and the node's checks run cold; the
probe runs again after 30 s, doubling to 30 minutes, until it passes (`Pool::layered`).
`PoolCounts::fallback` counts the cold runs, `PoolCounts::probes_failed` the failed probes, and
`Pool::cold_because` says what to fix while the node is cold.

Rootless Docker and `userns-remap` change what the probe can do:

- Rootless Docker mounts overlayfs in its user namespace only from Linux 5.11 (otherwise its
  storage is fuse-overlayfs, and `local` volumes of type `overlay` fail). There, opaque
  directories are marked with `user.overlay.*` attributes, which the same setup reads back
  consistently.
- Under `userns-remap`, containers can't `mknod` (Docker's documentation, "user namespace known
  restrictions"). Whiteouts need it, so the probe fails and the node runs cold, unless the kernel
  allows whiteout devices to unprivileged users.

Neither is tested here: ai-server runs rootful Docker without remapping.

## Trust

Each consequence below names the one function that enforces it, so it can be checked there.

- **Nothing a run writes reaches another run, unless roll promotes it.** A run's writes go to
  its own writable layer, which is removed when it ends (`Pool::run`, `Backend::drop_upper`).
  That covers tracked files, untracked files, ignored outputs and the cache. A second run of the
  same change starts from the same generation as the first.
- **Only a passing landed tree's run is promoted, and only exactly.** `Pool::run` offers a run
  only when it's of the landing stage and passed; `Pool::try_promote` takes it only when its tree
  is the default head and the state didn't move; `layers::fixup` makes every tracked file the
  head's and hides every untracked file the head's rules don't cover. What's promoted is what a
  landed change's run built: code the repo's writers landed.
- **Code from outside the repo never sees or touches a blessed state.** That's a fork's pull
  request (`trusted: false`), run only after a writer's `approve-run`, one head at a time, and a
  queue batch, bisect step or baseline that holds one. Such a tree always runs cold
  (`Pool::warm`). The caller says so on the tree (`code_control::Tree::trusted`, set in
  `Code::test_at` and `Service::check_change`); nothing infers it. Once such a batch lands, its
  tree is the repo's own: the post-merge run of the default branch is `trusted: true`
  (`Service::check_main`) and can be promoted like any landed tree's.
- **A job's processes end with its container.** Each run is its own container with its own PID
  namespace and Docker's init; when the job's shell exits, the container stops and every process
  in it is killed. Nothing runs in a container another run uses (`DockerBackend::run`).
- **Roll's own writes never run job code.** Layers and writable layers are written by roll's
  helper container, which runs only roll's commands: Docker's tar extraction, `mknod`, `mv`,
  `rm`, `find`, `stat` (`pool/docker.rs`). Its image is pinned by digest (`HELPER_IMAGE`); it has
  no network, a read-only root, no new privileges, and only `MKNOD` (whiteouts) and `CHOWN`,
  `DAC_OVERRIDE`, `FOWNER` (writing layers whoever owns their files) of the capabilities; its
  throwaway containers (the probe, listing a run's view, flattening) are the same. A whiteout
  whose directory resolves outside its layer is refused (`APPLY`). A job never sees the store;
  it sees only its two volumes.
- **A tree is written only as `Store::materialize` would.** A pushed tree can name a path twice,
  or put entries under a file; roll refuses either before anything is written
  (`layers::TarOut::claim`, `layers::once_each`), whatever Docker's extraction would do with it.
- **Secrets.** The roll secrets environment is part of the key (`pool::Key::secrets`), so a
  blessed state is only ever seen by runs of checks that get the same environment. Values reach
  the container as Engine API `Env` values over the daemon's socket, never on a command line
  (`DockerBackend::config`), and are masked in its output (`runner::mask`). Protected
  environments never reach checks (`SecretEnv::for_repo` refuses them).

### Hardening

Roll CI's check containers, warm or cold, get (`DockerBackend::config`, and
`docker::Hardening::args` for the CLI path):

- an init,
- no new privileges,
- a process limit (1024),
- memory without swap and a CPU limit,
- gVisor's `runsc` when Docker has it (`ROLL_CODE_RUNNER_RUNTIME`),
- a bridge network of their own (`roll-code-checks`) with traffic between its containers off,
- only the capabilities a check needs:
  - kept: `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `SETUID`, `SETGID` and `KILL`. Package
    managers running as root need them: `apt-get` switches user, and `apk` and `dpkg` `chown`.
  - dropped: the rest of Docker's default set, which CI never needs (`NET_RAW`, `MKNOD`,
    `SYS_CHROOT`, `SETFCAP`, `SETPCAP`, `AUDIT_WRITE`, `NET_BIND_SERVICE`). Without `MKNOD` a
    job can't make the character devices overlayfs uses for whiteouts.

`ROLL_CODE_RUNNER_CAPS` replaces the kept list (`none` keeps nothing). It can't keep `MKNOD` or
`SYS_ADMIN`: rolld refuses to start with either (`Hardening::from_env`), as with them a check
could make what roll reads as overlayfs' own in its layer (a whiteout device, a
`trusted.overlay.*` attribute), and a promotion would carry it into the blessed state. Refusing
says what's wrong where running cold would hide it. roll previews' seed runs
and preview jobs start through the CLI path with the flags they always had (`Job::hardened`
false).

## A check on the change's preview

A check that says `preview = true` runs on its change's preview environment (roll previews):
the repo's own end-to-end tests, started by roll once the preview is up. The whole of it is in
[previews.md](../previews.md#your-own-tests-on-the-preview); what it changes for a run:

- **It waits before step 1.** Nothing of it starts until the change's preview is `ready` (or
  `sleeping`) at the head the check is for, as the change's record says it: no room, no image,
  no secret (`CheckRunner::await_preview`). The wait is bounded by the check's `timeout`, which
  then bounds its run as any check's.
- **Its job gets** `ROLL_PREVIEW_URL`, `ROLL_PREVIEW_URL_<NAME>` for each web service and, for a
  tree that is the repo's own, `ROLL_PREVIEW_BYPASS`: a key for that preview and that run, made
  after its secrets are read, masked in its output as a secret's value is, and ended when the
  run ends. Code from outside the repo ([Trust](#trust)) gets the addresses and no key.
- **It's a failure, not a run roll couldn't do,** when its preview failed at the head, no
  preview is coming, or none came up within its `timeout`: the summary starts `not run:` and
  says which. Nothing ran, so nothing is charged.
- **A new head cancels it**, waiting or running (`cancelled`; its container removed, its key
  ended; charged for the time its job had).
- **Only a change's head runs it.** The merge queue's run, the post-merge run and a probe
  settle it as `skipped` (only a change has a preview); no pass stands for it, none of its own
  is kept, and it's never deferred ([ci-decisions.md](ci-decisions.md)).
- **It runs on roll's own runner**, also for a repo with runners of its owner's
  ([ci-runners.md](ci-runners.md)): its key isn't sent to another machine yet.

It runs warm or cold as any check does; what it tests is behind the preview's URL, not in its
workspace.

## When a check can't run

A run reports facts (`code_control::Ran::outcome`):

- `RunOutcome::Ran`: the job's process started and ended on its own: its exit code, its
  timeout, or its out-of-memory kill. A timeout is reported only when the job was still running
  in its container when it fired.
- `RunOutcome::CouldntRun { cause, about }`: it never started, or its container went away while
  it ran. `about` names the part of the check's `roll.toml` table it concerns, when it concerns
  one, and then `cause` is `Spec`. The caller downgrades a `Spec` to `Roll` when that part of the
  table is the default branch's too.

Whose it is comes from what Docker answered: its status codes and the container's state. The one
message read is Docker's fixed one for a missing user, which its exit code (128, its default for
any start failure) doesn't tell apart; only its fixed parts are compared. Both paths (the
pool's Engine API and the CLI's single-use containers) use one rule for a refused start
(`docker::start_refused`), and the pool's pulls take Docker's refusals the CLI path reads too
(`docker::image_refused`) besides the statuses.

| What happened | `cause`, `about` |
|---|---|
| The registry refused the image: a pull answered 400, 401, 403 or 404 | `Spec`, `Image` |
| The container couldn't start and Docker's state says 126 or 127 (no usable `sh`) | `Spec`, `Image` |
| The container couldn't start: the image's `USER` (or group) isn't in its `/etc/passwd` | `Spec`, `Image` |
| roll secrets refused the environment (missing, protected, not the repo's) | `Spec`, `Secrets` |
| The check asks for more than the node runs at once | `Spec`, `Size` |
| The `roll.toml` doesn't load | `Spec`, `Table` |
| Anything else: the daemon erroring or unreachable, a registry erroring or a registry host that doesn't resolve (it can't be told from an outage here), roll secrets starting, the store, a container that went away | `Roll`, none |

Out of memory comes from the container's own cgroup event (Docker's `OOMKilled`).

## Lifecycle

- **After a restart.** The node removes every run container, run volume and writable layer its
  previous process left, and every layer that isn't sealed. It keeps each recorded generation
  (`<home>/code/ci/generations.json`) whose layers are all still there and sealed; other layers
  go (`Pool::adopt`).
- **Disk.** Every five minutes the store is measured by apparent size (a sparse file counts
  whole). Past `ROLL_CODE_RUNNER_DISK_MB`, the least recently used key's blessed state goes, one
  per look, with any candidate's layer (`Pool::check_disk`, `Pool::retire`).
- **Disk entries.** The same look counts the store's entries: past
  `ROLL_CODE_RUNNER_DISK_ENTRIES` (default 5,000,000), the least recently used state goes too.
- **Candidates.** Every path that replaces or drops a waiting candidate (a newer one, the head
  moving on, the state moving, its slot going) removes its layer and volumes.
- **A dropped run.** A run whose caller gives up part-way (the queue's timeout, a stopped queue)
  removes its container, its writable layer and its volumes before its room is given back, and
  its container once more a minute later, as a create cut short may still finish (`Inflight`,
  `PoolCounts::aborted`).
- **Containers' own volumes.** A check's container is removed with the anonymous volumes its
  image's `VOLUME`s made (`v=1`).
- **Unused keys.** A key unused for a week loses its blessed state.
- **On the owner only.** Checks run on the node that owns the repo (`Code::owns_repo`). When a
  node loses a repo, its blessed states go (`Runner::drop_repo`).

The pool exposes counters (`Pool::counts`: warm and cold runs, fallbacks, paths written, states
made, promotions, candidates passed over, runs too big to keep, failed probes, states started
again after a revert, dropped runs, flattenings, layers collected), and `Pool::cold_because`.

## What a blessed state carries, and when to reset it

A blessed state carries whatever passing landed runs left in ignored paths and in the cache: build
outputs, `node_modules`, a `CARGO_HOME/config.toml`, a tool's binary. Its tracked files are always
the head's ([Promotion](#promotion)), but an output or a cache entry a landed change wrote stays
after that change is undone: a `rustc` wrapper in `CARGO_HOME`, a replaced
`node_modules/.bin/jest`. It never leaves its key (the repo, check, image and secrets
environment), and code from outside the repo never sees it.

- **A revert starts it again.** Before a run starts on a state, and before a promotion, roll
  walks the default branch's first-parent history from the head down to the state's head. A
  changeset whose message has a line starting `This reverts ` (roll's own reverts, `Code::revert`,
  which the broken-main bisect and `[main] auto_revert` land, and `git revert`'s message) makes
  the state start again from the head's tree; so does a state more than 200 changesets behind, or
  off the branch (`Pool::reverted_since`, `PoolCounts::reverted`). A revert made by hand, without
  that line, can't be told from any other change.
- **Reset it yourself** when something it carries is wrong and no revert says so: `roll code ci
  reset owner/repo` (`POST /v1/code/repos/{owner}/{repo}/ci/reset`, the repo's managers, not
  agent tokens; audited as `ci_reset`). Every key of the repo starts again from the default
  branch's tree on its next run. On a cluster it runs on the repo's owner, where the states are.

## Limits and settings

| Setting | Default | What it does |
|---|---|---|
| `ROLL_CODE_NODE_CPUS` | the host's CPUs | the most all runs on the node ask for together |
| `ROLL_CODE_NODE_MEMORY_MB` | half the host's memory | the same for memory, leaving the rest to Postgres computes, previews and roll |
| `ROLL_CODE_RUNNER_DISK_MB` | `20480` | the most the blessed states and runs' layers hold on disk before the least recently used state goes |
| `ROLL_CODE_RUNNER_PROMOTE_S` | `60` | at most one promotion per key this often |
| `ROLL_CODE_RUNNER_PROMOTE_MAX_MB` | `8192` | the most a run's layer may hold, by apparent size, to be promoted |
| `ROLL_CODE_RUNNER_PROMOTE_MAX_ENTRIES` | `600000` | the most entries a run's layer may hold, workspace and cache, to be promoted |
| `ROLL_CODE_RUNNER_DISK_ENTRIES` | `5000000` | the most entries the blessed states and runs' layers hold before the least recently used state goes |
| `ROLL_CODE_RUNNER_RUNTIME` | `auto` | `auto` (`runsc` when Docker has it), `default`, or a runtime's name |
| `ROLL_CODE_RUNNER_WATCH` | on | `0`: don't follow which files a check uses ([proofs.md](proofs.md)) |
| `ROLL_CODE_RUNNER_CAPS` | `CHOWN,DAC_OVERRIDE,FOWNER,FSETID,SETUID,SETGID,KILL` | the capabilities check containers keep (`none`: none) |
| `ROLL_CODE_RUNNER_CONCURRENCY` | `2` | on Fargate only: checks at once from one node (each its own task) |
| `ROLL_CODE_RUNNER_RATES` | Fargate: AWS's for us-east-1 and eu-west-1; Docker: none (runs cost nothing) | what a vCPU-hour and a GB-hour cost the operator, for its own accounts; with none, runs are free (`vcpu=USD,memory_gb=USD`): [ci-runs.md](ci-runs.md#metering) |

## On the fleet

`ROLL_CODE_RUNNER=fargate` keeps one Fargate task per check run in this change, cold.

An owner's own machines can run its repos' checks: [ci-runners.md](ci-runners.md) (`roll ci runner
up`). A trusted check of a repo whose managers enabled a runner goes to it, each job a container
of that machine's Docker hardened as here.

The pool is written against `code_preview::pool::Backend`, which says nothing about Docker: make
the store ready, run a job over layers or over a copy of a tree, write a run's writable layer or
a sealed layer from a tar and whiteouts, list a run's layer and its merged view, keep or drop a
run's layer, flatten, list and drop layers. The next wave puts the same pool on customers' own
machines and on **hosted runners on roll's own machines**: a `vm`-tier machine per key running the
same runner, asleep between jobs at disk cost and woken by a job
([ci-agent.md](ci-agent.md#7-hosted-checks-on-rolls-machines-revision-3)). That replaces the
earlier plan of Fargate and agent37 for hosted checks. What's written and promoted
(`pool/layers.rs`) stays the same.

Not done yet:

- **Checks can reach the host's gateway** (`host.docker.internal`), as they could before this
  model: whatever listens on the host's bridge address is reachable from a check. Closing it
  takes the checks' network without the host-gateway entry plus a firewall rule dropping traffic
  from the checks' bridge to the host's own addresses, with roll's products a check needs reached
  through a proxy on that bridge (as roll previews' egress does).
- **A check's `image` can name any image already on the node**, including roll's own and other
  tenants' (a pulled private image stays on the node). Closing it takes pulling every check image
  by the tenant's own credentials (or checking a registry's answer for them) before use, keyed per
  owner, rather than `image_present`.
- **Image pulls go to any host a tenant names**, from the daemon. Closing it takes an allowlist of
  registries (or a pull-through proxy roll controls) between the daemon and the network, with
  `PublicOnly` rules for a registry a tenant chooses.

## Measured

On ai-server, 2026-12-05 around 11:00: 36 cores shared with other tenants, load 49–74 during the
runs. Docker 29.9 with runc (no gVisor), overlayfs on ext4, debug build. Method:
`cargo test -p code-preview --test docker measure_cold_and_warm -- --ignored --nocapture`
(`MEASURE_ROUNDS=10`) and `measure_a_node_build`. Both arms run hardened single-use containers;
they differ in the workspace:

- **cold**: `fresh = true`, the tree copied into the container, nothing kept.
- **warm**: over the blessed state, with the changeset's delta written into the run's own layer.
  The first warm run makes the state and isn't counted.

**A check that prints one line** (`echo hi`, a repo of 200 small files, each run on a new
changeset that changes one file; the arms take turns):

| | cold: median (min–max) | warm: median (min–max) |
|---|---|---|
| first output (n = 10 each) | 1253 ms (554–1684) | 1003 ms (491–1482) |
| 20 checks on 20 changes against one main (n = 2 blocks each) | 20.6 s (17.3–20.6) | 21.2 s (21.2–21.2) |
| 20 landings, each checked at the landing stage (warm ones promoted; n = 2 each) | 19.8 s (15.5–19.8) | 23.8 s (21.8–23.8) |
| preparing: everything before the container starts (n = 90 cold, 91 warm) | 308 ms (216–962) | 268 ms (174–4430) |

For a check with nothing to build, warm is no faster than cold, and its landings are a little
slower: a promotion (a listing, a merged view, a fixup layer) runs beside the next landing's check.
Both arms pay what a container of its own costs, measured step by step through the Engine API at
the same load: create 63–89 ms, start 275–315 ms (about 100 ms of it the checks' bridge network;
205 ms with no network), and the job's end and teardown. That is far from the 105 ms of the
shared runners this replaced, whose jobs were an `exec` into a running container. Making
containers and volumes ahead of time would take the create (about 80 ms) and the volumes (a few
milliseconds; the mount happens at start) off the critical path; the start stays, since a
container started ahead of its job is a shared runner again.

**A realistic build**: `npm install` of express, lodash and typescript, then a script that needs
them, in `node:22-bookworm-slim`, on 8 successive landings, each checked cold and warm in turn
(warm ones promoted, so `node_modules` and npm's cache carry over):

| | median (min–max) |
|---|---|
| cold (n = 8) | 7.3 s (6.3–7.7) |
| warm, after the first (n = 7) | 2.3 s (1.8–2.4) |

The first warm run builds everything, as a cold one does (9.5 s here). Load moves times by 2–4×
between runs on this machine: compare the arms within one run.
