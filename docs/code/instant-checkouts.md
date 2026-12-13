# Instant checkouts for agent sandboxes

**Proposal.** Give each sandbox a writable overlay on a prepared, immutable checkout. Fetch
compressed chunks of the lower filesystem on demand and share verified chunks on the host
within one owner and repository. Use the same lower for the first thread's worktree.
Otherwise creating the thread pays for checkout all over again.

On roll/roll, mounting a warm view and verifying HEAD took **6 ms**. With an empty simulated
chunk cache it took **100 ms**, against **1,359 ms** for a local hardlink clone. The first
read and clean status brought the cold median to **286 ms**. There is a tradeoff. An immediate
full search took **3.18 s** cold, against **86 ms** on the hardlink clone. Start fetching
adjacent source chunks as soon as the agent starts scanning.

The mount timings below are a Linux experiment. The [roll publisher](#phase-one-in-roll)
can now run in shadow mode. No sandbox uses its output yet.

## Phase one in roll

Set `ROLL_CODE_CHECKOUT_ROOTS=true` or `--code-checkout-roots` on rolld to enable
the publisher. It needs Git and the deployment key. The default is off. There is
no download endpoint, machine grant or mount. The only domain prepared today is
the repo owner's own sandbox, with just the default branch and its reachable
history. A personal sandbox reading an org repo will need its own preparation.

An in-process wake after a ref commit starts work on its owner. After a 50 ms
debounce one worker per node reads the latest unread land record for the repo
and reconciles the actual default ref. Acquisition resumes this work. A standalone
daemon also reconciles existing refs when enabled. No idle database polling.
The store transaction publishes a signed pointer and advances the repo's log
cursor together. It checks the lease epoch, build attempt, ref version, changeset
and update time. The owner checks the live lease on both sides of that write.
Default branch and visibility live in the separate control database. The worker
rechecks them before publication and the reader checks them again on open and
on reads. Losing a race leaves unreferenced immutable objects. These can be
collected by tracing live roots. Phase one has no periodic garbage collector.

Each object under `code/<repo>/checkout/<sandbox-owner>/<repo-owner>/<access-epoch>/v1/`
has a SHA-256 name over its zstd bytes. The pointer authenticates the domain
and root digest with HMAC-SHA256. The root binds the changeset, Git commit and
tree, symbolic HEAD, paged index seed and ordered pack/index pairs. Format 1
uses raw blobs, canonical Git modes, inert symlink targets and empty gitlink
directories. There are no checkout filters or submodule fetches. Each directory
uses at most eight radix levels above 48-entry leaves. Equal Git trees skip
the whole subtree, even on a rewind. Changed directories reuse unchanged pages
and extents. A small file shares at most 64 KiB with neighbours in the same
directory. Changing or deleting one member repacks its group. Large files use
1 MiB blocks. The reader retries a bad block once and fails closed.

A verified [indexed clone](architecture.md#indexed-checkouts) can seed the
domain when its tip is on the default first-parent chain. The builder copies
the exact pair once so clone cache eviction cannot break the root. Otherwise
it packs the default history. Each gap uses a self-contained pack with a Git
index. Rewrites discard ineligible history. Background compaction starts at
32 pairs, with a hard limit of 64. The reader serves verified ranges of up to 8 MiB from those Git files and can write a fresh tree or a
private Git directory. Git builds the index from the paged names, modes and
ids and checks its tree id. Prepared roots never lease a CI worktree.

The shadow sample compares the materialized files, permissions and link
targets with `Store::materialize`, checks the index against Git and runs a
connectivity check before publication. It samples 1 in 64 commit ids and
small initial builds. Build logs and rolld metrics report lag, elapsed time,
compressed bytes submitted, lease losses, coverage and fallback. Average
`CheckoutCovered` and `CheckoutFallback` over build attempts. They measure
whether a complete root could be published. Sandbox requests are outside these measurements.
Ineligible trees, missing objects and build failures leave ordinary clones
available.

### Local publisher measurements

A development build on an Apple M5 Pro, Git 2.54, SQLite and local object
storage, with other builds running. The main-only history at `b09d7a7f4` had
2,522 commits, 67,901 Git objects and 9,277 files (256,184,925 logical bytes).
Import took 223.75 s and is outside the timings below. The fresh build started
without an indexed clone. Five successive landings wrote ten deterministic
8 KiB files each in separate directories. The table gives the single fresh
run and medians over all five landings.

| Build | Worker time | Lag from ref update | Compressed bytes | Open and resolve HEAD | Through root listing |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fresh, including Git history | 127.631 s | 127.692 s | 158,783,690 | 0.300 ms | 1.424 ms |
| Ten files | 134 ms | 191 ms | 110,407 | 0.268 ms | 0.626 ms |

Four incremental builds took 133–139 ms. The fifth ran the full shadow check
and took 22.034 s. Reader times include local authorization and verification
with a warm filesystem cache. They exclude installation and any network.
The final Git directory passed `git fsck --full`.

To repeat, set `ROLL_CLONE_SOURCE` to an absolute path to a main-only local
clone and run `ROLL_CHECKOUT_BENCH=1 cargo test -p code-control --test git
clone_benchmark -- --ignored --nocapture`. This test tool prints each build
and read timing, looks up a file, reads a range and checks Git's object graph.

## When a checkout is ready

Start at a request for a specific revision on a running sandbox. Stop when the daemon can
hand the agent a writable directory at that exact Git commit, with the full namespace and
Git object graph available, and has verified HEAD. No stub files, sparse paths or second
checkout before edits. Measure the first source read, status, search and build separately.
For the service, include authorization, placement of the view and project publication.
Measure wake separately too. A roughly 600 ms memory restore can overlap a grant and prefetch,
but a new machine, cold boot or migration has its own clock.

The proposed goal is **p95 under 250 ms to ready and under 500 ms through a small read and clean
status on roll/roll**, including an empty host cache. For much larger repos, keep the same
ready budget by opening only a bounded root descriptor, HEAD and a few metadata pages.
Never list all paths, copy an index or download a pack on that path. A first import without
a prepared root, a missing generation and a full scan have no size-independent time bound.
Report those misses in overall latency and coverage. Never silently give the agent yesterday's
main.

## Which bytes move

Production reference for roll/roll is 9,262 files, 430 MB of working tree, 78 MiB of
main history and 160 MiB for 361 branches. A clone downloads about 160 MB, then spends
3.2 s in client index-pack and 1.2 s writing files. Even hardlinking the object database
locally leaves the 1.2 s. Keep the parallel download of prebuilt pack and .idx ranges via
presigned URLs, the machine cache and normal worktrees as the portable path. The next saving comes
from avoiding those file creations.

Here are **planning estimates** for that repo on an awake sandbox, including 40 ms for
control and authorization. Cold means the artifact exists off-host. Warm means the host
has it and a reader. Assume a 20 ms range round trip, 200 MiB/s aggregate per active
download and local reads of 0.1–2 ms. A 1 MiB miss costs about 25 ms. All rows exclude
the sandbox runtime, Git process, reclaimable page cache and build outputs. RAM figures
are budgets to test. Disk is incremental per view, plus the shared host bytes indicated.
Let W be private writes, including copy-up of whole files, whiteouts and new Git objects.

| Mechanism | Cold / warm ready | First small file, cold / warm | When main changes | RAM and disk per view | Fleet changes |
| --- | --- | --- | --- | --- | --- |
| Lazy path and blob service (EdenFS, CitC or VFS for Git model) | 70–160 / 45–70 ms | 20–100 / 0.1–2 ms, depending on missing parent directories | Rewrite changed directory pages, reuse existing blobs | 8–32 MiB for a private daemon or 1–4 MiB of shared daemon state per view, ~1 MiB index + W, host caches touched blobs | New filesystem semantics, metadata service, cache and watcher on both tiers |
| **Prepared lower + private overlay, lazy chunks** | **120–230 / 45–70 ms** | **25–75 / 0.1–2 ms** | Publish changed extents and paths, amortize packing and index refresh | 1–4 MiB of view state, ~1.1 MiB index on first rewrite + W, one host copy of fetched chunks | Host reader, shared mount integration, VM disk, lifecycle and replication changes |
| Same snapshot copied in full before mounting | 0.8–3 s / 45–70 ms | Local on both | A full image per head rewrites hundreds of MB unless incremental | Similar view, whole image pinned on host | Simpler reader, same attach and recovery work |
| Host object cache + ordinary worktree or hardlink clone | ~2.1 / ~1.25 s | Local on both | Fetch incremental pack once, write every file per new tree | No persistent daemon per tree, ~430 MB + index + W, 160 MiB shared pack | Little beyond the pack path inside one machine. Host sharing requires an isolated export |
| Reflink every file from an expanded base | ~2.5–4 / 0.3–1.2 s | Local on both | Patch a private staging tree, clone 9,262 entries again | No private daemon, ~36 MiB if one 4 KiB metadata unit per path + index + W, host holds expanded base and pack | Requires same filesystem and clone support, unavailable across independent encrypted homes |

The ranges are hypotheses. The pack alone takes 0.8 s at that rate. Reflinks
budget 30–120 µs per entry. A native constant-time dataset clone belongs in the snapshot
row, subject to encryption boundaries. Never hardlink writable working files or give a
guest writable links into the cache. Git's local clone hardlinks objects.

A path service can use [code-store's](architecture.md#objects-and-ids) zstd blobs at
`code/<repo_id>/b/<prefix>/<oid>` directly. It still needs a read-only tree index with
modes, lengths and links, a writable layer, and Git objects. At one miss per file, even
32 parallel reads take about 5.8 s in round trips alone for 9,262 unique files. Grouping
small neighbors into chunks avoids that request pattern. A fully hydrated native lower is
worth testing for repeated builds. Choose it before mounting and never replace a live lower.

## Experiment

Docker Desktop on an Apple silicon Mac, Linux 7.0.14 arm64, ext4 Docker volume, 2 CPUs,
3 GiB, Git 2.47.3, ripgrep 14.1.1 and TypeScript 5.9.3. The host was busy with other work.
The input was roll/roll at `dc97b1e7e`, 9,264 tracked files, 256,051,820 logical bytes,
269 MiB allocated outside Git, main history only (82 MiB bundle).
It differs from the production reference above. All clones used the same local bare repo.
The transport clone includes pack negotiation and indexing on the same machine, with no WAN.

Medians of five runs in ms, fresh destination each time. Columns after ready are additional
wall times in execution order. The build benefits from the preceding search.

| Method | Ready | Read 48,732 B | Status | Status again | Full rg | Build | Edit + status |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `git clone --no-local` | 8,335 | 0.06 | 289 | 36 | 79 | 847 | 38 |
| `git clone` by local path | 1,359 | 0.06 | 346 | 20 | 86 | 961 | 18 |
| `git worktree add --detach` | 1,410 | 0.07 | 143 | 33 | 89 | 848 | 49 |
| Fresh lower, simulated range misses | 100 | 29 | 165 | 10 | 3,182 | 963 | 242 |
| Fresh lower, local image | 14 | 2.11 | 32 | 13 | 2,506 | 835 | 355 |
| Shared warm lower, fresh upper | 6 | 0.57 | 12 | 11 | 1,079 | 1,194 | 453 |

The cold ready range was 87–106 ms. Warm was 5–7 ms. Median elapsed through read and
first status was 286 ms cold and 20 ms warm, computed per run. Through the build it was
4.23 s cold vs 3.09 s for a hardlink clone. The prototype wins for an agent opening a
few files. An agent starting with a full scan can lose. Even warm, FUSE metadata and
decompression are expensive.

### Repeating the experiment

1. Bundle HEAD with `git bundle create main.bundle HEAD`. Fetch `HEAD:refs/heads/main`
   into a bare repo initialized with `-b main` in the volume. Clone it to `base`.
   Use an isolated disposable Linux container with FUSE and mount permission. No host
   workspace mounts or Docker configuration changes are needed.
2. Run `mksquashfs base image -comp zstd -processors 2 -no-progress` once. The result was
   142.72 MiB including Git, with 128 KiB blocks. Mount with `squashfuse_ll image low`,
   then `mount -t overlay overlay -o lowerdir=low,upperdir=upper,workdir=wd m`.
   Use fresh sibling directories on ext4. Prepare the index once by running status against
   this view, enabling the untracked cache and a Git protocol v2 fsmonitor hook, then running
   status twice more. Save the private config and index (1,137,163 index bytes).
3. For the hook, return the constant token `initial` followed by NUL. Append `/` and NUL
   to invalidate everything unless the incoming token matches and the trusted upper has
   no top-level entry except `.git`. This was a single-writer, clean-start experiment.
   No changed path is guessed clean. Never give an agent access to the underlying upper.
4. For the simulated cold case, interpose `pread` in squashfuse only. Split image reads
   at aligned 1 MiB boundaries. Under one mutex on each first access, sleep 25 ms, read
   the whole chunk locally (short last chunk), memoize it and log its number. Start
   empty each run. Three chunks were needed through HEAD, one more for the first file,
   five more for status and 56 more for search. The prepared index and config were
   already local. This measures actual filesystem calls with injected delay, excluding
   remote service, grant and wake. The local case remounts without the shim. Warm reuses
   the lower after a cold run. No host cache flush.
5. Time with Python `perf_counter` from starting the clone, worktree or mount through
   `git rev-parse --verify HEAD`, including copying the template for overlays. Check the
   SHA. Read all of `crates/agent-host/src/git.rs`, run `git status --porcelain` twice,
   then `rg -j2 --hidden --no-ignore -g '!.git' -a --count-matches -F roll .`
   (76,301 matches in 3,952 files) and `tsc -p packages/tasks/tsconfig.build.json`.
   Check the emitted JS. Append to README.md and create an untracked file. Assert both
   appear in status. Unmount and discard private state between samples.

### What broke under load

A copied ext4 index took 6.56 s on first status. Git Trace2 counted 9,264 content scans.
An index refreshed against the mounted image took 3.26 s on remount, zero content scans
but 9,264 preload stats. With the monitor and untracked cache, the same test took 10 ms,
zero preload stats and zero content scans. These are individual diagnostic runs.

Then 32 simultaneous fresh overlays on one warm lower exposed a second trap. Git's
`UNTR` index extension included `Location /bench/m, system Linux`. Giving each checkout
a different path invalidated that cache. In separate mount namespaces, a common path
took 691 and 700 ms median through read and status in two bursts. Distinct paths between
those bursts took 16.45 s. Trace2 attributed 13 s of a sample to untracked discovery
even with zero tracked stats.

In a second A/B/A run, keep distinct paths. For this one known-clean image only, adjust
the location, its length, the extension length and index checksum before attaching.
Median mount through read and status was **186 / 9,603 / 323 ms** with the correct,
original and correct location respectively. A sample visited 1,048 vs 10,313 paths.
The stopwatch here starts after template setup, just before `unshare -m`. Whole bursts
including setup took 0.59 / 13.29 / 1.30 s. These two CPUs were contended. In a separate
32-view test each README retained its own distinct edit. The private directories used
36 MiB combined after unmount. Treat concurrency as a capacity limit even on hits.

### Ten times as many paths

Use `git mktree` to reference the same root tree under ten different names, commit it
on top of the original, check it out and repeat the preparation. This is a path-count
test. Deduplication kept the image at 147.30 MiB, although the 92,640 paths represented
2.56 GB and the prepared index grew to 11,935,090 bytes. The table gives medians in ms
for three fresh trials reading the same file under the first directory.

| Method | Ready | Read | Status | Status again |
| --- | ---: | ---: | ---: | ---: |
| Hardlink clone | 10,715 | 0.20 | 371 | 177 |
| Simulated misses | 150 | 29 | 143 | 33 |
| Warm lower | 9 | 0.35 | 51 | 33 |

The cold run touched five chunks through HEAD, one more for the file and two for status.
An earlier attempt overlapping the 32-view burst took 995 ms to ready and another
1,535 ms in status. A busy mount also delayed teardown. Reruns allowed 500 ms after
timing before unmount. Do not extrapolate single-client medians to a loaded fleet.

## From a landing to a mount

1. **Build once per revision and authorization domain.** The node owning the repo
   consumes the durable
   [land log](architecture.md#landing-how-40000-merges-a-day-work) with a persisted cursor.
   Reconcile actual ref versions too, including imports, pushes, rewinds and default branch
   changes. A broadcast can wake the worker. Check `Code::owns_repo`, build under
   `Code::while_owner`, resume via `Code::resume_repo`. Keep the job outside the lander
   and the four leased CI worktrees. Coalesce to the newest requested head and pin
   outstanding requests. Use immutable writes and fence publication by lease and expected
   ref version in one conditional transaction. A lost race leaves collectable objects.
2. **Make a root cheap to publish.** The experiment built a whole SquashFS. For the
   service, start with a clean base and a persistent, paged map of directory entries,
   file extents and metadata. Address its root by digest. Pack nearby small files together,
   split big files into independently verified chunks and separate the root, Git metadata
   and likely first reads from bulk data. A new changeset supplies first-parent edits.
   Path-copy affected map pages, including deletes, type changes and ancestors. Reuse
   untouched chunks. For non-linear moves compare the exact trees, skipping equal
   subtrees. Serve one resolved view, with bounded lookup depth and no growing mount stack.
   Compact asynchronously. A new head changing ten 8 KiB files in ten directories at depth
   three might add 80 KiB of content and up to 30 changed 4 KiB directory pages before
   packing, plus Git data. At 20 heads/s that example is about 4 MiB/s before Git.
3. **Pair it with real Git.** Bind the changeset, derived Git commit and tree, visible
   refs, checkout options, format version, index seed and pack generations in the signed
   root. Reuse [clone packs](architecture.md#serving-clones) with standard Git `.idx`
   files from the download path. Supply the gap to the exact tip as small complete
   incremental packs with bases present. Compact periodically. An internal offset table
   alone cannot serve stock Git. Expose read-only, seekable pack and index files, with
   range reads and mmap backed by the same host cache. No per-object Git subprocess or
   credential on a page fault. Build a minimal trusted Git directory with private
   configuration, refs, logs, HEAD and locks. Stage a COW index. Keep writes, repacks
   and deletes private. Bound automatic maintenance so it cannot eagerly copy history.
4. **Install.** The [agents relay](agents.md#agents-in-roll-code) authorizes
   `project.add`. The fleet receives an opaque attachment id bound to that machine and
   generation. Route repo resolution through the repo owner and sandbox operations through
   the agents owner's reconciler. Have agent-host reserve the canonical path as today,
   request the prepared view, verify the revision, test writes privately and publish the
   complete mount atomically into an absent or empty destination. Recheck destination and
   generation before revealing it. Journal the command id, view and result. Retry or
   detach orphaned staging views after a crash. Keep background clone status until ready.
   Unsupported host, incomplete pack, missing seed or preparation lag goes to the existing
   clone path before exposure. An authorization failure stops the request.
5. **Catch up safely.** New views take a new root. Existing ones pin their exact base.
   Follow [project.pull](agents.md#project-settings) only on request or opted-in auto-pull.
   Fetch with a fresh grant, then only fast-forward an idle, clean default branch with
   the expected upstream, no divergence and no operation in progress. Count untracked
   files, protect ignored collisions too (`git merge --ff-only --no-overwrite-ignore`),
   serialize against thread activity and let Git refuse races. Leave dirty, busy, detached
   and topic worktrees alone. Never swap a lower under an upper, reset away edits or
   advance a sleeping checkout behind its back. Incoming objects and file writes scale
   with the diff. Stock Git can still scan or rewrite an O(paths) index. Refresh the
   full seed off the critical path and use a split index for small deltas where verified.
   A missing compatible seed affects fast status or eligibility, never landing.

### Git and the agent

For production, the filesystem needs an ordered change journal per view. Cover all mutation paths,
including mapped writes, mode changes, both ends of a rename, deleted directories,
whiteouts and ignored-file rule changes. Establish the initial cursor before allowing
writes. A trusted fsmonitor v2 helper asks for paths since the index token, including
directory invalidations, with a barrier for pending events. On a gap, restart, unsupported
mount, changed identity or overflow, tell Git to refresh everything. Keep normal stat
checks (mode, size, times and inode), racy timestamp detection and the untracked cache
only where directory mtimes work. Never use assume-unchanged or skip-worktree to hide
edits. Bind a clean seed to the actual mount layout, Git version, uid, path and ignore
settings. Prefer a stable path inside each sandbox. Rebuild invalid extensions via Git.
Even a clean status decodes the index and can visit directories. A million entries at the
measured ~123 bytes per entry means ~117 MiB of index alone. Keep it paged and out of
readiness.

For a new thread at a prepared tree, use `git worktree add --no-checkout -b <branch>`
with its exact base. While invisible, install that tree, its private `.git` pointer and
the matching index in the linked gitdir. Only the same sandbox shares the common Git
directory. Preserve Git's branch occupancy rules. Keep the existing worktree path for
arbitrary local commits. Unmount before pruning, guard dirty worktrees and keep
checkpoints on their private `GIT_INDEX_FILE`.

I tested five such worktrees with one mounted project and a shared warm lower. Median
creation through HEAD was 10.8 ms and the first status another 212 ms at distinct paths.
Each saw its own diff and committed independently. After a separate main commit, one
rebased and pushed to a local bare receiver. Its tip matched and the next worktree
had no upstream edit. The receiver passed `git fsck --full`. A separate rename, delete
and executable-bit change appeared only in their worktree. This tests stock Git, without
relay authorization.

Agents use ordinary editors, rg, diff, add, commit, log and rebase. Git resolves historical
objects through the mounted packs. Publishing still uses `thread.publish`, a fresh
one-repo write grant and real Git push to the permitted thread ref. Receive-pack checks
every update and opens or revises the change. No ambient push authority in a terminal.
Preserve existing first-commit and bot rules. Grant-bearing Git runs with hooks and
fsmonitor disabled, authorization only in that child's environment for the approved URL.
No token in argv, remotes, stored config, images, logs or helpers.

## Where it runs

[Hosted sandboxes](agents.md#sandboxes) persist `/home/roll`. The fleet's replicated
storage uses encrypted ZFS filesystems or zvols and incremental sends to R2. Host NVMe
can cache disposable lower chunks. Keep immutable chunks in a separate object namespace
with a signed, paged manifest. The host resolves reads by offset and verifies each page
against the root before exposing data. Only clean chunks are disposable. A replica chain needs reconstruction and a machine
key. It provides no random-access checkout service by itself.

- **Shared first.** runsc uses systrap, a bind-mounted home, a separate capped root
  overlay, uid 1000, no capabilities and no host Unix sockets. Do not depend on guest
  FUSE, mount privilege or virtio-fs. Run a sandboxed host reader for the immutable
  lower, with kernel OverlayFS over a per-view persistent upper and workdir on the
  same filesystem. Check the actual ZFS configuration supports whiteouts, xattrs and
  directory types. Keep those directories hidden from the sandbox and charge them to
  its quota. Pass only the merged directory via a dedicated OCI bind before runsc starts.
  A new host mount under an existing bind may be invisible to the gofer. For live adds
  and threads, prototype a prebound per-machine filesystem serving dynamic view roots
  or explicit runsc mount support. Use ordinary checkout for live adds until tested.
- **VM next.** Cloud Hypervisor currently gets four serial-numbered virtio disks
  (root, scratch, home, config). A host directory bind cannot cross the VM boundary.
  Add a read-only virtio-blk device backed by a verified image reader, with a stable
  serial and negotiated guest filesystem support. Render the root as a sparse read-only
  filesystem image with metadata blocks and file extents mapped to the same chunks.
  Preserve block assignments across heads to limit rewrites. Mount and overlay via machined-init,
  with private upper and workdir on persistent home, outside user access. Never put
  durable edits on scratch. Validate disk hotplug, guest coordination and snapshot
  restore before offering live adds. Expose only authorized, initialized sectors.
  Zero holes and padding. No deleted data, hidden refs or adjacent tenant bytes on
  a disk even a guest administrator can read raw. Guest FUSE needs a new kernel/device
  and privileged helper per VM. Virtio-fs needs a host daemon, shared-memory setup and
  proven save/restore and migration of handles. Keep both as alternatives if the
  block device cannot meet the lifecycle tests.
- **Sleep and moves.** Record base digest, mount identity, worktree links, upper and
  journal epoch together in the machine's encrypted replica. Pin referenced generations
  across sleeping machines and retained replicas. Quiesce writes before checkpoint,
  drain reads and close transient capabilities. Reauthorize at the destination, fence
  the source by machine generation, restore the identical lower and private state
  before memory resumes, then invalidate uncertain monitor tokens. Test open fds,
  mmaps and inodes across restore. If memory restore fails, cold-boot on the same
  disks. If the base is unavailable, preserve the upper and fail visibly. Never replay
  whiteouts on a different head. Retry busy detach after users exit.

## Who may see the bytes

- Use the existing `granted_repo` and live `agents::grant` checks. Every grant, renewal,
  attach, reattach and Git request checks the machine, repo, current principal, bot
  limits and applicable member-machine policy. A personal machine allowed to read an
  org repo gets its own cache namespace. Never let a shared org machine borrow a
  member's personal access. A billing account, path, slug or known hash conveys no access.
  `rlm_` opens only the relay. `rlg_` stays a ten-minute, per-command Git grant.
  No provider credential enters the checkout system.
- Issue a separate internal read-only attachment bound to machine id and generation,
  sandbox owner, repo owner, repo id, authorized ref set, root digest, principal and
  expiry. Deliver it host-to-host. The sandbox cannot request a hash, choose a URL or
  enumerate the cache. Check the live binding before serving cached or new ranges.
  Use an authenticated control channel with revocation and fail closed on lease loss.
  For remote reads authorize bounded batches against current rights, with short-lived
  range access confined to the host. On revocation fence reads and stop the view,
  including the machine if needed. No system can recall bytes a prior reader copied.
- Namespace all artifacts, encryption keys, in-flight fills and NVMe entries by
  `(sandbox owner id, repo owner id, repo id, access epoch, format)`, then by verified
  SHA-256 digest. Map a view's root to a closed set of allowed chunks. Reuse an existing
  pack only if every object is reachable from allowed advertised refs. Rebuild on
  a visibility cut or rewind that invalidates that proof. Never expose internal
  `refs/roll/`, scratch state or another owner's cache, even for identical content.
  Bound decompression and metadata, verify lengths and digests before atomic insertion.
  Retry corrupt fills once from origin, then return I/O error. Never synthesize empty files.
- Build from validated tree records. Any on-disk source staging goes through
  `Store::materialize` into a fresh private directory and `Store::checkout_delta` only
  from an exact, untouched predecessor. Discard failed staging and materialize afresh.
  Reject duplicate names, path collisions, traversal and Git administrative aliases
  before encoding. Inspect with `symlink_metadata`, never follow a link when populating,
  removing or reading from the host. Preserve links as inert targets, executable bits
  and empty gitlink directories. Never fetch submodules, run filters or execute pushed
  code in a builder. Use the normal path for unsupported checkout transformations.
  Only trusted code generates filesystem metadata. Never mount a tenant-supplied image
  in the host kernel.

## Rollout and limits

1. **roll.** Publish derived roots and incremental packs behind a flag. Shadow new
   heads against Git and materialized trees. Track build lag, bytes per change,
   reachable-object coverage, dropped leases and fallback rate. Prove hostile inputs
   and forced ref changes cannot leak bytes. No synchronous work in landing.
2. **agent-host and shared fleet.** Add a versioned attachment capability, command
   receipts and a path to the ordinary clone for machines without it. Pilot on boot,
   then test dynamic attaches, linked worktrees and the change journal. Compare dirty
   status against Git with monitoring and untracked cache disabled. Test concurrent
   writers, ignored output, truncation, renames, mmap, locks, ENOSPC, revocation,
   eviction, sleep, interrupted detach, host loss and ownership transfer.
3. **Capacity and VM.** Combine concurrent misses for the same authorized chunk.
   Favor warm placement within existing quotas. Reserve foreground slots, cap parallel
   fetches and read-ahead per host and owner, and evict unpinned clean chunks by LRU.
   Prefer metadata and recent source over history. For 1,000 identical views on
   20 hosts in one namespace, nine 1 MiB chunks through status mean at most 180 MiB
   of initial fills with perfect coalescing and no eviction, vs ~8.8 GiB independently.
   Private 1.1 MiB indexes still add ~1.1 GiB. Separate owners pay separate fills.
   Benchmark 1, 32 and 1,000 starts, mixed repos and a single hot repo, on both tiers.
   Measure p50/p95/p99 including queue time, first edit, dirty status, full search,
   build, wake, RSS, NVMe and transferred bytes. Gate expansion on correctness, the
   latency goals above and end-to-end task time. Route known scan-heavy sessions to
   the hydrated path while it wins. Disabling new attaches must leave pinned views
   restorable until their last private state and replica expire.
