# roll's own checks on roll's machines

A repo's checks (`roll.toml`) run on small virtual machines at roll, kept for that repo while it's
busy. Nothing to set up, and nothing in `roll.toml` says so.

- **A machine belongs to one repo and one secrets environment.** Many of its checks run there at once,
  each in a hardened container of its own ([ci.md](ci.md), "Hardening"), made for the check and removed
  after it. So a repo's checks share a machine's kernel with each other, and with nobody else's.
- **Code from outside the repo never goes there.** A fork's change runs on roll's other runner.
- **Images and trees are still there** for the next check. A tree is fetched as what changed since
  one the machine holds.
- **Idle for 10 seconds, it sleeps.** It wakes for the next push with everything still on it. Asleep for
  a day, it's deleted. After 12 hours or 500 jobs a new one takes its place.

What a check costs is its own time at its own size ([billing.md](../billing.md#ci-prices)): starting,
waking and idle machines are roll's.

## Many pushes at once

It's built for a project where agents push all day: 200 pushes a minute with 85 checks each are 17,000
jobs a minute.

- **Only the checks a change could break run** ([proofs.md](proofs.md), [ci-decisions.md](ci-decisions.md)).
  Most of those 17,000 are never started.
- **One run serves every push with the same files.** A check that's running on the same inputs isn't
  started again: the others wait for it and take its pass. A newer push stops what still runs for the
  older one ([ci-decisions.md](ci-decisions.md#a-run-thats-still-going)).
- **Placing a job writes nothing to the database.** The repo's owner node knows its machines and what's
  free on them, in memory. Each machine has one connection to it.
- **The fullest machine with room is filled first**, so the others empty and sleep.
- **Paid plans have no limit on jobs at once.** Free runs 16 vCPUs at a time, GitHub Actions jobs
  ([ci-actions.md](ci-actions.md)) counted too; its other jobs wait in order, and say so.
- **What's written and told goes together.** Runs that start or end at the same moment share one
  transaction ([ci-runs.md](ci-runs.md#records)), a change's checks are saved and told a few times a
  push, and GitHub gets up to 25 check runs a request ([github-app.md](github-app.md#checks)).
- **Nothing is missed in a burst.** A node that falls behind on the pushes coming in looks up which heads
  have no checks yet, and starts them.

## On the servers the sandboxes run on

CI has no servers of its own. Its machines (checks' and GitHub jobs') run beside people's sandboxes, on what
those leave (`spare` at the machines service):

- **A sandbox goes first.** When both want a processor, one of a sandbox's vCPUs weighs ten times one of
  CI's. CI on an idle server runs at full speed.
- **CI's disks have a limit**, so a build that writes a lot doesn't slow everybody's disk.
- **CI only starts where room stays free**: a fifth of the server's memory, past what's always kept, and half
  of its threads. Without that its jobs wait. A sandbox is placed as if CI's processor use weren't there.
- **When a server runs short of memory, CI's machines sleep first**, and go on when there's room.

## When roll's machines are full

Jobs wait, and accounts take turns. It's one queue for checks and GitHub Actions jobs
(`crates/code-control/src/ci_runners/share.rs`).

- **The next free machine is for the account with the least running.** One with 500 jobs waiting
  can't hold up one with two. Among equals, the one that got a machine longest ago goes first.
- **A job that runs is never stopped for this.** A repo's machine takes job after job, so the account with
  the most running stops filling some of its machines: they end what they have and go to whoever waits.
- **A large machine gets its turn too.** Smaller ones go first while there's no room for it. After a minute
  they wait for it.
- **Machines are smaller and sleep sooner** (after 2 seconds idle), so turns go round.
- **A waiting check says why** (`waits_for` in [http-api.md](http-api.md)), and waiting is free.

roll learns that it's full from the machines service, which refuses a machine it has no room for. It
never guesses. Checks don't go to roll's other runner for this: it costs several times as much.

## When something goes wrong

- **The machines service is down:** the check runs on roll's other runner, and the next ones go straight
  there for a while.
- **A machine goes away while a check runs:** that's roll's failure. The check runs again, free.
- **The node that owns the repo goes away:** the machines connect to the next one. What was
  running runs again.

## How it works

`crates/code-control/src/ci_runners/hosted/` has the scheduler (`mod.rs`), the machines (`fleet.rs`), their
link (`link.rs`) and their table (`store.rs`). On the machine it's the runner people run on their own
machines (`crates/ci-runner`, [ci-runners.md](ci-runners.md)), with roll placing the jobs.

Machines come in 4, 8 and 16 vCPUs with 4 GB of memory each and a 100 GB disk. A machine's token
(`rlcm_…`) opens its own link and the trees of the jobs it was given, and nothing else.

## Configuration

Off without `ROLL_CI_MACHINES_IMAGE`: checks then run on `code-preview`'s runner, as before.

| variable | what |
| --- | --- |
| `ROLL_CI_MACHINES_IMAGE` | the runner's image, by digest ([Dockerfile](../../deploy/ci-runner/Dockerfile), `checks`) |
| `ROLL_CI_MACHINES_IMAGE_FROM` | where the newest is published, as `ROLL_MACHINES_IMAGE_FROM` |
| `ROLL_CI_MACHINES_API_KEY` | a key of its own at the machines service |
| `ROLL_MACHINES_URL` | the machines service |
| `ROLL_CI_MACHINES_ROLL_URL` | the roll API as machines reach it |

On roll cloud this is the stack's `CiChecksImage`, with the key in `<stack>/ci-checks-api-key`.
