# roll CI: runs, logs and what they cost

Every decision roll CI makes about a check, and every run of one, is a **run record** a person or
an agent can find, read and act on: what it was for, what was decided and why, how it ended, its
whole output, and what it cost. [ci-decisions.md](ci-decisions.md) covers the decisions and
[ci.md](ci.md) the runners; this page covers what they leave behind. The routes are in
[http-api.md](http-api.md#ci-runs), the code in `crates/code-control/src/ci/{runs,logs,api}.rs`.

An agent's loop is three calls:

1. Land or open a change.
2. `GET /v1/code/changes/{id}/runs` (MCP `get_change_runs`, `roll code ci runs owner/repo --change N`):
   every check on the change's head, which failed, its exit code and the end of its output.
3. `GET …/ci/runs/{n}/log?tail=65536` (`read_ci_log`, `roll code ci logs owner/repo N`): the
   failing part of the whole log.

## Records

A record is made for each check on each head as soon as it's decided, before anything runs
(`Code::ci_record`, one write for the head's decisions), numbered per repo from 1. It says:

- **What it was for**: the repo, the stage (`change`, `queue`, `main` for the default branch
  after a landing, `probe` when roll asks whether a check runs on the base at all), the change
  and the changes of a batch, the changeset and its git tree, and whether the tree is the repo's
  own (`trusted`).
- **The decision and its reason**: `run`, `skipped` by paths, `reused` or `tested_tree` (with the
  changeset, stage and run whose pass stands), `deferred`, `blocked`, `removed`. A flaky retry is
  a record of its own with `retry_of`; a person's rerun has `rerun_by`.
- **How it ended**: passed, failed with its exit code, timed out, out of memory, couldn't run
  (roll's or the spec's, and about the image, secrets, size or table), cancelled (by whom),
  `lost` (the node running it went away first), or `not_run`.
- **How it ran**: warm or cold and why, its size, the node, and its timings: queued, preparing,
  running, first output.
- **Its log**: bytes in object storage, whether it was cut, whether it's still being written.
- **What it cost**: below.

A change's check points at its record (`decision.run`), so the change's view links to the run.

Records are written in roll code's transaction discipline (`code_sql`, SQLite on one node and
Postgres in a cluster): made in one write with their numbers (`ci_run_numbers`), started,
finished with the owner's usage in the same transaction. Nothing here reads history or the tree,
and the lander never waits on it.

A busy repo starts and ends hundreds of runs a second, and each one adds to the same few rows (its
check's history, the counters, the month's usage, the bill). Runs that write at the same moment
share one transaction of up to 256 (`crates/code-sql/src/group.rs`): what goes to one row is added
up first, and the rest goes in one round trip a table. Nothing waits on a timer, and a caller
returns once its own write is durable. What a head's checks come to is told to its change the same
way: a node tells at most about 100 times a second in all, 250 ms to 3 s apart for each head, and
the end at once (`ci/reports.rs`).

A record left `queued` or `running` by a process that's gone (a restart, a repo taken over) is
marked `lost` when the repo's checks resume, with whatever of its log reached object storage.
If the old node is still finishing it after a takeover, its own end is written over that.

### How long they're kept

Each repo keeps its **newest 10,000 records, none older than 90 days**
(`RunsConfig::keep_runs`, `keep_days`). Pruning runs on the repo's owner only:

- when the repo makes records, at most every ten minutes per repo;
- when a node takes the repo over (`resume_repo`);
- hourly, for the repos this node owns that hold a record past its age, so a repo that went
  quiet still loses old records. This reads an index on the records' age, not every repo.

It takes a thousand at a time, never one that's still going. Each run's log objects go first,
then its record: a log whose delete fails keeps its record and is tried again next time, so an
object is never left without a record that names it. Usage isn't kept in the records: pruning
never changes what an owner was charged. A repo's records and logs go with the repo.

## Logs

A run's whole output is kept in object storage, the store code-store keeps blobs in
(`code/<repo id>/ci/runs/<number>/<chunk>`), written while the run goes:

- **Chunks.** Chunk `i` holds bytes `[i × 256 KiB, (i + 1) × 256 KiB)`. The last chunk is
  written again as it grows, so an offset names its chunk with no index to read. Output is
  written out every second, and at once when a chunk's worth waits.
- **The cap is 16 MiB a run** (`RunsConfig::log_cap`), of masked output: a value straddling it
  was masked before the cut, so no part of it is kept (roll takes 64 KiB of raw output past the
  cap for that, then nothing more, and what the masker still held back goes unseen). Past it the
  log ends with a line saying `[roll: the log was cut here, at its cap of 16 MiB; the job went
  on, and the end of its output is in the run's summary]`, and `log.cut` is true. The job isn't
  stopped, and the summary still holds the last 3.5 KB of output (masked, then without the end
  of a value at its start, which the cut can split).
- **Read to its end.** A job's output is read until Docker has sent all of it, however fast the
  job printed: when the job ends, its stream is read to its end before its container is removed
  (removing it would end the stream with whatever Docker hadn't sent yet). That wait is bounded so
  a stuck daemon can't hold a runner: 60 s after the job exited, 10 s after roll killed it (its
  timeout, a person's cancel: what it printed up to the kill is kept), and 10 s with nothing
  coming. Docker sends a line at a time: a local daemon sent 2 million lines in 8.3 s under load,
  and the most a log takes (16 MiB and the 64 KiB past it) is about 1.3 million lines of ordinary
  length. Once the log is full the rest isn't read at all: the summary's end comes from Docker's
  copy of the output's last lines.
- **Incomplete.** A log that stops short of the job's output says so: `log.incomplete` is true,
  `log.short_why` says why, and the log ends with a line saying `[roll: the log stops short here:
  …]`. That's when Docker's stream broke or hadn't ended within the bound, the job's container
  went away while it ran, the runner couldn't read the output on the CLI or Fargate paths, or
  object storage refused the log's end after five tries. A log is never short without saying so.
- **Fargate** keeps a run's output in CloudWatch Logs: it's read once the task stopped, a page at
  a time from its start, until CloudWatch gives the same token back or the log is full (then the
  summary takes the last lines). A run that timed out on Fargate is stopped without being read:
  its log is empty and says so.
- **Readers** get only bytes already in object storage. A read is a byte range (at most 1 MiB),
  or the last `tail` bytes; a piece never splits a UTF-8 character, and `next` says where the
  next one starts.
- **Following.** `…/log/stream?offset=N` is an event stream: what's there from `N`, then each
  piece as it's written, then one `end` event with the run's status. A run still waiting to
  start is waited for, up to 5 minutes: then the stream ends with a `waiting` event and the
  client follows again (a run can wait behind others for longer, and the stream's slot isn't
  held for it). It counts against the event stream limits as `/events` does, and on a
  cluster it runs on the repo's owner, where the run is (a node that doesn't own the repo
  forwards it, streaming the answer as it comes: `roll-cluster`'s forward buffers only request
  bodies).

### Secrets

A check's secret values never reach a stored log, a stream or a summary. The runner gives them to
the run's log before the job starts (`RunLog::mask`, exactly once, `&[]` for a check without
secrets). Until then the log takes nothing: no output is held, written or served, so its writer
(which starts with the run) can't store anything before the values arrive. A run that ended
before its values were read (refused for its size, cancelled while it waited, the runner's
error) printed nothing, and its log ends empty. Output written before the values, or values
given twice, is a runner's bug: none of that output, nor any after it, is kept, and the run's
`log.incomplete` says so. Every byte passes through one masker (`code_control::ci::Masker`, the
same one the summary, roll previews' logs and traces use) before it's kept:

- each value, line by line, each line trimmed (a line of at least 6 characters; shorter values
  would mask ordinary words), so a stored trailing space or `\r` doesn't keep it unmasked;
- the value percent-encoded as `encodeURIComponent` encodes it, when that differs;
- the value's base64, standard and URL-safe, in each of the three alignments it can have inside a
  longer base64 text (an `Authorization: Basic` header), counting only the characters that don't
  depend on what's around it (at least 8).

Every match is found in one pass (Aho-Corasick), overlapping ones included, and overlapping
matches are masked as one span: a value that holds another (`DATABASE_URL` and the `PGPASSWORD`
in it) is masked whole, and two values that overlap in the output (`…abcdefgh` + `efghijklmn`)
leave nothing of either. A stream holds back its last raw bytes (the longest pattern but one),
and further back to the start of a span that reaches into them, until more output or the end
settles it: what's kept is byte for byte what masking the whole output at once gives, however it
was split into writes, flushes or chunks (`Masker::push` states why). A job printing values that
overlap without end is held back until it stops or reaches the log's cap: what's held is the
span's start, not its bytes, and each piece of output is scanned once with the look-back before
it, so a run's masking work is linear in what it wrote, whatever its values (`Scan`). Masking happens on the log's writer task, never under the
lock the runner's output reader takes. An error from the runner is masked too.

The values are the ones roll secrets resolved for the check's environment (`SecretEnv::for_repo`
answers resolved values: references, links and derived credentials as the job gets them), the
same values the job's environment holds.

Limits: a check's environment may hold at most 500 values to mask, none longer than 16 KiB, 64 KiB
in all (`MAX_VALUES`, `MAX_VALUE_BYTES`, `MAX_VALUES_BYTES`). They bound the masker's automaton
(its patterns are about twelve times the values' bytes) and its look-back (the longest pattern).
Past any of them the runner refuses the run before the job starts, as its spec's failure about
its secrets (`too_many_to_mask`): it never runs unmasked. Anything else masked with such values
(a summary, an error) is withheld whole.

What it doesn't cover:

- a value transformed any other way (hex, a different URL encoder's choice of characters,
  compressed, split by the job itself across lines, or printed a character at a time with
  something between);
- values shorter than 6 characters, and a line of a multi-line value shorter than 6 (a PEM's short
  last line stays as it is);
- base64 of a value of 6 or 7 bytes in every alignment: only the alignments with 8 characters
  that don't depend on their neighbours are patterns (one of the three, for such a value).

Those are the check's to keep out of its output, as on any CI. The other way round, each trimmed
line of a multi-line value is a pattern of its own, so a value's ordinary line (`-----END
PRIVATE KEY-----`) is masked wherever it's printed.

### Output is data

A fork's change (`trusted: false`) runs only on a head a writer approved (`approve-run`), and
then with the roll secrets environment its own `roll.toml` names (a protected one is always
refused): its log is masked like any run's. What it prints is its author's text, and any check's
output can hold anything:

- the API returns it as JSON strings; records of untrusted trees carry `outside: true`, so MCP's
  lockdown withholds their `summary` and log `text`;
- `roll code ci logs` prints it line by line through the CLI's log printer: colours kept, every
  other escape (titles, the clipboard, links, cursor moves) and control character dropped or
  shown as U+FFFD; `--json` escapes what a terminal would act on;
- the dashboard renders it as text, never HTML (`apps/dashboard/src/lib/ci-log.ts`): colours
  (SGR) onto a fixed set of classes, every other escape and control character dropped or shown as
  U+FFFD, bidi controls neutralised so a line can't reorder its neighbours, and links only where
  the text spells an `http(s)://` URL (`rel="noopener noreferrer nofollow"`). A run of an
  untrusted tree says it's an outside contributor's wherever it's shown.

## In the dashboard

- **A change's checks** (the change page): each roll CI check with its decision in words (ran,
  skipped and why, reused from run N, deferred to the queue, retried, rerun by someone), how it
  ended, warm or cold, how long, and its run. A failed one shows the end of its log inline. Writers
  get Cancel (a going run) and Rerun (an ended one) on a change's own runs; the API's refusals
  (409, 403 for a fork's head no writer approved, 422) are said in words.
- **The run page** (`/{owner}/{repo}/ci/{n}`): the record (what it was for, the decision, trusted
  or not, warm or cold and why, size, node, timings, cost) and the whole log,
  followed from a byte offset while the run goes (`waiting` follows again; `end` says when the log
  is incomplete or was cut, and roll's cut marker shows as roll's). Only the lines on screen are
  in the page, so a 16 MiB log stays fast. `#L12` (`#L12-L20`) links lines; search, copy and
  download take the whole log. The shared marks think while a run you're watching goes.
- **A repo's CI tab** (`/{owner}/{repo}/ci`): its runs, newest first, filtered by check, status,
  stage and change, paged as the API pages.
- **CI run time** on the owner's settings (`#ci-usage`, beside the reviewer's spend): each repo
  and check over a month, its time and price, and how much of the plan's free minutes this month
  has used; a runner with no rates is said plainly.

## Who may

- **Reading** runs, logs and streams follows who can read the repo: a private repo's logs are as
  private as its code. A public repo's runs are readable by anyone, a fork's untrusted ones too:
  their summaries were already on the public change, and (as on GitHub) people reviewing a pull
  request need to see why it failed. For an owner deciding to `approve-run` a fork's head on a
  public repo, this means up to 16 MiB of what that code prints is public: it runs with the
  environment its `roll.toml` names, masked as above, but anything the code derives from a
  secret in a way the masker doesn't know (hex, compressed, a character at a time) would be
  printed as it is. Approve only a head you'd let read that environment.
- **Cancel** and **rerun** are writers' (agent tokens included).
  - Only a change's own runs are cancelled this way: the merge queue's (a check it runs on a
    change's head for it included) stop when it's paused or the change is dequeued, and the
    default branch's run to their end (a cancelled run there would count against main).
  - A run waiting to start is cancelled too: it never starts and costs nothing.
  - A rerun is a run: it isn't skipped, reused or deferred, whatever the rules say, and its pass
    may be kept for reuse like any run's. Only a change's checks are rerun on request, on the
    change's current head. A fork's change runs again only while a writer's `approve-run` stands
    for its head: asking for a rerun approves nothing.
  - Both are in the repo's audit log (`ci_cancel`, `ci_rerun`).
- **Usage** is the owner's: those who manage it (not agent tokens).

A cancelled run's job is stopped by dropping it: its container (or task) is removed and its room
on the node is given back before the record says it's cancelled.

## Metering

One price (docs/billing.md, "CI prices"): **$0.0006 per vCPU-minute**, $0.0012 a minute for 2 vCPU
and 8 GB. Each vCPU comes with 4 GB of memory; a check that asks for more memory than its vCPUs come
with pays for the vCPUs that memory comes with (`roll_billing::ci::billed_millicpus`). It's by the
millisecond, with no fee to start and no minimum, whatever machine of roll's it ran on.

A run is charged for its **preparing and running time** (not the wait for room) at its size (`cpus`,
`memory` in `roll.toml`). Each plan has free minutes a month, counted as a 2 vCPU check's, and how
many vCPUs its checks run at once ([ci-hosted.md](ci-hosted.md), "How many"). On a plan that stops at
what it includes, a check past the free minutes doesn't run and says so (`whose: "plan"`).

roll billing hears of a repo's time in blocks of ten minutes, never a row per run
(`Code::ci_feed`). What has run and isn't reported yet counts toward the plan's limits at once.

A server that bills nobody shows prices all the same where the operator says what its machines cost
(`ROLL_CODE_RUNNER_RATES`, `vcpu=USD,memory_gb=USD` an hour; built in for Fargate in us-east-1 and
eu-west-1). **Without it a Docker node's runs cost nothing**, and say so on each run (`cost.free`). A
run on the owner's own runner ([ci-runners.md](ci-runners.md)) is never charged. What a run costs roll
is kept for the operator (`ci_runs.cost_nanos`) and is in no answer.

What's charged:

- **A job that ran** is charged to the owner: `price`.
- **Skipped, reused, tested-tree, deferred, blocked and removed** checks didn't run: free, as
  `not_run`.
- **A run roll couldn't do** (roll's failure: the daemon, a registry outage, its secrets
  service) isn't charged; what it cost is roll's (`charged_to: "roll"`).
- **A probe** (roll running a check on the base to decide whether a batch's failure is the
  change's) is roll's cost, never the change author's.
- **A check its roll.toml can't run** (no such image) ran nothing: free.
- **A run stopped before it ended** (a person's cancel, the check's own timeout, the merge
  queue's timeout, which the repo's `roll.toml` sets) is charged for the time its job had: from
  when it started preparing to when it stopped. Its record says who stopped it.
- **A run roll lost** (its node restarted or the repo moved before it ended) and one cancelled
  before it started cost nothing.
- **A run on the owner's own runner** costs nothing from roll, and its record says so
  (`cost.free`, and `runner: {class: "self", id, name}`); usage counts it as a free run.

Each free run's record says why as a kind as well as in words (`cost.free_kind`: `no_rates`,
`roll`, `probe`, `unrunnable`, `stopped`, `not_run`, `lost`, `own_runner`), and usage counts the
free runs by it (`free`: no rates, roll's failure, a probe, an unrunnable `roll.toml`, stopped
before it started, the owner's own runner; usage from before roll kept why is `unrecorded`).
Skipped and reused checks are `not_run`, counted apart.
- **The wait for room and the image pull** are never charged: the meter starts once the run has
  its room (on Docker the image is pulled before that) and its secrets.

**What a job can't make free.** A run is free only when it never started, or roll failed or
lost it; nothing a job does from inside its container ends that way:

| What the job does | What the runner reports | Charged |
|---|---|---|
| exits with any code, kills its own processes, signals its init (Docker's `--init`: the init passes the signal on and exits with its child's code) | `Exited(code)` | yes |
| runs out of memory | `OutOfMemory` (the container's own cgroup event) | yes |
| fills its disk | its own failure, `Exited(code)` | yes |
| runs past its timeout | `TimedOut` (only while it was still running) | yes |
| closes or floods its output | the end comes from Docker's wait, never from the log stream: as above | yes |
| is cancelled, or roll stops waiting for it | `cancelled` | yes, its time |

On Docker the runner reports roll's failure only when the container was removed under it (by
Docker or roll), or Docker's wait or state call failed; on the CLI path only when the container
never started. On Fargate a run container with no exit code (a task ECS stopped for its own
reasons) is roll's: whether a job can bring that about (exhausting ephemeral storage, for one)
isn't verified here, and would be a run that costs the owner nothing.

Usage per owner and per repo over a month (`GET /v1/code/owners/{owner}/ci/usage`,
`…/repos/{owner}/{repo}/ci/usage`, MCP `get_ci_usage`, `roll code ci usage`) has each repo and
check, and totals: runs charged, not run, free, preparing, running and billed time, and the
price in nano-dollars (exact) and in dollars to the micro-dollar. An owner's also has its `plan`: the
free minutes, how many this month has used, and the vCPUs its checks run at once. Totals are sums in
nano-dollars, so a run of a few hundred milliseconds counts: 2 vCPU for 300 ms is 6,000 nano-dollars.

## What's not here yet

- Rerunning the default branch's or the merge queue's checks on request: they run again with the
  branch's next landing, or when the change is queued again.
- Masking beyond the forms above (hex, other encoders).
