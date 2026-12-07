# roll CI: the runner agent (design)

Status: **phase P1 is built** ([ci-runners.md](ci-runners.md): what it does, how to run it, and
what it exposes a machine to; "P1 as built" below says where it differs from this page). The rest
is design. It continues [ci.md](ci.md) ("On the fleet"), which says
the next step is to put the pool on Fargate, agent37 sandboxes and customers' own machines through
a job-pulling agent written against `pool::Backend`. This is the second revision. It follows an
independent security review that ran its own experiments against the first. Every claim taken
from that review was checked again here. The places where the result differs from the review are
said where they come up.

## In two minutes

Today every check is a container of its own, made for the run and removed after it, on roll's own
nodes. On the fleet, every check is a Fargate task of its own. That costs a task start, at least
a minute of billing, and a cold tree, because the pool's blessed state doesn't exist there.

This design adds a **runner agent**: a small roll process that lives in a long-lived machine,
pulls jobs from roll, and runs many of them there, several at once, without a sandbox start per
job. The machine is either the customer's own or a VM roll rents.

**On cost, the honest answer comes first.** A hosted runner has to be an agent37 **VM-type**
instance: gVisor isn't the boundary between one runner's jobs, so the default type is out. Its
compute costs 2.5× the default type's. At provider cost plus 20%, with the arithmetic in
"Cost":

- **Against a Fargate task per check**, a VM-type runner is cheaper above about **7% busy** for
  20-second checks, and above about **20% busy** for checks of two minutes or more.
- **Against one agent37 default sandbox per check**, it is cheaper only for checks **shorter than
  30 seconds**, and then only above about **67% busy** (at 20 s). For checks of a minute or
  longer it is **never** cheaper, at any utilisation: reuse can't win back 2.5× compute.

So a hosted runner buys start latency and warmth, not money. Both of those have cheaper routes:
warm layers fetched into a per-check sandbox, and agent37's default type at a tenth of Fargate's
price per short check.

**Recommendation.** Build the runner **for customers' own machines first**:

- It costs roll nothing to run, and gives fast, warm CI on hardware the owner already has, behind
  NAT.
- Inside it, each job is **today's pool on the machine's own Docker**: one container per job, the
  isolation roll already reviewed, warm layers as on roll's nodes. A container start (248–358 ms
  here) is cheap once there is no sandbox start to pay.

Don't build hosted runners yet. Measure two starts first: an agent37 default sandbox's and a
Fargate task's. Then decide between moving hosted checks from Fargate to **one agent37 default
sandbox per check** (a separate `Isolation` backend; open question 1) and hosted VM-type runners
for repos whose measured load passes the break-even.

The rules that hold wherever a runner runs:

- **A runner serves one owner, one repo, one trust class and one secrets environment.** It never
  holds a fork's unapproved code. It never runs on nodes roll owns. Its age and job count are
  capped. After a stop it boots fresh, and no process is ever resumed.
- **The agent is the only reporter.** It talks to roll over one outbound link no job can reach.
  Exit codes, timeouts and out-of-memory kills come from the container runtime or the kernel,
  never from anything a job wrote.
- **A pass carries where it ran.** A pass from a customer's runner stands only for runs on that
  same runner. Disabling the runner voids its passes. A customer's runner never uploads layers.
- **No weaker fallback.** If a platform can't give a job the isolation described here, its checks
  run as today: one container or task per check.

An agent that starts each job in Linux namespaces itself (about 10 ms instead of a container's few
hundred) is kept as a later, optional mode. Its requirements are written out below; the review
found three of them.

## Open questions for the owner (with the defaults work proceeds on)

1. **Hosted runners at all?** Default: **not yet**. Build customers' machines first (P1). For
   hosted checks:
   - measure an agent37 default sandbox's start and a Fargate task's start (P0);
   - weigh **one agent37 default sandbox per check** as a new `Isolation` backend: $0.0000667
     against Fargate's $0.000658 for a 20-second check, a gVisor sandbox per check, and no runner.
     It's a separate design, not this one.
   - Build hosted VM-type runners only if start latency, measured, is what users feel, or for
     repos with sustained short checks above the break-even.
2. **Where hosted runners run, if they're built.** Default: agent37's **VM type** (a kernel of
   its own, KVM, Docker inside), each job a Docker container in it. Never gVisor's default type,
   never Fargate, never a node roll owns.
3. **One secrets environment per runner?** Default: **yes**. Every value a job sees passes
   through the agent's memory, and two trusted jobs of one repo may still be allowed different
   environments. The cost is more runners (and more idle time) for repos whose checks use several
   environments. The alternative needs the agent to never hold two environments' values at once,
   which this design can't show.
4. **Can a customer's own runner land a change?** Default: yes, for repos of that owner where a
   manager enabled that runner, with the runner named on the check. Its passes are never reused
   by anything but itself.
5. **Runner age and job caps.** Default: 12 hours or 500 jobs, whichever comes first; then the
   runner is deleted and a new one starts fresh. That bounds how long a compromise lasts, and
   costs warm state at each replacement (until P4's shared layers).
6. **Keep-warm time.** It's billed to the owner like a sandbox's running time. Default: yes,
   bounded by the rule in "Scheduling" and shown on the usage page.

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
- **What's missing.** A long-lived machine that takes many jobs. On the fleet, a "node" is a
  Fargate task or an agent37 sandbox, which takes seconds to tens of seconds to start and is
  billed by the second (Fargate: a 1-minute minimum, from the image pull on) or by the minute
  (agent37). Customers can't run roll's checks on their own machines at all.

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
  push can in turn trigger multiple CI jobs that all fetch the same history", answered with a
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
  - [agent37](https://www.agent37.com/docs/agents-api/vm-instances) can resume a sleeping
    instance's processes. This design deliberately doesn't use that (section 4).

So the published pattern is: the server keeps state, jobs fetch only what they read, state is
shared per node, and testing moves post-merge. roll code already has the server side and the
post-merge path ([ci-decisions.md](ci-decisions.md)). The blessed state is roll's "snapshot", and
every run is a fork of it.

## 1. What is shared and what is never shared

### The boundaries

| Boundary | Separates | Rests on |
|---|---|---|
| **Runner machine** (a customer's machine, or an agent37 VM-type instance) | Owners, repos, trust classes and secrets environments from each other | The customer's own machine, or agent37's hypervisor (KVM) |
| **Job** (inside a runner) | Jobs of one runner from each other, and jobs from the agent | Today's hardened check container (P1, P2), or later the agent's own namespaces (P3) |
| **Agent ↔ roll** | What roll believes from what a job did | One outbound link only the agent holds; roll checks every claim against its own state |

**A runner's key is (owner, repo, trust class, secrets environment).** It only ever takes trusted
jobs. The jobs it shares a machine with come from code the repo's writers landed or pushed, and
see the same secrets environment. Within that key, a breakout from one job reaches only what
another job of the same key could already see. A check with no secrets environment is a key of
its own ("none").

**Untrusted trees never use a runner.** A fork's change (`trusted: false`, run only after
`approve-run`, one head at a time) runs on today's path: a container on roll's node or a Fargate
task of its own, cold. Approved fork runs are rare, so keeping them there costs little.

**gVisor is not a boundary between a runner's jobs.** gVisor's security model is the sandbox
against its host. All processes in one agent37 default instance share one Sentry, whose user
namespaces, ptrace checks, `/proc` and overlay are its own implementation. A probe can show those
features *work* there. It can't show they *isolate*. So a hosted runner is a VM-type instance
running a real Linux kernel, and a default instance is only ever a sandbox for one check.

Rejected boundaries:

- **A runner per owner or per repo across environments.** One environment's values would sit in
  the same agent's memory as another's.
- **A VM per job.** This is the strongest boundary, and it is what Fargate already gives each
  check. It is the per-job start again, so it's no runner.
- **Fargate as a runner host.** Its seccomp profile can't be changed, and only `SYS_PTRACE` can
  be added ("What each platform allows"). The only "runner" possible there would be jobs sharing
  one task's namespaces and filesystem: review break 3 again.

### Inside a runner, P1–P2: one container per job

The agent drives the machine's own Docker through today's pool (`pool::Pool` over
`pool::docker::DockerBackend`). Each job is a **hardened container of its own**, made for the job
and removed after it, exactly as on roll's nodes ([ci.md](ci.md), "Hardening"):

- an init and no new privileges;
- the CI capability set, without `MKNOD` or `SYS_ADMIN`;
- memory without swap, a CPU limit, `PidsLimit` 1024;
- a bridge network of the runner's own, with traffic between containers off;
- the overlay volumes over the blessed state, with their pinned options and their probe.

What jobs share is what checks on one roll node share today: the kernel, the Docker daemon, the
image store, and the blessed layers (read-only). The three historical breaks don't apply, for the
reasons [ci.md](ci.md) "Trust" gives: a container per job, its own pid namespace, writes only into
its own writable layer, and listings strict.

This mode adds one thing over a roll node: the **agent**, which holds the link and talks to the
Docker socket.

- The Docker socket is root on that machine. So the agent, `dockerd` and the machine are one trust
  domain, and the machine is the runner's key alone.
- No job container gets the socket, the agent's files or its network namespace. Each job joins
  the runner's bridge, and the agent listens on nothing: its link is outbound.

**Per-user kernel limits are shared by every job in this mode.** Under rootful Docker, every check
container's root is the machine's uid 0, and per-user limits (inotify instances and watches, epoll
watches, pipe buffer pages, the RLIMIT ucounts) are counted per uid. So one job can exhaust
them for the others and for the machine's own root processes, `dockerd` and the agent included.
Item 3 below shows the mechanism: measured across user namespaces, 128 inotify instances, then
`EMFILE` for a neighbour. It is **not tested on Docker itself** here, because doing so would
starve the host's own root processes while the test held them.

The same holds for **today's pool on roll's nodes**. It is pre-existing, and it is listed in
"What stays out" for ci.md. On a runner machine, the agent's launcher raises those limits for the
whole machine (it's the runner's own kernel), so starving them takes thousands of objects, not
128. They can't be split per job in this mode. A neighbour's check going red is then roll's
failure only if it shows as such: an `EMFILE`/`ENOSPC` from inotify in a check's output is noted
on the check.

### Inside a runner, later (P3): the agent's own namespaces

An agent that starts jobs itself, without a container start, is about 10 ms against a container's
few hundred. That only matters once nothing slower is left in a job's start. It is optional. Its
requirements, all checked again here:

**1. The agent and everything it runs are inside a user namespace that doesn't map the machine's
uid 0.**

- `/proc/sys` and `/proc/sysrq-trigger` are guarded by uid, not by capability, once their masks
  are off. And their masks must be off for a nested pid namespace to mount a fresh `/proc` (`systempaths=unconfined`, measured in the
  first revision).
- The review proposed "the agent runs as a non-zero uid holding only `SETUID`/`SETGID`". **That
  isn't enough**: a process holding `CAP_SETUID` in the machine's own namespace can `setuid(0)`
  whenever it likes (measured below).
- So a launcher creates one user namespace, U0, mapping the runner's uid ranges but **not uid 0**.
  It then execs the agent inside U0 and keeps nothing running outside. The agent is root of U0,
  with every capability only over U0's ids. Global sysctls and `sysrq-trigger` refuse it
  (measured).
- The launcher is either root once at boot (the VM's init, a customer's systemd unit that execs
  into U0), or `newuidmap`/`newgidmap` with an `/etc/subuid` range for an unprivileged runner
  user.
- On Docker the equivalent is rootless mode or `userns-remap`, so that the runner container's root
  isn't the machine's.

**2. Who mounts what.**

- The overlay is mounted by **the job's own user namespace**, in a mount namespace that user
  namespace owns. Its job-init is root there and mounts before dropping its capabilities.
  Measured: run by uid 100000 with nothing else, `unshare -Urm` plus overlay over an ext4 lower
  and an **ext4 upper** works with `userxattr` and the pinned options. Deleting a lower file and
  renaming a lower directory through it made the kernel's own whiteouts on ext4.
- Layers are written (files, chowns, whiteouts) by a helper in a user namespace mapped to the
  runner's job range. Measured: root of such a namespace can `mknod c 0 0` **on ext4** too, not
  only on a tmpfs it mounted. That's why jobs never keep `MKNOD`.
- So `CHOWN`, `DAC_OVERRIDE`, `FOWNER` and `MKNOD` are only ever held over U0's or a job's ids,
  never over the machine's.

**3. Writing a job's uid map.** The kernel refuses a map written by a process that isn't the job
namespace's owner and doesn't hold `CAP_SYS_ADMIN` over it.

- Measured: root with Docker's default capabilities got `EPERM` for every map, even `0 <owner>
  1`. That is consistent with `map_write`'s check for `CAP_SYS_ADMIN` over the target namespace,
  read from the source.
- The namespace's owner holding only `CAP_SETUID`/`CAP_SETGID` in the parent could write a range
  that maps its root to another uid. `SETFCAP` turned out not to be needed in this test.
- So the agent forks a small helper per job: it becomes the job's owner uid in U0, keeps those
  two capabilities, makes the job's user namespace, and writes the map.

**4. Owners per job, for per-user limits.** The review found that jobs in sibling user namespaces
share per-user limits. Reproduced: two job namespaces owned by the same uid; A opened 128 inotify
instances, then B got 0 (`EMFILE`).

The counter a job is charged at one level up is keyed by the **owner** of its user namespace, not
by the uid it runs as:

- A third namespace **owned by another uid but mapped to the same range** (its root running as
  the same outside uid as A's and B's) got its own 128.
- Inside an agent namespace U0 whose root set U0's `max_inotify_instances` to 10, jobs owned by
  1001 and 1002 each got 10 while the other held theirs. A second job owned by 1001 got 0.
- Each job could raise its own namespace's limit to 1000, which changed nothing.

So: **each concurrent job's namespace is owned by its own uid in U0**, and the agent sets U0's
per-user limits to the runner's total divided by its concurrent jobs. The runner's total is bounded
one level up (U0's owner at the machine level), and the launcher raises that where the platform
allows. That splits every limit kept in ucounts: inotify instances and watches, user and other
namespaces, and from the source the RLIMIT ucounts.

**What owners can't split** (from the kernel source, not tested): limits kept per running uid in
`user_struct`, notably pipe buffer pages. Past the soft limit, new pipes shrink to one page: a
slowdown, not a failure, while the hard limit stays at its default 0. Processes are limited per
job by `pids.max`, never `RLIMIT_NPROC`.

**Where this differs from the review.** The review suggested a distinct outside uid range per
concurrent job. That would split the per-uid limits too, but the shared read-only layers would
then be unmapped (`nobody`) in every other job's namespace, and copy-up of such a file fails.
Fixing that needs idmapped mounts of the layer store. Those need `CAP_SYS_ADMIN` over the layer
filesystem's superblock namespace (the machine's, for ext4), so a privileged component outside
U0 would have to make them per job. Owners per job gets the ucount split without it.

**5. Overlay's own attributes under `userxattr`.** The first revision's reasoning was wrong.
Reproduced on 6.12: root of a job's user namespace set `user.overlay.opaque`, `redirect`,
`metacopy`, `whiteout` and `whiteouts` through the merged view, every call returning 0. The upper
held them **escaped** (`user.overlay.overlay.*`). Stacked as a lower, that escaped upper was
inert: nothing below was hidden or redirected.

A GNU `cp -a` of the merged view wrote them **unescaped**. Stacked over a lower holding files the
copy didn't, the unescaped copy:

- **hid the lower's files** under the directory marked `opaque=y`: a real hiding;
- made the directory with a `redirect` return `EPERM` on lookup. It was not redirected:
  `userxattr` mounts refused every `redirect_dir=` mode tried;
- made the file with `metacopy` return `EIO` on read;
- left the xattr whiteouts (`opaque=x` plus `whiteout`, with or without a `whiteouts` marker on
  the directory or the layer's root) **not honoured**. The marked files still showed. Why isn't
  established.

A busybox `cp -a` (today's flatten helper's) kept no extended attributes at all (checked). So:

- Every copy, flatten, upload and unpack drops `user.overlay.*` and `trusted.overlay.*` (tar
  writers and readers included).
- Promotion refuses an upper that holds escaped overlay attributes (`user.overlay.overlay.*`), as
  it refuses an unreadable listing.
- P0 and P3's probe check that a job's attributes come out escaped and that roll's copies drop
  them, instead of expecting a refusal.

On kernels 5.11–6.6 the behaviour differs. Escaping came in 6.7, and before it overlay refused to
set its own attribute names through the merged view. That is from the kernel's history, **not
tested here**. The probe reads the behaviour on each machine rather than trusting the version.

The same applies to **today's pool on rootless Docker**, whose overlay volumes use `userxattr`.
There, jobs need no capability to set `user.*` attributes on their own files. Today's flatten
happens to drop them, but promotion should refuse escaped attributes there too.

**6. The rest of job-init**, as in the first revision:
- new pid, mount, network, IPC, UTS and cgroup namespaces, with pid 1 job-init reaping;
- `pivot_root` and the old root detached, so the upper is unreachable;
- the CI capability set without `SYS_ADMIN`, `MKNOD` or `SYS_PTRACE`;
- `no_new_privs`, seccomp, `close_range`;
- a delegated cgroup per job.

The "verify" checklist below lists what each implementation review confirms.

### The three historical breaks, against this design

| Break | P1–P2 (a container per job) | P3 (the agent's namespaces) |
|---|---|---|
| 1. `/proc/<pid>/mem` of the supervisor | No supervisor in the job's container; the agent is a process of the machine, outside every container's pid namespace | The agent's pid isn't in the job's pid namespace; it runs as root of U0, a uid outside every job's map; it isn't dumpable; the job has no `SYS_PTRACE` |
| 2. Writing to the supervisor's stdout via `/proc/<pid>/fd/1` | No path, for the same reasons. A job's output is its container's log stream, which the agent reads and sends as data | No path. A job's own stdout is a pipe the agent reads; whatever arrives is output, framed as data |
| 3. A dirty-state scan fooled by renames and ctime-less mmap writes | No scan of shared state: a fresh writable layer per job, listed (strictly) only after its container is gone; `redirect_dir=nofollow` pinned and probed | The same, after the job's pid namespace is gone and its cgroup empty; plus the `userxattr` rules above |

What this rests on, said plainly. P1–P2 rest on the container isolation roll uses on its nodes
today, plus the machine being the runner's key alone. P3 rests on the kernel's namespace and
credential checks between jobs of one key. Either way, an escape reaches the machine and so its
agent: the link credential, the current jobs' secrets (one environment) and the layers. It can
forge results for that runner's jobs. That is bounded by the key, by the link credential only
being able to report jobs roll leased to this runner (section 3), and by the runner's age and job
caps (section 4).

### What each platform allows

**Fargate: no runner.**
- [AWS's API reference](https://docs.aws.amazon.com/AmazonECS/latest/APIReference/API_KernelCapabilities.html)
  says "Tasks launched on AWS Fargate only support adding the `SYS_PTRACE` kernel capability".
- Privileged mode isn't available, a task can't change its seccomp or AppArmor profile, and
  creating a user namespace fails with `EPERM` in unprivileged containers on Fargate
  ([aws/containers-roadmap#2102](https://github.com/aws/containers-roadmap/issues/2102), open over
  three years; [#1957](https://github.com/aws/containers-roadmap/issues/1957);
  [zeroae/countersign#18](https://github.com/zeroae/countersign/issues/18)).
- Not run here; P0 runs the probe as a task of the check template.
- Fargate keeps one task per check (a Firecracker microVM each), and can be made warm without
  reuse.

**agent37 default instances (gVisor): one check per instance at most, never a runner.** See
"gVisor is not a boundary" above. What gVisor supports matters only for whether a single check
runs there: user namespaces reportedly yes, and overlay in a nested user namespace has a known
`EPERM` on directory rename ([gvisor#14033](https://github.com/gvisor/gvisor/issues/14033)).

**agent37 VM instances: the hosted runner, if one is built.**
- [Their docs](https://www.agent37.com/docs/agents-api/vm-instances): "a full Linux virtual
  machine with its own kernel and KVM hardware virtualization", Docker-in-Docker works, compute
  "2.5x the default rate", and it "cold-boots on start".
- Not measured: boot time, whether cgroups are delegated, and whether the pool's overlay probe
  passes in their Docker. P0 checks all three.

**Customer machines: the first runner.**
- P1–P2 need Docker (rootful or rootless) on which the pool's overlay probe passes. Otherwise the
  runner's checks run cold there, with "why" in `Pool::cold_because`.
- The Docker socket is root on that machine. Run the runner on a machine or VM dedicated to CI,
  not a workstation with other users' data.
- P3 additionally needs:
  - Linux ≥ 5.11 (6.7+ for the attribute behaviour above);
  - unprivileged user namespaces allowed (on Ubuntu ≥ 23.10, an AppArmor profile granting `userns`
    to the runner's binary);
  - `newuidmap`/`newgidmap` with an `/etc/subuid` and `/etc/subgid` range of at least 65536 ×
    (concurrent jobs + 2) for the runner's user, or a root launcher that execs into U0 at start;
  - a delegated cgroup v2 subtree (systemd `Delegate=yes`).

**roll's own nodes: never.** A container start there costs a few hundred milliseconds and each
check already has its own container. A runner would add a long-lived privileged process for
nothing.

## 2. How a job is isolated without a sandbox start

Measured on ai-server (36 cores shared with other tenants, kernel 6.12.94, Docker 29.9 with runc
1.5.2, no gVisor, overlayfs on ext4), 2026-12-06 02:50–02:56 CET, at load averages that fell from
77 to 33. Each figure is the median of 20 runs of a no-op job (`true`), with min and max. This is a
rough comparison within one sitting, not a benchmark. How each was run: the in-sandbox candidates
inside one throwaway `debian:trixie` container, as uid 100000 (`setpriv`), with every capability
dropped except `SETUID`, `SETGID` and `CHOWN`, and seccomp, AppArmor and `systempaths`
unconfined; the Docker figures from the host's `docker` CLI. Every container was removed.

| Candidate | What was timed | Median (min–max) |
|---|---|---|
| (floor) | fork+exec of `true` | 0–1 ms |
| (b) `unshare` by the agent | user+pid+mount+IPC+net+UTS namespaces, a fresh `/proc`, `true` | **3 ms** (2–4) |
| (b) the same, with the job's file system | plus a tmpfs, an overlay (`userxattr`, pinned options) over a layer, a read, a write, and a directory rename copied up whole | **10 ms** (10–12) |
| (a) rootless `runc run` | an Alpine rootfs bundle, `true`, no cgroups | **45 ms** (44–51) |
| (d) Docker, pre-created | `docker start -a` of a container made beforehand | **248 ms** (235–825) |
| **today, and P1–P2 on a runner** | `docker run --rm`, hardened (`--init`, no caps, no network, limits) | **358 ms** (334–1193) |
| (old shared runner) | `docker exec` into a running container | 81 ms (70–95) |
| (CLI overhead) | `docker version` | 36 ms (29–42) |

Not measured:

- **bubblewrap**: not installed here. bwrap ≥ 0.12 fails under gVisor, which lacks `openat2` and
  `mount_setattr`.
- **gVisor per job** and **Firecracker**: neither is installed here. Firecracker's README
  advertises starts "in as little as 125 ms"; that is its claim, not ours.
- **The provider starts** (an agent37 instance, a Fargate task): not measured either. They're the
  number the whole design turns on, and P0 measures them.

| | Start | Needs from the platform | Choice |
|---|---|---|---|
| **today's container per job, inside a long-lived machine** | 248–358 ms (measured) | Docker on the machine, the pool's overlay probe passing | **P1–P2**: the isolation roll already reviewed; the start is small next to the sandbox start it removes |
| (b) the agent's own namespaces | ~3 ms, ~10 ms with the overlay (measured) | user namespaces allowed, an unmasked `/proc`, a launcher mapping U0, owners per job, a delegated cgroup | **P3, optional**, with the requirements in section 1 |
| (a) rootless runc or crun | 45 ms (runc, measured) | the same, plus writable cgroups or `--rootless` ignoring them | fallback for (b) if writing job-init proves wrong in review |
| (c) gVisor or a microVM per job | the per-job sandbox start again | `runsc`, or `/dev/kvm` (agent37 VM, EC2 metal; not Fargate, not agent37 default) | not a runner: it's what Fargate already does per check |
| (d) pre-created containers | 248 ms (a container started early *is* a shared runner) | Docker | saves only the create (≈ 80 ms); not worth its states |

## 3. The job protocol

### Identity and the link

- **A runner is a machine.** It's registered like an agents machine, with a token `rlm_…`:
  device login for a customer's machine, minted by the reconciler for a hosted one.
  - The token opens only `GET /v1/code/ci/connect`, never `/v1/code/agents/connect`, git or the
    API.
  - It's stored as sha256, looked up on every connect, never cached. Revoking it closes the link
    at once.
  - The agent reads it from its environment and re-execs itself without it, as `roll agent up`
    does in a sandbox, so no job container's environ or files ever hold it.
- **The link** is one outbound WebSocket in the relay's style ([agents.md](agents.md), "The relay
  protocol"): JSON frames, ping every 20 s, jittered reconnect.
  - Its frames are CI frames only: `hello` with the runner's version, size and P0 probe result,
    plus the job frames below.
  - It never carries agents' commands.
  - Everything is pulled: roll never dials a runner.
- **Not a mode of `agent-host`.** A CI runner holds different powers (the Docker socket, or
  later U0), a different trust model, and a different lifecycle. It's a sibling: a new crate,
  `crates/ci-runner`, run as `roll ci runner up` from `roll-cli`. It shares the wire style and,
  once extracted, the link client from `agent-host/src/relay.rs`.

### Jobs

```
relay → runner   offer {job, attempt, lease_ms, size, image, deadline}
runner → relay   claim {job, attempt}                 within room; anything else is declined
relay → runner   start {job, attempt, grant, env, run, timeout, fresh}
runner → relay   renew {job, attempt}                 every lease_ms / 3
runner → relay   output {job, attempt, seq, stream, bytes}   bounded; data only
runner → relay   ended {job, attempt, end, timings, usage}   end: exited(code) | oom | timeout | couldnt(cause, about, why)
relay → runner   cancel {job, attempt}                kill, tear down, then ended
```

- **The job's id is its key, and `attempt` is its fencing token.** Roll leases one attempt to one
  runner. The claim, every renewal and the result are each one `db.write` in `code-sql` that
  compares the live attempt and its lease holder before writing, so a duplicate, late or foreign
  `ended` changes nothing. A runner never starts a job id twice: a repeated `start` is answered
  with the stored `ended` or `running`.
- **Leases.** Default 30 s. A runner that can't renew for a whole lease kills the job. Roll gives
  up the attempt at its deadline plus a lease, whatever the runner says.
- **A dead runner or machine is roll's failure.** An attempt given up on is
  `RunOutcome::CouldntRun { cause: Roll, about: None }`: "the runner went away while it ran".
  [ci-decisions.md](ci-decisions.md)'s retry rules apply unchanged, and the retry is a new attempt
  that may go anywhere the run may go.
- **Results come from the runtime, not the job.** The exit code and OOM come from Docker's
  container state, as in `DockerBackend::run` (in P3, `waitid` on job-init's pidfd and the
  cgroup's `memory.events`). The timeout comes from the agent's timer. `couldnt` covers only what
  the agent saw before the job's process started, with [ci.md](ci.md)'s causes, and `ci::blame`
  keeps deciding whose a `Spec` is.
- **Output** is sent in numbered frames, bounded per job (64 MiB by default; past it, one marker
  and the rest dropped), masked in roll by `runner::mask`, and never interpreted.

### The tree, layers and the grant

- **Per-job grant.** `start` carries a grant in the model of agents' `rlg_…`: sha256-stored, one
  repo, **one job attempt**, read-only, expiring at the attempt's deadline, looked up on every
  use, revoked when the attempt ends or the runner is revoked. It opens only that attempt's tree
  (`GET /v1/code/ci/jobs/{job}/{attempt}/tree`), never git or the API. It's one row kind in the
  agents' grant table (a `scope` column), not a new token store or prefix.
- **The tree.** A cold run gets the `roll_fetch::pack` bundle Fargate tasks get. A warm run gets
  `layers::delta` (files and whiteouts) computed by roll from the store. Sizes are bounded by
  code-git's `Limits`, and the tree is written by `roll_fetch::unpack`'s rules. A job never sees
  the grant.
- **Layers.** In P1–P3 every runner's blessed states are its own, built from its own landed runs
  on top of trees roll sent it, exactly as a roll node's are. A runner never uploads a layer, and
  nothing a runner made is sent to anything else. P4 (shared layers for hosted runners only)
  changes that, under its own review.
- **Secrets.** Values are read by roll at `start`, only for a run about to start, and sent in
  `start.env` over the link. The agent hands them to that job's container as Engine API `Env`
  values. They're never in a file, a log or the agent's own environ, and they're dropped from its
  memory when the job ends. A runner's jobs all use its key's one environment, and protected
  environments never reach checks.

### Where a pass ran: reuse and the tested-tree rule

[ci-decisions.md](ci-decisions.md) reuses a pass for any later run with the same input identity,
and the tested-tree rule takes a landing pass for an identical tree. Neither records where a pass
ran. A customer's runner, which roll can't check, could report a pass it never ran, and that pass
would then stand for roll-hosted runs of the same identity for up to `reuse_hours`, even after a
manager disabled the runner.

So every stored pass carries **`runner: {class, id}`**:
- `roll` for roll's own nodes, Fargate and hosted runners;
- `self` with the runner's id for a customer's runner.

Changes to roll code:

- **Reuse and the tested-tree rule read a pass only from a runner trusted at least as much as the
  run being decided.** A run that roll's runners would do reads only `roll` passes. A run on
  customer runner X reads `roll` passes and X's own. Two customer runners never read each other's.
  This is one condition in the lookups of `Code::decide` and `Code::ci_keep_pass`, and a column on
  the passes' table.
- **Disabling a runner for a repo, or revoking it, voids its passes** there. They are deleted in
  the same `db.write` as the disable or revoke, so nothing reuses them afterwards.
- `GET …/ci` and each check's `decision.from` name the runner a reused pass came from.

### A customer's own runner: trusted by its owner, not by roll

- **Registration.** A manager of the owner registers it (`Code::manages`; agent tokens can't). Its
  row stores who registered it, never their token. It serves only that owner, and only repos where
  a manager enabled it: a repo setting, not `roll.toml`, so a change can't move its checks onto a
  machine.
- **What roll never sends it.** Anything of another owner's. No untrusted tree, ever, in this
  design: unlike the first revision, there is no opt-in. Never a protected environment.
- **Secrets.** Only for its key's environment, and only while its registrant may read that
  environment now, checked on every job (`maker_reaches(by, needs)`).
- **What its results decide.** Only checks of its owner's enabled repos, named with the runner.
  A completed run there counts as `ran`, and as `satisfied` if it passed, for that repo's
  landings: open question 4. Its passes are reused only by its own runs.
- **Its warm state** is its own pool's blessed states, on its own disk, built from trees roll sent
  it plus what its landed runs wrote. It's never promoted to, uploaded to or read by roll or any
  other runner.

## 4. Scheduling and cost

### Lifecycle of a hosted runner (if built)

- **Create.** When a trusted job of a key has no runner with room and none of that key is
  starting. The reconciler follows the sandboxes' (`agents/sandbox/reconcile.rs`): a desired
  state, idempotent creates found again by tag, a sweep for strays. It runs on the repo's owner
  node under `Code::while_owner`.
- **Size and packing.** The smallest offered size that fits the largest check of the key, times a
  packing factor (room for 4 of its median check). Jobs are packed by `cpus` and `memory`, as
  `Pool::reserve` packs them.
- **Keep.** After its last job a runner stays up idle for **T_keep = the cost of a cold start in
  runner time**: its measured boot plus refilling its warm state, 60 s until measured. This is the
  ski-rental rule: never more than twice the best choice in hindsight.
- **Then stop, or delete.**
  - A stop keeps the disk (its layers and image store) at the disk rate, and the next start
    **boots fresh**. agent37's VM type cold-boots on every start, and roll never uses agent37's
    auto-sleep, whose memory restore resumes processes.
  - So "sleep" is a stop. It costs the same as before (disk only) but wakes slower (a boot, not a
    resume), which T_keep's measured start includes.
  - Stop only if the jobs expected over the next day, times what a warm job saves against a cold
    one, exceed a day of the stopped rate. Otherwise delete.
- **Cap.** A runner is deleted, not stopped, once it reaches **12 hours of age or 500 jobs**
  (open question 5), whichever comes first. A new one starts from nothing.
  - A compromise of the machine (its agent, layers, image store or kernel state) therefore lasts
    at most that long.
  - Until P4, warm state is lost at each replacement, so the cap costs one cold build per
    replacement.
  - A start after a stop is the same runner's life. Its disk is kept, so the cap counts across
    stops.
- **Customer machines.** Roll never starts or stops them, and applies no cap: the owner's machine
  is the owner's to recycle. The docs recommend an ephemeral VM per day.

**Where reuse is worse.** A key that runs twice a day pays a boot plus T_keep each time, and the
rule deletes it instead of keeping its disk. Long checks at low utilisation pay the whole VM while
it's half-empty. Against agent37's default type per check, the VM type's 2.5× compute is never
won back for checks of a minute or more (below). The usage page shows each runner's running,
idle-kept and stopped time.

### The cost model (provider cost, then price at +20%)

Rates in the repo:

- **Fargate**, on-demand Linux/ARM64, us-east-1 (`code-preview/src/sandbox.rs`): $0.03238 a
  vCPU-hour and $0.00356 a GB-hour. Billed per second from the start of the image pull, with a
  **1-minute minimum** ([AWS Fargate pricing](https://aws.amazon.com/fargate/pricing/)).
- **agent37** default instances (`ResourceRates::AGENT37`): per 730-hour month, $0.80 a vCPU,
  $0.70 a GB of memory and $0.09 a GB of disk, **metered by the minute**; stopped, the disk alone.
- **agent37's VM type** is **2.5× for compute**, with disk unchanged
  ([their docs](https://www.agent37.com/docs/agents-api/vm-instances)).

Assumptions, stated:

- A check of 1 vCPU and 2 GB (Fargate's smallest memory for 1 vCPU).
- A hosted runner of 4 vCPU, 8 GB and 16 GB disk on the VM type, whose busy share is u. A 1-vCPU
  job then uses a quarter of it.
- **The per-check alternatives' start overhead S is counted as zero.** That favours them, so the
  runner's break-even points below are the most it could need. Roll hasn't measured S on either
  platform (P0 does).
- A per-check agent37 sandbox is 1 vCPU, 2 GB and 8 GB disk, billed in whole minutes of run.

The rates per hour:

- **Fargate**, 1 vCPU + 2 GB: $0.03238 + 2 × $0.00356 = **$0.03950**, which is $0.000010972 a
  second.
- **agent37 default**, 1/2/8: (0.80 + 2 × 0.70 + 8 × 0.09) / 730 = **$0.004000**, which is
  $0.0000667 a minute.
- **agent37 VM runner**, 4/8/16: ((4 × 0.80 + 8 × 0.70) × 2.5 + 16 × 0.09) / 730 = (22.00 + 1.44)
  / 730 = **$0.032110**. A quarter of that is $0.0000022299 per job-second at full use, so a job
  of R seconds costs R / u × $0.0000022299.

| Provider cost per check (price = × 1.2) | R = 20 s | R = 120 s | R = 600 s |
|---|---|---|---|
| **Fargate task per check** (≥ 60 s) | $0.000658 | $0.001317 | $0.006583 |
| **agent37 default sandbox per check** (whole minutes) | $0.0000667 | $0.000133 | $0.000667 |
| VM-type runner, u = 0.25 | $0.000178 | $0.001070 | $0.005352 |
| VM-type runner, u = 0.5 | $0.0000892 | $0.000535 | $0.002676 |
| VM-type runner, u = 0.8 | $0.0000557 | $0.000335 | $0.001673 |
| **runner cheaper than Fargate above** | u ≈ 0.07 | u ≈ 0.20 | u ≈ 0.20 |
| **runner cheaper than agent37 default above** | u ≈ 0.67 | never (u would be 2.0) | never (2.0) |

The break-even arithmetic:

- **Against Fargate**: u* = R × 0.0000022299 / (max(60, R) × 0.000010972). That is 0.068 at
  R = 20, and 0.203 from R = 60 on.
- **Against agent37 default**: u* = R × 0.0000022299 / (⌈R/60⌉ × 0.0000667). That is 0.67 at
  R = 20 and 1.00 at R = 30, so a VM-type runner is never cheaper for a check of 30 s or longer.
  From R = 60 on, u* = 2.0: the VM type's 2.5× compute against the default type's, less the
  rounding.

**Warmth** shortens R itself: 7.3 s to 2.3 s for the `npm install` check ([ci.md](ci.md)).

- With warm runs 3.2× shorter and per-check sandboxes cold, a VM-type runner beats default
  sandboxes for 2-minute cold checks above u ≈ 0.63.
- But warmth isn't the runner's alone. A per-check sandbox or task can fetch its key's layers
  ("warm without reuse", below), so this is no argument for hosted runners by itself.

**Customer machines** are not metered: the owner pays their own hardware, and roll's cost is the
link and the API.

**Metering, if hosted runners are built.** Like a sandbox: each look charges running and stopped
time at that look's rates, cost plus markup (`pricing::Rate::over`), in a `ci_runner_usage`
table. Each job's share is shown on its check, and the idle remainder on the runner.

## 5. What changes in the code

| Piece | Where | Change |
|---|---|---|
| the agent | `crates/ci-runner` (new); `roll ci runner up` in `roll-cli` | the link, leases and attempts, the local `Pool` over `DockerBackend` (P1–P2), output framing; later job-init and U0 (P3) |
| wire types | `crates/agent-proto` (a `ci` module) | the frames above, fixtures regenerated as agents' are |
| relay side | `crates/code-control/src/ci_runners/` (new) | registration and tokens, `/v1/code/ci/connect`, leases and attempts in `code-sql`, per-attempt grants (`scope = ci-job`), repo settings enabling runners, and for hosted runners the reconciler, caps and metering |
| where a pass ran | `code-control` CI decisions | `runner {class, id}` stored with every pass; reuse and tested-tree lookups filtered by it; a disable or revoke deletes that runner's passes |
| routing | `CheckRunner` | a check of a repo that enabled a runner goes to it (no untrusted tree, ever); everything else as today |
| overlay attributes | `pool/layers.rs`, `pool/docker.rs` | promotion refuses an upper holding `user.overlay.overlay.*` or `trusted.overlay.overlay.*`; every copy, flatten, upload and unpack drops overlay attributes (also for today's pool on rootless Docker) |
| shared layers | `pool` (P4, hosted only) | generations' layers as immutable objects, fetched with the attempt's grant; never from or to customers' runners |
| docs | `ci.md` ("On the fleet", the shared per-user limits), this page, `test-coverage.md`, `http-api.md` | as each phase lands |

On the runner, the pool runs as it does on a roll node, against the machine's Docker. Roll's side
sees a runner through a thin remote `CheckRunner`: it sends the check, the tree or the delta, and
reads back `Ran`. The pool's promotion runs on the runner over trees and fixups roll computed
from the store, so its layers can be trusted only as far as the runner can. That is why they never
leave it.

### Phases

Each phase lands on its own, is useful on its own, and gets an independent security review given
the code, not this document's conclusions.

**P0: the probe and the starts** (a script and a report, no product code). On an agent37 VM
instance, an agent37 default instance (as a single-check sandbox), a Fargate task of the check
template, an Ubuntu 24.04 host with rootless Docker, and Docker here, it records:

- the pool's overlay probe through Docker;
- the attribute checks: a job's `user.overlay.*` set through the merged view comes out escaped
  in the upper, roll's copy drops them, and an escaped upper is refused;
- for P3 later: nested namespaces with a fresh `/proc`, a uid map written by the owner, a
  writable cgroup v2 subtree, and global sysctls refused to U0's root;
- **the start times** of an agent37 VM (create, start after stop), an agent37 default instance,
  and a Fargate task, 20 each.

*Review*: none; the report decides P2 and open question 1.

**P1: customers' own machines.** The agent, the link, leases and attempts, per-attempt grants,
registration and repo settings, routing, and passes carrying their runner, with reuse filtered and
voided as above. Each job is a container of the machine's own Docker through today's pool, warm
on its own blessed states. No untrusted trees, no secrets but its key's one environment, no layer
leaves it.

*Review asks*:
- Can anything of another owner's reach a runner (a job, a tree, a secret, a name in an error)?
- Can a change move its own checks onto a machine (the setting must not be `roll.toml`'s)?
- Can an agent token register or enable a runner?
- Does revoking end its link and grants at once, and void its passes?
- Can a pass from a customer's runner stand for any run outside that runner, through reuse or the
  tested-tree rule?
- Can a lost lease, a replayed `start` or a late `ended` count a result twice?
- Can a job reach the agent's token, link, or the Docker socket?

**P2: hosted runners, only if open question 1 says so.** Through agent37's VM type, a container
per job in it. A runner per (owner, repo, trust class, secrets environment), with the caps,
T_keep, stop-or-delete, and metering above. Never on roll's nodes or Fargate.

What P2 gives up against one Firecracker microVM per check on Fargate, said plainly:

- Jobs of one key share a kernel, a Docker daemon and the agent, so the boundary between them is
  a container, not a hypervisor.
- A compromise lasts until the runner's cap, not one check.
- Per-user kernel limits are shared across the key's jobs.

What it gains: no per-check start, warm builds, and per-check cost when busy enough.

*Review asks*:
- Is the runner's key enforced everywhere: one owner, repo, trust class and environment, and
  never an untrusted tree?
- Are the age and job caps enforced, with deletion and not a stop?
- Is no process resumed after a stop (agent37's auto-sleep off, a cold boot verified)?
- Can the reconciler ever create a runner on a roll node or Fargate?

**P3: the agent's own namespaces** (optional, after P1–P2, only if a job's container start is
shown to matter). Job-init, U0, owners per job, per-job ucount limits and cgroups, `userxattr`
rules. Same keys and caps.

*Review asks*: every item of the checklist below, each tested.

**P4: shared layers** (hosted only). Layers in object storage, written only by the owner node's
promotion, fetched with the attempt's grant, new ids per upload. They're never read from or
written by customers' runners, and never given to a single-check sandbox of an untrusted tree.

**Separately: warm without reuse.** A Fargate task's `fetch` (or a single-check agent37 sandbox)
downloads its key's layers and the delta instead of the whole tree. That makes per-check sandboxes
build-warm without a long-lived machine. It needs no runner and may matter more for hosted cost
than any runner does.

### P1 as built

What P1 does differently from the text above, and why:

- **The transport.** The link (`GET /v1/code/ci/connect`) is the WebSocket above, but it carries
  only `hello`, `welcome`, offers, `room` and pings. A job's own frames are HTTP calls under
  `/v1/code/ci/jobs/{job}/{attempt}/` (`claim`, whose answer is `start`; `renew`; `output?seq=`;
  `ended`; and `tree` with the grant). On a cluster the run's log, its masker and the run waiting
  on the runner live on the repo's owner, while a runner's link lands on any node: routed calls
  (`cluster::classify`, `Target::CiJob`) reach that owner with no forwarding of their own. The
  frames, the fencing and the order are the ones above; the wire types are `agent_proto::ci`.
- **Attempts.** A claim takes the next attempt in one write. A claimed attempt that doesn't
  start (its runner may not receive the check's environment after all) goes back to waiting for
  the next one. A lease lost after a start ends the run as roll's failure, and ci-decisions'
  retry is a new run with a new job: one run's log never holds two attempts' output.
- **The grant** is a column of the job's row (the sha256 of its `rlg_…`), not a row of
  `agent_grants`: it is the attempt's, set when the attempt starts and cleared in the same write
  that ends, loses, cancels or revokes it, so nothing can outlive it.
- **Passes** a runner's run keeps go in a table of their own (`ci_runner_results`, keyed with the
  runner), not a column of `ci_results`: that table's primary key has no room for a runner
  without a rebuild, and a pass of roll's and one of a runner's on the same inputs must both
  stand. The default branch's last pass (`ci_history.main_runner`) carries its runner too.
- **A runner's key, on an owner's own machine**, is the owner's choice: one runner may serve
  several of the owner's repos, and each repo's managers list the secrets environments it may
  receive there (none by default). The one-key-per-runner rule stays the hosted runners' (P2),
  where roll, not the owner, decides what shares a machine. The design's "Secrets: only for its
  key's environment" becomes "only the environments the repo's managers let it receive", checked
  at every attempt's start.
- **Warm state is not in P1.** Each job runs over a fresh copy of its tree. The pool (`pool/`)
  reads the store directly wherever it makes a layer: the base tree (`Pool::base`), the delta
  (`layers::delta`), the `.gitignore` reads and the fixup (`layers::fixup`), the revert walk
  (`Pool::reverted_since`), all through `layers::Src`, which holds `&code_store::Store`. Running
  it on a runner needs roll to compute those and send them with the attempt's grant ("The tree,
  layers and the grant" above): the next step. The runner's Docker keeps pulled images.
- **The probe result** isn't in `hello`: with no warm state there's no overlay to probe.
- **Secrets travel sealed**, as the design's agents model has it: the runner's process makes an
  X25519 key pair in memory when it starts and sends the public half with each claim; `start`
  carries the values sealed to the key in the claim it answers (`agent_proto::seal`, bound to the
  job and attempt), never in the clear, so two processes with one token each open only their own.
- **The tree** is fetched at most twice per attempt (a compare-and-swap on the job's row, after
  a read-only check of the grant: nothing is spent for a grant that doesn't open it), packed to a
  file with the work tree leased only while it's packed (2 packs per node, the permit held by the
  pack itself), streamed from that file, with at most 4 answers per node and 2 per owner held at
  once, each ended after 10 minutes: at most 8 GiB of packed trees per node, 4 GiB per owner.
- **Which runners a job may go to** is a relation (`ci_runner_job_runners`), written with the job
  in a write that checks the repo is still its owner's and each runner still enabled; a disable
  or revoke removes the runner from waiting jobs in its own write, and a job left with none ends.
- **A runner's default-branch passes** live in `ci_runner_main`, never in `ci_history`, which a
  node of an older release reads as roll's own: a cluster upgrades node by node with runners on.
- **What a runner can make roll do** is bounded per runner and node: one link (a newer replaces
  it, and the older process stops), links opened at most every 2 s, 120 frames a minute,
  presence written every 15 s at most, 20 job calls a second and 4 MiB of output a second (429),
  one indexed query of its own waiting jobs per look.
- **Hardening** is one definition: `ci_runner::docker::Hardening` (code-preview re-exports it), so
  a runner's job container and a roll node's check container get the same flags.

### Checklist for each implementation review (P3, and P1–P2 where it applies)

These were reported fine as designed by the review, but are to be verified in code, not on paper:

- **A job's own `/proc`**: in the review's run, `core_pattern` and `sysrq-trigger` weren't
  writable from the job and `/proc/kcore` wasn't readable. Re-test on each platform, and from U0's
  root, not only the job's.
- **No channel between jobs** under one outside uid but the pid namespace: no pidfd, no
  `SCM_RIGHTS`, no shared socket or fd path between jobs, or between a job and the agent beyond
  its two pipes (P3) or its log stream (P1–P2).
- **job-init** is non-dumpable and holds nothing of the agent's past `execve`.
- **seccomp** blocks new user namespaces from inside a job: `unshare` and `clone` with
  `CLONE_NEWUSER`, and `clone3` returning `ENOSYS` (its flags can't be inspected).
- **The job's network**: `pasta` with `--no-map-gw`. Checked here: pasta's own help says that by
  default it maps the gateway address to the host ("`--map-host-loopback` … default: gateway
  address"), which would contradict "no route to the agent". Link-local and the sandbox's metadata
  addresses blocked.
- **Limits**:
  - per-job disk (the writable layer's size);
  - the agent in its own cgroup with reserved memory and pids;
  - jobs' `pids.max` and memory summing below the runner's;
  - `RLIMIT_CORE=0`;
  - per-job ucount limits set in U0, summing below the runner's.
- **Attempt fencing** in one `db.write`; grants scoped to a single attempt and refused after it.
- **Overlay attributes**: the job's come out escaped; every copy drops them; promotion refuses an
  escaped upper.
- **The agent's namespace** maps no uid 0 of the machine; global sysctls and `sysrq-trigger`
  refuse its root.

### Measured for this revision

On ai-server, 2026-12-06 03:28–03:33 CET, load 35–42, kernel 6.12.94. Throwaway `python:3.13-alpine`
containers (util-linux, GNU coreutils, attr, passt added inside), with seccomp, AppArmor and
`systempaths` unconfined, plus an anonymous ext4 volume. All were removed afterwards. Opening
`/proc` files for writing was tested with `exec 3>>` (opened, never written).

| Item | Result |
|---|---|
| uid 0, Docker's default capabilities | `core_pattern` and `sysrq-trigger` open for writing; `kcore` refused |
| uid 0 with no capabilities | the same: guarded by uid |
| uid 1000, no capabilities | all refused |
| uid 1000 holding only `SETUID`+`SETGID`, then `setuid(0)` | `core_pattern` and `sysrq-trigger` open for writing |
| root of a user namespace made by uid 1000 | all refused |
| a job sets `user.overlay.{opaque,redirect,metacopy,whiteout,whiteouts}` through a `userxattr` merged view | all succeed; stored escaped (`user.overlay.overlay.*`) |
| the escaped upper as a lower | inert |
| GNU `cp -a` of the merged view | writes them unescaped |
| the unescaped copy over a lower | `opaque=y` hid the lower's file; `redirect` → `EPERM`; `metacopy` → `EIO`; xattr whiteouts not honoured |
| busybox `cp -a` (today's flatten) | keeps no extended attributes |
| root of a user namespace (made by uid 100000), `mknod c 0 0` on ext4 | allowed |
| two job namespaces, same owner | A: 128 inotify instances; B: 0 (`EMFILE`) |
| another owner, same mapped range | C: 128 |
| U0 limit 10; jobs owned by 1001 and 1002 | 10 each; a second 1001-owned job: 0; jobs raising their own limit to 1000: no effect |
| writing a job namespace's uid map | refused (`EPERM`) to root with Docker's capabilities (no `SYS_ADMIN`); allowed to the namespace's owner with `SETUID`/`SETGID` |

## 6. What stays out

- **Untrusted trees on any runner**: a customer's included.
- **Runners on roll's own nodes and on Fargate.**
- **gVisor (agent37's default type) as a runner.** It is at most one check per instance.
- **Resuming processes** after a stop, and agent37's auto-sleep.
- **Docker inside a check** (`docker build`, compose, testcontainers), service containers next to
  a check, GPU, Windows and macOS runners.
- **Sharing anything across owners, repos, trust classes or secrets environments.**
- **A VM per job by default.** That is Fargate's model, kept for checks that don't use a runner.
- **Fixing today's pool**, beyond the attribute rules above. Two notes for [ci.md](ci.md),
  outside this design:
  - On rootful Docker every check container's root is the host's uid 0, so per-user kernel limits
    are shared by all checks and the host's own root processes (the mechanism measured in item 3,
    not tested on Docker itself).
  - On rootless Docker the overlay volumes use `userxattr`, which the attribute rules cover.
- The open items [ci.md](ci.md) lists for the pool (the host gateway, images already present,
  pulls to any registry) carry over to a runner's Docker, scoped to its one key. P1's review
  checks them there.
