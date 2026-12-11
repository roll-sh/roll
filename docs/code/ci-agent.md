# roll CI: the runner agent (design)

Status: **phase P1 is built** ([ci-runners.md](ci-runners.md): what it does, how to run it, and
what it exposes a machine to; "P1 as built" below says where it differs from this page). The rest
is design.

This is the third revision. Revision 2 followed an independent security review that ran its own
experiments against the first; every claim taken from that review was checked again, and the
places where the result differs are said where they come up. **Revision 3 (2026-12-07) replaces
the hosted plan.** Revision 2 planned hosted runners on agent37's VM type, or one agent37 default
sandbox per check, because agent37 and AWS Fargate were the only places roll could rent compute.
roll now runs its own machines service and sells machines at list price
([billing.md](../billing.md), "Machine prices"; [agents.md](agents.md), "Sandboxes"). Hosted
checks run there: [section 7](#7-hosted-checks-on-rolls-machines-revision-3). Revision 2's hosted
plan is kept where it was, marked superseded, for its reasoning. Everything about customers' own
machines, the job protocol and the isolation inside a runner still holds.

## In two minutes

Today every check is a container of its own, made for the run and removed after it, on roll's own
nodes. On the fleet, every check is a Fargate task of its own: a task start, at least a minute of
billing, and a cold tree, because the pool's blessed state doesn't exist there.

A **runner** is a machine that runs `roll ci runner up` (P1, built): a small roll process that
pulls jobs from roll over one outbound link and runs each one as a hardened container of the
machine's own Docker, several at once, with no sandbox start per job. Today the machine is the
customer's own. Revision 3 adds hosted runners on roll's machines:

- **A hosted runner is a `vm`-tier roll machine running the same P1 runner**, one runner per
  (owner, repo, trust class, secrets environment). The `shared` tier is gVisor. It can be at most
  one check's sandbox, never a runner (section 1, "gVisor is not a boundary").
- **It sleeps between jobs and an offer wakes it.** While asleep it pays for its disk alone
  ($0.09 a GB-month). machines' sleep is a memory checkpoint that the repo says wakes "in about
  200 ms". That is a claim nobody here has measured. Its warm state (the pool's blessed layers and
  Docker's pulled images) stays on its disk across sleeps.
- **Several jobs share one awake runner** (its slots). A key whose checks queue gets more runners,
  up to CI's share of its plan's limits.
- **Not a machine per check.** Each check would cost a create, and the pro plan allows 500 creates
  a day. Each would start cold. On `shared` there would be nothing outside the job's own sandbox
  to report its exit, unless machines reports it, which nothing in the repo shows.
- **A fork's check never uses a runner.** It stays on today's path (a container or task per
  check) until H0 shows whether a single-use machine per fork check works.

**On cost**, at list prices, with the arithmetic in [7.4](#74-cost-at-rolls-list-prices):

- A 2 vCPU / 4 GB job on a `vm` runner costs **$0.000258 a minute** of compute when the runner is
  fully busy. A job of R seconds at the runner's utilisation u costs R × $0.0000042922 / u, plus
  the runner's disk ($2.88 a month at 32 GB, asleep or awake).
- That is cheaper than a Fargate task per check above u ≈ 0.07 for 20-second checks and u ≈ 0.20
  for checks of a minute or more.
- Against vendors' published per-minute prices at the same 2 vCPU and memory, it is cheaper above
  these utilisations:
  - GitHub-hosted and Depot: u ≈ 0.08
  - Blacksmith: u ≈ 0.11
  - boat CI `small`: u ≈ 0.15
  - Ubicloud standard: u ≈ 0.37 (premium: u ≈ 0.23)
- Instabox bills machines at almost the same compute rate (roll's `vm` is 9% lower), so the two
  are level before Instabox's disk and its per-start charges.
- It is **never** cheaper than a `shared` machine per check at the same run time, because the
  `vm` compute rate is 2.26× `shared`'s whole rate. A runner wins on cost only through what reuse
  removes: a create, a cold start and a cold build. With warm runs 3.2× shorter (the npm check in
  [ci.md](ci.md), "Measured"), it is cheaper above u ≈ 0.71.
- **None of this is measured on roll's machines**: not wake, create, Docker inside a `vm` machine,
  or CPU speed against the vendors. Measuring it needs a machines key (H0).

**Recommendation.** Build in this order:

1. **H0: measure.** A script and a report, run with a machines key from the owner.
2. **H1–H2: one hosted runner per key that sleeps and wakes.** It is billed to the owner's account
   at list price through billing's machines feed, with no markup.
3. **H3: warm state on runners.** This covers owners' own runners too.
4. **H4: pools scaled by queue depth**, with jobs packed by size.
5. **H5: each run's share of its runner**, shown on the run and in usage.

Hosted runners then replace the Fargate task per check for trusted checks.

The rules that hold wherever a runner runs:

- **A runner serves one owner, one repo, one trust class and one secrets environment.** P1 as
  built lets an owner's own machine serve several of the owner's repos, by the owner's choice.
  A runner never holds a fork's unapproved code, never runs on nodes roll owns, and has its age
  and job count capped.
  - *Revision 3:* a hosted runner may be resumed from machines' sleep. It sleeps only while it
    holds no attempt and after it has dropped every value and its key pair. Its caps count
    across sleeps ([7.2](#72-sleep-wake-and-what-a-checkpoint-holds)).
  - *Revision 2 said:* "after a stop it boots fresh, and no process is ever resumed".
- **The agent is the only reporter.** It talks to roll over one outbound link that no job can
  reach. Exit codes, timeouts and out-of-memory kills come from the container runtime or the
  kernel, never from anything a job wrote.
- **A pass carries where it ran.** A pass from a customer's runner stands only for runs on that
  same runner. Disabling the runner voids its passes. A customer's runner never uploads layers.
- **No weaker fallback.** If a platform can't give a job the isolation described here, its checks
  run as today: one container or task per check.

An agent that starts each job in Linux namespaces itself (about 10 ms instead of a container's few
hundred) is kept as a later, optional mode. Its requirements are written out below. The review
found three of them.

## Open questions for the owner (with the defaults work proceeds on)

1. **Do hosted runners replace Fargate for trusted checks?** Default: **yes, once H2 has landed
   and been measured**, for accounts whose plan has the `vm` tier (pro and up). A repo's managers
   can turn it off for their repo. The free plan has no `vm` tier ("VM memory awake" 0), so free
   accounts' checks stay on today's path.
2. **Where do a fork's checks run?** Default: **on today's path** (roll's node or a Fargate task,
   cold, no secrets) until H0 answers two things. Can a `shared` machine run one check with its
   exit reported by machines and not by the job's sandbox? Or does it have to be a single-use
   `vm` machine (a create and VM rates per check)?
3. **Who pays for a hosted runner, and how?** Default: **the repo owner's billing account pays
   for the machine**, through billing's machines feed, as for a sandbox: awake time at the `vm`
   rate and asleep time at the disk rate, list price, no markup. Each run shows its share and is
   not charged a second time. The alternative is to charge each job its share and have roll
   absorb idle time. That is more predictable per check, but it needs a new money path and is
   off list price.
4. **A run that roll couldn't do, on a hosted runner.** Its machine time is in the feed, and
   billing has no credits. Default: **accept it and show it** on the run (`roll_cost_nanos`)
   until billing can credit. This is an exception to [ci-runs.md](ci-runs.md#metering)'s "a run
   roll couldn't do isn't charged".
5. **CI's share of the plan's limits.** Default: **hosted runners may hold at most half of the
   account's "awake" and "VM memory awake" quotas**, so they never starve its sandboxes. Past
   that, jobs wait for room.
6. **One secrets environment per runner?** Default: **yes** (revision 2's reasoning: every value
   a job sees passes through the agent's memory).
7. **Runner age and job caps.** Default: **12 hours since create, or 500 jobs**, whichever comes
   first. Sleeps count toward the 12 hours. Then the runner is deleted and a new one is created
   cold, until shared layers (H6) let it start warm. Each replacement costs one create and one
   cold build.
8. **How often runners sleep.** Default: **10 s after a runner's last job** (T_keep). A busy
   account may then do thousands of sleeps and wakes a day. Is that acceptable to the machines
   service, and do wakes count toward any quota? Billing names only creates.
9. **A machines key for H0.** It is needed from the owner: a tenant key (`mk_…`) for a test
   account on pro or above. None is configured on ai-server. It goes in a 0600 file, is never
   printed, and the account is deleted afterwards.
10. **Can a customer's own runner land a change?** Answered by P1: yes, for repos where a manager
    enabled it.

Superseded from revision 2: "hosted runners at all? not yet", "hosted runners on agent37's VM
type", and "keep-warm time billed like a sandbox's running time" (now a sleep at disk cost).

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

**roll's machines: the hosted runner (revision 3).** A `vm`-tier machine is a microVM with its own
kernel, where "Docker runs natively" ([agents.md](agents.md), "Sandboxes"). A `shared` machine is
gVisor: as with agent37's default type, it is at most one check's sandbox. [Section 7](#7-hosted-checks-on-rolls-machines-revision-3)
says what is known and what H0 measures.

**agent37 VM instances** (*superseded by roll's machines; revision 2's hosted runner*).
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

*Superseded by [7.2](#72-sleep-wake-and-what-a-checkpoint-holds) and [7.3](#73-scheduling-room-and-the-plans-limits).
Revision 2 wrote this for agent37's VM type, which cold-boots on every start. It is kept for its
reasoning: the ski-rental keep rule and the caps carry over.*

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

*Superseded by [7.4](#74-cost-at-rolls-list-prices), which prices roll's machines at list with no
markup. Revision 2's table compared Fargate and agent37 at cost plus 20%. It is kept because its
conclusion still holds for roll's own tiers: a VM-tier runner's compute does not beat a gVisor
sandbox per check of the same run time, and reuse wins only through what it removes.*

Rates in the repo:

- **Fargate**, on-demand Linux/ARM64, us-east-1 (`code-preview/src/sandbox.rs`): $0.03238 a
  vCPU-hour and $0.00356 a GB-hour. Billed per second from the start of the image pull, with a
  **1-minute minimum** ([AWS Fargate pricing](https://aws.amazon.com/fargate/pricing/)).
- **agent37** default instances (their published rates then; roll has no agent37 backend now): per 730-hour month, $0.80 a vCPU,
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

**P0: the probe and the starts** (*superseded by H0 in [7.7](#77-phases-to-build-it): measured on roll's
machines, not agent37 and Fargate*; a script and a report, no product code). On an agent37 VM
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

**P2: hosted runners, only if open question 1 says so** (*superseded by H1–H5 in [7.7](#77-phases-to-build-it):
roll's `vm` machines, not agent37*). Through agent37's VM type, a container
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

**P4: shared layers** (hosted only; H6 in [7.7](#77-phases-to-build-it)). Layers in object storage, written only by the owner node's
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
- **gVisor (agent37's default type, or roll's `shared` tier) as a runner.** It is at most one check
  per instance.
- **Resuming processes** after a stop, and agent37's auto-sleep. *Revision 3:* a hosted runner on
  roll's machines may be resumed from machines' own sleep, only under the rules of
  [7.2](#72-sleep-wake-and-what-a-checkpoint-holds) (no attempt held, every value and key pair dropped first).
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

## 7. Hosted checks on roll's machines (revision 3)

What the owner asked for, in their words: "our own CI designed for agents", "not like a new
sandbox startup for everything new, it's like reusing", "designed to handle large volume cheaply
and situation when running multiple things in the same sandbox", "the best experience for our
users", "as cheap to handle it at scale as possible".

What the repo says roll's machines are, with nothing measured here:

- **The service.** `ROLL_MACHINES_URL` (default `https://machines.roll.sh`), a tenant key
  `ROLL_MACHINES_API_KEY` (`mk_…`). The client is `code-control/src/agents/sandbox/machines.rs`.
  Prices, the usage feed and the account calls are in `roll-billing/src/machines.rs`
  ([billing.md](../billing.md)).
- **Two tiers** ([agents.md](agents.md), "Sandboxes", Tiers):
  - `shared` is "gVisor, a shared kernel".
  - `vm` is "a microVM with its own kernel, so Docker runs natively".
  - The repo doesn't name the `vm` tier's hypervisor.
- **Sleep** is "a memory checkpoint that wakes in about 200 ms" (`POST …/sleep`), billed as
  "disk-only, like a stop". A start wakes it.
- **Egress.** The service "always blocks private, metadata and other machines' addresses",
  whatever the create says.
- **Env** is write-only: the service never returns it.
- **Machine states** are `creating`, `running`, `sleeping`, `stopped`, `unreachable`, `failed` and
  `deleting` (`machines::state_of`). A machine with `desired` and `state` apart is on its way.
- **Plan limits** are quotas billing pushes to machines ([billing.md](../billing.md), "Plans"):
  awake machines, machines, creates a minute and a day, the largest `shared` and `vm` sizes, the
  largest disk, and VM memory awake. A refusal is a 429, a 403 or a 402 naming the limit.
- **Prices**, per 730-hour month and billed per millisecond:

  | Tier | vCPU | Memory, per GB | Disk, per GB |
  |---|---|---|---|
  | `shared` | $0.44 | $0.85 | $0.09 |
  | `vm` | $1.24 | $2.20 | $0.09 |

  Asleep or stopped, a machine pays for its disk alone. A size premium applies above 32 GB of
  memory. A VM of 64 GB or more pays at least 10 minutes per start.

Not in the repo, and so not known here:

- the cold create time;
- the measured wake time;
- whether a wake counts against any quota (billing names only creates);
- whether the `shared` tier can run Docker;
- whether the service reports a machine's process exit status;
- whether the `vm` tier delegates cgroups and passes the pool's overlay probe.

No machines key is configured on ai-server (`ROLL_MACHINES_API_KEY` is unset), so none of this
could be measured for this revision. H0 measures it with a key from the owner (open question 9).

### 7.1 What a hosted check runs in

Three ways were compared. Isolation is the same "between tenants" in all three, because one
machine never holds two owners' work. They differ inside one owner's work: one job against the
next, and a fork against the repo.

| | (a) a machine per check | (b) a runner per key, asleep between jobs | (c) a pool of (b) per key, scaled by queue depth |
|---|---|---|---|
| What runs where | each check creates a machine, runs once, and is deleted | one `vm` machine per (owner, repo, trust class, secrets environment) runs `roll ci runner up`; each job is a hardened container of its Docker (P1) | as (b), with 1 to N runners per key; jobs are packed by `cpus` and `memory` |
| Tenant from tenant | the machine (gVisor on `shared`, a microVM on `vm`) plus the service's egress rules | a microVM per runner, one owner's key; egress rules as in (a) | as (b) |
| Job from next job | nothing is shared: a new machine per job | a container per job with P1's hardening, over the runner's kernel, Docker and agent; the same key only ([section 1](#inside-a-runner-p1p2-one-container-per-job)) | as (b), per runner |
| A fork's untrusted change | possible on `vm` (a single-use microVM, its own kernel). On `shared` only if something outside the sandbox reports the exit; the repo doesn't show machines doing that | **never** (section 1: untrusted trees never use a runner) | never |
| Who reports the result | on `vm`, an agent in the machine, the same as (b) with one job; on `shared`, the machine's own processes share one gVisor Sentry with the job, so an agent inside is forgeable (revision 2, break 2) | the agent, outside every job's container; exit, OOM and timeout from Docker's state | as (b) |
| Warm state | none: every check is cold, unless it fetches layers (H6) | the runner's own disk: the pool's blessed layers and Docker's pulled images, kept asleep | each runner's own; N copies per key until H6 |
| Start a job pays | a create (unknown) plus the image boot plus a cold tree | a container start (248–358 ms measured on ai-server) if awake; a wake (claimed ~200 ms) plus the link's reconnect if asleep | as (b); a create when the pool grows |
| Creates it spends | **one per check** (pro: 10 a minute, 500 a day) | one per key per age cap (12 h by default), so about 2 a day per key | as (b), plus one per runner added |
| Awake machines it holds | one per running check | one per key while it has work, plus T_keep | up to N per key |
| Machine dies mid-job | the attempt's lease lapses, so it is roll's failure, retried (P1's leases and attempts) | the same; the reconciler deletes a `failed` or long-`unreachable` machine and makes another | as (b) |

**Docker on the two tiers.**
- **`vm`.** The repo says Docker "runs natively" there. Whether the runner's hardening flags
  are honoured, and whether the overlay probe passes, is H0's to check.
- **`shared`.** The repo says nothing either way. gVisor's own documentation describes running
  Docker inside gVisor; that was not checked for this revision. It doesn't change the answer: a
  `shared` machine can't be a runner, because gVisor isn't a boundary between processes inside
  one sandbox (section 1).
- So a hosted runner is always `vm`.

**Why (b), growing into (c):**
- **(a)** spends a create per check against a daily quota, and so it can't handle volume. It is
  cold every time, and it reuses nothing, which is what the owner asked to avoid. It is the
  strongest isolation, and every vendor in [7.5](#75-against-other-ci-runners-per-minute) sells
  it.
- **(b)** reuses one machine, its Docker, its images and its warm state for every job of a key,
  runs several at once, and costs disk alone while idle. It is the P1 runner unchanged inside.
- **(c)** is (b) when one runner's slots are not enough.

**What (b) gives up against (a), plainly:**
- Jobs of one key share a kernel, a Docker daemon and an agent.
- A compromise of the runner lasts until its age cap, not one check.
- A sleep keeps it in memory.

**Forks** stay on today's path (open question 2). H0 records whether a single-use `vm` machine per
fork check is worth its create.

**Where warm state lives, and who may write it.** It lives on the runner's disk only:
- the pool's blessed state per `pool::Key`, under the rules of [ci.md](ci.md) ("Promotion",
  "Trust");
- Docker's image store.

Only a passing landed tree's run on that runner promotes, through the pool's fixup, computed by
roll from the store and sent with the attempt's grant (H3). Nothing a runner wrote leaves it until
H6, where only the repo owner's node writes shared layers. A fork's run never sees it, because a
fork never reaches a runner.

**What the plan's limits bound** (pushed by billing; [7.3](#73-scheduling-room-and-the-plans-limits)
turns them into CI's share). The awake column assumes 8 GB runners and that CI may use half of
"VM memory awake" (open question 5).

| Plan | Largest VM | VM memory awake | Awake CI runners (8 GB) | Creates a day | Machines |
|---|---|---|---|---|---|
| free | none | 0 | 0: today's path | 20 | 2 |
| pro | 4 vCPU / 8 GB | 32 GB | 2 | 500 | 100 |
| team | 16 / 64 GB (16 / 32 until a paid invoice) | 512 GB | 32 | 3,000 | 1,000 |
| scale | 16 / 64 GB (16 / 32 until a paid invoice) | 2 TB | 128 | 20,000 | 10,000 |

So pro is tight. CI's 16 GB of VM memory awake is either two 4 / 8 runners, each holding one
2 vCPU / 4 GB check under 7.3's sizing rule, or four 2 / 4 runners, each holding two checks of
roll.toml's default 1 CPU / 1 GiB. Asleep runners count toward "machines" but not toward "awake" or "VM memory awake".

### 7.2 Sleep, wake, and what a checkpoint holds

Revision 2 refused to resume a runner's processes. agent37 cold-boots its VM type, and its
auto-sleep "resumes processes", so a stop was a fresh boot. machines' sleep is a memory
checkpoint: the agent, `dockerd` and the kernel come back as they were. Revision 3 allows that,
because what the checkpoint holds can be bounded:

- **No attempt is held.** roll puts a runner to sleep only in a `db.write` that finds no live
  attempt leased to it and marks it `sleeping`. A claim from it after that write is refused. The
  call to machines' `sleep` comes after the write.
- **No value is held.** P1 already drops a job's values when the job ends. Before reporting
  itself idle, the runner also drops its X25519 key pair and makes a new one. A checkpoint
  therefore holds no secret and no key that opens a sealed value. A value sealed before the sleep
  can't be opened after it.
- **No job's container is left.** Each job's container is removed when the job ends (P1). The
  pool's layers stay; they are the warm state.
- **What it does hold.** The runner's token (`rlci_…`, in its memory after it re-execs itself
  without the env). A token opens only its own link and its own jobs, and is looked up on every
  call, so revoking it stops a woken runner at once.
- **The age cap counts across sleeps.** A runner is deleted 12 hours after it was created,
  however much of that it slept, or after 500 jobs. So a compromise lasts at most that long,
  asleep or awake.
- **The env never changes.** Its only entry is the runner token. Secrets come per job, sealed. So
  agents.md's "stop a sleeping machine before an env change" never arises for a runner. A rotated
  token means a new runner.

**Wake on offer.** When a trusted job is queued for a key:
1. A runner of the key that is awake and has room gets the offer, as in P1.
2. Else a sleeping runner of the key is marked `waking` (one write), and machines' `start` is
   called. The offer goes to it once its link is up.
3. Else, if CI's share of the quotas allows, a runner is created.
4. A wake whose link isn't up in 30 s is given up. The machine is deleted and the job goes to
   step 3. A job never waits on one wake for long.

The runner side needs one change: after a resume (`CLOCK_BOOTTIME` jumps past `CLOCK_MONOTONIC`),
it reconnects at once instead of waiting for its next ping. Its jittered backoff applies only to
failed connects.

**When it sleeps.** Revision 2's ski-rental rule keeps a machine awake as long as a cold start
would cost. With a ~200 ms wake that comes to almost nothing. So T_keep is **10 s after the last
job ends** (open question 8): long enough for a CI pipeline's next stage to catch it awake. It
stays under review once H0 has measured the wake time and its jitter.

**When it is deleted.** At its cap; when it is `failed` or has been `unreachable` for 2 minutes;
or after **24 hours asleep with no job**. The last keeps unused keys from holding the plan's
"machines" quota and disk forever. A day of disk costs $0.095 at 32 GB, and losing warm state
costs one cold build later.

### 7.3 Scheduling, room and the plan's limits

- **The key and its size.** A runner's key is (owner, repo, trust class = trusted, secrets
  environment). Its size is the smallest `vm` size the plan allows that holds **2 of the key's
  largest check** plus 1 GB for `dockerd` and the agent. If the plan's largest VM holds fewer,
  it holds 1. Slots are packed by `cpus` and `memory` as `Pool::reserve` packs them.
- **Default disk: 32 GB.** That is 2 × `ROLL_CODE_RUNNER_DISK_MB`'s 20 GB default for warm state,
  minus room for images. It is held under the plan's largest disk.
- **Scale up** (H4) when a key has had a job waiting for longer than one wake (1 s, until H0
  measures it), every runner of the key is full, and CI's share of the account's quotas has room.
  Default at most 4 runners per key.
- **Scale down** is sleep, runner by runner (T_keep), and deletion (7.2). Nothing else.
- **CI's share** is half of the account's "awake" and "VM memory awake" quotas (open question 5),
  counted by roll from its own runner rows before a wake or create. machines' 429 `limit_reached`
  stays the final word. A job that finds no room waits, as on a roll node, and its wait is never
  charged.
- **Creates** are spent on: a key's first runner, a cap replacement, a scale-up, and a
  replacement after a failure. With 12-hour caps, a busy key spends about 2 a day; pro's 500 a
  day covers about 200 busy keys after its sandboxes. A 429 `rate_limited` delays the create by
  its `Retry-After`.
- **Where the reconciler runs.** On the repo owner's node, under `Code::while_owner`, following
  the sandboxes' reconciler (`agents/sandbox/reconcile.rs`): a desired state, creates that are
  idempotent and found again by the tag `metadata.roll_ci_runner`, and a sweep for strays. A
  hosted runner is never created on roll's nodes or Fargate.
- **Before every create**, `check_spend` and `ensure_account` run for the owner's account, as for
  a sandbox ([billing.md](../billing.md), "roll code's sandboxes on machines").

### 7.4 Cost at roll's list prices

Assumptions, stated:

- **The check.** 2 vCPU and 4 GB, to match the vendors' smallest Linux sizes. roll.toml's
  default is 1 CPU and 1 GiB.
- **The runner.** A `vm` machine with 32 GB of disk, holding two such checks. Below 32 GB of
  memory, `vm` prices are linear in vCPU and memory, so a slot's rate doesn't depend on the
  runner's size. The 1 GB kept for `dockerd` and the agent (7.3) counts as idle, inside 1 − u.
  The disk is counted apart.
- **Utilisation.** u is the share of the runner's **awake** compute time that jobs use. Asleep,
  it pays for disk only. `dockerd`'s and the agent's overhead is inside 1 − u.
- **Per-check machine options.** Their create and boot time C is counted as **zero**. That
  favours them, so the runner's break-even points below are the most it could need. C is
  unknown until H0.
- **Fargate.** 2 vCPU and 4 GB, Linux/ARM64 us-east-1 (the rates in
  `code-preview/src/sandbox.rs`). It is billed per second with a one-minute minimum, at cost; the
  run's price adds 20% ([ci-runs.md](ci-runs.md#metering)).
- **Wake.** Taken as free. It is ~200 ms of awake time, and that figure is a claim nobody has
  measured.

The rates:

- **Runner slot, 2 vCPU / 4 GB of a `vm` machine.** (2 × $1.24 + 4 × $2.20) / 730 h = $11.28 /
  2,628,000 s = **$0.0000042922 a second** ($0.00025753 a minute).
- **`shared` machine per check, 2 / 4 / 8 GB disk.** $5.00 a month = **$0.0000019026 a second**
  ($0.00011416 a minute). The disk is included while it runs.
- **`vm` machine per check, 2 / 4 / 8 GB disk.** $12.00 a month = **$0.0000045662 a second**
  ($0.00027397 a minute).
- **Fargate, 2 vCPU / 4 GB.** (2 × $0.03238 + 4 × $0.00356) an hour = $0.07900 an hour =
  **$0.000021944 a second**, with at least 60 s billed.
- **A sleeping runner's disk.** 32 GB × $0.09 = **$2.88 a month**, which is $0.003945 an hour or
  $0.095 a day. At 16 GB it is $1.44 a month.

Cost per check, at list price (roll's price is its list price: no markup):

| Per check, 2 vCPU / 4 GB | R = 20 s | R = 120 s | R = 600 s |
|---|---|---|---|
| (a) `shared` machine per check (+ C, unknown) | $0.0000381 | $0.000228 | $0.001142 |
| (a) `vm` machine per check (+ C, unknown) | $0.0000913 | $0.000548 | $0.002740 |
| Fargate task per check (cost; ≥ 60 s) | $0.001317 | $0.002633 | $0.013167 |
| (b) `vm` runner, u = 1 | $0.0000858 | $0.000515 | $0.002575 |
| (b) `vm` runner, u = 0.8 | $0.000107 | $0.000644 | $0.003219 |
| (b) `vm` runner, u = 0.5 | $0.000172 | $0.001030 | $0.005151 |
| (b) `vm` runner, u = 0.25 | $0.000343 | $0.002060 | $0.010301 |
| **runner cheaper than Fargate above** | u ≈ 0.065 | u ≈ 0.20 | u ≈ 0.20 |
| **runner cheaper than a `vm` machine per check above** | u ≈ 0.94 | u ≈ 0.94 | u ≈ 0.94 |
| **runner cheaper than a `shared` machine per check above** | never (u would be 2.26) | never | never |

Each runner row is R × $0.0000042922 / u. A runner also pays its disk, $2.88 a month, whatever
it runs.

The break-even arithmetic:

- **Against Fargate.** u* = R × 0.0000042922 / (max(60, R) × 0.000021944). That is 0.065 at
  R = 20 and 0.196 from R = 60 on.
- **Against a `vm` machine per check.** u* = 0.0000042922 / 0.0000045662 = 0.94 when C = 0.
  With C, u* = R × 0.0000042922 / ((R + C) × 0.0000045662). For example, C = 5 s at R = 20
  gives 0.75.
- **Against a `shared` machine per check.** u* = 0.0000042922 / 0.0000019026 = 2.26 when C = 0
  and both run for the same R. The `vm` compute rate is 2.26× the `shared` tier's whole rate.
  Reuse can't win that back by itself.

**Where the runner does win.** It runs shorter, because it is warm.
- The npm check in [ci.md](ci.md) ("Measured") ran 7.3 s cold and 2.3 s warm: 3.2×.
- With warm runs 3.2× shorter and per-check machines cold, the runner beats a `shared` machine
  per check above u = 2.26 / 3.2 ≈ **0.71**, and a `vm` machine per check above
  0.94 / 3.2 ≈ **0.29**, before any create time.
- Whether a real repo's checks shrink that much is per repo. H3 measures it on roll's own repo.

**Why u stays high with sleep.** Awake idle time is only T_keep after a burst, plus the wake.
For a key whose jobs arrive one at a time on a one-slot runner:
- u ≈ R / (R + 10 s): 0.67 at R = 20, 0.92 at R = 120, 0.98 at R = 600.
- On a two-slot runner holding one job, u halves (0.33, 0.46, 0.49).
- Revision 2's VM-type runner was billed for every idle hour while up. That is what made its
  break-even points unreachable.

What the sizing rule above costs:
- A sparse key pays for its second slot while awake.
- So the slot count follows the key's load: one slot until two jobs of the key have overlapped
  in the last hour (H4).

Not measured, and needed before these numbers are believed (H0): the create time C, the wake time
and its jitter, and how fast a 2 vCPU `vm` slot runs a build against the vendors' 2 vCPU runners
([7.5](#75-against-other-ci-runners-per-minute)).

### 7.5 Against other CI runners, per minute

Each vendor's own published page, fetched 2026-12-07 (the quotes are theirs). roll's rows are the
list prices above. "Second-hand" marks what came from a search result and not from the vendor's
page.

| | 2 vCPU size | Per minute | 6-minute job | What else is on the bill | Isolation, as published |
|---|---|---|---|---|---|
| **roll, `vm` runner slot (b), u = 1** | 2 vCPU / 4 GB | $0.000258 | $0.00155 | the runner's disk ($0.09 a GB-month, asleep too); billed per ms; no start fee; plan from $20 a month, which returns as included usage | a microVM per runner (one owner's key); a container per job inside |
| roll, `vm` runner slot (b), u = 1 | 2 vCPU / 8 GB | $0.000458 | $0.00275 | as above | as above |
| roll, `shared` machine per check (a) | 2 vCPU / 4 GB / 8 GB disk | $0.000114 + C | $0.000685 + C | a create per check against the plan's creates a day | gVisor, one check per machine; no runner |
| roll, `vm` machine per check (a) | 2 vCPU / 4 GB / 8 GB disk | $0.000274 + C | $0.00164 + C | as above | a microVM per check |
| [GitHub-hosted](https://docs.github.com/en/billing/reference/actions-runner-pricing) | "Linux 2-core (x64)", 2 CPU / 8 GB ([specs](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)) | $0.006 | $0.036 | "rounds the minutes and partial minutes each job uses up to the nearest whole minute"; each GitHub plan's included minutes (not on the fetched page) | "each GitHub-hosted runner is a new virtual machine (VM)" (except the 1-CPU runner, "a container on a shared VM") |
| [Blacksmith](https://www.blacksmith.sh/pricing) | `blacksmith-2vcpu-ubuntu-2404`, 2 vCPU / 8 GB / 80 GB ([docs](https://docs.blacksmith.sh/blacksmith-runners/overview)) | $0.004 | $0.024 | "3,000 free min/mo"; Docker layer caching and sticky disks "+$0.50/GB/mo"; granularity not stated on either page | "ephemeral Firecracker microVMs that boot in under 3 seconds" |
| [Depot](https://depot.dev/pricing) | `depot-ubuntu-24.04`, 2 CPUs / 8 GB / 100 GB ([runner types](https://depot.dev/docs/github-actions/runner-types)) | $0.006 | $0.036 | plan $20 a month (2,000 minutes, 25 GB cache) or $200 (20,000, 250 GB); storage "$0.20 / GB / month" over; "tracked by the second … no one-minute minimum", billed in whole minutes monthly ([overview](https://depot.dev/docs/github-actions/overview)) | "ephemeral, single-tenant EC2 instances … never reused" |
| [Ubicloud](https://www.ubicloud.com/docs/about/pricing) | `ubicloud-standard-2`, 2 vCPU / 8 GB | $0.00125 (premium, the default for new users: $0.002) | $0.0075 ($0.012) | "per minute granularity"; "$2.5/month credit"; 30 GB cache per repo free (100 GB with premium), then $0.04 a GB-month | "a clean and ephemeral VM" per job ([security](https://www.ubicloud.com/docs/github-actions-integration/security)); KVM with Cloud Hypervisor (their blog, second-hand) |
| [boat CI](https://docs.boat.dev/ci) | `boat-small`, 2 vCPU / 4 GB | $0.00175 | $0.0105 (their own example) | "bills per second at the CI rate, and its start is free"; "CI needs the $20/month plan or higher" (plan price returns as VM time) | "a full Linux virtual machine with Docker, not in a container"; "a fresh sandbox, deleted when the job ends"; hypervisor not named |
| [Instabox](https://instabox.sh/pricing) | `instabox-small`, 2 vCPU / 4 GiB ([CI docs](https://instabox.sh/docs/use-cases/ci)) | $0.000283 (machine rate: 2 × $0.004 + 4 × $0.00225 an hour, / 60) | $0.0017 + disk | "billed like any machine of their size, by the second, from create to delete"; disk $0.00011 a GiB-hour; "each job's machine counts as a start": pro includes 30 a minute, 200 an hour, 500 a day, then "$0.05" a start if an admin turns overages on ([limits](https://instabox.sh/docs/limits)); plan $20 a month + usage, with $20 of credits | "Each job gets a fresh machine that is deleted when the job ends"; "a Firecracker microVM" ([llms.txt](https://instabox.sh/llms.txt)) |

boat's CI rate is not its sandbox rate. [Its pricing page](https://docs.boat.dev/pricing) lists a
`small` sandbox (2 vCPU / 4 GB / 51 GB) at $0.018 an hour, which is $0.0003 a minute. The CI rate
is 5.8× that, and a `boat new` sandbox started from CI "bills the sandbox price and counts as a
start". So boat's sandbox rate is level with roll's `vm` machine per check ($0.000274 a minute
plus C). Its CI rate includes its runner integration, and its start is free.

Where roll's `vm` runner is cheaper, level or not, at the same vCPU and memory:

| Against | Their 6-minute job | roll's runner is cheaper above | Reading |
|---|---|---|---|
| GitHub-hosted (8 GB) | $0.036 | u ≈ 0.076 ($0.000458 / $0.006) | cheaper at any realistic use |
| Depot (8 GB) | $0.036 | u ≈ 0.076 | cheaper; Depot's plan fee comes on top |
| Blacksmith (8 GB) | $0.024 | u ≈ 0.115 ($0.000458 / $0.004) | cheaper |
| boat CI `small` (4 GB) | $0.0105 | u ≈ 0.147 ($0.000258 / $0.00175) | cheaper |
| Ubicloud premium (8 GB) | $0.012 | u ≈ 0.23 ($0.000458 / $0.002) | cheaper for most keys under sleep's u; not for a two-slot runner holding one job at a time |
| Ubicloud standard (8 GB) | $0.0075 | u ≈ 0.37 ($0.000458 / $0.00125) | **level to more expensive** for sparse keys; cheaper only when slots fill |
| Instabox `small` (4 GiB) | $0.0017 + disk | u ≈ 0.91 ($0.000258 / $0.000283) | **level**: the same kind of compute rate; Instabox per job pays no idle but pays a start (against quota, $0.05 past it) and is cold |

What the table doesn't say:

- **Isolation is not the same product.** Every vendor above gives each job a fresh VM or microVM.
  A roll runner gives each job a container inside a microVM shared with other jobs of the same
  key. That is weaker than all of them between one repo's jobs, and the same between tenants.
  roll's `shared` tier is gVisor, which none of them sells for CI.
- **Speed.** A minute is not worth the same everywhere. No benchmark has compared a roll `vm`
  slot's CPU with theirs. The vendors publish different CPUs:
  - boat names AMD Ryzen 9 9950X and 7 9700X hosts on its pricing page;
  - Depot names "AMD EC2 instances";
  - Blacksmith claims "2x faster hardware".

  A third-party site (cicdbench.com, second-hand from a search result, not checked) reports median
  CI times for some of them. **The benchmark that would settle it:** three pinned workloads, each
  run 10 times from cold on each vendor's 2 vCPU size and on a roll `vm` slot and `shared`
  machine, reporting the median wall time and price × wall time:
  1. `cargo build --release` of a pinned crate with its registry vendored;
  2. `npm ci && npm test` of a pinned repository;
  3. a single-threaded compression run over a fixed file.

  H0 runs roll's side of it. The vendors' side costs a few dollars of their minutes.
- **Warm state.** Each vendor sells it apart (Blacksmith's sticky disks, Depot's cache, Ubicloud's
  cache, boat's and Instabox's snapshots). roll's is the runner's disk.
- **What is unknown about roll's side:** the create time, the wake time and its jitter, and
  whether wakes are rate-limited.

### 7.6 What roll charges for a hosted check

- **List price, no markup.** A hosted runner is a machine in the owner's billing account. Billing
  charges it from machines' usage feed at list price, as it charges a sandbox. Awake time is
  charged at the `vm` rate and asleep time at the disk rate. As for sandboxes
  ([agents.md](agents.md), "Metering"), a markup on the machines backend is a config error:
  `ROLL_CODE_RUNNER_MARKUP_PERCENT` doesn't apply to hosted runners, and setting it for them
  stops rolld from starting.
- **Each run shows its share and is not charged again.** A run on a hosted runner records:
  - `runner: {class: "roll", id, hosted: true}`;
  - `cost.share_nanos`: its own `cpus` and `memory` at the `vm` rate, times its preparing and
    running time, to the millisecond;
  - `cost.billed_as: "machine"`, naming the runner's machine.

  Usage per repo and check sums the shares. The runner's own row shows its awake idle time (awake
  minus the jobs' shares) and its asleep disk time, so that shares, idle time and disk add up to
  what billing charged the machine. H5 tests that the sum matches.
- **Free kinds** ([ci-runs.md](ci-runs.md#metering)). `not_run`, `own_runner` and the rest keep
  their meaning. A run on a hosted runner is never "free": its time is in the machine's bill. A run
  roll couldn't do still shows its share as roll's (`charged_to: "roll"`). Billing can't credit
  yet, so the account still pays that machine time (open question 4).
- **Who pays for a sleeping runner's disk.** The owner's account, at $0.09 a GB-month, shown on
  the runner. Runners asleep for 24 hours are deleted, so the most a key's unused runner costs is
  one day of disk ($0.095 at 32 GB).
- **The spend cap.** When billing suspends the account, machines puts its runners to sleep, and
  none wakes. Jobs wait, then end as the account's limit, named on the check, like a sandbox's
  `plan_limit`. They are not roll's failure.

### 7.7 Phases to build it

Each phase lands on its own, gets `pnpm test:code` and its own tests in the files named, and
updates [test-coverage.md](test-coverage.md). Phases that change isolation get an independent
security review, which is given the code and not this page's conclusions.

What is reused from P1 everywhere:
- the link and its limits (`ci_runners/link.rs`);
- jobs, leases and attempts fenced in `code-sql` (`ci_runners/store.rs`);
- per-attempt grants for the tree;
- secrets sealed to the runner process's key (`agent_proto::seal`);
- `ci_runner_results` for where a pass ran;
- the runner crate (`crates/ci-runner`) and its Docker hardening;
- `roll ci runner up` itself.

From sandboxes:
- the machines client (`agents/sandbox/machines.rs`);
- the reconciler's pattern (`agents/sandbox/reconcile.rs`);
- billing's account calls (`agents/sandbox/billing.rs`);
- the fake machines service in `code-control/tests/sandboxes.rs`.

**H0: measure on roll's machines** (a script and a report, no product code). It needs a machines
key for a test account on pro or above, from the owner. The key goes in a 0600 file and is never
printed, logged or put in the report. On a `vm` 4 / 8 / 32 and a `shared` 2 / 4 / 8, 20 times
each, it records:

- create to `running`, and to the runner's link being up;
- sleep, then `start` to `running` and to the link being up (the wake time; the ~200 ms claim
  against what a runner sees);
- whether a wake counts against any quota;
- on `vm`: `dockerd` starts, P1's hardening flags are accepted, the pool's overlay probe and the
  attribute checks of section 1 pass, and cgroup v2 is delegated;
- on `shared`: whether Docker runs at all, recorded and not relied on;
- whether the machine API reports a process's exit status (for open question 2);
- roll's side of the CPU benchmark in [7.5](#75-against-other-ci-runners-per-minute).

Files: `scripts/ci-machines-probe.mjs` (new) and a "Measured on roll's machines" section on this
page. *Believed when:* the report has the 20 runs per row, with min, median and max.

**H1: a hosted runner per key, created and deleted, always awake.** It is useful by itself: one
warm machine per key in place of a Fargate task per check.

- **The image.** `deploy/ci-runner/Dockerfile` (new): the `roll` binary and Docker Engine. Its
  entrypoint starts `dockerd`, then `roll ci runner up`, with the token from the machine's
  write-only env, which the runner drops by re-execing itself. It is pinned by digest
  (`ROLL_CI_MACHINES_IMAGE`, refused without `@sha256:` as `ROLL_MACHINES_IMAGE` is).
- **The client.** Lift the HTTP client out of `agents/sandbox/machines.rs` into
  `code-control/src/machines.rs`, with the tag as a parameter (`roll_sandbox` or
  `roll_ci_runner`). Sandboxes keep their behaviour, and their tests don't change.
- **The reconciler.** `code-control/src/ci_runners/hosted.rs` (new) creates, finds by tag, deletes
  at the age and job caps or on failure, and sweeps strays. Runner rows gain `hosted`, `key`,
  `machine`, `account`, `created_at` and `jobs` in `ci_runners/store.rs` (in SQLite's dialect, run
  on Postgres too).
- **Routing.** `ci_runner_route` (`ci_runners/mod.rs`) sends a trusted check with no own runner
  enabled to its key's hosted runner when the repo's setting allows. Forks never go there.
- **Billing.** `check_spend` and `ensure_account` before a create, as in `agents/sandbox/billing.rs`.
- **Docs.** [http-api.md](http-api.md) (the runner's `hosted` fields) and
  `apps/dashboard/src/lib/code-api.ts` together.
- **Tests** (`code-control/tests/ci_runner.rs`, with the fake machines service moved into
  `tests/common`):
  - a trusted check creates its key's runner on the fake and runs there;
  - a fork's check never reaches a hosted runner;
  - a runner is deleted at its job cap and replaced;
  - a create the plan refuses leaves the check waiting, named.
- *Believed when:* H0's create time and a cold first output on a real machine are on this page.

**H2: sleep on idle, wake on offer.**

- **roll's side** (`ci_runners/hosted.rs` and `store.rs`): `sleeping` and `waking` are written in
  one `db.write` that checks no live attempt. A claim is refused while `sleeping`. A wake is
  given up after 30 s. A runner asleep for 24 hours is deleted.
- **The runner's side** (`crates/ci-runner/src/lib.rs`): drop the key pair and make a new one when
  idle, and reconnect at once after a resume.
- **Tests** (`ci_runner.rs`, the fake's `sleep` and `start`):
  - a job queued for a sleeping runner wakes it and runs;
  - a runner holding an attempt is never put to sleep;
  - a claim racing a sleep is refused and the job goes elsewhere;
  - a wake that never connects is given up and replaced.
- *Believed when:* wake to link-up and wake to first output are measured on a real machine (H0's
  script, run again).

**H3: warm state on runners** (owners' own runners too; ci-runners.md's "What's not here yet").
- roll computes the base tree, delta, fixup and revert walk from the store, and sends them with
  the attempt's grant (`layers::Src` split from `&code_store::Store` in
  `code-preview/src/pool/layers.rs`; new routes under `/v1/code/ci/jobs/{job}/{attempt}/`).
- The runner runs `pool::Pool` over its `DockerBackend`, with the overlay attribute rules from
  section 1, item 5.
- `hello` carries the probe's result.
- Tests:
  - `code-preview/tests/docker.rs`: the pool over remote layers;
  - `code-control/tests/ci_runner.rs`: a landed pass promotes on its runner only; a fork never
    sees it.
- *Believed when:* warm and cold are measured on a `vm` machine for roll's own repo's checks.
  This decides whether 7.4's "3.2× shorter" holds anywhere but the npm example.

**H4: pools scaled by queue depth, packing, and CI's share of the quotas.**
- Changes go in `ci_runners/hosted.rs`. The slot count follows overlap, as in 7.4.
- Tests: the fake answering 429 `limit_reached` and `rate_limited`; a burst grows the pool and
  then sleeps it runner by runner.
- *Believed when:* a burst of 50 checks on one key, run against a real account, shows its queue
  wait and what it was billed.

**H5: each run's share** (`cost.share_nanos`, `billed_as`; the runner's idle and asleep rows).
- Files: [ci-runs.md](ci-runs.md), code-control's CI metering, `get_ci_usage`, http-api.md and
  code-api.ts.
- Test: shares plus idle plus disk equal the machine's billed line items for a month, using the
  fake feed in `roll-billing/tests/billing.rs`.

**H6: shared layers** (revision 2's P4). Layers go in object storage. Only the owner node's
promotion writes them, and a runner fetches them with the attempt's grant. Then a cap
replacement or a new pool member starts warm. It gets its own review.

### 7.8 What this revision could not determine

- **Times.** machines' cold create time and real wake time. The repo's "about 200 ms" is a claim
  with no measurement behind it here.
- **Quotas.** Whether wakes or sleeps count against any quota.
- **The `shared` tier.** Whether it runs Docker, and whether the service reports a process's exit
  status (which decides whether a `shared` machine could hold one fork check).
- **The `vm` tier.** Its hypervisor, whether it delegates cgroups, and whether the pool's overlay
  probe passes in its Docker.
- **CPU speed.** How fast a `vm` or `shared` vCPU is against the vendors'.
- **Vendors' billing details.** Blacksmith's billing granularity, which neither of its pages
  states. Depot's rounding of partial minutes at the month's end. Ubicloud's hypervisor, which
  its own pages fetched here don't name (the blog says KVM with Cloud Hypervisor, second-hand).
  The hypervisor of boat's VMs.
