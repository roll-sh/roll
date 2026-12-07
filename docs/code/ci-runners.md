# roll CI on your own machines

A **runner** is one of your machines that runs your repositories' checks for roll CI: a build
box, a VM, a spare server, behind NAT or not. Each check runs there as **one hardened container
of that machine's Docker**, made for the check and removed after it, exactly as roll's own nodes
run it ([ci.md](ci.md), "Hardening"). There's no sandbox to start per check, and nothing it runs
costs anything from roll.

This is phase P1 of the runner design ([ci-agent.md](ci-agent.md)). The routes are in
[http-api.md](http-api.md#ci-runners); the code is `crates/ci-runner` (the runner),
`crates/code-control/src/ci_runners/` (roll's side) and `code-preview`'s runner, which sends a
check to a runner when its repository enabled one.

## Setting one up

1. **Sign the machine in** (on the machine, as the user the runner will run as):

   ```sh
   roll ci runner login --name build-box
   ```

   It prints a code and a link to the dashboard's connect page. Someone who manages the owner
   opens it, checks the code, picks the owner and confirms: the page says what they're granting,
   a machine that will run the checks of the owner's repositories that enable it and receive the
   secret values of the secrets environments those repositories let it receive. The runner's
   token (`rlci_…`) then goes straight into a new file only that user can read
   (`--token-file`, default `~/.config/roll/ci-runner.token`, made 0600; never one that's there
   already), never the terminal. The code works once and for 15 minutes; it's the agents' device
   login underneath (`roll agent login`), with the same caps: an address's 20 waiting logins
   count both kinds, and wrong codes are counted per person (past 10 in 10 minutes they're
   refused a while). An agent's token can't confirm one, and neither can a token with only agents
   rights: confirming is roll code's (`code` admin).

   Without a browser at hand, a manager registers it and carries the token over by hand:

   ```sh
   roll ci runner add acme build-box
   ```

   prints the token **once**; put it in a file only the runner's user can read (`chmod 600`).

2. **Run it on the machine** (Linux or macOS, with Docker):

   ```sh
   roll ci runner up --token-file ~/.config/roll/ci-runner.token
   ```

   It connects out to roll and waits for jobs. `--slots N` (default 2, at most 16) is how many
   jobs it runs at once. `roll ci runner status --token-file …` says which runner a token is.
   The token comes from `--token-file` or `ROLL_CI_RUNNER_TOKEN`, never a flag (anyone on the
   machine sees a command line in `ps`).

   **One process per runner.** A second `roll ci runner up` with the same token takes the link
   over and the first one stops for good (it says so), whichever roll nodes their links reach:
   on the same node at once, on another node at the older link's next ping (within 20 s). Jobs
   either process already claimed still finish (each attempt's values are sealed to the process
   that claimed it); those of the one that stops are torn down: each ends as roll's failure (its lease lost), retried as
   any of roll's own failures is. Two with the same
   token and `--state` refuse to share it (`<state>/<runner id>.lock`). Several runners may share
   a `--state`: each keeps its jobs under its own id.

3. **Enable it for a repository** (the repository's managers):

   ```sh
   roll ci runner enable acme/api build-box                 # no secrets environments
   roll ci runner enable acme/api build-box --env staging   # may receive staging's values
   ```

   From then on, every check of `acme/api` on code the repository's writers pushed or landed
   goes to that runner (or one of its runners). `roll ci runner show acme/api` lists them.
   `roll ci runner disable acme/api build-box` stops it.

Enabling is a **repository setting**, never something in `roll.toml`: a change can't move its own
checks onto a machine, or off one.

The dashboard does the same: the owner's settings (**CI runners**) register a runner, show its
token once with the commands that start it, each runner's state and machine, and revoke one; the
repository's settings (**CI runners**) enable and disable the owner's runners, choose the secrets
environments each may receive, and turn the fallback on or off. A run's page names the runner it
ran on.

## Running it unattended

`roll ci runner up` runs until it's stopped (Ctrl-C or SIGTERM), reconnects by itself (with
jittered backoff) when the network or roll goes away, and stops for good only when roll refuses
its token (the runner was revoked). A systemd unit:

```ini
# /etc/systemd/system/roll-ci-runner.service
[Unit]
Description=roll CI runner
After=network-online.target docker.service
Wants=network-online.target

[Service]
User=ci
# The `docker` group (or rootless Docker's socket for this user): the runner needs no root.
SupplementaryGroups=docker
ExecStart=/usr/local/bin/roll ci runner up --token-file /etc/roll/ci-runner.token --state /var/lib/roll-ci-runner
Environment=ROLL_API_URL=https://api.roll.sh
Restart=always
RestartSec=5
# A stop tears down the jobs going here; roll runs them again.
KillSignal=SIGTERM
TimeoutStopSec=60

[Install]
WantedBy=multi-user.target
```

When roll first welcomes it, it removes every container a previous process of it left (they carry the label `sh.roll.ci-runner=<runner id>`; nothing else is touched, roll's
own containers on the same machine included) and its job directory (`--state`, default
`~/.local/state/roll/ci-runner`). When it stops, it tears down the jobs going there: their leases
lapse and roll runs them again.

On Windows, `roll ci runner up` says to run it in WSL or on a Linux machine; the other `roll ci
runner` commands work everywhere.

## What the machine needs, and what it's exposed to

- **Docker** (rootful or rootless) and its CLI. The runner's user must be able to use the
  daemon: the `docker` group, or rootless Docker. **The runner itself never needs root.** It
  drives Docker through the `docker` CLI: it makes, starts, inspects and removes its jobs'
  containers, pulls their images, and makes a bridge network for them (`roll-code-checks`, with
  traffic between its containers off).
- **Access to the Docker daemon is root on that machine** (that's Docker's model, and the reason
  the `docker` group is root-equivalent). So the runner, its Docker daemon and the machine are
  one trust domain. Rootless Docker narrows that to the runner's user.
- **What runs there**: the code of the repositories that enabled the runner, as their writers
  pushed or landed it, with the values of the secrets environments those repositories let the
  runner receive. Each job is a hardened container (an init, no new privileges, only the
  capabilities a check needs, memory without swap, a CPU limit, 1024 processes; no
  `host.docker.internal` name is added), but a container is not a VM: a job that breaks out of
  it reaches the machine, and with it the runner's token, the jobs going at the time and their
  values. As on roll's own nodes ([ci.md](ci.md), "On the fleet"), a job can still reach
  whatever listens on the machine's own address on the jobs' bridge network.
- So: **run a runner on a machine (or VM) dedicated to CI**, not a workstation with other
  people's data or credentials, and enable it only for repositories whose writers you'd let run
  code on it. Recycling the machine now and then (a fresh VM a day) bounds how long anything a
  job left behind can last.
- What the machine's network can reach, its jobs can reach (other hosts on your LAN included).
  Put it where that's acceptable.

## What roll sends a runner, and what it never does

A runner is untrusted by roll: roll checks every claim it makes against its own records.

- **Only its owner's jobs, of repositories that enabled it.** A runner of another owner, or one
  the repository didn't enable, is offered nothing, and every call it makes about a job that
  isn't its own is a 404, like one that doesn't exist.
- **Never code from outside the repository.** A fork's change, even after a writer's
  `approve-run`, and a merge-queue batch holding one, always run on roll's own runner.
- **The tree** of a job comes from roll with that job attempt's own **grant** (`rlg_…`): it opens
  that attempt's tree only, dies when the attempt ends, and is looked up on every use. The
  runner's token can't fetch a tree; the grant can't do anything else.
- **Secrets.** A job's secret values go only to the job attempt they are for, over the runner's
  connection, to a machine the owner chose to trust with them. They're read by roll when that
  attempt is about to start, never earlier, and only for a secrets environment the repository's
  managers let this runner receive (`--env`; **none by default**). They travel **sealed** to the
  runner's process: it makes an X25519 key pair when it starts, keeps it in memory only, and
  sends the public half with each claim; roll seals that attempt's values to the key in the claim
  it answers (`roll-seal-v1`, the box roll code agents use for endpoint keys, bound to that job
  and attempt). A proxy that ends TLS in front of roll, or a log of the claim's answer, holds no
  value. (A proxy that can rewrite a claim can also read the runner's token: run the runner
  against roll over TLS you trust.) A protected environment
  never reaches a check, a runner's included. On the machine they reach the job's container as
  Docker `--env NAME` values from the `docker` CLI's own environment, never on a command line (a
  value whose name the `docker` CLI reads itself, such as `HTTP_PROXY`, goes through a private
  env file removed once the container is made), and the runner drops them when the job ends. Each read is in roll secrets' audit log as
  `check:<owner/repo>#<check>@runner:<id>`.
- **The runner's token** only opens its link and its jobs' calls: never git, the API, or another
  runner's jobs. It's stored by roll as a hash and looked up on every call; revoking the runner
  stops it at once and closes its link.

## A leaked runner token

A runner's token is a checksummed roll secret (`rlci_`, as roll's access tokens are;
docs/permissions.md, "Leaked tokens"), so a scanner tells a real one from look-alike text. One
found where it shouldn't be is **revoked on sight**, never just reported: in anything that lands
in a roll code repository (read after it lands), and in GitHub's secret-scanning reports. The
runner is revoked as `roll ci runner revoke` does it: its token stops at once, its link closes
(4401, and the runner process stops for good), its enablements go, its passes are void, and the
jobs it held are given up (each roll's failure, retried). Each repository it was enabled for
audits it (`ci_runner_revoked` by `roll`, with where it was found), roll's audit log has the
revocation (`source: "leak"`), and the operator's alerts say what was revoked and where it was
found. Sign the machine in again (`roll ci runner login`) for a new token.

Tokens from before checksums (`rlci_` and 48 hex characters) still work, but scanners don't know
them: revoke such a runner and sign it in again to be covered.
- **A repository that moves to another owner**, or is deleted, keeps nothing of its old owner's
  runners: their enablements, the fallback setting and every pass they kept there go in the
  move's own transaction, and the jobs waiting or running for it are given up (roll's failure,
  retried on the new owner's terms). A runner only ever counts for its own owner's repositories,
  whatever is stored.

## What its results decide

- A completed run on a runner counts as the check's result for that repository, landings
  included, as a run on roll's own runner does: a manager enabled the runner for exactly that.
  The run's record names the runner (`runner: {class: "self", id, name}`), and its summary ends
  `on runner build-box`.
- **A pass carries where it ran.** Reuse and the tested-tree rule
  ([ci-decisions.md](ci-decisions.md#reusing-a-result)) take a pass only from a runner trusted at
  least as much as the run being decided: roll's own passes stand for any run; a runner's passes
  stand only for runs that would go to that same runner (with two runners enabled, a run could
  go to either, so neither's passes stand for it, and two runners never read each other's). The
  default branch's "nothing changed since its last pass" skip follows the same rule. **With the
  fallback on, only roll's own passes are reused**: a run may then end up on roll's runner,
  which a runner's pass can't stand for, so turning the fallback on costs the runner's reuse.
- A runner's passes are kept apart from roll's (`ci_runner_results`, `ci_runner_main`), never in
  what a node of an older release reads as roll's own: a cluster can be upgraded node by node
  with runners enabled.
- **Disabling the runner for a repository, or revoking it, voids its passes there** in the same
  transaction: nothing reuses them afterwards.
- **Its warm state stays its own.** Nothing a runner produced is ever sent to roll's own runners
  or another runner, and a runner never uploads anything but its jobs' output and ends.

## When a runner goes away

Every job is **leased**: the job's id is its key, and each claim takes the next **attempt**, the
fencing token every later call is checked against in one database write. A runner renews its
lease every 10 s (a third of the lease, 30 s); a lease not renewed for a whole lease is lost, and
the runner kills the job if it can't renew. So:

- **A dead runner, machine or link is roll's failure**: the run is `couldnt_run`, `whose: roll`,
  and is retried as roll's own failures are ([ci-decisions.md](ci-decisions.md#liveness)): the
  merge queue and the default branch retry it; a change's check shows it as roll's failure, which
  a rerun repeats. A retry is a new job, which may go to any runner the repository enabled (or
  roll's own, with the fallback on).
- **A late result is refused.** Once roll gave an attempt up, that attempt's `ended`, renewals and
  output are refused (409); its result is never counted. The same `ended` sent twice is answered
  and counted once.
- **The fallback** (`roll ci runner fallback acme/api on`, the repository's managers; **off by
  default**): with it on, a check runs on roll's own runner at once when none of its runners has
  its link up, after a minute when none takes it, and when no enabled runner may receive its
  secrets environment. Off, it waits for one of its runners (an hour at most, then it's roll's
  failure), and a check whose environment no enabled runner may receive can't run (its failure
  says why). A run on roll's own runner is charged as any.

## Logs

A job's output goes to its run's log ([ci-runs.md](ci-runs.md#logs)) as on roll's own runner,
**read to its end** before the run is recorded: the runner reads the job's output until Docker has
sent all of it, sends every piece, and only then its end. A job its runner kills (its timeout, a
person's cancel, a lease it lost) is read on for 10 s for what it printed up to the kill. A
person's cancel reaches the runner at its next call ("stop"); roll keeps taking the job's output
for up to 15 s, then records the run as cancelled. The merge queue's timeout stops a batch's job
the same way: what it printed up to the stop is kept, and its log says the timeout stopped it. A
log that stops short of what the job printed
says why (`log.short_why`, and a last line in the log): the runner couldn't read or send all of it
(it says so in its end), or it went away, was disabled or revoked, or didn't send its end in time
after a stop. As on roll's own runner:
the same 16 MiB cap, the same masker, and the log is **armed with the attempt's values before any
output is taken**. Output a runner sends before its attempt started is refused, so a runner can't
make roll store output unmasked by sending it early. Output comes in numbered calls (at most
1 MiB each; a number sent again is taken once), and the runner sends at most 64 MiB of a job's
output (past it, a line says so). What a job prints, and what a runner says about why a job
couldn't run, are data: masked, shown as text, never interpreted.

## Cost

A run on a runner **costs nothing from roll and says so**: its record's `cost.free` reads "it ran
on build-box, the owner's own runner: roll doesn't charge for it", and the owner's usage counts it
as a free run. You pay for your own machine.

## Limits

A runner can make roll do only so much, whatever it sends: past a limit roll answers 429 (with
`Retry-After`, which the runner waits out), 503, or closes the link.

| What | Limit |
| --- | --- |
| Runners per owner | 100 |
| Revoked runners an owner's list still shows | those revoked in the last 7 days, the newest 20 (their names are free again at once) |
| Jobs a runner holds at once | its `--slots`, 16 at most |
| A lease | 30 s, renewed every 10 s |
| Links of one runner | one: a newer one replaces it, on its node at once and on another node at the older link's next ping (20 s); opened at most every 2 s per node (429). A revoke stops the token at once; its links close at once on the node that revoked it, within one ping on others |
| A link's frames | 64 KiB each, 120 a minute (past it the link closes, 4429) |
| A runner's presence written | at most every 15 s |
| Waiting jobs offered per look | 32, looked for every 5 s or when one is queued on that node |
| A runner's job calls (claims, output, ends, trees) | 20 a second per node, 200 at once (429) |
| A runner's renewals | a budget of their own: 5 a second per node, 20 at once (429), so busy jobs' output never starves a lease |
| A runner's output | 4 MiB a second per node, 16 MiB at once (429); 1 MiB per call |
| A job's output sent by a runner | 64 MiB (the log keeps 16 MiB) |
| A job's tree | fetched at most twice per attempt (once, and once more after a failed transfer); nothing is spent before the attempt's grant is checked; packed to a file with the work tree leased only while it's packed (2 packs at once per node and 1 per owner, each holding its permit, its owner's turn and its answer's place until it's done whatever the caller does), then streamed from that file; 2 GiB, 1,000,000 entries (code-git's limits) |
| Tree answers held at once (a packed file, then its stream) | 4 per node, 2 per owner (503 past either); each ends, its file deleted, when it's read, abandoned, or 10 minutes after it began (a stalled reader's answer ends in an error). **Disk:** at most 4 × 2 GiB = 8 GiB of packed trees per node, of which one owner (however many runners it registers) holds at most 2 × 2 GiB = 4 GiB |
| What a runner says about why a job couldn't run | 4 KiB read, masked, 500 characters kept on the run, never in the job's row |
| Secrets environments a runner may receive per repository | 20 |

## What's not here yet

- **Warm state on the runner.** P1 runs each job over a fresh copy of its tree (as roll's own
  runner does for a fork's change): the pool's blessed state (ci.md) reads the store directly, so
  running it on a runner needs roll to send layers and deltas (ci-agent.md, "The tree, layers and
  the grant"; phase H3 of section 7, shared with hosted runners). A runner's Docker still keeps
  its pulled images.
- Hosted runners: the same runner on roll's own machines, one `vm` machine per key, asleep
  between jobs (ci-agent.md, [section 7](ci-agent.md#7-hosted-checks-on-rolls-machines-revision-3),
  phases H0–H6; this replaces the agent37 plan of its P2). The namespace-per-job mode (P3) is
  optional and later.
