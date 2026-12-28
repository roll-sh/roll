# roll CI: the plan

**When code changes, roll runs only the tests that change could have broken, shows you what it
checked and what it didn't, and undoes the release if it causes errors.**

Status on 2026-12-26: everything below that doesn't need a decision, a key or a live AWS account is
built. What still waits for one of those is under "Left to do". How it works is in [proofs.md](proofs.md). This page is the
plan around it: what's done, what's left, and why.

## What a customer sees

1. **You push a change.** You write no list of which tests belong to which files.
2. **roll runs what the change could have broken.** Everything else already passed, on files that
   haven't changed since, and is marked "still valid" with a link to that run.
3. **You get a receipt.** What ran, what still stands and why, and which files you changed that no
   test looks at.
4. **It lands.** If `main` breaks, roll finds the change that broke it, and reverts it if you turned
   that on.
5. **It ships.** A gradual rollout goes back on its own when errors rise, if you turned that on.

You don't pay for work roll skipped, or for the runs roll makes to test its own answers.

## Built

| | What | Where |
|---|---|---|
| A pass holds until a file it used changes | roll follows each check's files. No `paths` to write | [proofs.md](proofs.md) |
| The receipt | on the change page, `roll code ci receipt --wait`, the API and MCP | [proofs.md](proofs.md#what-you-see) |
| roll tests its own answers | one in 50 "still valid" checks runs anyway, free, and the error count is shown | [proofs.md](proofs.md#how-often-roll-is-wrong) |
| `setup` for installs | installing packages no longer makes a check run every time | [proofs.md](proofs.md#when-it-cant-hold) |
| The same on your own runners | what a runner's checks used stands for runs that go to that runner | [ci-runners.md](ci-runners.md#what-its-results-decide) |
| The estimate | what a repo would have saved over its last landings, before it switches | [proofs.md](proofs.md#the-estimate) |
| Green | the newest commit where everything passed. Agents start there while `main` is broken | [proofs.md](proofs.md#green) |
| Protected paths | `[ci] strict`: these land only once every check passed on them | [proofs.md](proofs.md#protected-paths) |
| Faster culprit search | only the failing check, three heads at a time | [architecture.md](architecture.md) |
| Risk and a second look | old tests on new code, and new tests that must fail only after the change | [proofs.md](proofs.md#a-second-look) |
| Old and new versions, same requests | a risky change's preview against `main`'s, by itself | [previews.md](../previews.md) |
| Undo without tests | a push nothing tested gets 10% of requests for 30 seconds first | [apps](../apps/README.md) |
| A first `roll.toml` | suggested from GitHub Actions jobs or manifests | [ci.md](ci.md#starting-without-a-rolltoml) |
| One check on GitHub | `roll`, with the receipt in it | [ci-decisions.md](ci-decisions.md#where-decisions-show) |
| A second break of `main` | gets its own item, culprit and revert while the first is open | [architecture.md](architecture.md) |
| `[main] every` | the shortest time between runs on a green `main` | [architecture.md](architecture.md) |
| roll's checks on roll's machines | small machines kept for a repo while it's busy, asleep when it isn't | [ci-hosted.md](ci-hosted.md) |
| GitHub Actions on roll | one button on the CI page opens the pull request that says `runs-on: roll`; a fresh machine a job, caches beside it | [ci-actions.md](ci-actions.md) |
| Prices and free minutes | $0.0012 a minute for 2 vCPU and 8 GB, free minutes on every plan, no limit on jobs at once on paid ones | [billing.md](../billing.md#ci-prices) |
| Fair turns | when roll's machines are full, the account with the least running goes next | [ci-hosted.md](ci-hosted.md#when-rolls-machines-are-full) |
| Many pushes at once | one run serves every push with the same files, a newer push stops the older one's, writes and what GitHub hears go together | [ci-hosted.md](ci-hosted.md#many-pushes-at-once) |
| roll's own CI | each job runs only when a change touches what it reads, and `main` doesn't repeat what the merge queue passed | `scripts/ci-changed.sh` |

**The limit that matters most:** until roll's own machines are turned on for CI, hosted customers' checks run on Fargate. Following files there is
built and tested against a fake AWS and in real containers, but it's off (`ChecksWatched`) until it
has been seen working on AWS. Until then hosted customers get none of the saving.

## Left to do

Each of these needs something only the owner can give.

| | What | It needs |
|---|---|---|
| 1.1 | Turn on `ChecksWatched` and see a hosted check's second run come back "still valid" | a change to production on AWS |
| 1.3 | Turn on roll's machines for checks and GitHub Actions | two machines keys, the servers' new version (its guest kernel, and CI [beside the sandboxes](ci-hosted.md#on-the-servers-the-sandboxes-run-on)), and the App's "Self-hosted runners" and "Workflows" permissions |
| 1.4 | The GitHub Actions cache | a bucket that doesn't charge for reads |
| 5.4 | A speed benchmark against other runners | 1.3; every † source below read in full before it's quoted |
| 6.3 | A `roll.toml` for roll itself, beside GitHub Actions, until both agree for two weeks | a decision to run it |

### roll's own CI

- **The flaky dashboard shard** was one test (`agents-demo.test.ts`, "rents sandboxes…"). It read a
  machine's sign-ins right after boot, while the demo's gateway was already changing them. It now waits
  for the end state. Every other failed dashboard job we read was a real mistake in the pull request.
- **The `server` jobs** compile roll's own crates on several threads (`scripts/ci-rustc.sh`). Measured
  on a Mac after touching one shared crate, with cargo held to four jobs: the type-check job went from
  86 s to 63 s (−27%), rolld's from 206 s to 178 s (−14%). Not measured on GitHub's machines yet: they
  have four cores and a Mac has more, so expect less there. It doesn't reach the 4.5 minutes we aimed
  for on rolld's job (its median is 8.4): five crates that wait for each other, code-control and rolld
  the largest, take most of that time whatever the compiler does. Only splitting them would.

## Decided

| Question | Answer |
|---|---|
| Does "not checked" stop a landing? | No, it warns |
| What do untested pushes do? | They get 10% of production's requests for 30 seconds, and are undone if they error |
| When is a second look taken? | When someone asks. `second_look = "auto"` asks for risky changes |
| Are suggested checks run? | Only once someone opens them as a change |
| Whose word is an owner's runner? | The owner's: it counts for runs that go to that same runner |
| May a change's own pass count for landing? | No. A landing takes only a landing's pass |
| Who pays when roll tests its own answers? | roll |
| How often is `main` checked? | As before, one run after another. `every` is there for busy repos |
| Is a break reverted automatically? | Only where the repo turned it on, as before |

## Not planned

- **A new pipeline language, or running GitHub Actions YAML.** It would bring the old model along.
- **Trusting a signoff** from a machine roll doesn't control.
- **A model deciding that something passed.** Models pick what to try. A command's exit decides.
- **Dropping the merge queue.** It stays for repos that want every landed tree tested.

# Why

## What we measured on roll/roll

The source is GitHub's API for this repo: the last 400 pull request, 300 merge queue and 300 `main`
runs of `ci.yml`, 18,265 jobs in all. The cost figures cover the 107.6 hours for which all three
kinds are present (2026-12-18 to 12-22, 138 landings).

| | |
|---|---|
| Machine time per landing | 56.6 minutes over 85 jobs |
| Billed at GitHub's rate, rounded up per job | 96.3 minutes, $0.58 (notional: public repos are free) |
| Job results that were a real failure | 15 of 11,796 (0.13%), 7 distinct problems |
| Failed jobs that were GitHub's fault (`actions/checkout` failing) | 10 of 25 |
| `main` runs that repeated a commit the queue had just passed | 299 of 300 |
| Merge queue runs that failed since 2026-11-15 | 9 of 3,008 (0.3%) |
| `main` runs that failed since 2026-11-15 | 3 of 2,930, all the same dashboard shard |
| Pull request wait since the `server` jobs were added (45 successful runs) | median 8.4 minutes; 98% over 5 minutes |

We then replayed that history with one rule: skip a job if it had already passed on identical input
files. Each pull request was rebuilt as the tree GitHub tested, merged with `main` at that moment.

| Machine minutes per landing | Today | With reuse |
|---|---|---|
| Pull request | 32.5 | 15.6 |
| Merge queue | 12.2 | 1.5 |
| After merge | 12.0 | 0.0 |
| **Total** | **56.6** | **17.1 (−70%)** |

The replay would have skipped 7 jobs that failed. All 7 were the GitHub checkout outage of
2026-12-18. **No real failure would have been hidden.**

What these numbers don't say:

- Agents here run the local gates before they push, so few failures reach CI. That doesn't make
  the tests useless. It means CI mostly repeats a run that already happened.
- Each job's inputs were written by hand from the crate graph and the paths tests read. With wide
  inputs (every web job reads all of `crates/` and `docs/`) the saving is 66%, not 70%.
- It's 4.5 days of one repo. The `server` jobs are new and ran in only 88 of the 1,000 runs.

**Finer inputs save more.** We followed imports from the dashboard's 416 test files over the last
500 landings. A landing needs 20% of the files on average and 0.5% at the median. CI runs all of
them every time. Stripe reports the same shape after tracing file reads: 5% on average, 0.5% at
the median, under 10% of the compute
([Stripe](https://stripe.dev/blog/selective-test-execution-at-stripe-fast-ci-for-a-50m-line-ruby-monorepo)).

## What breaks at agent scale

| Problem | Evidence |
|---|---|
| Work grows with changes × tests, and both grow | Anthropic: 25× the CI jobs and 10× the tests in six months. Three patches to test selection lasted 70 days, 29 days and under a day ([source](https://claude.com/resources/articles/agentic-coding-is-straining-ci-heres-how-we-scaled-test-impact-analysis-at-anthropic)) |
| A gate in front of `main` serialises everyone | Anthropic, at over 30,000 merges a day: "A proper merge queue, for example, doesn't make much sense at agent scale" ([source](https://www.anthropic.com/engineering/redesigning-source-control)). Cursor: requiring 100% correctness before every commit "caused major serialization and slowdowns" ([source](https://cursor.com/blog/self-driving-codebases)) |
| Waiting costs more than computing | See [the five-minute wall](#the-five-minute-wall) |
| Passing tests don't mean it works | Honeycomb: 2.5× the pull requests and 1.7× the incidents ([source](https://www.honeycomb.io/blog/30-70-prs-day-how-we-managed-not-wreck-systems))†. Faros: 3.4× the incidents per merged change with heavy AI use ([source](https://pages.faros.ai/hubfs/AI_Engineering_Report_2026_The_Acceleration_Whiplash_Faros.pdf))†, a correlation in vendor data |
| The author also writes the exam | Agents can edit tests or special-case them. Measured rates vary widely by model and setup ([EvilGenie](https://arxiv.org/pdf/2511.21654))† |
| Red often isn't about the change | Google: 84% of pass-to-fail transitions involved a flaky test ([slides](https://research.google.com/pubs/archive/45880.pdf))†. Here, 40% of failed jobs were GitHub's |
| CI itself is a target | `tj-actions` in 2025 reached over 23,000 repos, and `trivy-action` had all but one of its tags altered in 2026 ([JetBrains](https://blog.jetbrains.com/teamcity/2026/11/github-actions-alternatives/), [Nervico](https://nervico.com/en/blog/github-actions-alternatives-ci-cd/))† |

† Read as a search excerpt, not the full page. Check it before quoting it in public.

### The five-minute wall

A prompt cache lasts five minutes by default. An agent that waits longer for CI pays to load its
context again. At the Opus 5.5 rates in [reviews.md](reviews.md#pricing-and-metering), a
150,000-token context costs **$0.75** to write to the cache again and **$0.03** to read from it. So
one wait past five minutes costs about $0.72, more than all the machine time of an average landing
here ($0.58 at GitHub's rate).

The context size is an assumption, and an agent that works on something else meanwhile avoids the
cost. The design rule still holds: **an answer has to arrive in under four and a half minutes, or
the agent shouldn't wait for it.**

## Why people are dropping CI

The people doing it haven't stopped checking. They've stopped paying a second machine to repeat
the first.

- 37signals moved CI to developers' machines in 2024: about 5m30s remotely, under 2m45s locally
  ([DHH](https://world.hey.com/dhh/we-re-moving-continuous-integration-back-to-developer-machines-3ac6c611))†.
  Rails 8.1 ships `bin/ci` for it.
- Milan Jovanović turned it off for pull requests and has merged 833 with a local signoff. He names
  the hole himself: **"GitHub has no way of knowing if you ran the script"**
  ([source](https://milanjovanovic.tech/blog/i-turned-off-ci-for-pull-requests)).
- We found no company that reported removing CI altogether and how it went. That claim is louder
  than its evidence.

roll can close that hole. It holds the code, runs the check, lands the change and deploys the app,
so it knows that the command ran, on what, and how it ended.
