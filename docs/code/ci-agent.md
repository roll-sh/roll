# roll CI: the runner agent (design)

Status: design, nothing here is built. It continues [ci.md](ci.md) ("On the fleet"), which says
the next step is to put the pool on Fargate, agent37 sandboxes and customers' own machines through
a job-pulling agent written against `pool::Backend`.

## In two minutes

Today every check is a container of its own, made for the run and removed after it. On this
server that costs a few hundred milliseconds. On the fleet every check is a Fargate task of its
own, which costs a task start, at least a minute of billing, and a cold tree, because the pool's
blessed state does not exist there. Nothing runs several jobs in one sandbox.

This design adds a **runner agent**: a small roll process that lives in a long-lived sandbox (or
on a customer's machine), pulls jobs from roll, and runs many of them, several at once, without a
container or sandbox start per job.

- **One runner sandbox per repo and trust class.** A runner only ever holds trusted jobs of one
  repo, so everything that crosses between its jobs stays inside what the repo's writers could
  already do. A fork's change (`trusted: false`) never runs in it. It gets a single-use runner of
  its own, or today's path.
- **Inside the sandbox, a job is a set of namespaces, not a container.** The agent starts each
  job itself: new user, pid, mount, network, IPC, UTS and cgroup namespaces, a fresh overlay
  writable layer over the blessed state's read-only layers (as the pool mounts them today), its own
  `/tmp`, and a uid that isn't the agent's. The job runs with no `CAP_SYS_ADMIN` and no
  `CAP_MKNOD`, and none of the agent's processes, files or sockets are visible to it. Measured here
  (rough, at load 33–77): about 3 ms to start a job in fresh namespaces, about 10 ms with its
  overlay, against 248–358 ms for a Docker container.
- **The agent is the only reporter.** It talks to roll over one outbound link that no job can
  reach. A job's output reaches roll as data framed by the agent, never as a result. Exit codes,
  timeouts and out-of-memory kills come from the kernel to the agent (the pid namespace's init, the
  cgroup's `memory.events`), not from anything the job wrote.
- **What it rules out.** Nested namespaces need a sandbox whose seccomp profile allows them.
  **Fargate doesn't**: its default profile blocks `unshare`, a task can't change it, and only
  `SYS_PTRACE` can be added. So on the fleet the runner lives on **agent37** (the default gVisor
  type if a probe passes, else agent37's VM type at 2.5× compute) and on customers' machines.
  Fargate keeps one task per check, and can be made warm without reuse (layers fetched from object
  storage).
- **Cost.** At provider cost plus 20%, a 20-second, 1-vCPU check costs about $0.00079 as a Fargate
  task today (the 1-minute minimum). On a half-busy agent37 runner it costs about $0.00005. Most
  of that gap is agent37's rates against Fargate's; reuse itself mainly saves the start, the
  per-minute rounding, and cold builds. For long checks at low utilisation, reuse costs *more*
  than a sandbox per job, so runners scale to zero by a rule (below), not by hope.
- **Build order.** P0 is a probe run on each target platform; nothing ships before it. P1 is the
  agent running cold jobs on agent37 behind `Isolation`, which removes the per-job sandbox start.
  P2 is warm jobs behind `pool::Backend`. P3 is customers' machines. P4 is layers shared across
  runners. Each phase gets its own security review, with the questions listed under "Phases".

The two decisions that shape everything else are **one runner per repo and trust class** and
**namespaces, not a VM, between a runner's jobs**. Together they mean a kernel bug in one runner
reaches the agent and other jobs of the same repo and trust class, and nothing else.

## Open questions for the owner (with the defaults work proceeds on)

1. **Where hosted runners run on the fleet.** Fargate can't host one (see "What each platform
   allows"). Default: agent37's default type if P0's probe passes there. If it fails, agent37's
   `vm` type, whose compute costs 2.5× (their documentation). Fargate keeps one task per check.
   EC2 instances roll owns with KVM would also work, but the repo holds no EC2 rates, so this
   document doesn't price them.
2. **The boundary: per repo or per owner.** Default: per repo and trust class. Per owner would
   cost less idle time for owners with many small repos. But one repo's code would then share a
   kernel, a uid range and an agent with another repo, whose writers may be different people.
3. **Can a customer's own runner land a change?** Default: yes, for repos of that owner where a
   manager enabled that runner. The check names the runner it ran on. Untrusted trees never go to
   a customer's runner unless that runner opts in.
4. **Keep-warm time.** It's billed to the owner like a sandbox's running time. Default: yes, and
   bounded by the rule in "Scheduling" (never more than the cold start it saves), with the idle
   share shown on the usage page.
5. **Jobs' network.** Default: one user-mode network per job (`pasta`), egress only, no route to
   the agent or to other jobs. The alternative is an HTTP(S) proxy only, which is tighter but
   breaks tools that don't read proxy variables.

## Where roll is, and why

- **What exists.** A check runs in one single-use container per job. What is reused is state:
  per `pool::Key` (repo, check, image, secrets environment) an immutable stack of layers that
  follows the default branch, under a fresh writable layer per run. Only a passing run of a landed
  tree is promoted. Measured on this server: a trivial check's first output took 1.0 s warm and
  1.25 s cold; an `npm install` build took 2.3 s warm and 7.3 s cold ([ci.md](ci.md), "Measured").
- **The rejected design.** One long-lived container per repo ran many jobs inside it. Three
  reviews broke it, each a different way for one job to affect what a later job or roll sees:
  1. A job (root, ptrace allowed) took over the container's supervisor through `/proc/<pid>/mem`.
  2. A job forged roll's output by writing to the supervisor's stdout through
     `/proc/<pid>/fd/1`.
  3. The dirty-state scan meant to detect leftovers was defeated by directory renames and by mmap
     writes that don't move ctime.

  The lessons kept from it: nothing a job can influence may be trusted to tell roll what the job
  did, and two jobs of different trust share no process, mount or pid namespace.
- **What's missing.** The long-lived sandbox itself. On the fleet, a "node" is a Fargate task or
  an agent37 sandbox, which takes seconds to tens of seconds to start and is billed by the second
  (Fargate: a 1-minute minimum, from the image pull on) or by the minute (agent37).

## What other systems publish

The owner pointed at Anthropic's and OpenAI's write-ups. What they actually say about CI:

- Anthropic, ["Redesigning source control at Anthropic"](https://anthropic.com/engineering/redesigning-source-control)
  (2026-10-13):
  - CI did about 25 million checkouts a day, and the goal is to "avoid checkouts whenever we
    could".
  - Jobs ask the server for diffs instead of holding a repository. A daemon on each node stores
    objects for the whole node, so "jobs on the same node reuse most of the same objects".
  - They moved from a merge queue to post-merge and pre-deploy testing with automated bisect and
    revert.
  - **It does not describe CI runners or sandboxes**: not whether they are long-lived or reused,
    and nothing about test selection.
- OpenAI, "Scaling Git at OpenAI" (2026-11-02; reported by
  [InfoQ](https://www.infoq.com/news/2026/11/openai-git-pando/)): Pando, a Git backend. "Each
  push can in turn trigger multiple CI jobs that all fetch the same history". It answers with a
  regional pack cache. **It does not describe runners, warm environments or test selection.**
- Anthropic's managed-agents posts ("decoupling the brain from the hands", April 2026, as
  [summarised by third parties](https://luhuidev.com/en/essays/anthropic-2026-agent-harness-managed-agents))
  describe ephemeral sandboxes started only when code runs, after a sandbox VM per session proved
  slow and idle-expensive. These are agent sandboxes, not CI.
- Snapshot and fork of warm environments is described by sandbox vendors, not by either lab:
  - [Cloudflare's sandbox docs](https://developers.cloudflare.com/sandbox/coding-agents/openai-agents-api/)
    snapshot a container on idle.
  - The [Kubernetes agent-sandbox docs](https://agent-sandbox.sigs.k8s.io/docs/use-cases/examples/managed-agents/openai-managed-agents/)
    claim warm sandboxes from a pool.
  - [agent37's VM docs](https://www.agent37.com/docs/agents-api/vm-instances) save a sleeping
    instance's memory to disk and resume its processes on wake, or cold-boot when that can't be
    restored.

So the published pattern is: the server keeps state, jobs fetch only what they read, state is
shared per node, and testing moves post-merge. roll code already has the server side and the
post-merge path ([ci-decisions.md](ci-decisions.md)). The blessed state is roll's "snapshot", and
every run is a fork of it. This design adds the long-lived node.

## 1. What is shared and what is never shared

### The boundaries

| Boundary | Separates | Rests on |
|---|---|---|
| **Runner sandbox** (an agent37 instance, a VM, a customer's machine) | Repos from each other, and trust classes from each other | The provider's isolation: gVisor or a VM on agent37, the customer's own on their machine |
| **Job** (inside a runner) | Jobs of one repo and trust class from each other, and jobs from the agent | Linux namespaces, a uid that isn't the agent's, capabilities, seccomp, cgroups (below) |
| **Agent ↔ roll** | What roll believes from what a job did | One outbound link only the agent holds; roll checks every claim against its own state |

**A runner holds one repo's trusted jobs.** Its key is (owner, repo, trust class), and the only
trust class it ever takes is `trusted`. Within one repo, the jobs a runner shares a kernel with
all come from code the repo's writers landed or pushed. Those writers can already make any check
read any secrets environment the repo may read (`secrets` comes from the tree under test, and
protected environments never reach checks). So a kernel escape inside a runner reaches nothing a
writer of that repo couldn't reach by editing `roll.toml`. Secrets environments therefore don't
split runners. The pool's `Key` still splits blessed states by environment, as today.

**Untrusted trees never share a runner.** A fork's change (`trusted: false`, run only after
`approve-run`, one head at a time) runs either on today's path (a container or Fargate task of
its own, cold) or on a **single-use runner**: started for that head, never given a blessed layer,
and deleted when its jobs end. Approved fork runs are rare (a writer approves each head), so
paying a sandbox start for them costs little. Nothing a fork's job writes is ever read by a later
job.

Rejected boundaries:

- **A runner per owner.** Cheaper when idle. But an owner's repos can have different writers (an
  organisation's), and one repo's code would share a kernel and an agent with another's. That is
  the open question 2 above.
- **A VM per job.** This is the strongest boundary, but it needs KVM where runners live (below),
  and it is the per-job start again, only smaller. It stays available for single-use runners.
- **A runner per check or per key.** It splits warm state no further than the pool already does,
  and multiplies idle sandboxes.

### Inside a runner: what each job gets of its own

| Resource | Per job | How |
|---|---|---|
| Processes | its own **pid namespace**, the agent's job-init as pid 1 (it reaps orphans, like `--init`); a fresh `/proc` | `clone(CLONE_NEWPID)`, `mount -t proc`; when pid 1 exits the kernel kills everything left in the namespace |
| Identity | its own **user namespace**: uids 0–65535 inside map to the runner's job range (e.g. 100000–165535 outside); the agent runs outside it as another uid | `uid_map`/`gid_map` written by the agent, which needs `CAP_SETUID`/`CAP_SETGID` in the sandbox |
| Files | its own **mount namespace**: the image's rootfs and the blessed state as read-only overlay lowers, a fresh writable layer of its own on the sandbox's disk, its own `/tmp` and `/dev/shm`, `pivot_root` into it and the old root detached | overlayfs mounted inside the job's user namespace (Linux ≥ 5.11) with `userxattr` and the pool's pinned options (`redirect_dir=nofollow,metacopy=off,index=off`) |
| Network | its own **network namespace**, egress through a user-mode stack (`pasta`) or nothing | `clone(CLONE_NEWNET)`; abstract unix sockets are per network namespace |
| IPC, hostname | its own **IPC and UTS** namespaces | SysV IPC and POSIX queues are per IPC namespace |
| Limits | its own **cgroup**: `memory.max` and `memory.swap.max`, `cpu.max`, `pids.max` (1024, as today); OOM read from `memory.events`, everything killed with `cgroup.kill` | a delegated cgroup v2 subtree the agent can write (see below for where one exists) |
| Capabilities | the CI set kept today (`CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `SETUID`, `SETGID`, `KILL`), valid only inside its user namespace; **no `SYS_ADMIN`, no `MKNOD`, no `SYS_PTRACE`**; `no_new_privs` | the bounding set, dropped by job-init before `execve` |
| Syscalls | a seccomp filter like Docker's default (no `keyctl`, `add_key`, `bpf`, `perf_event_open`, `userfaultfd`, new user namespaces…) | job-init installs it last, before `execve` |
| Env and fds | its own env (secrets only for this job), only stdin (`/dev/null`), stdout and stderr (two pipes to the agent) | `close_range` before `execve`; the agent's own fds are `O_CLOEXEC` |

What jobs of one runner share:

- **The kernel** (gVisor's Sentry on agent37's default type, a guest kernel on its VM type, the
  host's on a customer machine).
- **The image store and the blessed layers**, read-only: no job's mount namespace contains their
  paths, only overlays over them.
- **One job uid range.** All of a runner's jobs map to the same range, because the shared
  read-only layers must be owned by uids that exist inside every job's user namespace. A
  per-job range would need idmapped mounts, and those need `CAP_SYS_ADMIN` in the namespace that
  mounted the filesystem, which the agent doesn't have on a provider's sandbox. Jobs can't reach
  each other through the shared uid:
  - `ptrace`, `kill`, `pidfd_open` and `/proc/<pid>` all need a pid, and a pid namespace has no
    name for another's processes;
  - `keyctl`'s per-uid keyring is blocked by seccomp;
  - nothing writable is shared.

  Process limits are per cgroup (`pids.max`), not `RLIMIT_NPROC`.

What jobs never share with the agent:

- **The uid.** The job range never includes the agent's uid. This is the fix for review break 1:
  `ptrace_may_access` lets a same-uid process attach to a dumpable one, and a user namespace that
  maps the job's root to the agent's uid would make every job the agent's uid. The agent also sets
  `PR_SET_DUMPABLE=0` in case a mapping is wrong.
- **The pid namespace.** The agent's pids don't exist in a job's `/proc`, so `/proc/<agent>/mem`
  and `/proc/<agent>/fd/1` (breaks 1 and 2) have no path.
- **The mount namespace.** The layer store, the runs' writable layers and the agent's binary
  aren't under the job's root after `pivot_root` and `umount2(MNT_DETACH)` of the old root.
- **The network namespace.** The agent's link to roll is a socket in the runner's own network
  namespace.

### Why the job must not hold `CAP_SYS_ADMIN` or `CAP_MKNOD`, even inside its user namespace

A job's user namespace must own its mount namespace, because the overlay is mounted
unprivileged. Its root then holds every capability *inside* it unless job-init drops them.
Measured here, in a throwaway container: root of an unprivileged user namespace **could** make a
whiteout (`mknod c 0 0`) directly in an overlay's tmpfs upper that it could reach. Through the
merged view the same `mknod` was refused (`EPERM`). With `userxattr`, overlay's own markers are
`user.overlay.*` attributes, which a file's owner may set on the upper directly. So two rules
together keep a job from writing what roll reads as overlayfs' own (the hazard
[ci.md](ci.md) "Hardening" guards against):

- **The upper is unreachable**: it's mounted, overlaid and then left behind by `pivot_root` before
  the job's code runs.
- **The job can't mount or make devices**: its bounding set has no `SYS_ADMIN` or `MKNOD`, so it
  can't remount its way back to the upper or make a device anywhere.

A job also can't set `user.overlay.*` through the merged view: overlay refuses its own attribute
names. P0 must confirm that on every platform. P2's promotion depends on it, as today's depends on
`trusted.overlay.*` being out of a job's reach.

Unprivileged (no user namespace) `mknod c 0 0` by uid 100000 was refused on this kernel (6.12),
as [ci.md](ci.md) assumes.

### The three historical breaks, against this design

| Break | Here |
|---|---|
| 1. `/proc/<pid>/mem` of the supervisor | No path: the agent's pid isn't in the job's pid namespace, it runs under a uid outside the job's map, it isn't dumpable, and the job has no `SYS_PTRACE`. |
| 2. Writing to the supervisor's stdout via `/proc/<pid>/fd/1` | No path, for the same reasons. A job's own stdout is a pipe the agent reads. Whatever arrives on it is output, framed by the agent as data, and never parsed as a result. |
| 3. A dirty-state scan fooled by renames and ctime-less mmap writes | No scan of shared state. Every job gets a fresh writable layer that is thrown away. A promotion lists a run's layer (strictly, as today) only after the job's pid namespace is gone and its cgroup is empty, so no process is left that could write through an mmap. `redirect_dir=nofollow` makes a renamed directory's files land in the layer, as today. |

What this design rests on, said plainly: **the kernel's namespace and credential checks.** A
kernel escape in a runner reaches the agent and therefore whatever the agent holds: its link
credential, the current jobs' secrets, the runner's blessed layers. It can forge results for that
runner's jobs. The damage is bounded by the boundary choice: one repo, trusted code only, and a
credential that can only report jobs roll leased to this runner (section 3). On agent37's default
type the kernel is gVisor's Sentry, which a Linux kernel exploit doesn't reach as such. A
customer machine's kernel is the customer's.

### What the agent needs from its sandbox

| Need | Why | Platform setting |
|---|---|---|
| unprivileged user namespaces | everything above | seccomp must allow `unshare`/`clone` with namespace flags (Docker's default profile blocks them, as measured here); AppArmor must not restrict them (Ubuntu ≥ 23.10's `kernel.apparmor_restrict_unprivileged_userns=1` needs a profile granting `userns` to the agent's binary) |
| a fresh `/proc` in a nested pid namespace | jobs can't see the agent's pids | the sandbox's own `/proc` must have no over-mounted masked paths (Docker: `--security-opt systempaths=unconfined`), or the kernel refuses the mount (measured) |
| `CAP_SETUID`, `CAP_SETGID` | write a range into `uid_map`/`gid_map` and drop each job to the job range | in Docker's default set |
| `CAP_CHOWN`, `CAP_DAC_OVERRIDE`, `CAP_FOWNER`, `CAP_MKNOD` | write layers owned by the job range, whiteouts included (what roll's helper container keeps today) | in Docker's default set |
| a delegated, writable cgroup v2 subtree | per-job memory, CPU and pids limits, OOM, kill-all | Docker: `--cgroupns=private` plus a writable cgroup mount, or systemd `Delegate=yes` on a customer machine |
| not needed | `CAP_SYS_ADMIN`, `--privileged`, `/dev/kvm`, a Docker socket | — |

Without a delegated cgroup, a runner still runs jobs, but one at a time and sized to the sandbox.
OOM then can't be told apart from other kills, and the job's summary says so. Packing several jobs
needs cgroups.

### What each platform allows

**Fargate: no.**
- [AWS's API reference](https://docs.aws.amazon.com/AmazonECS/latest/APIReference/API_KernelCapabilities.html)
  says "Tasks launched on AWS Fargate only support adding the `SYS_PTRACE` kernel capability".
- Privileged mode isn't available, and a task can't change its seccomp or AppArmor profile.
- Creating a user namespace fails with `EPERM` in unprivileged containers on Fargate. The request
  to allow it has been open for over three years
  ([aws/containers-roadmap#2102](https://github.com/aws/containers-roadmap/issues/2102); rootless
  Podman: [#1957](https://github.com/aws/containers-roadmap/issues/1957); a bubblewrap worker
  failing on Fargate 1.4.0:
  [zeroae/countersign#18](https://github.com/zeroae/countersign/issues/18)).
- I did not run a Fargate task. **The test that settles it**: P0's probe as a task of the check
  template (`fetch` then `run` with the probe), recording `unshare -Ur` and a nested `mount -t
  proc`.
- Even with namespaces, a task has no writable cgroup subtree, and every container of a task is
  fixed at its start. "One container per job slot" therefore means one image per slot, and state
  left between jobs in that container's filesystem: break 3 again.

**agent37 default instances (gVisor): unknown, plausible.**
- agent37's documentation says the default type "cannot run a Docker daemon". It says nothing
  about user namespaces, mounts or cgroups inside an instance.
- What gVisor itself supports, from public reports:
  - An unprivileged process inside gVisor can make user, pid and mount namespaces with a
    `/proc` of their own ([0xc0-labs/gitops#498](https://github.com/0xc0-labs/gitops/issues/498),
    tested with every capability dropped and `seccompProfile: RuntimeDefault`).
  - `unshare -Ur` works under `runsc do` ([gvisor#13539](https://github.com/google/gvisor/pull/13539)).
  - bubblewrap ≥ 0.12 fails under gVisor because gVisor lacks `openat2` and `mount_setattr`
    ([openroutines#204](https://github.com/steadyspacecorp/openroutines/pull/204)).
  - **An overlay with a tmpfs upper, mounted in a nested user namespace, returns `EPERM` on a
    directory rename** ([gvisor#14033](https://github.com/gvisor/gvisor/issues/14033)). That is
    exactly the copy-up `redirect_dir=nofollow` relies on.
- gVisor's overlay is its own implementation, and whether it honours `redirect_dir`, `metacopy`,
  `index` and `userxattr` as Linux does is unknown.
- **The test that settles it**: run P0's probe in an agent37 default instance through their exec
  API (`POST https://sandbox.agent37.app/v1/instances/{id}/exec`). The probe is the pool's own
  overlay probe (`pool/docker.rs` `PROBE`), plus the nested-namespace, whiteout, `userxattr` and
  cgroup checks below.
- If it fails, the agent can still run single jobs there without warm layers (P1's cold path:
  namespaces and a copied tree). If even namespaces fail, use the VM type.

**agent37 VM instances: yes, expected.**
- [Their docs](https://www.agent37.com/docs/agents-api/vm-instances): "a full Linux virtual
  machine with its own kernel and KVM hardware virtualization", `/dev/kvm` present, and
  Docker-in-Docker works. Compute costs "2.5x the default rate", disk is unchanged, and a VM
  "cold-boots on start".
- With a real Linux kernel the agent can do everything above. It could also start a Firecracker
  microVM per single-use runner, should the owner want a VM per untrusted job.
- **Not measured**: their boot time and whether cgroups are delegated. P0 runs there too.

**Docker (self-hosted, this server): yes, measured.** The runner is a container with
`--security-opt seccomp=<a profile allowing user namespaces>` (measured with `unconfined`),
`apparmor=unconfined` and `systempaths=unconfined`, and the capabilities above. That is weaker
than today's per-check container in one respect: a job's syscalls are filtered by job-init's
seccomp, not Docker's, and the runner container itself is less confined. On a node roll owns,
today's pool is already cheap (a few hundred milliseconds a run), so the runner adds little there.
Its value is on agent37 and customers' machines.

**Customer machines: yes, by the customer's setup.** Linux ≥ 5.11 for overlay in a user namespace
(≥ 5.19 if layers sit on a filesystem that needs it). The agent runs as root under systemd with
only the capabilities above as ambient capabilities, or as a container with the settings above.
On Ubuntu ≥ 23.10, an AppArmor profile grants it `userns`.

## 2. How a job is isolated without a container start

### The candidates

Measured on ai-server (36 cores shared with other tenants, kernel 6.12.94, Docker 29.9 with runc
1.5.2, no gVisor, overlayfs on ext4), 2026-12-06 02:50–02:56 CET, load average 77 at the first run
falling to 33 by the last. Each figure is the median of 20 runs of a no-op job (`true`), with min
and max. This is a rough comparison within one sitting, not a benchmark: load moves times 2–4× on
this machine ([ci.md](ci.md), "Measured").

How the in-sandbox candidates were run: in one throwaway `debian:trixie` container with
`--cap-drop ALL --cap-add SETUID,SETGID,CHOWN`, seccomp, AppArmor and `systempaths` unconfined, as
uid 100000 (`setpriv`), timing with `date +%s%N` in `sh`. The Docker figures were taken from the
host with the `docker` CLI. Every container was removed afterwards.

| Candidate | What was timed | Median (min–max) |
|---|---|---|
| (floor) | fork+exec of `true` | 0–1 ms |
| (b) `unshare` by the agent | user+pid+mount+IPC+net+UTS namespaces, a fresh `/proc`, `true` | **3 ms** (2–4) |
| (b) the same, with the job's file system | plus a tmpfs, an overlay (`userxattr`, pinned options) over a layer, a read, a write, and a directory rename copied up whole | **10 ms** (10–12) |
| (b) a whiteout in a user namespace | `mknod c 0 0` on a tmpfs the namespace mounted | 4 ms (3–6) |
| (a) rootless `runc run` | an Alpine rootfs bundle, `true`, no cgroups (the container's cgroup tree is read-only) | **45 ms** (44–51) |
| (d) Docker, pre-created | `docker start -a` of a container made beforehand | **248 ms** (235–825) |
| today | `docker run --rm`, hardened (`--init`, no caps, no network, limits) | **358 ms** (334–1193) |
| (old shared runner) | `docker exec` into a running container | 81 ms (70–95) |
| (CLI overhead) | `docker version` | 36 ms (29–42) |

Not measured:

- **bubblewrap**: not installed here. It makes the same syscalls as `unshare`, so it should land
  in the same few milliseconds.
- **gVisor per job**: `runsc` isn't installed here.
- **Firecracker**: not installed. `/dev/kvm` exists on this host, but no runner platform but
  agent37's VM type and EC2 metal has it.

Firecracker's README advertises microVM starts "in as little as 125 ms". That is its claim, not
a measurement of ours.

| | Start | Needs from the platform | Breaks 1–3 |
|---|---|---|---|
| **(b) the agent's own `clone`/`unshare` (recommended)** | ~3 ms, ~10 ms with the overlay (measured) | user namespaces allowed by seccomp and AppArmor, an unmasked `/proc`, `SETUID`/`SETGID`, a delegated cgroup to pack jobs | not exposed: separate pid namespace and uid, no `SYS_PTRACE`, upper unreachable, nothing scanned |
| (b') bubblewrap | same order, not measured | the same; bwrap ≥ 0.12 fails on gVisor (no `openat2`/`mount_setattr`) | as (b), but its own setup (`--uid`, cap drops) has to be set right on every call |
| (a) rootless runc or crun | 45 ms (runc, measured) | the same, plus cgroups it can write or `--rootless` ignoring them; an extra Go binary and its `runc init` re-exec per job | as (b) when configured as (b); OCI hooks and options give more to get wrong |
| (c) gVisor or a microVM per job | not measured; a VM is the per-job start again | `runsc` needs rootless support we'd run inside gVisor or a VM; Firecracker needs `/dev/kvm` (agent37 VM, EC2 metal; not Fargate, not agent37 default) | not exposed, and a kernel bug stays inside one job |
| (d) a warm pool of pre-created, paused containers | 248 ms on Docker (the start stays: a container started early *is* a shared runner) | a container runtime in the sandbox: none on Fargate, none on agent37 default | not exposed (one container per job), but saves only the create (≈ 80 ms) |

**Recommendation: (b), written into the agent**, as a small `job-init` that the agent's own
binary re-execs as (so no thread state crosses a `fork`, as `runc init` does):

1. The agent calls `clone3` with the namespace flags and a pidfd.
2. The parent writes the child's `uid_map`/`gid_map` (job range) and puts it in the job's cgroup.
3. The child mounts its tmpfs, the image's and the blessed state's overlays, `/proc` and a minimal
   `/dev`, `pivot_root`s, detaches the old root, sets limits and `no_new_privs`, drops its
   capabilities to the CI set, installs seccomp, closes every fd but the three, and `execve`s
   `sh -c <run>` in `/workspace`.

Reasons for (b):

- **It is the cheapest**, at a few milliseconds.
- **It has no external dependency**, so it works on gVisor, where bwrap ≥ 0.12 doesn't.
- **It is one place a review reads.** (a) stays the fallback if writing (b) proves wrong in
  review: crun or runc with a generated config gives the same isolation at about 45 ms.
- **It doesn't need a VM per job.** (c) is kept for single-use runners if the owner wants that
  boundary, on platforms with KVM.

**Images without Docker.** The agent pulls a check's image itself (an OCI registry client), checks
each layer's digest, and unpacks each layer once into a read-only directory keyed by its digest.
It unpacks with the hostile-tree rules (`roll_fetch::unpack`'s: no escaping paths or symlinks, no
devices but OCI whiteouts translated to overlay whiteouts). The layers are stacked as the bottom
lowers of the job's root. The kernel's limit on lowers (`Backend::max_lowers`) counts the image's
layers too. An image with too many layers is flattened once into a local layer.

## 3. The job protocol

### Identity and the link

- **A runner is a machine.** It's registered like an agents machine, with a token `rlm_…` (device
  login, or minted by the reconciler for a hosted runner and handed over as sandboxes' tokens are).
  The token opens only `GET /v1/code/ci/connect`, never `/v1/code/agents/connect`, git or the
  API. It's stored as sha256, looked up on every connect, never cached, and revoking it closes the
  link at once.
- **The token never reaches a job.** As `roll agent up` does in a sandbox, the agent reads it from
  its environment and re-execs itself without it, so the token is in no environ and no file a job
  could read. It wouldn't be visible to a job anyway (uid, pid and mount namespaces), so this is
  defence in depth.
- **The link** is one outbound WebSocket in the relay's style ([agents.md](agents.md), "The relay
  protocol"): JSON text frames, ping every 20 s, jittered reconnect.
  - Its frames are CI frames only: `hello` (version, capabilities, size, the probe's result), the
    job frames below, `ack`.
  - A runner link never carries agents' commands, and an agents link never carries jobs.
  - Customers' machines sit behind NAT, so everything is pulled: roll never dials a runner.
- **Not a mode of `agent-host`.** A CI runner holds different privileges (`SETUID`, user
  namespaces), a different trust model (its jobs must not reach it, where `roll agent up`'s
  providers and terminals run as its own user by design) and a different lifecycle (roll's
  scheduler creates and deletes it). It's a sibling: a new crate, `crates/ci-runner`, run as
  `roll ci runner up` from `roll-cli`. It shares the wire style and, once extracted, the link
  client (`agent-host/src/relay.rs`'s connect, backoff and drain). It needs nothing else of
  agent-host's: providers, the store, terminals, the model gateway.

### Jobs

```
relay → runner   offer {job, attempt, lease_ms, size, image, deadline}
runner → relay   claim {job, attempt}                 within room; anything else is declined
relay → runner   start {job, attempt, grant, env, run, timeout, layers?, fresh}
runner → relay   renew {job, attempt}                 every lease_ms / 3
runner → relay   output {job, attempt, seq, stream, bytes}   bounded; data only
runner → relay   ended {job, attempt, end, timings, usage}   end: exited(code) | oom | timeout | couldnt(cause, about, why)
relay → runner   cancel {job, attempt}                kill, tear down, then ended(couldnt or cancelled)
runner → relay   upper {job, attempt, listing, usage} only when roll asked (P2: a promotion candidate)
```

- **The job's id is its key, and `attempt` is its fencing token.** Roll leases one attempt to
  one runner. Roll records an attempt's `ended` only when that attempt is the live one and is
  leased to the link that sends it: one compare-and-swap in the same `db.write` that records the
  result (the `code-sql` rule). A duplicate `ended`, a late one from a lost lease, or one for an
  attempt roll already gave up on is answered `ack` and dropped. A runner remembers the job ids it
  has started (in memory, and in a small file for its lifetime) and never starts one twice: a
  repeated `start` is answered with the stored `ended`, or `running`.
- **Leases.** Roll fixes `lease_ms` (default 30 s). If renewals stop, roll gives up the attempt.
  A runner that can't renew for a whole lease kills the job: it can no longer be counted, so
  carrying on only spends money. The deadline (the check's timeout plus preparation) is enforced
  on both sides: by job-init's timer and the agent's `cgroup.kill`, and by roll, which gives up
  the attempt at deadline + a lease whatever the runner says.
- **A dead runner or sandbox is roll's failure.** An attempt given up on (lease lost, link closed,
  sandbox gone, deadline passed without `ended`) is
  `RunOutcome::CouldntRun { cause: Roll, about: None }` with why: "the runner went away while it
  ran". [ci-decisions.md](ci-decisions.md)'s rules apply unchanged: `ci_retry`'s 5 tries, halving
  a batch, comparing a lone change with its base, `stalled`. The retry is a new attempt and can go
  to any runner. A check whose job fails because its runner's platform can't do something (a
  probe that failed after the runner registered) is `Roll` too.
- **Results come only from the agent.** `end` is what the kernel told the agent:
  - the job's pid 1 exit status, read with `waitid` on its pidfd;
  - `memory.events`' `oom_kill`;
  - the agent's own timer.
  Nothing on the job's stdout is read as a result. `couldnt` covers only what the agent saw
  before the job's process started: the image refused (`Spec`, `Image`), no `sh` in it (`Spec`,
  `Image`), the size more than this runner can ever give (`Spec`, `Size`), and anything else as
  `Roll`. These are the same causes as [ci.md](ci.md)'s table, and `ci::blame` keeps deciding
  whose a `Spec` is.
- **Output** is the agent reading the job's two pipes and sending numbered `output` frames. Roll
  appends them to the check's tail (`Tail`, masked by `runner::mask` in roll, as today) and, once
  full logs exist, to the log store. It is bounded per job (64 MiB by default). Past it the agent
  drains and drops the rest, and sends one marker: "output past 64 MiB dropped". A job's bytes are
  never interpreted on either side.

### The tree, layers and the grant

- **Per-job grant.** `start` carries a grant in the model of agents' `rlg_…`: sha256-stored, one
  repo, one job attempt, read-only, expiring at the attempt's deadline, looked up on every use,
  revoked when the attempt ends or the runner is revoked. It opens only:
  - `GET /v1/code/ci/jobs/{job}/{attempt}/tree`: P1's cold tree, or P2's delta, as the
    `roll_fetch::pack` bundle Fargate tasks get.
  - `GET /v1/code/ci/layers/{id}`: P4's shared layers, refused for a layer of another key.
  - `PUT …/upper`: P4, bounded.

  It never opens git or the API. It's one row kind in the agents' grant table (a `scope` column),
  not a new token store or prefix.
- **Who fetches what, with which credential.** The agent fetches with the job's grant. A job
  never sees the grant: it is used by the agent outside the job's namespaces. Sizes are bounded by
  code-git's `Limits` (100 MiB a file, 2 GiB in all) as `roll_fetch` bounds bundles. The tree is
  written into the job's writable layer by the agent (in a helper user namespace of the job range,
  before the job's own process exists), with `roll_fetch::unpack`'s rules. P2's delta is
  `layers::delta` computed by roll from the store (O(change)) and shipped as files plus whiteouts,
  exactly what `Backend::new_upper` receives today.
- **Secrets.** Values are read by roll at `start` (as `CheckRunner::run` reads them now, only for
  a run about to start), sent in `start.env` over the link (TLS), and passed by the agent only to
  that job's `execve`. They never go in a file, a log, a frame roll stores, or the agent's own
  environ, and they're dropped from the agent's memory when the job ends. A hosted runner holds
  only the secrets of its running jobs. Protected environments never reach checks, as today.

### A customer's own runner: trusted by its owner, not by roll

- **Registration.** A manager of the owner registers it (`Code::manages`; agent tokens can't).
  Its row stores who registered it, never their token. It serves only that owner, and only repos
  where a manager enabled it: a repo setting, not `roll.toml`, so a change can't move its checks
  onto a machine.
- **What roll never sends it.** Anything of another owner's: jobs, trees, layers, images
  resolved with another owner's registry credentials, secrets, names. Blessed layers built on a
  roll runner are not sent either: it builds its own. Without its opt-in (`accept_untrusted`), it
  gets no untrusted tree, since a fork's code on the owner's machine is the owner's risk to take.
- **Secrets.** Only for an environment its registrant may read now, checked on every job
  (`maker_reaches(by, needs)`, the rule for what a person made acting later).
- **What its results decide.** Only checks of that owner's repos, shown with the runner's name.
  Its "passed" is the word of a machine the owner's manager chose to trust, so it counts as a
  completed run (`ran`, `satisfied` if success) for that repo's landings. Roll can't verify it,
  and the check says where it ran.
- **What its results never decide.** Anything outside that owner; a blessed state on any
  machine but itself (its layers stay local); passes reused by another owner (passes never leave
  their repo already).
- Open question 3 is whether the owner wants this, or wants a customer runner's passes kept out
  of landing decisions.

## 4. Scheduling and cost

### Lifecycle

- **Create.** When a trusted job of a repo has no runner with room, and no hosted runner of that
  repo is starting. The reconciler pattern is the sandboxes' (`agents/sandbox/reconcile.rs`): a
  desired state, idempotent creates found again by tag, a sweep for strays. It runs on the repo's
  owner node, under `Code::while_owner`, resumed by `Code::resume_repo`.
- **Size.** The offered size is the smallest that fits the largest check the repo declares, times
  a packing factor (default: room for 4 of its median check). Jobs are packed by `cpus` and
  `memory` against the runner's size, exactly as `Pool::reserve` packs them on a node. A check
  bigger than any size is `Spec`, `Size`.
- **Scale out.** A second runner of the same repo when jobs have waited for room longer than a
  cold start would take. P1–P3 runners keep warm state each to their own. P4 shares layers.
- **Keep.** After its last job a runner stays up idle for **T_keep = the cost of a cold start,
  in runner time**: the measured start of a runner of that size plus refilling its warm state
  (both recorded per repo from runs' `Timings`, 60 s until measured). This is the ski-rental rule.
  A runner never spends more idle than the start it might save, so it costs at most twice the best
  choice in hindsight, whatever the arrival pattern.
- **Then, on agent37: sleep or delete.**
  - Sleep keeps the disk (the blessed layers and the image store) at the disk rate, and wake
    resumes. Deletion loses them.
  - The rule: **sleep only if the jobs expected during the next day, times what a warm job saves
    against a cold one, exceeds a day of the asleep rate.** Otherwise delete. "Expected jobs" is
    the repo's trusted runs over the last 24 h. "What a warm job saves" is the measured difference
    of its warm and cold timings at the running rate, plus the runner start it avoids.
  - A runner asleep for the pool's `keep` (7 days) is deleted, as an unused key's state is.
- **On Fargate**, there's no runner (section 1). On a customer machine, roll never starts or stops
  it.

**Where reuse is worse.**

- **A repo that lands twice a day.** Each landing pays a runner start plus T_keep idle. A
  16 GB-disk runner asleep on agent37 costs $0.0474 a day (below), more than the same runs as
  per-job sandboxes cost. The rule deletes it instead of sleeping it, so it runs cold on a fresh
  runner each time: a sandbox start, as today's per-job model, but with its several checks sharing
  that one start.
- **Long checks at low utilisation.** A runner bills its whole size while half-empty. A per-job
  sandbox bills only its job, so it wins for long jobs unless the runner stays busy (the numbers
  below).

The scheduler doesn't hide either case: the usage page shows each runner's running, idle-kept and
asleep time.

### The cost model (provider cost, then price at +20%)

Rates in the repo:

- **Fargate**, on-demand Linux/ARM64, us-east-1 (`code-preview/src/sandbox.rs`): $0.03238 a
  vCPU-hour and $0.00356 a GB-hour. Billed per second, from the start of the image pull, with a
  **1-minute minimum** ([AWS Fargate pricing](https://aws.amazon.com/fargate/pricing/)).
- **agent37** default instances (`ResourceRates::AGENT37`): per 730-hour month, $0.80 a vCPU,
  $0.70 a GB of memory and $0.09 a GB of disk, **metered by the minute**. Asleep, the disk alone.
  The VM type costs 2.5× for compute.

Assumptions:

- A check of 1 vCPU and 2 GB (Fargate's smallest memory for 1 vCPU).
- Two run times: R = 20 s and R = 120 s.
- A hosted runner of 4 vCPU, 8 GB, 16 GB disk (the `large` size), whose busy share is u. A 1-vCPU
  job then uses a quarter of it.
- The start overhead of a per-job sandbox, **S, is not measured by roll on either platform**. It
  is written as S, and at most the rounding is counted below.

| Per job | R = 20 s | R = 120 s |
|---|---|---|
| **Fargate task per job (today)**: `max(60, S+R)` s × $0.0395/h | ≥ 60 s → **$0.000658** cost, **$0.000790** price | (150 s if S = 30) → $0.001646, $0.001975 |
| Fargate runner (not possible; for comparison): `R/u` × ($0.158/h ÷ 4) | u = 0.5: $0.000439 | u = 0.5: $0.002633 (worse than a task) |
| **agent37 sandbox per job** (1 vCPU, 2 GB, 8 GB: $0.00400/h), by the minute, S unpaid here | ≥ 1 min → **$0.0000667** cost, $0.0000800 price | ≥ 3 min → $0.000200, $0.000240 |
| **agent37 runner** (`large`: $0.014027/h running) | u = 0.5: **$0.0000390** cost, **$0.0000468** price; u = 0.8: $0.0000244 | u = 0.5: $0.000234 (worse); u = 0.8: $0.000146 |
| agent37 VM-type runner (compute 2.5×: $0.03211/h) | u = 0.5: $0.0000892 | u = 0.5: $0.000536 |

The arithmetic:

- An agent37 `large` runner is (4 × $0.80 + 8 × $0.70 + 16 × $0.09) / 730 = $0.014027 an hour.
- A quarter of it for 20 s at u = 0.5 is $0.014027 / 4 / 3600 × 20 / 0.5 = $0.0000390.
- A Fargate task's minute is ($0.03238 + 2 × $0.00356) / 60 = $0.000658.

What follows from the table:

1. **The platform dominates.** For short checks, agent37 costs about a tenth of Fargate per job,
   reused or not.
2. **Reuse saves the start, the rounding and the cold build.** On agent37 a runner beats a
   sandbox per job for short checks above about u = 0.3. For 2-minute checks it needs u > 0.58 to
   win on rounding alone.
3. **Warmth is the larger saving where builds are real.** It cuts R itself: 7.3 s to 2.3 s for
   the `npm install` check ([ci.md](ci.md)). Fargate runs today are always cold, because the pool
   isn't there.
4. **Latency.** This is the users' experience, and the owner's "best experience" point. A job on
   a running runner starts in milliseconds plus the delta's transfer, instead of a sandbox start.

Asleep on agent37, the `large` runner costs (16 × $0.09) / 730 = $0.001973 an hour, which is
$0.0474 a day. That is the price of keeping its warm state on disk, and what the sleep-or-delete
rule weighs.

**Metering.** A hosted runner is metered like a sandbox: each look charges its running and asleep
time at the rates of that look, cost plus markup (`pricing::Rate::over`), to the owner, in
`agent_sandbox_usage`'s pattern (its own table, `ci_runner_usage`). Each job's share (its cpus ×
run time over the runner's size) is shown per check, so a person sees what a check cost. The idle
remainder is shown as the runner's, not hidden in the checks. Customer machines are never metered.

## 5. What changes in the code

| Piece | Where | Change |
|---|---|---|
| the agent | `crates/ci-runner` (new); `roll ci runner up` in `roll-cli` | the link, leases, job-init (namespaces, overlays, cgroups, seccomp), the image store, the layer store, listing a run's layer (strict, as `layers::parse_listing` reads it) |
| wire types | `crates/agent-proto` (a `ci` module) | the frames above, fixtures regenerated as agents' are |
| relay side | `crates/code-control/src/ci_runners/` (new) | runner registration and tokens, `/v1/code/ci/connect`, leases and attempts in `code-sql` (one `db.write` per claim, renewal and result), grants (`scope = ci-job`), the reconciler for hosted runners, metering |
| `Isolation` over a runner | `crates/code-preview/src/runner_isolation.rs` (new) | P1: `prepare` sends the bundle, `attach` runs and streams. `CheckRunner::new(isolation, …)` works unchanged on top. |
| `pool::Backend` over a runner | `crates/code-preview/src/pool/remote.rs` (new) | P2: every `Backend` method becomes a call to one runner (`new_upper`, `run`, `list_upper`, `upper_usage`, `list_merged`, `keep_upper`, `drop_upper`, `put_layer`, `flatten`, `drop_layer`, `layers`, `remove_leftovers`, `usage`, `ready` = the probe). **A runner is a node**: one `Pool` per runner, so the pool's generations, promotion, flattening, revert handling and bounds are reused as they are. `layers.rs` doesn't change: roll still computes delta and fixup from the store. |
| choosing a runner | `CheckRunner` | maps (repo, trusted) to its runner's pool or `Isolation`; untrusted to today's path or a single-use runner |
| shared layers | `pool` (P4) | generations' layers as immutable objects in `pg_storage::Objects`, keyed by id and fetched by runners with the job's grant. The fixup and the compare-and-swap of the generation stay on the repo's owner node. |
| docs | `docs/code/ci.md` ("On the fleet"), this page, `docs/code/test-coverage.md`, `docs/code/http-api.md` | as each phase lands |

`Isolation` and `pool::Backend` are both kept, because they're the two seams the callers already
use. The agent implements both on its side of the link. Nothing in `pool/mod.rs`'s logic moves
into the agent. The agent never decides promotion. It lists and measures what roll asks for and
keeps or drops layers when told, as Docker's helper container does today.

### Phases

Each phase lands on its own, is useful on its own, and gets an independent security review given
the code, not this document's conclusions.

**P0: the probe** (a script and a report, no product code). Run in an agent37 default instance,
an agent37 VM, a Fargate task of the check template, an Ubuntu 24.04 host, and Docker here. It
records:
- nested user, pid, mount and network namespaces, with a fresh `/proc`;
- the pool's `PROBE` overlay steps with `userxattr` and the pinned options, read back from
  `mountinfo`;
- a whiteout made by the agent;
- `mknod` and `setxattr user.overlay.*` through the merged view, both refused;
- the upper unreachable after `pivot_root`;
- a writable cgroup v2 subtree;
- start and wake times of the platform's sandbox;
- for agent37, whether a woken instance resumes its processes.

*Review*: none; the report decides P1's platform and is attached to P1's review.

**P1: cold jobs on a runner, one backend.** The agent and the link, on agent37 (the default type
if P0 passed, else the VM type), trusted jobs only, behind `Isolation`. Each job is namespaces
plus the tree copied into its own writable layer: no blessed state yet, so runs are `Cold` as on
Fargate today. A runner per repo, packed, kept by the ski-rental rule, slept or deleted by the
rule above, metered. This removes the per-job sandbox start.

*Review asks*:
- Can a job reach the agent's processes, fds, token, link or memory?
- Can it read another concurrent job's env, files, sockets or output?
- Can it leave anything in the runner that a later job reads (`/tmp`, `/dev/shm`, the image
  store, the cgroup tree, keyrings, the network namespace)?
- Can a frame it influences change a result?
- Can a lost lease, a replayed `start` or a late `ended` make roll count a result twice or run a
  job twice?
- Do grants open anything but their job's tree?
- Is the token absent from every environ and file?
- Is the uid mapping such that no job uid is the agent's?

**P2: warm jobs.** `pool::Backend` over the runner (`pool/remote.rs`). Runner-local blessed
states: a runner is a node, so a runner's loss loses its states, as a node's does today.
Promotion as today. Revert and `ci reset` reach the runner's pool.

*Review asks*:
- With `userxattr`, can a job make anything a listing reads as overlay's own (a whiteout, an
  opaque or redirect attribute) by any path: through the merged view, through the upper, through
  a remount, or through its user namespace's capabilities?
- Is a run's layer listed only after every process of the job is gone?
- Do the pinned mount options hold on this platform (`mountinfo`, as the probe reads)?
- Does the listing refuse what it can't read?
- Can a run of a fork's tree ever touch a runner that holds a blessed state?

**P3: customers' machines.** Registration, the repo setting enabling a runner, routing,
`accept_untrusted`, secrets through `maker_reaches`, results shown with the runner's name. Docs
for running it under systemd and in Docker, with the AppArmor profile.

*Review asks*:
- Can a runner be given anything of another owner's (a job, a tree, an image pulled with another
  owner's credentials, a secret, a name in an error)?
- Can a change move its own checks onto a machine (the setting must not be `roll.toml`'s)?
- Can an agent token register or enable a runner?
- Does a runner's revocation end its link and grants at once?
- Can a result from a runner decide anything outside its owner's enabled repos?

**P4: shared layers and scale-out.** Layers in object storage, fetched on demand by any runner
of the repo. Promotion by the owner node with a compare-and-swap over the generation. More than
one runner per repo. Single-use runners for approved fork runs (and Firecracker per job where the
platform has KVM, if the owner wants it).

*Review asks*:
- Can a runner fetch a layer of another key, repo or owner?
- Can an upload become a layer without the owner node's promotion?
- Is a layer immutable once named (a new id per upload, never reused, as chunk keys in streams)?
- Can a single-use runner ever be given a blessed layer?

**Fargate, separately: warm without reuse** (optional, independent of P1–P4). A Fargate task's
`fetch` downloads a generation's layers and the delta instead of the whole tree, and unpacks them
into the task's storage. It's cold-start-bound but build-warm, so the `npm install` case gets
faster there without a long-lived task.

## 6. What stays out

- **Docker inside a check** (`docker build`, compose, testcontainers). A job has no
  `SYS_ADMIN` and no daemon. A check that needs one runs on today's path, or on an agent37
  VM-type single-use runner, later.
- **Service containers next to a check** (a Postgres for tests). roll's own products, reached the
  way previews reach them, are the way.
- **GPU jobs, Windows and macOS runners.**
- **Sharing anything across owners**: runners, layers, images, image stores.
- **Reusing anything for untrusted trees**: no runner, layer or image store a trusted job used.
- **A VM per job by default.**
- **Memory snapshots of warm processes** (forking a running test server): agent37's wake may
  resume processes, but a job's processes never outlive it here, so there is nothing to snapshot.
- **Previews on runners.** Previews keep their own path (`Isolation`, `roll-intercept`).
- **The open items [ci.md](ci.md) lists for today's pool.** These are the host gateway, images
  already on a node, and pulls to any registry host. On a runner they become:
  - the job's network (open question 5);
  - images resolved by the agent per repo, so nothing of another owner's is present;
  - registry pulls from inside the sandbox's own network, never from a fleet node.

  They don't carry over unchanged, and P1's review checks them.
