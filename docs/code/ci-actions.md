# GitHub Actions on roll

Keep your workflows, and your repositories on GitHub. Open **Set up CI** on roll's Home, or add **CI** to a
project's canvas, and press **Move to roll** beside a repository: roll finds the jobs it can run, changes one line of each, and opens that as a pull request
on GitHub.

```yaml
jobs:
  test:
    runs-on: roll # was ubuntu-latest
```

The job runs on a fresh virtual machine at roll, booted for it and deleted after it. Your
`actions/cache`, `setup-…` caches and Docker layer caches work as they are, and are kept at roll
beside the machines.

| `runs-on` | machine | a minute |
| --- | --- | --- |
| `roll-1` | 1 vCPU, 4 GB | $0.0006 |
| `roll` | 2 vCPU, 8 GB | $0.0012 |
| `roll-4` | 4 vCPU, 16 GB | $0.0024 |
| `roll-8` | 8 vCPU, 32 GB | $0.0048 |
| `roll-16` | 16 vCPU, 64 GB | $0.0096 |

A job is billed by the millisecond it ran, by GitHub's word on when it started and ended. Starting its
machine is free, there's no minimum, and every plan has free minutes ([billing.md](../billing.md#ci-prices)).
Paid plans run as many jobs at once as they have; free runs 16 vCPUs at a time, so eight on `roll`.
Each machine has a 100 GB disk. An owner's cache is free up to 100 GB; past that, what was used
longest ago goes, as does what nobody used for 14 days.

## Turning it on

1. **Connect GitHub** in the popup ([github-app.md](github-app.md)). Nothing is imported: roll reads the
   workflows on GitHub.
2. **Pick a repository.** Each lists its jobs, what its `runs-on` says now and would say, and what a minute costs.
   Jobs that stay where they are say why. **Move to roll** opens the pull request. The first one also turns roll on
   for the organisation, so someone who manages the owner presses it.
3. **Merge it.** Jobs that run on pull requests run at roll on this one, so you see them work first. To go back,
   revert it.

Home then shows the month's minutes against the plan's free ones, a bar a day, and what each repository used. On a
project's canvas a repository's CI is a card, joined to the app that's built from it: what runs now, its minutes,
and its jobs. The card only shows it. Taking it off changes no workflow.

In a terminal it's `roll ci actions acme/web`, then the same with `--open`. Or write `runs-on: roll` yourself, and
turn it on under **Machines and prices** in the popup or with `roll ci actions acme on`.

**What moves.** Each job gets a machine of the size it had:

| it says | it gets |
| --- | --- |
| `ubuntu-latest`, `ubuntu-24.04` | `roll` (GitHub's size for private repositories) |
| `ubuntu-slim` | `roll-1` |
| Blacksmith, Jog, Depot, Ubicloud or WarpBuild, Linux x86-64 | the roll machine with as many vCPUs |

**What stays:** macOS, Windows and ARM jobs, other Ubuntu versions, more than 16 vCPUs, your own runners, and
jobs whose machine comes from a matrix or an expression. roll changes a file only when the result is the same
workflow with nothing but those values changed. Otherwise it says which line to write.

**What it needs from GitHub:**

- **An organisation.** GitHub shares runners between the repositories of an organisation. A personal account
  can't have shared ones: move the repositories to an organisation (free at GitHub).
- **Two permissions.** roll's GitHub App needs "Self-hosted runners" on the organisation and "Workflows" on
  its repositories, both read and write. While one is missing, the popup links to where an owner of the
  organisation approves it.
- **A private repository.** GitHub runs public ones for free, and leaves them out of the default runner group, where
  roll's runners are, unless an admin lets them in. An admin who does can write the line by hand.

Turned off, jobs that are going end where they are; waiting ones stay at GitHub until something
else runs them.

## What a job finds

Ubuntu 24.04, x86-64, as root if it wants (`sudo` asks nothing), with Docker (buildx and compose too),
git, gh, Node, Python, C and C++ and the usual command line tools
([Dockerfile](../../deploy/ci-runner/Dockerfile)). Other languages come from their `setup-…` actions, as
on GitHub's machines. It isn't GitHub's whole image: what a workflow uses without installing may be missing.

## The cache

It's GitHub's cache service (v2), so nothing in a workflow changes, and its rules are GitHub's: a branch reads
its own entries and the default branch's (a pull request its base's too) and writes only its own.
A pull request from a fork reads the default branch's and writes where nobody else reads. roll asks
GitHub what each run is; it never takes the job's word for it. If GitHub can't be asked, the job has a
cache of its own.

The bytes go straight between the job's machine and the object store, 12 pieces at a time. roll's servers
only answer where.

## How it works

`crates/code-control/src/ci_runners/actions/` is roll's side (`moving.rs` is the pull request), `crates/gh-scaleset` speaks to GitHub,
`crates/ci-cache` is the cache, and `crates/ci-runner/src/actions/` runs on the machine.

1. Each organisation has one **runner scale set** per size at GitHub. The node that holds its lease
   listens to all five; if the node goes, the next one is told the same counts and events.
2. GitHub says how many jobs need a runner. roll has that many machines, within the plan's vCPUs (roll's
   own checks count too) and, when roll's machines are full, as it's the owner's turn
   ([ci-hosted.md](ci-hosted.md#when-rolls-machines-are-full)). The others wait at GitHub, and the
   settings say so.
3. For each, the machine is made and its runner registered **at the same time** (while roll's machines are
   full, the machine first). The machine asks
   roll for its runner's config when it's up. That config is sealed in the database, and gone from
   it when the job starts.
4. GitHub says the job started, then that it ended. Its time goes on the owner's bill once, in the same
   write that lets the machine go.
5. A sweep on one node, once a minute, deletes what's left: machines whose delete failed, ones that
   vanished, and ones no job came to within 10 minutes (it was cancelled). Until then the next job
   takes such a machine. It also stops jobs that have run for more than 30 minutes once their owner's
   spend cap, or free minutes, are used up.

`ROLL_CI_ACTIONS_SPARES` keeps machines booted that are nobody's yet, so that a job waits only for
GitHub to register a runner.

**What a job could take from its machine** is its own: a runner config GitHub accepts once, and a
token that reaches the cache as this job may. roll never sees the job's GitHub token: on the machine, `roll`
stands where the job looks for GitHub's results service, sends the cache's calls to roll with the
machine's token, and passes everything else to GitHub as it came. GitHub's runner sets that address
itself, so the image's runner has that one name changed
([patch-runner.sh](../../deploy/ci-runner/patch-runner.sh)).

**Its limit is GitHub's.** An organisation can register 1,500 runners in five minutes, whoever runs them, so
about 300 jobs a minute start. A project that needs more runs them as roll's own checks
([ci-hosted.md](ci-hosted.md)): there a machine takes many jobs, and GitHub gets one result.

## Configuration

Off without `ROLL_CI_ACTIONS_IMAGE`. It also needs the GitHub App and `ROLL_SECRET_KEY`.

| variable | what |
| --- | --- |
| `ROLL_CI_ACTIONS_IMAGE` | the image with GitHub's runner, by digest |
| `ROLL_CI_ACTIONS_IMAGE_FROM` | where the newest is published, as `ROLL_MACHINES_IMAGE_FROM` |
| `ROLL_CI_ACTIONS_API_KEY` | a key of its own at the machines service: its rate limit and warm images are per key |
| `ROLL_MACHINES_URL` | the machines service |
| `ROLL_CI_MACHINES_ROLL_URL` | the roll API as machines reach it |
| `ROLL_CI_ACTIONS_OWNERS` | `acme,roll`: the only owners it's there for, while it's tried. Without it, everyone |
| `ROLL_CI_ACTIONS_SPARES` | `2:20,4:5`: machines kept booted, by vCPUs; none by default |
| `ROLL_CI_CACHE_BUCKET`, `_ENDPOINT`, `_REGION`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY` | the cache's bucket; roll code's own store without it. Use one that doesn't charge for what leaves it: every restore does |

On roll cloud these are the stack's `CiActionsImage` and `CiActionsOwners`, with the key in its Secrets Manager
entry (`<stack>/ci-actions-api-key`), and the nodes boot the image published last.

The image is built, tried and published by `.github/workflows/ci-image.yml`, every week and when what
runs on it changes. GitHub gives no jobs to a runner more than 30 days behind its newest.
