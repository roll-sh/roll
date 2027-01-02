# roll code — architecture

**Keep the code rolling.**

roll code is source control built for agents. A repository either lives natively on roll
(`git clone https://roll.sh/<owner>/<repo>.git`, viewable at `https://roll.sh/<owner>/<repo>`)
or is connected to a GitHub repository. Either
way, agents work through roll: they claim work items, read and write code through an API (no
checkout needed), land changes at tens of thousands of merges per day, and get a serverless
preview with branched Postgres and Redis for every change. Everything is Rust.

The design follows Anthropic's Scion ("Redesigning source control", 2026-10), which is built on
the ideas of Piper and Mononoke/Bonsai, and adapts it to a multi-tenant serverless product:

- **Clients are online.** The server owns history, merging and rebasing. Clients are thin.
- **Source control as a service.** Every client operation is also an HTTP call, so most agents
  never materialize a repository.
- **Landing costs O(size of the change), never O(size of the repo).** The lander works on
  changesets. Derived clone packs are built independently in the background.
- **Git is an interop format, not the storage format.** `git clone/fetch/push` and the GitHub
  mirror are served from data that is derived from changesets.

## Shape

```
  agents (HTTP API, MCP)   git clients (smart HTTP)    GitHub (App: webhooks, mirror push)
            │                        │                               │
            └───────────────┬────────┴───────────────────────────────┘
                            │
                ┌───────────┴────────────┐
                │ code-control            │ repos, changes, work items, checks, previews,
                │  HTTP API /v1/code      │ events (SSE), GitHub sync, git routes
                └───┬──────────┬──────────┘
                    │          │
        ┌───────────┴──┐   ┌───┴───────────┐    ┌──────────────────────┐
        │ code-store    │   │ code-git      │    │ code-github          │
        │ changesets,   │   │ pkt-line,     │    │ App JWT, tokens,     │
        │ lander, git   │   │ packs, smart  │    │ webhooks, REST       │
        │ derivation    │   │ HTTP srv+cli  │    │ client, event mapping│
        └───┬──────┬────┘   └───────────────┘    └──────────────────────┘
            │      │
     SQLite or Postgres meta   pg_storage::Objects (S3 or local dir): blobs
```

Previews and checks run as containers through an `Isolation` (`code-preview`): the `docker` CLI
on this host, or a Fargate task per run on roll cloud's fleet (`ROLL_CODE_RUNNER=fargate`;
docs/cloud/README.md, "Isolated work").
Previews branch the repository's linked roll Postgres project and roll Redis database.

## Crates

| crate          | owns                                                                                   | network I/O |
| -------------- | -------------------------------------------------------------------------------------- | ----------- |
| `code-store`   | data model, SQLite metadata, blob store, git object derivation, lander, 3-way merge, reads, materialize | object storage only |
| `code-git`     | git wire protocol: pkt-line, pack read (with deltas) and write, smart HTTP server (upload-pack v2, receive-pack) and client (fetch for import, push for mirror). Generic over a `GitBackend` trait. | HTTP client |
| `code-github`  | GitHub App auth (RS256 JWT, installation tokens), webhook verification, REST client, mapping GitHub events to roll records | HTTP client |
| `code-forge`   | the other git hosts behind one `Forge` trait: GitLab, Bitbucket Cloud, Gitea/Forgejo and Azure DevOps REST clients, webhook verification, host-neutral drafts ([hosts/](hosts/)) | HTTP client (handed in) |
| `code-control` | control plane: repos, changes, work items, checks, previews, events, API router; adapts `code-store` to `code-git::GitBackend` | yes |

`rolld` mounts `code_control::api::router`. `roll code …` (roll-cli) and `/dashboard/code` both
use the HTTP API.


## Namespaces and public URLs

Every repository has a full name, `<owner>/<repo>`, exactly as on GitHub.

- **Owners** are users or organisations and share one global namespace. Owner names:
  - are 1–39 characters of `[a-z0-9-]`
  - can't start or end with `-` or contain `--`
  - are case-insensitive, stored lowercase, and first come, first served
  - can't be reserved words: every top-level route of roll.sh (`dashboard`, `api`, `docs`,
    `login`, `new`, `settings`, `explore`, `pricing`, …) is reserved, see
    `code_control::names::RESERVED`. roll's own names (`roll`, `rollsh`, `roll-sh`,
    `names::ROLL_OWN`) are the exception: the operator's org takes one, and the others redirect to it
  - can be checked live with `GET /v1/code/names/{name}`
- **Repo names**:
  - are 1–100 characters of `[A-Za-z0-9._-]`
  - aren't `.` or `..`, and don't end in `.git`
  - are unique case-insensitively within their owner
  - keep their display case
- **Renames** keep a redirect from the old full name, as GitHub does, until the old name is
  reused.
- **Visibility**:
  - A `public` repo is readable by anyone at `roll.sh/<owner>/<repo>` and over git.
  - A `private` repo needs a token.
  - Writes always need a token. Over git, the token is the password and any username works.
- **Public URLs** on roll.sh are served by the dashboard app (TanStack Start):
  ```
  roll.sh/<owner>[?tab=…]                          profile: overview, repositories, projects, people, settings
  roll.sh/<owner>/<repo>                           README, files, live landing feed
  roll.sh/<owner>/<repo>/tree/<rev>/<path>         directory
  roll.sh/<owner>/<repo>/blob/<rev>/<path>         file (highlighted)
  roll.sh/<owner>/<repo>/commits/<rev>             first-parent log
  roll.sh/<owner>/<repo>/changeset/<id>            changeset + diff
  roll.sh/<owner>/<repo>/changes[/<id>]            changes (≈ PRs)
  roll.sh/<owner>/<repo>/work                      work items (≈ issues)
  roll.sh/<owner>/<repo>/queue                     merge queue (queue repos)
  roll.sh/<owner>/<repo>/search                    code search
  roll.sh/<owner>/<repo>/settings                  settings, webhooks, hosts (writers)
  roll.sh/<owner>/<repo>.git/…                     git smart HTTP (rewritten to rolld /git/…)
  ```
  These are the only repo pages: everyone reads public repos there, and someone signed in sees
  the private ones they can read (looked up in their browser with their session, since the
  server renders as nobody) and gets their actions in the same pages. They use the whole screen,
  with no dashboard sidebar. `/dashboard/code` lists your repositories and links here.
- **Status codes**: a missing owner or repo answers a real 404, and a renamed repo answers a 308
  to its new name with the rest of the path kept. The route loaders look the owner, repo or
  share up before anything renders (`apps/dashboard/src/lib/public-pages.ts`), so the status goes
  out with the page.

## Data model (`code-store`)

### Objects and ids

- **Blob**: file content. Its id is the git blob id (SHA-1 of `blob <len>\0<content>`), so git
  imports dedupe and git serving needs no translation. Stored zstd-compressed in object storage
  at `code/<repo_id>/b/<id[0..2]>/<id>`. Blobs are uploaded when a changeset is created, never
  during landing. Opened with `pg_storage::Objects::new_durable`, a local directory fsyncs each
  blob, and the directories it creates, before the write returns. That way a blob the metadata
  references survives power loss. `Objects::new` doesn't fsync. S3 writes are durable when they
  return, so S3 behaves the same either way.
- **Changeset** (Bonsai): the canonical unit of history.
  ```
  Changeset {
      parents: Vec<ChangesetId>,          // first parent is the mainline
      author, committer: Signature,       // raw git identity line incl. timestamp + tz
      message: Bytes,                     // exact bytes
      extra: Vec<(String, Bytes)>,        // gpgsig, encoding, mergetag … for byte-exact git round-trip
      files: BTreeMap<Path, FileChange>,  // relative to the FIRST parent only
  }
  FileChange = Modify { blob, mode: Regular|Executable|Symlink|Gitlink } | Delete
  ```
  `ChangesetId` = SHA-256 of a canonical binary encoding (shown as `cs_` + 12 hex chars,
  addressable by any unique prefix). A changeset never points at a full tree, which keeps
  creating it O(change).
- **Generation**: `max(parent generations) + 1`, stored with each changeset. Plus a skip-list
  pointer for O(log n) ancestry queries.

### Derived data

Derived data is computed from a changeset and its parents' derived data, recursively, eagerly
on refs and lazily elsewhere. Clients never see the internals.

- **git**: the git tree (incrementally, from the first parent's tree: only the trees on paths
  that changed are rewritten) and the git commit. Mapping tables go both ways
  (changeset ↔ git commit). Imports from git round-trip byte-exactly. That's required so the
  GitHub mirror stays fast-forward.
- **path index**: for each ref, `path → generation that last changed it`. It makes the land
  conflict check O(files in the change).
- **path history** (log of a file) and **blame** are computed lazily and cached. Blame
  (`Store::blame`) walks the first-parent changesets that touch the path and diffs each against
  its first parent (`git blame --first-parent`). It stops after 2,000 such changesets and says
  so (`complete: false`). The result is cached per (head, path).

### Metadata

`code_sql::Db` (`crates/code-sql`): SQLite (`<home>/code/code.db`, WAL mode) on one node, or a
Postgres schema shared by every node of a cluster (`Store::open_db`, docs/code/cluster.md). It
holds repos' storage records, changesets, git mapping, git trees (small, hot), which blobs a repo
has (and their sizes), annotated tags, refs, the path index, per-minute landing counts and the
land log. The schema is one SQLite definition (`code-store/src/db.rs`) that code-sql translates
for Postgres. A ref update is a compare-and-swap on one row: its head, version and path-index
floor. On SQLite there's one writer connection and a pool of reader connections, so reads don't
queue behind writes.

**Durability.** Every write is durable when `Db::write` returns, so nothing is acknowledged or
published before it is. Postgres commits synchronously. SQLite commits with
`synchronous=NORMAL`, appending to the WAL without an fsync, and then waits for a group-committed
`fdatasync` of the WAL past its commit (`code-sql/src/durable.rs`): one covers every commit made
before it started, from any writer, and it runs outside the writer's lock. Checkpoints run on a
background thread with its own connection every 50 ms, so their fsyncs never happen inside a
commit that holds the writer lock; the writer only checkpoints itself past 8,192 WAL pages, as a
backstop. Blobs are as durable as the object store: S3 is, but the local directory store doesn't
fsync.

**The land log** is read by sequence number, so numbers must become visible in order. With one
SQLite writer they do. On Postgres, concurrent transactions take numbers in one order and can
commit in another, so a landing's transaction takes a transaction-scoped advisory lock (one per
schema) right before appending, as its last statements: whoever takes a later number commits
later, and a reader paging by `seq` never skips a row.

Paths are UTF-8. An import rejects a tree with a non-UTF-8 file name. A commit whose bytes
don't come back from derivation (unusual header order, legacy tree modes such as `100664`) keeps
them verbatim in the changeset (`git_raw`). Its trees are stored as imported, so serving stays
exact.

## Landing: how 40,000 merges a day work

40k merges per day averages 0.46 merges per second. Busy hours might reach 5–20 per second.
That's easy as long as landing touches only metadata and costs O(files in the change).

Each `(repo, ref)` has one **lander** task. It's an in-process actor fed by an mpsc channel.
The critical section is short and does no I/O except one transaction per batch. CI is
never inside it.

For each batch the lander drains up to N queued requests. For each request, with change `C`
based on `B` and the ref at `H`:

1. **Overlap**: the files of `C` whose path index entry on the ref is newer than `gen(B)`.
   Only a base on the ref's first-parent chain, at or above the index's floor, can use the
   index. Any other base compares the entries at `B` and `H` directly. Generations on a merged
   side branch say nothing about what the mainline changed. A non-fast-forward ref move resets
   the index and raises the floor.
2. **No overlap** (the common case): rebase trivially. The new changeset gets parent `H` and
   the same file changes. Nothing is read.
3. **Overlap**: a 3-way merge per file (base at `B`, ours, theirs at `H`). It reads three blobs
   and writes the merged blob. If any file conflicts (content, delete/modify, mode,
   file/directory), the request is rejected with the conflicting paths and the current head,
   so the agent can fix it and retry.
4. The lander derives the git tree and commit incrementally and advances the in-memory head
   and path index.

The lander also handles these cases:

- A change whose base is the head fast-forwards: the change itself becomes the head.
- For a stack, the first-parent chain down to the ref is rebased in order, up to 256 changesets.
- Merge commits can only fast-forward. A merge that needs a rebase is rejected.
- A rebase drops `gpgsig` and `mergetag` headers.
- Merged blobs are uploaded together before the batch commits.

At the end of the batch, one transaction CASes the ref from the batch's starting head (head,
version and path-index floor) and writes the changesets, trees, mappings, path index rows and land
log. On Postgres that's four round trips: `BEGIN`, the CAS, one pipeline of multi-row inserts,
`COMMIT`; the path index entries a batch needs are read up front, a few queries per batch. If the
CAS fails because another lander moved the ref (another node, while a repo's lease changes
hands), the batch is rebuilt on the new head and committed again. If the database can't say
whether the commit happened (`CommitUnknown`), the lander asks (`pg_xact_status`, else the ref)
before anyone hears back. Waiters get their results,
and events go out on the repo's broadcast channel, which feeds the dashboard landing feed and SSE.

On a laptop the target is >1,000 merges per second, which means 40,000 merges in under a
minute. `crates/code-store/tests/throughput.rs` measures it with hot-file overlap: 64
concurrent agents, about 9% of changes needing a 3-way merge. Run it with
`CODE_THROUGHPUT_N=40000 cargo test --release -p code-store --test throughput -- --nocapture`.

Measured on 2026-10-22 on a 16-core Linux host that other builds were also using (load 6–11),
with local object storage, 40,000 changes each, the old and new store run alternately:

| where the store lives | merges per second | before (no fsync, inline checkpoints) |
| --------------------- | ----------------- | ------------------------------------- |
| tmpfs                 | 883–911           | 668–806                               |
| real disk (SATA SSD, RAID 0) | 448–496    | 314–365                               |

Every one of these landings was fsynced before it was acknowledged; the "before" ones weren't.
Moving checkpoints off the writer's lock gained more than the group-commit fsync costs. An earlier
run on an idle 18-core host reached ~1,650 merges/s on tmpfs; this host was shared, so compare
the columns with each other, not with that.

The single SQLite writer is the limit. Agents creating changesets compete with the lander for it.

On Postgres there's no single writer: agents' changesets and the lander's batches commit in
parallel. Measured on 2026-10-24 on the same host (load 17–30), 40,000 changes each, runs
interleaved:

| metadata in | merges per second | the same before the port to code-sql |
| ----------- | ----------------- | ------------------------------------ |
| SQLite, tmpfs | 708–781 | 735–778 |
| SQLite, real disk | 639 | 672 |
| Postgres 18, fsync off | 1,356 | |
| Postgres 18, durable (fsync on, Docker on the same disk) | 1,234–1,297 | |

Every landing was committed durably before it was acknowledged. At load 35–60 every
configuration fell to 380–570 merges/s.

Several nodes: the ref CAS keeps correctness, and each repo's lease (docs/code/cluster.md)
picks the one node that runs its landers, so batching still works; every repo request is
forwarded to that node.

### Gating: post-merge or the merge queue

A repo's `land_policy` picks one of two ways to keep the default branch healthy:

- **`post_merge`** (the default, like Scion): land as soon as there's no textual conflict, then
  run checks on the default branch continuously; landings during a run coalesce into one more
  run on the latest head. When checks fail, roll bisects from the last green head to find the
  changeset that broke them, opens one P0 `broken-main` work item, and opens a revert change.
  With `[main] auto_revert = true` the revert lands right away; otherwise an agent claims the
  item and lands the revert or fixes forward. `[main] every` spaces the runs out: landings in
  between share the next one, which bisects them if it fails. A red main never waits. A deploy with
  "wait for CI" waits for that run too.
- **`queue`**: nothing lands on the default branch untested. See [Merge queue](#merge-queue).

## Merge queue

With `land_policy = "queue"`, every way of landing on the default branch goes through the queue:
`POST …/land` and `POST /changes/{id}/land` answer `202 {status: "queued", position, queue_id,
change}`. A `git push` to the default branch (or `refs/land/<default>`) is rejected with
`queued as change #N (position P)` plus `remote:` lines that say how to watch it, because the
ref only moves once the change is tested. Other branches and refs aren't affected. An admin can
pass `bypass: true` to land directly; every bypass is written to the repo's audit log
(`GET …/audit`).

**Order.** Entries wait in two lanes, `urgent` before `normal`, FIFO within a lane. The batch
being tested is always first. Re-queueing a change puts it at the back of its lane.

**Batches** (`crates/code-control/src/queue.rs`). Each repo has one worker, with one batch in
flight (speculative depth 1):

1. It takes up to `batch_size` waiting changes. Any that stopped being mergeable (see
   blockers below) are ejected with the reason.
2. It rebases them one after another onto the default branch's head on a scratch ref,
   `refs/roll/queue`, with the lander's usual merge semantics. A change that conflicts with the
   ones ahead of it is ejected right away, with its paths, and the batch goes on without it.
   Refs under `refs/roll/` are internal: never listed, never counted as merges, never published.
3. It runs the queue's checks once, on the tip: `[queue] checks`, or every check `roll.toml`
   declares. A check only counts against the batch if it passes on the head the batch was built
   on. So a check that's already red doesn't eject everyone, and its fix still gets through.
4. **Green**: the whole batch lands with one compare-and-swap (`Store::advance`, which counts
   and publishes every changeset as its own landing). The tip becomes the repo's last green
   head.
5. **Red**: it bisects. Every prefix of the chain is already a rebased tree, so it tests the
   midpoints to find the first change that breaks a check. The changes before it land, it's
   ejected with the failing checks and their output, and the rest go back in line, keeping their
   places. Two culprits in a batch are found one after the other.

The batch size adapts: halved after a red batch, doubled after a green one, never above
`batch_size`. Dequeueing, revising or closing a change in the batch makes the worker throw the
batch away and rebuild it. Just before landing, every change is checked again: still queued, at
the head that was tested, and still mergeable (a required check that went red meanwhile sends
the batch back in line, and the change is ejected when it's rebuilt). If the default branch
moves under a batch (an admin bypass), the compare-and-swap fails and the batch is rebuilt on
the new head. Pausing stops new batches; the one being tested finishes. A step that fails (the
runner erroring, say) puts the batch back in line and is retried with a growing delay.

**Restarts.** Queue state lives in control.db. When a new process starts (`Code::start_queues`,
called once the runner is plugged in), batches that were being tested go back in line and are
tested again. Entries that were `landing` are checked against the default branch: if their tip
is there, they landed; otherwise they go back in line.

**Blockers.** `Code::mergeable(change)` returns every reason a change can't be queued or land
yet, as `{kind, message}`. Every landing rule adds blockers there. Today they are:

- `state`: it already landed, or it's closed.
- `draft`: it's a draft (`PATCH /changes/{id} {draft}`).
- `untrusted`: it came from someone without write access (a fork's pull request). A writer
  approves running its current head with `POST /changes/{id}/approve-run`; a new revision needs
  approving again.
- `checks`: the change's own checks haven't all passed. That's the repo's `required_checks`
  (any source, external CI included) plus, with `[queue] require_change_checks`, the queue's
  checks.
- `secret_leak`: it adds the value of a secret roll secrets holds for the repo's project.
- `secret_unstored`: with `[secrets] unstored_credentials = "block"`, it adds a credential roll
  secrets doesn't hold (an AWS, GitHub, Stripe… key; not a placeholder, not in
  `.roll/secrets-allow`). Without it, the same finding is a notice on the change, and so is one
  its provider said is revoked or invalid (docs/secrets.md, "Is it live?"). Both are
  docs/secrets.md's, and an admin `bypass` lands over them (audited).

Settings always come from `roll.toml` on the default branch's head, never from the change being
landed, so a change can't loosen the rules it's checked against.

```toml
[queue]
checks = ["test", "lint"]    # what a batch must pass (default: every [checks.*])
batch_size = 8               # most changes tested together, 1-64 (default 8)
timeout = 3600               # seconds a batch may test for (default 3600)
require_change_checks = true # a change's own checks must pass before it's queued

[main]
auto_revert = true           # post_merge repos: land the revert of whatever broke main
every = 600                  # at least 10 minutes between two runs on a green main (default 0)

[secrets]
unstored_credentials = "block" # a credential roll secrets doesn't hold blocks (default "warn": a notice)
```

**Throughput.** One batch tests up to `batch_size` changes at once, so the queue lands as many
changes per test run as the batch holds. `tests/queue.rs` puts 2,000 changes through it, with
2% of them breaking a check and a fake runner. Every other change lands exactly once, in queue
order, on a linear default branch. In a debug build this takes about a minute, at around 35
merges per second; most of the time goes into writing the tree out for each test run.

## Changes, work items, checks, previews (`code-control`)

- **Change** (≈ a PR): `chg_…`. It has a title, a body, an author (agent or human), a base, a head
  changeset (the tip of a stack), revisions, a state (`open | queued | landed | conflict | closed`),
  checks, a preview, an optional work item and an optional `github_pr`.
- **Work item** (≈ an issue): `wi_…`. It has a title, body, labels, priority, a source
  (`native` | `github#123`) and a state (`open | claimed | review | done | closed`). Agents
  `claim` the highest-priority open item and hold a lease, which they keep alive with
  heartbeats. The lease expires back to `open`. That's queue semantics, so many agents can pull
  work safely.
- **Checks** (`crates/code-preview`): runner checks come from `roll.toml`.
  - Each check runs as `sh -c <run>` in its own container (a Docker container here, a Fargate
    task on the fleet). The tree is copied in, never bind-mounted, and the container gets
    memory, CPU and process limits and a timeout. The
    timeout covers the run, not creating the container (pulling its image has its own 10
    minutes), so a timeout can never leave a container behind that appeared after removal.
  - The tail of the output becomes the check's summary.
  - Every new head of an open change runs the checks. A result for a head the change has
    already moved past is dropped.
  - Post-merge: landings on the default branch run the checks on the new head. Landings that
    arrive during a run coalesce into one more run on the latest head.
  - A failure opens one P0 `broken-main` work item. It closes itself when checks pass again,
    unless an agent has claimed it.
  - At most `--code-runner-concurrency` checks run at once (default 2).
  - A check that never started says so in its summary: "roll couldn't run this check: …" when
    it's roll's side, "this check can't run: …" when it's the check's own table (see "The seam").
  - External checks are reported through the API.
- **Previews**: `roll.toml` `[preview]` sets an image, a command and a port, and optionally a
  roll Postgres project and a roll Redis database to branch.
  - Every change gets a preview record and a URL, `http://chg-<id>.<preview domain>`, served
    on the API port.
  - The first request branches the data as `preview/<change>` and starts the container. The
    request is held for up to 60 s; after that the visitor gets a "starting" page that
    refreshes.
  - The data branches are injected as `DATABASE_URL` / `REDIS_URL`, plus `PORT`,
    `ROLL_REPO`, `ROLL_CHANGE` and `ROLL_CHANGESET`.
  - After 10 minutes without requests the container stops. The data branches stay until the
    change lands or closes; then the preview and its branches are deleted.
  - `RollData` branches a database, or uses a branch it finds again, only when `Homes` says the
    database is at home in a project that counts for the repo (rolld:
    `workspace::at_home_for`, by the repo's name or one it was renamed away from under the same
    owner). No answer is a no, and the preview says the same whatever the reason. A database with
    the preview's name that isn't a branch of the one `roll.toml` names is left alone.
  - A preview's own branch goes with it wherever its database is at home by then: the preview's
    record says what it's a branch of.
  - `auto = false` creates previews only on request (`POST /changes/{id}/preview`).

```toml
# roll.toml
[checks.test]
image = "rust:1"
run = "cargo test"
timeout = 900          # seconds (default 600, max 3600)
memory = 2048          # MiB (default 1024); cpus = 1.0; env = { KEY = "value" }

[preview]
image = "node:22"
build = "pnpm i && pnpm build"  # before run (optional): once per revision in a project's previews (docs/previews.md)
run = "pnpm start --port $PORT"
port = 3000
postgres = "prj_…"     # roll Postgres project to branch, at home in a project of the repo's
redis = "rdb_…"        # roll Redis database to branch, the same
auto = true            # a preview for every change (default); they cost nothing until visited
```

### The seam

`code-control` decides what runs and when; `code-preview` runs it. Between them
(`code-control/src/ext.rs`):

- `Runner::plan(repo, &Tree)` and `Runner::run(repo, change, &Tree, check) -> Ran`.
- A `Tree` is a changeset of a repo, its `Stage` (`Change`: a change's head; `Landing`: queue
  batch tips, their baselines and bisects, post-merge runs and culprit finding) and `trusted`.
  `trusted` is set from the change records at every call site and never defaults to true: a
  change's own `trusted && !outside`; a batch tip or bisect step only when every change in it is;
  the default branch's own history always.
- A runner reads files from the store (`Tree::read`) and leases a work tree (`Tree::checkout`)
  only while it copies it into its container, never while the check runs.
- `Ran` is the check as it ended, its `Timings` (queued, sync, run, first output) and a
  `RunOutcome`: `Ran` when the job's process started (its exit code, timeout or out-of-memory kill
  are the tree's), else `CouldntRun { cause, about }`.
- The runner reports facts. `about` (`Image`, `Secrets`, `Size`, `Table`) names the part of the
  check's own table the failure concerns, and then `cause` is `Spec`; everything else is `Roll`.
  The caller, which has the default branch's table, may downgrade a `Spec` to `Roll` when that
  part of the table is the same on the default branch (the tree didn't introduce it).
- Errors are typed, never matched from free text a tree can word: Docker's start state
  (`StartedAt`, `State.Error`), ECS's stop reasons, roll secrets' `Refused`. Docker's own fixed
  `docker pull` messages are the one exception (`docker::image_refused`, each phrase holding a
  space no image reference can).

## Agents, integrations and work trees

- **MCP** (`code-control/src/mcp.rs`, [mcp.md](mcp.md)): `/v1/code/mcp` is an MCP server
  (Streamable HTTP, JSON-RPC 2.0) with 22 tools: search, read, tree, log, blame, changesets,
  compare, changes, land, work items, comments, reviews, the queue and roll's reviewer.
  - Each tool is a request to the HTTP API router with the caller's own headers, so authorization
    and response shapes are exactly the routes'.
  - Sessions are bound to the token that started them, and browser `Origin`s are limited to roll's
    own.
- **Webhooks and commit statuses** (`code-control/src/webhooks.rs`):
  - Writers register URLs for any of the event-feed events, plus `ping`. Deliveries share the review
    apps' queue: signed, retried, logged, redeliverable and SSRF-guarded.
  - External CI (TeamCity, Jenkins, Buildkite, GitHub Actions-style runners) posts GitHub-shaped
    commit statuses by git commit. Each status becomes a check on the open changes at that head, so
    it gates the merge queue's `required_checks` like roll's own runner. The combined state per
    commit is readable back.
- **`@roll` on GitHub:** commands in a pull request's conversation (`issue_comment`) and in inline
  review comments run like native ones. They run only for users GitHub reports as `admin`,
  `maintain` or `write` (the collaborator permission API); everyone else is treated as a reader.
- **Search at any revision:** the index follows the default branch. `/search?rev=` searches the
  files that differ between the default head and `rev` directly at `rev`, and lets the index
  answer for the rest.
- **Work trees** (`code-control/src/checkout.rs`):
  - The merge queue and the checks runner lease one of up to 4 persistent trees per repo
    (`<home>/code/worktrees/<repo>/<n>`) while a job copies it (a check's tree is free again
    before the check runs).
  - A tree moves to the job's changeset by applying the diff from where it was
    (`Store::checkout_delta`). That's O(files changed), not O(repo), which is what makes testing a
    new batch tip cheap.
  - Any error, or a tree this process hasn't written yet, means a fresh `materialize`.
  - When all 4 trees are busy, the job gets a throwaway checkout.
  - Runners copy trees into their containers, so nothing writes into a leased tree.
  - On the 2,000-change queue test (2% culprits, batch size 8), the queue went from 25 to 74–124
    merges/s (two runs on a shared machine).

## Connected repositories

When a user creates a repository, they choose **Create on roll** (native), **Connect GitHub**
(roll's GitHub App), or connect another host: GitLab, Bitbucket, Gitea or Forgejo, Azure DevOps
with an owner's own credentials, or any git remote ([hosts.md](hosts.md)). Setting up the App is
described in [github-app.md](github-app.md).

Every host follows the rules below; they're written for GitHub, where roll first did this, and
the differences for the others are at the end. The host-neutral parts (ingesting pushes, merge
requests and issues; the mirror loop) are `crates/code-control/src/hosts/` (`ingest.rs`,
`mirror.rs`), which GitHub's App (`crates/code-control/src/github/`) uses too; when to push is
`code_forge::Mirror`.

- **Import**:
  - roll fetches every branch and tag over git with the installation token, then ingests them
    into changesets in chunks, parents first, with progress in `Repo.import`.
  - A history is never fetched in one pack (`code_git::History`): the commits alone first
    (`filter tree:0`), then the missing ones in batches of about 128 MiB unpacked, each `want`ing
    its commits with `have`s at its edge, and stored before the next. Memory stays bounded however
    big the history is, and an import that stopped (a failure, a restart, a takeover) goes on
    from what's stored. A failed one is retried with `POST /v1/code/repos/{owner}/{repo}/import`
    (Retry import), and its `import.error` says why, whole.
  - The round-trip is byte-exact, so commit ids match GitHub's.
  - Then open issues become work items and open PRs become changes.
  - The default branch comes from GitHub. Visibility follows GitHub unless the request sets it.
- **roll is the landing authority.** GitHub's merge APIs can't sustain this volume, because of
  content-creation secondary rate limits. So roll lands, and the mirror (`github/mirror.rs`,
  decided by `code_github::Mirror`) pushes the default branch to GitHub:
  - one fast-forward push carries every commit since the last one
  - it debounces 2 s and pushes at least every 10 s while landings keep coming
  - 200 landings take a handful of pushes
  - `Repo.github.mirror` reports `ok | pending | error | paused`, `behind` and the last push
  - Recommended: branch protection on `main` that allows only the roll App to push.
- **Inbound** (webhooks):
  - Verified with `X-Hub-Signature-256` and deduplicated by `X-GitHub-Delivery`. A failed
    delivery can be redelivered.
  - A delivery is at most 25 MiB and has 15 seconds to arrive. It's read as the node has room for
    it (`intake.rs`, other hosts' too): one that finds none in that time gets a 503, and comes
    again as below. Those of up to 1 MiB don't wait for longer ones.
  - Pushes to other branches update the branch and open or revise its change. Deleting a
    branch closes its change, unless a PR owns it. Tags follow GitHub's.
  - PRs become changes. A same-repo PR adopts its branch's change. A PR into another branch
    than the default one is a change with its `base_branch` kept, which roll never lands
    (GitHub merges it) and which follows its PR when it's retargeted ([hosts.md](hosts.md),
    "Merge requests into another branch"). Title,
    body and draft follow the PR (`edited`, `ready_for_review`, `converted_to_draft`); a PR
    going back to draft takes its change out of the merge queue.
  - A PR from a fork becomes an untrusted change (`trusted: false`). Its author has no write
    access, so roll doesn't run its checks or start its preview on its own: both run the PR's
    code with the repo's data. A writer can still start a preview.
  - A PR closed on GitHub closes the change; reopening it reopens the change. One merged on
    GitHub marks it landed, and the push brings the commits. Either way the change leaves the
    merge queue.
  - Issues create, update and close work items.
    - Labels `P0`–`P3` set the priority.
    - Reopening puts the item back in the queue.
    - Comments on issues are ignored. `@roll` commands in a PR's conversation are run for
      writers (see [reviews.md](reviews.md)).
  - Uninstalling or suspending the App, or removing the repo from it, disconnects the repo and
    pauses the mirror. Reinstalling resumes it.
- **A direct push to the default branch on GitHub** is ingested as landed history:
  - When roll has nothing newer, it's a fast-forward.
  - When both sides moved, roll creates a merge whose first parent is roll's head and whose
    second is GitHub's commit. That keeps roll's mainline first-parent and lets GitHub
    fast-forward to it.
  - When both sides changed the same file, or history was rewritten, the mirror pauses with
    the paths in `mirror.error` until someone reconciles.
  - The mirror pushes only what contains GitHub's commit. It reads that right before each push,
    and looks at GitHub first when it starts with something to push (a restart, another node,
    another default branch). When roll can't read its own history, or doesn't have GitHub's commit
    yet, it waits and asks again.
  - roll's own mirror pushes coming back (`<slug>[bot]`) are ignored.
- **Outbound** (`github/notify.rs`, sent from the durable delivery queue, once each):
  - Landing a change from a PR comments with the landed commit and closes the PR. It's closed,
    not merged, because roll already put the commit on `main`.
  - Finishing a work item from an issue comments and closes the issue (`completed` or
    `not_planned`). Nothing goes back for state that came from GitHub.
  - Checks on a PR's change become one check run named `roll` on its head commit, and one more for
    each check that failed (every check has its own on a small change), many to a request
    (`github/checks.rs`, github-app.md "Checks"); reviews and threads made in roll are posted to
    the PR.
  - A branch pushed on GitHub to a repo on a roll secrets project gets a `roll secrets` check
    run (`github/push_scan.rs`): its new commits and the branch since its merge base are read
    for the project's values after the push, a value found is a leak, and the check fails
    (docs/secrets.md, "On GitHub.com: roll code's GitHub App").
  - All of it goes through the one delivery queue webhooks and review apps use
    (`review_deliveries`, target `gh_<repo id>`, `github/outbox.rs`), queued with the event:
    `Code::emit` queues it before it returns, and the state changes that promise their event
    (`webhooks::Promises`) promise it to GitHub too. Nothing is driven by the broadcast channel.
    A delivery names what to bring up to date (a change, an issue, a check, a review, a
    thread), and the repo's owner sends it, one at a time per repo, reading the state as it is
    then, so retries and reordering converge; marks in `github_marks` make the closes and
    reviews happen once.
  - **GitHub down**: a connection error, a 5xx or a timeout is retried with backoff (at most
    5 minutes apart) for as long as it takes; a rate limit (`retry-after`, `x-ratelimit-reset`,
    a secondary limit) is retried when GitHub said (the GitHub client is impatient inside the
    queue, so a worker never sleeps on it). Only a 4xx from GitHub counts towards giving up (8
    attempts). A long outage costs rows, not memory. The mirror's backoff is capped at 30 s, so
    a GitHub that comes back is caught up within about that, and a refused push re-reads
    GitHub's head.
- **Catching up** (roll was down; `github/catchup.rs`, `github/reconcile.rs`):
  - GitHub doesn't redeliver a failed webhook delivery on its own. On start and every 5 minutes
    one node (`Code::singleton("github-catchup")`) reads the App's delivery log
    (`GET /app/hook/deliveries`, JWT, cursor pages, back to its last look and within GitHub's
    three days) and asks for another attempt (`POST /app/hook/deliveries/{id}/attempts`) of each
    delivery no attempt got through and roll hasn't recorded (by `X-GitHub-Delivery`): at most 5
    times each, and not again while the last asked-for attempt hasn't shown up. The redelivery
    arrives as an ordinary webhook.
  - For anything older, or missing from the log, each connected repo's owner reconciles when it
    takes the repo (a restart, a handoff) and every 10 minutes:
    it lists GitHub's branch heads (`ls-remote` with the installation's credentials) and the pull
    requests updated since its last look, and ingests what's missing through the webhook code
    paths. The default branch always goes through the push path (fast-forward, merge, or nothing
    when roll is ahead; with no push's `before`, the merge base is the newest of GitHub's first
    parents on roll's mainline), so a mirror stopped because GitHub had commits roll never saw
    resumes. Other branches are ingested when their head is a commit roll doesn't have; pull
    requests (into any branch) unless their change already matches.
  - Deliveries don't wait for that: it asks GitHub and fetches without the repo's delivery lock, and
    takes the lock for one branch or pull request at a time. Every delivery is noted for the
    branches and pull requests it's about (`github_heard`); when another one is noted than before
    GitHub was asked, GitHub is asked again about that item, so an old answer never replaces what a
    newer delivery brought. A look ends after 5 minutes, or as soon as the repo starts moving to
    another node, and the next one goes on from there (half a minute later, or on the next owner);
    what it ended in the middle of comes last.
- **When roll is down** (the client side): `roll land -R` and `roll change create` on a
  connected repo, and an agent thread's publish (`thread.publish`, whose grant names the repo's
  GitHub side), fall back to pushing a branch of their own to GitHub and opening a pull request
  with the user's own GitHub credentials on that machine (`GH_TOKEN`/`GITHUB_TOKEN`,
  `gh auth token`, or git's credential helper; `agent_host::github`). On GitLab, Bitbucket, Gitea
  and Azure DevOps the CLI does the same with the user's own login for the host (`GITLAB_TOKEN` or
  `glab`, `tea`, or git's credential helper; `roll-cli/src/code/host_login.rs`), opening the merge
  request through `code_forge`'s client; the queue and the replay are shared. An agent thread's
  publish falls back on GitHub only. The credentials go to
  GitHub only, never to roll, a file or a log, and the default branch is never pushed. "Down"
  means a connection that can't be made or 502/503/504 after the CLI's retries (honouring
  `Retry-After`). The CLI records the intent in `~/.config/roll/code/queued.json` and replays it
  on the next command that reaches roll, once roll has ingested the pull request (webhook or
  reconcile): a land goes through roll's rules (on a queue repo, the merge queue);
  `roll code queued` lists what's waiting. Which repos are connected is remembered from roll's
  answers, so a native repo (or one this machine never saw reach roll) gets a plain "roll is
  unreachable" error. The daemon keeps its intent with the thread in `agent.db` and answers
  `landing: queued`; publishing the thread again once roll is back links and lands the change.

### Other hosts

A repo connected to another host (`source: {host: {connection, path}}` or `{git: {url}}`) keeps
its link as `repos.remote` (`hosts::Remote`; `Repo.remote` is the same shape for GitHub's link
too) and goes through the host's `code_forge::Forge`. What differs from GitHub:

- **Credentials** are the owner's connection (`host_connections`, the token sealed to its row),
  or a plain remote's own login sealed to the repo (`host_repo_keys`), never an App's. Every
  request, git's included, goes through a client that reaches public addresses only, with no
  redirects (`Code::host_clients`).
- **Webhooks** arrive per repo at `/v1/code/hosts/hooks/{repo}`. Each is checked with the repo's
  sealed secret by the host's `verify`, and a delivery about another repository is dropped. It is
  recorded in `host_inbox` by the host's delivery id (`host_deliveries`) before it's
  acknowledged, then handled on the repo's owner (`hosts/inbox.rs`). Deliveries can be partial: a
  merge request with a short head sha is read again from the host (`Forge::change`).
- **Reconciling** (`hosts/sync.rs`) runs on the repo's owner every ten minutes with a hook and
  every minute without one, holding the repo's delivery lock. It reads the repository by the
  host's id (a rename or deletion some hosts never deliver), compares branch heads over
  `ls-refs`, and reads the merge requests and issues updated since the last look started. It's
  the only source for hosts without hooks and for plain remotes.
- **Outbound** (`hosts/outbox.rs`) uses the same delivery queue as GitHub, with the target
  `hs_<repo id>`. A landed merge request is commented on and closed, a finished issue is closed,
  checks are posted as commit statuses (`roll/<check>`), a preview keeps one comment up to date
  and posts its statuses, reviews and threads made in roll are posted (`hosts/reviews.rs`), and
  answers to `@roll` commands are sent. The marks are the ones GitHub uses (`pr-landed:`,
  `issue-closed:`, `pv-comment:`), plus `host-review:`, `host-comment:` and `host-resolved:`.
- **Commands and reviews** work as on GitHub wherever the host can do it (hosts.md, "Working on
  the host"): `@roll` in a merge request's conversation runs through the commands every host
  shares (`hosts/commands.rs`, GitHub's too), and the host's verdicts and line comments become
  roll's reviews and threads.
- **Trust** (`hosts/trust.rs`): a fork's merge request is untrusted, as on GitHub. Hosts often
  can't say what an author may do (GitLab never does), so an author a draft marks `outside` is
  asked about (`Forge::can_push`, kept a minute) before a command runs or a verdict decides. Azure
  DevOps can't answer, so nobody there counts as inside.
- **roll's own account**: a connection keeps the account its token acts as (`Forge::whoami`).
  What roll writes comes back under it and is ignored, and every comment roll writes is marked
  first (`host-said:`), so it's recognised even before the host answers.

## HTTP API (`/v1/code`)

`{owner}/{repo}` is the full name. Revisions accept a ref name, a changeset id or prefix, or a git
commit id. The exact response shapes are in [http-api.md](http-api.md).

```
GET    /v1/code                                    info + stats (merges today, merges/s, queue depth)
GET    /v1/code/names/{name}                       {available, reason?: "taken" | "reserved" | "invalid"}
GET    /v1/code/names/{owner}/{repo}               the same, for a repo name
GET    /v1/code/owners · POST {name, kind, display_name?}
GET    /v1/code/owners/{owner}                     profile + repos (public only without a token) · PATCH
POST   /v1/code/owners/{owner}/tokens              {name} → token (shown once) · GET: list (no secrets)
DELETE /v1/code/owners/{owner}/tokens/{id}         revoke
GET    /v1/code/repos?owner=                       list
POST   /v1/code/repos                              {owner, name, visibility?, description?, source: "native" | {github: {installation_id, owner, repo}}, default_branch?}
GET    /v1/code/repos/{owner}/{repo}                       detail (head, stats, clone urls, github link)
PATCH  /v1/code/repos/{owner}/{repo}                       {name?, description?, visibility?, land_policy?, required_checks?, default_branch?}
DELETE /v1/code/repos/{owner}/{repo}

GET    /v1/code/repos/{owner}/{repo}/refs
GET    /v1/code/repos/{owner}/{repo}/tree/{rev}/{*path}    directory listing
GET    /v1/code/repos/{owner}/{repo}/blob/{rev}/{*path}    raw file
GET    /v1/code/repos/{owner}/{repo}/readme/{rev}?path=    rendered README
GET    /v1/code/repos/{owner}/{repo}/blame/{rev}/{*path}   first-parent blame
GET    /v1/code/repos/{owner}/{repo}/paths/{rev}           every file path (the file finder)
GET    /v1/code/repos/{owner}/{repo}/log?rev=&path=&limit=&cursor=
GET    /v1/code/repos/{owner}/{repo}/changesets/{id}       metadata + file diff
GET    /v1/code/repos/{owner}/{repo}/compare/{base}...{head}
POST   /v1/code/repos/{owner}/{repo}/changesets            {base, message, author?, files: {path: {content | content_b64 | delete: true, mode?}}}
POST   /v1/code/repos/{owner}/{repo}/land                  {base, message, files…} or {changeset} → landed | conflict (fast path for agents)

GET    /v1/code/repos/{owner}/{repo}/changes?state=
POST   /v1/code/repos/{owner}/{repo}/changes               {title, body, changeset | (base + files), work_item?}
GET    /v1/code/repos/{owner}/{repo}/changes/{number}      by number, #number or id
GET    /v1/code/changes/{id}
POST   /v1/code/changes/{id}/revise                {changeset | (base + files)}
POST   /v1/code/changes/{id}/land                  {bypass?, lane?} → landed | conflict | 202 queued
POST   /v1/code/changes/{id}/close
POST   /v1/code/changes/{id}/checks                {name, status, url?, summary?}
POST   /v1/code/changes/{id}/preview  · DELETE

GET    /v1/code/repos/{owner}/{repo}/work?state=&label=
POST   /v1/code/repos/{owner}/{repo}/work                  {title, body, labels, priority}
POST   /v1/code/repos/{owner}/{repo}/work/claim            {agent, labels?, lease_s?} → item | 204
GET    /v1/code/repos/{owner}/{repo}/work/{number}         by number, #number or id
GET    /v1/code/work/{id} · PATCH
POST   /v1/code/work/{id}/heartbeat · /release · /complete

GET    /v1/code/repos/{owner}/{repo}/events                SSE: landed, change, work, check, preview, queue, review, thread, push

GET    /v1/code/repos/{owner}/{repo}/webhooks · POST       repo webhooks (the same events)
GET    /v1/code/repos/{owner}/{repo}/webhooks/{id} · PATCH · DELETE
POST   /v1/code/repos/{owner}/{repo}/webhooks/{id}/ping
GET    /v1/code/repos/{owner}/{repo}/webhooks/{id}/deliveries
POST   /v1/code/repos/{owner}/{repo}/webhooks/{id}/deliveries/{did}/redeliver
GET    /v1/code/repos/{owner}/{repo}/statuses/{rev} · POST commit statuses from external CI

GET    /v1/code/repos/{owner}/{repo}/queue                 the merge queue: batch, entries, stats, settings
POST   /v1/code/repos/{owner}/{repo}/queue/pause · /resume
GET    /v1/code/repos/{owner}/{repo}/audit                 bypasses, pauses, approved runs (writers)
POST   /v1/code/changes/{id}/enqueue {lane?} · DELETE      queue / dequeue · PATCH {lane}: change lanes
POST   /v1/code/changes/{id}/approve-run                   run an untrusted change's head
PATCH  /v1/code/changes/{id}                               {title?, body?, draft?}

GET    /v1/code/github                             app configured? install url
GET    /v1/code/github/installations               repos the App can see (to connect)
POST   /v1/code/github/webhook                     X-Hub-Signature-256 verified
GET    /v1/code/github/setup                       the App's setup URL: back to the dashboard

POST   /v1/code/mcp · GET (405) · DELETE              MCP server (Streamable HTTP; mcp.md)

                                                   reviews, threads, review apps and roll's reviewer:
                                                   http-api.md ("Reviews", "roll's reviewer")

GET    /git/{owner}/{repo}.git/info/refs?service=…  smart HTTP
POST   /git/{owner}/{repo}.git/git-upload-pack
POST   /git/{owner}/{repo}.git/git-receive-pack
```

Over git, a push to the default branch is a land request (on a queue repo: a queue request; see
[Merge queue](#merge-queue)). It fast-forwards when it can.
Otherwise the lander rebases the pushed commits onto the head, merging overlapping files on
the server. If a file conflicts, the push fails and the message names the conflicting paths.

git itself refuses to push a branch that isn't a fast-forward of what it last fetched. So
agents land with `git push origin HEAD:refs/land/main` (`refs/land/<branch>` for any branch).
A push may arrive twice: git's HTTP library sends it again when its connection ends without an
answer. A commit that landed rebased isn't on the branch itself, so each landing keeps what its
commits became (`landed_as`, written in the landing's transaction, for a day). The same
commit pushed again is answered with that, and nothing lands; a client that can have seen the
landing taken back since means it, and so does a change opened again from it: those land anew.
That ref is never stored, so there's nothing to fetch first, and the push lands from whatever
base the agent had. A push to any other branch updates that branch and creates or revises its
change; deleting the branch closes the change.

Whoever is about to push also hears of commits the default branch was at before (`.have` lines, `Store::passed`): the last 255 by
first parents, and then one for each distance twice as far. They all come before its tip as it is now. So git sends only what's new
also from a clone of an older default branch. It doesn't help a clone that has only an old branch of its own: that one still sends more.

### Serving clones

Upload-pack starts the pack section before planning when the protocol permits. Protocol v2
clients that negotiate `sideband-all` can also receive progress before shallow boundaries.
While a pack is prepared, an idle sideband sends 1,500 bytes of empty data packets every second, as git's own server
sends one every five seconds. No client shows them. So a client with
`http.lowSpeedLimit` at 1,000 stays, however long the plan takes. A disconnect drops the producer.

Git reads run on blocking threads, including routing, synchronous SQL, planning, prefetch and
compression. The HTTP runtime can still serve health checks. Each node starts eight reads at a
time and sends up to 16 packs, across its routers (`code_git::places`). Whoever finds no place
waits in line, up to ten seconds for both together, and then gets a 503 with Retry-After before
a transfer starts. When a node stops, whoever waits goes on to the node that has the repo next. A pack
needs its repo until it's planned. While it's sent the repo may move, and a node that stops stays
in the cluster until it's sent, up to 30 s.
One caller has at most eight of the 16: whose token it is, or without one the client's address
(an IPv6 /64), as roll's edge saw it and also after a forward. The last six go only to callers
who have none, so whoever pulls once finds one while others clone. Callers without a token have
at most twelve together, and of them those whose address isn't known ten. The line goes on past
those whose caller has enough. A pull, by whoever has some of the repository already, stands
in it as if it had come five seconds earlier, so it goes past the clones that just came. Git sends its token only when it's asked for one, so on a public
repository a member counts by the address too, like everybody there: an office or a CI behind one
address shares its places (`roll clone` sends the token at once). What a read asks for has to arrive within 30 seconds, as it has a
place to start meanwhile. A push has the time it needs.

Computing has places of its own, one less than there are processors (landings and pages need one
too): deltas, compression, checksums and Git's pack-objects. A pack holds one only while it
computes, not while it waits for its client, the database, storage or memory, and lets others go
first after 5 ms, whoever computed least so far. Git's pack-objects takes up to two seconds and
is only used when a place is free at once. Each pack has a thread of its own with a lower
priority than the rest of the process. Planning mostly waits for the database, so at most four
plan at once instead, two for one caller. Callers without a token have three of the four together, and one of the
four is never for what is known to take long: a whole clone with more than 50,000 commits one after the other (the database is asked before it
waits for a place), one that took long before, and any other once it has planned for 20 seconds. So of large clones without a token two are
planned at a time, and small ones go past those that wait. Who plans for 20 seconds while somebody has waited for ten gives the place up, and
hears that the server is busy and what to ask for instead. A known limit: a repository that is large without a long history (very many files,
or branches side by side) isn't known to be the first time. When four people without a login clone such ones at the same moment, small clones
that begin in the first ten seconds or so can be refused as busy after 30 seconds. Those that begin later get through. However many packs are under way, they ask Postgres
one after the other (`code_sql::in_turn`), so landings and pages find a connection. A client
that takes less than 8 KiB a second for two minutes, or nothing for as long, gives its place to
whoever waits for it. While nobody does it keeps it, unless it takes nothing for half an hour. (The
system's send buffer empties in steps of up to a MB, so shorter times say nothing about a
client.) While there's room nobody is cut off for being slow. A pack being sent holds up to
about 25 MiB of the memory budget, so 16 hold 400 MiB. The producer combines small storage reads
into sideband frames of up to 65,515 data bytes. The eight-frame channel bounds read-ahead and
stops a slow client from buffering the pack in memory.

For a fresh clone, code-store reads the derived commit graph in pages and walks the requested
tips, then reads unique trees in batches. A depth-one clone skips the graph scan. Lazy blob
requests check membership in batches and read each blob only when writing the pack. A 32 MiB
LRU caches object lists by repo id, wants, depth and filter. Incremental fetches still walk
from wants to haves.

The owner schedules disposable clone packs on ref movement, takeover or a clone
that misses the shared pack. A successful read schedules no work. The builder
runs off the HTTP runtime even during a fetch. It limits Git to one thread,
shares the node's Git memory budget and retries after five seconds if the budget
is busy. A steady stream of clones therefore cannot keep postponing the first build.
A single builder per node coalesces updates for five seconds and refreshes a moving repo
at most every 15 minutes. A generation without a downloadable index does not
delay the first indexed build. The builder seeds a private bare object database from the previous pack
and streams missing objects through Git's index-pack. The first build needs temporary
disk for the inflated history. There is no checkout. Git runs without inherited config,
templates or hooks. The roll code image includes Git. Without Git or enough space, the
live path still works.

The builder packs the default branch first. The full pack includes the other advertised
branches (default alone above 4,096 tips). When every tip is the same these are one file.
A depth-one pack covers lazy checkout and shallow clones. Git pack-objects uses a ten-object
window, 32 MiB windows and up to 50 levels of REF_DELTA. Git verifies each pack before
publication. Alongside the Git index (`.idx`), a selection table (`.ids`) records the object
id, end offset and earlier base position. Immutable generation keys live under `code/<repo>/clone/v1/`. The owner
conditionally swaps one pointer, keeps the preceding generation for readers in
flight and sweeps older files on publication after a grace period.
The builder handles 128 to one million objects, up to 100 MiB each. It reserves
512 MiB plus 192 bytes per object from the git memory budget. A smaller request
limit can prevent a build. Readers still use a pack another owner prepared.

After authorization and planning, a node selects only wanted entries whose whole
base chain was also selected. Large reads use 8 MiB ranges with one range ahead.
Each GET finishes independently of the client's speed. This reserves 24 MiB
for two ranges and scratch. Small packs and requests without that much spare
budget stream one GET. Both paths skip gaps, append new objects and recompute
the count and checksum. Commits and trees come
first to keep blobless reads short. A missing pack falls back to live reads, with one
SQL query per page, 32 concurrent blob reads and one prefetched batch when memory permits.

For 32 to 4,096 remaining objects, the live writer gives Git up to two seconds
to compact the exact plan in a private bare repository. This search uses hashed
path hints, the builder's Git limits and at most 8 GiB of input. It reserves
memory without waiting. The server frames and hashes the entries together with
any reused entries. A timeout drops the work, including the Git child, and
streams the unchanged plan.

Larger plans stream immediately after planning and cache lookup. Small fetches,
tight budgets and errors use the same writer. It groups versions by a hash of
the full path. Between adjacent blobs it copies equal ends and looks for a
matching 128-byte span in the middle, splitting around it up to five times down
each side. At each level it scans disjoint slices. Delta instructions must fit
in a quarter of the target size and a chain has at most 16 REF_DELTA links.

A router keeps up to four
sets of pack entries, each up to 512 MiB and 262,144 ids, in private temporary files.
One writer fills the cache as bytes go out. A clone of a later head can stream a cached
set followed by new entries if every cached id is still wanted and the set covers at least
half the plan. The header and checksum always cover the current request. Every request still passes authorization and plans the objects, including
tags, before a matching pack can be reused. Cache misses and unwritable disks take the
ordinary streaming path. Neither cache runs in the lander.

### Indexed checkouts

`GET /v1/code/repos/{owner}/{repo}/clone-snapshot` checks read access on the owner
node. It returns paths on the API origin for the pack and index under
`/v1/code/clone-files/{owner}/{repo}/{generation}/`. Each GET repeats the read
check (including live machine grants), looks up the current generation and checks
that its head is still on the default branch's first-parent history. No other branch
or internal ref is included. A generation change during a download can cause a
miss. Old generations without indexes still work for smart HTTP.

The API streams one object range per request. All client responses are private,
no-store. The separate Cloudflare Worker in `apps/cdn-worker/src/clones.ts` stores
only aligned public ranges as complete chunks in a named cache, keyed by file
URL and byte interval. On a hit it sends the caller's request to the owner with
the cached SHA-256 ETag in `If-None-Match`. Only a public 304 matching that
digest releases the chunk. A private repo always streams fresh bytes to readers.
A visibility change, rewrite, revocation or deletion therefore needs no purge.
The ordinary zone cache stays disabled for the API. Without the Worker the same
URLs work directly through rolld.

On Unix, `roll clone` and the machine daemon stream 4 MiB ranges, up to eight
in flight per file. Only same-origin clone paths receive roll credentials.
Absolute storage URLs from older servers still work without those headers.
The clients check ranges, sizes and SHA-256 digests before installing the tracking
ref, fetch from origin to catch up, and check out the default branch with Git's
parallel workers. The checkout moves into place only on success. Missing snapshots
and failures use ordinary single-branch Git.
Git 2.54 disables `transfer.bundleURI` by default, so plain Git uses smart HTTP.

### Clone measurements

A cold `git clone --single-branch` of roll at `5ae3fe55c` (68,216 objects)
on loopback took 247.8 s with whole-plan Git packing, 205.4 s streaming with
only prefix and suffix matches, and 81.1 s with the bounded middle search and
full path grouping. The pack sizes were 79.4, 810.1 and 230.3 MiB respectively.
The final checkout passed `git fsck --strict`. These are single runs of a
development build with SQLite, filesystem objects and Git 2.54 on a shared Mac,
before the writer began preferring aligned matches for repeated lines.
To repeat, point `ROLL_CLONE_SOURCE` at a main-only clone and run
`cargo test -p code-control --test git clone_benchmark -- --ignored --nocapture`.
Large plans skip Git's live search entirely. The two-second deadline for smaller
plans bounds that search, not planning, object reads during streaming or transfer.

On 2026-12-13 the production 83,234,692-byte pack downloaded from S3 to Europe
in 31.9 s (2.49 MiB/s) using eight concurrent 4 MiB ranges. The same SHA-256
pack through the local API and workerd took 0.37 s on a miss and 0.24 s
on a hit (median of three warm runs, 337 MiB/s). With the origin pack moved
aside a warm read still passed SHA-256. These loopback measurements verify the
cache path. Production Cloudflare throughput requires a deployed Worker.

For the checkout measurements we ran development builds of rolld on loopback with
SQLite, MinIO, a 4 GiB Git budget and Git 2.54. The fixture starts with roll's tree,
adds nine 20 MiB files and changes both ends of 1,000 files for 120 revisions before
removing them. Main has 130,455 objects (1.17 GB inflated), with 9,271 files and
445 MB at checkout. A side branch adds a distinct 64 MiB blob. The baseline uses
the previous full and depth-one pack formats. The updated owner built a generation
from that baseline in the same bucket.

| Operation | Before, seconds | After, seconds | Before, MiB | After, MiB |
| --- | ---: | ---: | ---: | ---: |
| `git clone` | 12.73 | 19.57 | 339.96 | 234.79 |
| `--single-branch` | 11.05 | 10.52 | 276.01 | 170.77 |
| `--depth=1` | 6.32 | 10.88 | 157.11 | 157.05 |
| `--filter=blob:none --no-checkout` | 0.16 | 0.39 | 3.41 | 3.01 |
| Fetch four commits (3,011 objects) | 2.97 | 3.37 | 18.24 | 5.91 |
| `roll clone` | — | 8.10 | — | 170.77 |

Times are medians of five fresh destinations with a published generation, through
checkout except for the metadata-only clone and fetch. Sizes count pack files.
`roll clone` also downloaded a 3.48 MiB index. All five matched the published pack,
passed `git fsck` and had no `index-pack` in Git's trace. Concurrent builds caused
large timing swings (13.39–319.88 s for the updated full clone). Several plain Git
medians regressed in this run despite the smaller packs.

In a separate single run with the shared generation unavailable and no cached
entries, `--single-branch` went from 239.24 s and 916.75 MiB to 135.45 s and
170.77 MiB. Keepalives continue during that wait.

A machine running `roll agent up` against the same local relay took 7.71 s to
add the project from the indexed generation and 2.61 s to create its first thread
worktree. After a one-file landing, the next thread took 2.11 s including fetch
and checkout. Both worktrees reported the same Git common directory, and the
second contained the landed file. These are single command timings with a test
provider and no model call.

While that generation was one commit behind, we alternated the order of
`git clone --single-branch` and `roll clone` for five more pairs. Both checked out
the new tip. Median time was 7.35 s for Git and 3.06 s for roll. All five roll
checkouts retained the published pack and fetched the new objects separately.

### git server memory

The git server (`code-git`) never buffers a pack whole. A push's pack is parsed as it arrives
(`pack::Parser`): only a few bytes of input are kept, and entries are inflated as their bytes
come in. A fetch's pack is written and sent entry by entry, in frames of at most 64 KiB.

All requests on a node share one memory budget (`code_git::MemoryBudget`). These
`ServerConfig` fields set it:

| field | default | meaning |
| ----- | ------- | ------- |
| `memory_budget_bytes` | 1 GiB | everything all requests hold together |
| `max_request_memory_bytes` | ¾ of the budget | the most one request may hold |
| `memory_wait` | 30 s | how long a request waits for memory before it's busy |
| `memory_budget` | none | a shared `MemoryBudget` to use instead of the fields above |

roll code builds one budget per node from its config (`Config::git_memory_budget_bytes`,
`git_max_request_memory_bytes`, `git_memory_wait`; rolld's `--code-git-memory-budget`,
`--code-git-max-request-memory` in MiB and `--code-git-memory-wait-secs`) and keeps it on `Code`
(`Code::git_budget`), so every router built for the node charges the same one.

Each request takes a lease and charges it, as it goes, for what it actually holds:

- **Push (receive-pack).**
  - Each body chunk is charged as it's read (not the `Content-Length`) and released once the
    parser has consumed it.
  - Every inflated entry is charged before its buffer grows, plus 160 bytes of bookkeeping.
  - Every delta result is charged as it grows, and each delta is released once applied.
  - Thin-pack bases fetched from the backend are charged until resolving ends.
  - The objects stay charged until `GitBackend::receive` returns.
- **Fetch (upload-pack).**
  - The request body (wants and haves) is charged as it's read.
  - The plan is charged at 64 bytes per object.
  - The frames in flight are charged at about 650 KiB.
  - Objects are read in batches sized from the last batch's average object size (about 8 MiB
    each, 1–256 objects). A batch is charged as soon as it's read. A batch too big for one
    request's share is dropped and read again one object at a time.
  - Each entry is charged at its worst-case compressed size while it's written.
- **Advertisements and `ls-refs`** aren't charged beyond their request body.

The lease is RAII. Everything is released when the request finishes, fails, or is dropped
because the client went away. Dropping it also cancels any charge still waiting on a blocking
thread.

Big requests can't starve small ones. These rules apply:

- A request that would hold more than `max_request_memory_bytes` fails at once, without
  waiting.
- Once a request holds more than a small allowance (a quarter of the remainder, up to 64 MiB),
  it can only grow while the node's total stays under `max_request_memory_bytes`. The last
  quarter of the budget is kept for small requests, so negotiation, `ls-refs` and small pushes
  keep flowing while a large push holds most of it.
- If every request that holds memory is waiting for more, none can finish. The youngest of
  them fails at once (wait-die), so the older ones, which have done more, go on.

A request that can't get memory fails cleanly and leaves nothing behind:

- **Push.** The rest of the body is read and dropped without being held. The client then gets
  report-status `unpack the git server is busy …` or `unpack this request needs more than N
  bytes …`, with `ng` for every ref, and git prints `remote unpack failed`. Nothing reaches the
  backend. Running out before the commands have been read also gives this report, because up to
  64 KiB of commands are read uncharged. Past that the push gets a 503.
- **Fetch.** Running out before the response starts gives `503` with `Retry-After: 5`. Once the
  pack has started, the client gets a side-band error.

Packs of pushes are unpacked in places of their own, as packs for clones are sent in theirs: 64
on a node, of them 16 for one account, and the last 16 only for accounts that have none. What
they hold is in the memory budget. A person's session, tokens, bots and machines count as one
account, and an org's own tokens, bots and machines as another. A push that only deletes refs
needs no place. Who finds none waits as long as for memory, and then gets `unpack the git server
is busy (too many pushes at once) …`. A push over a slow line has the time it needs: it ends
only if nothing at all comes for five minutes, or if others wait for its place while it sends
less than 8 KiB a second for two minutes. In line, as among the places, some room is kept for
accounts that have none.

With the defaults, a push can hold at most 768 MiB. That's less than `Limits::max_unpacked_bytes`
(2 GiB), so a push that unpacks to more fails unless the budget is raised. In a cluster the
budget is per node.

Measured with 8 concurrent pushes, each 200 MiB of incompressible blobs. The load harness is
`cargo run --release -p code-git --example push_load`:

- Before the budget, the server peaked at 3.2 GiB RSS, and under a 2 GiB memory cap it was
  OOM-killed in under a second.
- With the budget, it peaks at about 820 MiB, cap or no cap. Four pushes land and four get the
  busy report within about 4 s.

With 8 concurrent 80 MiB pushes, all of them land: the peak is 1.32 GiB before and 678 MiB
after.
