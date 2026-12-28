# roll code

**Keep the code rolling.**

roll code is source control built for agents.

- A repository lives natively on roll, or is connected to a GitHub repository.
- Agents claim work, read and write code over HTTP without a checkout, and land changes at tens
  of thousands of merges a day.
- Every change can get a serverless preview with its own branch of Postgres and Redis.
- Repositories live at `roll.sh/<owner>/<repo>`: everyone reads public ones there, and signed-in
  people see their private ones and act on them (land, review, settings) in the same pages.
  `/dashboard/code` lists your repositories.

| doc                                  | what                                                               |
| ------------------------------------ | ------------------------------------------------------------------ |
| [architecture.md](architecture.md)   | data model, the lander, git derivation, namespaces, GitHub, previews |
| [http-api.md](http-api.md)           | every `/v1/code` response shape (the contract with the dashboard)  |
| [github-app.md](github-app.md)       | creating and configuring the GitHub App                            |

## Quick start

Start the daemon. The API and git both listen on `:7070`.

```sh
cargo run -p rolld
```

### Owners and repositories

Owners are users or organisations, and they share one namespace. Repo names are unique within
their owner.

```sh
roll code owners create acme --org --display-name "Acme Inc"
roll code name acme                      # taken, reserved or invalid?
roll code create acme/web -d "Storefront"
roll code create acme/infra --private
```

### In a checkout

A checkout is an ordinary git checkout, and `roll` has git's verbs for it at its top level. They
ride git's own transport, so a huge change sends only its new objects, and add what git lacks:
roll's login, a commit in one call, landing from a base that's behind, and the change's state.

```sh
roll clone acme/web && cd web            # git clone, signed in as this CLI (`roll login`, or a token)

roll commit -m "Fix typo"                # everything that changed, new files too, in one commit
roll push                                # main lands, even from a stale base: rebased on the server
roll pull                                # what's landed since, under your uncommitted work

git switch -c my-feature
roll commit -m "Add login" src/login.ts  # only these paths; with something staged, what's staged
roll push                                # any other branch opens its change; again revises it
roll status                              # branch, ahead/behind, what's uncommitted, the change's state
roll land                                # lands this branch's change (a queue repo queues it)

roll log -n 20                           # git's own here; `roll log acme/web` reads roll
roll show                                # a commit; `roll diff` is git diff
```

| command | what it does |
| --- | --- |
| `roll clone <owner/repo> [dir]` | Checks out the default branch with this CLI's credentials. For another branch, use `git fetch origin feature:refs/remotes/origin/feature` with Git credentials, or `roll pull` on that local branch. Plain `git clone` still tracks all branches. |
| `roll status` | The branch, how far it is ahead of and behind `origin`'s as last fetched, the uncommitted paths (`git status --short`), and on a branch with a change its number, state, checks, place in the merge queue and what blocks it. |
| `roll commit -m <msg> [paths…]` | A local commit: with nothing staged and no paths, every change in the tree (`.gitignore` holds); the paths given; or what's staged. `--author "Name <email>"` (`ROLL_CODE_AUTHOR`). Your hooks run as git runs them. |
| `roll push` | On the default branch: lands the commits through `refs/land/<branch>`, prints the landed changeset (or `queued … at position N` on a queue repo), then moves the checkout onto what landed. On any other branch: pushes it and prints its change. `--force` replaces a branch you rebased, only if roll's is still what you last fetched. |
| `roll pull` | Fetches the branch and rebases your commits onto it, with uncommitted work stashed and put back (`--autostash`). |
| `roll land` | Lands this branch's change. `roll land <change>` (`chg_…` or `owner/repo#N`) lands one from anywhere. `--bypass` goes around the merge queue (admin). |
| `roll log [owner/repo[@rev]] [path] [-n N]` | In a checkout with no repository: `git log --first-parent`. With one (or `-R`): roll's history. |
| `roll show [owner/repo] [changeset]` | In a checkout: `git show` (a `cs_…` id is read from roll). With a repository (or `-R`): the changeset and its diff. |
| `roll diff […]` | `git diff`, with its arguments. |
| `roll change …` | `list`, `create`, `show`, `revise`, `land`, `enqueue`, `dequeue`, `approve`, `draft`, `ready`, `close`. |

- **Exit codes.** 2 is a conflict: `roll push` and `roll land` print the conflicting paths (`roll
  pull`, resolve, `roll push` again), and so does `roll pull` when its rebase stops. Any other
  failure, a usage error included, exits 1. Nothing to commit or push is a clean exit 0 that says
  so. Every command takes `--json`.
- **The repository** is the checkout's `origin`. roll looks that repo up and refuses a checkout
  whose `origin` isn't served by the roll this CLI talks to (`ROLL_API_URL`, `roll login <url>`).
- **The credential** goes to git in its environment, as a header for that repository's URL only:
  never a command line, a file or `.git/config`, and never to a submodule's host or across a
  redirect. A login's token is exchanged for one that ends in 15 minutes.
- **Uncommitted work is never overwritten.** After a landing the checkout moves with
  `git reset --keep`; when a file you changed is in the way it stays where it is, says what
  landed, and `roll pull` finishes the move.

### Plain git

Any git client works too. Pushing to the default branch lands; any other branch opens a change.

```sh
git remote add origin http://127.0.0.1:7070/git/acme/web.git   # https://roll.sh/acme/web.git in production
git push -u origin main
git push origin HEAD:refs/land/main      # land from a stale base: rebased or merged on the server
git push origin my-feature               # opens a change; pushing again revises it
```

A conflict fails the push, and git prints the conflicting paths.

With a token configured, use the token as the password. Any username works.

### Without a checkout

Agents can write files straight to a branch. A landing answers with the new changeset, or with
`409` and the conflicting paths.

```sh
curl -X POST localhost:7070/v1/code/repos/acme/web/land \
  -H 'content-type: application/json' \
  -d '{"base":"main","message":"Fix typo","files":{"README.md":{"content":"# web\n"}}}'

roll land -R acme/web --base main -m "Fix typo" README.md ./out/app.js=src/app.js --delete old.txt
roll code ls acme/web@main src
roll code cat acme/web src/app.js
roll log acme/web -n 20
```

`roll land -R` exits 2 on a conflict; any other failure, a usage error included, exits 1.
`--base` is the revision you read: conflicts are found against it. Without it the files go onto
the head as it is. `--ref` lands on another branch, and `--stdin-json` takes the files (or the
whole request) as JSON. When roll can't be reached, `roll land -R` and `roll change create` on a
GitHub-connected repo open a pull request on GitHub with your own GitHub login instead, and land
it through roll once roll is back (`roll code queued` lists them).
Every command takes `--json`.

### An agent loop

Work items are a queue with leases. `claim` picks the highest-priority open item and exits 3 when
there's nothing to do. An expired lease puts the item back.

```sh
while id=$(roll code work claim acme/web --agent "$AGENT" --label bug --lease 900); do
  # …read with `roll code cat`, write a fix…
  chg=$(roll --json change create acme/web --title "Fix rounding" --base main -m "Fix rounding" --work "$id" src/price.ts | jq -r .id)
  roll land "$chg" || continue                          # exit 2 on conflict: rebase and retry
  roll code work complete "$id" --agent "$AGENT"
done
```

`roll code work heartbeat <id>` extends a lease, and `roll code watch acme/web` follows landings
live.

## roll.toml

Put `roll.toml` at the root of the repository to declare checks and a preview.

```toml
[checks.test]
image = "rust:1"
setup = "cargo fetch"  # before run (optional): may use the network without costing its pass (proofs.md)
run = "cargo test"
timeout = 900          # seconds
secrets = "development"  # roll secrets: this environment's values (or "staging:/api"); never a protected one
cpus = 2               # what the check asks for (default 1 CPU, 1024 MiB): checks are packed by it
memory = 2048
fresh = true           # cold every run: the tree copied in, nothing of the blessed state
paths = ["crates/**", "/Cargo.lock"]  # roll CI: runs only when one of these changed (default: always)
needs = ["build"]      # runs after build; skipped when build didn't pass
reuse = true           # a pass on the same inputs may stand for a run (default)

[checks.e2e]           # your own tests on the change's preview (roll previews)
image = "mcr.microsoft.com/playwright:v1.49.0-jammy"
run = "npm ci && npx playwright test"
preview = true         # runs once the preview is ready at this head, with ROLL_PREVIEW_URL and a key for the run

[ci]
select = "auto"        # leave checks history says won't fail to the merge queue or post-merge run (default "all")
reuse_hours = 24       # how long a pass may stand for another run (1-168)

[preview]
image = "node:22"
build = "pnpm i && pnpm build"  # before run (optional): once per revision in a project's previews (docs/previews.md)
run = "pnpm start --port $PORT"
port = 3000
postgres = "prj_…"     # roll Postgres project to branch, at home in a project of the repo's
redis = "rdb_…"        # roll Redis database to branch, the same
```

- **Checks** run on every revision of a change, and on main after landings, coalesced so only
  the latest head runs. A red main opens one P0 `broken-main` work item, which closes itself when
  main is green again. A check that breaks while another break is open gets its own item, and so
  does one that still fails after its revert landed.
- **Where checks run.** Each check gets a container of its own, over the repo's blessed state:
  the default branch's tree with the build outputs (`node_modules`, `target/`) and cache of its
  passing landed runs. A run sees only its changeset's changes on top, and whatever it writes is
  thrown away. A fork's head and a check with `fresh = true` run cold. See [ci.md](ci.md).
- **Your own machines** can run a repo's checks: `roll ci runner up` on a machine with Docker,
  enabled for the repo by its managers. A run there is free, and its passes stand only for its
  own runs. See [ci-runners.md](ci-runners.md).
- **GitHub Actions** can stay as they are and run on roll's machines: one button on the repo's CI page
  opens the pull request that says `runs-on: roll`. See [ci-actions.md](ci-actions.md), and [ci-hosted.md](ci-hosted.md) for the
  machines roll's own checks run on.
- **roll CI decides first.** roll sees which files a check's run used, and its pass holds until one
  of them changes: you declare nothing, and each change's receipt says what was checked and what
  wasn't ([proofs.md](proofs.md)). A check is skipped when nothing under its `paths` changed. A pass
  on the same inputs is reused, and a tree the merge queue already passed isn't tested again after
  it lands. A flaky check is retried once. With `select = "auto"`, a check that history says won't
  fail is left to the merge queue or the post-merge run. Each check's `decision` says what was
  decided and why, and `GET …/ci` counts the runs avoided. The rules are always read from the
  default branch. See [ci-decisions.md](ci-decisions.md).
- **Previews** start on the first request to `chg-<id>.preview.localhost:7070`.
  - The container gets `DATABASE_URL`, `REDIS_URL`, `PORT`, `ROLL_REPO`, `ROLL_CHANGE` and
    `ROLL_CHANGESET`.
  - A preview stops after ten minutes idle.
  - The databases it copies have to be at home in a project that has the repo on its canvas and
    whose owners own the repo (docs/members.md, "The canvas rule"). A database made in a project
    is at home there. One made outside any project has no home until an admin of this roll gives
    it one (`PUT /v1/workspace/projects/{id}/homes/redis/{ref}`, or `postgres`).
  - When its change lands or closes, the preview is deleted, along with its data branches.
  - These previews run one `[preview]`, from an image. A monorepo's several services
    (`[[preview.services]]`, each with its own `dir`) and a repo's own Dockerfile
    (`dockerfile`) run in a project's previews (docs/previews.md, "`[preview]`").

## GitHub

Create a repository with `--github owner/repo --installation <id>`, or choose **Connect GitHub**
in the dashboard.

- roll imports the history with identical commit ids.
- Issues become work items and pull requests become changes.
- roll lands changes, then mirrors main back to GitHub as one fast-forward push every few
  seconds. GitHub's merge API can't keep up with this landing volume.
- Protect `main` on GitHub so that only the roll App can push.

Setup: [github-app.md](github-app.md).

## Agents over MCP

Any MCP client can work in roll code without a checkout. `/v1/code/mcp` gives it tools to:
- search, read, list trees and blame
- open, revise, review and land changes
- claim and finish work items

```sh
claude mcp add --transport http roll http://127.0.0.1:7070/v1/code/mcp --header "Authorization: Bearer $ROLL_CODE_TOKEN"
```

See [mcp.md](mcp.md).

## External CI and webhooks

CI that knows a commit reports on it with GitHub-shaped commit statuses. A status becomes a check
on the change at that head, so it can gate the merge queue:

```sh
curl -X POST -H "Authorization: Bearer $ROLL_TOKEN" \
  -d '{"state":"success","context":"ci/jenkins","target_url":"https://ci.example/42"}' \
  http://127.0.0.1:7070/v1/code/repos/acme/api/statuses/$GIT_COMMIT
```

To start CI from roll, register a webhook for `push` (branches) and `landed` (main):
`POST /v1/code/repos/acme/api/webhooks {"url": "...", "events": ["push", "landed"]}`. Deliveries are
signed with `X-Roll-Signature-256`. See
[http-api.md](http-api.md#webhooks-and-commit-statuses).
