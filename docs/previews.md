# roll previews

A preview is a full copy of a workspace project for one change: every service deployed at the
change's head, a branch of every data resource, and a secrets environment wired to the
branches. It costs close to nothing while nobody looks at it.

- Code: `crates/roll-previews` (the store, the reconciler, the router and the routing of preview
  hosts), mounted by `crates/rolld/src/previews.rs`. rolld also holds each product's branch
  adapter (`Brancher`), because only rolld has every product's control plane.
- Client: `apps/dashboard/src/lib/previews-api.ts` (change it and this contract together),
  `roll preview …` (`crates/roll-cli/src/preview.rs`).
- Tests: `crates/roll-previews/tests/` (the reconciler and the router in process, with fake
  products), `crates/roll-cli/tests/preview.rs`, `apps/dashboard/src/**/previews-*.test.ts(x)`.

## How others do it

| Product | A preview is | Data | Idle cost | Cleanup |
| --- | --- | --- | --- | --- |
| Vercel | The frontend at a URL per commit and per branch, plus a PR comment and a deployment status. | Not included. It points at shared databases, or at a Neon branch through an integration. | Functions scale to zero. | Retention policy. |
| Railway PR environments | The base environment's services duplicated per PR. "Focused" environments deploy only what the PR touches. | New, empty database services, or a template. | Every service runs and bills by the minute, unless app sleeping is on. | When the PR closes. |
| Render preview environments | A `render.yaml` blueprint per PR, with plan overrides and an `initialDeployHook` that seeds. | A fresh, seeded instance per preview. | Full instances for the preview's life. | Close, or `expireAfterDays`. |
| Neon | A copy-on-write Postgres branch from any point in time. | Copy-on-write. | Compute stops after 5 minutes; storage is billed for the branch's changes only. | Branch expiry, or the API. |
| Supabase branching | A branch per PR that runs the repo's migrations and `seed.sql`. | No production data. | A full instance per branch. | When the PR closes. |
| Heroku review apps | `app.json` add-ons and a `postdeploy` script. Config vars are inherited from the pipeline. | New, empty add-ons. | Dynos (eco dynos sleep); add-ons bill from creation. | Stale after N days, and on close. |
| Qovery | An environment cloned per PR on your Kubernetes cluster. | Container databases cloned empty or seeded. | Start/stop schedules and an inactivity stop. | When the PR closes, and a TTL. |

Every one of them either leaves the data out, or copies or seeds it per preview and pays for
idle instances. Only Neon branches cheaply, and only Postgres. roll previews:

- **Branch every product, cheaply.** Postgres, Redis, buckets, NoSQL, streams, queues, tasks
  and search clusters branch from their parent (see [Branches](#branches-per-product) for how
  each one branches). A branch of a 100 GB project starts in seconds and stores only what the
  preview writes where the file system shares blocks; Postgres on ext4 copies its data
  directory (the table below says where).
- **Put the whole preview to sleep, not just the app.** Services freeze after `sleep_after`
  without a request (paused, so the next visit is back in tens of milliseconds), and stop
  for good a working day later (`ROLL_PREVIEWS_WARM_MINUTES`, 480). Postgres computes, Redis, NoSQL, queues and search unload on their own
  after 5 minutes idle. A sleeping preview pays only for bytes. The first request to any of its
  URLs wakes it and waits for it.
- **Use real data, safely.** Branches come from the resources in the project (production or
  staging), as `branch` (everything), `schema` (structure, no rows), `subset` (Postgres: some
  rows, every foreign key holding) or `skip`. Production secrets
  are never inherited unless the project allows it. Fork pull requests need `approve-run`.
- **Keep one record for every surface.** The same preview drives the roll code change, the
  GitHub PR (a comment that updates in place, a commit status and a deployment), the
  dashboard's Previews tab and `roll preview`. Each shows the cost.
- **Converge instead of scripting.** A preview is desired state plus observed state, and one
  reconciler moves the second towards the first. A crash halfway through 8 branches carries on
  where it stopped and never leaves an orphan.

## Lifecycle

```
                   ┌──────────── push (head moves) ─────────────┐
                   ▼                                             │
 change opens ─▶ creating ─▶ ready ─(no requests for sleep_after)─▶ sleeping ─(request)─▶ ready
 PR opens        │  ▲          │                                     │
 roll preview    │  └─ reset ──┤                                     │
 create          ▼             ▼                                     ▼
              failed ◀── a step failed (retried with backoff; the error is on the preview)
 fork PR ─▶ awaiting_approval ─(approve-run on that head)─▶ creating

 landed / merged / closed / TTL / DELETE ─▶ deleting ─▶ (gone)
```

- **Creation**: the reconciler watches the open changes of every repo in a project with
  previews on. That covers roll code changes, and GitHub PRs, which are changes with
  `github_pr`.
  - A change gets a preview when the project's rules match it: its branch matches `branches`
    (globs, `*` by default), it is not a draft unless `drafts`, and it is trusted or its head is
    approved.
  - With `skip_authors` set (globs on who opened the change, as its host names them: a GitHub
    pull request's login, GitLab's username, and so on, so
    `dependabot[bot]`, or `*[bot]` for every bot account), a change by one of them gets no
    preview, as Netlify's and Vercel's users skip dependency bots with an ignored build step. A
    `[preview]` title or a `preview` label still asks for one (a Git URL service's pull requests carry no labels, so there only the title asks). A Git URL service's pull requests
    on roll apps carry their opener too (roll apps' `GitPull.author`: GitHub's `user.login`, GitLab's `user.username`; Bitbucket's none yet), so the rule reaches them as well. A bot pushes its branch before it opens the pull request: when the push says who pushed (roll apps' `GitPush.pusher`), that push makes no preview; when it doesn't, the pull request takes back the preview that push made, and the branch's later pushes make none until the pull request closes, the branch is deleted or its title asks.
  - With `paths` or `ignore_paths` set (gitignore-style patterns, as CODEOWNERS and
    `.roll/review.yaml` read them), a change also has to touch a path that `paths` matches (any
    path, when it's empty) and `ignore_paths` doesn't: Render's build filters, Vercel's ignored
    build step. A change's paths are everything since its merge base with the default branch,
    as reviews read them, so a change that later only touches ignored paths loses its preview.
    Negation (`!pattern`) is refused; narrow `paths` instead. A path that can't be read counts
    as a match, so one change's diff never holds up the project's other previews. A preview made
    by hand (`roll preview create --change`) stays whatever the rules say.
  - `manual` (Render's manual mode) turns that around: only a change whose title asks with
    `[preview]` gets one.
  - The change's title can say otherwise (Render's `[skip render]`): `[skip preview]` (or
    `[no preview]`) skips it, and deletes the preview it has; `[preview]` asks for one the
    `branches`, `drafts` or path rules would leave out. A fork still waits for `approve-run`. GitHub
    pull requests carry their title into the change, so the same words work there. So do labels:
    `no-preview` skips and `preview` asks (a GitHub pull request's, or a roll change's through
    `PATCH /v1/code/changes/{id} {labels}`); a skip, from the title or a label, wins.
  - **A `required` rule holds a change with no preview.** `visual_review`, `notes`,
    `release_checks`, `browser_checks` and `regressions` set to `required` are the project's
    rules, never the change's, so taking the preview away doesn't switch them off. roll previews
    tells roll code, per project, which of them are `required` on the repos the project stands
    for (`Code::report_preview_rules`), and roll code keeps that on each repo, by project
    (`preview_rules`, off the API). A change is held by every project's rules with its repo on
    the canvas (their union: each project tells only its own, so two projects never take turns),
    from its first head on, before any preview: a brand-new change waits, its blockers saying
    "wait for its preview", until its preview reports and passes them. While the change has a
    preview they read it, as below, and a rule whose result isn't in yet holds it (a visual
    review not compared with main's at its head, notes not counted yet). Without one (never
    made: skipped from the start, outside `branches`, `manual`; or skipped later, past its TTL,
    deleted), each rule holds the change unless the preview it last had passed it at the change's
    current head: what that preview said when it went is kept on the change (`preview_hold`, off
    the API; its open notes, visual review, rehearsal, browser checks and regressions). The
    blocker says what to do: wait for the preview, take `[skip preview]` out of the title or the
    `no-preview` label off, put `[preview]` in the title (also on a branch outside `branches`),
    push again after a deletion, or have an admin land it over the rule (`bypass`, audited as
    `preview_bypass`; on a queue repo the queue's own bypass).
  - **What the project's own filters leave out isn't held.** A change the project's filters
    leave out has no preview coming: its author in `skip_authors` (a dependency bot), or nothing
    it changes since its merge base taken by `paths` and `ignore_paths` (a README). For the
    rules, an author counts only when the host checked it: the account the host says opened the
    merge request (a GitHub pull request's `user.login`, GitLab's username, …) as roll code's
    sync records it (`github_author`, any host's despite the name; never roll's own App). It is a
    name on that host matched by the project's globs, never looked up as a person in roll. A change's
    own `author` is its word (an API body's `author`, which any writer's or agent's token sets;
    a pushed commit's author name), so `skip_authors` still skips its preview but its rules hold
    it, as for `[skip preview]`. Holding it
    would hold every such change forever, so roll previews tells roll code, at the change's head,
    that the project left it out and why (`Code::report_left_out`, kept by project in
    `preview_hold.left_out`), and that project's rules don't hold it at that head; another
    project's still do. As Vercel's Ignored Build Step and Netlify's "no content change" count
    as passing. Only the project's filters count: what the author chooses (`[skip preview]`, the
    `no-preview` label, the branch's name against `branches`, a draft, a project that previews
    only on request) still holds, and a push holds the change again until roll previews reads
    the new head (a few seconds; it's nudged by the push).
  - **A renamed repo stays held.** A canvas keeps the name a repo was put on it by (`acme/web`),
    and a repo's rename keeps a redirect from its old name. roll previews and
    `Code::report_preview_rules` follow it (`Code::find_repo_following`) to the repo it names
    now, so renaming a repo, which anyone who manages it may do, doesn't free its changes from a
    project's rules or take its previews away. The canvas isn't rewritten on a rename: the
    workspace's refs, homes and kept homes, and roll secrets' repo bindings, all go by name, and
    rewriting them belongs to a workspace-wide rename, not to roll previews. What looks a repo up
    by its new name follows its old names back to the canvas instead (`Db::old_names`: the
    redirects that still lead to it), and every name is matched without case
    (`Workspace::refs_named`, an index on `lower(ref)`), as roll code keeps old names lowercase
    and a rename that only changes case leaves no redirect: an
    event about it discovers its project at once, `POST /v1/code/changes/{id}/preview` makes the
    project's preview, and one made by hand for the canvas's name takes the change under the new
    one (`Source::same_repo`). While a project's `required` rules hold the renamed repo its old
    name can't be taken (409, by a new repo or a rename); otherwise a new repo made at the old
    name takes it over (the redirect goes), as it does everywhere a name is kept. A visual review counts only with `checks.screenshot` on,
    a release check only with a `release`. Turning a rule off, turning previews off for the
    project, deleting the project, or taking the repo off its canvas lets go of its rules on the
    next pass (before its previews go). What's kept is roll code's, so this survives a restart
    or the discovering node changing: each sweep also lets go of the rules of any project whose
    previews are off or that's gone. Until roll previews first discovers a project after its rules
    turn on (the next pass), its rules hold nothing yet.
  - `roll preview create --repo acme/web --branch feat-x` (or `POST /v1/previews`) makes one for a
    branch with no change. It lives until it is deleted or its TTL passes.
- **One voice per pull request**: a Git URL service can be on two projects' canvases, the
  operator's and an admin's, with each project standing for it. Then each project that wants a
  branch gets its own preview of it, but only one posts `roll/preview` and the pull request's
  comment.
  - **Who posts:** of the projects with an active preview of the branch, the one that has had the
    service on its canvas longest (ties go by id). roll apps puts a service on the canvas of the
    project it's made in, so normally that's the service's own project. A project whose rules skip
    the branch has no preview of it, so it never silences the one that does.
  - **The quiet preview** says so on its sheet (`reported_by`). On the operator's projects that's
    the speaker's name; on a person's project it's "another project", since a person never learns
    another owner's project. Its row in the Previews tab carries a `quiet` tag, and its chip on the
    canvas says so on hover.
  - **Handover:** when the speaking preview goes (the service leaves that canvas, or its project's
    rules drop the branch), the next preview's own node reports at once. The comment is kept with
    the pull request, so the next preview edits the same one, and the preview that went doesn't
    say so (that could land after the next one's).
  - **A roll code change** has one preview, made by the first project with previews on that
    stands for its repo. roll code's `POST /v1/code/changes/{id}/preview` picks the project that
    has had the repo on its canvas longest.
- **Update**: every new head redeploys the services of the change's repo at that head. Services
  from the project's other repos run at their own branch of the same name when they have one (a
  feature split across a front end and a back end previews as one, as Signadot, Bunnyshell and
  Qovery do), else at their default branch's head, and are redeployed only when that head moves.
  A repo paired with another change runs that change's head instead ("Another change's service
  in this preview", below).
  This is Railway's "focused" environment, done the cheap way. Data
  branches stay (they hold the preview's own writes) unless the change resets them.
  - With `ignore_paths` set, a push whose every changed path (since the head the services run)
    is one it matches, and isn't `roll.toml`, redeploys nothing (Render's skipped deploys): the
    preview stands for the new head (its status, comment and `roll preview wait`) and says which
    one it `runs`. `paths` alone never skips a deploy: another service of the repo may run what
    it leaves out. The next push that touches anything else, measured from what runs, redeploys.
- **Production's browser checks** (Vercel's Deployment Checks with Checkly): roll apps runs a
  service's production browser checks (`checks[].browser`, a Playwright script) once on each
  preview head's deployment as it goes live (#790). The preview reads them from the `pv-`
  environment's `check_states`, a result counting only when it's of the live deployment, each
  pass from when the head is up until each has run, or 5 minutes after; they never hold `ready`
  up. They're on the record (`browser_checks`), the sheet (what failed, the check's own words
  made printable), `roll preview show` and the pull request comment ("Production's browser checks
  on this head: **1 failed** (`web: checkout`), 2 passed": names only). The screenshot and trace
  of a failure stay roll apps' (`read` on the service): the record names where (`files`), and the
  sheet opens them as the person looking, as roll apps' own Settings does (someone without `read`
  on the service gets nothing). The project's `browser_checks` rule:
  `report` (the default) shows them; `check` also posts `roll/browser-checks` on the head (pending
  while one runs, failing while one failed: for GitHub's branch protection); `required` also keeps
  the change from landing in roll (a `browser` blocker in `Code::blockers`, from the project's rule,
  never the change's) until they pass at its head. It waits until they were read at its head
  (`browser_checks_read`): a new head has none until its preview is up and roll apps is asked, a
  few minutes, and that isn't production having none. Read and empty is a pass. Live: `scripts/preview-apps.sh` gives production two
  browser checks, one the preview's page passes and one whose script throws, and the preview
  reads `home` passed and `cart` failed with its error.
- **Earlier pushes** (Vercel's per-push URLs): when a change's own service is redeployed at a new
  head, the head it ran stays reachable at `<service>-<head>-<slug>`, on the preview's same data,
  behind the same link, asleep until opened; the last 3 per service (an older one's container
  goes). For comparing before and after. A trusted change's only (an approval is for one head).
  Each runs on its own data: before the next head's seed or release, each branch (Postgres,
  Redis, search, NoSQL, bucket, stream) is branched again, all at once (measured 2026-11-23 under load 35–58: the push's setup step 3.8–3.9 s against 5.1–5.9 s one after another) (copy-on-write, masked as the preview's is) as that head left it, and the
  earlier push connects there, so a migration that renamed a column doesn't break the code
  before it. A copy that fails (its product down, a stream's tail slow to reach object storage)
  doesn't hold the push up: it's said in the activity, and that push shares the preview's data
  for that product (`own_data` names only the copies it has). An evicted push's copy that can't
  be deleted is said and deleted later (the next eviction, or the teardown); a reset, changed masks
  and the teardown wait for theirs. A copy's bytes count in the preview's cost, budget and `max_bytes` with its
  branches'. A copy goes with its push, and with the data it copied (a reset, or masking rules
  that changed: never served less masked than the rules say). Products that can't branch a
  branch share the preview's. A NoSQL copy inherits its branch's masking policy (a read policy,
  not a rewrite). A roll apps service's earlier push is that build started again, taking no
  traffic, with its copy's variables (roll apps' `POST …/deploys/{dep}/rollback {no_traffic,
  variables}`: names the environment has, sealed with that deployment); if that fails, the build
  itself on the preview's data (said in its activity, its copies dropped), and when a reset or
  changed masks drop its copy, the push goes with it (its variables can't fall back). Either way
  it's at a deployment's own URL (`<deployment>--<slug>` on roll apps' domain, never a project's preview domain;
  roll apps' `Deployment.url`), behind the same link (the token once, a cookie for that host) or
  sign-in: asked before the new head deploys, and kept only while the running build is the head
  it ran. roll apps keeps an environment's last 10 builds, so the 3 kept here stay; one it pruned
  answers roll apps' 404, not previews' 410 page.
  They're on the sheet, `roll preview show`, the change and the pull request comment.
  A link to one that's no longer kept says so: its host answers 410 with a page naming the
  service and the push and linking the service's latest (on roll's preview domain and on a
  project's own, there only for that project's previews; the latest 30 a preview evicted, gone
  with the preview), not a 404 that reads as a broken preview. On roll's runtime, a trusted
  change's private preview's page also starts it again on demand (Vercel keeps every
  deployment's URL): its "Start this push again" opens `/__roll/start-push` on that host, through
  the preview's own gate (the link's token it carried, or roll's sign-in for team access), a page
  that asks; only that page's own POST (this host's origin), from a visitor in by the link's
  cookie or a person's session (not a share link, not the CI bypass), and at most once a minute
  a preview, keeps it again in place of the oldest kept push of that service (whose container goes),
  at the same link, and the next request starts it, on the preview's data (its own copy went
  when it was dropped). The sheet ("Start again"), `roll preview start-push <preview> <revision>`
  and roll MCP's `previews_start_push` do the same through `POST …/pushes/{revision}/start`, by
  the preview's `gone` list, with the same limits (the caller's grant is the gate there, so a
  public preview's too). A fork's earlier heads never start again
  (`engine.rs::earlier_pushes_stay_reachable_at_their_own_urls`,
  `runtime.rs::service_hosts_reach_their_containers`).
- **A page loaded before a push keeps working** (Vercel's skew protection; roll apps'
  `run.skew_protection`): with `skew_protection = true` in `[preview]`, a request that names an
  earlier push goes to that push's own service (above), past the same gate, while the push is
  kept and for a day after it was replaced. A request names it with the `x-deployment-id` header,
  a `dpl` query parameter, or the `__roll_dpl` cookie every page load gets. The app knows its own
  push as `ROLL_DEPLOYMENT`, for its asset URLs and fetches (Next.js's `deploymentId`). A page
  load always gets the current push and a new cookie, so a reload moves a visitor on. The cookie
  is roll's and never reaches the app. A single-page app left open while someone pushes keeps
  loading its own chunks and calling the API it was built against, instead of failing with
  "failed to fetch dynamically imported module". This covers a trusted change's services on the
  runtime, the only ones whose earlier pushes are kept. A roll apps service follows its own
  `run.skew_protection` in its `pv-` environment.
- **From the pull request or roll's change** (Bunnyshell's and Uffizzi's comment commands):
  someone who can write to the repo comments, in the pull request's conversation, an inline
  review comment or any of the change's threads in roll, `@roll preview redeploy` (build and deploy it again), `reset` (its
  data branched again from the parents), `wake`, `sleep`, `keep [hours]` (past its TTL, 24 when
  not said, at most 720), `open /path` (the page the change is about, below) `sign-off @handle …` (who else signs off on its preview, "A sign-off from the people you name") or `with owner/repo#n` and `without owner/repo` (another change's service here, below); roll answers where it was asked with what it did, and the preview's
  activity names who asked ("@octo asked for its data reset from the pull request"). Readers and
  strangers get nothing, as with every `@roll` command (roll code's GitHub permission check).
- **The page a change is about** (Netlify's `@netlify /path`): a change that touches one page says
  which, and its preview opens there.
  - **Who says it.**
    - Someone who can write to the repo comments `@roll preview open /checkout`, where the other
      `@roll preview` commands are read. roll answers with where the link lands now.
    - The change's description has a line of its own, `Preview: /checkout` (the key in any case,
      one word after it, outside code). It's `Preview:` and not Netlify's `@roll /path`: an
      `@roll` in a description is a mention on a host, where `roll` can be someone's login, and
      everywhere else `@roll …` is a command to the reviewer.
    - `roll preview create --page /checkout` (`POST /v1/previews`' `page`, roll MCP's
      `previews_create`) sets it on a preview made by hand, or on the one the branch or change
      already has. A branch's preview has no comment and no description, so this is its only way.
  - **Which one wins.** The latest. A comment after the description's line wins over it, and the
    line is heeded again only when it reads otherwise than when it was last heeded. Taking the
    line out, or `@roll preview open /`, puts the first page back.
  - **What a page is** (`page.rs`'s `check`, the one check, made before anything is kept): a path
    on the preview's own address. It starts with one `/`, has no `//` anywhere, holds only
    letters, digits and `-._~%?=&+/`, and is at most 200 characters. So no scheme, no host, no
    backslash, no fragment and no markup: roll only ever writes it after the first service's own
    address, and no link it hands out leaves the preview. Anything else is refused where it was
    said, with the rule ("I couldn't: `https://…` isn't a page of this preview: …"); a
    description's line that isn't a page changes nothing and is said in the preview's activity.
    Whoever writes it into a comment checks it again there (`notify.rs`'s `page_link`).
  - **Code from outside.** A fork's description is its author's text: it names no page while its
    head waits for a writer, and a new head's description waits again (`ChangeInfo::may_run`).
    A comment counts only from someone the host says can push, on a head that may run, as every
    `@roll preview` command does.
  - **What it changes.**
    - The pull request comment's link for the first service is that page (a plain link: the
      comment can be public, so the link's token never goes there). The `roll/preview` status and
      the deployment keep the service's address.
    - The record has `page` and `open_url` (`share_url` at that page; a credential to a grant
      without reveal, as `share_url` is). `roll preview open` prints it for the first service,
      and the dashboard's Open goes there and names the page.
    - A screenshot run takes it first, ahead of the project's widths, modes and `checks.pages`,
      listed there or not, so a run's ten pages never leave it out. `/` stays the screenshot
      itself (its speed, accessibility and links). It leads the other pages in the record's
      `pages`, the comment and the visual review.
    - Main's preview takes the pages its open changes are about beside its own (asked once a
      head), so the change's page has main's to be compared with and reviewed against. Never a
      fork's page, approved or not: main's preview is signed in (`checks.login`) on the project's
      data, and which of its pages are pictured isn't a fork's to choose.
    - A page said in a comment or with `page` takes the screenshots once more at the same head,
      with that page first. A description's line reaches the screenshots at the change's next
      run (its first, when the line is there from the start): an edit of a description starts no
      browser.
  - **Kept** on the preview, so across pushes, for as long as the change has that preview.
  - **Tests:** `engine.rs::a_writers_comment_sets_the_page_and_the_comment_links_to_it`,
    `a_page_off_the_preview_or_from_outside_is_refused`,
    `the_page_a_change_is_about_is_taken_first`.
- **Another change's service in this preview** (Signadot's route groups): a feature split across
  two repos whose branches aren't named alike, or one change tried against several of another
  repo's, previews as one when someone says which.
  - **The command.** `@roll preview with acme/api#481`, where the other `@roll preview` commands
    are read, on this change. From then on the project's other repo `acme/api` runs here at the
    head of its change #481, in place of its usual head (its branch of this change's name when
    it has one, else its default branch). `#481` is the change as people call it: its host's
    merge request of that number, else the change roll numbered so that isn't a merge request's
    (GitLab's `acme/api!481` reads the same). One change per repo: saying it again for the same
    repo replaces it, and a project of three repos can pair two.
  - **Who can ask.** Someone who can push to this change's repo, as for every `@roll preview`
    command, and to the other repo too. roll code vouches for them there
    (`code_control::ext::Commenter`, `hosts::commands::Who`), read when they ask:
    - in a thread in roll, their own rights in roll code on the other repo (write);
    - on GitHub, a comment whose association says inside (`OWNER`, `MEMBER`, `COLLABORATOR`)
      from a login GitHub says can write to the other repo's GitHub repository;
    - on another host, the same account on the same host (its kind and address), where that
      host says it can push to the other repo.

    An account on one host is nobody on another, so a repo that isn't on the commenter's host
    (or is only in roll) is one roll can't vouch for them on from there: refused, and the answer
    says a thread in roll works.
  - **What it's checked against** (`engine/with.rs`'s `pair`, the one place), in this order,
    nothing of the other repo read before the first two hold:
    1. the other repo is on this preview's project's canvas and the project stands for it
       (`Workspace::trusts`: anyone may put any repo on their own canvas), and it isn't the
       change's own repo;
    2. whoever asked can push to it;
    3. `#481` is an open change of it whose code is the repo's own. **Never a fork's head,
       approved or not**: an approval is a writer of that repo letting it run in that change's
       own preview; here it would run with this project's data and secrets on a decision nobody
       made for this project.

    Each refusal is answered where it was asked, saying which ("I couldn't: `acme/api#482` is
    code from outside `acme/api` (a fork's), which never runs in another change's preview,
    approved or not"), and nothing is kept. A fork's own change (this one) still pairs only once
    a writer approved its head, as it runs any command.
  - **Following it.** Each discovery reads that change again (`follow_with`): a push there moves
    the head, and the repo's services are redeployed here at it (nudged by the push, as a branch
    of the same name is). When that change lands, closes or is deleted, when its code stops being
    its repo's own, or when the project stops standing for its repo, the pairing ends: the repo
    is back at its usual head, and the preview's activity says so ("acme/api runs at its usual
    head again: it ran acme/api#481's, and that change landed or closed"). A pairing is the
    preview's: it stays across this change's pushes and goes with the preview.
  - **Whose word it runs on.** The asker's rights are read when they ask, not again later: the
    code that runs is a branch writers of the other repo pushed, in a project that stands for
    that repo, which is what a branch of the same name already runs here without anyone asking.
    What's read again every time is what could turn it into outside code.
  - **Taking it back.** `@roll preview without acme/api`, from someone who can push to this
    change's repo (nothing of the other repo is read, so no more is asked of them).
  - **Where it shows.** The record's `with` (one per repo: the change, its numbers, the head it
    follows, where it's shown, who asked; `GET /v1/previews/{id}`). The pull request's comment has a line per pairing ("`api` runs
    [acme/api#481](…) at `9c1d2e3f4a`, until that change lands or closes"), the change's summary
    in roll code carries the same (`preview.environment.with`), and the dashboard's sheet says it
    under each of that repo's services, linked to the change.
  - **Tests:** `engine.rs::a_writer_of_both_repos_runs_another_changes_service_in_the_preview`,
    `pairing_with_a_fork_a_repo_you_cant_push_to_or_one_outside_the_project_is_refused`; roll
    code's side in `github.rs::roll_commands_from_github_comments`.
- **Watch paths** (Railway's watch paths, Render's per-service build filters): a `roll.toml`
  service lists the paths whose change rebuilds it (`[preview] watch = ["web/**",
  "package.json"]`, gitignore-style as `paths` reads them; at most 50, no `!negation`). A push to
  the change that touches none of them, nor `roll.toml`, keeps the build the service runs: no
  build, no redeploy, and a start at the new head runs it ("kept web's build at 3f2a…: the push
  to 9c1d… touched none of what it watches", in the activity). A path list that can't be read, a
  pattern that doesn't parse, a deploy hook's rebuild or a fork's change (its approval is for one
  head) rebuilds it as before. Like an earlier push, the kept build runs on data the new head's
  release may have migrated. Empty (the default): every push rebuilds it.
- **Crons**: a roll apps cron service, and a service's scheduled commands and calls, are deployed
  in a preview like anything else, but the schedule doesn't fire unless the project's `crons` says
  so (roll apps' `scheduled: false` on each `pv-` environment): a preview nobody looks at runs no jobs, and a nightly digest doesn't mail anyone
  from its copy of the data (Heroku's review apps leave the scheduler out too). A roll apps
  without the field refuses it as unknown and the environment is made without it (its schedule
  runs, as before).
- **How it came up** (Vercel's and Render's deploy steps): each head's timeline is on the
  preview's record (`timeline`: when converging it started, and when each step first finished:
  `data`, its branches made or kept and masked; `copies`, when it took any, the earlier push's
  own copies of them; `setup`, seed, release and schema read; `deploy`,
  every service live; `checks`, health paths answered; `ready`) and the sheet ("Up in 9.4 s: data
  4.1 s · setup 1.2 s · deploy 3.0 s · checks 0.4 s", the steps so far while it's on its way). A
  push starts a new one; a push that keeps the services shows how little it took.
- **Warm after a push**: once a new head is deployed, the change's own services are woken (after
  the pass, a few at a time), so the first visit, usually the pull request comment's link,
  doesn't wait for a cold start; they sleep again after `sleep_after` unused. Not a preview
  someone put to sleep, and only on the node that holds its lease. About $0.002 a push here;
  `warm: false` turns it off.
- **Sleep**: a service with no requests for `sleep_after` (10 minutes by default) is frozen
  first: its container is paused (`docker pause`), keeping its memory (12–22 MiB for the
  measured service) and using no CPU, and it reads and costs as asleep. A visit in that window
  thaws it: 48–72 ms to the first response on this machine, where a cold start is 3.3–3.9 s.
  After `ROLL_PREVIEWS_WARM_MINUTES` (480, a working day; 0 stops at once) it's stopped for good,
  and a node keeps at most `ROLL_PREVIEWS_WARM_MAX` (32) frozen, stopping the oldest past it, so
  the window costs no more memory than 32 frozen services however long it is. A frozen service
  doesn't hold its data up: measured (2026-11-17), the preview's Postgres branch suspended within
  five minutes of its services freezing and stayed suspended while they were frozen, so a longer
  window keeps the next visit at tens of milliseconds without keeping a database running (the
  window was 30 minutes until then). A
  request that lands just as a service freezes thaws it again at once. A frozen service keeps
  its dynamic credentials renewed (its process comes back with them). Docker only: Fargate has
  no pause, so services there stop. Sleep asked for (`roll preview sleep`, the sheet's Sleep)
  stops at once. Otherwise a request to any URL of the preview wakes it. It's held for up to
  60 s; after that the visitor gets the waking page ("What a visitor sees", below). Data
  products sleep on their own and wake on connect. `scripts/preview-cost.sh` checks a frozen
  service thaws (the same container, within 1.5 s).
- **What a visitor sees** (Vercel's, Netlify's and Render's deploy states) when a preview's
  service doesn't answer: roll's own page (the Horizon mark, dark or light as their system is),
  only once the preview's gate let them in, so a private preview says nothing of its state to
  anyone else.
  - Deleted (still being torn down, or gone): "No preview here", a 404 that's the same, header for
    header, as a host that never named a preview, before the gate too.
  - Waiting for approval (a fork's head, `awaiting_approval`): it says a writer of the repo
    approves it on the change, names nobody, starts nothing, and looks again every 30 s.
  - Waking: each of the preview's services as it is on the node (the one asked for first, with
    how long it has been starting), and its usual time to wake once that node has timed one (the
    middle of the service's last 5 cold starts there; none are kept anywhere else). It looks
    again every 2 s (`Retry-After: 2`); the busy service's accent dot breathes once a refresh and
    stands still under reduced motion. About 2 KB.
  - Didn't start (502): which service and at what step, in roll's words: its own start (its
    command exited, it didn't answer in time, its container) and, when the preview's latest push
    failed before it was up, the timeline step it stopped at (its data branches, setup, deploy,
    the health check). Never its error or output, which can carry its code's secrets. A person
    let in by a session of team access (signed in to roll, may open the project's previews) gets
    a link to the preview's sheet, where its logs are; everyone else reads "Its team can read why
    in roll". With link access roll can't tell who a visitor is, so nobody there gets the link.
- **Reset**: `reset_every` (`0` off, or hours) re-branches every data resource from its parent's
  current state on a schedule. `POST /v1/previews/{id}/reset` does it now, for all resources or
  the ones named.
- **Restore points** (Neon's snapshots, Railway's volume backups): the preview's data saved as it
  is now and put back later, after a test run, a demo or an agent changed it. `POST
  …/restore-points` `{label?}` saves one: a copy-on-write branch of each branch whose product
  can put a branch back (`Brancher::restores`: Postgres, pg-control's reset with `from`,
  so the branch keeps its endpoint, `DATABASE_URL` and role; NoSQL, a zero-copy branch cut at a
  whole second, put back by NoSQL's point-in-time restore of the preview's own branch to that
  second, in place with the same id, endpoint and credentials, within its 7 days of history:
  what was written in the fraction of a second before saving isn't in the point; Redis, the same
  way, through redis-control's branch `at` and its restore in place, within the database's
  `history_retention_s`: the same id, `REDIS_URL` and password, its clients disconnected;
  streams, a branch of the preview's stream (its chunk rows name the same objects), put back by
  branching that copy again under the preview's stream's name, since a stream's offsets only move
  forward: a new stream id and key, so its services are deployed again with them, and the point
  outlives a reset; search, a copy of the preview's branch made without `at`, put back by roll
  search's reset `from` in place: only indices, data streams and their aliases come from the
  copy, and the branch keeps its id, password, data key, API keys, browser keys and settings as
  they are now, so the services' credentials still work; an empty point puts back no indices,
  security kept), at most 3 per preview. `POST
  …/restore-points/{point}/restore` puts the data back on the next converge, as a reset does:
  the services sleep meanwhile, and the seed doesn't run again (the point holds what it made).
  A reset that makes a new branch (Redis's, a new database; search's) deletes the points' part of
  it: they go back only into the branch they were saved from (`Brancher::points_need_their_branch`).
  Search reads its reset's answer by its `reset` field, never its message: `applied` is put
  back; `dropped` (the branch was written meanwhile and stays as it was), a 400, or a 404 for a
  copy that's gone is final, and the activity says the point wasn't put back; `pending` is
  recorded by roll search and applied by the branch's next load, so it's never sent again and
  counts as put back ("it applies when the services start"); any other 409, 503 or 5xx recorded
  nothing and is tried again at the next converge. `own_bytes` keeps counting only the branch's
  own data through resets and copy deletes, so cost and `max_bytes` read it as before.
  A point is masked as the branch was. New masking rules delete the points masked by the old
  ones, and a point is never put back under rules other than its own. A resource moving to
  structure-only, or no longer wanted, takes its points with it, and the preview's deletion
  deletes them all. Saving and putting back say who asked in its activity. Buckets aren't saved
  yet: roll storage refuses to delete a bucket that has branches, so a bucket needs a put-back on
  roll storage's side (Next). The sheet's Data branches has them (Save now, Restore, Delete);
  `roll preview points <id> [--save [label] | --restore <point> | --delete <point>]`. Checked
  live in `scripts/preview-cost.sh` (a table made after the point is gone once it's put
  back, on the same `DATABASE_URL`). Its services sleep for it and, as after a reset, the preview
  settles asleep when it was idle (the next visit wakes it) or ready. Measured on this machine
  (2026-11-24): asked to ready again in 12.8 s, the Postgres branch back in 5.3 s of it (its
  compute stopped, the point copied in, started again) and the services healthy at 12.3 s. `a_restore_point_puts_the_data_back_without_seeding_again`,
  pg-control's `branches_are_isolated_copies` (a reset from another branch).
- **Deletion**: when the change lands or closes, or after `ttl` without a push or a visit
  (7 days by default). `DELETE /v1/previews/{id}` deletes it at once. Deletion removes, in this
  order: services, the secrets environment, then every data branch. Each step is idempotent, and
  the preview row goes last, so a crash restarts the deletion.
  A day before a preview goes (its TTL, its keep or a branch preview's fixed expiry running out;
  a quarter of a shorter TTL ahead), the change, its pull request comment, the sheet and its
  activity say when, and how to keep it; using it again takes the warning back when using it
  pushes the time back.
  Both happen on time: the warning and the end are the preview's due times (`discover_at`),
  read by the pass at that time (15 s at most; "Converging" below), not at the next sweep.
  A change's preview deleted by its TTL or by hand stays deleted until the change's next push
  (`dismissed(change_id, head)`).
- **Limits**:
  - `max_previews` (10 by default): previews beyond it wait as `queued`, oldest change first,
    until one is deleted.
  - `max_usd_month` (no cap by default) is the project's monthly budget for previews. Once what
    they've cost this month reaches it, new previews wait as `queued` (saying why), and the
    running ones carry on. Previews deleted this month still count (`spend`, a per-project,
    per-month ledger). When the month's cost passes 80% and then 100% of it, each of the
    project's repos gets a `budget` event (webhooks, the event stream and automations) with
    `{budget: {project, project_name, percent, spent_usd_month, max_usd_month, action, lifted?}, dashboard_url}`,
    once per level per month and budget (raising the budget alerts afresh). It's recorded after it's queued, so a
    crash repeats one rather than losing it, and every live preview's activity says so.
  - `budget_action` (`"notify"` by default) is what a spent `max_usd_month` does besides that.
    `"sleep"` also puts the project's running previews to sleep and stops its optional runs until
    the budget is raised or the month ends ("A budget that stops spending", under Cost).
  - `max_bytes` (10 GiB by default) is a cap on the bytes a preview's branches and its earlier
    pushes' copies own. A preview over the cap goes to sleep with `error` and stays asleep until
    resetting it brings it back under or the cap is raised: a wake (`POST …/wake`, the sheet) is
    a 409, roll apps' services included, and a visit doesn't start its own services. Its roll
    apps services are kept down there too: their `pv-` environments are paused (`PUT …
    {paused: true}`, Render's Suspend), so a visit gets roll apps' "Paused" page and wakes
    nothing, deploys and jobs wait. Under the cap again, its next converge or a wake resumes
    them (only what previews paused: `held_down`). Live: `scripts/preview-apps.sh` caps a
    preview's 2 MiB Redis copy at 1 MiB, a visit to its service answers 503, and a wake under a
    raised cap lifts the pause. `a_preview_over_its_size_cap_stays_asleep`.

### Pull requests into another branch

A pull request whose base isn't its repo's default branch (a stack's upper pull request, one into
a release branch) is a change like any other in roll code, with its base branch kept
(`Change.base_branch`; docs/code/hosts.md, "Merge requests into another branch"). So it gets its
preview and its comment by the same rules as one into the default branch: the project's
`branches`, `drafts`, labels and title words decide, and a fork's waits for `approve-run` at its
head. This holds on GitHub and on every other host roll code connects.

- **What it's compared with.** Its base branch's preview, when the project has one of that branch
  of the same repo:
  - a preview of the branch itself (`roll preview create --branch release/2`, a branch the
    project previews), first;
  - else the preview of the change whose branch it is (a stack's lower pull request).

  With neither, it's compared with main's preview, as a change into the default branch is (the
  repo's default branch's, else the project's baseline). One choice serves its pages (the visual
  review and `roll/visual`), its routes and its errors (`roll/regressions`).
- **Saying which.** Every comparison keeps the branch it was made with (`base_change.branch`,
  `visual_review.branch`, `slower_routes.branch`, `new_errors.branch`), and the comment's lines
  name it. A preview of such a change also carries `base_branch`, and its comment says, once it
  has been compared, either "Into `release/2`: compared with `release/2`'s preview." or "Into
  `release/2`, which has no preview in this project: compared with `main`'s instead."
- **Where it left the branch.** Compared with its base branch's own preview, the pictures are the
  ones that preview kept at the head where the change left the branch (as with main's), else its
  latest. A change's preview keeps no history by head, so a stack's upper change is compared with
  the lower one's latest pictures.
- **When the lower one moves.** After a change's own screenshot run, the changes into its branch
  are compared again, and report when their comparison moved.
- **When its base moves.** Retargeted on its host (or moved to the default branch when the branch
  under it merged), the same change follows in roll code, and its preview with it: discovery
  reads the new `base_branch`, compares its pages with that branch's preview at once, says so in
  its activity and reports. Nothing is made twice.
- **Which `roll.toml`.** Its services, seed, release and checks are its own head's, as any
  change's. The rules that hold a landing are the project's and the default branch's. They're
  still shown on it, and decide nothing: roll never lands a change into another branch (its host
  merges it), so no `required` rule is lifted by being into another branch, and none is needed.
- **What stays main's.** Main's code on its migrated data, the replay of main's requests, the
  toolbar's Main and the stories main's preview takes for its changes are about the default
  branch, and stay so.

Tests: `a_change_into_another_branch_is_compared_with_that_branchs_preview` (previews);
`a_pull_request_into_another_branch_is_a_change_its_host_lands` (GitHub) and
`a_merge_request_into_another_branch_is_a_change_its_host_lands` (another host) in roll code.

### Converging

Every preview row holds the desired state (`active`, or `deleted` once it should go), what was
made so far (each resource's branch id, each service's deployed revision), and the observed
state. A pass of the reconciler:

1. **Discovers.** For each project with previews on, it reads the open changes of its repos
   (`code.db`), adds a preview for each change that matches the rules and has none, and marks
   `deleted` the previews whose change landed or closed, or whose TTL has passed.
2. **Converges each preview that isn't settled**, in order. Each step finds what exists before it
   makes anything:
   1. A deleted preview runs its deletion (above).
   2. A fork's head that isn't approved stops the preview's services and waits as
      `awaiting_approval`. Its data branches stay.
   3. Every data resource without a branch is branched, as `pv-<preview id>` on its parent, all
      of them at once (each records its own progress; the first error is the converge's once
      all are done: 14 s from change to ready with eight products, against 16.6–18.4 s one
      after another). The
      name is the idempotency key: the adapter looks the name up under that parent first, and
      checks that it is a child of that parent. A crash between "branched" and "recorded" finds
      the branch the next time.
   4. A due reset runs.
   4b. On fresh data (anything just branched or reset), the project's `seed` runs once:
       `sh -c <run>` in `<image>`, in the change's tree, with the preview's secrets (resolved
       as services get them) and the branches' variables on top, like a check. Use it to anonymise production rows, run migrations or load fixtures. It runs
       before services deploy; a failure fails the preview with the output's tail, and is
       retried. With `seed.base` the fresh data comes from a seeded base instead, seeded once
       ("Seeded once, branched many").
   4c. At each new head (and again on fresh data), the project's `release` runs the same way:
       migrations, like Heroku's release phase or Render's `preDeployCommand`. Services deploy
       only after it succeeds; a failure fails the preview and leaves its services on what they
       ran.
       How long it took is kept (`release`: `{head, ms, before_ms}`) and said on the sheet, the
       change page and the pull request comment ("Its release (migrations) took 2.4 s on the
       preview's data, 1.3 s slower than the push before"), since the preview's data is the
       parent's: a migration that's slow here holds its locks on production as long
       (PlanetScale's deploy requests show this before a merge). The time is the whole job's,
       container start included (live: the change carries it).
       The locks it held that make others wait are said beside it (PlanetScale's safe migrations,
       squawk's lint, measured instead of guessed): while the release runs, each Postgres branch's
       `pg_locks` is read every half second (`Brancher::locks`, as the superuser, the catalog's
       names only, other sessions' granted locks on user tables), and the strongest per table from
       `SHARE` up (writes wait; `ACCESS EXCLUSIVE`, reads too) is kept with how long it was seen
       (`release.locks`, `[{table, mode, ms}]`, 10 at most): "It held ACCESS EXCLUSIVE (reads and
       writes wait) on `public.orders` for 41 s: on production it would hold them as long", in the
       comment and on the sheet (`LOCKS_SQL` checked against `postgres:18-alpine` with a session holding `LOCK TABLE …
       ACCESS EXCLUSIVE`. The live script's release doesn't take one: on ai-server a job's
       container can't reach the host's Postgres, ufw drops Docker's bridge to the host).
       A preview's data is as old as its branch (days, on a long-lived change), so the release
       can be rehearsed on today's: `POST …/rehearse` (`roll preview rehearse`, the sheet's
       "Rehearse on today's data", 202) asks the next converge, at the change's head, to branch
       each Postgres parent as it is now (`<preview>-r`), mask it by the project's rules before
       anything connects, run the release once more with those branches' variables in place of
       the preview's (by value: a branch's URL is its own role's; the ones roll makes from it,
       `PGHOST`, `PGUSER`, `PGPASSWORD`, `PGOPTIONS`, and a link's names made from them, too, so a
       release that reads those never runs on the preview's own branch), then delete them
       whatever happened. `rehearsal` (`{head, by, at, ok, ms, error}`, `ok` null while it waits)
       says how it went beside the release's time, at the head it's for only (one asked at an
       earlier head never runs, and an earlier head's outcome isn't shown); a failure is said
       (masked, one line; on the change only to who can write to the repo), never the converge's, and it runs once a head. With
       `release_checks` (`check` or `required`, off by default) roll rehearses it at every head of
       a change instead, queued or not, and with `required` the change can't land in roll until,
       at its head, with its preview settled there (main's code runs before it settles), the
       rehearsal passed and main's code didn't break on its migrated data (step
       4e; `release` on the change's blockers: "its release hasn't been rehearsed on today's data
       at its head yet", "its release failed on today's data: see its preview", "main's code breaks on its
       migrated data: /orders (500): expand first, contract in a later change"). Rehearsed at each
       head before it's queued, the blocker never waits on the queue that would ask for it; a
       preview with no Postgres branch has nothing to rehearse, and a check of main's code that
       couldn't run (no preview of main, a branch that can't be copied: its `error` on the preview),
       has nothing to say, so neither holds anything back
       there (`queue.rs::blockers_keep_changes_out_of_the_queue`, the `release` case). With
       `rehearse_when_queued` (off by default: each is a fresh branch, its masking and a release
       run) roll asks for one itself when the change is queued to land in roll code, at that
       head: the change becoming queued wakes a settled preview at once, before the queue lands it
       (`engine.rs::a_rehearsal_runs_the_release_on_a_fresh_masked_branch_then_drops_it`).
   4d. Once per head, the Postgres branches' schema is compared with their parents' (see
       "Schema changes").
   4e. Main's code on the change's migrated data (pgroll's and Reshape's expand/contract,
       tested on real data instead of assumed): while a change deploys, the version before it
       still serves, on the schema its release just changed. So once per head of a trusted change
       whose release changed the schema, after its services are up and healthy, main's code runs
       again, taking no traffic: on roll apps, main's live build of each of main's services (roll
       apps' rollback with variables, as an earlier push's own copy does); on roll's runtime,
       main's revision of each of the change's repo's services, in the change's preview as
       `<name>@main` (the other repos' services run main's code there already), at a host no
       visitor reaches (`?dpl=` and skew cookies name pinned pushes only), its variables held in
       memory while it runs (they're the copy's credentials) and stopped after. Both run on a copy of every one of the change's
       branches as the release left them (`<preview>-m<head>`, copy-on-write, masked as the branch
       is; named by the head, so a copy a crash left is never an earlier head's), never on the
       change's own (a second consumer on its queue, writes to its bucket): a branch its product
       can't copy stops it, saying which. Main's own branches' variables are swapped for the
       copies' by value (and the ones roll
       makes from them). Its pages, `/` and the project's `checks.pages` (10 at most; the other
       services `/`), are read there and on main's preview; a page that answers on main's data
       (below 500) but not on the change's (a 5xx, or no answer) broke. The copies go after,
       whatever happened. `main_on_change` (`{head, at, ms, pages: [{service, path, status,
       main_status}], error}`) has it at that head, the sheet and the pull request comment say it
       ("Main's code breaks on this change's migrated data: `/orders` answers 500 (on main's
       data, 200)… expand first and contract in a later change"), and the activity too. Only a
       trusted change: main's build reads the copy with main's (or the preview's) secrets. Where it
       can't run (no preview of main, a branch that can't be copied) `error` says
       why and nothing is said on the pull request.
   5. The secrets environment `pv-<preview id>` is ensured (base, overrides, resource URLs).
   6. Every service whose revision is not the one it should run is redeployed (the change's head
      for its repo; for the others their branch of the same name, else their default head), all
      of them at once. Every outcome is kept before the first failure fails the converge, so a
      service that deployed isn't deployed again. Measured on 2026-11-18 with two roll apps
      services, six interleaved pairs in both orders under 32–79 load: a push with cached builds
      is live again in 4.2 s against 5.8 s one after another (medians; at once won 5 of 6, the
      sixth a tie). A first push with cold builds is no faster (CPU-bound: two builds share the
      cores), within the noise in both orders.
   7. The preview becomes `ready` (or `sleeping`), and the change and the PR hear about it.
   Every write that asks for a converge (a push, a delete, a reset, a refresh) bumps the row's
   `generation`. A converge settles a row only if its generation hasn't moved since it started,
   so a delete or reset that lands mid-converge is never lost. A branch the product made whose
   id never got recorded (a crash, a timeout) is found by its name when the preview is deleted.
3. A step that fails records its error on the preview (`failed`) and is retried with backoff
   (15 s × 2ⁿ, at most 10 minutes). Nothing else is undone. The preview says how many failed in a
   row (`attempts`) and when it's tried next (`next_at`; none while it's being tried), and the
   sheet says it beside Refresh ("attempt 3, next try in 2 min").
4. A preview that goes (landed, closed, stale, deleted) first runs the project's `teardown`
   once, the way the seed runs, before its services, secrets environment and branches are
   removed, like Heroku's `pr-predestroy`: what the preview's code made outside roll with its
   own keys (a payment provider's test webhook, an OAuth redirect URI, a DNS record) is cleaned
   up while everything it needs is still there. It runs only at a head the preview ran (a
   fork's push nobody approved never runs it; the approved head before it does), not again
   when a removal after it is retried (a crash during the job itself runs it again, so make it
   safe to repeat). A failure doesn't keep the preview: it's in rolld's log and the activity, and
   the change is told as the preview goes (`Code::report_environment_gone`): the `preview` event
   carries `teardown` (its exit code and output's tail), the change shows it to who can write to
   the repo (`preview_teardown`), and the pull request's comment says that it failed and links
   to the change. The output itself is never in the comment.

The reconciler passes every 15 s, and right away when something is asked of it or roll code
says something changed. What a pass costs follows what changed, not how many projects and
previews there are:

- **A pass converges only the previews that are due**, read by `next_at`'s index
  (`Store::due_rows`): with nothing due it reads no preview.
- **A pass discovers only the projects something named** (`Engine::want`):
  - a roll code event's repo's projects: a `change` or `push` event, a landing, or a branch set
    with neither (a GitHub mirror's branch moved with no change on it, or deleted, or imported:
    roll code's store says it, `Store::subscribe_refs`, on the node that set it; it's no webhook
    event) names its repo (`Source::repos_changed`), and the projects with that repo on their
    canvas are looked up (`Workspace::projects_of`). A `work` event names only its work item, for
    the notes;
  - the project of a request (a preview made, refreshed, reset or deleted, its rules saved, a
    deploy hook, a Git URL service's push);
  - the project of a preview that was just converged (a slot it freed, its head's browser
    checks, a notice that's due);
  - a project the workspace says changed (`Engine::hear_workspace`): a resource put on its
    canvas, taken off it or moved to another project (`Workspace::on_canvas`), the project
    deleted, a member added, removed or given another role, a group's role, a resource given
    a home in it. A repo taken off a canvas, or one the project no longer stands for after a
    member left, has its previews go on the next pass;
  - a project with a preview whose time has come (`Store::discover_due`). A preview's row keeps
    when its project is next due whatever is heard of it (`discover_at`): when its warning
    starts, then when it goes (its TTL, its keep or a fixed expiry). The discovering node reads
    the projects that are due by that column's index on every pass, so **a preview goes when
    its TTL ends**, and says it's going when its warning starts, on the pass at that time
    (15 s at most). One used meanwhile is due early: its project is discovered, nothing is
    found to do, and its due time moves on. A `keep` asks for its project at once.
- **Every project is discovered on the sweep**, every 60 s (`Config::discover_every`), and at
  once when roll code's feed lagged (or its store's landings or branches did). The sweep is the
  safety net under all of the above, and the only thing that finds what nothing says:
  - a repo whose owner changed in roll code, or a resource's home moved to another project
    (the workspace tells the project that gained it, not the one that lost it);
  - a settled preview's usage, and the reset and idle schedules.

  The broadcasts are only nudges, so a dropped event or branch costs one sweep at most. A sweep that's
  wanted stays wanted until it has read the projects: a read that fails leaves it for the next
  pass.
- **The timer pass's housekeeping reads only what's due or runs here**, never every preview,
  however many passes events wake in between (a burst of events is one pass):
  - dynamic credentials by their own rows (`leases`), bypass makers by when they're next
    checked;
  - log drains by what the node's runtime runs (`Apps::running`: the services `status` would
    say are running, from the runtime's own table). A preview's project is read once when a
    service of it is first seen running, and its row again only when a follower is about to
    start (never for one that's going);
  - refused egress by the active previews of the projects whose rules hold any preview to
    listed hosts (`Store::egress_watched`). `settings.egress_watch` says which projects those
    are; it's derived in the rules' own write (`put_settings`) and again on the sweep, for
    rules a node on an older version stored.

  Each still asks the cluster whether this node holds the preview before it acts on it.
  With 40 projects and 400 settled previews an idle timer pass makes 6 store calls on the
  discovering node and 4 on any other, and reads no preview (it was 45 and 44 calls, and all 400
  rows, on every node every 15 s). Ten services running on the node change nothing once each
  preview's project has been read; a project whose rules list egress hosts adds its own
  previews' rows and one read of its rules.

In a cluster, discovering previews is one node's job (`singleton("previews")`). roll code's
events are heard on their repo's owner, and a preview is converged on its lease's holder: either
may be another node. That node writes the projects it wants discovered to `discover_wanted`, as
its pass starts and again once its converges end, and the discovering node takes them on its
next pass (one read when there are none; `*` in a project's place asks for the sweep, when that
node's feed lagged). A node that discovering passes to sweeps on its first pass, since what the
node before it still held in memory is gone. Each
preview has a lease of its own (`preview:<id>`), placed by rendezvous so previews spread over
the nodes, and the lease's holder converges it, runs its services and serves its hosts: every
node reads the previews that are due, and converges only the ones it holds. The other nodes
forward its hosts, and its `sleep`, `wake` and `logs`, to that holder, and a node that loses a
preview's lease stops its containers. Only the reconciler writes a preview's resources and
services. The API writes only the desired state (and asks the reconciler to run).

### Kept output

A failed build or start used to leave its last 30 lines in the error, and a service's logs went
with its container (Vercel and Render keep each deployment's build log). Now each start's and
each job's output is kept per head and attempt (`kept_output`, `engine/kept.rs`):

- **A start**: everything a `roll.toml` service's container printed, read as the container goes
  (a start that failed, a sleep, a redeploy, a removal; `docker logs --tail 20000`), under the
  head the container started at. `ok` is false for a start that never came up.
- **A job**: the project's `release`, `seed`, a rehearsal and `teardown` (gone with its preview),
  and a service's `build` (`build:<service>`, at the head its start was at; `[preview]`), its
  whole output as it comes (code-preview's `Tail::watching`), not only the tail the error
  quotes. roll apps' `run.preview_seed` runs in roll apps, whose deployment logs keep it.
- **Masked** as the preview's logs are, with the same masks, in the engine before it's stored
  (nothing is kept when they can't be read), and stored as the preview's error is (its tail was
  already there).
- **Bounded**: a start's or job's end, 1 MiB at most (cut at a line, `cut`), for the newest 3
  heads, and each head's newest 5 attempts (`store::KEPT_*`). The attempt is the preview's
  `attempts` plus one when it ran (a retry after a failure is the next); the same start or job at
  the same attempt again replaces it (a sleep after a wake). It goes with its preview.
- **Read** through the logs route: `kept` lists them, `?head=&attempt=&service=|job=` reads one,
  and a running job is followed live with `?job=release&follow=1` (the same server-sent events
  as a service's logs, masked line by line). The sheet's Logs tab has a head and attempt picker,
  newest first. `a_failed_starts_output_is_kept_masked_after_its_container_and_capped`,
  `only_the_last_three_heads_output_is_kept`, `attempts_and_next_at_follow_the_backoff`.

### Seeds

Two seeds fill a preview, one job each:

- **The project's `seed`** (step 4b above) fills roll's branched data: it runs on the fresh
  branches before any service deploys, in the change's tree, with the preview's secrets as services
  get them. It reaches what previews branches (Postgres, Redis, search, buckets…).
- **roll apps' `run.preview_seed`** (`[app.run] preview_seed` in the service's `roll.toml`, read
  from the default branch's, never the change's; Heroku's `postdeploy`, Render's
  `initialDeployHook`) is the app's own first-deploy command: it runs in the app's image after
  the `pv-` environment's first deploy goes live, and reaches what only the app reaches, its
  template previews (MySQL, MongoDB, RabbitMQ: an empty volume and sealed passwords of their own,
  never production's). On a fork's preview it runs against those empty template previews only.

So a first run goes: previews' branches, the project's `seed` (or its seeded base, below), the
deploy, then `run.preview_seed`. A reset of the whole preview's data (asked for all of it, or the project's
`reset_every_hours`) goes: branched again, roll apps' own data reset (`POST …/environments/pv-…/
data/reset`: its template previews emptied, `run.preview_seed` due again; asked again while it
answers 409, nothing on an older roll apps), the project's `seed`, the redeploy, then
`run.preview_seed` once that deploy is live. A reset of one resource leaves the template previews
as they are. The activity says what was emptied, or why it wasn't.

#### Seeded once, branched many

A slow seed (fixtures, a generated dataset) ran again for every preview. Neon's and Supabase's
seeded parents are paid for once; with `seed.base` (`"seed": {…, "base": true, "inputs":
["seed/data.sql"]}`) so is roll's (`engine/seeds.rs`):

- **Once, into a base.** The first preview that needs it makes a seeded base: a branch of each of
  its data resources, made from the resource's masked base where it's masked ("Masked once,
  branched many"; masked first, then seeded) and from the parent otherwise, and the seed runs on
  those, once, in the default branch's tree at its head, with the preview's environment pointed
  at the base's branches (by value, as a rehearsal's is; refused if any of the preview's own
  branches' values is still in it). The preview's own branches, made only to read that
  environment from, go, and its next converge branches from the base like every other.
- **Branched many.** A preview whose data is all fresh (just made, or all of it reset: a reset
  Postgres branch is branched again under `seed.base`, as a masked one is) branches each resource
  copy-on-write from the base and runs no seed. Its `release` still runs on that data. A seed
  that writes a preview's own values (its URL, `ROLL_PREVIEW`) into its rows gets the maker's:
  keep `base` off for that.
- **Keyed by its inputs.** The base is the one for the masked bases (or parents) it was made on,
  the preview's trust (a fork's previews, which run with fewer secrets, have their own), and a
  digest of the seed's inputs read at the default branch's head: its `image` and `run`, and each
  file `inputs` names (at most 32 paths; one over 16 MiB counts as absent), or, naming none, the
  repo's `roll.toml` `[preview]` section. A change whose head digests differently (or changes
  one of those paths) runs its own seed on its own branches, as without `base`, and never gets
  a base seeded from other inputs.
- **One at a time.** Making one is a claim (`seed_bases`, held for the seed's `timeout_s` plus 15
  minutes): previews that need it meanwhile wait (said once in their activity, looked at again
  every 3 s) and then branch from it, never making a second. A seed that fails fails the preview
  that ran it, its output kept as any seed's ("Kept output"), and makes nothing: its branches go
  and the claim lets go, so the next preview tries again.
- **Gone when replaced.** A base no preview branches from goes once it isn't the one previews
  would use now: a newer one of the same resources, one whose inputs at the default branch's head
  or masked base moved on, or one of a project that turned `base` off (after a preview's branch
  is deleted, after a branch from a base, and every 10 minutes on the leader, as masked bases).
  What it holds counts in the project's usage (`GET …/projects/{project}/usage`'s `bytes` and
  `sleeping_usd_month`), read again by the leader.
- **Postgres only, so far.** It needs a product whose branches can branch from a branch
  (`Brancher::branches_from_base`). A preview with any other branched resource, a structure-only
  or subset branch, `data_at`, or a masked resource with no masked base (`ROLL_PREVIEWS_MASK_BASE_HOURS=0`)
  seeds its own data as without it, and its activity says why. roll apps' `run.preview_seed` runs
  per preview as before.

- **In the settings, with what would stop it.** `seed.base` is the project's settings' (the API's
  `seed`, never `roll.toml`'s), and the dashboard's preview rules have it beside the seed: a
  switch, "Seed once, branch many" (off and disabled until the seed has its image and command:
  it's the seed's), and with it on the seed's inputs, a path a line. `GET
  /v1/previews/projects/{project}/seed-base` (read; roll MCP's `previews_seed_base`) says what
  would keep the project's previews from a seeded base as its saved rules, its canvas and its
  repos' default branches stand now, each decided by the code a preview's converge decides it
  with (`Engine::seed_base_check`, `seed_base_resource_stop`), for a preview of a trusted change.
  Its `stops`, each with a `code`, what it's about and roll's `why`:
  - `no_seed`, `off`: no seed is set, or its `base` is off (`on` false; nothing else is read);
  - `no_data`: no data resource on the canvas that the rules don't skip;
  - `kind` (`resource`): a product whose branches can't come from a branch, or that isn't on
    this node;
  - `mode` (`resource`): branched as structure only or a subset, not in full;
  - `no_masked_base` (`resource`): masked, with masked bases off (`ROLL_PREVIEWS_MASK_BASE_HOURS=0`);
  - `data_at`: the previews' data is as of another time;
  - `no_head` (`repo`): that repo's default branch has no head, so its previews have no inputs
    to key a base by. A stop with a `repo` holds for that repo's previews only.

  Its `notes` say what the base's key leaves out, which stops nothing: `input_missing` (`repo`,
  `path`: an input that isn't a file of 16 MiB or less at that repo's head counts as absent),
  `no_inputs` (`repo`: no inputs named and its `roll.toml` has no `[preview]` section, so the
  base is keyed by the seed's image and command alone and a change to what the seed reads makes
  no new one) and `unread` (`repo`: its default branch or its inputs couldn't be read, within 10
  s a repo, so what its previews would do isn't known). `repos` are the heads it read. It makes,
  claims and wakes nothing.

  **It never says a preview will use the base**, because that isn't known until one is made:
  a head whose seed inputs aren't the default branch's, data that isn't all fresh (a resource
  added later, one reset alone, a restore point put back), a fork's preview on structure-only
  data and a masked base that couldn't be made are each preview's own, said in its activity. No
  stops means only that nothing in the rules, the canvas or the repos stops it.

  The dashboard asks it when the rules are opened with `seed.base` on, and after a save with it
  on that changes the seed or what its base depends on (`resources`, `data`, `data_at`,
  `masking`). With a stop or a note to say, the save doesn't close the form: it starts again on
  the rules as saved, with what roll said beside the switch and brought into view ("Saved. As the
  saved rules stand, no preview would branch from a seeded base:", or "some previews wouldn't"
  when every stop is one repo's), each line in the form's own words with the way out (the
  resource by its name on the canvas: "Set it to Skip under Data", "Clear "Data as of"", "Push to
  it"; roll's `why` for a code the form has no words for), then the sentence that each preview
  still decides for itself. With nothing to say the save closes the form as any save does, and a
  check that couldn't be read says so rather than nothing.

Tests: `engine.rs::with_seed_base_the_seed_runs_once_and_every_preview_branches_its_rows`,
`a_change_that_edits_the_seeds_inputs_runs_its_own_seed`,
`concurrent_first_previews_make_one_seeded_base`,
`the_seed_base_check_says_what_would_stop_it`; the dashboard's
`preview-settings.test.tsx` ("says what would stop a seeded base when it's saved").

## Branches per product

Branch names are `pv-<preview id>` (a bucket's is `<parent>-pv-<preview id>`, since bucket names
are global). Branch adapters live in `crates/rolld/src/previews.rs` and implement
`roll_previews::ports::Brancher`. They call this node's own API over loopback with the operator
token, like `roll` does, so each request runs where the product keeps the resource (a Redis
database's or a stream's lease, storage's metadata owner) wherever the reconciler runs. roll
search's routes are called in process instead, through rolld's product routes, as roll's own
work (the operator, marked `search_control::audit::InProcess`, which no request from the wire
carries): search audits them as `roll`, and no cluster's IP allowlist has to let loopback
through for them (`data.rs::search_is_called_in_process_as_roll`). They never fall back to
loopback: one made while rolld is still building its routes waits for them (up to 30 s, then
fails saying so).

| Kind | Branch | Reset | Sleeping cost | Notes |
| --- | --- | --- | --- | --- |
| `postgres` | `pg_control::Control::create_branch` from the project's `main`. A running parent is copied by the file system between `pg_backup_start` and `pg_backup_stop` (`cp --reflink=auto`): blocks are shared on XFS and btrfs (the fleet's gp3 volumes are XFS), a plain copy on ext4 | In place (`POST /v1/projects/{id}/branches/{branch}/reset`): the same branch, endpoint and `DATABASE_URL`, its own history started again | Its local data directory until the preview has been idle an hour (then evicted), then its own base backup in object storage | Copy-on-write where the file system reflinks; a full directory on ext4 (this machine). |
| `redis` | `redis_control::Control::branch` | Delete and branch again | Nothing in memory; its manifest and the segments it pins | Copy-on-write in storage. Loading replays the parent into memory. |
| `bucket` | `s3_store::Store::branch_bucket` | Delete and branch again | The objects it wrote, plus the parent's writes pushed down to it | One row to create. Credentials are a write key scoped to the branch. |
| `nosql` | `nosql_control::Control::branch` (`schema_only` for `schema`) | `nosql_control::Control::reset`: same id, endpoint and credentials | The SSTables it wrote | Zero copy. Masking policies are inherited; logins are its own: a password of its own, and the parent's other roles come along without theirs. A branch from before that has them from its next reset. |
| `stream` | `branch`: `POST /v1/streams/{s}/branches` on the parent's owner, a new stream with the parent's topics and configs whose partitions share the parent's chunks as of the branch (same offsets, nothing copied) and its committed group offsets. `schema`: a new stream with the parent's topics and configs, no records | Delete and branch again | The chunks it wrote (`own_bytes`; what it shares stays the parent's) | Zero copy. Retention, compaction and deletes on either side delete only objects no stream references, so a branch outlives its parent. A transaction open at the branch is aborted in it. See the broker's README, "Branches". |
| `queue` | A vhost with the parent vhost's definitions (exchanges, queues, bindings, policies), no messages | Delete and branch again | Nothing (a vhost suspends after 5 minutes) | A branch never holds production messages. |
| `tasks` | A new tenant with no messages and no schedules | Delete and create again | Its own SQLite file | Copied schedules would call production endpoints, so they never are. Its services get the tenant's own URL, token and webhook signing keys (`ROLL_TASKS_SIGNING_KEY`, `ROLL_TASKS_NEXT_SIGNING_KEY`, read at each start), so its deliveries verify; roll apps' `tasks` link (#792) names them. |
| `search` | `search_control::Control::branch` (zero copy) | Delete and branch again | Segments it wrote | Field masks rewrite the branch's documents, then expunge what they replaced; mapping changes are schema changes. |
| `neon` | Neon's `POST /projects/{id}/branches` from the rules' parent branch, named `roll-pv-<preview id>`, with a read-write endpoint (not on a canvas: the rules name it, "A database that isn't roll's") | Delete and branch again | Nothing roll counts: Neon bills the project's own account | Copy-on-write on Neon's side. Never masked, never structure-only. |

Safety rules every adapter follows:

- **It never deletes the parent.** `delete` deletes only an id the preview recorded. Before
  deleting, it checks that the id is a child of the recorded parent and has the preview's branch
  name. Anything else is refused and reported.
- **It branches only resources in the preview's project.** A preview can't name a resource
  outside its project.
- **No connection string is stored where the product can give it again.** Postgres, Redis and
  NoSQL URLs and passwords are read from the product each time a service starts, so a rotated
  password reaches the next start. Streams, queues, tasks and bucket keys show their secret only
  once: the adapter keeps it with the branch (`resources.kept`), never returns it from the API,
  and mints a new one if a crash lost it.

### A database that isn't roll's

Where roll's Postgres doesn't run (roll.sh's fleet, until it does), a preview can get its
database from an outside provider's branch API instead, as Vercel's previews do through Neon's
integration. Neon is the one provider so far. The project's rules say so:

```json
"database": { "provider": "neon", "project": "wispy-pond-12345678", "parent": "br-main-123456", "key": "roll://development/NEON_API_KEY" }
```

- **The branch.** Each preview gets a branch of that Neon project from `parent` (a branch id;
  left out, the project's default branch), named `roll-pv-<preview id>`, with a read-write compute
  endpoint (Neon's `POST /api/v2/projects/{project}/branches`). Its connection string is kept with
  the preview's resources (sealed at rest) and goes to its services as
  `DATABASE_URL` and the `PG*` names, as a roll branch's does. Beside roll's own Postgres
  resources it takes `DATABASE_URL`, and theirs add their suffix. It's a resource of kind `neon`
  (`neon:<project>/<parent>`) on the preview, never on a canvas.
- **Never the parent's password.** Neon copies the parent's roles into a branch, passwords
  included, so the connection string a create answers holds production's owner password. Before
  anything is handed out, roll resets that role's password on the branch alone (Neon's `POST
  …/branches/{branch}/roles/{role}/reset_password`, waiting for its operations) and builds the
  string from the new password and the branch's own endpoint host. The owner role is kept, not a
  new one, so the app's tables are still its own. A reset that fails deletes the branch and fails
  the start, saying why. On a reset of the preview's data the new branch gets its own again.
- **It expires by itself.** Each branch is made with Neon's `expires_at`: when the preview is
  expected to go (its TTL from its last use, its keep) plus two days, never past Neon's 30 days.
  The project's discovery pushes it back as that moves (used, kept; about once a day at most,
  `PATCH …/branches/{branch}`). A branch roll can't delete any more (its key rotated, its writer's
  rights gone) still goes, rather than being billed to the project for good.
- **One lifecycle.** It's another `Brancher` (`roll_previews::neon`), so the converge and teardown
  that make, reset and delete roll's branches do Neon's too: made with the preview, made again on a
  reset (deleted, then branched again: a new id and connection string), deleted when the preview
  goes (landed, closed, its TTL, the sweep) and when the rules stop naming it. Asleep it stays (Neon
  suspends its compute itself). `data_at` branches as of then (Neon's `parent_timestamp`). Before a
  delete roll reads the branch back and deletes it only if it's named for that preview and is a
  child of the recorded parent; a branch a crash left under the name is found by its name and
  deleted before a new one is made. roll never deletes a branch it didn't make.
- **The key** lives in roll secrets, never in the rules: `key` is a `roll://ENV/KEY` reference
  (a value that isn't one is refused). Saving it needs its writer's reveal there, even on the
  environment the previews follow, and who wrote it is kept (`env_refs`, scope `database`). At
  every call roll secrets reads it as them, may now (`Reveal::read`: `resolve_as`, audited there),
  for the preview's repo, untrusted unless the project trusts its changes with production
  (`secrets.allow_production`), as a sign-in's references are. A writer who lost the project or
  its reveal fails the branching, saying so. A branch the rules no longer name is deleted with the
  reference and writer it was made with (kept beside its connection string).
- **Only roll calls Neon.** The key goes in no service's environment, log, activity line, error
  or `Debug`, and isn't stored by previews. The client is roll's guarded one
  (`roll_net::PublicOnly`, no redirects, IP literals checked, an answer read up to 1 MiB, 30 s a
  call); its base is Neon's own unless the operator sets `ROLL_PREVIEWS_NEON_URL` (tests and local
  development, a mock on a private address allowed then), never a tenant's. Neon's project and
  branch ids are checked as ids (lowercase letters, digits, `-`) before they go in a path.
- **Masks can't run on it.** roll masks only its own branches: a Neon branch holds its parent's
  rows as they are. So a `masking` rule for it (`neon:…`) is refused, and so is a Postgres mask
  rule while `database` names Neon (the preview's database is then the Neon branch, and a mask
  beside it would read as if it were masked): "masks can't run on a Neon branch". Nor can it be
  structure-only or a subset, so a fork's preview gets none under the default `data_forks:
  "schema"` (its key isn't read for it), and `same` is refused while `database` names Neon (it
  would hand a fork production's rows unmasked; forks get structure only on roll's Postgres).
- **Not on a closed network.** `egress: "roll"` is refused beside it: a closed network's only way
  out is the egress proxy, which passes HTTPS and HTTP, and the branch is a Postgres connection to
  `*.neon.tech`. A fork's preview, closed by `egress_forks`, never gets a Neon branch anyway.
- **Not yet:** restore points, flows' and replays' copies (a Neon branch isn't copied: they say
  so), seeded bases, and its cost (Neon bills the project's own account).

Tests: `neon.rs::a_preview_gets_a_neon_branch_that_goes_with_it`,
`a_neon_branch_is_deleted_with_its_own_key_when_the_rules_move_on`,
`a_mask_rule_with_a_neon_database_is_refused`, `a_forks_preview_follows_the_fork_rule_for_neon`.

## Services

A service is something the preview runs and serves over HTTP. There are two backends, both
behind the `Apps` trait:

- **roll apps** (`feature/roll-apps`, docs/apps/). When the project has roll apps services, they
  are the preview's services.
  - Each gets an ephemeral environment `pv-<preview id>`: `PUT …/environments/pv-…`
    `{branch: null, ephemeral: true, report: false}`. `report: false` (apps' #249) keeps roll
    apps from posting its own commit status and GitHub Deployment for the environment's deploys.
    The pull request then hears one voice: previews' `roll/preview` and comment. A roll apps
    older than that, such as a node not yet upgraded on a fleet, refuses the field. Then the
    environment is made without it, and both report.
  - The branches' URLs and the project's overrides are set as its variables, with
    `ROLL_PREVIEW_KEY` (Safety, "Its own services").
  - A private preview's environment is made with its gate's `access`: the link's `token` or
    `signed_in: true`, the bypass secret's `bypass_sha256`, the preview key's `key_sha256`
    (`null`: none), `untrusted` (the code is a fork's) and its webhook URLs (`webhooks`). Hashes
    only, never a secret (`Target::apps_access`).
  - Every deploy also says `untrusted` at the top, whatever the preview's access: a public
    preview sends no `access`, and roll apps (since its #2176) treats a `pv-` environment that was
    never told as untrusted (a fork's: no OIDC tokens from roll's issuer, no service worker, every
    restore into it refused, and what was seeded deleted when it turns untrusted). A roll apps
    that predates the field refuses it (`unknown field untrusted`, as on a fleet's node not yet
    upgraded): the repo's own code is deployed again without it, as for `report`, `preview_host`,
    `closed_by` and `scheduled` (`droppable`, which reads roll apps' refusal whatever else it
    lists), but a fork's deploy fails there, saying why, so its environment never looks like the
    repo's own. A change whose trust drops at the same head (still approved to run) is deployed
    again at once saying so: its key is derived from its trust (a deploy's variables change), and
    the pass that noticed wakes it rather than leaving it to its next converge.
  - Every variable of a link to a branched resource comes from the branch, under roll apps'
    names (a stream's `KAFKA_BROKERS`/`KAFKA_USERNAME`/`KAFKA_PASSWORD`, a bucket's
    `AWS_ENDPOINT_URL`, a search cluster's `ELASTICSEARCH_API_KEY` or `OPENSEARCH_URL`/
    `OPENSEARCH_USERNAME`/`OPENSEARCH_PASSWORD`: the branch's data-only key or user, made with the
    branch through roll search's keys route (`access: data`), with `ELASTICSEARCH_URL` then carrying
    no login, so code that needs more than production's link fails in its preview too), or is set blank when
    the branch has nothing for it (a Redis branch gives its `REDIS_REST_URL`/`REDIS_REST_TOKEN`
    too). Never production's: until 2026-11-16 a name that differed
    from the branch's kept production's value, so a stream's or an OpenSearch cluster's preview
    reached production's data. `a_links_variables_come_from_the_branch_or_are_blank`.
  - It is deployed at the change's git commit (or its image, for an image service), with an
    `Idempotency-Key` of `pv-<id>@<sha>`, so a retry after a crash returns the same deployment.
    When the environment already runs that commit (a reset's new URLs), it's redeployed: the
    same image with the new variables, no build.
  - roll apps injects the roll secrets environment of the same name, builds once, scales to
    zero, and answers on its own hostnames (`<slug>.up.<site>`). A preview's service URLs are
    those.
  - Deleting the preview deletes the environments.
- **`roll.toml` containers**, when the project has no roll apps services. The services are the
  project's repos whose `roll.toml` has a `[preview]` section, named after the repo, and each of
  a repo's `[[preview.services]]` (several from one repo, each in its own `dir`: "`[preview]`"). A repo with
  a Compose file and no `roll.toml` gets its services from roll apps' Compose import (`roll apps
  import-compose`, New service's "A file"; docs/apps/README.md), whose services then come into
  each preview through their `pv-` environments: previews read no Compose file themselves, so the
  two never disagree about one (the Previews tab's empty state says so)
  (`[preview] name = "api"` overrides that). Each runs in the container `roll.toml` describes,
  through code-preview's `Isolation`: Docker here, a Fargate task on the fleet.
  - With `[[preview.states]]` (a name, a page and steps, as `checks.states`), `pages =
    ["/pricing"]` and `hide = [".clock"]`, the repo names the page states its screenshots reach,
    more of its own pages and what to blank in them, versioned with the code they name: read from
    its `roll.toml` at the revision the first service runs, with the project's (a state name the
    project has wins), and refused with the rest of the file when they break the same rules
    (live: a repo page and a repo state compared with main's). A service on roll apps takes them
    from its `[app.previews.screenshots]` instead (roll apps describes it, and leaves that table
    to previews: agreed with the apps thread, its 60dd4071a), read from `roll.toml` under the
    service's root at the revision it runs, never the catalog's copy of the default branch; a
    table that breaks the rules is said in the activity.
  - With `health = "/healthz"` in `[preview]`, a service counts once it answers 2xx/3xx there
    (Render's and Railway's health checks), asked once per deploy (it wakes the service once). A
    service that answers 500 fails the preview with the status and the first line it said, so
    `roll/preview` and `roll preview wait` don't pass on a broken page; the retry asks again.
    A converge waits for it a few seconds at most: one still installing or booting is asked
    again on a later pass (for up to 20 minutes), so no converge slot waits on a build. roll
    apps services are checked by roll apps.
  - **Log drains.** A project that sends its logs to a drain (roll apps' log drains,
    `previews: true`: Datadog, Better Stack, a collector) gets its previews' `roll.toml` services
    there too, as Vercel's and Render's drains take previews' output. roll apps sends its own
    `pv-` environments' instances' output itself; for a `roll.toml` service the preview's holder
    follows its container (`docker logs -f --timestamps --since`), masks each batch as the
    sheet's logs are, and hands it to roll apps' drainer (`Apps::drain_preview_lines`), so the
    lines get the drain's queue, signature, format and limits. A line's `environment` is the
    preview's `pv-` one, `service_name` the service, and `service`, `instance` and `deployment`
    are null: a drain narrowed to roll apps services never gets one. Each running service has
    one follower, only while a drain wants previews' output (asked every pass, read again
    every 30 s). A follower after a restart or a redeploy starts at the stamp of the last line
    sent and drops what Docker gives again, so nothing is lost or sent twice. A process's first
    follower starts when the process did, and lines whose masks can't be read aren't sent.
    A preview's jobs (`release`, `seed`, `teardown`) go to drains of builds (`sources`
    `build`, where Render and Vercel put deploy-time commands): each job's output tail once it
    ends, masked with what it was given and then as logs are, the job's name its
    `service_name`.
    `a_previews_runtime_output_goes_to_the_projects_log_drains_masked`,
    `a_previews_runtime_lines_reach_only_drains_that_take_previews`.
- The tree is copied into the container, never bind-mounted.
- Each service answers at `<service>-<slug>.<domain>` (a worker answers nowhere: "`[preview]`",
  "Workers").
  - `<slug>` is `pr<number>` for a GitHub PR, `c<number>` for a roll code change, or the branch
    name for a branch preview, then `-<project name>`.
  - Example: `web-pr482-shop.preview.roll.site`.
  - Labels are cut to 63 characters, and a clash gets the preview id's last 4 characters.
  - The domain is rolld's preview domain (`--code-preview-domain`), served on the API port like
    roll code's own previews.
- A project with its own preview domain (roll apps' project preview domain: a verified wildcard
  custom domain, `*.preview.acme.dev`) has its previews answer at `<service>-<slug>.preview.acme.dev`
  instead (Vercel's preview deployment suffix), so cookies scoped to the team's domain and OAuth
  redirect allowlists work.
  - **Who serves what:** one wildcard record (`*.preview.acme.dev`) points at roll apps'
    ingress. A `pv-` environment says its label (`preview_host`), and apps serves that name.
    Apps hands any other name under the domain to previews' router, in process (rolld wires apps'
    `PreviewRouter`, #278), which serves a roll-runtime service, and only for the project that
    holds the domain. Previews answers the 404 for a name it doesn't hold. rolld's API port
    serves the same names too (a node without apps' ingress).
  - **Team access:** a ticket (`POST /v1/previews/{id}/visit`) to a name under the domain lands
    on that name, at the domain's scheme; the preview's name under another project's domain gets
    none.
  - **Changes:** the domain is read from roll apps at most once a minute. When it's verified,
    changed or removed, the project's runtime services' URLs move and every preview reports
    again, so the pull request's links follow.
  - **TLS:** plain HTTP for now, on a local node or behind the user's own TLS proxy. TLS waits on
    wildcard certificates over DNS-01 (roll apps' "Wildcard certificates", on the edge).
- A service gets this environment, later entries winning:
  1. its `roll.toml` `[preview] env`;
  2. the resolved secrets environment (`pv-<preview id>`, inheriting its base);
  3. the project's preview `env` overrides;
  3a. the project's per-branch variables (`env_for`: a branch glob → variables, every glob that
     matches the preview's branch, in the globs' order; Vercel's per-branch preview variables);
  3b. the preview's own variables (`PUT /v1/previews/{id}/env`, the sheet, `roll preview env`):
     Vercel's branch-scoped variables. Setting them redeploys its services; names roll or the
     preview's branches set (`ROLL_*`, `PORT`, `DATABASE_URL`, …) are refused, so they can't
     point a preview at other data. With `ROLL_SECRET_KEY` they're sealed at rest (AES-256-GCM,
     bound to the preview's id: roll's reviewer's sealer), so the previews table holds no value
     and a copy on another row doesn't open; ones written before a key read as they were and are
     sealed at their next write. A node without the key that finds them sealed fails the
     preview's converge rather than start its services without them
     (`a_previews_own_variables_are_sealed_at_rest_to_it`);

  A value of `env` or `env_for` can name a key in roll secrets instead of holding it (Doppler's
  and 1Password's references): `roll://ENV/KEY` or `roll://ENV/folder/KEY`, in the project's own
  environments (no `PROJECT@`: 400). It goes into the preview's environment as roll secrets' own
  reference (`${ENV.folder.KEY}`) and is read there, with the environment, as the preview reads
  everything: untrusted, so a protected environment or a sensitive key never resolves (it's left
  out and logged as a secret that doesn't resolve), a branched parent's link is followed as any,
  and the value is masked in what the preview shows. A payment provider's test key then stays in
  roll secrets (its health, leak scanning, reach and rotation) rather than in the project's rules.
  A rule naming an environment other than the one the previews follow (`secrets.base`) routes
  its values into code whoever pushes a branch controls, so a person choosing that reach must be
  able to reveal it: saving a new or changed reference needs its writer's reveal on that
  environment's folder in roll secrets (roll secrets' own answer for the request's caller, as roll
  apps asks it; 403 otherwise), and who wrote each is kept (`env_refs`). At every converge each
  preview gets such a reference only while its writer still may choose it for that preview: roll
  secrets reads it as them (`Secrets::digest_as`, its #407, named for the preview's project and as
  its repo, untrusted for a fork's code; no value, not audited), so a writer who can no longer
  sign in, lost the project or its reveal, a revoked token, a key made sensitive since or a
  protected environment for an untrusted preview leaves it out, said once in the preview's
  activity ("references left out (who chose them can't now): K: …"). Saving the rules again as
  someone who may brings it back. A service start asks too: one whose reference lost its writer
  since the last converge waits for the converge that leaves it out (`refs_still_allowed`), so it
  never reaches a service in between. A Git URL service's preview is read as that service (its
  place on the canvas), every other preview as its repo. A deleted preview's own references'
  setters go with it. A reference to the base needs none of this, but changing the base needs its writer's
  reveal on the new one (every preview's code then reads it). The rules are written only as they
  were checked: another request's change in between is a 409.
  Moving the base checks the references that named the old one as new. A value that reads as a
  reference only once trimmed or lowercased (` roll://…`) is refused. Who wrote each reference
  is kept, not yet checked again later: a writer who loses reveal leaves their reference working
  until roll secrets' `bind_ref` binds it to them (its #407).
  The rules dialog offers a key in roll secrets for a variable whose name reads as a secret
  (`STRIPE_SECRET_KEY`, `GITHUB_TOKEN`: the same rule as roll apps' sealed-by-default names) and
  whose value isn't a reference: one click writes the value to the base environment under that
  name (roll secrets' own write, so its rules and audit apply) and puts `roll://BASE/NAME` in
  the rule, saved with the rest. The value then lives in roll secrets only. A protected base refuses
  the write (`approval_required`): the button opens a change request with it instead (as roll
  secrets' Find does), and the rule keeps its value and says so until it's approved.
  Only references someone was checked for go to roll secrets as references, as their own input
  to rolld's ensure: the rules' (when saved) and a preview's own variables' (`PUT …/{id}/env`:
  its setter's reveal on that folder, 403 otherwise; the base needs none; kept as its writer
  under `preview:<id>` in `env_refs`, which saving the rules leaves alone). Both are read as their
  writer at every converge (`digest_as`, above). Every other value previews write, anything
  stored before included, is plain text: its `${` is escaped, so it's never a reference by
  accident and reads back as written. A look-alike (` roll://…`, `ROLL://…`) is refused (400). Renaming an environment rewrites roll
  secrets' references, not these rules: the next converge logs the old name as one that doesn't
  resolve. `a_roll_reference_becomes_roll_secrets_own_and_a_plain_value_stays_plain`,
  `a_rules_reference_to_another_environment_needs_its_writers_reveal_there`;
  `scripts/preview-cost.sh` reads a staging key through `roll://staging/…` in the live service's
  environment, and a `${USER}` left as it is;
  4. the branched resources' URLs:

     | Resource | Variables |
     | --- | --- |
     | Postgres | `DATABASE_URL` |
     | Redis | `REDIS_URL` |
     | Bucket | `S3_BUCKET`, `AWS_ENDPOINT_URL_S3`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
     | NoSQL | `CASSANDRA_CONTACT_POINTS`, `CASSANDRA_USERNAME`, `CASSANDRA_PASSWORD` |
     | Stream | `KAFKA_BOOTSTRAP_SERVERS`, `KAFKA_SASL_USERNAME`, `KAFKA_SASL_PASSWORD` |
     | Queue | `AMQP_URL` |
     | Tasks | `ROLL_TASKS_URL`, `ROLL_TASKS_TOKEN` |
     | Search | Only a data-only credential of the branch, as production's link gets (roll search's keys route, `access: data`): `ELASTICSEARCH_URL` with no login and `ELASTICSEARCH_API_KEY`, or on OpenSearch the data user in the URL and `OPENSEARCH_USERNAME`/`OPENSEARCH_PASSWORD`. When the parent has browser keys (a site that searches from the browser), the branch gets keys of its own after them (roll search's `…/browser-keys/from-parent`) as `ROLL_SEARCH_BROWSER_KEYS` (JSON; the one to read: `ROLL_SEARCH_BROWSER_KEY`, `ROLL_SEARCH_BROWSER_KEY_ID` and `ROLL_SEARCH_SIGNING_SECRET` are only set while the parent has exactly one), hidden in logs, errors and pages as the data key is (each JSON field on its own). Previews' environment rules don't interpolate (`${…}` stays as written), so a site's build reads `ROLL_SEARCH_*` itself rather than through a rule. After every deploy (`Brancher::serve`, best effort: a problem on the preview, never a failed pass) the branch's allowed origins become its parent's plus the preview's pages' origins, off when the parent's are, and its copies of parent keys revoked or rotated since are revoked; they're all revoked with the data key, ones never recorded too. An earlier push's pinned head reaches the preview's branch at its own URL, which is among those origins; one with its own copy of the data has that copy's origins set to its own URLs. Never the branch's own login: no data credential, no link (the branch fails and is made again). A branch whose link held that login (made before 2026-11-21) is branched again at the next converge. roll search keeps a deleted cluster restorable with its keys and password, so before a search branch is deleted or reset its data key is revoked (`Brancher::retire`) and its password changed (no change, no delete). `a_search_branch_gives_only_a_data_credential`, `a_search_branch_gets_browser_keys_of_its_own_for_the_previews_pages` |

     A search branch starts with its parent's IP allowlist (`ip_allowlist`, search's #243). Masking
     a branch goes through roll search's own console route, so it works whatever the list says.
     A preview's services reach the branch as any client does, so a cluster with a list must
     admit the addresses roll's hosts send from: on one node, the host or the Docker bridge's
     gateway (search's architecture.md, "Client addresses and IP allowlists"). On roll cloud there
     are no fixed outbound addresses yet (apps' Next), so a cluster that previews' services call
     keeps `[]` for now. roll adds no exception for its own instances: one would let every
     tenant's app past every list.

     With two resources of a kind, the first one takes the plain name and the others add
     `_<NAME>` (`DATABASE_URL_ANALYTICS`).
  5. `ROLL_PREVIEW`, `ROLL_PREVIEW_URL`, and `ROLL_PREVIEW_URL_<SERVICE>` for each service that
     answers (a worker has no URL, and gets the web services' as they do), so
     services find each other, and `ROLL_PREVIEW_KEY`, which a service sends in
     `x-roll-preview-key` to get through a private preview's gate to another (Safety, "Its own
     services"); `PORT`, `ROLL_REPO`, `ROLL_CHANGE` and `ROLL_CHANGESET`;
     `ROLL_DEPLOYMENT`, the push, which a request names to reach it again (skew protection).
- **Shared images and caches.** Images are pulled once per node, with none of the node's
  registry logins: a service's (or a check's) `image` runs once this daemon pulled it with no
  login, so a copy that's only on the node (an image a login of the node's once pulled, another
  preview's kept build) is never one a tenant's `image` runs, and one of roll's own names there
  (`roll-…`) is refused outright. Each repo has one package cache
  (on Docker a volume at `/roll-cache`), shared by every preview of the repo's own code. npm,
  pnpm, yarn, bun, pip, uv, cargo and go are pointed into it, so the second preview installs from
  what the first downloaded. The cache goes with the repo's last preview. It saves downloads;
  `build` saves the install and the build themselves ("`[preview]`").
  - **Who shares it.** Only the repo's own code. Code from outside the repo (a fork's preview,
    `trusted: false`, which runs once a writer approved its head) never touches the repo's
    cache, on either runtime: not to read it, because the repo's own builds can leave a private
    registry's packages there, and not to write it, because what's there is what the repo's
    next install reads. A fork's preview gets an empty cache of its own instead:
    - **On Docker**, a volume of its own at `/roll-cache`, named for the repo and the preview
      (`roll-previews-own-cache-<repo>-<digest>`, the digest of the repo's name and the
      preview's id), shared by that preview's services and builds and by nothing else, and
      deleted with the preview's last service of the repo.
    - **On the fleet** (Fargate), none: every build of a fork's preview downloads its packages.

    An approved fork installs slower than the repo's own previews; that's the price. A preview
    whose change loses its trust moves to a cache of its own at its next start, and one that
    gains it to the repo's.
  - **Its name on Docker** is `roll-previews-cache-<repo>-<digest>`: the repo's name as a label
    (lowercase letters, digits and `-`, 40 at most), to read, and the first 16 hex digits of
    the SHA-256 of its exact name, so two repos that read the same as labels (`acme/web` and
    `acme-web`, `a-b/c` and `a/b-c`) never share a volume, whoever owns them. Before, the name
    was the label alone. Nothing mounts a volume under such a name any more, and nothing sweeps
    cache volumes by label: one goes when the cache of a repo with that label does (the repo's
    last preview's service), and until then it only takes room.
  - **On the fleet** there's no volume: the repo's cache is an object a build's task starts with
    and its guard saves ("`[preview]`", "On the fleet", "The repo's package cache").

### `[preview]`

A repo's `roll.toml` describes its service in `[preview]` (parsed strictly by code-preview's
`config.rs`: an unknown key is an error naming it):

```toml
[preview]
name = "web"                 # the service's name (the repo's by default)
image = "node:22-slim"
build = "npm ci && npm run build"   # once per revision (optional)
build_keeps = "tree"         # the build writes only inside the repo's folder (optional)
# build_env = "project"      # the build reads only the project's variables: one build for its previews (optional)
run = "npm start -- --port $PORT"   # every start
port = 3000
health = "/healthz"          # ready once this answers 2xx/3xx (optional)
memory = 512                 # MiB (default 1024); cpus = 0.5 (default 1)
env = { NODE_ENV = "production" }
watch = ["web/**", "package.json", "package-lock.json"]  # a push touching none keeps the build it runs
skew_protection = true       # a page loaded before a push keeps reaching that push
pages = ["/pricing"]         # more pages for its screenshots; hide = [".clock"]; [[preview.states]]
```

`image`, `run` and `port` are required (or `dockerfile` and `port`, for a repo that builds from
its own Dockerfile: "A repo's own Dockerfile" below; a worker has no `port`: "Workers" below);
`build` and `run` are shell commands (`sh -c`, 8 KiB at most).

**Several services from one repo** (Vercel's root directory per project, Render's blueprints,
Railway's services of one repo). A monorepo's web and api both run with `[[preview.services]]`,
each in its own folder, instead of `[preview]`:

```toml
[[preview.services]]
name = "web"                 # required, each name once: its host and ROLL_PREVIEW_URL_WEB
dir = "apps/web"             # build and run here; watch is relative to it (default: the root)
image = "node:22-slim"
# pnpm through corepack, put in the repo (/app) rather than the image, and on the path:
build = "mkdir -p /app/.corepack/bin && export PATH=/app/.corepack/bin:$PATH && corepack enable --install-directory /app/.corepack/bin && pnpm i --frozen-lockfile && pnpm --filter web build"
build_keeps = "tree"
run = "export PATH=/app/.corepack/bin:$PATH && pnpm --filter web start --port $PORT"
env = { COREPACK_HOME = "/app/.corepack" }
port = 3000
health = "/"
watch = ["**", "/packages/ui/**"]

[[preview.services]]
name = "api"
dir = "apps/api"
image = "python:3.13-slim"
build = "python -m venv .venv && .venv/bin/pip install -r requirements.txt"
build_keeps = "tree"         # a venv in the folder, not the image's site-packages
run = ".venv/bin/uvicorn main:app --host 0.0.0.0 --port $PORT"
port = 8000
health = "/healthz"
```

- **The keys.** Each service takes `[preview]`'s keys (`image`, `dockerfile`, `build`, `build_keeps`, `build_env`, `run`, `port`,
  `worker`, `health`, `watch`, `memory`, `cpus`, `env`, `skew_protection`, `pages`, `hide`,
  `[[preview.services.states]]`) plus `name` and `dir`. `postgres`, `redis` and `auto` stay
  `[preview]`'s: they're roll code's own single-container previews', which run one `[preview]`
  only (a repo with `[[preview.services]]` says so there).
- **The rules.** `name` is required and is a service name as everywhere (1–20 of a-z, 0-9 and
  `-`). A repo runs at most 8 services (`config::MAX_SERVICES`). `[preview]` with
  `[[preview.services]]`, a name used twice, a service with no name and a ninth service are each
  `roll.toml` errors, said as any is (the preview fails converging with it, naming the key).
  `[preview]` stays the one-service shorthand at the repo's root, unchanged (it takes no `dir`).
- **`dir`** is a folder of the repo, written relative to its root (`apps/web`; a trailing `/` is
  dropped): never absolute, never `.` or `..`, each part of `A-Za-z0-9._-`, or `roll.toml` is
  refused. The tree is still copied in whole, and the service's `build` and `run` run inside
  that folder of it (`cd apps/web && …`), so a workspace's shared packages are there.
  A pushed tree is hostile: before the tree is copied for a start or a build, every part of
  `dir` is read with `symlink_metadata` in the leased work tree (as `roll.toml` is), and a part
  that is a link (out of the tree or not), a file, or isn't there fails that service's start
  saying which (`apps/web is a link…`, `apps/web isn't in the tree at this revision`). The
  other services start as they would.
- **`watch` is relative to `dir`**: `src/**` is `apps/web/src/**`, `./package.json` the folder's
  own, a bare name (`*.ts`) at any depth under it, and `**` the whole folder; a leading `/` is the
  repo's root (`/pnpm-lock.yaml`, `/packages/ui/**`: what a folder's build reads outside it).
  Without `watch`, every push rebuilds every service, as with `[preview]`; a folder's own
  `watch = ["**"]` keeps a service's build through pushes that only touch another's.
- **Side by side in one preview.** Each service is one of the preview's services as a repo's
  `[preview]` is: a host of its own (`web-pr482-shop…`, `api-pr482-shop…`), and every service
  gets every other's URL as `ROLL_PREVIEW_URL_<NAME>` (`ROLL_PREVIEW_URL_API`), as roll apps'
  services do. Builds are per service (`build:web`, its own kept image), health is per service,
  and the preview is `ready` once every one answers.
  `several_services_from_one_repo_run_each_in_its_own_dir`,
  `a_services_dir_never_leaves_its_tree`,
  `preview_and_preview_services_together_is_a_config_error`.

**Workers** (Render's background workers, Railway's services without a domain, Heroku's
`worker:` process). A queue's consumer, a scheduler or a mailer runs beside the web services with
`worker = true`:

```toml
[[preview.services]]
name = "web"
image = "node:22-slim"
run = "node server.js"
port = 3000

[[preview.services]]
name = "jobs"
worker = true                # no port, no health, no host: it serves nothing
image = "node:22-slim"
build = "npm ci"
build_keeps = "tree"
run = "node jobs.js"
memory = 256
```

- **The key.** `worker = true` on `[preview]` or on one of `[[preview.services]]`. A worker serves
  nothing, so every key that only means something for what's served is a `roll.toml` error on
  it, naming the key and why: `port` ("nothing listens for the preview's visitors"), `health`
  ("there's no path to ask: it counts as up while its command runs"), `host` ("it gets no host
  and no URL"), and `skew_protection`, `pages`, `hide` and `states` (no page is loaded from it or
  screenshot). `host` is never a key of any service: roll names hosts. Everything else is as for
  a web service: `image` and `run` (or `dockerfile`, with `run` optional), `build`, `build_keeps`,
  `build_env`, `dir`, `watch`, `memory`, `cpus` and `env`.
- **A repo with only workers** is allowed. A project's preview joins its repos' services, so the
  web service may be another repo's (a `jobs` repo beside `web`): `roll.toml` is one repo's and
  can't know. roll code's own single-container previews run no worker: `[preview] worker = true`
  there says it belongs to a project's previews.
- **What it's given.** A start's environment, as a web service's: its `env`, the secrets
  environment, the project's and the preview's variables, the branches' data URLs, `ROLL_PREVIEW`
  and every web service's `ROLL_PREVIEW_URL_<NAME>`. `ROLL_PREVIEW_URL` is the preview's own (its
  first web service's), not set when the preview has none. No `PORT`, and no
  `ROLL_PREVIEW_URL_<NAME>` of a worker goes to anyone: there's nothing at one.
- **Builds** are a service's: `build` once per preview, service and revision, kept as an image
  (Docker) or as its tree's files with `build_keeps = "tree"` (the fleet), the `build:<service>`
  job, the repo's package cache, eviction and the cap, all unchanged ("Build once, start fast");
  a `dockerfile` is built the same way ("A repo's own Dockerfile") and needs no `port`.
- **Started with the web services.** Nothing visits a worker, so a visit can't start it: a start
  of any of the preview's web services (a first visit, a wake, a thaw, `warm`, a health probe)
  starts the preview's workers beside it, at the same time, not after it. A worker is up once its
  container runs; nothing waits for it, and the preview is `ready` on its web services' health
  alone.
- **Slept with them.** A worker stops when the last of the preview's web services awake on its
  node sleeps (idle past `sleep_after`, frozen, put to sleep, redeployed), and it's looked at
  again every 15 s. It's stopped, never frozen: a paused worker would hold its queue's
  connection and its jobs' locks for as long as the preview slept, and a frozen web service
  thaws without it in milliseconds while the worker starts again beside it. A worker gets
  `SIGTERM` at every sleep, as any service does: it should finish or hand back its job then.
- **It keeps nothing awake.** Idleness is the web services' traffic alone. A worker has no
  requests to count, so it's never idle by itself and never the reason a preview stays up;
  starting one, or starting it again, touches neither a service's idle clock nor the preview's
  "last used". A preview is `ready` (not `sleeping`) while a web service runs; a worker running
  by itself doesn't make it so.
- **Asked for by itself.** A wake of the preview wakes its workers too (`POST …/wake`, the
  sheet's Wake, `roll preview wake`), and a terminal in a worker starts it (`roll preview shell
  <id> -s jobs`). One asked for that way stays up for `sleep_after` after it was last asked
  for, web services awake or not, then sleeps; put to sleep by hand before that, it stays asleep.
  That is also all a preview with no web service at all has: its workers run after a wake, for `sleep_after`, and it's `ready` while one does.
- **A worker that exits** (any exit code: a worker is meant to keep running) is started again
  with a wait that doubles: 10 s, 20, 40, 80, 160, then 5 minutes each time, counted afresh after
  a run of a minute or more and after a new deploy. The preview's activity says so each time
  ("jobs failed: its command exited; starting it again in 10 s"), its service is `failed` with
  its last 30 lines (masked) until it's up again, and its whole output is kept as a failed
  start's is ("Kept output"). A start that fails (its image, its build) waits the same way. It's
  started again only while it would run at all: with a web service awake, or asked for lately.
- **No host, no URL.** Its record has `worker: true`, `url: ""` and `share_url: null`, after the
  web services in `services` (so the preview's `url` and every "first service" is one that
  answers). It has a row and a container named as a service's are, and no request is ever routed
  to it: its name under the preview domain is a 404, like any name that isn't a preview's. Pages,
  screenshots, flows, share links, webhook URLs, earlier pushes' URLs and main's code on the
  change's data are the web services' only; logs, the kept output, a terminal, metrics, traces
  and log drains take a worker as any service. The pull request's comment and roll code's
  `preview` record list only what there is to open.
- **Cost.** Its running time is a service's: counted while its container runs, at its `memory`,
  into the preview's `active_usd_hour` and month to date ("Cost"), and under `max_usd_month`.
- **In the dashboard** it's among the preview's services with its state and its last deploy, and
  no link or phone code: the row in the list reads `jobs worker`, the sheet says there's nothing
  to open (`previews-tab.test.tsx`). `roll preview show` prints its line the same way, and `roll
  preview open -s jobs` refuses, naming `roll preview logs` instead.
- **On the fleet** (Fargate) a worker is a task of its own, as each of a preview's services is
  (a service was never a container in another's task). Its task has no port for a node to
  reach, so its guard isn't the proxy that ends an idle preview's task but the task's deadline
  (`roll-fetch deadline`, a check's guard): six hours, after which the task ends by itself and
  the worker is started again as one that exited is. Nothing else would stop a worker whose node
  went away, and a worker is stopped at every sleep anyway. On Docker there's no deadline.
- **Not suggested yet.** A repo without `[preview]` is suggested its web service only ("A repo
  without `[preview]`"): roll apps' detector plans one process of a Procfile at a time, and says
  nothing of a `worker:` beside `web:`, so a worker is written by hand.
  `a_worker_starts_and_sleeps_with_its_previews_web_services`,
  `a_worker_with_a_port_a_health_path_or_a_host_is_a_config_error`,
  `a_worker_is_a_task_of_its_own_that_nothing_reaches`.

**Build once, start fast** (Vercel, Render and Railway build once per commit and wake from the
result). Without `build`, `run` does everything at every start: the first visit, every push and
every wake after the freeze window pays for the whole install and build. With `build`, roll's
runtime runs it once per preview, service and revision, and keeps the result:

- **The build** runs in a container of its own, made as a start's would be: the same image, the
  tree copied in (never bind-mounted), the repo's package cache mounted, the same network and
  egress, and exactly the start's environment, so it holds no secret a start wouldn't (a fork's
  build gets what a fork's start gets; a build its project's previews share gets less: "Builds
  shared across previews" below). Its output is the preview's `build:<service>` job at the
  head the start was at (followed while it runs, then kept: "Kept output"), and its time counts as
  a job's (`runs_usd`), at the service's `memory`. It has an hour (`build_timeout`).
- **The image.** A build that exits 0 is kept as a Docker image (`docker commit`):
  `roll-previews-build-<preview>-<service>:<revision>`, labelled `sh.roll.code=preview-image`
  with its preview (`sh.roll.code.change`), service, revision, bytes and when it was made, and
  this daemon's home, as roll previews' containers are. The environment it was given isn't kept
  in it: each variable is reset to the base image's value, or blank, so no value of a start's
  stays in the image, and a variable dropped since reads as empty rather than as its old value.
- **Starts** (the first request, a wake, a restart after a push to the same revision, an earlier
  push, a run on a copy such as `web@flows`) run only `run`, from that image, with no tree copied
  in. Concurrent starts of one revision wait for one build, never two.
- **A failed build** fails the start: the service's error is its exit code and its last 30 lines
  (masked), its whole output is kept, and nothing is kept as an image. The next start builds
  again.
- **What a build reads from the environment stays in the image.** The build runs with the
  environment of the start that needed it; a later start of the same revision (after a reset, on
  a copy of the data) runs from that image with its own environment. Read data and URLs at
  runtime, as on Vercel (a static page generated at build time shows what the build read).
- **Eviction.** Images go with the pushes they belong to: a service keeps its current
  revision's and its kept earlier pushes' (the last 3: "Earlier pushes"), and an image of any
  other revision goes when the next build of the service is kept, or when the earlier push it
  belongs to goes. They all go with their service, their preview (and so with their repo), and
  from a node the preview moved away from. A node keeps at most `ROLL_PREVIEWS_IMAGES_MAX_GB`
  (20 by default) of builds, by the bytes each adds to its base image: past it the project
  holding the most loses its oldest first. An image a
  container still uses is never removed (Docker refuses; it goes at a later sweep). A daemon
  that starts sweeps what a previous one left by label: images of previews that are gone, and
  ones a newer image of the same name replaced.
- **`build_keeps = "tree"`** is the repo's word that its `build` writes only inside the repo's
  folder: a `node_modules`, a `.venv`, a `dist`, nothing installed into the image's own
  directories (`pip install` into site-packages, `corepack enable`'s shims, `apt-get`, `npm -g`,
  a browser a test runner downloads to the home directory). It's the only value, and an error
  without `build`. A runtime that keeps the whole filesystem (Docker) doesn't read it: it keeps
  whatever a build did. One that keeps only the tree (the fleet, below) keeps a build only
  with it, because anything a build put elsewhere wouldn't be there at the start.
- **On the fleet** (Fargate, roll.sh's runtime) there's no image to commit, so what's kept is the
  working directory's files, in object storage, for a service that says `build_keeps = "tree"`.
  Any other service builds at each start as before, said once in the preview's activity with
  what to set ("web builds each start: only a build that writes nothing outside the repo's
  folder is kept on this runtime (roll.toml: build_keeps = "tree" once it does)"). Everything
  above holds for a kept build; what differs:
  - **The build's task.** `build` runs in a task of its own, as a start's does: `fetch` unpacks
    the tree and the env from the run's bundle, the customer's image runs `build` there, and the
    task's role can do nothing. Two things differ from a start's task, both in a second copy of
    the preview template that rolld registers per image: `run` isn't essential (the task outlives
    the build's process) and `guard` reads the working directory. Its `guard` is
    `roll-fetch pack`, waiting on the preview port: the one port a node reaches a task on.
  - **Keeping it.** Once `build` has exited 0, the node signs a PUT (15 minutes) for a key of the
    build's own and sends it to the guard on that port; the guard packs the working directory,
    uploads it in one PUT (`If-None-Match: *`: a key is written once) and answers with its size,
    and the task ends. The URL is made only then: it's never in a `RunTask` request and never
    has to outlive an hour's build. A build that didn't exit 0 is never asked for its files (the
    isolation refuses, whoever asks).
  - **Only rolld is obeyed.** The build shares its task's network, so the guard obeys only a
    line that carries the task's token: 32 random bytes made for that one task, given on the
    guard's command line (it authorises nothing outside the task, and the build's container
    doesn't see it), compared in constant time. A connection that sends anything else is
    dropped and the guard goes on waiting.
  - **What the bundle holds**: the working directory's files, directories and symlinks, each
    file's executable bit and time, read with the pushed tree's rules on the way back in (a
    build's output is as hostile as a tree). The guard reads it by handles, never by path: each
    directory and file is opened from its parent without following a link and checked as
    opened, so something swapped for a link while it's packed fails the pack instead of being
    followed. No env: a bundle that carries one isn't unpacked as a build's files. The
    environment a build or a start runs with still travels in its own per-run bundle, deleted
    once it's in, so no value of a start's stays in a kept build unless the build wrote it into
    a file (as a Docker image's layer would hold it).
  - **Its size.** A build may leave `ROLL_PREVIEWS_BUILD_MAX_GB` (4 by default, at most 6:
    a task's 20 GiB of storage holds the image, the files and their bundle), unpacked, in at
    most 1,000,000 entries. Its time is `build_timeout`'s hour, then 20 minutes to keep it; the
    task ends by itself past both, and a stop (a sleep, a new push) isn't held behind the keep.
  - **A build that can't be kept doesn't fail the start.** Past its size, with a name that isn't
    UTF-8, or a file or folder the guard can't read (named in the reason; the guard runs
    without capabilities), the build succeeded and there's nothing to start from: that start
    builds in its own task, as a runtime that keeps nothing would, the activity says why once
    ("web builds each start: its build can't be kept (the files are larger than 4096 MiB)"),
    and later starts of that revision go straight there, without a build task that keeps
    nothing each wake. An upload that failed falls back the same way for that start only; the
    next start tries again. A build that fails still fails the start.
  - **Starts** are the usual preview task: the run's bundle carries the env and, in place of a
    tree, where the build's files are (a presigned GET, there with the env's values, never in
    `RunTask`). `fetch` unpacks them. `run` is only `run`.
  - **Where they live**: `s3://<bucket>/code/builds/<preview>/<service>/<revision>/<when>-<random>.tgz`
    (`ROLL_CODE_FARGATE_BUILDS_PREFIX`; a part that isn't letters, digits, `_` and `-` goes as
    `x.<hex>`). The listing is the record: what a key is a build of, its bytes, when it was
    kept. A key is written once and never again (a build kept twice is two keys, the newer the
    one starts use, the older swept as a leftover), and never under `code/runs/`, which the
    bucket expires in a day.
  - **Eviction** is the same sweep over the same store: a build stays while its preview's
    service runs its revision or keeps it as an earlier push, and goes with its service, preview
    and repo. Only a build the store says nothing runs from is deleted (a store that can't be
    read keeps it), only keys of a build's shape under the prefix, and a daemon that starts
    sweeps what a previous one left: builds of previews that are gone. Builds are every node's,
    so a preview that moves to another node starts from the same build (on Docker its images go
    from the node it left).
  - **The cap** (`ROLL_PREVIEWS_IMAGES_MAX_GB`) is the deployment's here, every project's builds
    in one bucket (200 on roll.sh; 20 where it isn't set, a node's on Docker), by the bytes each
    object takes, repos' package caches with them. Past it the project holding the most loses
    its oldest build first, again until it fits: one project's big pushes take its own builds,
    never another's while it holds more. A build that went this way is built again at its next
    start.
  - **A start that loses the race**: a build swept between a start finding it and its task
    fetching it (its push went, the cap took it) fails that start saying so ("its kept build
    went while it started"); the next start builds again.
  - **Both ends say so.** Keeping needs this node (`ROLL_CODE_FARGATE_BUILDS=1`) and the preview
    template's `fetch` image, which moves with stack updates and not with deploys, so the
    template says it itself (the Docker label `sh.roll.fetch.builds = "1"` on its `fetch`
    container, read with the template). Builds are kept only when both do; otherwise every
    start builds, as before. `roll-fetch` refuses a flag it doesn't know and a bundle entry it
    doesn't know, so a task asked for something its `fetch` can't do fails where it's seen
    instead of starting in an empty folder.
  - **The repo's package cache.** A build's task has `/roll-cache` as Docker's containers do: a
    volume of the task's own (in the build's copy of the template), with the same variables
    pointing npm, pnpm, yarn, bun, pip, uv, cargo and go into it. What lasts between builds is
    one object per repo beside its builds,
    `code/builds/repo.caches/<repo>/<when>-<random>.tgz`, kept by the repo's exact name (a part
    that isn't letters, digits, `_` and `-` goes as `x.<hex>`).
    - **Restored.** The build's bundle says where the repo's newest one is (a presigned GET,
      there with the env, never in `RunTask`), and `fetch` unpacks it before `build` runs, by
      the pushed tree's rules (a cache is what earlier builds' code left: as hostile as a tree).
      Every file and folder of it is writable by whoever the build's image runs as, as Docker's
      volume is. One that can't be restored (it went meanwhile, it's past its size, an entry
      breaks a rule) is an empty cache, said in `fetch`'s log: the build goes on without one.
    - **Saved.** Once the build's files are kept, the node sends the guard a second line on the
      same connection: the task's token again, and a presigned PUT (15 minutes) for a key of the
      cache's own. The guard measures the cache by its files' sizes, packs it by handles and
      uploads it in one PUT (`If-None-Match: *`) as it does the build's files, and answers; the
      node sees the object is there, then deletes the repo's older ones. The newest replaces
      the last; two builds saving at once leave the newer. Nothing here fails the build or
      un-keeps it, and the start waits for it as it waits for the build to be kept; why a cache
      wasn't saved is in rolld's log, not in the preview's activity.
    - **Only when it grew.** A cache is saved again only when it holds at least 16 MiB more than
      the build started with (or the build started with none and left something). Package
      managers write a little at every run (a log, a lock, a time), and a build that downloaded
      nothing shouldn't hold its start to pack and upload the same packages again.
    - **Its size.** A cache may hold `ROLL_PREVIEWS_CACHE_MAX_GB` (2 by default, at most 4; 0:
      no cache is restored or saved), unpacked, in at most 1,000,000 entries: the task's 20 GiB
      holds it beside the build's files, and its bundle on the way in and out. Over the size it
      isn't saved, the build is kept as any, and the repo's last cache is dropped: the next
      build starts a new one from what it downloads, instead of every build restoring one
      that's never brought up to date.
    - **Whose it is.** Only the repo's own code has it. A build of code from outside the repo (a
      fork's, `trusted: false`) gets no cache here, as it gets none of the repo's volume on
      Docker ("Shared images and caches"): nothing in its bundle, its `fetch` or its guard
      speaks of one, no variable points a package manager at one, rolld signs no URL and sends
      no line for one, and the task's role can do nothing, so nothing in the task can read or
      write the bucket. What the repo's own builds left (a private registry's packages) never
      reaches it, and nothing it leaves is saved.
    - **Which tasks.** Only a build's own task (a service with `build_keeps = "tree"`). A start
      from a kept build installs nothing. A start that builds itself (no `build_keeps`, a build
      that can't be kept) gets no cache: its guard is the preview's proxy, which hands nothing
      over, and a restore at every wake would cost a service that installs nothing more than it
      saves one that does.
    - **Eviction and the cap.** Caches are swept with the builds and count toward the same cap,
      to the project of a preview that has a service of the repo (the first by id when several
      projects' previews do). One goes when a newer save replaced it, when no preview has a
      service of its repo any more (with the repo's last preview's service, and at the sweep,
      which a daemon that starts runs too), and past the cap as its project's oldest kept thing
      would. Only keys of a cache's shape under `repo.caches/` are ever deleted as caches, and a
      build's listing and removal never take one.
    - **On the owner.** The node that starts a preview's service prepares the build's task and
      keeps it, so restoring and saving run on the preview's owner, as builds do; the objects
      are every node's.
    - **Both ends say so**, as for builds: the preview template's `fetch` container carries
      `sh.roll.fetch.caches = "1"` when its image knows the bundle's `cache` entry, `--cache`
      and the handoff's second line. Without it builds are kept as before, with no cache.
  - **Not kept yet**: owners and modes past the executable bit, and hard links (pnpm's store
    beside its `node_modules` is packed as two copies).
    `a_kept_build_is_what_every_start_of_its_revision_runs_from`,
    `a_build_that_fails_or_leaves_too_much_keeps_nothing`,
    `where_only_the_tree_is_kept_a_build_is_kept_only_when_its_repo_says_it_stays_there`,
    `a_build_that_cant_be_kept_builds_each_start_instead`,
    `a_second_build_of_a_repo_starts_with_the_cache_the_first_saved`,
    `a_build_of_code_from_outside_the_repo_neither_reads_nor_saves_the_cache`,
    `code_from_outside_the_repo_never_gets_the_repos_package_cache`,
    `kept_package_caches_are_swept_with_the_builds`.
- **Runtimes that keep no build** (Fargate without both of the above) build at every start, as
  before (`build`, then `run`), said once in the preview's activity ("web builds each start:
  this runtime keeps no build"). So do roll code's own single-container previews. A roll apps
  service builds through roll apps, once per deploy. A `dockerfile` service has no such start:
  where no image can be built (Fargate), it doesn't start and says so ("A repo's own
  Dockerfile", "On the fleet").

**Builds shared across previews.** A build is a preview's own because it reads that preview's
environment: its branches' URLs, its host, its secrets. A service whose build reads none of that
says so, and its project builds each revision of it once:

```toml
[[preview.services]]
name = "api"
image = "node:22-slim"
build = "npm ci && npm run build"
build_env = "project"        # the build reads only the project's variables
run = "node dist/server.js"
port = 8080
```

- **The key.** `build_env = "project"` on `[preview]` or on one of `[[preview.services]]`. It's
  the only value, and an error without `build` or beside `dockerfile`. It's the repo's word, as
  `build_keeps` is: roll can't check what a build reads, so it gives such a build nothing else.
- **What the build is given**, later entries winning:
  1. its `roll.toml` `env`;
  2. the project's preview `env` overrides whose value isn't a reference;
  3. `PORT`, `ROLL_REPO`, `ROLL_CHANGESET` and `ROLL_DEPLOYMENT`.

  And what the runtime adds alike to every job: the package cache's variables, and the egress
  proxy's (`HTTPS_PROXY`, `NO_PROXY`, …) where the project's previews reach listed hosts only.
- **What it isn't given**, of what a start gets ("Services") and so a preview's own build:
  - the secrets environment (`pv-<preview id>` and the base it inherits), every key of it: no
    dynamic credential, no followed key, no key held as a placeholder, and no `roll://`
    reference among the project's `env` (roll secrets reads a reference into one preview's
    environment, as whoever wrote it);
  - the project's per-branch variables (`env_for`);
  - the preview's own variables;
  - the branched resources' URLs and credentials (`DATABASE_URL`, `REDIS_URL`, the table under
    "Services");
  - `ROLL_PREVIEW`, `ROLL_PREVIEW_URL`, every `ROLL_PREVIEW_URL_<SERVICE>`, `ROLL_PREVIEW_KEY` and
    `ROLL_CHANGE`. Neither `roll.toml` nor the project's `env` can set a `ROLL_*` name, so a
    build can tell it's shared by `ROLL_PREVIEW` being unset;
  - the mail catcher's settings (`SMTP_*`, `MAIL_*`, `EMAIL_*`), traces' (`OTEL_*`), a cloud's
    OIDC variables (`ROLL_OIDC_URL`, `ROLL_OIDC_AUDIENCE`) and the interception's
    `ROLL_INTERCEPT_CA`;
  - a mail provider's API key (`RESEND_API_KEY` and the other names a preview whose mail is
    caught loses), always: a start may not have it, and a build sends no mail.

  A build that needs one of these (a private registry's token kept in roll secrets, a page
  prerendered from the preview's own database) isn't one to share: without the key it builds per
  preview, as before. Starts don't change: each runs from the build with its own whole
  environment.
- **Its key.** The build is kept by its project, service and revision and a digest: 40 hex
  digits of an HMAC-SHA-256 (`roll_crypto`) over the project, the repo, the service, its `dir`,
  whose code built it and each of those variables' names and values (sorted by name, every
  field with its length). It's keyed with the deployment's signing key (the one screenshot links
  are signed with, sealed with `ROLL_SECRET_KEY` and the same on every node), so a digest
  doesn't even confirm a guessed value. Only the digest is kept or logged, in an image's name
  and labels or an object's key: never a value. A node without `ROLL_SECRET_KEY` has a signing
  key of its process's own, so a restart there builds again.
- **Who starts from it.** Every preview of the project's own code that runs that revision of
  the service: main's baseline, a change whose head is at it, main's code on a copy
  (`api@main`), and above all every change's preview for the services of the project's other
  repos, which run at their default branch's head. A revision is one tree, and `dir` is read
  from that tree's `roll.toml`, so the same build is the right one for each. Concurrent starts
  wait for one build, across previews; on the fleet two nodes may each build once, and the
  newer is what starts use. The build's output is the `build:<service>` job of the preview
  whose start needed it. A preview that starts from one it didn't build says so once in its
  activity ("api runs from the build of 4f2a91c0d3 its project's previews share").
- **A variable changed** is another digest: the next start of any preview builds again, and the
  build for the old values goes once the new one is in use (only the newest of a project's
  service and revision is kept). A service that's running keeps running from what it started
  from.
- **Trust.** Only the repo's own code shares. A fork's preview (`trusted: false`) ignores the
  key: it builds its preview's own, with its own start's environment and its own package
  cache, as without the key, even at a revision the project shares a build of. So a build made
  by code from outside the repo, or with a cache such code wrote, is never what the repo's own
  previews start from, and a build made with the repo's cache is never what a fork starts
  from. Whose code made a shared build is part of its digest and written on it (the image's
  `sh.roll.code.trust=repo`; an object's place under `shared.builds/`), and nothing lists it
  as a preview's own.
- **Kept as builds are**, on both runtimes ("Build once, start fast"):
  - **Docker**: an image `roll-previews-build-shared-<digest>-<service>:<revision>`, labelled
    `sh.roll.code=preview-image` with its project (`.project`), its digest (`.shared`), `.trust`,
    its service, revision, bytes and when it was made, and no preview (`.change`). The
    environment it was given is reset in it as any kept build's is.
  - **The fleet**: an object under
    `code/builds/shared.builds/<project>/<digest>/<service>/<revision>/<when>-<random>.tgz`, for a
    service that also says `build_keeps = "tree"` (without it nothing is kept there, shared or
    not). `shared.builds` is a name no preview's key starts with, as `repo.caches` is.
  - **Eviction.** It stays while a preview of the project's own code runs its revision of the
    service or keeps it as an earlier push, whichever preview built it. A preview's service
    that goes takes it only when no other preview still does (asked then); the sweep takes any
    that nothing runs any more, and any but the newest of its service and revision. A store
    that can't be read keeps it. A preview that moves to another node leaves it where it is:
    it's the project's, and goes with its revision.
  - **The cap** counts it once, to its project, with the project's other builds. Past the cap
    it goes as the project's oldest would, and the next start builds again.
- **Not yet**: a `dockerfile` service's image (it's given no variable, so its revision alone
  could key it); the base secrets environment's keys in a shared build (roll secrets would
  have to read a base for no one preview). roll code's own single-container previews and roll
  apps' services keep no build here, so the key changes nothing for them.
- **Not suggested.** The detected section ("A repo without `[preview]`") never writes it: roll
  can't know that a build reads nothing of its preview.
  `previews_of_one_revision_share_one_build_under_build_env_project`,
  `a_changed_project_variable_builds_the_shared_build_again`,
  `a_forks_build_is_never_shared`,
  `a_build_a_projects_previews_share_is_kept_apart_from_each_previews_own`.

**A repo's own Dockerfile** (Render and Railway build a repo's Dockerfile as its service). A
service that builds from one names it instead of an image and commands, and gets a preview without
roll apps:

```toml
[preview]
dockerfile = "Dockerfile"    # the repo's own, built once per revision
port = 8080                  # where its app listens (its EXPOSE)
health = "/healthz"
# run = "node server.js"     # optional: the image's own ENTRYPOINT and CMD without it
```

- **The key.** `dockerfile` is a file of the repo, relative to the service's `dir` (the repo's
  root for `[preview]` and for a service without one), written as `dir` is (`Dockerfile`,
  `docker/web.Dockerfile`: never absolute, no `.` or `..`, each part of `A-Za-z0-9._-`). It takes
  the place of `image`, `build` and `build_keeps`. `dockerfile` with `image` ("dockerfile and image
  are one or the other…"), with `build`, `build_keeps` or `build_env` ("build, build_keeps and build_env go with image…")
  or without `port` is a `roll.toml` error, said as any is. `run` is optional: without it the
  image's own `ENTRYPOINT` and `CMD` start the service; with it, `sh -c <run>` does, in the image's
  own working directory (the image needs a shell then). Every other key is as for any service,
  and a start gets the environment any start gets (`PORT` is the service's `port`).
- **The context** is the service's folder: `dir`, or the whole tree without one. A monorepo's
  Dockerfile that copies from the root is `dockerfile = "apps/web/Dockerfile"` with no `dir`; one
  that builds in its own folder is `dir = "apps/web"` with `dockerfile = "Dockerfile"`. It's
  copied, never bind-mounted: the work tree is leased only while roll copies that folder into a
  directory of the build's own (links as links, never followed), and the build reads the copy.
  The copy is made under rolld's home (`<home>/previews/builds/work`, emptied when the daemon
  starts, never the system's temporary directory) and holds at most 2 GiB of files in at most
  1,000,000 entries: past either the start fails saying so ("its build context is larger than
  2048 MiB"). `.dockerignore` applies as Docker reads it, and so does the Dockerfile's own
  (`<dockerfile>.dockerignore`, beside it); neither shrinks what roll copies.
- **A pushed tree is hostile.** Before anything is copied, every part of `dir` and of
  `dockerfile` is read with `symlink_metadata` in the leased work tree: a part that is a link (out
  of the tree or not), a folder where the file should be, a file over 1 MiB or one that isn't
  there fails the service's start saying which (`dockerfile "Dockerfile": apps/web/Dockerfile is
  a link…`), and so does a `.dockerignore` that is a link.
- **What a Dockerfile may not do** (`image_builder::dockerfile_ok`), each refused before
  anything is built, the start's error naming it:
  - **A `# syntax=` line**, any: a frontend is an image BuildKit fetches and runs to read the
    file, and an older one reads it differently from roll (no heredocs), so roll's reading of
    the file would miss what's built. A preview's Dockerfile is built with the builder's own.
    The same for the two other ways BuildKit takes a frontend from the file: a `#!` first line
    (BuildKit drops it, then reads what follows), and JSON where the instructions start, after
    comments or not (`{"syntax": "…"}`).
  - **`ONBUILD`**: its instruction runs in whatever builds on the stage, unread by roll. The
    word can't appear in the file outside a comment, however it's split over continued lines
    (so `FROM node:onbuild` is refused too).
  - **What BuildKit would fetch itself**, as roll apps refuses it (`apps_build::check_fetches`,
    `check_base`): an `ADD` of a URL, a base on a registry at a private address.
  - **A base that is one of roll's own images on the node** (`roll-previews-build-…`, another
    preview's kept build; `config::rolls_own_image`: a bare name starting with `roll-`). The same
    name is refused as a service's or a check's `image`.
- **The build** runs once per preview, service and revision, concurrent starts of a revision
  waiting for one build, as with `build`. It never runs on the Docker daemon's own BuildKit:
  that one fetches from the host's network, shares its layers and cache mounts between every
  build on the node, and holds its steps to no limit.
  - **A builder of its project's own** (`image_builder`: `docker buildx`'s `docker-container`
    driver, BuildKit in a container, as roll apps' builds have, its image named by digest: it
    runs privileged): one for the project's own code and another for code from outside its repos
    (a fork's), made for the build and removed after it, its cache kept in its volume for the
    next. A fork's build never runs on the builder the project's own code uses, whatever its
    Dockerfile or its base images do.
  - **Its network** is the builder's own, made and removed with it: `--internal`, with no
    address of the host's on it, and nothing else on it but the node's egress proxy (a build's
    steps run in their builder's network with `NET_RAW`, so no other project's builder, and not
    the same project's other one, shares a segment with them). The isolated gateway is Docker
    28's: image builds check the server's version (28 or later) and read back the network they
    made (`--internal`, both isolated gateway modes, no gateway); one that isn't all of that is
    removed and the build refused, saying why. The
    proxy is roll previews' own for any host at its public addresses, on ports 443 and 80
    (`egress.js` with `ANY=1`, the proxy a preview's listed hosts go through; made again when
    `egress.js` or what it's made with changed). It's on every builder's network and on
    Docker's default one, so it's made with IP forwarding off (`net.ipv4.ip_forward=0`, and
    IPv6's where the host has it): a step with `NET_RAW` can address a packet to it for
    anywhere, and it routes none on, to the host or to another builder's network ("Egress"). BuildKit's own fetches (base images, a base image's `ONBUILD ADD`) and
    its steps go through it, the steps by the proxy variables every package manager reads:
    nothing reaches this host, a private network or the cloud's metadata service. In a project
    whose previews' code has no route out (`egress: "roll"`, or a fork's under `egress_forks`)
    the steps get no network at all (`--network none`), not even the proxy; base images are
    still pulled.
  - **Its limits.** A builder, its steps with it, has 4 GiB of memory, 2 CPUs
    (`ROLL_PREVIEWS_BUILDER_MEMORY_MB`, `ROLL_PREVIEWS_BUILDER_CPUS`) and 4,096 processes, and
    its cache 5 GB, which it's brought back under after every build (`buildx prune`, before
    the builder goes: BuildKit collects by itself only as a builder starts). A build starts only
    with 16 GiB free where Docker keeps its images and where contexts are copied ("this node has
    9 GiB free…"), and is watched while it runs (`Builders::guard`): it's stopped once the free
    space there is under 8 GiB, or once it has added 16 GiB to its builder's volume (measured
    every 10 s; twice what its image may be), saying which.
    It has `build_timeout` (an hour), and a stop (a sleep, a new push) stops it at once. One
    image build runs per project at a time; another of the same project waits before anything
    is copied, saying so in its output, and isn't billed for the wait.
  - **No secret, no login.** No build argument comes from the preview's environment (none of
    its variables, data URLs or secrets: read them at run time), there's no `--secret` and no
    SSH agent, and no entitlement is given. The Docker CLI runs with none of rolld's own
    environment and under a configuration with no registry login
    (`<home>/previews/builds/docker`), so a login of the node's (an ECR login, a credential
    helper) never pulls a tenant's base.
  - **Its bases come from their registries**: the builder holds none of the node's images, so
    another preview's kept build is never a base, whatever a `FROM $ARG` resolves to.
  - **Its layers and cache mounts are its repo's own.** Within a builder each repo's are kept
    apart as roll apps keeps a service's (`apps_build::isolate_caches`: every cache mount's `id`
    under a namespace, every stage's `RUN` steps keyed by `ROLL_LAYERS`, the one build argument,
    its value in the CLI's environment and never on its command line). The namespace is an HMAC
    of the project, the repo and (for a fork) the preview under a secret of the node's
    (`<home>/previews/builds/cache.key`, 0600, made once): nothing made of ids a Dockerfile, or
    a base image's `ONBUILD`, could name. A repo's previews share them, so a second preview
    builds from the first's layers; a fork's preview has its own.
  - **Its image's size.** The image is loaded under a name of the build's own and gets its kept
    name only once it's whole and within 8 GiB (never more than
    `ROLL_PREVIEWS_IMAGES_MAX_GB`): a build stopped in between leaves nothing a start would run
    (the sweep removes it, never one a build of this daemon's is still loading), and a larger
    image fails the start saying its size.
  - **Its output** (`docker buildx build`'s plain progress) is the preview's `build:<service>`
    job at the head the start was at, followed while it runs, then kept and masked as a build's
    is, and its time counts as a job's at the service's `memory`, from when its project's slot
    was its. A build that fails fails the start with its exit code and its last 30 lines.
  - **What's left on a node**: each project's two builders' caches (a volume each, at most 5 GB,
    not counted in `ROLL_PREVIEWS_IMAGES_MAX_GB`), removed once the project has no preview left;
    the node's proxy; and the builders and networks a daemon that stopped mid-build left,
    removed by their names when it starts.
- **The image** is kept as a build's is: the same name
  (`roll-previews-build-<preview>-<service>:<revision>`), labels and home, so "Eviction" above
  holds for it unchanged (it goes with its pushes, its service, its preview and from a node the
  preview left, and past the cap). Its labels are given on the command line, over whatever the
  Dockerfile or its bases say. It counts whole against the cap: a committed build counts what it
  adds to its base image, and which of a built image's layers another image shares isn't known.
- **Starts** run from that image with no tree copied in, in the image's own working directory,
  without the repo's package cache mounted (its variables would point an image's tools away from
  what the image installed).
- **A fork's Dockerfile** builds under the rule its start has. The build is part of the start,
  and a start of code from outside the repo is refused until a writer approves that head
  (`approve-run`), checked again at every start: nothing of an unapproved head is built.
- **On the fleet** (Fargate) there's no build: Fargate runs images and can't build one. The
  service doesn't start, its error and the preview's activity (once) saying why, with what to do
  ("web doesn't start: this runtime runs images and can't build one from a Dockerfile (roll.toml:
  image, build and run instead, or a roll apps service)"). It never falls back to another way of
  starting. roll code's own single-container previews refuse a `dockerfile` the same way.
  `a_dockerfile_is_built_once_per_revision_and_starts_run_from_its_image`,
  `where_no_image_can_be_built_a_dockerfile_service_says_so_and_doesnt_start`,
  `a_dockerfile_that_reaches_past_its_own_build_is_refused_saying_why`,
  `dockerfile_with_image_or_build_is_a_config_error`,
  `a_dockerfile_is_built_on_a_builder_of_its_own_into_the_kept_image`.

### A repo without `[preview]`

Vercel, Netlify and Render detect a repo's framework when it's imported, so its first pull request
has a URL. roll does the same for `roll.toml` services, without writing anything for the team:

- **Detection.** For each repo a project stands for (`Workspace::trusts`) whose `roll.toml` has no
  `[preview]` (or that has no `roll.toml`), in a project with no roll apps services, roll apps'
  detector (`crates/apps-build`'s `plan`: Next.js, Vite, Astro, Remix, Python, Go, Ruby, PHP, a
  static `index.html`…) reads the default branch's head through previews' code port
  (`Source::suggest`, a leased work tree read as a hostile one, `DirTree`). It only reads files:
  nothing is installed, built or run. A root it can't place, or a JS workspace's root
  (pnpm-workspace.yaml, package.json's `workspaces`: the monorepo, not its app, unless none of
  its folders is one), falls back to the folders roll apps' monorepo import finds an app in
  (`candidates`): one is a `[preview]` that `cd`s into it, and several (a `package.json` with a
  start script in `apps/web` and in `apps/api`, a Python app beside a Next.js one) are
  `[[preview.services]]`, one per folder (at most 8), named after it, with its `dir`.
- **The section** (`roll_previews::suggest`, or each service): `image` is the image roll apps' build of it starts
  from (`node:22-slim`; `oven/bun:1` for bun); `build` its install and build commands joined, so
  they run once per revision and every start and wake runs from the kept build ("Build once,
  start fast"), written to stay in the repo's folder where roll knows how and then said so
  (`build_keeps = "tree"`, which keeps it on the fleet too): npm and bun as they are, pnpm and
  yarn through corepack's commands put in the tree and on the path
  (`corepack enable --install-directory /app/.corepack/bin`, `COREPACK_HOME` beside it: plain
  `corepack enable` writes into the image, and `corepack pnpm …` leaves a script that calls
  `pnpm` without one), pip into a `.venv` in the folder; any other build is left as its tools
  run it, without the key, and its "why" says so; `run` only its start command; `port`
  the one roll apps would give it; and `health` its framework's path (Rails' and Laravel's `/up`),
  else `/`, so the preview is `ready` only once the app answers, never while a first start still
  installs. A static build is served by its framework's own preview server (`vite preview`,
  `astro preview`) or `serve`; plain files by busybox's httpd, as roll apps serves them, with no
  `build`.
- **What it watches.** An app at the repo's root has no `watch`: every push rebuilds it. A
  folder's app watches its folder and what its build reads outside it, so a push that only bumps
  the root's lockfile or a shared package rebuilds it and one to another app doesn't: a workspace
  package (pnpm, npm, yarn or bun workspaces) the workspace packages it depends on, transitively,
  and the root's manifests, lockfile and task runner's config (`apps_build::workspace_deps`, as
  roll apps watches one); any other folder the root's `package.json`, `pnpm-workspace.yaml`,
  lockfiles, `turbo.json` and `nx.json` that are there. Never the workspace's whole globs
  (`apps/*` would rebuild every app on every app's push). A service writes them from its `dir`
  (`watch = ["**", "/pnpm-lock.yaml", "/packages/ui/**"]`). A list longer than a service may
  have (50) is left out, so every push rebuilds it rather than one keeping a stale build. A repo that builds from
  its own Dockerfile (roll apps' detector puts a root `Dockerfile` before every framework) is
  suggested `dockerfile = "Dockerfile"` with the port it `EXPOSE`s (roll apps' reading of it,
  else `$PORT`'s default) and `health = "/"`, started by the image's own command; a folder's is
  a `[[preview.services]]` entry with its `dir` ("A repo's own Dockerfile"). Only where the
  runtime builds images: on the fleet it gets none, its why saying a roll apps service builds
  it. Nor does a repo whose `roll.toml` doesn't parse. Every suggestion is parsed as
  `roll.toml` would be with it added, so it never suggests a file a preview would refuse.
- **`GET /v1/previews/projects/{project}/suggest`** answers it per repo, with why (or why
  nothing), and the head it read (`base`); roll MCP's `previews_suggest` maps onto it. It's read
  as the project's settings are, and it never answers a repo's own file.
- **Opening the change.** "Add this to roll.toml" (the Previews tab's empty state, the preview
  rules, a preview's sheet) opens a change on the repo through roll code's own route for a change
  with a file edit (`POST /v1/code/repos/{owner}/{repo}/changes` with `base`, `message` and
  `files`), as the person who clicked it, titled "Add a preview to roll.toml": the dashboard reads
  `roll.toml` at `base` through roll code (`…/blob/{base}/roll.toml`), creates it when missing or
  appends the section when it has no `[preview]`, so the person's own rights on the repo decide
  both the read and the change.
- **A preview with no services says so.** A preview of such a project is still `ready` with its
  data only (its state machine doesn't change), but its activity says "no services: roll.toml has
  no [preview]" once a head, with what roll suggests for its repo, and its record carries the same
  (`no_services: {head, why, suggestion, suggestion_why}`), which the list and the sheet show with
  the suggestion's "Add this to roll.toml". `a_preview_with_no_services_says_so`,
  `a_repo_without_a_preview_section_gets_one_suggested`.

### OAuth callbacks

Sign in with Google (or GitHub, Microsoft, Auth0, any OAuth 2 or OIDC provider) works in a
preview without registering each preview's host with the provider. A provider allows only a
fixed list of redirect URIs (a GitHub OAuth app allows one), and a preview's host changes with
every change. Vercel's users get around it with Auth.js's `redirectProxyUrl`; roll does it for
every app, which only has to read one variable.

- **One callback per project.** Each project has a stable redirect URI on roll's preview domain:
  `<scheme>://oauth--<project id>.<domain>/_roll/oauth/callback` (the project's id as a host
  label, `prj_ab12` as `prj-ab12`). Register it once with the provider. The project's preview
  rules in the dashboard show it with a copy button, and `GET`/`PUT …/settings` answer it as
  `oauth_redirect_uri` (roll's, not a rule: sent back, it's ignored). Its label holds `--`, which
  no preview's host can (a host label is made by `label_part`, which never makes two dashes in a
  row), and it's made from roll's id for the project, never from a name a tenant picks.
- **`ROLL_OAUTH_REDIRECT_URI`.** Every web service of a trusted preview on roll's runtime gets it,
  as it gets the other `ROLL_*` variables. The app uses it as the `redirect_uri` of its authorize
  request and again in its token exchange, so the two match. A fork's preview never gets it (a
  `roll.toml` that sets it has it removed), nor does a worker or a run on a copy of the data.
- **On the way out.** When a trusted preview's service answers any request with a redirect (3xx)
  whose `Location` is an authorize URL with one `redirect_uri` equal to the project's callback
  (its host and path; any port), roll's proxy swaps its `state` for roll's own: `roll1.` and the
  base64url JSON of the preview, its project, the service, the app's `state` (none when it sent
  none), an expiry 10 minutes on and the app's callback path, then a base64url HMAC-SHA256 of it
  under the store's key (the one screenshot links use, sealed with `ROLL_SECRET_KEY`, the same on
  every node; through `roll_crypto`). Nothing else in the answer changes. A `Location` naming any
  other `redirect_uri`, a relative one, a fork's preview's redirects, or a state that's already
  roll's pass as they came.
- **The callback.** A `GET` of `/_roll/oauth/callback` on the project's callback host checks the
  state's MAC, then its expiry, that the host is its project's, and that its preview still exists,
  is that project's and runs trusted code now (whatever it ran when the state was signed: a fork's
  never takes a sign-in, approved or not). Then it answers 302 to the preview's own service
  (its URL read from the store by the signed preview id and service, never from the request: an
  earlier push's URL for an earlier push's sign-in), at the app's callback path, with the
  provider's query as it came except `state`, which is the app's again. `Cache-Control: no-store`
  and `Referrer-Policy: no-referrer`, since the provider's code is in the URL. Anything that fails
  a check gets a plain 400 page saying why, never a `Location`; a `POST` (a provider's
  `response_mode=form_post`) is a 400 too, saying to ask for `query`; any other path there is the
  404 of a host that names nothing.
- **The app's callback path, per provider.** The authorize URL names roll's callback, so it can't
  say where the app takes the answer. The project's rules do, by the authorize URL's host, read
  when the state is signed and carried in it. In order:
  1. `oauth_callback_paths`, a map of provider hosts to paths (`{"github.com":
     "/auth/github/callback"}`; a lowercase host, no port; 20 at most);
  2. `oauth_callback_path`, the project's one path, for any provider the map doesn't name;
  3. Auth.js's `/api/auth/callback/<provider>` for a well-known host: `accounts.google.com`
     (`google`), `github.com` (`github`), `login.microsoftonline.com` (`microsoft-entra-id`),
     `gitlab.com` (`gitlab`), `discord.com` (`discord`), `appleid.apple.com` (`apple`),
     `slack.com` (`slack`), `id.twitch.tv` (`twitch`), `accounts.spotify.com` (`spotify`);
  4. `/api/auth/callback/google`.

  A path the project set always wins over one roll guesses, so a rule saved before the map
  keeps working: an Auth.js app with Google and GitHub needs no rule at all, and one with its own
  paths names each provider in the map (or sets `oauth_callback_path` for its one provider). Every
  path is a path on the preview's own host: no query, `#`, `%`, `\`, `..` or `//`; 200 characters
  at most.
- **A sign-in a page starts.** A single-page app (Supabase's, Firebase's or Clerk's client, or
  plain code) builds the authorize URL in the browser, so no redirect passes roll's proxy. It sends
  the browser to `/_roll/oauth/start?to=<the authorize URL, percent-encoded>` on its own host
  instead. roll's proxy answers it before the app, behind the preview's gate like any of its pages,
  for a trusted preview only, and only from the preview's own page or a URL its visitor typed:
  `Sec-Fetch-Site` `same-origin` or `none`, or, from a browser that sends none, a `Referer` on the
  preview's own host (another site's link or page that sends its visitor through roll to a
  provider gets the 400 page). `to` must be one absolute `https://` URL (also `http://` where roll's
  previews are plain http, in local development) on a well-known provider's host or one
  `oauth_callback_paths` names, with exactly one `redirect_uri`, the project's callback. The
  answer is a 302 to `to` with its `state` wrapped exactly as a service's redirect's is,
  with `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. Anything else is a plain 400
  page with no `Location`. It isn't an open redirect: it sends a browser only to a provider host the
  project named or roll knows, and only with an authorize request whose answer goes to roll's
  callback, which hands it only to a trusted preview of the project at its own host.
- **In the app.** Set the OAuth library's redirect URI option to it, which it sends in the
  authorize request and the token exchange alike: Auth.js's `redirectProxyUrl`, Passport's
  `callbackURL`, arctic's `redirectURI`. Outside a preview the variable is unset, and the app's
  usual one applies.
- **On roll apps.** A preview whose project runs roll apps services is served by apps' ingress at
  its `pv-…` environments, which does the same through roll previews (`Engine::oauth_wrap`,
  `Engine::oauth_start`, asked through the port apps' proxy has for notes and feedback): a trusted
  preview's environment gets `ROLL_OAUTH_REDIRECT_URI` with its other variables (one of those roll
  set, listed with them), apps' proxy wraps the `Location` of an app's 3xx on the environment's own
  host (not a deployment's URL, nor roll's own answers) and nothing else, and it answers
  `/_roll/oauth/start` after the environment's gate (its sign-in, link, share or password), from
  the environment's own page only, by the same rule. Any
  other environment's redirects, and an untrusted preview's, pass as they came. The path is the
  same on both: apps' own paths are `/__roll/…` and its `/_roll/` ones (`otlp/`, `oidc/`,
  `config/`…) don't take `oauth/`.
- **Not yet.** The callback is on roll's preview domain only, so a project with its own preview
  domain registers roll's.

`an_oauth_answer_comes_back_to_the_trusted_preview_that_asked`,
`each_providers_sign_in_comes_back_to_its_own_path_and_a_page_can_start_one`,
`an_app_path_is_the_projects_before_roll_guesses`,
`only_a_trusted_previews_services_get_the_projects_oauth_callback`,
`a_roll_apps_preview_gets_the_projects_oauth_callback_while_trusted`, and apps'
`a_trusted_previews_sign_in_is_wrapped_for_the_projects_callback`.

## Git URL services on roll apps

A roll apps service built from a Git URL (roll apps' `Source::Git`, public or with a private
repository login, no roll code repo)
gets a preview per branch, as a roll code repo's branches do. roll apps' push hook (the
repository's own webhook: GitHub, GitLab, Bitbucket) hands previews each push to a branch that
none of the service's environments follows, after checking the branch really is at that commit
(`apps_control::integrations::GitPushes`; rolld wires it to `Engine::git_push`). Then:

- In each project that stands for the service (on its canvas and `Workspace::trusts`: anyone may
  put any service on their own canvas, and a project that doesn't own it gets none of its
  branches, titles or commits), under its rules (previews on, the branch
  matching `branches`, no `[skip preview]` in the message, room under `max_previews`), the
  branch's preview is made, or moved to the pushed commit. A deletion deletes it. The same push
  twice changes nothing.
- The preview's repo is `git:<service id>` (the catalog says so for Git sources), so its
  services deploy at the pushed commit through roll apps' own `deploys {revision}`, with every
  data branch, mask, egress rule and screenshot as any preview has. Another Git URL service of
  the project builds its own (production's) commit.
- Only the repository's writers move its branches (roll apps checks the push), so these previews
  are trusted.
- Pull requests (roll apps' `GitPull`: GitHub's `pull_request`, GitLab's merge request events,
  every claim checked against the repository's refs, `refs/pull/<n>/head` for a fork's) name
  their preview by title (plain words, at most 200 characters) and link it (`pull`, `https://`
  only). A same-repo pull request is its branch's preview. A fork's is `pull/<n>`, untrusted
  (secrets resolve untrusted, as a roll code fork's do), and runs nothing until a writer approves
  that head (`POST …/approve {head}`, the sheet's "Approve and run"); the next push waits again,
  its services asleep meanwhile. One waiting holds a place under `max_previews` (anyone can open
  them). A close deletes the preview. A later push never makes a row trusted again. A fork's row
  is found by its number (a writer's branch named `pull/7` is another preview). Approving is a
  person's call (a token gets 403). Under Roll only the instance runs closed: roll apps holds
  the `pv-` environment's instance to it (apps' #143), on a gateway that doesn't reach the host's
  services (#240). The build gets none of its secret values (#222, `build_closed`), on a network
  of its own (#238). It can't reach the host's services, the metadata endpoint or any private
  range. Its only way out is a proxy to public hosts, so a fork's build can fetch its packages but
  never reaches roll or the node, and never has a secret to send. rolld's adapter deploys nothing
  to a closed environment that doesn't say `build_closed`, and each deploy says `closed: true`.
  A roll apps that predates either refuses it, so an older node can't build a fork's head
  open.
  A title loses control and invisible formatting characters.
  `a_forks_pull_request_on_a_git_url_service_runs_only_its_approved_head`; live in
  `scripts/preview-apps.sh` with GitHub's `pull_request` events through roll apps' hook (#115:
  `GitPushes::takes_pulls`).
- They say themselves where the code lives (Vercel's status and comment): a `roll/preview`
  commit status on the pushed commit (pending, ready, failed; a fork's that waits is pending,
  "waiting for a writer", unlinked), and for a pull request's preview the same comment a roll code
  change's gets, edited in place, saying "deleted" when it goes. Each is posted only when it
  changed, and what was posted (the comment's id too) is kept, so a restart posts nothing new.
  Through the `GitReport` port: rolld posts with roll apps' GitHub App connection (a short-lived
  token for that one repository; never the service's git login). A service on GitLab or
  Bitbucket gets the same through roll apps (`Apps::commit_status`, `Apps::pull_request_note`:
  `roll/preview` on the commit, and one note on the merge request edited in place, made again
  when it was deleted there), with the service's Git login, sent only to its source's own host
  through the client for tenant-chosen URLs. It's posted on the service's holder, which uses
  that login: a signed fleet hop (`fleet::REPORT`) when that's another node. A service with
  neither gets nothing. The project's `github.status` and `github.comment` switches hold as for a roll
  code change's. A comment's number and id belong to the repository its pull request's page
  names: once the service is connected to another repository, nothing is posted there (an
  independent review's finding). `a_git_url_preview_reports_its_status_and_pull_request_comment`.
- roll code's discovery leaves them alone (they follow pushes, not roll code's branches), and
  keeps them while the service is on the canvas.

`a_git_url_services_branch_push_makes_its_preview`; live in `scripts/preview-apps.sh`: a `git push` of a
branch to the service's repository (roll code's own git over HTTP) and its GitHub push webhook
made the branch's preview, serving the pushed commit, in 21 s (a Docker build); the next push moved
the same preview, and deleting the branch deleted it.

## Secrets

A preview's secrets are an environment of the project's secrets (`feature/roll-secrets`,
docs/secrets.md) called `pv-<preview id>` (an ephemeral environment, labelled `preview`), inheriting from `secrets.base` (`development` by
default) with the project's `env` overrides and the branched resources' URLs on top.

- **A link to a branched parent never hands out the parent's values.** A secrets environment
  inherits its base's links, so a link there to Postgres project P (`PGPASSWORD`, `PGHOST`…), a
  stream (`KAFKA_USERNAME`…), a bucket, Redis or a search cluster that the preview branched would
  still give the parent's (a fork's code included). The branch's values go by those names too,
  set after the secrets layer so they win (`names::with_standard`: `PG*` parsed from the branch's
  app URI, `PGOPTIONS` and `PGSSLMODE` from its query too, as roll apps' Postgres link sets them
  (roll Postgres picks the endpoint by `options=endpoint=…` on one node, so an app connecting
  with libpq's `PG*` names needs it; no `sslmode` there is libpq's own `prefer`, never a
  parent's and never empty, which libpq refuses), the stream's SASL login, the search branch's key and login), and a credential the
  branch has none for is blank (a NoSQL HTTP token, Kafka client properties). The roll secrets
  thread follows with the exact fix: a link to a branched parent isn't resolved at all and comes
  back as `followed`, its name filled from the branch even under a custom prefix.
  The base's links to a branched parent (its list: links, no values, nothing resolved) are
  also set from the branch as the environment's own keys before each ensure, so roll apps, which
  resolves a preview's environment itself, gets the branch's value under a renamed link too.
  `a_branchs_values_go_by_the_names_a_link_to_its_parent_would_use`.
- **Protected values stay out of preview code.** A preview resolves its secrets as `untrusted`
  (roll secrets' flag): nothing of a protected environment resolves, whether directly, by
  reference, by import or through the base. The preview gets its own overrides and links. Only
  a project with `secrets.allow_production` and a trusted change resolve without it.
- **Dynamic credentials live as long as what started with them, and only trusted code gets
  them.** A preview that resolves as untrusted (a fork's code, or a project without
  `secrets.allow_production`) asks for none (`dynamic: false`, roll secrets' own rule for
  untrusted callers, which it enforces too): a GitHub App installation token or a cloud session
  would outlive what the code was approved for. Those keys are left out and named in the
  activity. For a trusted preview, a dynamic link (a per-lease
  database login) is issued to each start of a service (consumer `preview:pv-<id>/<service>`)
  and each seed or release job (`…/seed`, `…/release`). previews keeps only the lease's id, never
  the credential (table `leases`). Each pass, the node that runs the preview renews a lease
  within 10 minutes of its end (`POST …/leases/{id}/renew`; each renewal is in roll secrets'
  audit log, so not more often). It revokes the lease once its service isn't running there
  (asleep, failed, removed, or moved to another node), and the next start revokes the start
  before's. So a sleeping preview holds no credentials. A lease that can't be renewed (revoked
  in roll secrets, or at its 30-day limit) puts its service to sleep, said in the activity, and
  the next request starts it with a new credential. A job's leases are revoked when the job
  ends. Deleting the preview's environment revokes whatever is left. On roll apps a service's
  secrets are roll apps' resolver's (`dynamic: false`), not previews'.
  `a_start_s_dynamic_credentials_live_as_long_as_it_runs`.
- **Production secrets are never inherited unless the project allows it.** A base named
  `production` or `prod` is refused unless `secrets.allow_production` is true, and a fork's
  preview never gets them, whatever the setting says.
- **Where reveals wait on approval, a trusted preview's reads do too.** `secrets.allow_production`
  opens every protected environment the rules name, not only production: the base, and each
  rule's reference into another environment (`env`, `env_for`, `replay_login`). Where one of those
  environments asks for approved reveals (docs/secrets.md, "Approved reveals"), the rule is
  lasting access (`registration: "preview"`, `name` the rule: `secrets.base`, `env: KEY`,
  `env_for main: KEY`, `replay_login: /password`; `to` every trusted preview of the project), so
  a save that makes trusted previews read it (turning `allow_production` on, a new base, a new
  reference, while it's on) needs the saver's reveal there and a lasting approval for exactly it
  (none for whoever waits on no one there: the operator, an admin's session).
  Without one the save answers 403 with roll secrets' code (`lasting_approval_required`, with the
  `lasting` and `project` to ask with, which the rules form offers as Ask and `roll preview
  settings` prints as the `roll secrets reveal-requests open --lasting` line; `step_up_required`; `reveal_approval_required` through roll's MCP server,
  which never uses a person's approval). A save that leaves those rules as they were asks nothing
  (the form sends every rule back), but uses an approval that's waiting for one with none kept;
  those still without one (or whose saver may not reveal there) come back in `lasting_needed`,
  with a warning and, in the form, Ask. What the save passed is recorded in roll secrets, its
  approvals used in that same write, just before the rules are saved and after previews checked
  that nobody changed them meanwhile, so a refused save spends none (previews' rules are in a
  database of its own: a save that then fails leaves a record no rule reads by, which opens
  nothing and is dropped by the next save), and listed in the environment's "Reads as people",
  whose "Turn off" turns `allow_production` off. Whether each such rule still has its approval
  and its maker may still reveal there (rules saved before this was asked, the record dropped,
  the saver's reveal gone) is asked twice, never cached. previews asks at every start and at each
  converge (a wake from roll apps' kept template doesn't converge first); if one hasn't, the
  preview resolves as untrusted, its environment made untrusted too, and its activity says why
  once. roll secrets asks at every read of the preview's environment (one it ensured, labelled
  `preview`, made trusted): a base or a rule's reference into an environment that asks, with no
  record that still holds for that folder and key, reads as an untrusted environment would, at
  once, whatever previews last decided (a reference a person wrote there under their own lasting
  approval is held by its own record). The `preview` label is previews' alone: roll secrets
  refuses anyone else setting or removing it, renaming an environment that has it or changing its
  expiry (previews deletes by slug, and its rules hold a trusted one's base only while it keeps the
  slug previews gave it and an expiry), and an environment without it reads its base only by a
  `base` record (docs/secrets.md, "Bases"), which previews' own never have. A restore of a project's
  backup skips previews' environments: previews ensures them again. A preview's own variable never names the keys of an
  environment that asks (other than the base): only the rules hold a lasting approval, so setting
  one is 403, saying to put it in the rules, and one stored before resolves its preview as
  untrusted the same way. A save that changes `secrets.base` or `allow_production` (an approver's
  "Turn off" too, which moves a production-named base back to `development`) says what changed
  and who saved it in each of the project's previews' activity, and roll secrets audits each rule
  dropped or recorded in the environment it reads (`preview_rule.drop`, `preview_rule.record`).
  `allowing_production_where_reveals_wait_on_approval_needs_a_lasting_approval`.
- rolld's adapter talks to roll secrets' API (`feature/roll-secrets`). A project with no secrets,
  or a node without roll secrets, gives its previews no environment: a service then gets the
  overrides and resource URLs only.
- **The environment is untrusted itself** unless the project allows production and the change is
  trusted: it's made with `"trusted": true` only then (roll secrets refuses a protected base to
  an untrusted environment whoever reads it, so roll apps deploying it as `app:<service>` gets no
  more than the preview would). Turning `allow_production` on or off makes a new environment.
- **One idempotent call.** Each converge ensures it with `PUT …/environments/pv-…` (roll secrets'
  ensure: made if missing, `replace: true` so its own keys are exactly the overrides and branch
  URLs, a removed override doesn't linger; an unchanged repeat records nothing). A different base
  or trust answers 409, and the environment is made again.
- **It expires by itself.** `ttl_minutes` is a day, renewed by each whole converge (every
  hour for a settled preview, at once for a deploy, a reset or a refresh), so a teardown that never happened
  leaves it for a day at most; roll secrets then deletes it and revokes its leases.
- **Keys that don't resolve are said.** A reference to nothing, or to a protected value an
  untrusted preview may not read, leaves the key out (a check would fail on it): it isn't set,
  never set empty. The preview's activity names those keys and why once, again whenever the set
  changes.
- The environment is deleted with the preview.

## Schema changes

A reviewer of a change with a migration wants to see what it did to the database without opening
the preview (Neon's GitHub integration posts a schema diff). Once per head, after the `release`
(or seed) has run, rolld reads each Postgres branch's catalog and its parent's through the
endpoints' query route: one line per table, view, sequence, column (type, nullability,
default), index, constraint, enum, function and extension in the user's schemas. The two sets
are compared (`roll_previews::schema::diff`), and `+ …`/`- …` lines, at most 200, go on the
preview. The pull request comment folds them under "Schema changes", the dashboard's preview
sheet and `roll preview show` list them. A catalog query is milliseconds; it runs only for projects
with a `seed` or `release` (what changes a schema before services run), and reading the parent's
starts its compute if it sleeps, once per push. Object names come from the change's own
migrations (a fork's too), so each line is made printable once, where the diff is made:
control characters escaped (a newline in a name can't fake a line, an escape sequence can't reach
a terminal), lines cut at 300 characters, 200 lines at most; the comment keeps them inside a fence
they can't close. A failure to read is
logged and read again on the next converge; it never fails the preview. Only what the change made is
named: each branch's own lines are kept as it's made (masked, before any seed or release runs;
`base_schema` on its resource row, read from the branch alone), and a line counts only when the
branch also differs in it from that base (`schema::diff_since`). Another change's migration that
lands on production while the preview is open isn't read as this one dropping its table, in the
lines or the risks. A branch made before bases were kept, or whose base couldn't be read (said in
its activity), is compared with its parent alone.

Other open changes of the same repo whose previews' schema changes touch the same tables are
named under them (another repo's never are: a public repo's comment never names a private repo's
branch or tables) (`schema_overlaps`, PlanetScale's conflicting deploy requests: a table added or dropped, a
column, a constraint or an index on it, `roll_previews::schema::tables_touched`; 5 changes and 5
tables each at most), on the sheet and in the pull request comment ("**Also changing these
tables:** `feat/b` (`public.users`). Whichever lands second migrates a table the first one
changed"), since the second to land migrates a table the first already changed.

What in those lines would hurt production when the change lands is named above them
(`schema_risks`, `roll_previews::schema::risks`; PlanetScale's deploy request warnings, Atlas's
migration lint): a table that goes ("production's rows go with it"), a column that goes, a
rename included ("the version running while it deploys may still read it": expand, then
contract), a column whose type changes ("Postgres may rewrite the table under an exclusive
lock") and one made `NOT NULL` ("scans the table under an exclusive lock", where a `CHECK … NOT
VALID` validated first doesn't); on a search branch, an index that goes ("its documents go with
it") and a field whose type changes ("a mapping can't change in place": a reindex). Added
columns, fields and indexes aren't risks here: the release ran
them on production's own rows, and its time is said beside it. The risks are read from every
line, not only the 200 shown (a migration of many removals still names its type changes), at most
20 with a count of the rest; a view's columns are `view column` lines, never a table's risk, and
`NOT NULL` is read before a column's default (whose text could say anything). The comment lists them unfolded
as "Migration risks", each in a code span its names can't close; the sheet and the change page
show them in red over the lines (the change page with the lines folded).

Search branches the same way: each one's `_mapping` and its parent's, read through roll search's
operator console request (no cluster password), become `index <name>` and `field <index>.<path>
<type>` lines (nested fields and multi-fields by path, system indices left out), so a change
whose code adds or retypes a field says so (live: `+ field products.price float` after the
preview wrote a document with a price). An index the parent made after the branch started (the
cluster's `parent_at`: a connector's first sync, a rollover, a day's `logs-…` index) that the
branch doesn't have is left out: production's new index, not one the change drops (live: a
connector's index the parent's sync makes after the preview is no risk). With several such
resources, each one's lines follow a `# <kind>:<ref>` heading.

## Egress

A preview runs a change's code against real data, and caught mail and removed provider keys
close only the commonest way it reaches real people. A webhook to a customer, or a call to a
payment provider's live API, is still one line of code away. A project chooses what its
previews' code may reach:

- `egress: "open"` (the default, as before): anything.
- `egress: "roll"`: only roll's own products (the preview's branches) and roll's proxy in front
  of it. Nothing on the internet. Only where the runtime closes a network (Docker; Fargate,
  roll.sh's, once its stack has closed subnets: "Roll-only egress on the fleet"): elsewhere
  saving it is refused, and a preview that has it doesn't start ("What a runtime can keep").
- A fork's preview's pages carry a Content-Security-Policy (`runtime.rs` `fork_policy`): they
  may load from and send to only the preview's own hosts (`default-src 'self'` and its services'
  origins; inline scripts, `eval`, `data:` and `blob:` still allowed, so its pages run as they
  did; `form-action` the same). An approved fork's code could otherwise read what a reviewer's
  page shows (rows of the repo's data) and send it to another site from their browser, around
  `egress_forks`, which holds only its server. A policy of the page's own still applies (a
  browser keeps both); a navigation away isn't something a policy can stop. Previews' own proxy
  and roll apps' for a fork's `pv-` environments (a closed one: roll apps' #1032 adds the same policy, its origins the same `pv-` name's hosts across the project's services and their custom domains; live in `scripts/preview-apps.sh`, the fork's pages carry it and the same repo's pull request's don't). `runtime::tests::service_hosts_reach_their_containers`.
- `data_forks`: what a fork's preview's data is. It's `"schema"` by default: its branches hold the
  structure without the rows (Postgres' schema, NoSQL's tables, streams' topics, queues' and
  tasks' definitions), whatever the project's own previews get, and a kind that can't be
  structure-only (Redis, buckets, search, a Neon branch) is left out, its variables blank. A fork's code is
  approved to run, not read for what it does with the rows it can see, and masks only hide the
  columns someone named. `"same"` gives it what the project's own previews get, masked the same.
  A fork's seed still fills its structure. Changing it reaches a fork's existing previews at their
  next converge, which makes their branches again. `a_forks_preview_gets_the_datas_structure_only`.
- `egress_forks`: what a fork's preview reaches when `egress` is `"open"`. It's `"roll"` by
  default, with `egress_hosts` still allowed through the proxy; `"open"` lets it reach what the
  project's own previews do. Where the runtime closes no network (Fargate without the stack's
  closed subnets) the default means an
  approved fork's preview doesn't start: it never runs open unasked ("What a runtime can keep"). A fork's head runs only once a writer approves it, but an approval
  is to run its code, not a read of what it sends out. With open egress, an approved fork could
  post the values it resolved (staging's, since an untrusted preview never gets a protected
  environment's) anywhere. This mirrors roll secrets' split, where untrusted gets less. Asked
  for by the roll secrets thread (2026-11-17). It holds for its services and for its seed,
  release and teardown jobs: each runs on the preview's own network, with the listed hosts
  through its egress proxy (an adversarial review found the jobs ran on Docker's default bridge).
  On roll apps it holds for the instance (apps' #143; its gateway isolated from the host's
  services, #240). The build has none of its secret values (#222, `build_closed`). It runs on a
  network of its own whose only way out is a proxy to public hosts (#238), so it reaches neither
  roll nor the node. A roll apps that doesn't say `build_closed` gets nothing
  deployed under Roll only, trusted previews' included (a closed environment's build also loses
  sealed values such as a private registry's token).

Under `"roll"`, a preview's services resolve names through Docker's embedded DNS with
TEST-NET-1 (`192.0.2.1`, never routed) as its upstream. The network's own names (`roll-egress`,
the other services) resolve, and an outside name (`<secret>.attacker.example`) is forwarded
nowhere it could be read, whatever the Docker version. From version 26, Docker doesn't forward
from an internal network; before that, it did, from the host. The egress proxy checks a name
against `egress_hosts` before it resolves it.

The list holds what a connection names, not what it says inside the tunnel: a listed host on a
shared CDN (Cloudflare, CloudFront, Fastly) can front for any other site on that CDN (`CONNECT`
names the listed host, and the request inside asks the CDN for another), on Docker and on the
fleet alike, so a listed CDN-hosted name reaches what that CDN serves; list the narrowest host.

**Decision (2026-11-16): enforce it on the node, with a Docker internal network per preview.**
A preview whose project chooses `"roll"` gets its own network made with `--internal`, which has
no route out, on a /26 of previews' own range (`ROLL_PREVIEWS_NETWORKS`, by default
`10.253.0.0/16`: 1,024 previews' networks on a node; `roll_net::subnets`, shared with Postgres'
`10.251.0.0/16` and apps' `10.252.0.0/16`). Until 2026-12-02 each took one of Docker's default
pools, which every network on the host shares and which hold about 30, so a node ran out of
networks at about 30 such previews, for every product on it
(`runtime::tests::a_previews_network_takes_a_slash_26_of_its_range`). Its service containers join that network and
publish no port (every preview's do since 2026-12-16, whatever its egress: "A network of its
own" below). roll's proxy reaches each one at its address on that network, and a container
reaches roll's products at that network's gateway (`host.docker.internal` points there, not at
`docker0`). The screenshot run already joins the service's network, so the page's own code
can't reach out either; it finds the app's port on the container's `sh.roll.code.port` label,
since nothing is published (screenshots failed under `"roll"` until 2026-11-16: the live check
now takes one there).

Why this way, rather than the alternatives:

- **Per-container firewall rules:** no. roll mustn't touch the host's firewall.
- **The cloud fleet's security groups:** no. They exist only on AWS, they apply to a whole node
  rather than one preview, and a single-node install would get nothing.
- **An HTTP proxy in `HTTP_PROXY`:** advisory only, since code can ignore it. It comes later
  for allowed hosts, but only behind the internal network, so it's the only way out.

It's measured on ai-server: a container on such a network gets "network unreachable" for an
outside address, and the host reaches its server at its address. Containers there can't reach
the host either way (the host's firewall), so the products' reach is the same as on the default
bridge. On the fleet, where products listen on every interface, the network's gateway reaches
them. It's reversible: `"open"` is the default, and the setting only adds a network. A service
hosted on roll apps gets the same rule: the preview's environment there is made with
`egress: {mode: "roll", hosts}`, so it runs on a network of its own with no route out and its
listed hosts go through roll apps' egress proxy (docs/apps/README.md, "Egress"); what that proxy
refuses shows in the preview's activity too.
Changing it restarts the services (it's part of what they're deployed with). Live in
`scripts/preview-cost.sh`: the service reached 1.1.1.1 with `open`, then ran on
`roll-previews-net-<id>`, was still served through roll, and got "network unreachable".

**Allowed hosts:** with `"roll"`, `egress_hosts` lists the hosts outside roll its code may still
reach (`api.stripe.com`, `*.sentry.io` for its subdomains; at most 20, names only). The
preview's services then get `HTTPS_PROXY`/`HTTP_PROXY` pointing at its egress proxy: a small
container (`roll-previews-egress-<id>`, the screenshot image's Node running `egress.js`) on the
preview's network as `roll-egress` and on the proxies' own network, its way out
(`roll-previews-way-out`, "A network of its own" below; Docker's default network until
2026-12-16). It passes on HTTPS tunnels
and plain HTTP to a listed host on port 443 or 80 only, and refuses anything else with a 403.
A listed name is the tenant's choice and may point anywhere, so the proxy resolves it itself and
connects only to a public address, the one it checked (roll-net's `private_ip`: loopback,
private, link-local and the cloud's metadata address, CGNAT, IPv4 inside IPv6), never to the
host, roll's own network or the cloud's metadata; a name that resolves only to private addresses
is refused and said as such (the benchmarking range 198.18.0.0/15, the 6to4 relays and Teredo too;
an adversarial review, 2026-11-17). Clearing the list removes the proxy at the services' next
start, so nothing listens on the network with an old list; the activity names at most 50 refused
hosts per preview and counts the rest (before 2026-11-16 it was connected to: `169.254.169.254.nip.io`
listed would have reached the metadata service).
Each pass, what it refused is said in the preview's activity, each host once. Code that ignores
the variables still can't get out, because the network has no route. The proxy itself is on two
networks (the preview's and its way out), and a container starts with IP forwarding on,
so it's made with forwarding off (`--sysctl net.ipv4.ip_forward=0`, and
`net.ipv6.conf.all.forwarding=0` where the host has IPv6): a service's code has `NET_RAW` and
can address a packet to the proxy for anywhere, and the proxy routes none of them on to its way
out or the host. One made before this is made again at its preview's next start (what
it's made with is part of the label it's compared by). The image builds' proxy is made the same
way ("A repo's own Dockerfile"). A sidecar rather than a
listener on the host, because containers can't always reach the host (they can't on ai-server:
its firewall), while container to container always works. Changing the list restarts the
services, and the proxy goes with the preview's last service. Live: github.com reached through
it, example.com refused and said in the activity, and a listed `169.254.169.254.nip.io` refused
as a private address.

### A network of its own

**Security fix (2026-12-16).** Until then only a preview under `egress: "roll"` had a network
of its own. Every other preview's containers (its services, its builds, its seed, release and
teardown jobs, roll code's single-container previews) sat on Docker's default `bridge`, where
traffic between containers is on (`enable_icc: true`, Docker's default and ai-server's). A gap
review made two containers with previews' flags and each reached the other's unpublished port
at its bridge address. So one project's preview code could read another project's private
preview, on branched real data, around roll's gate: no link, no sign-in.

**Decision: every preview gets a bridge network of its own, and nothing of a preview is on the
default `bridge`.**

- **What it is.** `roll-previews-open-<id>` (a bridge with its route out) or
  `roll-previews-net-<id>` (`--internal`, as before, when the project limits egress), made with
  `com.docker.network.bridge.enable_icc=true` said on it: traffic between its own containers is
  what it's for. Docker forwards nothing from one bridge to another, so another preview's
  containers are unreachable at their addresses, and its names don't resolve. A preview of an
  open project has both kinds while a run on a copy of a service is shut in on the closed one.
- **Its services** talk to each other by name on it, as they did under `"roll"`. They publish
  no port (before, an open preview's port was published on `127.0.0.1`): roll's proxy reaches
  each at its address there, and `host.docker.internal` is the network's gateway. A host
  firewall that let containers reach roll's products by naming `docker0` doesn't cover these
  bridges: allow previews' range instead.
- **Enforced where a container is made** (`code-preview/src/docker.rs` `create`): a container
  of a preview's with no network of its own is refused ("never made on Docker's default
  network"), never put there. Only a check of roll CI's has none, and it joins the checks'
  network, where traffic between containers is off.
- **The subnet is a /26** of previews' range (`ROLL_PREVIEWS_NETWORKS`, `10.253.0.0/16`):
  61 addresses for a preview's services, their copies, its jobs and its proxy, and
  `roll_net::subnets`' one size, shared with Postgres and apps. The range holds 1,024, so a
  node holds about a thousand previews' networks (half that if every one has both kinds),
  less the image builders' and the proxies' own. A /28 would hold four times as many and not
  fit a preview with a dozen services; a node that needs more takes a wider range
  (`10.253.0.0/14` holds 4,096). A sleeping preview keeps its network.
- **It goes with the preview**: with its last service on the node, and when the preview moves
  to another node (whose runtime makes its own). What a previous process left is swept once at
  start: this home's networks, under those two prefixes only, never one a container is on and
  never one this process made. Nothing of another prefix (`roll-apps-…`, `buildx_…`, another
  home's) is touched.
- **The proxies' way out.** A closed preview's egress proxy and the image builds' proxy took
  their way out on Docker's default network, where any container on the host could have used
  a preview's proxy, and the keys it swaps in. They take it on `roll-previews-way-out` now: one
  bridge a host, traffic between its containers off, a /22 of previews' range where one is
  free. Each is still on two networks, so each is still made with IP forwarding off (above); a
  proxy made on the default network is made again at its preview's next start.
- **Hardened as a check is.** A preview's containers are made with
  `--security-opt no-new-privileges`, `--cap-drop ALL` and back only what an entrypoint
  running as root needs (`CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `SETUID`, `SETGID`,
  `KILL`) plus `NET_BIND_SERVICE` (nginx's port 80), and `--init`. So no raw sockets (`ping`
  doesn't work; nor does forging packets on its network), device nodes, `chroot`, file
  capabilities or audit, and a setuid binary (`sudo`) raises nothing. Two of a check's flags
  are left off, each because a normal web app would break:
  - **gVisor (`runsc`)**: it keeps a container's writes in the sandbox's own overlay, so a
    kept build (`docker commit`) would hold nothing `build` installed and the disk bound below
    would see none of it, and a server's system calls and network are several times slower in
    it.
  - **`--init` under an image's own entrypoint** (a repo's Dockerfile with no `run`): an
    image with a supervisor of its own (s6-overlay) only starts as process 1.
- **On Fargate** nothing changes: a task has no network it shares with another preview's.

Measured on ai-server (Docker 29.9, 2026-12-16), in
`code-preview/tests/docker.rs::a_previews_containers_reach_their_own_and_no_other_previews`:
two previews, three services. A service read its own preview's other service by name and at
its address; neither preview read the other's at its bridge address, either way, nor resolved
its name; each container was on its preview's network only, with nothing published. By hand: a
container on an open network reached 1.1.1.1 and resolved outside names; two on the way-out
network couldn't reach each other and each reached 1.1.1.1; the host reached all of them.
`runtime::tests::an_egress_proxy_takes_its_way_out_off_dockers_default_network` and the image
build's test check where each proxy is.

### A service's disk

A service's container was held to its memory, CPUs and processes, and nothing held what it
wrote to its own disk (a build is held: "A repo's own Dockerfile"), so one preview could fill
the node. Since 2026-12-16 a running service may write `ROLL_PREVIEWS_SERVICE_DISK_GB` to its
container's writable layer: 10 by default, 0 for no bound. The tree copied in counts, and what
`build` installed when its build isn't kept as an image; a cache volume doesn't.

Which of two ways holds it is the node's storage driver's:

- **A quota**, where the driver has one: `--storage-opt size=` on Docker's graph drivers
  `overlay2` (on xfs mounted with `pquota`), `btrfs` and `zfs`. A write past it fails in the
  container ("No space left on device"), and roll watches nothing. `overlay2` anywhere else
  refuses the option, so the first container made with it says which the node is: refused
  with it and made without, the node is watched from then on.
- **Watched**, everywhere else: on the runtime's tick (15 s, one pass at a time, apart from
  the idle reaper) each running service's own layer is measured
  (`docker container inspect --size`), and one past the bound is stopped and marked failed.
  Its preview's activity says why: "web failed: it wrote 11264 MiB to its container's own
  disk, more than a preview's service may (10240 MiB); roll stopped it". Its next visit starts
  it again with an empty layer. It isn't a hard bound: a service writes on between two passes.
  Docker's containerd image store (`overlayfs`: a new install's default from Docker 29, and
  ai-server's) is always watched, because it takes `--storage-opt size=` and holds nothing to
  it, so the option is never passed there.

A frozen service writes nothing and isn't measured. On Fargate a task's disk is its own, not a
node's.

Measured (2026-12-16): on ai-server's own Docker (29.9, containerd image store on ext4) a
container made with `size=16M` wrote 64 MiB. On a throwaway Docker 29.10 with `overlay2` on
ext4 the option was refused ("--storage-opt is supported only for overlay over xfs with
'pquota' mount option"), and with `overlay2` on xfs mounted with `pquota` the same write
stopped at 15.9 MiB. `code-preview/tests/docker.rs::a_services_own_disk_is_bounded` takes
whichever way the node has, and passed against all three: watched on ai-server's, watched after
the refusal on ext4, and held by the quota on xfs (its write failed in the container).
`roll-previews/tests/engine.rs::a_service_over_its_disks_bound_is_stopped_saying_why` covers
the stop.

### What a runtime can keep

A rule the runtime can't keep is refused, never ignored. Until 2026-12-16 two were ignored on
Fargate, roll.sh's runtime: `egress: "roll"` (and `egress_forks`' default, so every approved
fork) ran with the internet, because only Docker made the closed network and nothing said so;
and `visual_review: "required"` held a change for good, because no screenshot is taken there
and only an admin's bypass landed it (a gap review, 2026-12-16).

- **One answer.** An isolation says what it enforces (`code_preview::Isolation::can`, a
  `Can`): a closed network for a job, where roll's browser runs for a preview (beside a running
  job, in its network: screenshots and so a visual review, flows, an agent's `try`, notes'
  crops; or as a job of its own: "Checks on the fleet"), building a repo's Dockerfile, and what
  it keeps of a `build`. It has no default: a new isolation has to say.

  | | Docker | Fargate |
  |---|---|---|
  | closed network (`egress: "roll"`) | yes | when the stack says so ("Roll-only egress on the fleet") |
  | a browser for a preview | beside it, in its network | a task of its own, when the stack says so ("Checks on the fleet") |
  | a repo's own Dockerfile | yes | no |
  | a kept `build` | an image | its tree's files, when the stack says so |

- **Per project.** The engine asks its backend per project (`ports::Apps::can`). On roll's own
  runtime the answer is the isolation's. A project whose services run on roll apps has their
  network closed by roll apps itself, so only the commands roll's runtime runs for it (`seed`,
  `release`, `teardown`) and the browser depend on the isolation. A project's rules and its code
  change none of it, and an answer that can't be read is never a yes: nothing closed starts, and
  no rule that holds a change is let go of.
- **Saving** (`PUT …/settings`) is a 400 that names the rule and why, for `egress: "roll"` where
  no network can be closed (or where a `seed`, `release` or `teardown` would run on an open one)
  and for `visual_review: "required"` where no browser runs. Only for a rule the save sets or
  makes unkeepable: the form sends every rule back, and a project with one saved earlier can
  still change its other rules, turning its previews off included.
- **`egress_forks: "roll"` is the default and is not refused at save.** There's no rule that
  lets forks in or keeps them out to refuse it with (a fork's head runs once a writer approves
  it), and every project has the default, so refusing it would refuse every save. Where no
  network can be closed **an approved fork's preview doesn't start**, and the save answers a
  warning saying so. A fork's code never runs with the internet unless the project chose that:
  `egress_forks: "open"` is the choice, and it's the project's to make.
- **Starting.** A preview whose head may run under rules its runtime can't keep (saved before
  they were refused, or the fork default) doesn't start: nothing is branched or deployed, what
  ran of it is stopped, it's `failed` with the reason (`not started: egress: "roll" can't be
  kept here (…)`), its activity says so once, and it waits there until a push or its rules
  change. roll's runtime refuses the same thing itself, whoever asks (`Runtime::closed_network`:
  a service, a command, a session's replay, which is always closed), and so does Fargate for a
  job that asks for a network of its own.
- **Screenshots.** Where no browser runs no screenshot is asked for, and the activity says what
  that leaves out, once (`no screenshots: this server's runtime (fargate) runs no browser beside
  a preview, …`). Before, the head was recorded as tried and nothing was said.
- **Landing.** What roll code is told to hold (`Settings::required_rules_here`, the engine's
  `rules_held`) leaves a visual review out where no browser runs, and a review kept from where
  one ran is reported as not required. The project's other rules hold as before, and where a
  browser runs the rule holds every change from its first head: only what runs the code decides.
- **roll.sh's stack closes a task's network only when its operator says so**
  (`PreviewsClosedEgress`, "Roll-only egress on the fleet"). Until 2026-12-19 it couldn't: tasks
  ran in the isolated subnets, whose one route table sends `0.0.0.0/0` to the internet gateway,
  with a public IP as their only way anywhere.

`roll-previews/tests/engine.rs::closed_egress_is_refused_where_the_runtime_closes_no_network`,
`::a_required_visual_review_holds_nothing_where_no_browser_runs`.

### Roll-only egress on the fleet

On Docker a closed preview's containers sit on an internal network with no route out, and its
listed hosts go through an egress proxy of its own ("Egress"). A Fargate task shares no network
with anything, and until 2026-12-19 roll.sh's tasks had the internet through their public IP, so
`egress: "roll"` and approved forks' previews didn't start there at all ("What a runtime can
keep").

**Decision (2026-12-19): a closed task runs in a VPC of its own with no route out, and its one
way out is an egress proxy that every node serves, which tells whose task a connection is by
the address it comes from, read from ECS.**

- **The task.** A job on a closed network (`Job::network` closed: a service, a `seed`, a
  `release` or `teardown` of a preview under `egress: "roll"`, or a fork's under
  `egress_forks: "roll"`) is launched with no public IP, in the stack's closed subnets and its
  closed security group (`code_preview::fargate::ClosedEgress`). Their VPC (`ClosedVpc`,
  `10.81.0.0/16`) has no internet gateway and no NAT. Its route table has the fleet's subnets
  (through a peering) and S3's gateway endpoint, nothing else. ECR's (`ecr.api`, `ecr.dkr`)
  and CloudWatch Logs' interface endpoints are in its subnets.
- **Its security group** reaches the nodes' security group on the proxy's port (3128) and
  HTTPS, which only the endpoints answer and only S3's gateway endpoint routes out (a security
  group can't name S3's prefix list from CloudFormation, so the network ACL holds it there). It
  admits only nodes, on the preview port. The subnets' network ACL is the second wall, as the
  isolated subnets' is: from the fleet's subnets it admits only the preview port and the proxy's
  replies, to them only the proxy's port and replies, and nothing else of the fleet's VPC.
- **No endpoint is a way out.** Each endpoint's policy holds it to what a task needs of this
  account, and to requests signed with this account's keys (`aws:PrincipalAccount`): S3 to
  roll's bucket under `code/` (bundles, kept builds and caches, all through URLs a node signed);
  ECR to pulls from the mirror's repositories (`roll-*`) and the stack's own (`fetch`,
  `guard`); Logs to the runs' log group. Without the account condition an endpoint passes a
  request signed with anyone's keys, and the request reaches its owner's CloudTrail with what
  the code put in it (its user agent, its key's name), so an approved fork with keys of its own
  could carry data out through it. What's left: ECR's layer bucket
  (`prod-<region>-starport-layer-bucket`) takes no account condition, because ECR's presigned
  layer URLs are signed by AWS's own account. A request to it with foreign keys, and a request
  to a bucket of the attacker's that the policy refuses, may still show in the requester's own
  trail or in that bucket's access logs, carrying what the request said. Check it on the first
  deploy: from a closed task, a `GetObject` on a bucket of another account (its owner's keys,
  then none) must fail at the endpoint and leave nothing in that account's CloudTrail data
  events or server access logs.
- **Names.** A lookup carries data out as well as a connection does (`<secret>.attacker.example`
  read at the attacker's name server). The closed VPC's resolver has a Route 53 Resolver DNS
  Firewall that answers the endpoints' names and blocks everything else (`NXDOMAIN`). That's
  why the closed subnets are a VPC of their own: a DNS firewall is a whole VPC's, and the fleet's
  nodes resolve everything. The proxy resolves its listed hosts itself, on the node. The allow
  rule trusts where an allowed name leads (`TRUST_REDIRECTION_DOMAIN`): S3's names are CNAMEs to
  `s3-r-w.<region>.amazonaws.com` and the like, which the default (inspect every name in the
  chain) would block; the allowed names are AWS's own, so following them opens nothing.
- **Images.** A closed task reaches this account's registry only, so its image comes through
  ECR's pull-through cache (`code_preview::fargate::closed_image`): `node:22` is pulled as
  `<account>.dkr.ecr.<region>.amazonaws.com/roll-docker-hub/library/node:22`. The stack mirrors
  ECR Public, Quay and registry.k8s.io, and Docker Hub and ghcr.io once it's given a login for
  each (`PreviewsMirrorDockerHubSecret`, `PreviewsMirrorGitHubSecret`: ECR's pull-through cache
  needs one for both). An image of another registry fails the start, saying which registries
  are mirrored (a `Couldnt` about the table's `image`); so does one named in the mirror itself
  outside a pull-through rule's prefix (the stack's other repositories aren't a preview's to
  pull). Docker Hub is Docker Hub by any of its names (`docker.io`, `index.docker.io`,
  `registry-1.docker.io`). The stack's own images (`fetch`, `guard`) are in its registry
  already. A repository creation template per prefix keeps the mirror small: a cached image
  goes 30 days after it was cached (the next pull caches it again), untagged layers after a day.
  The mirror's logins are the stack's, and every closed preview pulls through them, so each is
  of an account made for this that can see no private image (an image only it reads would reach
  any preview that names it). An open task never pulls a private ECR image at all
  (`code_preview::fargate::open_image`): it pulls with roll's execution role, which reads the
  account's own repositories (the fleet's image, the mirror's copies), so an image there, or in
  another account's registry that let roll's in, is roll's to run, never a job's to name.
- **The proxy** (`roll-previews/src/runtime/fleet_egress.rs`) is `egress.js`'s rules in rolld:
  HTTPS tunnels and plain HTTP to a host the project lists in `egress_hosts`, on 443 or 80,
  connected to at a public address the node resolved (roll-net's `private_ip`); a key's bound
  host goes through the preview's interception ("Keys a preview never holds"), as on Docker;
  anything else is a 403, and what it refused is said in the preview's activity as Docker's
  proxy's is. Every node serves it (`ROLL_PREVIEWS_EGRESS`, `0.0.0.0:3128` in the stack, a
  listener the swap supervisor holds, so a swap doesn't drop it), and a task is told its own
  node's (`HTTPS_PROXY`, `HTTP_PROXY` and their lowercase forms, after the job's own env, so a
  value of the job's never wins).
  - **Whose list.** The proxy reads the connection's source address and asks the isolation
    whose closed task has it (`Isolation::closed_at`): on Fargate, a running task of the
    cluster with a network interface at that address and the tag `roll:egress=<preview>`, which
    rolld writes at `RunTask` (the task's role can do nothing, so it can't tag itself). A
    shut-in job's task (a run on a copy that acts: a replay's, a flows run's, `shut_in`) is
    tagged with a network of its own, `roll:egress=<preview>@shut-in`, and the proxy gives that
    no host and no key of its preview's, so a kept `POST` to a listed payment provider, replayed
    on a copy, goes nowhere (its refusals are its preview's activity's). On Docker such a job
    shares its preview's network, is told of no proxy, and leaves the preview's proxy running
    for its own services. In a VPC a
    task can't send from an address that isn't its own. A connection from any other address is
    closed before a byte is read. Nothing the connection sends picks the list. A task is told
    its own node's proxy, so the node looks first among the closed tasks it started: the one
    read RUNNING at that address within 10 s, all of them read again past that or for an
    address none of them has. An address of a task it stopped or removed is nobody's from then
    on, and one ECS doesn't say is RUNNING has no list: an address a stopped task let go of
    reaches another task only after that task has made its interface and pulled its image,
    longer than the 10 s. Only for an address none of its own has does it read the cluster's
    tasks and their tags (a task a previous process on the node started, before a swap). ECS is
    read under a 5 s timeout, by one connection at a time, and never in the way of an address
    already known.
  - **Bounds.** A request's head is 16 KiB and 10 s at most; a host's addresses are tried in
    turn (4 s each, four at most); a tunnel that carries nothing either way for 5 minutes is
    closed; and one address (one task) holds at most 256 of the node's 4,096 connections, past
    which its next one is closed at once, so one task can't take the proxy from the others.
  - **A node that can't serve it.** `ROLL_PREVIEWS_EGRESS` that can't be bound is an error in
    rolld's log, and the node's closed jobs don't start (their activity says why), rather than
    start with no way out.
  - **A node that goes.** A task is told its node's proxy, so a closed task whose node is
    replaced loses its way out. Nothing routes to it either: the preview's new owner serves it,
    starts it again at its next wake (each start stops the older tasks of its name, the gone
    node's included) with its own proxy, and the old task ends by its guard's deadline. A worker
    of it may run without its way out until then. `## Next`'s "A closed task's way out that
    outlives its node" lifts that.
  - **Why one proxy on the nodes rather than one per preview.** Docker's is per preview because
    a network is. On Fargate a proxy per preview would be a task of its own, started before the
    preview's (its address goes in the preview's env), so every wake waits for two task starts,
    and a security group can't tell one preview's task from another's, so each proxy would need
    a secret of its own to know its callers anyway. The interception has to be rolld's either
    way, because a key's real value never leaves it. Keyed by an address ECS vouches for, one
    proxy keeps each preview to its own list, with nothing to start and nothing to pay for while
    no preview runs. What it costs: a closed task reaches one port of a node, and only that
    port. The node closes a connection from any address that isn't a closed task's before it
    reads anything, and a request's head is bounded (16 KiB, 10 s).
- **What a closed preview on the fleet doesn't reach.** roll's own products: on the fleet they
  answer at the edge's public names, which a closed task can't reach, and the proxy doesn't
  pass them (it keeps Docker's list: `egress_hosts` only). An HTTPS product (storage's S3
  endpoint, search) is reachable once the project lists its host, as any outside host is;
  branches reached over another protocol (Postgres, Neon, Redis, streams' Kafka, NoSQL's CQL,
  queues) aren't. Such a preview doesn't start there, its error naming the branches
  (`Settings::unkept_products`, `Can::closed_products`), rather than start with its data out of
  reach; `## Next`'s "roll's products from a closed task on the fleet" lifts that. Its pages aren't screenshotted either: a browser task has
  the internet, so no browser key is made for it ("Checks on the fleet"), the activity says so
  once, and `visual_review: "required"` is refused at save for a project under `egress: "roll"`
  there and holds no change, as where no browser runs (`Settings::browser_for`). An approved
  fork's preview under `egress_forks: "roll"` of an open project isn't screenshotted either, but
  the project's own previews are, so its required review still holds the fork's change: the
  project's rule decides, never where the fork's code runs. Its activity says so, and how it's
  let go of (`egress_forks: "open"`, or an admin's bypass).
- **Off, nothing changes.** Without the stack's closed subnets (`ROLL_CODE_FARGATE_CLOSED_*`
  unset), `Can::closed_egress` stays false on Fargate and a job that asks for a closed network
  is refused, as before. Set halfway (subnets without a group, a mirror or a proxy), rolld
  doesn't start.
- **Turning it on for roll.sh** is the operator's stack update, and nothing here does it:
  1. deploy a node image built from a commit that has this (an older rolld ignores the closed
     settings and keeps refusing closed previews);
  2. optionally, put a Docker Hub login (`username`, `accessToken`) in a Secrets Manager secret
     named `ecr-pullthroughcache/docker-hub` and a ghcr.io one in
     `ecr-pullthroughcache/github`, so their images are mirrored;
  3. update the stack with `PreviewsClosedEgress=true` (and the secrets' ARNs in
     `PreviewsMirrorDockerHubSecret` and `PreviewsMirrorGitHubSecret`). It makes the closed
     VPC, its peering, endpoints, DNS firewall and pull-through rules, opens port 3128 on the
     nodes to the closed group only, and sets the nodes' settings. The pull-through rules'
     prefixes (`roll-ecr-public`, `roll-quay`, `roll-k8s`, `roll-docker-hub`, `roll-github`)
     are the account's in that region: an account with a rule of one of those prefixes already
     can't make the stack's;
  4. the interface endpoints cost about 70 USD a month (three endpoints in three zones).

  What isn't measured (no AWS account in the tests): a closed task's start, whose image comes
  through the pull-through cache (the first pull of an image fills the cache, later ones read
  it from ECR in the region), and the DNS firewall's word on the names Fargate's agent looks up
  while it starts a task. Check both on the first closed preview: `previews: …` lines in rolld's
  log and the task's stop reason say which. Also check, from a closed task, that `dig` answers
  S3's and ECR's names (`s3.<region>.amazonaws.com`, `<bucket>.s3.<region>.amazonaws.com`,
  `api.ecr.<region>.amazonaws.com`, `<account>.dkr.ecr.<region>.amazonaws.com`) through their
  CNAMEs, and `NXDOMAIN` for any other; and the endpoints' account condition (above, "No
  endpoint is a way out").

`code-preview/tests/fargate.rs::a_closed_previews_task_has_no_public_ip_and_reaches_out_only_through_the_fleets_proxy`,
`::without_the_stacks_closed_subnets_a_closed_network_is_refused`,
`::an_address_a_closed_task_let_go_of_never_keeps_its_list`,
`roll-previews/src/runtime/fleet_egress.rs::tests::the_fleets_proxy_keeps_the_list_of_the_closed_job_a_connection_comes_from`,
`::one_task_holds_only_so_many_of_the_proxys_connections`,
`::a_request_names_its_host_and_nothing_of_the_proxys_reaches_it`,
`::a_replays_copy_on_the_fleet_gets_no_host_and_no_key_of_its_previews`,
`roll-previews/src/runtime.rs::tests::a_copys_start_on_docker_leaves_its_previews_egress_proxy`,
`code-preview/tests/fargate.rs::an_open_job_never_pulls_a_private_ecr_image`,
`roll-previews/src/settings.rs::tests::a_browser_task_takes_no_page_of_code_held_to_roll`,
`roll-previews/tests/engine.rs::a_closed_preview_on_the_fleet_with_a_branch_it_cant_reach_doesnt_start`,
`::a_required_visual_review_holds_a_forks_change_whose_pages_cant_be_taken`.

### Checks on the fleet

On Docker roll's browser runs inside the service's own network. A Fargate task has no network
it shares with another task, and no task reaches another's private address, so until
2026-12-17 roll.sh took no screenshot at all ("What a runtime can keep"). Chromatic and Argos
run each push in a cloud of their own; here the browser is a task of roll's own beside the
preview's.

**Decision: on Fargate the browser is a task of its own that comes in the way a visitor does,
through roll's proxy on the preview's public host, with a key made for that one run.**

- **The task.** roll's browser image (`mcr.microsoft.com/playwright`, the one Docker runs) as
  `run` in the copy of the preview template a build's task uses (`run` not essential, `guard`
  reading the working directory), in the isolated subnets, on the task role that can do
  nothing, at 1 vCPU and 2 GiB (Fargate's least memory for one vCPU). It's
  `code_preview::Isolation::browse`, and `Can::browser` says which kind an isolation has
  (`Beside` on Docker, `Apart` here, `No`, or `Unknown` while it can't tell: "Both ends say
  so").
- **What goes in.** The driver (`shot.js`), axe-core, the pages, widths, modes, states and
  crops to take, the sign-in and the key travel in the task's presigned bundle, as a tree and
  an env do: files of its working directory and the env. Nothing of them is in `RunTask`,
  which shows in `DescribeTasks` and CloudTrail. What is in `RunTask` is the presigned GET
  that opens the bundle (`fetch`'s command), so the bundle doesn't outlive `fetch`: the node
  waits for `fetch` to exit, deletes the bundle, and only then waits for the run, as a
  preview's own task does. Whoever reads the URL afterwards finds nothing behind it (the node
  sees `fetch`'s exit within a poll, 2 s). The driver removes the sign-in and the key's file
  once read, and the command removes them again before anything is handed back.
- **What comes out.** The driver writes one folder (`/app/out`). The task's guard is
  `roll-fetch pack` on that folder only, obeying the task's own token: once `run` has ended
  the node sends it a presigned PUT for a key of the run's own under `code/runs/`, reads what
  was put there by the hostile tree's rules (regular files of that folder, no link followed),
  and deletes it. A run may hand back 64 MiB (twelve pictures and ten crops at their caps,
  and what the pages said and served) in 64 entries (the driver writes about thirty files),
  held by the guard's `--max-bytes` as a build's bundle is and again by the node: by the size
  the object's own GET says, before a byte is read, and by bytes and entries as it unpacks.
  More of either hands back nothing. The task is stopped when its results are read, at its
  run's time, or by its own guard's deadline if the node is gone.
- **The key** (`Store::browser_key`, `rpb_…`). Narrowest first:
  - **one preview**: a MAC over the preview's id, how often it was rebuilt and whether its
    code is the repo's own, with the store's signing key, as the service key is. Another
    preview's key opens nothing, nor does one from before a rebuild, nor one made while the
    preview was the repo's own once it's a fork's (or the other way round);
  - **one run**: a random nonce of the run's own is in the key and under its MAC, and only
    its hash is kept (`browser_runs`), until the run returns: finished, failed or given up,
    the key opens nothing from that moment, whatever time it had left;
  - **reads only**: it opens a `GET` or a `HEAD` and nothing else, unless the run signs in
    first (`checks.login`, a trusted preview's only: a sign-in is a write), and then it says
    so in what's signed;
  - **minutes**: good for the task's start (5 minutes) and the run's own time (90 s and what
    its pages add), 30 minutes at most. That's as long as the task's process may go on;
    reading its results back needs no key;
  - **never code held to roll's products**: none is made for a preview whose code may reach
    only roll (`egress: "roll"`, or a fork's under `egress_forks: "roll"`, the default),
    because a browser task has the internet and would run that code's pages with it. Such a
    preview runs on the fleet only on its closed network ("Roll-only egress on the fleet"),
    and its pages aren't taken; this holds whoever asks. Read again at every
    request, so a project that closes its egress ends its runs' keys.
- **At the gate** it's a cookie of each of the preview's services' hosts alone
  (`roll_browser_<id>`, `HttpOnly`, so no page's script reads it; `__Host-` on HTTPS), and
  only of hosts that come back to this gate as this preview (`Runtime::own_origins`): never a
  host something else serves. The proxy takes it off every request, whatever the preview's
  access, so the app never sees it. A request it lets in is checked as a visitor's cookie's
  is (`Origin`, Fetch Metadata): another site's page loaded in the same browser, another
  preview's included, makes none of this preview's requests with it. It signs nobody in: no
  toolbar, no session, no recording. (The `__Host-` and `Secure` form is what the runtime
  writes over HTTPS and what `shot.js` sets; real Chromium was run against plain HTTP only,
  so that form is unverified in a browser until the first run on roll.sh.) A public preview needs no key and is given one all the
  same (its access can change while a run is on). Its requests are lines of the preview's
  request log, as a visitor's are, and its service is kept awake while the run goes.
- **Not roll apps' services.** A project whose services run on roll apps gets its browser
  only where one joins an instance's network: roll apps' hosts aren't behind this proxy, so
  there the answer stays "no browser" (rolld's `Services::can`).
- **What a run takes.** Chromium's run: the first page with its speed, accessibility (axe),
  links, words and phone width, the project's other pages, widths, modes and states, its
  OpenAPI document and endpoints, and the notes' crops. A page whose own code writes while it
  loads (a `POST` from its script, a state's step that submits a form) gets the gate's answer
  for that request and says so among its failed requests, unless the run signs in.
- **What it doesn't yet** (a new item in `## Next`). The engine asks for none of these here
  and the preview's activity says which the project wanted, once. What isn't taken holds no
  change: a flow that wasn't replayed is no failed flow, and the review is of the pages taken:
  - **flows**: a flow replays on a copy of the service and its data that's shut in on a
    network with no route out, on a host no visitor reaches. Fargate's closed network ("Roll-only
    egress on the fleet") holds a task, not a copy's host, and the proxy has no way in to a copy;
  - **`try`**: an agent's run answers within a minute, and a task's start alone (Fargate
    pulls the image for every task) is longer than that. `POST …/try` is a 409 saying so;
  - **the other browsers and Storybook's stories**: Firefox and WebKit run from an image
    Docker builds on the node, and stories run in containers of their own side by side.
- **Both ends say so.** A browser runs only when this node (`ROLL_CODE_FARGATE_BROWSER=1`) and
  the preview template (the Docker label `sh.roll.fetch.browser = "1"` on its `fetch`
  container) both say it can. rolld sees neither a template's `fetch` image nor what its
  tasks can pull from a node, so the stack says so beside the image, as it does for kept
  builds. With either missing, `Can::browser` is `No` and everything above "Checks on the
  fleet" holds as it did: no screenshot asked for, said once, `visual_review: "required"`
  refused at save and holding nothing.
  - **Not read yet is no answer.** A node told to run a browser that hasn't read the template
    (a start while ECS doesn't answer; the nodes of the rolling update that first sets
    `PreviewsBrowser=true`) doesn't know whether one runs. It says `Unknown`, and roll's
    runtime answers that as an error, never as "no" (a gap review, 2026-12-17: it said "no",
    so a `required` visual review was let go of and heads were recorded as tried, until
    something read the template). While it's unknown every rule holds
    (`Engine::rules_held`), no screenshot is asked for, nothing is recorded as tried and
    nothing says "no screenshots"; the preview's run is asked again after each pass.
  - **Read until it's read**, with a wait that doubles from the poll's 2 s to a minute, by a
    task of the node's own (nothing else reads the template where no preview starts), and
    then again every 10 minutes, so a label the stack adds after a node read the template is
    seen there too.
- **Slots.** Beside a preview a run uses this node's CPUs, so Docker's runs take per-core
  slots (`ROLL_PREVIEWS_SCREENSHOT_SLOTS`). A browser task costs the node only a wait of
  minutes, so the fleet's runs take none of those: they have a pool of their own
  (`ROLL_PREVIEWS_BROWSER_TASKS`, 4 by default, 1 to 32), and a project has one run in
  flight at a time, waited for before the pool. A project whose page hangs holds one place,
  never the pool, and no other project's required review waits behind it.
- **Cost.** The task's time from its launch to its end, at the memory it ran at, is added to
  the preview's runs in the unit Docker's browser time is (GiB-hours at the container rate):
  a run of 3 minutes at 2 GiB counts as 6 GiB-minutes. Fargate bills the vCPU too; the rate
  is one number for both runtimes today.
- **Turning it on for roll.sh** is the operator's stack update, and nothing here does it:
  1. deploy a node image built from a commit that has this (`ROLL_CODE_FARGATE_BROWSER` is
     read by rolld; an older rolld ignores it);
  2. update the stack with `PreviewsBrowser=true` and an `ImageTag` whose `fetch` image has
     `roll-fetch pack` (any since kept builds). The parameter sets the template's label and
     the nodes' setting together; it's `false` by default, so a stack update without it
     changes nothing;
  3. nothing in IAM or the network changes: the node already registers copies of the preview
     template and signs URLs under `code/runs/`, and a task already has a public IP to pull
     images and reach roll's proxy at the edge.
  Checked against the image itself (2026-12-17, the tag's `linux/arm64` manifest, which the
  fleet's templates run): its Chromium shell is at
  `/ms-playwright/chromium_headless_shell-1248/chrome-headless-shell-linux-arm64/chrome-headless-shell`,
  where amd64's is under `…-linux64`. The screenshot command named `-linux64` only, so on
  the fleet the driver would have found no browser; it matches both now
  (`runtime::SCREENSHOT_COMMAND`).

  What isn't measured (no AWS account in the tests): how long a task takes to start with
  the Playwright image (about 1 GB compressed, arm64) pulled for every run, and so what a
  push costs. Measure it on the first runs (`previews: screenshot run in a browser task` in
  rolld's log has `task_ms`); if the pull dominates, mirror the image to the stack's ECR
  (`ROLL_PREVIEWS_SCREENSHOT_IMAGE` doesn't exist yet: the image is `runtime::SCREENSHOT_IMAGE`).

`code-preview/tests/fargate.rs::a_previews_browser_is_a_task_whose_job_and_results_never_ride_in_run_task`,
`::no_browser_runs_on_fargate_unless_the_node_and_the_template_both_say_so`,
`::a_template_not_read_yet_is_no_answer_about_a_browser_and_is_read_again`,
`roll-previews/tests/engine.rs::a_browser_task_takes_a_fleet_previews_screenshots_and_its_visual_review_runs`,
`::a_required_visual_review_holds_while_a_node_hasnt_read_whether_a_browser_runs`.

### Your own tests on the preview

A repo's own end-to-end tests run on its change's preview as a `roll.toml` check, started by
roll once the preview is up, with no CI workflow to write and no bypass secret to keep in CI
(Okteto runs `okteto test` against the preview on each commit and reports on the pull request):

```toml
[checks.e2e]
image = "mcr.microsoft.com/playwright:v1.49.0-jammy"
run = "npm ci && npx playwright test"
timeout = 900
preview = true          # on the change's preview, once it's ready at this head
```

- **Declaring it.** `preview = true` on a check, as `fresh = true` is (`needs` already names the
  checks a check runs after). Its other keys are any check's: `image`, `run`, `timeout`, `cpus`,
  `memory`, `env`, `secrets`, `paths`, `needs`.
- **When it runs.** At every head of the change, once the change's preview is ready at that same
  head: `ready` or `sleeping` (its first request wakes it) at the head the check is for, as the
  change's own record says it (`PreviewEnvironment.state` and `head`, which roll previews
  reports and roll code's rules read too). Until then nothing of it starts: no room is taken on
  the node, no secret is read and no key is made (`CheckRunner::await_preview`). A preview still
  at the head before doesn't count. While it waits the check shows as running.
- **What it gets**, besides any check's variables (`ROLL_CHANGE`, `ROLL_CHANGESET`):
  - `ROLL_PREVIEW_URL`: the preview's first service's address, the plain URL (never the link
    with the access token).
  - `ROLL_PREVIEW_URL_<NAME>` for each web service (`web` → `ROLL_PREVIEW_URL_WEB`, `admin-api` →
    `ROLL_PREVIEW_URL_ADMIN_API`). A worker has no address.
  - `ROLL_PREVIEW_BYPASS`: a key for this run, to send as the project's bypass secret is, in
    `x-roll-preview-bypass`. Tests written for the bypass secret ("Safety", Automation) run
    unchanged. Send it only to the preview's own origin (`page.route` on the base URL, never
    `extraHTTPHeaders`, which a page can send anywhere).
- **The key** (`Store::check_key`) is made as a browser run's is ("Checks on the fleet"),
  with its own scope (`rpb_c<until>_<nonce>_<mac>`):
  - one preview: its MAC names the preview, and another preview refuses it;
  - the check's `timeout` plus the ten minutes preparing its container may take and a minute
    (`PREVIEW_KEY_MARGIN`), never more than 72 minutes (`CHECK_KEY_MS`);
  - ended with the run, however it ends (it passed, failed, timed out, was cancelled or given
    up): only its nonce's hash is kept, and it's deleted then (`Store::end_browser_key`);
  - worthless after a rebuild, and once the preview runs code from outside the repo;
  - a header's only: as a cookie it opens nothing, and a browser run's key opens nothing as a
    header. The service never sees the header;
  - made last, for a run about to start, and put in the job's environment by name (Engine API
    `Env` values, never a command line). It's masked in the check's summary and log as a
    secret's value is, and is in no record.
  It opens what the bypass secret opens at previews' own gate: the preview's pages and API,
  reads and writes, and the team's snapshots (`POST /__roll/snapshot`). A public preview needs
  no key and takes the same requests.
- **Trust.** Only the repo's own code gets the key.
  - A fork's change runs no check until a writer approves that head (`approve-run`), as any
    fork's check. Approved, its check waits for the fork's preview and runs with
    `ROLL_PREVIEW_URL` alone: against a public preview that's enough, and a private one answers
    its requests 401. Its summary says `on its preview without a key`.
  - Two places refuse, each on its own: the runner asks for no key for a tree that isn't the
    repo's own (`Tree::trusted`), and roll previews makes none for a preview whose code is from
    outside (`trusted: false`), whatever it's asked.
- **Data.** The check uses the preview itself, not a copy: what its tests write (an order
  placed, a user signed up) is in the preview the reviewers open, as if a person had used it.
  Flows run on a copy because they replay recorded writes against a known state; that copy is
  shut in with roll's own browser and has no address a check could reach, so it isn't used
  here. A test that needs a clean state resets what it wrote, or the preview is reset
  (`roll preview reset`).
- **How it reports.** As any check: its status on the change, its log and summary, its run
  record and cost, and `required_checks` or the queue's rules decide whether it holds the
  change. Its summary ends `on its preview (ready after 41.2s)`.
  - **The preview failed** at this head: the check fails at once
    (`not run: its preview failed at this head`). The reason is on the change, for people who can
    write to the repo. Run it again once the preview is up.
  - **No preview came up within the check's `timeout`**: it fails, saying what it waited for
    (the preview is `creating`, waits for approval, or the change has none).
  - **No preview is coming**: the project's own filters leave the change out (`skip_authors`,
    `paths`, `ignore_paths`), or the preview has no service at this head. It fails at once,
    saying which; `[preview]` in the change's title asks for one, and `paths` on the check
    skips it for changes it doesn't concern.
  - **A new head cancels it**, waiting or running: the job's container is removed, its key
    ends, and the run is `cancelled` (charged for the time its job had, as a run a person
    stops). The new head's check waits for the preview at the new head.
- **What roll CI decides for it** (`Code::decide`, [ci-decisions.md](code/ci-decisions.md)):
  - only a change has a preview, so the merge queue's run of a batch, the post-merge run of
    the default branch and a probe settle it as `skipped`, saying so. Don't name it in
    `[queue] checks`: the queue wouldn't test it;
  - `paths` skips it as any check;
  - no pass stands for it and none of its own is kept (`reuse`, the tested-tree rule): the
    preview's data is an input no key names;
  - it's never deferred to a later stage (`select = "auto"`), which wouldn't run it.
- **Where it runs.** On roll's own runner, where other checks run: a container of its own on
  Docker, a task on Fargate. It reaches the preview from outside, through its public URL and
  roll's gate, as CI does.

Not yet:

- **An owner's own runner** (`roll ci runner up`) isn't sent a check on a preview: its key is
  made for a job roll starts itself. It runs on roll's own runner whatever the repo's runners
  are. Sending it takes making the key when the runner's attempt starts, sealed as a secrets
  environment's values are.
- **A roll apps service of the preview** (a `pv-` environment) is gated by roll apps' proxy,
  which takes the project's bypass secret and CI's OIDC token only: the check gets its address
  and the run's key doesn't open it.
- **A waiting check takes no line in its log**: its summary says how long it waited once it ran.

`code-preview/tests/service.rs::a_check_on_the_preview_waits_for_it_and_gets_its_url_and_key`,
`::a_forks_check_on_the_preview_gets_no_key`,
`roll-previews/src/runtime.rs::a_private_previews_services_reach_each_other`.

### Keys a preview never holds

A fork's preview runs code nobody in the project wrote, so roll secrets never gives it a
sensitive value. With roll secrets' host bindings (#520) it can still call an outside API with a
key: its environment gets an `rlph_` placeholder where the key would be, and only roll's egress
proxy swaps it for the value, only in a request to a host the key is bound to (Infisical's Agent
Vault, Akeyless's SecretlessAI). Neither Vercel's, Netlify's nor Render's fork previews can do
this: they get no secrets, or all of them.

- `egress_hosts` decides first. A key's bound hosts never open egress by themselves: a fork's
  preview reaches a bound host only when the project lists it too (agreed with roll secrets), and
  its activity names a key bound to a host its egress doesn't allow ("keys bound to hosts its
  egress doesn't allow (add them to egress_hosts, or calls there fail): STRIPE_KEY →
  api.stripe.com", once until it changes), so a call that fails says why.
- What it holds is on its record (`intercepted`: each key with the hosts it's bound to, and how
  many requests through its egress proxy had a key swapped in or were refused; never a value or
  a placeholder) and the sheet ("Keys it never holds: STRIPE_KEY → api.stripe.com · 12 swapped
  in, 1 refused"). Its services on roll apps are counted by roll apps' proxies (their `pv-`
  environments' `intercepted`, apps' #612: since each proxy came up, not kept across its
  restarts), which previews reads with the egress refusals and adds as `on_apps` (requests,
  swapped, the latest refusals' reasons, masked as its logs are): "on roll apps, 3 swapped in".
- For a host the preview's interception CA (#517) covers, `egress.js` hands the client's
  connection to rolld over a unix socket in the preview's own directory, mounted into the egress
  container (containers can't reach the host's TCP ports on ai-server, and no port is opened).
  Every other allowed host is tunnelled untouched, as now.
- rolld serves it with `roll_previews::intercept::serve`: it checks the CA is live (on every
  connection), terminates TLS with a certificate for exactly that host, runs each HTTP/1.1
  request's headers and query through roll secrets' filter (`proxy::filter` →
  `Secrets::substitute`, which checks the placeholder, the host, the place and its maker again),
  answers 403 to a request it refuses (nothing of it is sent), and re-dials the host over TLS
  verified against the system's roots, never the interception CA. The `Host` header is the host
  connected to, whatever the request said. No upgrades (WebSockets) through a bound host.
- The CA's certificate is trusted by the preview's services without touching their image's own
  store (not `update-ca-certificates`: a service runs as whatever user its image says): a copy of
  the system's bundle plus it, named by `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE` and
  `CURL_CA_BUNDLE`, and `NODE_EXTRA_CA_CERTS` naming the CA alone; its key stays in
  rolld's memory. Tearing the preview down ends its consumer (`end_consumer`): its placeholders and
  CAs stop at once.
- The preview resolves as the rule's writer (`Ask { maker }`, from `env_refs`), so a placeholder
  works only while that person still may reveal the key.
- Services on roll apps: roll apps resolves the `pv-` environment's secrets itself, and its
  closed environments swap placeholders with the same step (`roll-intercept`, consumer
  `apps:<project>/pv-…`, apps' #603). Previews names the maker there too: the environment's PUT
  carries `closed_by` (the rules' writer, or `null` for none, when keys bound to hosts are
  withheld), which only the operator may send, so a fork's preview on roll apps uses a key only
  while the person who wrote the rules may reveal it, not whoever owns the project. A roll apps
  without the field refuses it as unknown and the environment is made without it (its maker is
  who set the egress, as before). A change of writer deploys it again.
- A host that echoes a key back (an echo service, a debug endpoint) never hands it to the
  preview: a request a key was swapped into goes with `Accept-Encoding: identity`, and its response
  goes through roll secrets' scrub (`proxy::Scrub`, the values in any form it looks for, never
  leaving roll secrets) before it reaches the preview. In a header: a 502. In the body: the
  connection is cut before those bytes. An encoded body (which can't be checked): a 502. An echo
  ends the placeholder (`Secrets::echoed`: an alert audited, the environment's notice queued) and
  says so in the activity ("echo.localhost echoed STRIPE_KEY back in its response: stopped, and its
  placeholder ended"). After that the placeholder is refused (a 403) while the CA stands; ending
  it shrinks the key's bound hosts, which ends the CA (roll secrets' #705), and with no other live
  placeholder there's nothing left to intercept, so connections are then cut. Either way it never
  reaches the key. `roll-intercept`'s port: `Interception::filter` answers a `Filtered` with a
  `ResponseScrub`, so roll apps' closed environments get the same. Swapped requests and refusals
  are counted in the preview's activity, never their values or placeholders.

The intercepting step is its own crate, `crates/roll-intercept` (product-neutral: roll apps'
closed environments use it too), with roll secrets as its `Interception` in rolld's
`src/intercept.rs` (`CaInterception`). Built so far: `intercept::Interceptor` (one per preview or
closed network, holding the bounds below; previews' `listen` and roll apps' proxies both go through
it) and its port (`intercept::Interception`), tested with a fake CA,
a fake filter and a TLS host of its own
(`intercept::tests::a_placeholder_becomes_its_key_only_on_the_way_to_its_host`: swapped only on the
way out, a refused placeholder never reaches the host, an uncovered host or an ended CA is never
terminated, an upstream the real roots don't vouch for gets nothing); `egress.js`'s handoff
(`INTERCEPT`: a CONNECT to a covered host, once allowed, goes to `/roll/intercept.sock` as
`host:port` then the client's bytes; plain HTTP to one is refused, a key goes over TLS only;
unset, nothing changes) and rolld's side of the socket (`intercept::listen`, `read_handoff`,
bounded and refusing anything but a name and a port; `public_dial`, public addresses only).
The runtime serves it too (`ports::Intercepts`, set by rolld once it can answer; unset, and with
no `intercept_dir`, nothing changes): a preview with an interception gets
`<intercept_dir>/<preview>/` (0700, its CA's `ca.pem` and `intercept.sock`), the listener on it,
and its egress container running as the directory's owner with it mounted at `/roll` and
`INTERCEPT` set; each connection's swaps and refusals go in the activity ("egress to
api.stripe.com: 3 request(s), 3 key(s) swapped in"), never a value. A dead listener's socket is
made again in place (a running container keeps its mount); a change of hosts makes the egress
container again; dropping the proxy ends the listener and the directory. The test's first
connection goes through a real socket. A service of an intercepted preview trusts its CA: the
CA's PEM comes as `ROLL_INTERCEPT_CA`, and before its command runs it's written to a file and
added to a copy of the system's bundle (Debian's, Red Hat's or Alpine's path, whichever is
there), which `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE` and `CURL_CA_BUNDLE` name, with
`NODE_EXTRA_CA_CERTS` naming the CA alone: every other host verifies as before (checked in
Alpine and Debian images). A runtime with a trust store of its own (Java's keystore) doesn't read
these. After an independent review: each preview's interception is bounded (16 connections at
once, a 10 s handshake, 10 s for the host's connection and TLS, 30 s for a request's headers,
one leaf per binding made once for the CA's life (a wildcard binding's names `*.base`, so names
made up under it make nothing new; at most 256 kept), `live` still asked every connection, the system's
roots read once a process), a connection the host closed is made again (verified
as the first), the socket is made under the preview's egress turn (two starts make one), only
the socket's own directory is mounted, read-only (the CA's file stays out), and the activity
names only connections that swapped or refused something; hop-by-hop headers stay with their hop both ways (the host closing its connection doesn't close the client's). HTTP/1.1 only: a client offering
nothing but h2 can't connect. Next: rolld's adapter once roll secrets' batch 6 lands, then the
live check.

Wired to roll secrets (batch 6: #520 placeholders, #517 the CA): a preview whose egress goes
through its proxy ("Roll only", a fork's default) resolves with placeholders for its consumer
(`preview:pv-…`), made by whoever last saved the project's preview rules (recorded with them; the
operator is no one, so rules it saved make none). When that person may no longer reveal there,
it resolves as without placeholders and says "placeholders off: …; a writer saving the rules
again turns them back on" in its activity, never with anyone else's rights. rolld's
`SecretsIntercepts` asks `intercept_ca` for the consumer (reused while `intercept_ca_live` says
so and it's more than 3 h from its end: a new CA restarts the preview's services, and roll secrets
says a CA is no longer live once its consumer's bound hosts gain one it doesn't name; none while
the preview holds no placeholder), `intercept_ca_stands` on every connection (a stale CA keeps
serving the hosts it names until it's swapped), and roll secrets' `proxy::filter` for each request; the
preview's teardown calls `end_consumer`, ending its placeholders and CAs at once. Each preview's
socket lives under `<home>/previews/intercept`. `a_roll_only_preview_takes_placeholders_made_by_who_saved_its_rules`.
Only roll secrets' `maker_unreachable` refusal falls back without placeholders; any other 403 is
what it says. A CA that ended (a key's bound hosts shrank: a revoked placeholder, a cleared
binding, a cut-off) refuses the connection with "a key's bound hosts changed; restarting with a
new interception certificate" and kicks a converge, which mints the new CA and restarts the
preview's services (the CA's id is in their deploy fingerprint), since they trust its certificate.
Live: `scripts/preview-intercept.sh` (rolld with `ROLL_PREVIEWS_INTERCEPT_ALLOW_PRIVATE`
trusting a CA of its own, a TLS echo host `echo.localhost`): a key bound to it, a token saving the
rules (the maker), a "Roll only" preview. Its service holds `rlph_…`, never the key; a request
through the preview's socket, as its egress proxy hands one over, reaches the host with the key
swapped in; a placeholder that isn't live is refused (403); the activity says a key was swapped
in and never shows it. (The egress proxy only lets ports 443 and 80 through, and 443 isn't the
script's on a shared machine, so it goes to the socket directly: what `egress.js` would send.)
Until roll secrets' #582 gives the maker refusal its own code, a maker who can't reveal there
fails the start with the reason rather than falling back.

### Credentials at rest

What previews keeps that's a credential is sealed with the deployment key (`ROLL_SECRET_KEY`,
AES-256-GCM, as roll's reviewer keys are), each bound to its row: a preview's own variables (to
the preview), the rules' pasted `env`/`env_for` values (to the project, scope and name; a
`roll://` reference isn't a secret and stays as it is), a replay's sign-in's body
(`replay_login.body`, whole, to the project: a value in it may be a pasted password; roll secrets'
forty-ninth review found it in the clear), the app's sign-in's steps where one types a value of
its own (`checks.login.steps`, whole, to the project: a typed text that isn't a `$NAME` may be a
pasted password; the sixteenth product review found it in the clear, and answered to every
reader), the screenshot links' signing key, and
what a branch's product handed out once (`kept`: a stream's SASL secret, a queue user's password,
a bucket key's secret, a search branch's keys; to the preview, the resource and the earlier push
or restore point it's a copy for; roll search's review of #1054 found it in the clear). They
open inside the store as they're read. With no key, a pasted value is refused (400, naming
`ROLL_SECRET_KEY`), never written in the clear (a sign-in's body of nothing but `$NAME`s and
references, and steps that type nothing but `$NAME`s, hold no value and are kept); the signing key is then this process's own, kept
in memory only (its links stop at a restart: local development); a branch's `kept` is written as
it is, since its services need it (local development too). A database from before is sealed
the moment the key comes (`Store::set_sealer`), in one write with SQLite's `secure_delete` on and
the WAL checkpointed and truncated after it, so nothing of the old values stays readable in the
file, its free pages or its `-wal` (`credentials_are_sealed_at_rest_and_nothing_stays_in_the_file`,
on an upgraded database). On Postgres (a fleet's control database) the rewrite is an ordinary
write: the old row versions stay as dead tuples until autovacuum reuses their pages (`VACUUM FULL`
on `settings`, `previews`, `keys`, `resources`, `pinned_data` and `restore_points` removes them at
once). Either way, backups and WAL archives
taken before the key came still hold the clear values: rotate or expire them. Roll secrets'
thirty-fourth review found them in the clear.

**Key rotation** (docs/secrets.md, "Key rotation"). With `ROLL_SECRET_KEY_PREVIOUS` set, what the
previous key sealed still opens, and previews' leader (the singleton `previews`) seals it again
with the new key, a few pages a minute (250 rows, and at most 8 MiB of sealed values past a page's
first row: a recording is up to 2 MiB, so one write stays small), one run of them at a time (a slow
minute's never overlaps the next), each value replaced only while it's still the one
read (`roll_keyring::reseal`, `Column::bytes`, `crates/roll-previews/src/store/reseal.rs`): the rules (each pasted
value, `replay_login`'s body, `checks.login`'s and `checks.logins`' steps; a project's rules count
once), a preview's own variables, the screenshot links' key, branches' `kept` (live, earlier
pushes' and restore points'), the writes a replay sends, notes' recordings and drafts, kept
sessions and their summaries, replays' pictures and fonts and their digests' key, and flows' typed
values. A node with `ROLL_SECRET_KEY_NEXT` still set reseals nothing. `GET /v1/previews/health`
(the operator's) says how far: `reseal: {key, resealed: "all" | n, unopened, finished_at}`, `key`
the current key's id (a hash, never the key), `all` once a pass under it finished that resealed
nothing and opened every value (a pass that moved anything is confirmed by another; this pass's progress: whether the previous key can go is docs/secrets.md's "Key
rotation"), `unopened` how many no key here opens.

## Safety

- **Secret values in what a preview serves** (Netlify's secrets scan). A preview's pages are
  read by whoever opens it (a public one by anyone), and its code can put what it was given in
  them: a server-rendered page, a bundle built with a server variable, an API answer. The first
  page's screenshot run keeps what its pages served (documents, the origin's own scripts, fetch
  and XHR answers, each path once and never its query; 40 bodies, 2 MiB each, 8 MiB in all), as
  do its flows' runs in Chromium and in each other engine ("In Firefox and WebKit too"), and
  hands it to roll, which looks in it for the preview's secret values: roll secrets' values (a
  `plain` one's URL password only), its branches' credentials, and its own variables named like
  a credential. A value meant for the browser (`NEXT_PUBLIC_`, `VITE_`, `PUBLIC_`, `REACT_APP_`,
  `NUXT_PUBLIC_`, `EXPO_PUBLIC_`, `GATSBY_`, `VUE_APP_`, `STORYBOOK_`) isn't one, nor a user name
  (`PGUSER`, `SMTP_USERNAME`), nor one under 8 characters. The run is never given the values (the page's code shares its container), and
  what was served is dropped once looked in. Each one found is named by the name the preview gets
  it as, with where (`served_secrets: [{key, path}]`, for the run's head): on the record, first
  on the sheet's verdict strip ("1 secret value in what it serves") and in a box under it, in
  `roll preview show`, in the activity when it changes, and in the pull request comment
  ("**Secret values in what it serves:** `STRIPE_KEY` in `/assets/app.js`") and on the change's
  page, never the value. On a public repository the comment, and the change for who can't write
  there, only say how many ("It serves 1 secret value. See which in roll")
  (checked in the screenshot image: a page's document, its script and its fetch answer kept by
  path, the query left out; live: `scripts/preview-cost.sh`'s service serves its environment at
  `/env.txt`, and the record names `DATABASE_URL` there without the password).
- **roll's headers stop at the proxy, both ways.** A preview's service gets no `x-roll-*`
  header but the reviewer's flags (`x-roll-flags`, which the proxy sets): not the project's bypass
  secret, CI's token or the preview's key, nor what a visitor sent by roll's names, nor a cluster
  hop's signature. A visit that reached a node that doesn't hold the preview is forwarded to its
  holder signed (`x-roll-code-*`), and that signature, good for a minute with the request's method
  and path, would let the preview's code (a fork's too) or any visitor of a public preview replay
  it to the API host's `/internal` routes. roll-cluster takes the hop's headers off once it has
  verified them (`accept_forwarded`; what they carry stays on the request as `Forwarded`), and the
  proxy takes every `x-roll-*` off the request too. Nor does the service's answer speak for roll:
  its `x-roll-*` headers are dropped before roll reads it, so an app's
  `x-roll-code-unavailable` doesn't have the forwarding node send a write again. The same holds
  for a swapped service's laptop and roll apps' `pv-…` environments
  (`an_app_behind_another_node_gets_no_cluster_signature_and_cant_answer_as_a_node`).
- **Forks.** A change with `trusted: false` (a PR from a fork) gets a preview only for a head a
  writer approved (`approve-run`, roll code's rule). A new push un-approves it. Its services
  stop, and it waits as `awaiting_approval` with its data branches kept. This also fixes roll
  code's own previews: the container started for a visit now refuses an unapproved head.
  - **Approved from the host** (GitHub Actions' "Approve and run", Vercel's Authorize). On
    GitHub a waiting head gets `roll/approve`, a check run with an **Approve and run** button. A
    click approves exactly that check run's head, through `approve-run`, recorded in the audit
    log as the person who clicked (`github:<login>`, `via: "github check run"`). It counts only
    when GitHub's permission API says they can push (admin, maintain or write), as `roll/visual`'s
    Accept does. A click from anyone else approves nothing and the check run says why; a click on
    an older push's check run approves nothing and says the pull request moved on: approval is
    per head. Once approved, the check run says so, and the next push waits again.
  - `@roll preview approve` in the merge request's conversation (or a thread on its lines) does
    the same for the change's current head, on every host, through the same path as the other
    `@roll` commands, and is answered there. It counts only from someone the host vouches can
    push (hosts.md, "Who counts as inside"); on GitHub that's also an `author_association` of
    `OWNER`, `MEMBER` or `COLLABORATOR`. Azure DevOps can't say who can push (its permissions
    are evaluated only for the caller), so there nobody's command counts: approve in roll.
    `approve-run` itself answers 409 when the change moved to another head since it was read.
- **Structure-only means structure-only.** `schema` is accepted only for kinds that can do it:
  Postgres, NoSQL, streams, queues and tasks. A `schema` rule for Redis or a bucket is refused.
  A structure-only Postgres branch is emptied offline, before it exists. A throwaway server with
  no network runs on the copied directory and, in every database but `template0`:
  - truncates every table, unlogged ones included;
  - empties materialized views;
  - unlinks large objects;
  - drops user mappings, so foreign tables reach nowhere.

  It then checkpoints, stops and removes the WAL from before the checkpoint. No endpoint,
  receiver or history ever sees the rows, and a reset does the same before its swap.
  With `data: "schema"` those kinds are left out unless a rule says `branch`, so a project that
  asked for no rows never gets a full copy by default.
- **A subset holds every foreign key.** `subset` (Postgres only, per resource: `resources:
  {"postgres:<ref>": "subset"}`; never `data`'s default) is a structure-only branch, then the
  rows `subset["postgres:<ref>"]` chooses, copied in from the parent (Tonic's and Neosync's
  subsetting). Rules:

  ```json
  "subset": { "postgres:prj_1": {
    "percent": 10,                                   // a table without a rule: this share, at random (10)
    "tables": { "public.countries": "all",           // every row
                "public.audit_log": "none",          // only rows other kept rows need
                "public.users": "2.5%",              // a share
                "public.orders": "where placed > now() - interval '30 days'" },
    "children": { "public.order_items": ["public.orders"] } } }  // an order's items come with it (and, without a rule, have no share of their own)
  ```

  - Each table's own rows are its rule's (a table in `children` without one has none). Then, until nothing new comes in, every row a kept row
    references is kept (up every foreign key, to the roots, self-references too), and for each
    table in `children` its rows that reference a row of a table named there kept for its own
    sake (its table's rule, or a child of one) are kept for their own sake too. Only the
    foreign keys named are followed down, and only from such rows: items come with their
    orders, not with every product kept, and a row kept only because something references it
    brings nothing down. A child naming a table it has no foreign key to fails the branch.
  - The rows are chosen on the parent (the branch the structure came from, never another) in one
    `REPEATABLE READ READ ONLY` transaction, so a row and what it references are read as of one
    moment, by a login role made for this subset alone that is only a member of `roll_reader`
    (`SELECT` on what the app's own roles own: [permissions.md](permissions.md), "Postgres SQL";
    never `pg_read_all_data`, which reads the catalogs' credentials) and holds `BYPASSRLS` (row
    security would hide rows a kept row references), checked to hold no predefined role, valid
    for an hour and dropped after. It holds no owner's rights, so a rule can't end the app's
    sessions. What a superuser still owns in the app's schemas it reads too, rows only (a table,
    a materialized view, a sequence; never a view, whose query would run as the superuser). A `where` (the project's rules: the operator's or a maintainer's, never the
    change's) runs as that role: a function of the app's it calls, `RESET ROLE` or not, has
    that role's rights and writes nothing. Names other than the table's columns go in full
    (`public.f(id)`): only the catalog's resolve. The transaction holds the parent's oldest
    snapshot while it runs, as `pg_dump` does. A foreign key is followed with its own equality
    operators (`pg_constraint.conpfeqop`, named with their schema), so a key of an extension's
    type (`citext`) matches as the key does, and its index serves the lookup. The chosen rows
    are read as they stream in; a subset that would keep more than 10,000,000 rows fails,
    naming the table that took it past (each row's place is held in rolld's memory until it's
    copied). A rule that fails says the table and Postgres's SQLSTATE, never its message, which
    can carry a row's values (`invalid input syntax for type integer: "…"`) to whoever sees the
    preview.
  - **Limits on the parent.** The parent is the project's main branch, and the reading role's
    open snapshot holds back its vacuum, so a subset's time there is bounded. Each statement the
    role runs stops after 60 s (`statement_timeout`, set on the role): a `where`, and each batch
    of 20,000 rows a foreign key is followed with (a key whose columns have no index scans its
    table once a batch). One that stops fails the subset with SQLSTATE 57014, saying the limit.
    Choosing and copying the rows take 15 minutes at most in all; past that the subset fails,
    naming the deadline (roll's own `COPY`s of the chosen rows run none of the project's code,
    so only the deadline bounds them). However a subset ends, its role's sessions on the parent
    are ended (`pg_terminate_backend`, as roll's own superuser SQL, waiting up to 5 s each) before
    the role is dropped, so a statement rolld gave up on doesn't run on. If rolld itself goes, the
    session notices within 10 s (`client_connection_check_interval`, set on the role) and ends,
    and an idle one ends after 5 minutes (`idle_in_transaction_session_timeout`). A database that
    needs more: give its tables smaller shares or cheaper rules, index the foreign keys a subset
    follows, or branch it.
  - The rows go to the branch with binary `COPY`, table by table, streamed through rolld:
    nothing else of the parent is read or copied. The branch is written by a second login role
    made for this subset alone, on the branch: `pg_write_all_data` (and `pg_read_all_data`, for
    the sequences' ends), `BYPASSRLS`, and the right to set `session_replication_role`, so its
    one transaction runs as a replica's (no ordinary trigger, no foreign key check: the rows are
    whole). It isn't a superuser, so it signs in through the proxy where tenants never hold the
    superuser (roll's hosted fleet, where a branch's `connection_uri` names no login and the
    proxy refuses the superuser's), and it owns nothing. `ENABLE ALWAYS` and `ENABLE REPLICA`
    triggers of the written tables are switched off before the copy and put back as they were
    after, whatever happened. A table whose rows would make Postgres run a function no
    superuser owns (a CHECK, an index's expression or predicate, a generated column, a domain,
    a partition key) is refused before anything is written, naming the object and the function,
    as masking refuses one. A subset that fails leaves structure only, and the converge makes
    it again.
  - Both roles, and the triggers, are made and changed by roll's own SQL as the project's
    superuser, run in process (pg-control's `SqlAs::Internal`, as roll apps' data copies are),
    never through the query route, whose SQL on the fleet runs as the branch's own role. The
    same goes for everything else previews runs as the superuser (masking, the catalog's reads,
    the locks a release samples). Both sessions are pinned at connect
    (`pg_control::roles::catalog_only`: the database's `role` and `search_path` don't apply,
    and from Postgres 17 no event trigger fires, so a login trigger runs nothing of the
    owner's; each role may set `event_triggers` for that alone). Each role is valid for an hour
    and dropped after; ones left past their hour go with the next subset on that compute, each
    with what anyone granted it first, one at a time (one that still can't go is left, with a
    warning, not a failed subset).
  - Sequences are set past both the parent's values and the copied rows' highest (lowest for a
    descending one) ids. Materialized views come with the structure, empty; the ones populated
    on the parent are refreshed, as their owner, once masking has run (`Brancher::settle`), never
    before: a view's query over the rows as they were could keep their values where masking
    doesn't look.
  - Partitioned tables are one table to the rules (a partition's name is refused: name its
    table). Extensions' tables are copied whole unless a rule says otherwise. Refused, saying
    so: a database that holds large objects (nothing says which rows point at one) and a
    partitioned table with a foreign table among its partitions. A rule naming a table the
    parent doesn't have fails the branch, naming it.
  - **Relations the database doesn't declare** (Tonic's and Neosync's virtual foreign keys): an
    app whose tables are related only in its ORM (Rails, Django, Prisma), with no foreign key
    constraint, declares the keys in `relations["postgres:<ref>"]`, at most 100:

    ```json
    "relations": { "postgres:prj_1": [
      { "from": "public.orders(user_id)", "to": "public.users(id)" },
      { "from": "public.line_items(order_id, n)", "to": "public.order_lines(order_id, n)" } ] }
    ```

    `from` is the referencing columns, `to` the key they reference, each
    `schema.table(column[, column…])` named as Postgres stores them (no quotes; `Settings::check`
    refuses a side that isn't one, sides with different column counts, a column twice, a relation
    twice or one whose columns reference themselves). A subset follows each exactly as a foreign
    key: up from every kept row, and down where `children` names its table (a child naming a
    table it has only a relation to is fine). Before anything is chosen, each relation's tables
    and columns are read from the parent's catalog in the reading role's snapshot (only the
    catalog's names in reach), and a relation naming a table or column the parent doesn't have,
    a partition (name its table), or two types with no equality between them fails the subset,
    naming the relation. A pair is compared as Postgres would compare a foreign key's: with the
    key's type's default B-tree operator class (or one its type is binary-coercible to, or an
    array's, enum's or range's), and that class family's equality taking the key's type then the
    referencing column's (`bigint` key, `integer` column: `int84eq`), or the key's own where the
    column's type is binary-coercible to it (`varchar` and `text`). A referencing value with no
    matching row on the parent (a dangling reference, which Postgres would refuse only if a
    constraint existed) stays as it is in the subset: the row is kept and references nothing
    there, as it did on the parent
    (`data.rs::subset_on_real_postgres_follows_relations_the_database_doesnt_declare`).
  - **A subset's size before it runs.** `POST /v1/previews/projects/{project}/subset-estimate`
    (the settings' Subset field, under its rules as they're typed; `roll preview subset
    --estimate`; roll MCP's `previews_subset_estimate`) says what a subset would keep, table by
    table and in all, against the 10,000,000-row cap and the 15-minute deadline (Tonic's and
    Neosync's estimates). It reads the parent's statistics alone, never a row: `main`'s catalog as
    roll's own superuser SQL (`pg_class.reltuples`, or the activity statistics' live rows for a
    table never analyzed; a key's first column's `n_distinct` and `null_frac`; whether an index
    leads with a key's columns). A `where` is only planned (`EXPLAIN`, its plan's rows), as a
    reading role made for the estimate as a subset's is (only `roll_reader`, its statements
    5 s at most, dropped after); one that can't be planned in time is counted whole and named,
    with its SQLSTATE. The saved `relations` are keys to it as to the subset, read from the same
    catalog the same way (whether an index leads with the referencing columns, their first one's
    `n_distinct` and `null_frac`), and one the subset would refuse is refused, said as the subset
    says it (`data.rs::subset_on_real_postgres_follows_relations_the_database_doesnt_declare`
    holds it near what that subset keeps). Then it follows the keys as the subset does: down to
    `children` from rows kept for their own sake, a child's rows coming with the share of their
    parents kept; up
    from every kept row, `k` references to a parent's `d` distinct values reaching
    `d·(1 − (1 − 1/d)^k)` of them (references spread evenly, which reaches the most a share of
    `k` can). So it leans high where the data is skewed, and is as good as the last `ANALYZE`.
    Its time is the rows at 10,000 a second (the measurement below, a debug build under load),
    plus each scan a key followed down without an index makes (each batch of 20,000 scans the
    child whole, at about a million rows a second), named in a warning with the columns to
    index. A parent that sleeps isn't woken for it. Measured
    (`data.rs::subset_on_real_postgres_estimate_is_near_what_it_keeps`, Postgres 18 in Docker,
    references spread evenly; the test holds it to a factor of 2 per table and 1.5 in all):

    | Table (rule) | Estimated | Kept |
    | --- | --- | --- |
    | countries (`all`) | 50 | 50 |
    | customers (10%, and what the orders reference) | 1,335 | 1,332 |
    | orders (a `where` on a date) | 1,992 | 1,980 |
    | order_items (children of orders) | 5,976 | 5,940 |
    | In all | 9,353 | 9,302 |
  - Masking then runs on the subset exactly as on a full copy, before anything serves it. A
    subset is never reset in place: a reset or new rules make it again (`rules_digest`). Its rules are part of what a restore point was masked by. A fork's
    preview gets `schema`, as with `branch` (`data_forks`). `data_at`, masked bases and release
    rehearsals are for `branch` resources only.
  - On ext4 the structure-only branch still copies the data directory before emptying it
    (pg-control's `schema_only`): a subset saves the stored bytes, the masking's time and the
    rows, not that copy's time. Measured (`data.rs::subset_on_real_postgres_holds_every_foreign_key`
    with `RPV_SUBSET_SCALE=15`, Postgres 18 in Docker on ai-server, debug build, load 30–70 from
    other sessions; the branch there is `CREATE DATABASE … STRATEGY FILE_COPY` then emptied, as
    pg-control's directory copy and emptying are): eight tables, 1,417,600 rows, 142 MB.

    | | Subset (10%, orders by a `WHERE`, their items as children) | Full copy |
    | --- | --- | --- |
    | Rows | 155,726 (11%) | 1,417,600 |
    | Size | 24 MB | 142 MB |
    | Made in | 10.0–26.6 s: choosing 7.0–7.3 s, copying 9.2–16.4 s, the copy and emptying under 1 s | 0.2–0.25 s |
    | Masking two columns (30,000 and 300,000 rows on the full copy) | 1.4–3.2 s | 3.9–4.3 s |

    So on this machine, a subset of a database this size is a sixth of the bytes, and slower to
    make than a copy of its files from the page cache: it pays off in what a preview stores and
    masks (and evicts to object storage when idle), and in time only once the database is
    larger than what a file copy does in those seconds, or once pg-control's `schema_only`
    stops copying the whole directory.
- **Nothing serves data that isn't ready.** A reset first stops the preview's services. A
  service doesn't start while any of its preview's data is being branched, reset, masked or
  seeded. A mask that fails is retried before its branch counts as ready.
- **Rules reach existing previews.** Saving a project's rules makes every preview converge again:
  - a resource whose mode changed is branched again in its new mode;
  - services whose variables or access changed are redeployed.
- **Masked columns.** `masking` masks columns of a preview's branches each time one is made or
  reset, before anything serves it; the parent is untouched.
  - Postgres (`"postgres:<ref>": {"schema.table.column": rule}`): the columns are rewritten in
    the branch's `main` database. Rules: `null`, `redact` (`***`), `hash` (`md5` of the
    project's salt and the value), `email` (`user-<12 hex>@example.invalid`, from the same salted
    hash), `fixed:<value>`, and the rules that read like the data (below): `name`, `first_name`,
    `last_name`, `phone`, `address`, `street`, `city`, `postcode` and `format`. Within a project
    the same input gives the same output, in every branch and every table, so joins on a masked
    value still match. One transaction rewrites every masked column, with names and values quoted
    whatever they hold, `search_path` pinned to `pg_catalog, pg_temp`, `standard_conforming_strings`
    on, and the user triggers of the masked tables, of every partition and inheritance child of
    theirs (`pg_inherits`, which the `UPDATE` reaches; a trigger made on a partition is its own),
    and of every table a foreign key's `ON UPDATE CASCADE`, `SET NULL` or `SET DEFAULT` rewrites as
    a masked column changes (and so on down), switched off and then put back exactly as they were
    (`ALWAYS` and `REPLICA` ones included), so no audit trigger copies the old values into another
    table, none keeps a row's old value, and nothing fires outward. A cascade still carries the
    masked value into the rows that point at it. The masked tables' rules are disabled the same way and
    put back as they were: a `DO ALSO` rule would copy the old values out, and a `DO INSTEAD
    NOTHING` one would leave every row as it was while the sheet says "masked". **Masking runs
    none of the database's own code.** It runs as the superuser, and the tables are main's,
    whose own role can write functions (masked bases and rehearsals are fresh branches of main).
    So it starts with `SET LOCAL ROLE NONE` and `row_security = off`, and goes on only where both
    the session's user and the current one are superusers: a database's owner can make every
    session start as another role (`ALTER DATABASE … SET role`, which `RESET ROLE` goes back to),
    under which a forced row security policy could hide rows from both the rewrite and its count.
    A database that sets a role for every session is refused outright, the setting named: the
    `VACUUM FULL` after the rewrite runs in a session of its own (it can't follow a `SET ROLE` in
    one statement), as that role, and skips a table the role doesn't own. Every other statement
    previews sends as the superuser (masking's own, and its reads of the parent's columns, its
    schema and a branch's locks) starts with pg-control's `roles::NO_TRIGGERS`, the same guard
    for the session (and pg-control's take-back resets such a setting). Only tables are masked:
    a view named in a table's place (the `UPDATE` would reach the table under it, triggers on),
    a materialized view, or a foreign table among a masked table's partitions is refused, named.
    And a table whose CHECK, exclusion constraint, index expression or predicate, partition key,
    or default or generated column calls a function no superuser owns (straight or through an
    operator), or a rewritten column whose domain's CHECK or a cast to or from its type does,
    isn't masked: the masking fails (and the preview with it, retried) with an error naming the object and its
    function (`constraint checked_email_check on table s.checked calls s.chk(text)`), read from
    the catalog's dependencies. Make the function a superuser's, or don't mask what it guards.
    And every row takes its rule: each table's rewrite must reach as many rows as the table
    holds, or the masking fails with nothing rewritten. A count, not a sample: with no trigger or
    rule on, a row the `UPDATE` reaches gets the rule's value by construction, so a real value
    can only be left in a row the `UPDATE` didn't reach, and the count finds every one (a sample
    could miss them), in one read the `VACUUM FULL` after pays for anyway.
    `data.rs::masks_on_real_postgres_run_nothing_a_branch_planted`. Then each masked table's `VACUUM (FULL, ANALYZE)`
    (maintenance runs as the table's owner with a safe `search_path`), every materialized view
    refreshed (as its owner), and a checkpoint.
    - **Rules that read like the data** (Tonic's and Neosync's transformers; `mask.sql`), so a
      reviewer reads a list of people, not `***` and md5 hex:

      | Rule | Writes | The parent reads | The branch reads (measured) |
      | --- | --- | --- | --- |
      | `name` | a first and a last name | `Grace Hopper` | `Dara Roberts` |
      | `first_name`, `last_name` | one of them | `Grace`, `Hopper` | `Boris`, `Cruz` |
      | `address` | a number, a street and a town | `1600 Amphitheatre Pkwy, Mountain View` | `118 Maple Court, Woodside` |
      | `street`, `city` | one part of it | `221B Baker Street`, `London` | `695 Queens Place`, `Cedarville` |
      | `phone` | the number's own shape, its country code kept | `+1 (415) 555-0134` | `+1 (431) 332-1307` |
      | `postcode` | the code's own shape | `SW1A 1AA`, `94043` | `DW1Q 5XJ`, `26208` |
      | `format` | the value's own shape | `AB-1234-xy`, `Иван Петров` | `ZP-6433-tm`, `Жозн ІеяыаР` |
      | `hash` (before) | md5 hex | `Grace Hopper` | `eaba94c80ccdac60f204366478fb327f` |

      - `name`, `first_name`, `last_name`, `city`, `street` and `address` pick from word lists
        (128 first names, 128 last names, 128 towns, 64 streets of 8 kinds, numbered 1 to 998) by
        SHA-256 over the salt and the value. Many values share a pick, so a pick says nothing of
        the value it came from, and two different people can read the same.
      - `phone`, `postcode` and `format` keep the value's length, its separators and every
        character's class: a digit becomes a digit, an ASCII letter a letter of its case, a
        character past ASCII another of its own block of 32 (an accented or Cyrillic capital
        stays one), and everything else stays where it is. `phone` also keeps the country code
        of a number written `+<code>` and a separator; `postcode` is `format` under the name its
        column has. The characters that change are read 16 at a time as one number and put
        through a keyed permutation of that number's range (a Feistel network, 8 rounds of
        SHA-256 over the salt), each 16 keyed by the ones before it. It's one-to-one: different
        values never come out the same. What it keeps is what it shows: a value's length and
        shape are the real one's, values that start with the same 16 letters and digits start
        with the same 16 in the branch, and a value with few possibilities (a 2-digit code) has
        few outputs, so use `redact` or `null` where the shape itself says too much.
      - **The salt** is the project's: derived (HMAC-SHA-256 over the project's id) from the
        store's key, which is kept sealed with `ROLL_SECRET_KEY`, so every node derives the same
        one, no project's says anything of another's, and nothing more is stored. It's in no
        answer, log line, error or `Debug`: it goes to the branch once, inside the masking
        statement, into a temporary table of that transaction's (`roll_salt`, dropped at its end
        and never in the write-ahead log). Before it, on the same session and as a batch of its
        own, pg-control's `QUIET` turns off activity tracking, the statement, error and duration
        logs and `pg_stat_statements` for it (`Su::run_quiet`), so no line of the server's log and
        no `pg_stat_activity` row holds the statement, whatever the server's admin set
        (`log_statement = all` too: a `SET` inside the statement can't, it's logged whole before it
        runs; `data.rs::subset_and_masks_on_real_pg_control_take_the_fleets_path`). Not a setting: any code that runs in the session
        reads those whoever it runs as, and could keep the salt in a table that stays in the
        masked base, where only the superuser reads the table. None of the database's code should run
        during the rewrite (above); this holds if something still does. The masking runs as the
        superuser and fires no event trigger: each is a superuser's, but its function may be the
        branch's role's to rewrite (one an older pg-control handed it), and it would run as the
        superuser. From PostgreSQL 17 `event_triggers` is off for it; before, `session_replication_role
        = replica` holds around its DDL only, and `origin` while the rows are rewritten, so a foreign
        key still holds (`data.rs::masks_on_real_postgres_reach_a_path_inside_jsonb_on_the_branch_only`:
        such a trigger leaves the role no superuser). Without the salt an
        output can't be turned back: `hash` and the word-list picks are keyed hashes, the
        shape-keeping rules a keyed permutation. With no `ROLL_SECRET_KEY` (local development)
        the store's key is the process's own, so a restart changes the outputs.
        Decided (2026-11-30): the salt stays derived, not a sealed row of each project's own.
        Nothing more is stored and every node agrees on it; the cost is that replacing the
        store's key changes every project's masked outputs (each branch masked again reads new
        names). A row of its own per project can come later without changing any rule: it would
        be read where the salt is derived now.
      - **Unique columns.** Where a unique index or an exclusion constraint covers the column
        (read on the branch as the rewrite runs: its key, its expressions or its predicate, on
        the table or a partition), a word-list rule would give two rows one pick, so there it
        writes what `format` does, one-to-one. A one-to-one rewrite can still write a value that
        a row not yet rewritten holds (every 2-digit code taken: each new one is somebody's old
        one), which the index refuses row by row, so such a column is rewritten in two passes:
        to its new values set aside (their first character moved to a private-use plane no
        value or output starts with, the length unchanged), then to the values themselves.
        Measured: a `char(2) UNIQUE` column holding all 100 codes masks to the same 100 codes,
        and fails on `duplicate key` in one pass. So masking never leaves a branch that a copy or
        a restore of it would refuse: the constraints hold on what's written, or the mask fails
        and nothing serves the branch.
      - **Unique paths inside JSON.** A path's rule is rewritten the same way where a unique index
        or an exclusion constraint (with `=`) reads that path, one above it or one under it:
        `((profile->>'email'))`, `((doc->'doors'->0->>'pin'))`, `(doc #>> '{a,b}')`,
        `(doc['a']['b'])`, `lower()` or `upper()` of one, or the column itself. roll reads each
        such index from the catalog on the branch as the rewrite runs (`pg_index`, each key's
        expression as `pg_get_indexdef` writes it; `roll_json_indexes` in `mask.sql`), never from
        its name. A number set aside is a string until it's taken back, so it comes back a number.
        An index that reads the column any other way (a cast, another function, two paths in one
        key, its predicate) isn't followed: every path masked inside that column is then written
        one-to-one in one pass, since a value set aside might not pass through its expression.
        That holds where the values aren't dense; where they are, the mask fails and its error
        names that index and says why (nothing is left unmasked). Under `lower()` or `upper()`,
        two values whose capitals sit in different places can mask to one: then too the mask
        fails on `duplicate key`. Measured on `postgres:18-alpine` (2026-11-30, load 40 to 50
        from other work, best of three): 10,000 rows whose `profile->>'email'` holds every
        4-digit code under a unique index mask under `format` to 10,000 codes, none as it was,
        in 1.3 s (0.93 s, then 0.34 s to take them back); in one pass, as before, the first
        collision fails it on `duplicate key`
        (`data.rs::masks_on_real_postgres_reach_a_path_inside_jsonb_on_the_branch_only` checks
        100 such rows under five indexes).
      - **Keys carry their rule** (Neon's anonymized branches carry a masked key to the foreign
        keys that reference it; Tonic keeps one input mapping to one output across tables). Where
        a foreign key `ON UPDATE NO ACTION` or `RESTRICT` references a masked column (read from
        `pg_constraint` on the branch as it's masked; the column's table, or one it's a partition
        or child of), each column of the foreign key takes the rule of the key column it pairs
        with (a composite key column by column), over any rule of its own, and so on down to the
        columns that reference that one. Under the project's salt both sides of every pair get the
        same output, so every foreign key holds and each row joins the rows it joined on the
        parent: mask `users.email` and `orders.customer_email` reads the same masked address.
        Both sides are written one-to-one (a word-list rule writes what `format` does there, as a
        unique column's does), so two keys never become one. A column that references two keys
        with different rules fails the mask, naming it. `CASCADE`, `SET NULL` and `SET DEFAULT`
        are Postgres's own to carry (above), and a rule for a path inside a key's JSON isn't
        carried.
        - **Only keys whose equality is byte equality.** The rules hash a value's text, so two
          values the key calls equal must be the same bytes, or they mask to two values and the
          foreign key fails: under `citext` `PERSON1` references `Person1`, and `numeric` has
          `1.0` and `1.00`. The catalog says which keys qualify: the B-tree operator class of the
          key's index (`equalimage`, support function 4, what deduplication asks), where only
          pg_catalog's `btequalimage` and `btvarstrequalimage` under a deterministic collation
          count (neither is called; anything else, an extension's included, is a no). A rule
          that would be carried along any other key is refused, naming the column, the key's
          column and the foreign key, and suggestions offer no rule for such a key (`takes`
          `nothing`). Normalising instead (`lower()` for `citext`) isn't done: `citext`'s
          equality follows the database's collation, and nothing says `lower()` matches it
          everywhere.
        - **Write order.** A key and the columns that reference it are written by separate
          statements, so in between one side holds values the other doesn't. Each foreign key a
          rule is carried along is made `DEFERRABLE INITIALLY DEFERRED` for the masking's
          transaction (`ALTER CONSTRAINT`: its triggers' flags, nothing else), Postgres's own
          triggers check every rewritten row once all are written (`SET CONSTRAINTS ALL
          IMMEDIATE`: a pair that doesn't match fails the mask, nothing rewritten), and it's put
          back as it was. Nothing is dropped and made again, so names, partitions' copies, the
          index a key uses and comments stay, and a `NOT VALID` key isn't left unchecked over the
          rows rewritten. Rows are still rewritten in `origin` (no foreign key is off). A key `ON
          UPDATE RESTRICT` is checked at once whatever its constraint says: the tables that
          reference it are written first, and a shape-keeping rule's values there are set aside
          (`roll_park`) and taken back before the key's own, so the key never sees a row that
          still holds one of its old values, even with every value taken (100 two-digit codes).
        - A table a rule is only carried to is masked as any other: its triggers and rules off,
          its rows counted, and a function no superuser owns that its constraints call refusing
          the mask, named (`data.rs::masks_on_real_postgres_carry_a_key_to_its_foreign_keys`).
        - **Relations the database doesn't declare** (`relations`, "A subset holds every foreign
          key") are carried along as foreign keys `ON UPDATE NO ACTION`: mask `users.email` and a
          relation `public.orders(user_email)` → `public.users(email)` masks `orders.user_email`
          the same. Each is read from the branch's catalog as it's masked, as the superuser with
          only the catalog's names in reach, and one naming a table or column the branch doesn't
          have fails the mask, naming it. Byte equality is required as for a key: both columns one
          type, and that type's default B-tree operator class's `equalimage` a yes; otherwise a
          rule carried along it is refused, naming the relation. No constraint checks a relation,
          so nothing is deferred and it orders no writes
          (`data.rs::subset_on_real_postgres_follows_relations_the_database_doesnt_declare`).
      - **Inside JSON**: `"schema.table.column.profile.email": rule` masks that path inside a
        `json` or `jsonb` column, named by its keys as a search mask names a nested field. Every
        element of an array on the way is masked, so `contacts.phone` is every contact's phone
        (`contacts[].phone` is refused, with that said); a key that itself holds dots is found
        too. Everything under the path is masked (an object's or an array's every value), a
        JSON null stays a null, a number stays a number under `phone`, `postcode` and `format`
        and becomes a string under the others, a path a row doesn't have changes nothing, and
        the rest of the document stays as it was. At most 8 keys deep. `keep` is a column's
        rule, not a path's, and a column with a rule of its own takes none for a path inside it
        (a 400: the column's rule masks all of it). A `json` column is read as `jsonb` and
        written back, so its key order, spacing and repeated keys go. A column of another type
        (JSON kept in `text`) fails the mask with the column named: nothing reads a row's text
        as JSON to find out.
      - **Against the preview's own queries** these hold as the other rules do: the values are
        rewritten in the branch's rows, the old ones leave its files (`VACUUM FULL`), and the
        preview's role can't read the WAL or other sessions' statements. Where they don't:
        - a column that isn't text (a `bigint` phone) takes none of them, as it takes no `hash`:
          the mask fails, use `null` or `fixed:`;
        - a word-list rule's output may not fit a `varchar(n)` (up to 31 characters
          for `address`); the shape-keeping rules always fit, and suggestions only offer what
          fits;
        - a unique index over a JSON column that roll doesn't follow to a path (a cast, another
          function) gives its paths one pass: on values that dense the mask fails, naming it;
      - **What it costs** (measured on `postgres:18-alpine`, 100,000 rows, one column, the
        rewrite's transaction alone): `hash` 1.9 to 2.5 s; `name` 1.9 s and
        `address` 1.9 s (what `hash` costs); `postcode` on 5 digits 5.0 s; `phone` 8.8 s and
        `format` on a 20-character name 9.9 s (4 to 4.5 times `hash`: each row's characters
        are walked in PL/pgSQL); `format` on a unique 12-character code 10.9 s, both passes
        (`hash` there 2.5 s); a JSON path under `email` 3.6 s, under `phone` 13.2 s. Best of
        three, with the server's load at 30 to 80 from other work, so read the ratios, not the
        seconds. A mask request has the adapter's 600 s (below): a shape-keeping rule reaches
        it at about a quarter of the rows `hash` does. Masked bases pay it once a day, not
        once a preview.
    - **Never more than the database shows**: a NoSQL database can hide columns itself
      (`masking`, docs/nosql/contracts.md), and a branch of it hides that too wherever the
      project's rule for the column (`keep` too) would show more of a value, by the function a
      reset uses (`nosql_control::store::hide_too`: a mask that hides what both hide). So for a new preview, a reset one and a lasting environment's branch
      (`Brancher::hide_as_parent`, in `Engine::mask_branch`, the one way to all three); what the
      database hides and no rule names is hidden too. To show more, change the mask on the
      database, where it's seen and recorded. The preview names the columns (`masks_kept`,
      its activity), so does an environment (`data.branches[].masks_kept`), and saving such a rule
      answers a line in `warnings`. The database's masks are read when the branch is masked: one
      put there later comes with the next reset. One taken off there later stays on a preview
      whose rules don't mask the column, until the preview is made again: a reset never takes a
      mask off. A database whose masks can't be read fails it,
      with nothing handed over
      (`engine.rs::a_databases_own_mask_stays_where_a_rule_shows_more`,
      `rolld/src/previews/data.rs::a_nosql_branch_shows_no_more_than_its_database`).
    - **Safe by default** (Tonic flags new sensitive columns, Neosync needs a rule for each): every
      Postgres, NoSQL and search parent branched with its rows (`branch` or `subset`; `schema`
      copies none), rules or not, has every column that looks like people's data (the
      suggestions' reading, `mask::suggest`: emails, names, phones, addresses, dates of birth,
      IPs, national ids, bank and card numbers, secrets) and has no rule masked, with the rule
      suggested for it, so a column production gains never reaches a preview in the clear, and a
      project that never thought about masking doesn't hand its previews production's people
      (a developer, who may not read production's data, would read it there). A project that
      wants real data says so per column: `keep` (below). The preview's
      activity names them, and `masked_by_default` (`[{resource, column, why}]`) has them for the
      sheet. The project's repos are told of each such column once, the first time a preview masks
      it (production gained it, or the project's first rules), as their `masking` event
      (webhooks, the event stream, automations; docs/code/http-api.md), so a person who can write
      its rule hears of it: how many each resource has, never their names (a repo's readers may
      not read the resource's schema), with the dashboard's link, which names them. `keep` is a rule that leaves a column as it is (the project's word that it isn't
      people's data); it's never sent as a mask. It's the only way to real data in a column that
      looks like people's (there's no switch per resource; `schema`, `skip` or a seed keep the
      rows out instead), and only the project's admins save rules (the settings' `PUT` is
      `admin`, docs/members.md): a developer can't `keep` production's columns. NoSQL and search
      parents the same way: a NoSQL table's columns
      outside its keys and its views' keys (`mask_default()`, a secret's `mask_null()`), and a
      search index's fields (`email` or `redact` into a text-like field, `remove` otherwise). A
      NoSQL column masked by default is a mask like any other, so a query that compares it is
      refused: `keep` it if the app filters on it. The columns are read on the branch (or masked
      base) just made from the parent, so a production database that sleeps isn't woken for it.
      Columns that can't be read (or not within 10 s) fail it, as Neosync's and Tonic's do:
      what's masked by default isn't known, so the preview fails with why and tries again rather
      than hand anything over, and a masked base isn't made. So do more columns than are read
      (2,000, `SUGGEST_COLUMNS_MAX`: one more is read to know; the rest would go over unread),
      and a column that looks like people's data under a name with a dot in it (its schema's,
      table's or its own), which no rule can name (`schema.table.column`): the activity says how
      many and which (each such dot shown as `_`), and renaming it is the way on. A dotted
      column that doesn't look like people's data is left as it is, as any other is
      (`engine.rs::columns_past_the_most_read_or_under_a_dotted_name_fail_closed`). Rules that
      are stored and can't be read (a newer version of roll wrote them, what's stored is damaged,
      or its sealed values don't open here) are never the defaults, which only a project that
      saved none has: nothing is copied, masked or started, a preview that isn't up is `failed`
      with "The preview's rules can't be read, so no data was copied." (its change says it too)
      and tries again each minute, one that's up runs on, the project's `required` rules go on
      holding its changes, and its kept sessions stay. So a new field or value in the rules goes
      out one release after every server knows it
      (`engine.rs::rules_that_cant_be_read_copy_nothing_and_say_so`). Masked bases are masked the same way
      when they're made, so the first branch of a parent with no rules reads its columns and
      may rewrite once a day, as one with rules does
      (`engine.rs::columns_that_look_like_peoples_data_are_masked_by_default`,
      `engine.rs::a_project_with_no_masking_rules_is_masked_by_default`,
      `engine.rs::a_masked_branch_with_no_rules_is_masked_by_default`). A preview made before
      this was the default (a parent with no rules, handed over as it was) is masked when it
      next converges: its rules' digest moved, so it's branched again, as with changed rules.
    - **Masked once, branched many** (Neon's anonymized branches): a masked Postgres branch comes
      from its parent's masked base, a branch of the parent masked once by the rules (the rewrite
      and `VACUUM (FULL)` above, once; with no role of its own, which would take the tables, so
      each branch's role gets them as from the parent), which each preview's branch then branches copy-on-write,
      masked as it is. One masked copy per parent, project and rules (two projects on one parent
      mask with their own salts), not one per preview and reset, and the data step skips the
      rewrite. The base serves new branches for a day
      (`ROLL_PREVIEWS_MASK_BASE_HOURS`, 24, a week at most; 0 masks each branch's own copy),
      then the next one is made from the parent as it is then, so a preview's data is at most
      that old. New rules make a new base. One is made by one converge at a time (a claim, its
      branch found again by name after a crash); a branch that finds one being made waits for it
      (2 minutes at most), and one that can't have it masks its own copy as before; a base that
      couldn't be made lets go of its claim at once, so the next converge takes it over under
      the same name. An old base (other rules, past its day, or one
      no project's rules want) is deleted once no branch comes from it (after a branch's
      deletion, and every 10 minutes on the leader); the base for the rules now stays a day for
      the next preview. The same input masks to the same output across a base's previews, and
      across bases too: the salt is the project's. Data as of a time (`data_at`) and structure-only branches don't use it. A
      branch's schema changes are still read against the parent, past its base
      (live: the preview's activity says
      it branched from it, still masked, and no older base outlives its branches).
    - A masked branch is never rewritten once the preview's code has run in it: a reset, rules
      that change, or a restore point's put-back that didn't finish (the branch holds the
      preview's own data, now's or a push before's) branch it again (a new endpoint, masked
      before any service is pointed at it).
      So nothing still connected reads the unmasked rows, and nothing the preview's code left in
      it (a trigger, a function) runs inside a superuser's rewrite.
    - Every statement roll runs as the superuser on a branch pins `search_path` to
      `pg_catalog, pg_temp`, and the schema diff and the data browser read the branch signed in
      as the branch's own role (pg-control's `/query` `app_role`; never `SET ROLE` in a
      superuser's session, which a planted function's `RESET ROLE` undoes): functions the
      preview's code planted (a `public.format`, a database-wide `search_path`, a view's function)
      never run with the superuser's rights. Measured: a planted `public.format` that would
      make the role a superuser leaves it as it was.
    - **roll apps' lasting environments** (staging and the like) branch the project's databases
      through the same call (`Engine::masked_branch`), so they get the same default: branched,
      masked by these rules and what's masked by default (with no rules too) under the project's
      salt, then settled (a subset), and deleted if any of
      that fails, before roll apps starts code on it or hands out its credentials. New rules mean
      a fresh branch through it again, never a mask in place. It answers a `MaskedBranch`: the
      branch, `masked` (the columns or fields masked, by rules and by default, never a `keep`
      one; empty means nothing was masked, whatever the reason: a product that can't mask, a
      structure-only branch with no rules, every column `keep`), `by_default` (those of
      `masked` no rule named) and `digest`, the rules' digest it was masked by. Names only,
      never a value or a credential. `Engine::mask_digest(project, kind, parent)` is that digest
      now: the same one a preview's branch is made again by (its masking rules, whether it's
      masked by default with none, which follows the project's data mode for the parent, a
      subset's rules, and its relations), a settings read and a hash with no call to the
      product, so roll apps can compare it on every read and know when a fresh branch is due
      (`engine.rs::a_masked_branch_is_masked_as_a_previews_is`,
      `engine.rs::a_masked_branch_of_redis_masks_nothing`,
      `engine.rs::a_masked_branchs_digest_moves_with_the_rules`).
    - A mask that fails (a rule a column's type can't take) fails the preview and is retried;
      nothing serves the branch meanwhile. Large tables can take long: a mask request has the
      adapter's 600 s budget.
    - **The preview's code never signs in as the superuser.** Each branch gets a role of its own
      from pg-control (`POST /v1/projects/{id}/branches {app_role: true}`, or
      `…/branches/{branch}/app-role` for one that has none; named as the branch, its own
      password; the branch then answers with an `app_connection_uri`): it owns the app's
      database, schemas and objects (what the superuser owns there, and what the main branch's
      own role, roll apps' `DATABASE_URL`, owns in the branch's copy), so migrations and seeds
      work, but it isn't a superuser and
      holds none of the roles that read files or other sessions' statistics. So it can't read the
      branch's WAL (where the pages from before the rewrite are), files, or another database, and
      the parent's endpoint doesn't know it (the role is made on the branch, after the branch
      point, and made again, same password, after an in-place reset). The preview's
      `DATABASE_URL` is that role's; masking, the schema diff and resets run as the superuser
      through rolld's own query route, which a preview's code has no token for.
      `crates/pg-control/tests/e2e.rs` (`branches_are_isolated_copies`) checks it. The `VACUUM (FULL, ANALYZE)` after the rewrite also
      clears TOAST and recomputes the statistics the role can read for its own tables. Measured:
      the role reads and migrates its data, `pg_read_binary_file` and `pg_ls_waldir` are denied,
      and the parent's endpoint refuses it.
  - NoSQL: column masks (Cassandra 5's mask functions) added to the branch's read policy, on top
    of what it inherits. The policy holds against the preview's own code (its credentials are
    the branch's superuser) as the Postgres rewrite does: filters and indexes compare the masked
    values, a table or view whose primary key has a masked column can't be read, and a masked
    column can't be in an `IF` (`nosql-engine`'s
    `platform_policy_tells_no_role_a_masked_value`; live: the branch reads `****`, and a filter
    on the real address finds nothing there while it finds the row on the parent). Mask a
    table's other columns, not its keys: the settings refuse a new mask on a column of a
    primary key in the parent's schema (a table's, or a view's of that table), with a 400 that
    names it (`mask::nosql_key_masks`; live: 400). A column the schema doesn't have yet is
    allowed, since a migration may add it.
  - Search: `"search:<cluster>"` → `{"index.field": rule}` (a nested field's path too:
    `users.address.city`), the rule `redact` (`[masked]`), `remove` or `email`
    (`user-<document id>@example.invalid`). The branch's documents are rewritten with
    `_update_by_query` (a Painless script) before any service is pointed at it; the parent's
    segments are shared, so the rewrites are the branch's own and the parent keeps its values.
    The old versions stay in those shared segments as deleted documents, whose terms a term
    dictionary still answers with (`_terms_enum`, suggesters, document frequencies), so every
    segment that holds one is then expunged as the branch's own (`expunge_deletes_allowed` 0,
    `_forcemerge?only_expunge_deletes`), as Postgres masking's `VACUUM FULL` (live: the branch
    reads `[masked]` and its `_terms_enum` finds nothing, the parent reads `parent`; roll
    search's `documents` (control.rs) pins the sequence).
    A masked `semantic_text` field: a branch doesn't get its parent's inference endpoint's key
    (roll search's #988), so the masking's writes send `X-Roll-Unembedded: drop`. The masked text
    stays unembedded, and the real values' chunks and embeddings go, with no provider called. An
    app's own writes to such a field on a preview's branch need the endpoint's key set on the
    branch (`_inference/{task}/{id}/_update`, or the Inference tab's "A roll secret"); without it
    they're a 400 ("this branch doesn't have the parent's provider key; set it on the branch").
    Endpoints that need no key (E5 on the node, the preconfigured ones) are unaffected.
  - Other products: a `seed` anonymises the rows instead.
  - **Suggestions** (as Tonic's and Neon's anonymisation tools name columns that look personal):
    `GET /v1/previews/projects/{project}/mask-suggestions` reads the columns of every Postgres,
    NoSQL and search resource on the project's canvas that the project stands for
    (`Workspace::trusts`), whatever its rule (the rules dialog shows them under those on
    `branch`, as the rule being edited says, so switching one to `branch` shows them at once),
    and names those that look like people's data and have no mask yet, each with a rule
    (`mask::suggest`). A scoped token sees only the resources its grant lets it read
    (`Grant::allows`, `read` on `postgres:<ref>` and the rest), and a person's own token only
    those they read themselves too: column names are the product's metadata. The promise: **a suggested rule never fails the masking**, since a failed mask fails
    the whole preview and "Add all" applies every one.
    - What's read, and what isn't. At most 2,000 columns per resource (`SUGGEST_COLUMNS_MAX`),
      each resource for at most 10 s (`SUGGEST_READ_FOR`). A Postgres parent whose compute
      sleeps isn't woken for it (reading would start it and reset its idle timer), and the rules
      dialog reads them only when asked ("Look for personal data that isn't masked"), so opening
      it never resets a running parent's idle timer either; a sleeping one is named in
      `unread` ("asleep: open it to read its columns"), as is one that wasn't read in time,
      couldn't be read, or has more columns than are read. The dialog shows that under the
      resource.
    - Postgres reads the parent's `main` as the superuser with only the catalog's names in reach
      and `statement_timeout` 10 s (its tables' columns, a partitioned table's once). Generated
      columns and `GENERATED ALWAYS` identities can't be written, so they're left out. For each
      column it reads what holds it, across the table's partitions:
      - nothing is suggested for a column that a CHECK or an exclusion constraint names, that a
        unique index's expression or predicate uses (`UNIQUE (lower(email))`), that is a
        partition key, or whose domain has constraints, nor for a key a foreign key `ON UPDATE
        SET NULL` or `SET DEFAULT` points at, or whose rule a column that references it couldn't
        take (another type, or one of those holds it);
      - a key other columns reference is suggested as any column is, and `carries` names those
        columns: its rule is carried to them (Keys carry their rule), which the dialog says;
      - only `null` (on a nullable column) for a foreign key's own column, an array, a range, an
        enum or a composite;
      - a unique index's column is unique (`hash`, not one value for every row), and one
        `NULLS NOT DISTINCT` can't take a null either.

      NoSQL reads the parent's `/schema`, leaving out key columns (a table's or a view's of it),
      which can't be masked. Search reads the parent's indices' mappings one index at a time,
      leaves only (a multi-field is masked with its field), and a data stream's backing indices
      (`.ds-…`, which a mask can name) but not system indices.
    - Names are split into words (`snake_case`, `camelCase`, `IPAddress`, dots, and a strong word
      glued to others in one lowercase word, as Postgres folds `EmailAddress`: `emailaddress`,
      `homephone`, `useremail`) and matched case-insensitively: an email (`email`); a date of
      birth (`born_on` too) or an IP address (`redact`); a secret, token or API key (`null`, or
      `redact` on a `NOT NULL` column). A Postgres column gets the rule that reads like its
      data: a name `name` (`first_name` or `last_name` where its words say which: `given`,
      `surname`…), a phone `phone`, a postal address `address` (`street`, `city` or `postcode`
      by its words; a house number `format`), and a national id, tax id, passport, bank account
      or card number `format`, which keeps its shape and stays one value per person (a `*_id`
      only when it holds text, since a number is another row's reference). Where a unique index
      covers the column it's `hash` as before (`email` for an email): one value for every row
      would fail it, and md5 hex differs under any collation. NoSQL and search columns get
      their products' rules as before.
    - A rule the column's type can take: `redact`, `hash`, `email` and the word-list rules write
      text of their own length (3, 32 and 33 characters; a name up to 16, an address up to
      31), so in a `varchar(n)` or `char(n)` the first that fits (the rule that reads like
      the data, then `format`, which always fits since it writes the value's own length; for
      an email `email`, then `redact` or `hash`), else `null` on a nullable column, else
      nothing; a Postgres column of another
      type gets `null`, or, `NOT NULL`, a `fixed:` value of its type (`1970-01-01`, `0.0.0.0`,
      `0`), or nothing. Types are matched by their whole name. A search field that isn't text-like
      is `remove`d (`redact` and `email` write strings), and a search secret is `remove`d; NoSQL
      gets `mask_default()` (`mask_null()` for a secret), which any type takes (`mask_hash`
      is refused: whoever hashes a guess finds the value). Booleans are never suggested.
    - Left out on purpose: usernames, logins and handles, and passwords and their hashes,
      salts and digests (a preview's test accounts sign in with them: masking them locks those
      accounts out; a password reset token is a token, and suggested), the names of things
      (`filename`, `hostname`, `company_name`), a bare `name` on a table that isn't about people
      (`products.name`; `users.name` and `customers.name` are suggested), machines' addresses
      (`mac_address`, `wallet_address`), a mail server, another row's id number
      (`order_id_number`), times (`*_at`, `*_on`), references (`*_id`, but a national or tax id),
      counts, kinds and flags (`is_*`, `has_*`, `email_verified`).
- **Data as of a point in time** (Neon's time-travel branches): `data_at` (`-24h`, `-30m`, `-7d`
  or an RFC 3339 time, 30 days back at most) makes each branching and reset start from the
  parent as it was then, where the product keeps history: Postgres (pg-control's point in time;
  a reset branches again from there, since an in-place reset can't go back), NoSQL (`at`, in
  place) and Redis (`at`; a reset is a new branch from then, as Redis's resets are). Structure-only branches need no history and ignore it; other products branch as of
  now and the preview's activity says so (`Brancher::branch_at`/`reset_at`). Not checked live: a
  Postgres branch as of a time seconds old stayed in recovery past two minutes even once the
  parent's history reached past it (pg-control's `RECOVERY_TIMEOUT` is 30 minutes), so the
  live script leaves it out until pg-control's recovery is looked at.
- **Previews never email real people.** A preview's data is production's people, so its mail is
  caught (`mail: "catch"`, the default; review apps' MailHog): rolld runs a small SMTP catcher
  (`ROLL_PREVIEWS_SMTP`, `0.0.0.0:2525`; `roll_previews::mail`) that accepts mail only from a
  preview's own sign-in (`SMTP_USER` its id, `SMTP_PASSWORD` a keyed hash only roll makes, so
  nothing is stored and no preview can send as another), keeps the last 50 per preview and
  at most 10 MiB of them (the oldest go first: a preview's code can't fill the store), and
  relays nothing. Every service's `SMTP_*`, `MAIL_*`, `EMAIL_*`, `MAILER_DSN` and `MAIL_URL` are
  roll's whatever the project or its secrets say (they're production's), and mail providers'
  API keys (`SENDGRID_API_KEY`, `POSTMARK_SERVER_TOKEN`, `RESEND_API_KEY`, …) are removed. With
  no catcher listening (its port taken) they point nowhere: mail fails rather than reaching
  anyone. The sheet and `roll preview mail` list what was caught (`GET …/mail`; each opened as
  text, `…/mail/{id}` or `--read <id>`, never rendered). Anything `roll preview` prints of a preview's own words (mail, notes and their replies, a fork's page's drafts, paths, requests) reaches the terminal printable only: a control character or a bidirectional override is shown as U+FFFD, so none of it can set the terminal's title, write its clipboard (OSC 52), move its cursor or reorder a line; `roll preview logs` keeps a line's colours (`ESC [ … m`) and drops every other escape (`roll-cli/src/preview.rs::a_previews_words_reach_the_terminal_without_their_escapes`). `mail: "deliver"` hands the project's own settings through. A deploy on roll
  apps gets the same overrides in its variables (and the `pv-` secrets environment's), with each
  provider key set to `roll-previews-mail-caught` over what roll secrets gives, since previews
  can't remove those there (`engine.rs::a_preview_s_mail_is_caught_never_sent`;
  `scripts/preview-apps.sh` checks the environment's variables on the stack). An app that
  sends through a provider's API under another variable's name isn't covered; egress rules are
  their own item. (Live: the key gone from the service, a mail sent as the preview caught and
  listed, a wrong password refused.)
  - Each branch says what it hands the preview's code (`resources[].data`): `none` (structure
    only, or queues and tasks, which never copy messages), `masked` (Postgres, NoSQL or search
    with anything masked: its rules but `keep`, or what's masked by default, rules or not; and a
    branch not masked yet, which nothing serves) or `real` (the parent's data as it is: a product
    that can't mask, or nothing masked, every rule `keep` and nothing else that looks like
    people's data). The sheet and the change page mark a `real` branch "production data,
    unmasked", and the settings say on each such resource how not to (on the masked three once
    its columns were looked at and nothing is masked) (live: bucket, Redis and stream `real`, the masked three `masked`, queue and tasks
    `none`).
- **Queues branch without what moves messages in.** Shovels and federation upstreams (and the
  `federation-upstream*` keys of policies) aren't copied, so a branch can't pull production
  messages or carry the production broker's credentials.
- **A fork's head is checked where it runs.** A converge deploys only when the change's head is
  still the head it read (else it converges again on the new one), and a container starts only
  at the head that was checked.
- **Production by name, conservatively.** Any base containing `prod`, or named `prd`, `live`,
  `main` or `master`, counts as production. Changing the base re-creates the preview's secrets
  environment on the new one.
- **Data.** A branch is a child of the parent. Deleting the branch never touches the parent (the
  products' refcounts and garbage collection guarantee it, and the adapter checks parentage
  before it deletes).
- **Production secrets** are covered above.
- **Private by default.** A preview runs on branches of real data, so with `access: "link"`
  (the default) its URLs answer only to a request that carries the preview's access token.
  - The links roll hands out (`share_url`: the change, the pull request comment, the dashboard,
    `roll preview show`) carry the token as `?roll_access=…`. A request with it gets an
    `HttpOnly`, `SameSite=Lax` cookie for that preview and is redirected to the same URL without
    the token, so the token doesn't stay in the address bar or in `Referer`. Followed again by
    someone who already has the cookie, the link's token (and a share link's) is taken off the
    URL before the service gets the request, under any access: a service never reads either.
  - *Cookie names.* Every cookie of the gate's (`roll_access_<preview>`, `roll_share_<preview>`,
    `roll_visit_<preview>`, `roll_pass_<preview>`, `roll_own_<preview>`,
    `roll_flags_<preview>`, `__roll_dpl`) is named with `__Host-` over HTTPS (`Secure`,
    `Path=/`, no `Domain`), as roll apps' gate's are: every preview is under one domain, and a
    cookie another tenant's page sets on the parent domain would otherwise reach this host by the
    same name. Plain HTTP (local development) can't set a `__Host-` cookie, so there the names are
    as they are. The names from before are never read (one set from another host can't be told
    from roll's), only kept from the app until browsers drop them: people come in again by their
    link, or are signed in again.
  - *Only a navigation signs someone in.* Every way in that sets a cookie (`/__roll/pass`,
    `/__roll/visit`, the link's `?roll_access=` and a share link's `?roll_share=`) is taken only on
    a browser's own top-level navigation (`Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest:
    document`); anything else is a 403 that sets nothing, before the token is looked at. So an
    `<img>`, a script or a frame on any page of the preview domain plants nobody's share link or
    session on a reviewer. A request with no Fetch Metadata at all is taken only over plain HTTP
    (local development: browsers send it over HTTPS and to localhost); over HTTPS it's refused.
    roll apps' gate has the same rule. A client that isn't a browser opens a private preview with
    the bypass header, not a link. Someone already in (a cookie) who follows the link again gets
    the page, its token taken off the URL. A top-level navigation another site starts can still
    carry someone else's share link, as a link to it would; the reviewer sees the page they land
    on. Under team access a live roll session wins over a share link's cookie (the session is
    read first).
  - Anything else gets a 401 page. It links "through roll": the project's Previews tab with
    `?preview=<id>&go=<service>`. A person signed in to roll is sent on to the service with its
    link, so a reviewer who comes from the pull request's plain URL gets in, and the token is
    never public. `access: "public"` opens a project's previews to anyone who
    can reach the domain.
  - **Signed in to roll** (`access: "team"`, the rules' "Signed in to roll"; Vercel
    Authentication, Netlify's team access): only people signed in to roll who may open the
    project open its previews, as roll apps' sign-in-gated environments do (`visit.rs`, the same
    design and names; docs/apps/README.md, "Signing in to an environment"):
    - *Sent to sign in.* A page load with no session of the preview's own goes to
      `/dashboard/previews/visit?preview=<id>&to=<the page>` on roll's dashboard; anything else
      is a 401. The preview's host never sees roll's session cookie (another site), so the
      dashboard asks `POST /v1/previews/{id}/visit {to}` as the person for a one-use ticket (a
      minute) to the page they wanted: only for a URL at one of the preview's own service
      hosts, and only for a person's session, never a token. roll-access decides no role on
      that route (it has no row: a browser session, never a token's), so the person finds the
      previews of every project they're a member of there, and their role decides the ticket
      (`may_open`). Elsewhere a request with no role decided reaches only the projects they own;
      the ticket's route once did too, which turned away every teammate who wasn't an owner.
    - *A session of its own.* The ticket goes back to the preview's host (`/__roll/visit`),
      which trades it for a host-only `HttpOnly`, `SameSite=Lax` cookie, `roll_visit_<preview>`
      (`__Host-` over HTTPS; only on a top-level navigation, above),
      for 12 hours, and redirects to a path on the same host (no `//`, `/\` or control
      characters). The ticket's URL is the service's own (its scheme, host and port, as roll
      runs it); only the path and query come from `to`, so a crafted `to` can't send the ticket
      over plain HTTP or to another port. A ticket only opens a session on its own preview. The
      service never sees the cookie; when a browser sends several by that name (a sibling
      preview's host can set one on the parent domain), any live one lets them in. Tickets and
      sessions are kept by their SHA-256, and only while the project has team access: the write
      that keeps one reads the project's access, so a change of access can't miss it.
    - *Who.* rolld's `AccountsVisitors` (`crates/rolld/src/previews/mod.rs`) is the one place
      that says for services roll runs itself: an account that still signs in and is an admin, or
      whose role in the project now may reveal a preview there (docs/members.md: a developer
      whose environments take in `preview`, an admin or owner; never a viewer, who sees no values:
      the running app is what a share link gives, and minting one is `reveal`), through the same
      roll session that asked for the ticket. A ticket is only given to them, and each session
      asks again every 5 minutes (`visitor_recheck`, off the async workers): a roll session signed
      out, revoked or expired, an account disabled or deleted, or a member removed or made a
      viewer, is turned away at its next request after that, and its
      session is gone. Changing the project's access ends every session.
    - *The link's token lets nobody in.* The links roll hands out (`share_url`) are the plain
      URLs, as the change's and the pull request's are. A URL that still carries
      `?roll_access=` is redirected to the same URL without it, and the `roll_access_<preview>`
      cookie never reaches a service under any access. Leaving `link` gives each of the
      project's previews a new token, so going back to `link` doesn't revive the old links.
      Share links and the bypass header for CI still work.
    - *Feedback.* A session holder gets the feedback button, as a link visitor does under `link`
      ("Feedback on the preview page"): the gate marks a request it let in through roll (the
      link's cookie, or a live session; `ThroughRoll` in `runtime.rs`), and only such a request
      gets the script, the page's notes and the tag. Its note opens roll's dashboard, where the
      person is signed in and posts it as themselves (`POST /v1/code/changes/{id}/reviews`, a
      comment review roll code names by the person's handle, as every person's review). The page never holds
      a credential, so the app's own code can't post as them. A share link's visitor and a
      bypass request get no button (nobody to post as).
    - *Who opened it.* Previews run on branches of production data, so a team sees who looked
      (Vercel's deployment protection logs access too). When a ticket is traded for a session,
      the same write adds "`<handle>` opened it (signed in to roll)" to the preview's activity
      (the person's roll handle, as roll code names people): at most once a day per person (a
      new device or an ended session isn't news, and the activity keeps its last 200 lines),
      never per request. Admins who open a person's preview are listed too, as anyone who may
      open it is. It also keeps a `visits` row per person (`first_at`, `last_at`); `last_at` moves
      at each 5-minute recheck, not at each request. `GET /v1/previews/{id}/visitors` lists
      the last 8, latest first, as `[{who, last_at}]` (read access, like the activity), and
      the sheet's Activity tab shows them as "Who opened it". A share link isn't a person
      signed in: following one (`?roll_share=`) adds "a share link opened it" to the activity,
      at most once per link per day (`shares.opened_day`), under any access. The CI bypass
      header records nothing. Services on roll apps sign people in through roll apps, so they
      don't show here.
    - *Services on roll apps.* They get `access: {signed_in: true, bypass_sha256, bypass_issuers}`
      on their `pv-` environment (the issuers with each subject resolved, a fork's none), so roll apps' own sign-in flow and its own check decide (its
      `AccountsVisitors` and `/dashboard/apps/visit`: admins only today), not previews'. roll
      apps refuses `signed_in` on a node without roll's dashboard address (`web_url`), which
      fails the deploy. Share links open them as previews' own (see Share links). roll
      apps adds the feedback button for a visitor with its access cookie (`via_link` in
      `apps-control/src/public.rs`) and, on a `pv-` environment, for a person signed in to roll
      (`RollPerson`, #1151), never for one a password, an allow list or a provider let in.
    - `visit.rs::a_signed_in_person_gets_into_a_team_preview` follows a page load to the
      dashboard, a ticket only for a person, only to the preview's hosts and only on its own
      preview, its URL at the service's scheme and port whatever `to` said, the ticket used
      once, the session the app never sees (nor junk cookies by its name shutting it out), the
      link's token taken off the URL, signing out of roll and the person losing the project each
      ending it, and a new access ending it and replacing the link's token; the session holder
      getting the feedback button's script (its notes to the preview in roll's dashboard) and
      the page's notes by who left them, and nobody without a session, nor a share link or the
      bypass, getting either. It also checks that the activity names the person once per
      session and the visitors list names them, and that a share link followed twice is one line.
  - Never indexed: every response through a preview's host, the service's own and roll's 401
    alike, carries `X-Robots-Tag: noindex` (as Vercel's previews do), whatever the service
    sends, so a public preview, a share link or an earlier push's URL isn't what a search
    lands on (live: both). roll apps does the same for its preview environments and a deploy's
    own URL (#26, 3b7cd1ac5; `scripts/preview-apps.sh` checks it on the stack).
  - A scoped token without reveal on the preview gets `share_url` with `?roll_access=redacted`
    (roll MCP's catalogue, #24): CI and agents that open previews need reveal, as
    `previews_share` does; `roll preview open` under such a token lands on the 401 page and its
    way in through roll.
  - The token is 120 random bits per preview, compared in constant time.
  - The token never goes where people outside roll can read it. The change, the pull request
    comment, statuses, deployments and repo webhooks get the plain URL (which answers 401 to
    anyone without the link). The dashboard and `roll preview` hand out `share_url`.
  - The redirect only ever goes to a path on the preview's own host.
  - **Automation** (end-to-end tests in CI, Vercel's "Protection Bypass for Automation"): a
    project can have one bypass secret (`roll preview bypass <project> --rotate`, or the rules'
    Automation field). A request with it in the `x-roll-preview-bypass` header reaches any of
    the project's private previews, with no cookie or redirect. The service never sees the
    header. The secret is shown once, kept only as its SHA-256, and compared in constant time.
    Rotating it stops the old one at once. It's a roll secret (`rpb_`, checksummed), so secret
    scanning (GitHub's, roll code's landings) finds one committed to a repo, and roll revokes it
    (`Access::on_leaked`: the project's bypass is deleted, and CI gets 401s until it's rotated).
    The revoke converges every preview of the project again, as a rotation and a delete do: a
    roll apps service checks the header against its own copy of the hash (`bypass_sha256`), and a
    settled preview is deployed again only when something asks, so until then the leaked secret
    would still open it there.
    **A secret made before 2026-11-28 (#1287) has no checksum, so no scanner can find it: rotate
    it once** (`roll preview bypass <project> --rotate`, then put the new one in CI). The old one
    keeps working until then; `roll preview bypass <project>` says when the current one was made
    (`created_at`) and by whom (`made_by`).
    **It's its maker's**, as a share link is (roll secrets' rule: what a person made acts only
    at their rights now). Whoever rotates it is kept with it (the person signed in, or the
    person behind a token; nobody for the operator), and each use asks whether they may still
    open the project's previews (`Visitors::maker_reaches`: an account that still signs in, with
    a role that reveals a preview), at most once every 5 minutes: the header at previews' own
    gate, a test's snapshot, and each converge that hands the hash to roll apps. roll apps' gate
    checks the header against its own copy of the hash and asks nobody, and a settled preview
    isn't converged by itself, so every pass of the engine asks about each person-made secret
    that's due too (`Engine::tend_bypasses`): the previews roll apps serves lose it within the
    same 5 minutes and a pass. Once they may not, the secret is deleted (unless someone else
    rotated in a new one meanwhile), the activity of each of the project's previews says whose it
    was, they all converge again, and CI gets 401s until someone who may rotates it: a member
    taken off the project doesn't keep a header that opens every private preview. Only an answer
    that says they may not ends it: when roll's accounts or the project's members can't be read,
    the secret stays, the gate answers 503 ("try again") and the next use or pass asks again; a
    converge meanwhile hands roll apps the hash as it was
    (`a_bypass_secret_stays_when_its_maker_couldnt_be_looked_up`). **A secret made
    before 2026-11-29 has no maker and keeps working as the operator's** (`made_by: "operator"`)
    until it's rotated or deleted: rotate it once to tie it to a person
    (`a_signed_in_person_gets_into_a_team_preview`). A fork's preview (`trusted: false`) never opens to
    it: CI that visited one would hand the secret to the fork's code. Send the header only to the
    preview's own origin (`page.route` on the base URL, never `extraHTTPHeaders`, which a page can
    send anywhere). CI gets each preview's plain URL from the GitHub deployment
    (`deployment_status`), so the secret is the only thing it has to keep:

    ```yaml
    on: deployment_status
    jobs:
      e2e:
        if: github.event.deployment_status.state == 'success' && startsWith(github.event.deployment.environment, 'preview/')
        runs-on: ubuntu-latest
        steps:
          - uses: actions/checkout@v4
          - run: npx playwright test
            env:
              BASE_URL: ${{ github.event.deployment_status.environment_url }}
              # in a fixture: page.route(new URL(baseURL).origin + '/**', r => r.continue({
              #   headers: { ...r.request().headers(), 'x-roll-preview-bypass': process.env.ROLL_PREVIEW_BYPASS } }))
              ROLL_PREVIEW_BYPASS: ${{ secrets.ROLL_PREVIEW_BYPASS }}
    ```

    **By CI's own OIDC token instead** (Vercel's Trusted Sources): a project's rules can trust
    issuers (`bypass_issuers`), so a job opens its private previews with the short-lived token
    its CI signs for it, and nothing long-lived is kept in CI (nor in Terraform's state, where
    `roll_preview_bypass` keeps the secret). A request with a token in the `x-roll-preview-oidc`
    header gets in as one with the secret does: no cookie or redirect, the service never sees
    the header, and the team's snapshots take it too. Its own header, not `Authorization`: that
    one is the app's (a test signs in to it with its own), and the gate takes previews' headers
    off every request before the app sees it. Each rule is an `issuer` (the token's `iss`, an
    `https://` URL), an `audience` (its `aud`; `roll-previews` by default), a `subject` (its
    `sub`, or a pattern of it with `*`) and optional `claims` (roll secrets' workload identities'
    claim rules); at most 5. The token is checked by `roll-oidc`, the one verifier roll secrets'
    workload identities and roll-access's trusted machine clients use, with its rules: the
    signature against the issuer's published keys (fetched only from an issuer a rule names,
    through rolld's guarded client, and cached as roll-oidc caches them), `iss` exactly, `aud`,
    `exp` and `nbf` with 60 s of leeway, a lifetime of a day at most. The token itself is checked
    at every request and its verdict never kept, so one expires on time. A shared issuer's
    subject names one tenant (roll-oidc's rule, asked when the rules are written and again at
    every use): `repo:*` for GitHub's is a 400, since every repo's Actions sign with GitHub's
    keys. With GitHub's issuer (`https://token.actions.githubusercontent.com`) the subject can be
    left out: it's then the preview's own repo on GitHub (`repo:<its mirror>:*`), so each
    preview opens only to its own repo's jobs. A name moves when a repo or its owner is renamed,
    and someone else can then take the old one, so that default is also pinned to GitHub's ids:
    the token's `repository_id` and `repository_owner_id` must be those of the repository the
    mirror reaches, which roll code keeps when the repo is connected (and, for a link connected
    before it kept them, from GitHub's next delivery about it from the link's own installation,
    such as a push). Only a connected mirror counts: a repo whose mirror is disconnected, or
    that doesn't mirror GitHub, opens to none, and neither does one whose ids roll doesn't know
    yet; a token GitHub signed that's refused for one of those says why in the preview's
    activity, once. A fork's preview never opens to a token, as it never does to the secret, and
    no rule takes a GitHub token from a `pull_request_target` run (the base repo's workflow, started
    by anyone's pull request, a fork's too) unless its `claims` name `event_name` (`"*"` takes every
    event; `workflow_run` alike: `roll_oidc::admits`, at both gates, as roll secrets' identities and
    roll-access's machine clients). Services on
    roll apps take it at roll apps' gate: each trusted private preview's environment gets the
    rules resolved as roll's own gate resolves them (`access.bypass_issuers`: the subject, and
    under GitHub's default the two ids as exact claims, `/repository_id` and
    `/repository_owner_id`; a rule that opens nothing isn't sent), and a change to them deploys
    its services' access again.

    In the dashboard it's one switch beside the secret (the preview rules' "CI's own token":
    "GitHub Actions in this project's repos", the rule below), with "Other issuer" rows for an
    issuer URL, an audience (`roll-previews` by default), a subject and claims as `name = pattern`
    pairs; roll's word on a rule is said beside them, and the workflow's lines below are there to
    copy (`previews-api.test.ts`, "builds bypass_issuers from the GitHub switch…"). The API's
    `PUT …/settings` and Terraform's `roll_preview_settings` take the same rules.

    ```json
    { "bypass_issuers": [{ "issuer": "https://token.actions.githubusercontent.com" }] }
    ```

    ```yaml
    on: deployment_status
    permissions:
      id-token: write                 # the job may ask GitHub for its OIDC token
    jobs:
      e2e:
        if: github.event.deployment_status.state == 'success' && startsWith(github.event.deployment.environment, 'preview/')
        runs-on: ubuntu-latest
        steps:
          - uses: actions/checkout@v4
          - run: npx playwright test
            env:
              BASE_URL: ${{ github.event.deployment_status.environment_url }}
              # in a fixture, with @roll/previews: bypass(page, baseURL, { oidc: true })
    ```

    `@roll/previews`' `bypass(page, baseURL, { oidc: true })` (and `snapshot`'s and
    `bypassHeaders`' same option) asks GitHub for the job's token
    (`ACTIONS_ID_TOKEN_REQUEST_URL` with `ACTIONS_ID_TOKEN_REQUEST_TOKEN`, `audience=roll-previews`
    or `audience:`), keeps it, and asks again a minute before its `exp` (read without verifying,
    only to know when), so a suite that runs longer than a token lasts keeps getting in; outside
    GitHub Actions it sends `ROLL_PREVIEW_OIDC` (GitLab's `id_tokens:`) as it is. The token is
    never logged, nor put in an error (`packages/previews/test/index.test.ts`). Without the
    package, a step asks for it itself:

    ```sh
    ROLL_PREVIEW_OIDC=$(curl -sfH "Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
      "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=roll-previews" | jq -r .value)
    echo "::add-mask::$ROLL_PREVIEW_OIDC"   # then send it as the x-roll-preview-oidc header
    ```
    **This retires the shared secret without removing it**: the secret keeps working beside the
    rule (a request with either gets in), so a project moves CI to its token, then deletes the
    secret (`DELETE …/bypass`, `roll preview bypass <project> --off`, or Terraform's
    `roll_preview_bypass` removed). CI that can't get a token (another CI with no OIDC, a
    laptop) keeps the secret. Unlike the secret, the rule isn't anyone's to outlive: it's the
    project's, written by whoever may change its rules (as `access` is), and what a token opens
    is decided by the issuer's subject, never by who wrote it. Services on roll apps don't take
    a token yet: roll apps' gate on their `pv-` environment checks the secret's hash itself, and
    needs the rule and roll-oidc's verifier of its own first
    (`visit.rs::ci_opens_a_private_preview_with_its_oidc_token`).

  - **Webhooks** (Vercel's bypass in a query parameter, for what takes a URL and no header:
    Stripe's, GitHub's, Slack's): `POST …/webhooks {path, label}` (`roll preview webhook <id>
    /api/stripe --label Stripe`, the sheet's Webhooks) makes a URL of the preview's own, the
    first service's at `path` with `?roll_hook=<token>`, that lets requests to exactly that path
    of that service in (not another service's host, nor an earlier push's), whatever their
    method, with no cookie or redirect; the service gets the request without
    the token (the rest of the query kept). It lasts as long as the preview, until revoked; only
    its SHA-256 is kept, checked at every request, so a revoked one stops at once, and like a
    share link it acts at its maker's rights now (one who may no longer open the project's
    previews ends it; one who couldn't be looked up ends nothing, and the sender gets a 503 and
    sends again). Its token is never a share link's (a `roll_share` with it opens
    nothing), the project's bypass never comes into it, and how many requests it let in and when
    last are kept (`hits`, `last_at`). Only a private, trusted preview takes one: a fork's code
    would get what's sent to it. A service on roll apps gets them on its `pv-` environment's
    access (`webhooks: [{path, token_sha256}]`, never the token; roll apps' gate checks them the
    same way, roll apps #1198), sent again at the next converge when one is made or revoked
    (`engine.rs::a_webhook_url_reaches_roll_apps_gate`, (`runtime.rs::service_hosts_reach_their_containers`).
    Services on roll apps get the secret's SHA-256 with the link's token (`access: {token,
    bypass_sha256}`, or `{signed_in: true, bypass_sha256}` under team access); their proxy checks
    it the same way. Rotating or removing the secret makes
    every preview of the project converge again, so they get the new one.
  - **Its own services** (Vercel's OPTIONS Allowlist and the `VERCEL_AUTOMATION_BYPASS_SECRET`
    its deployments get; Railway's and Render's private networking): a preview's services are
    given each other's URLs, and those URLs are behind the gate, so a private preview's own
    front end must get through it to its own API. Until 2026-11-29 it couldn't: a page rendered
    on the server got roll's 401 page from `ROLL_PREVIEW_URL_API`, and a page's `fetch` failed
    at its preflight. A network between a preview's services isn't the way instead: on Docker
    every preview has one of its own, but on the fleet its services are separate Fargate tasks,
    a call around roll's proxy finds a sleeping
    service asleep, and the URL a service is given is the one its browser code uses too. So
    both ways go through the gate:
    - *One service calling another* sends the preview's key, `ROLL_PREVIEW_KEY`, in the
      `x-roll-preview-key` header, on every request (no cookie, no redirect):

      ```js
      await fetch(`${process.env.ROLL_PREVIEW_URL_API}/orders`, {
        headers: { "x-roll-preview-key": process.env.ROLL_PREVIEW_KEY },
      });
      ```

      The key (`rpk_…`, 128 bits) is a keyed hash of the preview's id, its rebuild count and
      whether its code is the repo's own (a key a fork's code held opens nothing once the
      preview is the repo's, nor the other way round)
      under the store's signing key, as its SMTP password and trace token are: nothing is kept,
      it opens that preview's hosts only (another preview's gate derives another), and it's
      compared in constant time. A rebuild (a deploy hook) restarts every service with a new one
      and the old one stops at once; a preview being deleted has none. It reaches a service as
      an environment value by name with the rest (never a command line), is set over any
      variable of that name the repo or the rules chose, is hidden in what the preview shows
      (logs, errors, the activity; after a restart or a move too, when the masks are read from
      the store again), and the header never reaches the service called. A replay's
      run on a copy gets none.
      **A fork's preview** gets a key only where the project lets a fork's server reach outside
      roll (`egress_forks: "open"`). Under the default (`"roll"`) it gets none and its gate takes
      none: code from outside the repo would otherwise hold something that opens its own gate
      from anywhere, so whoever wrote it could carry the key out once (a link a reviewer
      follows) and then read whatever that code can, from outside, for as long as the preview
      lives, around the egress rule. Its pages' calls from the browser still work (below).
      Either way a fork's key opens only the fork's own preview.
      **On roll apps too.** A service roll apps serves gets the same `ROLL_PREVIEW_KEY` in its
      `pv-` environment's variables (set over any of that name, sealed there like every variable
      previews sets, hidden in what the preview shows), so a service on roll's runtime and one on
      roll apps call each other with one key. roll apps' gate gets only its SHA-256, in the
      environment's `access` next to the bypass secret's: `key_sha256` (`null` when the preview has
      none, such as a fork's under `egress_forks: "roll"`, which drops the one roll apps holds),
      and `untrusted`, whether the code is from outside the repo. A request carrying the key gets
      in with no cookie and no redirect, as on the runtime. The key is in the variables' config
      fingerprint, so a rebuild's new key (or a fork's turning into the repo's own) deploys the
      environment again; the fingerprint keeps a hash of the variables, never the key.
      roll apps' gate for its `pv-` environments takes these fields since #1547 (an older roll
      apps refuses the deploy: `400 access.key_sha256 isn't a field`). Its gate does the rest as
      roll's runtime does: own-origin preflights, the hand-off between `pv-` hosts, a foreign
      `Origin`'s 403, no service worker for a fork's code and #1502's Fetch Metadata rule. Two
      rules of its own: only the operator can clear a `pv-` environment's `access` once it holds
      the key or `untrusted` (anyone else gets a 403), and a roll person's session ends on any of
      its hosts where `signed_in` is off.
      `engine.rs::a_webhook_url_reaches_roll_apps_gate`.
    - *A page's preflight.* A browser sends a CORS preflight without credentials, so no cookie
      could let one in. An `OPTIONS` with `Access-Control-Request-Method` whose `Origin` is one
      of the preview's own hosts (its services', and the earlier pushes it keeps) is answered by
      roll: 204, `Access-Control-Allow-Origin` that origin, `Allow-Credentials: true`, the method
      and headers it asked for, cached 10 minutes. It never reaches the service and never wakes
      it (anyone can send an `Origin`), so it says nothing about the app. The request it clears
      still meets the gate, and the service's own answer to that request decides what the page
      may read (`Access-Control-Allow-Origin` on it is the app's, as in production). What the
      app's own preflight would have refused (a method, a header) is not refused here. Any other
      preflight gets the gate's 401, with no CORS header. A public preview's preflights are the
      app's.
    - *The visitor's access, on every host.* The gate's cookies are host-only, and the preview
      domain is shared by every preview, so a cookie on the parent domain would be every
      preview's code's to read and set: there is none. A visitor let in on one host by a cookie
      (the link's, a share link's, a signed-in person's session) is instead handed on: their
      first page load there (a `GET` a browser says is a navigation, `Sec-Fetch-Dest: document`)
      is redirected through `/__roll/pass` (a top-level navigation only, above) on
      each of the preview's other services (at most 8) and back to the page they asked for, and
      each host sets its own cookie on the way, as if they'd come in there: the link's or the
      share link's token as the links roll hands out carry them (a share link's cookie ends with
      the link, there too), or under team access a one-use
      ticket (a minute) for the session's person and roll session, traded for a session of that
      host's own. Nobody was asked for that ticket, so its session's first request asks whether
      its person still may, then every 5 minutes like any. That session ends when the one it was
      handed on from does (the ticket carries its end), so going from host to host never makes a
      visit longer than the 12 hours its sign-in gave. A share link handed on is in the activity
      ("a share link opened it") as one followed at its first host is. Then the page's requests
      to its sibling services get in with `credentials: "include"` (a WebSocket, an image and a
      form's post need nothing; a script or a stylesheet needs the `Referer` a browser sends
      unless told not to, below), and the services never see the cookies. A cookie on the first
      host (`roll_pass_<preview>`: a hash of the way in and the services, never a token)
      remembers the round, so it happens once per link or session, and again when a service is
      added, or after 12 hours. Browsers send `Sec-Fetch-Dest` over HTTPS and on localhost only: a
      preview served over plain HTTP on another name hands nothing on, and neither does a
      request from a script that sends a pasted cookie (it may keep none of the round's, and
      would be sent round in circles). The gate's cookies are `SameSite=Lax`, which a page's
      request to a sibling carries because a preview's hosts are one site (the preview domain
      isn't a public suffix). The redirects carry `Referrer-Policy: no-referrer` and are never cached;
      `/__roll/pass` only ever sends on to one of the preview's own hosts (each looked up again
      by its name, so access never goes to a name another gate answers), a token or ticket that
      doesn't hold sets nothing, and `to` is a path on the first host (no `//`, `/\`).
      A request from one of the preview's own pages that comes without the cookie (a `fetch`
      that left `credentials` out) gets a 401 that page's code may read, saying so. A page
      that can't send credentials calls its API through its own server, with the key.
    - *Requests from another preview's pages.* Every preview is the same site, so a browser
      sends a host's `SameSite=Lax` cookie with a request that another preview's page makes:
      another tenant's code, or a fork's. So a request the gate lets in by a cookie (the link's,
      a share link's, a session's) that names where it comes from (`Origin`: a `fetch`, a form's
      post, a WebSocket) is let on only from that host itself or another of the preview's own
      hosts; from anywhere else it gets a 403, with no CORS header, and never reaches the
      service. A page load names no origin and works as before, as does anything sent with the
      key, the bypass secret or a webhook's token. `Origin: null` (a form posted under
      `Referrer-Policy: no-referrer`, which any page may set) is the host's own only when the
      browser says the request is same-origin (`Sec-Fetch-Site`).
    - *What another preview's page loads without `Origin`.* A `GET` a page makes without CORS
      (a `<script src>`, a stylesheet, an image) names no `Origin`, and arrives with the cookie
      all the same. That page can't read the answer, but an answer that is itself a script
      (JSONP, or one that sets a global) runs in it, and a stylesheet styles it. So a request the
      gate lets in by a cookie that names no `Origin` is judged by what the browser says of it:
      Fetch Metadata (`Sec-Fetch-Site`, `Sec-Fetch-Mode`, `Sec-Fetch-Dest`), which a page can
      neither set nor take off, and `Referer`, which a page can only leave out or shorten.
      - From this host itself (`Sec-Fetch-Site: same-origin`), started by a person (`none`: the
        address bar, a bookmark), or a navigation (`Sec-Fetch-Mode: navigate`: a link followed
        from anywhere, a frame): let on, as before.
      - From another host (`same-site` or `cross-site`) with a `Referer`: let on when it names
        this host or another of the preview's own hosts; a 403 from any other, whatever it asks
        for (an image too), which never reaches the service.
      - From another host without a `Referer`: a 403 when the answer would run in the page that
        asked or style it (`Sec-Fetch-Dest` is `script`, `style`, `worker`, `sharedworker`,
        `serviceworker`, `json`, `audioworklet`, `paintworklet` or `xslt`); let on otherwise (an
        image, a video, a `no-cors` fetch), since nothing of that answer is the page's to read.
      - *Why a missing `Referer` is refused.* Any page can leave `Referer` out
        (`Referrer-Policy: no-referrer`), another preview's too. A rule that refused only a
        `Referer` naming another host would stop nobody who wanted past it, so the refusal
        without one is the part that protects. Images stay let on: an app that sets `no-referrer`
        and shows a sibling service's images is common, and an image's answer isn't read.
      - *What it costs, and what an app does about it.* A preview's own page that loads a script
        or a stylesheet from another of its services *and* sends that request no `Referer`
        (`Referrer-Policy: no-referrer` or `same-origin` on the page, `referrerpolicy` or
        `rel="noreferrer"` on the tag) gets the 403 as well, in a private preview only; its words
        say what to do, and the browser's console shows them. Any of these fixes it:
        `referrerpolicy="strict-origin"` on that `<script>` or `<link>` (or a page policy that
        sends the origin: the browsers' default, `strict-origin-when-cross-origin`, does); the
        tag loaded with CORS (`crossorigin="use-credentials"`, which sends `Origin`, and the
        service answers `Access-Control-Allow-Origin` and `-Credentials` as for a `fetch`); or
        the file served from the page's own host. A page that sends its origin, which is every
        page that sets no policy, is unaffected.
      - On a project's own preview domain the project's other hosts under that domain are
        "another host" too: a page of theirs that loads something from a private preview with
        the visitor's cookie gets the 403.
      - **Not covered.**
        - A browser that sends no Fetch Metadata: Safari before 16.4, and any browser over
          plain HTTP on a name that isn't localhost. Its requests go on as before.
        - Without a `Referer`, an image, media or `no-cors` request from another preview's page
          still reaches the service with the cookie. Nothing of the answer is read (an image's
          size and how long it took are), but a `GET` that changes something is made: a service
          keeps its `GET`s safe, as it would behind any shared parent domain.
        - Navigations: another preview's page can link to this one or frame it. Framing is the
          app's to refuse (`frame-ancestors`).
      - The full fix is the preview domain on the Public Suffix List, as `vercel.app` and
        `netlify.app` are: every host is then its own site, and no cookie travels between
        previews. A request to the list is public and the operator's to make, so it isn't made
        here. A preview's own sibling hosts stop being one site then too, so the hand-off's
        cookies need looking at with it.
    - *No service worker for a fork's code.* A service worker sees its host's navigations before
      roll does, with what their URLs carry (the link's token, a share link's, a ticket through
      `/__roll/pass`). A private preview of code from outside the repo answers a request for a
      worker's script (`Service-Worker: script`, which a browser always sends and a page can't
      forge) with a 403, so its code registers none. The repo's own code may: it is the team's,
      and it holds the preview's key anyway. A public preview has no token to read.
    - A fork's preview never reaches a non-fork one, and no preview another: the key, the
      preflight's origins and the hand-off's hosts are all one preview's own.
    - **Services on roll apps** (`pv-` environments) are behind roll apps' gate, which has none
      of this yet: its `access.preflight` passes listed paths' preflights to the app and
      `access.callers` takes roll's OIDC token, neither set for a preview. Until roll apps takes
      the key's hash and the preview's origins on a `pv-` environment's access, a private
      preview's services there don't reach each other.
    - `runtime.rs::a_private_previews_services_reach_each_other`;
      `visit.rs::a_signed_in_person_gets_into_a_team_preview` (a session handed on).
  - Services on roll apps get the same token (`PUT …/environments/pv-… {access: {token}}`), and
    roll apps' waking proxy checks it the same way: the token once, then a host-only cookie,
    else 401 without waking anything.
  - roll apps' proxy asks roll previews, through its hooks, for a `pv-` environment's notes
    (`…/feedback.json`), share links, guests' notes and team snapshots, naming its own service.
    roll previews answers only for a preview it knows runs on that service (rolld's
    `services::preview_on`, the lookup a deploy makes): an environment's name alone proves
    nothing (roll apps lets only roll previews make `pv-` environments now, #1205; one a tenant
    named after another's preview before that gets no notes, no share link and no snapshot).
- **Who.** `/v1/previews` sits behind the operator token like every product's API. Scoped tokens
  (`feature/roll-mcp`) classify these routes: `GET` is `read`; create, refresh, sleep and wake are
  `write`; reset and `DELETE` are `delete`. `Store::environment_of(kind, ref)` tells the
  evaluator which preview and project a branched resource belongs to, so a "previews only" token
  reaches the branches and never the originals.

- **Share links** (Vercel's shareable links): a link for someone outside the team
  (`POST …/shares {hours}`, the sheet's Share, `roll preview share`) on a token of its own, open
  until it ends (1–720 hours) or is revoked, while the preview's own link stays as it is. Only
  the token's SHA-256 is kept, so the link is shown once. Its visitor gets a cookie for that
  preview that lasts no longer than the link, checked against the store at every request, so a
  revoked or ended link stops at once. A share visitor never gets the project's bypass. A link
  says who it's for (`label`, optional: "Acme's review"), and with `notes` its visitors get the
  feedback button as guests (Netlify's drawer and Vercel's comments for people outside the
  team): the note form asks for their name (kept in their browser) and posts from the page, to
  `POST /__roll/notes` on the preview's own host (a JSON body from its own origin, 64 KiB at
  most, the link's cookie the credential), where the note is made on the change as
  `guest:<name>` (no handle has a colon, so a guest is never mistaken for a team member), in
  the dashboard's shape with "a guest, through the share link "Acme's review"" in its line. A
  guest's words are made inert for a pull request: an `@` can't mention anyone, and no image
  or HTML renders. They're words from outside the team wherever they're read: the review is
  made with an outside origin (roll code's review tools mark it), and `GET …/notes` marks a
  guest's notes and replies `outside`, so MCP's lockdown never hands them to a model. At most 10 an hour through one link (429 after). A guest sees only the
  notes left through their link, with no Reply or Resolve (the team answers in roll, on the
  change, or in Slack); a link without `notes` gives no button, as before.
  `a_share_links_guest_leaves_notes_as_a_guest` and the runtime's link test (the guest's
  script; a note from another site's page refused).
  Where roll apps serves the preview, its proxy takes the same links on the `pv-` environment's
  host through a port of roll apps' (`integrations::PreviewShares`, rolld's
  `previews::services::Shares`): `?roll_share=` sets the same cookie, and every request asks
  previews again (`Engine::share_visit`, which previews' own proxy uses too: live, and its maker
  still reaching the project), so a revoked link stops at once there as well. A link whose maker
  couldn't be looked up stays, on either proxy: its guest gets a 503 until roll can read whether
  they still may (`a_share_link_stays_when_its_maker_couldnt_be_looked_up`). The cookie never
  reaches the app, and a guest is no visitor session of roll apps'. Guests' notes and their list
  go through the same port. `apps-control/tests/api.rs::a_previews_share_link_lets_its_guest_in_until_it_ends`.

## Cost

A preview's cost is the sum of what its branches and services use, priced with each product's
own rates (the same ones its usage page shows).

- **Sleeping**, per month: the bytes each branch owns, at its product's storage rate. Compute
  costs nothing. Nor does it cost roll's control plane much: usage is read every 5 minutes
  (`usage_every`), but a settled preview, asleep or running, goes through a whole converge (roll secrets'
  ensure, its base's links followed, every branch checked) only every hour (`settled_every`;
  well inside its environment's 24 h lease), its usage read alone in between, as Render and
  Vercel meter idle previews without waking them. Over its size cap on such a read, it converges
  to sleep there. A link added to the base reaches a sleeping preview at that hourly converge
  (rules' changes reach every preview at once). `a_settled_previews_usage_is_read_without_a_whole_converge`.
- **Active**, per hour: the services' containers (memory GiB-hours), Postgres compute units
  while connected, and Redis memory while loaded.
- **Runs**: its browsers' and jobs' containers by their GiB-hours at the same rate: screenshot
  runs (each container's own time, side by side: Chromium's, the other browsers', the stories';
  the flows' runs, one a share of a service's flows (40 checkpoints at most) and one more a share
  in each of `checks.flow_browsers`, side by side, and a second try where a flow failed on timing; a run that doesn't finish counts its whole time), another service's run, agents' runs (`try`),
  and seed, release and teardown jobs at their `memory_mb` (`run_usage`, this month's). They're
  in `month_to_date_usd`, so `max_usd_month` caps them too, and said apart as `runs_usd`.
  `a_previews_browser_runs_are_in_its_cost`.
- **roll apps services**: what roll apps billed their `pv-` environments this month (their
  builds, compute and egress at roll apps' prices, from its `…/usage` since the 1st, UTC), read
  with the branches' usage (`service_spend`). roll's runtime never runs them, so they have no
  running time here; until 2026-11-25 their whole bill was missing from `month_to_date_usd`, and
  `max_usd_month` couldn't hold a project whose previews run on roll apps.
  `a_previews_roll_apps_bill_is_in_its_cost`. A `roll.toml` service without `build` builds inside
  its own container (`run`), so its build is in its running time; its `build` is a job (above).
- Every preview shows `cost: {sleeping_usd_month, active_usd_hour, month_to_date_usd, runs_usd}`,
  and the project shows the total.

### A budget that stops spending

Vercel's spend management pauses a project's production deployments at its limit and Netlify
pauses a site at its usage limit; a paused project answers nothing until someone resumes it.
roll's is a rule beside the budget, `budget_action`:

- `"notify"` (the default) is everything `max_usd_month` did before the rule: the project is told
  at 80% and 100%, new previews wait, the running ones carry on.
- `"sleep"` also stops what's spending once the month's cost reaches the budget. With no budget
  (`max_usd_month` 0) it never happens. Any other value is a 400.

**At 100% under `"sleep"`**, the project is *held* (`budget_sleeps`, one row a project and month):

- **Its running previews go to sleep.** Each preview's services are stopped and it's `sleeping`,
  once a hold; its activity says why and what wakes it. A preview already asleep is held too. On
  roll apps its `pv-` environments are paused as over `max_bytes` (`held_down`), so a visit there
  wakes nothing.
- **Its optional runs don't start**, on any of its previews, woken or not. Optional is what a
  preview runs beside what its reviews and checks need, and nothing else:
  - the flows' replays, in Chromium and in every engine of `checks.flow_browsers`;
  - the other browsers' screenshot runs (`checks.browsers`);
  - `warm` (the services woken after a push).

  A push still takes its screenshots in Chromium (the visual review and `roll/speed` read them);
  its activity says once a head that the flows and the other browsers' runs wait. Everything else
  runs as it did, because something waits on it: the data step, seeds, releases and their
  rehearsals (`release_checks` can block a landing), builds and deploys, the health check,
  Storybook's stories and the pages in the project's modes and widths (the visual review's),
  main's code on the change's data, teardown jobs, and what a person asks for themself (`try`, a
  shell, a reset). New previews wait as `queued`, as under `"notify"`.
- **A wake is someone's who can write the project.** `POST …/wake` (the route asks for write), a
  push that runs (a fork's only once a writer approved its head), or a visit by a person signed in
  to roll whose roles write the project's previews (team access, where roll knows who visits)
  wakes it, and it's then awake as any preview is until the hold ends: the same hold never puts it
  back to sleep, and its optional runs still wait. A preview on roll apps is woken by a wake or a
  push (a visit there reaches roll apps' "Paused" page, not roll's).
- **A visitor who can't** (anyone under `link` or `public` access, a member who only reads) gets
  roll's page on the preview's host and starts nothing: "This preview is asleep. The project's
  preview budget for this month is spent, so its previews sleep until the budget is raised or the
  month ends. Someone who can write the project can wake this one from roll. Its owners and admins
  can raise the budget in the project's preview rules." A 503 as the waking page is, never the
  page of a service that failed, with no amount on it; a signed-in member also gets the way to
  its sheet. A service that's up (someone woke it) serves whoever comes and sleeps after
  `sleep_after_s` as always.

**It lifts** when the budget is raised above the month's cost or removed, the rule is `"notify"`
again, or a new month begins. The project's repos get one `budget` event with `lifted`
(`"raised"`, `"notify"` or `"month"`; `percent` is then the share spent now), each preview's
activity says so once, a visit wakes a sleeping one again, and a head whose run left the flows
and the other browsers out takes them at the same head (`budget_skipped`). Nothing is woken by
the lift itself.

**Who is told.** The project's owners and admins are mailed once a month, when the hold begins
("its previews are asleep, the month's budget is spent", with what still wakes one and how to
lift it): by their own role or a group's, to their own address, never roll's admins. A hold begun
again in the same month (the budget raised, then spent) mails nobody twice. The `budget` event at
100% carries `action` (`"sleep"`), so webhooks and automations know previews stopped; there was
no budget mail before this, only that event.

**On a fleet** the hold is one row in the shared store. The node that discovers the project
begins it (`INSERT … ON CONFLICT`, re-begun only when lifted) and lifts it (`UPDATE … WHERE
lifted_at IS NULL`), and only the write that changed the row says so, so a lift is said once
whichever node made it. Each preview is put to sleep by its holder at its converge, which reads
that row: its services stopped first and the preview's own fact (`budget_slept`: the hold's month
and start, its head, `woken`) written last, so a crash in between stops them again and its
activity says it once. A wake and the hold's sleep take turns on the holder (`budget_turns`): a
wake that answered is never undone by the sleep it raced. The runtime asks the store only on a
start (a service that's down), never for a request to a running one.

`a_spent_budget_puts_previews_to_sleep_and_stops_optional_runs_only_under_sleep`,
`raising_the_budget_lifts_a_spent_budgets_sleep`,
`runtime::tests::a_preview_asleep_for_a_spent_budget_says_so_and_starts_nothing`.

### Measured on this machine

`scripts/preview-cost.sh` runs a rolld of its own (ports 27xxx, home in `~/.cache`). It:

1. makes a project with a repo (`roll.toml` `[preview]`: `python -m http.server`, `health = "/"`, 128 MiB,
   0.25 CPU) and a Postgres project, a Redis database, a bucket, a NoSQL database, a queues
   vhost, a stream with a topic and a tasks tenant;
2. puts 20 MiB of objects and 20,000 1 KiB keys into the parents;
3. opens a change, writes 1 MiB and 1,000 keys into the preview's branches, and opens the
   preview through its link (without it: 401);
4. sets a variable of the preview's own, pushes a docs-only revision with `ignore_paths:
   ["docs/"]`, then one that touches code, and puts `[skip preview]` in the title and takes it
   out again;
5. sleeps it and lands the change.

These are the numbers from 2026-11-12 and 2026-11-13 on ai-server (36 threads, ext4, load 25–35
from other sessions, debug build). It also checks, each run: the feedback button on the page and its script, the link access (401 without it,
the bypass secret's header, a wrong secret refused), the NoSQL and Postgres masks, the service's
Postgres role, the schema diff after a migration, a pushed log line, `roll preview wait`, a
preview's own variable, a kept build and `[skip preview]`.

| What | Measured |
| --- | --- |
| Change opened → preview ready (7 branches, 1 service deployed) | 4.6–6.8 s with Postgres when its parent's compute is running (a branch of a running parent is a file-system copy under the backup API); 9.6–16.8 s when the parent has to start first; 1.2–2.1 s without Postgres |
| The bucket branch: parent's bytes / its own after writing 1 MiB / objects it sees | 20 MiB / 1 MiB / 21 |
| The Postgres branch's data directory (a full copy on ext4; the parent's: 80–94 MiB) | 62–80 MiB |
| Postgres `users.email` in the branch / in the parent (rule `email`) | `user-c58bca0f6be4@example.invalid` / `ada@example.com` |
| The service's Postgres role / reading the WAL with it | the branch's own (`br_<id>`) / permission denied |
| First request (cold start of the service's container, image cached) | 3.6–5.1 s (13.6 under the heaviest load) |
| Next request (warm) | 13–27 ms |
| The service's container while running | 12–30 MiB of 128 MiB, 0.01% CPU |
| rolld while the preview runs (its Redis branch and NoSQL database loaded) | +86 to +106 MiB RSS |
| Containers left once it sleeps | 0 |
| **Cost asleep** | **$0.0006–0.0007 a month** once idle for an hour (the Postgres branch evicted to a ~4 MB base backup; Redis $0.0006); $0.006 a month in its first idle hour (the directory) |
| **Cost running** | **$0.012 an hour**: the container's 128 MiB, $0.002; Postgres at 0.25 CU, $0.010; Redis memory |
| A preview's own variable (`roll preview env FEATURE_FLAG=on`) / `DATABASE_URL` as one | seen by the running service / refused |
| `ignore_paths: ["docs/"]`, a docs-only push, then one to `index.html` | the services keep the earlier head (`runs`) while the preview reports the new one and `roll preview wait` passes; the next push redeploys (the page shows it) |
| `[skip preview]` in the title, then without it | the preview removed, then a new one |
| After landing | every branch gone, every parent intact |

So a hundred sleeping previews of this project cost about 7 cents a month, and an hour of
someone clicking through one costs about a cent.

**Build once** (`[preview] build`), measured 2026-12-14 on ai-server (load 23–31 from other
sessions, debug build): a small Next.js app (Next 15.1, React 19, one server-rendered page, a
custom `node app.js` server) on roll's runtime over real Docker (`node:22`, 2 GiB, 2 CPUs, the
repo's package cache), each start timed from the wake to its first answer (harness
`~/.cache/rpv/bo/measure_build.rs`, through the engine's own environment; 3 runs with `build`, 2
without). With `build = "npm install && npm run build"` and `run = "node app.js"`, against the same
app with `run = "npm install && npm run build && node app.js"`:

| Start | With `build` | Without |
| --- | --- | --- |
| First start of a revision | 45.5–49.3 s (56.9 s with an empty package cache) | 30.5–30.7 s |
| Restart after a push to the same revision | 1.1–1.2 s, from the image | 28.4–29.2 s |
| Wake after the freeze window | 1.1–1.2 s, from the image | 27.2–32.7 s |

The first start pays the build once plus keeping it: `docker commit` of the app's ~530 MB layer
(`node_modules` and `.next`) took 19.3 s on its own here (making a container from the image 1.2 s,
reading its size 0.1 s). Every later start of the revision skips the install and the build. No
image was left after the previews went.

**With roll apps** (a scratch merge of `feature/roll-apps`, `wip/previews-on-apps`): a repo with
a Dockerfile as a roll apps service, plus a Redis database. Since 2026-11-13 a preview is ready
only once its deploy is live.

| What | Measured |
| --- | --- |
| Change opened → preview ready, its deploy live (a Docker build of the change's commit) | 2.3–4.0 s |
| First request through roll apps' waking proxy | 382–444 ms |
| The Redis the service reached | the preview's branch, not the parent |
| After landing | the environment gone (404), nothing left: no containers, images, volumes or networks |

**With roll secrets** (`wip/previews-on-secrets`): the service saw development's `API_KEY`, not
production's; the preview's environment was untrusted and expiring in 24.0 h; an override
dropped from the rules left it; a reference to a missing key was named in the activity; nothing
was left after landing. **With roll search** (`wip/previews-on-search`): the branch read the
parent's document, its own writes stayed in it, and it was gone after landing.

What dominates, from most to least:

- **Postgres while connected.** A compute at its minimum size.
- **The Postgres branch's local directory on ext4** in the hour before it's evicted: a full copy
  (see `## Next`). An hour after a preview's last request, with nothing running, its branches are
  told it's idle: a Postgres branch is evicted (its directory goes to object storage as a base
  backup, and the next connection restores it). That's what keeps a sleeping preview's Postgres
  cheap on ext4.
- **The service's container while it runs.**
- **A Redis branch.** It reports its loaded dataset, which includes the parent's keys.
- **Bytes the preview writes.** Everything else branches copy-on-write and pays only for those
  (streams included: a stream branch shares its parent's chunks).

**Flows on a copy** ("On a copy of its data"), measured on 2026-12-06 with `preview-cost.sh`'s
daemon (debug build, load 4–10) and its preview of all eight kinds: each brancher's calls timed
over HTTP, three rounds each (harness `~/.cache/rpv/fd-measure.py`), then a flow replayed on
main's preview for real.

| Kind | A copy (`snapshot`) | Its delete | Putting a point back (for comparison) |
| --- | --- | --- | --- |
| Postgres (its compute running) | 4.4–5.2 s: a branch with an endpoint and a role of its own | 0.8–1.0 s | 3.9–5.0 s, plus the converge around it: the services sleep, 12.8 s to ready (#897) |
| Redis | 251–258 ms | 3–9 ms | 231–247 ms (its clients disconnected) |
| NoSQL | 14–18 ms | 5–6 ms | 14–19 ms |
| Search | 54–78 ms | 27–32 ms | 167–195 ms |
| Stream | 173–211 ms | 2–4 ms | a new stream; its services deployed again |
| Bucket | 7–23 ms | 19–20 ms | none (roll storage has no put-back) |
| Queue, tasks | none: the flows run on the preview's own data, and say so | | |

Postgres is the cost, whatever the way. A schema-only Postgres branch is copied by the same call
(a branch of the branch); it wasn't timed on its own. A flows' run on a real preview (Postgres, Redis,
NoSQL, search, stream and bucket, one flow, one checkpoint): its copies made and `web@flows`
starting 9.2 s after the flow was edited (the run asked for, the copies one after another, most
of it Postgres's); the run on the copy, its cold start and its browser run, 5.7 s; the copies
deleted in 1.3 s; nothing left behind (no branch, bucket or container). The run beside it, the
preview's own pages, took 7.2 s more, 23.3 s for the screenshot in all. The flows' browser run
takes only its checkpoints (`PAGES_ONLY`: 7.7–9.6 s against 8.8–12.1 s for the same checkpoint
with the first page's checks, on a small page, in the screenshot image by hand).

### Session replay's storage

What a kept session ("Sessions kept without a note") costs at rest, measured on 2026-12-05:
`recorder.js` in headless Chromium for 65 s of use (pointer moves, scrolls, clicks adding to a
cart, typing in a form, a countdown changing the page each second), `take()` as the page sends
it, then roll's own `recording::clean` and `pack`, sealed as rolld seals (AES-256-GCM, base64;
harness in `~/.cache/rpv/sessions-cost`).

| Page | Sent | Cleaned | Packed (gzip, base64) | Sealed at rest |
| --- | --- | --- | --- | --- |
| A shop: 48 product cards, 40 KB of CSS, a cart (75 KB of HTML) | 122 KiB | 123 KiB | 27 KiB | 36 KiB |
| A long text page (370 KB of HTML: this document) | 391 KiB | 390 KiB | 164 KiB | 218 KiB |
| The frames-and-canvases check page (`~/.cache/rpv/replay-frames`) | 13 KiB | 13 KiB | 10 KiB | 13 KiB |

So an ordinary page's minute is 30–40 KiB at rest, and a preview's 50 sessions about 2 MiB. The
bounds hold whatever the pages are: 2 MiB sent a session (a near-incompressible one seals to
about 3.6 MiB, base64 twice over gzip), 50 a preview, and 64 MiB sealed a project. Sealing the
packed text adds about a third (it's base64 of base64); kept as bytes it wouldn't, which is worth
doing if sessions ever grow past these caps. Retention multiplies none of this: what's past the
project's `days` is deleted, not archived.

The pictures and fonts a replay shows from the preview's own hosts are kept beside it, once a
preview, and sealed as bytes (a third more than they are): a page's few fonts (a median one 28 KiB,
measured on 34 real sites) cost once however many of its 50 sessions show them, and its pictures
(a median one 23 KiB, a hero photo a few hundred) once each; a photo past 1 MiB is kept shrunk
to the size it was shown at, and another site's font past the recorder's budget as roll fetched
it. They're inside each recording's 2 MiB with its JSON and inside the project's 64 MiB sealed
with its sessions, each once ("Its pictures and fonts, from roll").

### Deploy hooks

A headless CMS (Contentful, Sanity, Strapi) publishes content that a static site reads at
build time, so its previews show old content until they're built again. Vercel's and Netlify's
deploy hooks are a secret URL the CMS's publish webhook calls. roll's are the same:
- **Made per project** (the rules dialog's "Deploy hooks", or `POST …/projects/{project}/hooks`)
  with a name and branch globs. The URL is shown once and kept as its SHA-256. It's a roll secret
  (`rlb_`, checksummed), so secret scanning finds a leaked one and roll revokes it.
- **Calling it** builds every active preview of those branches again at its head, with nothing
  cached: roll apps builds with `no_cache`; roll's runtime runs a service's build at each start
  anyway, so it restarts it. Each preview's activity says which hook and from what address.
- **At most once a minute per hook:** a CMS that saves often makes one rebuild, not one per save.
- **Anything but a live hook is a 404**, so the URL tells a guesser nothing.
- **It's its maker's**, as the bypass secret and a share link are: who made it is kept with it
  (`made_by` in the list), and each call asks whether they may still open the project's
  previews. Once they may not, the hook is deleted and its URL is that same 404, whoever calls
  it. When that couldn't be read, the call is a 503 that builds nothing and the hook stays. A hook
  made before 2026-11-29 has no maker and keeps working as the operator's
  (`made_by: "operator"`) until it's deleted.

The rebuild is a number on the preview, part of what each service was deployed with, so a
rebuild that's asked while a deploy is under way still runs once it's done, and converging again
builds nothing more.

### A shell, files and ports in a preview

Render's shell on a preview environment and `heroku run -a <review app>`: a login shell in a
preview's running `roll.toml` service, through the Docker Engine API (an exec with a TTY, as
roll apps' shells are), over HTTP as the dashboard's terminal drives roll apps' (a session, its
screen as server-sent events, keys and resizes posted). It runs on the preview's holder, starts
or thaws a sleeping service and keeps it awake while it's open, and the activity says who
opened it. Every route of it is `admin` (rolld's catalogue), as roll apps' shells: it runs
anything with the preview's variables and branches, so its output isn't masked. A roll apps
service's shell is roll apps' own, on its `pv-` environment: the sheet's Shell tab opens that one
for it (the project's roll apps service of that name, as Promote finds it), so every service of
a preview has its shell in the same place. A redeploy ends a shell with the
container it was in; a preview that goes ends its shells first.
`roll preview shell <preview> [--service]` makes this terminal the shell's (raw mode, its size
followed) until it exits. Files go in and out the same way (`…/files`, `roll preview cp <preview>
./seed.sql :/tmp/`, `roll preview cp <preview> :/app/out.csv .`, as `roll apps cp`: `docker cp`
in the service's container, at most 100 MiB a time, admin, said in the activity). A port it
listens on comes to a laptop the same way (`…/forward`, `roll preview forward <preview> 9229`, as
`roll apps proxy`): a relay in the service's network namespace (`--network container:`, as
screenshots join it) reaches `127.0.0.1:<port>` there whatever network the preview has, Roll-only
egress included, removed with each connection. `a_shell_in_a_previews_service_is_said_and_bounded`;
`files_go_in_and_out_of_a_previews_service_and_are_said`,
`a_forwarded_port_carries_bytes_is_said_once_and_is_bounded`; `scripts/preview-cost.sh` types into a
live preview's container through `roll preview shell` and reads its `ROLL_PREVIEW` back, puts a
file in with `roll preview cp` and brings it back, and reads the service through `roll preview
forward` (no relay left after).
An agent drives a page too (GitHub Copilot's coding agent with Playwright; roll MCP's
`previews_try` and `previews_try_screenshot`): `POST …/try` `{service?, path, steps}` loads the
service's page in a browser in its network (locked down as a screenshot is) and takes the steps,
a page state's (`click`, `type`, `choose`, `press`, `wait`; 10 at most, 15 s), stateless: nothing is held
between calls, so an agent sends the whole way to a state each time. It answers `{run, status,
step_failed?, text, errors}`: the page's status, the step that found nothing ("click #nope:
nothing matched"), its visible text after the steps (its own line breaks kept, cut at 40,000
characters) and what went wrong on the way (uncaught errors, failed requests, 20 at most), masked
as its logs are. Its picture is `GET …/try/{run}/screenshot` (`image/png`, kept 5 minutes on the
preview's holder; another preview's id gets a 404), asked for only when the text isn't enough.
From a terminal it's `roll preview try <preview> [--service web] [--out page.png] /login type
'#email' ada@example.com press Enter`: the steps are words after the path, each verb taking its
own (`type` a selector and the text, `choose` a selector and the option's place from 1, the
others one).
Two runs at a time per preview (a third is a 409), each taking one of the node's screenshot
slots; typed text is never kept or said by previews. Both are `reveal` (its clicks can change the
preview's own data). A roll apps service's runs in its instance's network on the node that runs
it, as its screenshot does (a signed hop on a fleet; a 409 where roll apps can't be joined,
Fargate). Checked in the screenshot image (a click changed "0 items" to "1 item", a missing selector named, a failed request listed)
and live in `scripts/preview-cost.sh` and, on roll apps, `scripts/preview-apps.sh`.
`an_agents_run_on_a_page_answers_what_it_showed_masked`, `a_runs_answer_is_bounded`,
`an_apps_instance_is_screenshotted_on_its_services_holder`.
A data branch can be looked at from the sheet too (Neon's Tables, Supabase's table editor): a
Postgres branch's "Tables" lists the tables its own role can read (with about how many rows), and
one's first 50 rows, cells as text cut at 200 characters (`…/data/{kind:parent}?table=`). It's
read signed in as the branch's own role (pg-control's `/query` with `app_role`, which logs in as
it on the compute), never as a superuser's session switched to the role: a view the preview's
code made can call a function that does `RESET ROLE`, and in a superuser's session that's the
superuser again, `COPY … TO PROGRAM` included (a read-only transaction doesn't stop a program).
Signed in as the role, the function runs with the role's rights only. The read is a read-only
transaction of at most 5 s with only the catalog in its path, so it sees what the preview's code
sees (masked as the preview's is), and a table is taken only from that list, its name quoted,
never run. The MCP tool `previews_tables` reads it the same way. Only a branch that's ready and masked with
today's rules, as `connect` gives (409 otherwise); another kind's is a 409 until its product has
a way to show it (connect to it with `roll preview connect`). It's `reveal` (copies of
production's data). `a_previews_data_branch_is_looked_at_from_the_sheet`,
`a_browsed_tables_name_is_quoted`, `masks_on_real_postgres_run_nothing_a_branch_planted`
(rolld, Docker), `rolls_own_superuser_sql_runs_nothing_of_the_owners` (pg-control).
A branch can be queried from the sheet too (Neon's SQL editor per branch, Supabase's): a Postgres
branch's "SQL" runs what a person types (`POST …/data/{kind:parent}/query` with `{sql}`) signed in
as the branch's own role through pg-control's `/query` (`app_role`), never the superuser, never
another branch's role, never the project's root branch. Writes are allowed: it's the preview's copy,
masked as the preview's is, so a masked column stays masked, and a reset brings the branch back.
Names resolve as the app's do (`"$user", public`). pg-control keeps the answer within a bound
(`/query`'s `bound`): 500 rows and 1 MiB of cells across its statements (the rest read and let go,
so its statements still finish as sent, `cut` saying so), and cancels it after 15 s with
Postgres's cancel request, which a `SET statement_timeout` in it doesn't outlast; the SQL is 64 KiB
at most. Postgres's own error on the SQL is a 400. The same branches as the tables' (ready and
masked with today's rules, 409 otherwise; another kind a 409; one the preview doesn't have a 404),
but a fork's preview takes none (403 "a fork's preview takes no SQL"): its branch holds what the
fork's code made (functions, triggers, rules), which a person's statements would run for it, as a
replay or a flow would (both refused there). Looking at a fork's tables stays read-only. It's
`reveal`: `…/connect` (reveal) hands over that same role's connection string already, so this is
no more than that, and a write-only grant never reads the copies. Neither the SQL nor its rows are
logged or kept; the preview's activity says who ran SQL on which kind of branch ("ada ran SQL on
its postgres branch"). The MCP tool is `previews_branch_query`.
`sql_runs_on_the_previews_own_branch_and_a_forks_takes_none`,
`a_branch_query_runs_as_the_branchs_own_role` (rolld), `preview-sql.test.tsx`
(dashboard), and pg-control's bound in `rolls_own_superuser_sql_runs_nothing_of_the_owners`.
A page can be read through roll too (Vercel MCP's `web_fetch_vercel_url`; roll MCP's
`previews_fetch`): `…/fetch?path=/checkout` (`roll preview fetch <preview> /checkout`) answers its
status, the headers worth seeing (content type, location, cache control, length), and its text up
to 256 KiB, masked as its logs are, so an agent checks the page its change touched without anyone
making a share link. It goes through the runtime's own proxy past the preview's gate (no token
asked or answered), to the preview's own service only, `GET` or `HEAD`, with no body; it's
`reveal`, as its mail is (a page can show copies of production's people). A roll apps service's
page is read through roll apps' own proxy, by its host on the node's apps listener
(`--apps-listen`; on a fleet, forwarded to wherever its instance runs), as a visitor who came in by the preview's link: its
token as the cookie roll apps' gate takes, never in the answer (live: `scripts/preview-apps.sh`).
A team-access preview's roll apps service takes only signed-in people, so it answers its 401.
`a_page_read_through_roll_passes_the_gate_bounded`.
A service can also be swapped for a process on a laptop (Signadot's local sandboxes,
Telepresence's intercepts): `roll preview swap <preview> 3000 --service web` opens
`…/swap?service=web`, a WebSocket carrying one HTTP/2 connection the laptop serves, and while
it's open every request for that service goes there instead of its container: its visitors',
and its other services' (they reach it by its URL). The laptop's process works against the
preview's data and services (`roll preview connect`, `roll preview env`) and is debugged there,
with no deploy in between. The CLI sends each request to `127.0.0.1:<port>` as that host (a dev
server's host check passes; `x-forwarded-host` keeps the preview's) and says each on stderr. The
request is the one the container would get: past the preview's gate, roll's access cookie and
bypass secret taken out. A WebSocket from the preview isn't carried (501). One laptop at a
time per service (409), on the preview's holder; it's admin (the laptop gets the preview's
visitors' requests), and the activity says who swapped it and when it was given back. Ctrl-C,
a dropped connection or the preview going gives it back to its container. A roll apps service
is served by roll apps' proxy, so it can't be swapped (409).
`a_swapped_service_is_answered_by_the_laptop_until_given_back`; `scripts/preview-cost.sh` swaps
the live preview's web for a local server, reads it through the preview's host, and reads the
container again once it's given back.

### Traces

With the project's `traces: true` (the rules dialog's Traces), a preview's `roll.toml` services get
the OpenTelemetry SDK's own variables: `OTEL_EXPORTER_OTLP_ENDPOINT` to the preview's intake on
rolld (`…/v1/previews/{id}/otlp/{token}`, its token derived from the preview's id and masked in what
it shows), `OTEL_SERVICE_NAME` the service's, traces exported and metrics and logs not (its logs are
its output already). An app with an SDK sends its spans with no setup (Vercel's preview traces, roll
apps' `traces`). Turning it on restarts the runtime's services (it's in their deploy's fingerprint).
Spans are kept on the preview's holder, in memory, its newest 20,000 for six hours, and go with the
preview: they're for looking at it now. The sheet lists recent traces under Requests, each opening
to its spans as bars on the trace's time, and above them each route's time (p50, p95) against
main's preview's same route, the clearly slower ones first and in red; `roll preview traces
[--trace <id> | --routes]`. The holder reads the slower ones (at most five, the most slower than
main first) onto the preview's record about once a minute, off the reconcile pass and a few
previews at a time, main's routes once a round and only on main's own holder (where its spans
are: elsewhere nothing is said rather than everything); only those few names are masked, each
once (`slower_routes`, kept in the store's
`runtime_facts` so any node shows them): the sheet's verdict strip says "2 routes slower than main" (opening
Requests), and the pull request's comment says it in its checks with each route's p50 and
main's, a route's name in a code span nothing in it can close. A change of which routes are slower
(not of their times, which drift with every trace) reports the preview again
(`a_route_slower_than_mains_reaches_the_record_and_the_report`).

New errors against main (Sentry's new issues in a release): every five minutes, in the same round
off the reconcile pass, the holder reads each running change's or branch's error groups of the
last hour and main's preview's (once a round, and only while main's runs on this node: otherwise
nothing is said rather than everything), compares them by service and fingerprint (the
backends' own, before previews key them), and keeps the ones main's doesn't have on the record
(`new_errors`: how many, and the most frequent five by service and title, masked and shown to
120 characters; their values are read only when that set moved). The verdict strip leads with
"2 new errors against main" (opening Errors) and the change page lists them; the pull request's
comment only counts them by service and links there (their lines can hold a branch's data, and
anyone reading the pull request reads its comment). On a public repo the change page has their
text for who can write to it; everybody else sees how many there are and in which service. The
same goes for the first page's own errors, on the page and in a public pull request's comment, and
for the values in the schema changes: a default, a check, an index's condition and an enum's labels
read `…`, names and types stay (`code-control/src/preview_readers.rs`). A repo whose host didn't
say that it's private counts as public. A change reports the preview again; an error fixed (gone from
the last hour) goes. A preview asleep keeps what it last said. An error whose line holds a
per-preview value reads as new only if it's new without them: a group main's has under another
fingerprint is the same one when their titles match with each preview's own names (its id and
slug, its branches' refs, its services' hosts) taken out.
`an_error_mains_preview_doesnt_have_reaches_the_record_and_the_report`.

Where a slower route's time went (Sentry's span comparison): for each slower route, each span
name's median time under it (a trace's spans of one name summed, so an N+1's queries are one; a
trace without the span counts as 0) here and on main's preview, and the one that grew most, by
20 ms or more, is said with it (`grew: {span, ms, main_ms}`): on `…/routes`' slower rows, the
sheet's route table ("SELECT orders +280 ms"), the record's `slower_routes`, the change page and
the pull request's comment (checked live in `scripts/preview-cost.sh`, against main's preview
running beside the change's, with `ROLL_PREVIEWS_COMPARE_EVERY=5`). Only spans this node keeps compare (main's on its holder); a roll
apps service's traces have no spans here, so its routes say no reason. On a public repo the comment,
and the change for who can't write there, say the route and its times without the span: its name
is in the app's traces, on none of its pages.
`a_slower_routes_time_is_put_on_the_span_that_grew`.

Regressions as a check (Lighthouse CI's budgets, Sentry's regression gates): with the project's
`regressions: "check"` (the rules dialog's "Regressions against main"), a change's head gets the
`roll/regressions` commit status, `pending` until the holder has compared it with main's preview at
that head (errors, and routes when the project keeps traces; main's preview asleep still
compares, held elsewhere doesn't), then failing while its preview has routes slower than main's or
errors main's doesn't have (each read is bound to the head it was read at, so a push never shows
the head before's) ("1 route slower, 2 new errors against main": counts only, a status is
public) and passing once they're gone or accepted. `regressions: "required"` also keeps it from
landing in roll (a `regressions` blocker in `Code::blockers`) until then. Someone other than the
change's author accepts them at its head (`POST …/regressions/accept`, the sheet's "Accept them";
a required rule's by a person signed in to roll, never a token or the operator's token; the
author is read for sure, and an unknown one refuses; the person is told apart from the author by
every name they go by, their roll handle and each linked GitHub login (roll accounts, which
follow a GitHub rename at the next sign-in or link; names that can't be read refuse, 500); a signed-in person must also be able to write
to the change's repo in roll code, roll code's bar for a landing decision, as GitHub's Accept is): the acceptance names what it accepted, so
anything new at the same head asks again, and nothing (or nothing compared yet) is a 409. The
status passes with who did ("Accepted by ada: …"), and a new push asks again. The blocker also
waits while the change's preview isn't compared at the change's own head. `an_error_mains_preview_doesnt_have_reaches_the_record_and_the_report`
(accepting), `code-control/tests/queue.rs` (the blocker).

Route budgets (Lighthouse CI's budgets beside its comparisons): a project's
`checks.budget.routes` (`{"GET /orders": 300}`, the rules dialog's "Route budgets", at most 50,
each 1 to 600000 ms) holds a route (a trace's root span name) to a p50 of its own over the last
hour's traces (5 traces at least). A route over it joins the record's `slower_routes` with its
`budget_ms`, whether or not main's preview is slower or there at all (a route over it stays over
until it's back under 90% of it, at that head, so one at its line doesn't flip every round), so it
counts wherever slower routes count, and with no comparison with main needed (`roll/regressions`
fails and the blocker waits on it alone, and it can be accepted; an acceptance names each budget, so
a changed budget asks again): the verdict strip (danger), the change page, the pull request's comment
("budget 300 ms"), `roll/regressions` and, required, the blocker; `…/routes` rows carry `budget_ms`
and `over_budget`, and the sheet's route table says each budget. `a_route_slower_than_mains_reaches_the_record_and_the_report`.

Repeated queries (Sentry's N+1 detection): a trace whose spans run one database statement
(`db.statement`, or the newer `db.query.text`) ten times or more says it as `repeated`
(`{statement, count}`), the statement's shape with its literals taken out (`SELECT … WHERE id = ?`,
an `IN` list as one) and masked as its names are. The trace list and the route table (`…/routes`,
a route's worst trace) tag it N+1, an opened trace says what it runs, and `roll preview traces
--routes` prints it under the route. `a_statement_run_many_times_in_a_trace_is_said_by_its_shape`.
Read back masked as
its logs are: a span's name, service, attributes and ids are its code's words (the OTLP reader
refuses ids that aren't 32 or 16 hex characters; a secret's value sent as one shows as `***`). The intake reads OTLP with roll
apps' reader (`apps_control::otlp::spans_of_request`). A roll apps service's traces are roll apps'
own: with the project's `traces` the preview's `pv-` environment gets roll apps' `traces: true` (its
own OpenTelemetry variables and intake), and the preview's list and trace reads take them from roll
apps too, masked the same way, one list for every service. `a_previews_traces_are_kept_by_its_token_and_read_masked`;
`scripts/preview-cost.sh` posts a span from inside a live preview's service to its own endpoint and
reads it back as the preview's trace.

An error group (the Errors tab, `…/errors`) whose newest sample names a trace the preview keeps (a
run of 32 hex digits on its own: `trace_id=…`, `"traceId":"…"`, a `traceparent`; most SDKs log the
request's trace id with its error) carries it as `trace`: the Errors tab shows that request's spans
under the sample, and `roll preview errors` prints its id for `roll preview traces --trace`. Only a
kept trace counts, so a hex id that's something else links nothing.

### Feedback on the preview page

Vercel Comments, Netlify's drawer: people reviewing a preview leave notes on its pages, and they
land on the change, or on the preview itself when it previews none (a branch's, main's, a Git URL
service's: "Notes on every preview", below).

- The preview's proxy adds `<script src="/__roll/feedback.js" defer>` before `</body>` of a
  page load (`Sec-Fetch-Dest: document`; not a fetch, a fragment or an iframe), only for a
  visitor who came in through roll (the preview's access cookie, or a team-access session: a
  person signed in to roll, "Access") and when the project's
  `feedback` rule is on (the default). It asks the service for the page uncompressed and adds
  the tag as the page streams (streamed rendering stays streamed, memory stays one chunk);
  the page is then `Cache-Control: private` with no `ETag`. Anything compressed, not HTML or
  not a 200 passes through untouched. The script is served from the preview's own host, so a
  `script-src 'self'` policy allows it.
- The script (no dependencies, in a shadow root) shows a small button; it picks an element,
  takes a note, and opens a small window of roll's (480 × 640, Vercel's comments posting in
  place): `/dashboard/previews/note?preview={id}&fb_draft=rdr_…`, the note's form alone. The
  address carries the note's token and nothing of the note ("A note is kept until roll has it",
  below). Posted, it closes, and the page reads its list of notes again when it has the focus
  back. The Reply and Resolve of a note it lists open the same window with that note's thread
  alone (`fb_reply`/`fb_resolve`; Vercel's threads answer in place), which closes once the note
  is resolved. On a phone's width it opens the preview's sheet in roll's dashboard in a tab instead
  (`/dashboard/projects/{project}/previews?preview={id}&fb_…`). Either opens with `noopener`, so
  the page gets no handle on roll's window, and the preview's origin never holds a roll
  credential: the person, signed in to roll there (a sign-in comes back to the form), reads the
  note and posts it (nothing is posted from the link alone).
- roll posts it as a `comment` review on the change ("**Feedback on the preview** · `/checkout`
  linked to the preview · `button.pay`", then the note), which reaches the pull request like any
  review. The page's own names are kept to one inert line each.
- **Notes on every preview.** A preview of no change gets the same button and the same notes:
  a branch's (`roll preview create --branch`), main's, and a Git URL service's per-branch
  previews (Vercel's comments and Netlify's drawer work on branch deploys too). Drafts, the
  reviewer's own requests, session replay, their own screen and roll's crops, replies, resolve,
  the page's list, the project's notes and the list's counts all work as on a change's.
  - **Kept by the preview.** With no change to post on, roll's window posts the same body as the
    preview's own note (`POST /v1/previews/{id}/notes`, as the person; a reply the same way), and
    a guest's note through a share link goes there too. They're previews' own rows (`own_notes`),
    in a review's shape (`roll_previews::notes::thread` reads both), with ids of their own
    (`pvn_…`), at most 5,000 notes and replies a preview. A change's preview keeps posting on the
    change: the route is a 409 there.
  - **Read as a change's are.** Only by those who read the preview (the page's list for the
    visitors its gate lets in, the API by the caller's grant or role), a guest's marked outside,
    and every note of a fork's preview (a Git URL service's pull request from a fork) outside
    too. They go with the preview when it's deleted, with their crops, replays and requests.
  - **What needs a change.** A work item (`…/work`, a 409), and with it the tracker sync and the
    resolve when the item closes; the pull request's comment and Slack threads (both a
    change's).
  - **Who hears of it.** Every note and reply is a `note` event on previews' feed, in the write
    that keeps it ("HTTP contract", `GET /v1/previews/events`), so roll MCP's events and its
    webhooks follow them. Mail: a new note tells the branch's last pusher, as roll code's `push`
    events said (a person's push, never an agent machine's; kept 90 days a branch), or else the
    person who made the preview (main's and discovered ones have none, nor a Git URL service's: a
    new note there tells nobody yet); a reply tells its thread and a resolve the note's author,
    and either tells whom it mentions, as on a change ("Mentions", "The whole thread" below). A
    guest is never mailed (a share link asks no address). roll code's automations
    (`slack.note`) and repo webhooks hear a change's notes only, as `review` events: a branch's
    preview's note isn't a repo's event yet (a `preview_note` event of roll code's, its thread's
    to add).
  `a_branch_previews_notes_are_its_own`, `a_note_on_a_branch_preview_reaches_someone`.
- A note is kept until roll has it. The page used to put the whole note in the address of
  roll's window and clear its form at once. A note of 4,000 characters with what happened on
  the page is about 13 KB there in an accented script and past 16 KB in Chinese or Japanese
  from about 1,800 characters, which is the dashboard's server's whole header limit: the window
  showed an error, and the reviewer's text was already gone. The note was also in the browser's
  history and in any proxy's log of addresses.
  - **Kept on the preview's host.** On Send the page posts the draft to its own host (`POST
    /__roll/draft`, JSON, from the page's own origin, the visitor's cookie the credential, as
    `/__roll/screen`; a team visitor's only, since a guest posts from the page): the page's
    path (never its query), the element's selector and place, the viewport, the note, the
    errors, failed requests and steps, and the user agent. roll answers a token (`rdr_…`), and
    roll's window opens with `fb_draft=<token>` (beside `fb_screen`, `fb_through` and
    `fb_recording`, tokens too).
  - **Bounded.** The body is read no further than 64 KiB (413 past it). A note is 1 to 4,000
    characters as the form counts them (UTF-16 units), and one past that is a 400, never cut.
    The page's own names and lines are cut to what roll's window shows of them: a path of 2,000
    characters, a selector of 300, 5 errors and 5 failed requests, 20 steps, 200 characters
    each. Anything that isn't that shape is a 400.
  - **Sealed, and for half an hour.** With the deployment key, bound to its preview and its
    row. At most 20 wait per visit (the oldest go; counted as every upload is, "Counted"
    below), each for half an hour. With no key nothing is kept, the page's script is told so, and the note rides in the address as it did
    (`fb_path`, `fb_selector`, `fb_note`…).
  - **Read in roll.** roll's window reads the draft by its token (`GET …/drafts/{draft}`), as a
    person signed in who may open the preview, as often as it asks: a reload or a sign-in on
    the way loses nothing. The preview's own host never answers a draft's words.
  - **Claimed once, by its note.** The person reads the note in roll's window and posts it
    with their own click and their own session, as before. The window then says which note the
    draft became (`POST …/notes/{note}/draft`, the note's own author only). A token is taken
    once: the draft's words are deleted (the note has them), and what stays until its half hour
    ends is that it was posted.
  - **The form clears only then.** With `noopener` the page has no handle on roll's window, so
    it asks its own host (`GET /__roll/draft?draft=`, `{posted}`; every 2 s while the form is
    open, and when the page has the focus back). Until roll says the note was posted, the form
    keeps the text and says "Post it in roll's window. Your note stays here until roll has it."
    A window the browser blocked, a sign-in that failed and a window closed too soon lose
    nothing: Send becomes "Open roll again", which opens the same draft on that click (an
    edited note is kept as a new draft). A draft roll didn't post in half an hour says so, and
    the text is still there to send again.
  - **A fork's preview** keeps drafts too. A draft is what the page's code says (it shares the
    button's realm), so roll's window reads it as it read the address: text to show and cut to
    one inert line each, marked outside (`outside`, `X-Roll-Outside`), never anything to
    follow. The page's code still posts nothing as the reviewer: a draft is only words waiting,
    and the note is posted from roll's window by the person's click, with a credential the
    preview's origin never holds.
  - **Not on roll apps' hosts.** Their proxy keeps no drafts, so a note from a page it serves
    still rides in the address.
  - No MCP tool: a draft is a person's unposted words for roll's own window.
  `a_note_waits_on_the_previews_host_until_roll_has_it`, `preview-note.test.tsx`.
- A note carries what went wrong on the page (Netlify's drawer, Jam): the script sends the page's
  uncaught errors and rejected promises since it loaded, and the requests answered 400 or more,
  as the browser's own resource timings tell them (earlier ones too, before it loaded; roll's own
  `/__roll/` ones left out), each a path and a status, never a query. At most 5 of each, each cut
  to 200 characters, plus the browser (`Chrome 131 on macOS`, from the user agent). Nothing of
  the page's is wrapped (`console`, `fetch`), so its devtools stay its own, and a
  `console.error` the page catches isn't sent. The browser goes on the note's `<sub>` line.
  Errors and requests go in a folded "On the page: 1 error, 2 failed requests" block after it,
  so `roll_previews::notes` never reads them as the note. They go only if the person keeps them:
  the form in roll lists them, with a box to leave them out (a page's own words can hold what a
  public pull request shouldn't).
- The button also lists what's been said about the page already (Vercel's comment pins): the
  proxy answers `/__roll/feedback.json?path=…` for the same visitors only (link access or a
  team session, through roll), from the change's feedback reviews (`roll_previews::notes` reads back the shape the
  dashboard posts and nothing else; dismissed ones don't show), the latest 50. Each note says
  who and when, and outlines its element on hover; all of it is text, never HTML.
- A preview's own services get roll's word for a cloud (Vercel's OIDC federation; roll apps'
  `pv-` services have their own, "Instances' identity"): with `oidc_audiences` (clouds' relying
  parties, `sts.amazonaws.com`, a GCP pool provider; at most 5), each `roll.toml` service of a
  trusted preview gets `ROLL_OIDC_URL` (an address of its own on roll, derived from the preview,
  the service and the store's key, masked in what the preview shows) and `ROLL_OIDC_AUDIENCE` (the
  first). A `GET` (`?aud=` one of the list; the first when not given) answers `{token, expires_at}`:
  roll secrets' issuer's token, an hour long, `sub = roll-previews:<project>:<preview>:<service>`,
  with `project`, `preview_id`, `service`, `environment` (`pv-<id>`) and `preview: true` among its
  claims, so a trust written for an app's subject never matches it. An audience the rules don't
  name is a 403, an address that isn't one a 404; a token is answered again for a minute per
  service and audience, and masked in the preview's output once issued. roll secrets refuses a
  fork's preview itself (from its environment's own `trusted`), and rolld asks that the project
  stands for the service's repo. A cloud trusts one preview's service by its `sub`; trusting a
  service across a project's previews (`roll-previews:<project>:*:<service>` as a condition) is the
  customer's call, and roll writes no such trust. `oidc_audiences` is a person's rule (roll MCP
  doesn't set it). `a_previews_service_gets_roll_s_word_for_a_named_cloud_only`.
- The toolbar's **Main** opens the page the reviewer is on (its path and query) on main's preview
  of the same service, in a new tab (Vercel's deployment switcher), to see how it looks there:
  `GET /__roll/main?path=` on the preview's own host answers `{url}`, for a team visitor only (a
  share link's guest has no main to see), or 404 when main's preview doesn't run that service (the
  button then says "No main preview"); a path that isn't one on that host (`//…`) is none. The
  script reads whether it's served by roll previews (`__ROLL_MAIN__`: `false` on roll apps' hosts,
  whose pages keep the button hidden and never send it to the app).
- The toolbar's **Review** shows the page the reviewer is on against main's preview, without going
  back to roll's sheet (Vercel's toolbar, Chromatic's UI Review). It lists each of the page's
  entries in the change's visual review: the first page at `/` with its widths, modes and
  browsers; another page by its path (`svc:/path` on another service); a state by the page it
  starts on. For each entry it shows:
  - its share of pixels changed against main's, and who accepted or refused it at this head;
  - the accessibility, console, link and SEO problems it has that main's page doesn't, with the
    page's own examples (the record's `page_health`, `page_a11y`, `page_links` and each page's
    `against`: masked and cut as the sheet shows them);
  - main's picture, this push's, and where they differ.

  A problem that names an element is shown on the page itself (the Vercel toolbar's accessibility
  audit):
  - **Which ones.** An accessibility kind's first element, by the selector the screenshot run
    kept for it (`problems.a11y[].selector`), and a broken link, by its path among the page's own
    links. A console error names no element, and stays a line of text.
  - **How.** Hovering or focusing its line outlines the element and brings it into view when it's
    out of it. A click keeps the outline (and centres the element) until the next click, the
    panel closing, or the page changing. The outline is in the accent, fades in 200 ms and follows
    the element as the page scrolls. With reduced motion it's there at once and the page jumps
    instead of gliding. An element that isn't on the page as it is now (another width's or
    state's, or one since removed) says so on its line.
  - **What's trusted.** The selector is roll's own: the screenshot run writes it in its isolated
    world from ids, tag names, two classes and places (letters, digits, `_` and `-` only; four
    levels up, or as far as it takes to find that element first; nothing past 200 characters),
    it's masked with the rest of the report (one that masking changed is dropped), and
    `review.json` answers only one that passes the note crop's check (no braces, `<`, `;`,
    backslashes or comments). The page side gives it to `querySelector` and compares a path with
    its links' own: nothing of the answer runs or becomes markup.
  - **A fork's preview** works the same: the outline reads only the page's own DOM, and the
    answer holds only that page's facts.

  The button reads `Review · 2.4% · 2 new` once the page differs or adds problems. `GET /__roll/review.json?path=` on the
  preview's own host answers it, and `GET /__roll/review.png?page=&pic=after|before|diff` serves
  the pictures behind the same gate. Main's screenshots open only for signed-in sessions, so these
  aren't the sheet's public signed links. Both are for a team visitor only, as Main is: someone in
  through the link's cookie or a team session. A share link's guest, the CI bypass, a public
  preview's visitor and another preview's visitor get a 404 or 401, and the request never reaches
  the app. At most 12 entries per page, each with at most 10 accessibility kinds and 5 broken
  links. A fork's preview gets its own picture only: its page script reads whatever this answers,
  and main's pictures are main's data. **Accept in roll** opens roll's sheet at that page
  (`?fb_page=<page>`), where the signed-in person accepts it with "Accept this page", as Resolve
  does. The page only opens a link, so the page's own script can't accept for anyone.
  `the_toolbar_shows_the_pages_own_review`.
- The toolbar's **Sign off** says how many of the people asked have signed off on the preview at
  this head, and opens roll's sheet to sign off ("A sign-off from the people you name").
- A reviewer sets the project's feature flags for their own view (Vercel's Flags Explorer): with
  `flags` (`[{name, options}]`, at most 20, each name and option 1-60 letters, digits, `-`, `_` or
  `.`), the page's toolbar gets "Flags": each flag a choice (the app's own, or one of its
  options), applied to this browser only by reloading with a cookie of that preview's own
  (`roll_flags_<preview>`, `__Host-` over HTTPS, so another preview's page can't set it). The preview's
  proxy turns it into the header the services read, `x-roll-flags: new-checkout=on,theme=dark`,
  only what the project's rule names with one of its options; the cookie never reaches the
  services, and an `x-roll-flags` a visitor sends is dropped. The app reads the header where it
  decides a flag (a flags SDK's override hook); a visitor without the toolbar gets the app's own
  choices. roll MCP's `previews_set_rules` takes `flags` (an agent that adds a flag to the code
  offers it on the toolbar too). `a_reviewers_flags_reach_the_service_as_a_header`.
- A note says what the reviewer did before it (Jam's user actions, the light part of Netlify's
  recordings): the page's script keeps the last 20 clicks (by a selector), inputs ("type 11
  characters in #coupon": how many, never what), choices ("choose option 2 in select#size": the
  option's place, never its words), form submits, Enter and Escape, and page
  changes (the address looked at twice a second; none of the page's own functions wrapped), each
  with how long before the note; roll's own toolbar and the element picked for the note aren't
  steps. They go with the errors and requests in the note's folded "On the page" block ("What
  they did:", numbered), only if the person keeps them (`fb_steps`; checked in Chromium). The
  page's toolbar is also driven in a browser by `scripts/preview-cost.sh` (in through the
  preview's link, an element picked, a note posted): #861's Flags form came before the note's in
  the toolbar's markup and the note's lookup took it, so picking an element opened the wrong
  form until this fixed it (`form.card`).
- A note carries its reviewer's own requests through roll (Jam's backend logs, Sentry's session
  context): the server's side of what they saw. The preview's proxy already keeps each request
  it serves (the request log: service, method, path, status, ms); for a visitor who has the
  button it also keeps whose it was, as the hash of a random id of their visit. That id is a
  cookie of the preview's own host (`roll_own_<preview>`, HttpOnly, for the browser's session,
  set with their first page load and never sent on to the app), and says nothing of the person:
  no address, no user agent, no sign-in. Only the hash is kept, in memory, beside the line.
  When the note's form opens, the page's button asks its own host (`POST /__roll/requests`,
  from the page's own origin only): roll keeps that visit's requests of the last 2 minutes (at
  most 50, newest first; taken then, so time spent writing doesn't push them out) for half an
  hour under a one-use token (`rrq_…`), and answers the token and how many, never the lines.
  The form offers "Attach my last 12 requests through roll", ticked. A guest's note carries the
  token (`through`); for the team the page hands it to roll's window (`fb_through`), which posts
  the note and then attaches them (`POST …/notes/{note}/requests`, the note's own author only,
  once a note). `GET …/notes` lists them with the note (`requests`), and the note's thread on the
  sheet shows them under it, failed ones counted. Each line is a method (one that isn't HTTP's
  own is `OTHER`), a path (never the query), a status and ms, with paths masked as the request
  log's are, when kept and again when read.
  With the project's `traces`, a line names its trace and opens its spans on the sheet: the
  proxy reads the trace a request's `traceparent` names, or starts one and says it to the
  service in a `traceparent` whose parent is roll's own (`726f6c6c70726f78`; the intake takes it
  off, so the service's span stays the trace's root). A note's line names a trace only while the
  preview keeps it, so a service that sent no spans links nothing.
  A guest's note's lines are marked outside like the rest of their note. On a fork's preview
  every note's are: its page's code chooses the paths its reviewer's browser asks for, so they're
  its words (MCP's lockdown withholds them). Lines are those of the node that answered the
  requests; services on roll apps keep their own log, so their pages' notes carry none.
  `visit.rs::a_signed_in_person_gets_into_a_team_preview`.
- A note or an error becomes a fix to make (Vercel Comments' "Create issue", Netlify's drawer):
  the note's sheet (opened from its Reply or Resolve) and each error group on the sheet's Errors
  tab have "Make a work item", where roll's agents claim work too. A note's is made by roll
  (`POST …/notes/{note}/work`, `roll preview notes <id> --work <note>`): on a repo mirrored to
  GitHub, a team member's note opens an issue there, by roll's App (Marker.io's and Jam's notes
  to GitHub Issues), made the repo's work item at once (GitHub's `issues` webhook finds it), by
  roll's own number, as the team's words (an issue roll's App opened is never someone outside
  the team's, whatever GitHub says of its bot);
  where the owner has Linear connected and a Linear team's issues are set to the repo (the Linear
  card's team → repo setting), a team member's note opens an issue in that team instead, as the
  owner's connection, and that issue is the note's work item (`source: "linear#<Linear's issue
  id>"`; roll code keeps the issue by Linear's id, `note_issues`): a team that names its Linear
  team for a repo tracks its work there, mirrored to GitHub or not. Asked again, the same issue
  (its id is made from the note's words);
  elsewhere, and always for a guest's note (its words are never published to GitHub, and stay
  marked as outside the team's), a work item in the change's repo,
  titled by the note's first line, its body the note with its page, element and link, labelled
  `preview-feedback`, once a note (kept, shown with the note as `work`), and the note gets a
  reply naming it. A guest's note (a share link's) makes an item marked as someone outside the
  team's words, so MCP's lockdown withholds them from an agent that claims it; made from the
  browser as the person, it wasn't. It's roll code's resource, so the caller must write the
  repo's code too (their grant asked inside the request) (`engine.rs::a_note_becomes_a_work_item_once`). An error's
  item is made in the preview's repo as the person looking (roll code's `POST …/work`; someone
  without write on the repo gets its refusal). It takes its service
  and title, and its sample as the preview shows it (masked), in a block nothing in it can close,
  labelled `preview-error` (`lib/preview-work.ts`).
- A note resolves itself when its fix lands (Marker.io's and Jam's two-way sync with their
  trackers): once its work item is done or closed in roll (a change that fixes it landing, or a
  writer closing it), or its GitHub issue is closed by someone GitHub says can push (the `issues`
  webhook's `closed`, its sender's collaborator permission admin, maintain or write: an
  `OWNER`, `MEMBER` or `COLLABORATOR`), or its Linear issue is completed or cancelled in the
  owner's workspace (Linear's `Issue` webhook, checked as every Linear delivery is: its
  `Linear-Signature` and the one-minute window; the delivery's own write finishes the work
  item), roll resolves the note, says "Resolved by roll: work item
  #N closed." (or "GitHub issue #N", "Linear issue ENG-12") as the note's reply on the change, by roll itself, never a
  person, and the pull request's comment and the sheet stop listing it. Only the item made from
  the note counts, matched by the number previews keeps for it (never by text), and only an issue
  roll's App opened, or one roll made in Linear for the note (matched by Linear's own id for it:
  another issue with the note's title or identifier moves nothing); a close GitHub can't vouch for (a triager, someone without access) leaves
  the note open, and no one's words resolve one: a close only counts when the platform says the
  issue reached a done state. Roll code keeps who closed it with the issue's
  close (`issue-closed:` marks: a later edit keeps it); previews reads that state when roll code
  says the item finished (`Engine::tend_fixed_notes`: a `work` event of an item done or closed
  names it, and the next pass, on the node that heard it, reads only the notes of the items
  named), resolves each note once and says it once. The leader also reads every unresolved
  note's item every three minutes, and at once when its event feed lagged, so an event nobody
  heard costs three minutes, never the resolve. Either read is one query for the notes and one
  batched call for their items (`Source::works_closed`, roll code's `Code::works_closed_by_team`:
  three queries for each 200 items), and a pass with no such event and no sweep due reads
  nothing. A reopen leaves the
  note resolved (in Linear too: the work item goes back to open, the note stays as it is).
  `a_notes_issue_closed_by_the_team_resolves_it`, `a_notes_linear_issue_completed_resolves_it_once`,
  `a_note_becomes_a_work_item_once`.
- Jira, both ways, through automations (docs/code/automations.md, "Jira"; roll holds no Jira
  connection). The gallery's "Preview notes as Jira issues" makes the issue and keeps which one
  it is: its `jira.track` step takes what Jira answered the create with and keeps the issue's
  own id and its site with the note, and the note gets the reply "Sent to Jira as PROJ-7". The
  gallery's "Resolve preview notes when Jira says done" is an automation with a webhook: the
  team's Jira admin adds a webhook for issue updates to its URL, with the automation's secret as
  the webhook's. Jira Cloud signs each delivery with that secret (`X-Hub-Signature`, checked
  before anything is read) and names it (`X-Atlassian-Webhook-Identifier`, recorded before the
  202, so a retry runs nothing twice). The automation's `jira.note_done` step reads the delivery
  as Jira sent it: when the issue is one kept for a note and its status is in Jira's done
  category, roll resolves the note as roll, once, saying "Resolved by roll: Jira issue PROJ-7
  done." (`Engine::tend_tracked_notes`: on the node the delivery reached at its next pass, else
  the leader's sweep, three minutes at most). Only an issue kept for a note counts, by Jira's id
  and site; a status named "Done" in another category, a delivery with a bad signature, and a
  run of that automation made by hand (someone's words, not Jira's) resolve nothing. A reopen in
  Jira leaves the note resolved. `a_notes_jira_issue_done_resolves_it`.
  Asana is one-way: its webhooks need a handshake roll doesn't answer, and Jira Data Center's
  aren't signed.
- A note is resolved from the page too (Vercel Comments): its Resolve opens roll
  (`?fb_resolve=<review id>`), where the sheet shows the note and anyone on the project resolves
  it (`POST …/notes/{review}/resolve`, kept by previews: roll code's comment reviews aren't
  dismissed; from a terminal `roll preview notes` lists the open ones and `--resolve <id>`
  resolves one), so the button stops listing it. The page holds no credential for this either
  (live: a resolved note folds away).
- **Open notes can hold a change** (Vercel's check for unresolved comments): the project's
  `notes` rule. `off` (the default) only lists them; `check` posts `roll/notes` on the change's
  head, pending while any note on its preview is open ("2 open notes (1 from outside the team) on
  the preview: resolve them there") and passing once every one is resolved, for GitHub's branch
  protection; `required` also keeps the change from landing in roll (a `notes` blocker in
  `Code::blockers`, from the project's rule, never the change's) until then. Every open note
  counts, the team's and guests' alike, with a reply or not; those from outside the team (a share
  link's guest, any note on a fork's preview) are counted as such in the status and the blocker,
  counts only (a status is public). The count moves when a note is said, answered or resolved
  (roll's Resolve, a work item or a tracker's issue closing it): the preview reports again then,
  with no poll (`PreviewEnvironment.open_notes`: `{required, open, outside}`). A note left on a
  preview of no change holds nothing. `open_notes_hold_a_change_until_they_are_resolved`.
- A note shows what it's about (Vercel's comments carry a picture): the next screenshot run of
  the change's preview crops each open note's element from its page by its selector, in the
  screenshot's own container at the desktop width (scrolled into view, a 24 px margin, at most
  1280 by 800). The visitor's browser runs no capture code, so the page's code can't forge the
  picture, and a selector roll refuses (`selector_ok`) is never sent. At most 10 notes a run,
  each picture at most 512 KiB, 50 kept a preview; a note already cropped isn't asked again, and
  one whose element isn't on the page has none. `GET …/notes/{note}/crop` serves it, the notes
  list says `crop`, and the sheet shows it with the note, as does the change page's review
  timeline in roll (beside the note's review).
  `a_notes_element_is_cropped_by_the_next_screenshot`.
  As its reviewer saw it (Jam's recordings, without trusting the reviewer's browser): a note
  says the reviewer's viewport and their last steps (#879), so roll's browser takes it at that
  viewport (a phone's emulated as one) after taking their clicks again (checking a box is one),
  their typing (as many `x`s as they typed: the button keeps how many characters, never what),
  their choices in a list (the button says the option's place, "choose option 2 in
  select#size", never its words) and Enter or Escape, from their last page change on, the last
  10, 10 s at most. Roll's own browser
  does it, so the page's code still can't forge the picture. The crop says how it was taken
  (`crop_as` in the notes list, `X-Roll-Crop-As` on the picture: "390x844, after 2 steps";
  the sheet's "As they saw it"). In their browser's engine too (the note's "Safari 18 on iOS"):
  every browser on iOS is WebKit at a phone's size, Safari elsewhere WebKit, Firefox Firefox;
  those crops go to the other browsers' run (`browsers.js`, Playwright; it runs for them even
  without `checks.browsers`), the same viewport and steps, a 512 KiB picture at most, only for
  a note asked; the label names the engine ("WebKit, 390x844, after 1 step"). Chromium's run
  takes the rest. `a_note_says_how_its_reviewer_saw_the_page`; live, a Safari-on-iOS note after
  a click, cropped in WebKit.
- What the reviewer saw, from their own browser (Jam's and Marker.io's screenshots): the note
  form's "Attach my screen" asks the browser for this tab (`getDisplayMedia`,
  `preferCurrentTab`), only on that click, never on its own. One frame is drawn to a canvas
  with roll's card and buttons hidden (the picked element's outline stays), the capture stops
  at once, and the frame is scaled to at most 1600 px a side and sent as WebP (JPEG where the
  browser can't) to `POST /__roll/screen` on the preview's own host (from its own origin, the
  visitor's cookie the credential, as `/__roll/notes`). A browser that refuses, or a reviewer
  who says no, leaves the note as it was: it still posts. roll reads the picture by its own
  bytes, never by its type: a PNG, JPEG or WebP of at most 1 MiB and 1600 by 1600, decoded whole,
  or a 400 (413 past 1 MiB). It waits half an hour for its note (20 at most per visit: one
  visitor's never pushes out another's; a guest's only while their link's 10 notes an hour aren't
  spent, 429 after) under a one-use token (what a page sends is counted, below): a guest's note carries it (`screen`) and keeps it as theirs;
  for the team the page hands it to roll's window (`fb_screen`), which posts the note and then
  attaches it (`POST …/notes/{note}/screen`, the note's own author only). It's kept as the
  note's picture, in the crop's place (`GET …/notes/{note}/crop` with its own type and
  `X-Roll-Crop-Own: true`; `crop_own` in the notes list), so the next screenshot run doesn't
  crop that note, and a crop it was already taking never replaces it. The sheet's note, its
  thread and the change's review show it as "Their own screen", and a public preview's pull
  request comment links it as the crop's, except a guest's (or another outside reader's): the
  pull request shows no image of theirs, as their words have none, and their picture is marked
  outside (`X-Roll-Outside`) like the rest of their note. The page's code can draw what it
  likes on its own tab, so this is the reviewer's view, not roll's proof of the page.
  Only on a trusted preview. The capture runs in the page (roll's script shares its realm), so
  on a fork's preview the fork's code could wrap `getDisplayMedia` to ask for the whole monitor
  and keep the frames, or send a picture of its own to `/__roll/screen` and pass its token as
  the reviewer's. So a fork's preview (`trusted: false`) has no "Attach my screen", and roll
  refuses it whatever the page does: `POST /__roll/screen` answers 403, `POST
  …/notes/{note}/screen` answers 403, and a guest's note is posted without the picture its
  `screen` names. Nor on a roll apps service's pages, where `/__roll/screen` isn't roll's to
  answer: the button is offered only where roll previews' own proxy serves the script.
  `a_reviewers_own_screen_is_kept_with_their_note`.
- A note keeps a session replay (Jam's and Marker.io's recordings, Vercel's comments): what its
  reviewer's page looked like and what they did on it in about the minute before the note, to
  watch in roll.
  - **Recorded on the page**, by roll's own recorder (`recorder.js`, no library, put into the
    button's script): one full snapshot of the DOM, then its mutations, scrolls, pointer moves
    (one each 80 ms at most), clicks and viewport changes. It keeps two segments in memory, each
    starting with a snapshot: a new one starts after 30 s of activity or 640 KiB of events, and
    the one before the last goes, so a recording is about the last minute and 2 MiB at most. A
    page whose snapshot alone is past 1.25 MiB isn't recorded (one that is with its fonts is
    recorded without them).
  - **Never what a person typed.** An input's, a textarea's and an editable region's value is as
    many dots (64 at most); a select's options and anything under `[data-roll-mask]` too, with
    what such a region says of itself (`alt`, `title`, `aria-label`) and no picture of its own.
    A password field's value is never read at all, not for its length, and a field that was
    ever one stays one (a "show password" switch). A button's label stays.
  - **Nothing that runs, nothing of roll's.** No `<script>` or `<noscript>`, no `on…` handler,
    no `javascript:` URL, no `srcdoc`, and none of roll's toolbar.
  - **Styles and fonts go with the recording**, so a replay loads no stylesheet and no font: it
    plays under the dashboard's own policy (`style-src 'self' 'unsafe-inline'`, `font-src 'self'
    data:`, which its `about:srcdoc` frame inherits), and a preview that's asleep, private or
    deleted plays styled. Every stylesheet is a `<style>` of its rules (a `<link>`'s too; no
    `<link>` is kept), with its `@import`s' rules in their place (in `@media`, `@supports` or
    `@layer` as imported), its relative URLs made whole, and a `<style>`'s changed text sent
    again as its rules. Another host's stylesheet the page can't read is fetched where that host
    allows it (CORS, no cookies), or recorded as skipped (`data-roll-skipped="unreadable"`). A
    `@font-face` of a family the page has loaded a face of keeps the first font it names, and
    its `local()` ones: the page's own origin's by its URL, made whole, which roll keeps itself
    ("Its pictures and fonts, from roll", below); another host's as a `data:` URL where the
    recorder can read it (fetched once a page, Latin faces first, while its budget lasts), or by
    its URL when it can't (that host doesn't allow it, or it's past the budget), which roll
    keeps: from the preview's own host when it's one of the preview's (a `cdn` service's), or
    fetched from that site when the recording is kept when it's another site's `https:` URL
    (LogRocket and PostHog keep those too). An `http:` one of another site is left out (`none`),
    so its text plays in a system font and the player says so. A `data:` font the recorder can't
    keep (not a font, or the snapshot too big with it) is left out too, and the `<style>` says so
    (`data-roll-dropped="2 fonts"`). A face
    of a family the page hasn't loaded keeps only its `local()` ones: nothing shows in it.
    Budgets, inside the 2 MiB: CSS 256 KiB a stylesheet with its imports and 384 KiB a snapshot
    (past either: `data-roll-skipped="too big"`); `data:` fonts 96 KiB each and 256 KiB in all
    (about a third more as base64; a font past them goes by its URL, which roll fetches itself,
    up to 384 KiB). The first snapshot waits for the fonts, 3 s at most; a
    stylesheet added later is sent once it and its fonts have loaded.
  - **Rules added through the CSS object model** (a styled-components or Emotion app in
    production adds its rules with `insertRule`, which no DOM mutation shows; rrweb's,
    PostHog's and LogRocket's recorders hear them too): the recorder wraps `CSSStyleSheet`'s
    `insertRule`, `deleteRule`, `addRule`, `removeRule`, `replace` and `replaceSync` and
    `CSSGroupingRule`'s `insertRule` and `deleteRule` (each calls the page's own and marks its
    sheet changed, the top one for an import's; put back when the recorder stops), and sends a
    changed sheet again, whole, as its `<style>`'s text, half a second after at most and at once
    when a note takes the recording. The player swaps it in at that moment, so a route a
    reviewer opened plays styled. Within the same budgets: a sheet past them keeps the text it
    had and says so (`data-roll-skipped`). `document.adoptedStyleSheets` are recorded as
    `<style data-roll-adopted>`s last under `<html>` (they cascade after every other sheet), made
    again when the document gets a new list (a sheet pushed to the list in place is seen at the
    next mutation or note). A declaration changed on a rule in place through
    `CSSStyleDeclaration`'s `setProperty`, `removeProperty` or `cssText` (wrapped the same way; an
    element's own `style` has no rule and isn't one) sends its sheet again too. Checked by hand in
    headless Chromium against a page that inserts rules (into a sheet and an `@media` in it) and
    adopts sheets after the snapshot; `preview-recording.test.ts` plays a sheet sent again from
    its moment on.
  - **Shadow roots** (a web component's: Lit, Stencil, Shoelace; rrweb records them too): an
    open shadow root is a node of its own under its host (`{i, p, r: 1}`), its DOM under it and
    heard by the same `MutationObserver`, its `<style>`s inline as the document's are and its
    `adoptedStyleSheets` as `<style data-roll-adopted>`s last in it, in the same budgets. A sheet
    many roots adopt (Lit and Shoelace adopt one a component class into every instance; rrweb
    sends each constructed sheet once too) has its text once, in the first root sent with it,
    counted once; every other root's `<style>` is empty and names that one
    (`data-roll-same="<id>"`), and the player copies its text into each. A change to it is sent
    once, and every copy follows. When the root with the text goes, the next root sent with the
    sheet has it; a copy whose root went keeps the text it had and is made again, naming
    whichever has it now, when the sheet changes. One attached after the snapshot is heard
    through `Element.prototype.attachShadow` (wrapped as `CSSStyleSheet` is, put back when the
    recorder stops) and sent whole at the next flush; `ShadowRoot`'s `adoptedStyleSheets` setter
    is wrapped as the document's. Scrolls, typing and a stylesheet's load in one are heard on
    the root itself (`scroll`, `change` and `load` don't leave it). Masking crosses into it: a
    masked host's words are masked in its shadow root, a node slotted into a masked region is
    masked by its slot (one walk up the composed tree, through each slot a node shows in: slots
    nested in slots cost their depth), and a field in it is dots as any other. **A closed shadow root isn't
    recorded:** the recorder shares the page's realm, so keeping one would mean holding it in a
    `WeakMap` or `Map` whose methods the page may have replaced before the recorder ran, handing
    the root to whatever script did; and a closed root is the component's say that nothing
    outside it looks in (roll's own toolbar is one). Its host plays with its light DOM only.
    Roots nested 16 deep at most, the rest cut.
  - **Same-origin frames** (rrweb, LogRocket and PostHog record them as nested documents): a
    frame whose document the page can read (its own origin's, an `about:blank` or `srcdoc` one
    it fills) is a node of its own under its `<iframe>` (`{i, p, d: 1}`), its document recorded
    as the page's is: its DOM, its stylesheets inlined, its adopted sheets, heard by the same
    `MutationObserver`, its scrolls (`{k: "scroll", id}` naming the frame's document) and its
    pointer and clicks (offset into the page's viewport), and its realm's CSSOM and
    `attachShadow` wrapped as the page's are (each frame's window has prototypes of its own).
    When the frame loads another document, the old one goes and the new one is sent whole
    (`load` heard on the frame). Masking crosses into it: a masked frame masks its whole
    document, a field in it is dots, a `[data-roll-mask]` in it masks as anywhere. A frame's
    document counts as a root against the 16 deep and the 2,000 roots. **Another origin's frame
    isn't recorded** (its document can't be read, and roll never asks its host): an empty box
    of its size, marked `data-roll-frame="other"`, which the player labels "Another site's frame:
    not recorded". Checked by hand in headless Chromium (`~/.cache/rpv/replay-frames`): a page
    with a same-origin frame (masked words, a typed field, a canvas, a scroll, a node added, a
    navigation to a second page), another origin's frame and five canvases (a chart redrawn, a masked one, a tainted one, a WebGL one, the frame's) recorded, cleaned and
    played under the dashboard's policy; nothing masked or typed in the recording, the frame's
    pages each at their moment, and nothing asked of any host while playing.
  - **Canvases** (rrweb's and PostHog's canvas recording, as periodic pictures; opt-in there and
    here): only where the project turned `replay_canvas` on (off by default, for a note's replay
    and a kept session alike), because a signature pad, a drawing or a chart of someone's data is
    theirs. Off, a canvas plays as an empty box: the page's recorder isn't asked for pictures,
    and the cleaner drops any `{k: "canvas"}` a page sends anyway, reading the rule as the
    recording is kept, never the page's word (an adversarial review, 2026-12-06: they were on for
    every recording). On, a `<canvas>` is a
    small picture of what it draws (`{k: "canvas", t, id, d}`, `d` a `data:` WebP, or PNG or
    JPEG where a browser writes no WebP), 480 px a side at most at quality 0.6 (0.35 JPEG when
    that's too big), 48 KiB each at most: sent when it changes (the recorder draws it into a
    canvas of its own once a second and sends it when it differs from the last), once a second
    at most per canvas, 16 canvases a round, 192 KiB of them a segment (so about 384 KiB a
    recording), and every canvas's again at the start of each segment, so a segment plays
    without the one before it. A canvas another origin's pictures tainted throws when read and
    is never tried again; one in a masked region (by any ancestor, across shadow roots and
    frames) is never read. A WebGL canvas that doesn't keep its drawing buffer reads as blank
    outside its frame, and a blank first picture isn't sent: it stays a box. The player shows
    the last picture each canvas had at the moment shown, as a `data:` image in its box.
  - **Sent only with the note.** The recording is taken when the note's form opens (time spent
    writing isn't in it) and stays in the page. On Send it goes to the preview's own host
    (`POST /__roll/recording`, from the page's own origin, the visitor's cookie the credential,
    as `/__roll/screen`), unless the reviewer unticks "Attach a replay of my last 48 s here".
    roll answers a one-use token (`rrc_…`), which waits half an hour for its note (5 at most
    per visit; counted, below). A guest's note carries it (`recording`); for
    the team the page hands it to roll's window (`fb_recording`), which posts the note and then
    attaches it (`POST …/notes/{note}/recording`, the note's own author only, once a note). A
    note goes without it when the upload takes over 2 s (roll's window opens on the click; a
    guest's, sent from the page itself, waits 10 s).
  - **Counted.** Whatever a page sends roll to keep for a note (a picture, a replay, its
    requests, a draft) is counted, before it's read, in one write with its count: 40 an hour
    (`notes::UPLOADS_PER_HOUR`, a note's worth of each for a share link's 10 notes) per visit
    of the team's, and per share link for all of its guests together, and 200 an hour from all of
    a preview's pages (`notes::PREVIEW_UPLOADS_PER_HOUR`), then a 429 until the hour moves on.
    A visit is only the id its own cookie names, so a page that makes up a new one for each
    upload gets past the visit's 40 but not the preview's 200: that, with half an hour's wait,
    bounds what's kept for one preview's notes (the twentieth review). What waits for a note is capped per visit (the hash of the visit's own id,
    `roll_own_<preview>`, never anything of the person), not per preview or per link, so a
    visitor sending many never pushes out another reviewer's before their note claims it. A
    request with no visit (the cookie a page load with the button gets) sends none (403).
    `visit::tests::a_notes_session_replay_is_kept_sealed_and_masked_for_its_readers`.
  - **Read as untrusted on roll.** The body is read no further than 2 MiB (413 past it), by its
    shape (anything else a 400; 20,000 events and 100,000 nodes at most), and cleaned before
    it's kept (`recording::clean`): masked again by the recorder's own rules, and everything
    active left out again, whatever the recorder did. A page's code shares the recorder's
    realm, and a fork's preview's is a stranger's. Its CSS (`<style>` text, `style=`) is read
    as a browser reads it (comments, strings, escapes: `@\69mport` is `@import`) and keeps no
    `@import`, no `expression()`, no `behavior` or `-moz-binding`, and no URL but an `https:`
    one, a `data:` image or a place in the document (`url(#id)`); in a `@font-face`, only a
    `data:` font (`font/woff2`, `woff`, `ttf`, `otf`, `sfnt`, `collection`) of 128 KiB at most,
    or a URL on one of the preview's own services' origins (made whole as a browser makes it,
    with no user or password, never a `/__roll/` path), which roll lists and keeps: another
    host's is `none`.
    A `<style>`'s text past 640 KiB is kept empty, and no `<link>` is kept
    (`recording::css`). A masked region's own `style=` keeps no picture, as its `src` (and an
    SVG `<image>`'s `xlink:href`) isn't kept either. A shadow root's nodes are read the same way, masked as its host; roots
    nested past 16 and past 2,000 from a snapshot on (with its mutations) are left out with
    everything in them, and a shadow root is an element's only (never a `<style>`'s or a
    field's) and carries nothing of its own. `data-roll-same` is kept only on a `<style>`, as it's
    made (never set later), naming a `<style>` already kept that has its own text: at most
    10,000 from a snapshot on, and 32 MiB copied in all (each copy at its sheet's size then, and
    again at each later change of the sheet). Past either a copy is an empty `<style>`, and a
    change that would pass it isn't kept. A frame's document is an `<iframe>`'s only, carries
    nothing of its own, and counts as a root (16 deep, 2,000 in all), its nodes read as the
    page's and masked as its frame. A canvas's picture is kept only for a `<canvas>` kept outside
    a masked region, only as a `data:image/png`, `jpeg` or `webp` in base64 with nothing else in
    it, 64 KiB each at most, 300 and 512 KiB of them in a recording (past either, the rest are
    left out and the canvas plays its last), all inside the recording's 2 MiB.
  - **Kept sealed**, with the deployment key, bound to its preview and its row (gzip first: a
    DOM packs well), the latest 20 notes' per preview. With no key nothing is kept and the
    page's script doesn't record. It goes with the note: resolving the note deletes it (by
    whoever or whatever resolved it), a note no longer among the preview's is refused and
    dropped when asked for, and the preview's teardown deletes the rest.
  - **Read by whoever reads the note**, in roll only: `GET …/notes/{note}/recording` answers
    `{note, origin, recording}` for an open note of the preview, and the notes list
    says `recording`. The preview's own host never answers one (`GET /__roll/recording` is a
    404 from roll, never the app's), so a page's code can't read it back. A fork's preview's,
    and a guest's, are marked outside (`outside`, `X-Roll-Outside`). No MCP tool: it's a page's
    DOM for a player, up to megabytes of a page's own words, and nothing an agent acts on.
  - **Played where nothing runs.** The note's thread on the sheet has "What they did on the
    page before it": the DOM rebuilt in a frame with `sandbox` and no `allow-scripts`, whose
    policy allows no script, nothing loaded but images from the preview's own origin (`origin`
    is roll's word for the service, never the recording's), so the viewer's address reaches no
    other host, styles only inline and fonts only as `data:` (a font roll kept plays as one). The player trusts neither the recorder nor roll's
    cleaning: it makes each node through the DOM (never from markup), a shadow root as an open
    one of the frame's (`attachShadow`) with its styles inside it, never makes a script, a
    `meta`, a `base`, a `link` or a frame of the page's (a frame, a video and a canvas are boxes
    of their size). A recorded frame's document plays in a frame of the player's inside its box:
    no `src` (its document is the `about:blank` one, of the player's own origin), `sandbox`
    without `allow-scripts` (and inside the player's, whose flags it inherits), and the player's
    policy (inherited, and set again in it before anything is): it can run, load or reach
    nothing the player can't. A canvas's box shows its picture as a `data:` image, which the
    policy allows already; it's played only when it's a small PNG, JPEG or WebP in base64. The
    player drops
    every handler, form target and URL that isn't the preview's own origin's, and takes no
    pointer and no focus. Play and pause, a scrubber, and the pointer and clicks drawn over it;
    it opens on the note's moment. With reduced motion there's no Play: the note's moment, and
    the scrubber to step through.
  - **Its pictures and fonts, from roll** (LogRocket and PostHog keep a session's assets on their
    side): a private preview's host answers the player's frame nothing (its session cookie is the
    visitor's, host-only and never the viewer's; the frame asked, got the sign-in's 401 or
    redirect, and drew a box), and an asleep or changed one answers something else, so roll keeps
    what a recording shows from the preview itself.
    - **What's listed** when roll keeps a recording (never the page's to say: whatever list it
      sent is replaced): its `pictures`, those it shows from its page's own origin (an `<img>`'s,
      a `<source>`'s, an `<input type=image>`'s and an SVG `<image>`'s one picture, a `srcset`'s
      candidate nearest above its recorded width, and the `url()`s its CSS keeps; never one a
      masked region held, another host's, a `/__roll/` path; 64 at most) with the largest size
      each was shown at (`shown`: an `<img>`'s box as the recorder measured it, else the largest
      viewport the recording has; the recorder's word, so 4096 CSS pixels each way at most), and
      its `fonts`, those its kept `@font-face` rules load from the preview's own services' origins
      (its page's and the others') and from other sites by `https:` (24 at most).
    - **Read once, when it's kept**, in the background (the page that sent it isn't kept
      waiting), through roll's own way in as `…/fetch` reads a page: a GET of that path of the
      service it's on (a picture only from the recording's own service), as it is then; another
      site's font from its site ("Other sites' fonts, fetched by roll", below). Kept only
      a 200 answered whole (all its `Content-Length` says), within its cap, and only what its
      bytes are: a picture the service called an image whose bytes are a whole PNG (its `IEND`
      last), JPEG, GIF, WebP (its RIFF size its length), AVIF (its boxes end to end) or SVG (its
      root closed), a font whose bytes are a whole WOFF2 or WOFF (its stated length its length),
      TrueType, OpenType or collection (every table inside it), whatever the service called it.
      Nothing is decoded: a picture's or a font's own header and lengths say what it is, read
      in rolld's process without parsing a pixel or a glyph. An SVG holding any of the preview's
      masked values (or any SVG while the masks can't be read) isn't kept: its text is the
      page's words. Fonts first, then pictures, each in the order listed.
    - **Caps, from what real pages ship** (measured 2026-12-09 on 34 sites' home pages, the
      pictures a 1280-pixel layout picks and the fonts their own stylesheets name,
      `~/.cache/rpv/replay-assets`): of 644 pictures the median was 23 KiB, the 95th percentile
      410 KiB and the 99th 715 KiB, and 12% were past the 256 KiB a picture was read live at
      before; of 228 fonts the median was 28 KiB, the 90th percentile 72 KiB and the largest
      379 KiB. So a picture is kept up to 1 MiB (99.4% of them) and a font up to 384 KiB (all of
      them), a recording's fonts up to 1 MiB in all.
    - **Photos past 1 MiB, shrunk outside rolld** (LogRocket and PostHog keep them). The `srcset`
      candidate nearest the width it was shown at is the one listed, which is what a responsive
      page already sized for it; a picture still past 1 MiB (a hero photo a page didn't size) is
      read up to 16 MiB and kept shrunk to the largest size it was shown at, twice its CSS pixels
      (a high-density screen's) and never larger than it is, as a WebP, then held to the same
      1 MiB, the recording's 2 MiB and the project's 64 MiB as every other kept picture.
      - **Never decoded in rolld.** rolld reads only its header (a PNG's `IHDR`, a JPEG's frame
        header, a WebP's frame or canvas, an AVIF's `ispe`), and refuses one that says it holds
        more than 40 million pixels or 16,384 on a side before anything decodes it (a
        decompression bomb: a few KiB that would need gigabytes). Only a still PNG, JPEG, WebP or
        AVIF: a GIF, an animated WebP and an AVIF sequence would lose their motion, and an SVG
        isn't a photo, so those stay skipped.
      - **The sandbox is roll's browsers image** (`BROWSERS_IMAGE`, `roll-previews-shot:1.64.1`,
        the screenshot image with `playwright-core`, built once a node from `BROWSERS_DOCKERFILE`
        as the other browsers' screenshots build it; unchanged). Chromium decodes pages' pictures
        for a living, in its own sandboxed decoders, and it's already on every node that takes
        screenshots, so nothing new is pulled or trusted; a decoder of roll's own (the `image`
        crate) would decode in a process that holds roll's keys, and a smaller image of one
        (ImageMagick, libvips) would be a second image to pin, build and patch. One container a
        recording for all its photos (4 at most), `--network none`, no capabilities, read-only
        but a 256 MiB `/tmp`, 1 GiB and one CPU, 20 s and 15 s a photo at most; the photos go in
        on its stdin and come back a line each, read up to their caps (`runtime::shrink_in`,
        `shrink.js`). What comes back is the page's picture: kept only a whole WebP within 1 MiB
        whose header says it's no larger than asked, and only the reasons roll knows.
      - **Bounded on the node, once a preview.** Two of these containers run at once on a node
        (`SHRINKS_AT_ONCE`), however many recordings send photos, and one project holds at most
        one of them (`SHRINKS_A_PROJECT`): each picture is read at 1 MiB first; once the
        recording's other pictures and fonts are read, it takes the node's slot only around
        reading its photos past 1 MiB again (up to 16 MiB each) and their shrink, so a node holds
        at most two recordings' photos in memory. A recording that waits 30 s for a slot
        (`SLOT_WAIT`) keeps those photos out, saying so. Past the recording's 4, a picture past
        1 MiB isn't read further. A photo is shrunk once a preview: what its shrinking came to is
        remembered by the photo's SHA-256 and the size asked (the digest the kept WebP is stored
        by, or the sandbox's verdict on it: it doesn't decode, it's still past 1 MiB, what it made
        isn't a WebP within 1 MiB), and a later recording showing it keeps that, while the preview
        keeps it. A shrinking that broke (all of it, or a page that couldn't draw the photo) isn't
        a verdict: it's asked again 10 minutes later (`FAILED_FOR`).
      - **Or skipped, saying why.** One that can't be shrunk under 1 MiB (or past 16 MiB, a
        bomb, animated, not decoded, past the 4) isn't kept, and roll keeps why with the
        recording (`replay_asset_skips`, gone with it): its route's 404 says so ("roll didn't
        keep that one: 3.0 MiB, past 1.0 MiB: shrunk to 601 pixels at most, still past 1 MiB").
        Where previews don't run in Docker, none is shrunk, and that's the reason.
    - **Other sites' fonts, fetched by roll.** A font another site serves that the recorder left
      as its URL (past its 96 KiB `data:` budget, or one that site doesn't let the visitor's
      page read) is fetched once from its `https:` URL when the recording is kept, never from the
      visitor's browser and never when the player asks: the URL is the page's choice, so only
      through rolld's guarded client (the one roll secrets' webhooks and identities fetch with:
      public addresses only, a private address written out refused before the resolver and a
      name resolving only to private ones by `roll_net::PublicOnly`, no redirects, `https:`,
      15 s, a 2xx), at most 384 KiB (`FONT_MAX`, within the recording's fonts' 1 MiB,
      `FONT_BYTES`), four at once on a node and two of them one project's (`OUTSIDE_AT_ONCE`,
      `OUTSIDE_A_PROJECT`: rolld's client is blocking, so each fetch holds a thread until it's
      done, and its slot with it; one not free within 30 s keeps the font out, saying so), once
      a preview a URL (what the first fetch came to, kept or not a font, is every later
      recording's; a fetch that failed, a timeout, the network or the site's error, is tried
      again 10 minutes later), and kept only when its bytes are a whole WOFF2, WOFF, TrueType or OpenType
      font, whatever its `Content-Type` said. Kept, sealed and served as the preview's own fonts
      are (`…/fonts/{n}`); one not kept says why there. Private addresses only where roll code's
      webhooks may reach them (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`, local development; an open
      daemon). A fork's preview's (`trusted: false`) follow the rule its other kept pictures and
      fonts follow: a note's recording keeps them there too (its page's code chose them, so
      they're served `outside`, as the rest of its replay is), and a session only at a head a
      writer approved.
    - **Once a preview.** Each is kept by its digest (HMAC-SHA-256 of its bytes under a key of
      the preview's own, sealed, so a digest says nothing to whoever reads only the database),
      sealed with the deployment key as bytes (a third more as base64, not base64 twice) and bound
      to its preview and digest: however many of the preview's notes and sessions show one font,
      it's stored once, and a recording that shows it again only says where (`replay_assets`,
      `replay_asset_uses`).
    - **Charged.** To the recording that shows it: its JSON's bytes and each picture and font it
      shows, once, within its 2 MiB; past that, the rest aren't kept for it (a picture over what's
      left of a page that's 1.8 MiB itself). To the project, for its kept sessions: the sealed
      bytes of each one its sessions show, once, with the sessions' own, within its 64 MiB; one
      that would pass it isn't kept (a session is never pushed out to make room for a picture),
      and a newer session's pushes out the oldest until the sessions and what they show fit. A
      note's recordings (20 a preview) aren't in the project's 64 MiB, as they weren't: each is
      within its own 2 MiB. Shared, an asset is charged to each recording that shows it and once
      to its project.
    - **Deleted with the last recording that shows it**, in the same write: a resolved note's
      (by whoever resolves it), one pushed out of the preview's 20 or a visit's 5 waiting, one
      waiting past its half hour, a session past the project's days, pushed out by its caps or
      deleted by the rule turned off. The preview's teardown takes the rest, with its key.
    - **Served to whoever reads the recording** (`GET …/notes/{note}/recording/pictures/{n}` and
      `…/fonts/{n}`, `…/sessions/{session}/pictures/{n}` and `…/fonts/{n}`: the check that reads
      the note or the session), never by a public URL, checked again as served (its bytes, an
      SVG against the masks as they are then). One roll didn't keep (a recording kept before
      this, one past a budget, one its service didn't answer then) is read live by the same rules
      when the player asks for it. No cookie or header of the viewer's goes to the preview: roll
      asks, and the viewer's own request only ever reaches roll. The answer carries its own
      `default-src 'none'; sandbox` policy and `nosniff`, so the address opened on its own runs
      nothing.
    - **Played as `data:` URLs.** The player asks for them once it opens (fonts first, four at a
      time) and plays each in its place: a picture as a `data:` image (an `src`, the one `srcset`
      candidate served, the others dropped, and CSS's `url()`s), a font as a `data:` font in its
      `@font-face`, making the moment shown again when they arrive: the frame's policy doesn't
      change, and nothing in it asks any host for them. What roll serves none of plays as before:
      a public preview's host serves the frame a picture itself, a private one's is a box of its
      size, and a font is the system's. The player counts the page's fonts it can't show (a face
      whose font roll left out or didn't serve, and those the recorder said it left out) and says
      so under the replay ("that text shows in a fallback font"). A stylesheet's rule that puts a
      picture on a masked element is the page's design, kept as it is. On roll apps' hosts too:
      roll reads them through apps' proxy with the preview's link, as `…/fetch` reads a page there
      (`Apps::fetch`).
    `visit::tests::a_private_previews_replay_shows_its_own_pictures_to_its_readers`,
    `visit::tests::a_replays_pictures_and_fonts_are_kept_once_a_preview_until_none_shows_them`,
    `visit::tests::a_replays_photo_past_1_mib_is_kept_shrunk_to_its_shown_size_or_says_why_not`,
    `visit::tests::another_sites_font_past_the_recorders_budget_is_fetched_from_its_site_when_kept`,
    `store::tests::a_replays_assets_count_once_toward_the_projects_sessions`,
    `recording::assets::tests::an_asset_is_kept_only_whole_and_as_what_its_bytes_are`,
    `recording::tests::a_replays_fonts_are_listed_from_its_own_hosts_and_other_sites_by_https`,
    `shot.rs`'s `a_pages_own_fonts_are_recorded_by_url` and
    `a_photo_past_1_mib_is_shrunk_in_the_browsers_image_to_its_shown_size`, rolld's
    `previews::page_fetch_tests::another_sites_font_is_fetched_only_from_a_public_address_without_redirects`,
    `preview-recording.test.ts`.
  - **Not recorded:** closed shadow roots, another origin's frames, a canvas tainted by another
    origin's pictures, a WebGL canvas's pixels when it doesn't keep its drawing buffer,
    `<video>`, a declaration
    changed on a rule by its named property (`rule.style.color =`: Chromium makes those named
    properties of each declaration, with no setter on a prototype to wrap; the sheet's next
    change or the next snapshot has it), and a font a page first loads after a snapshot (the
    next snapshot has it). On roll apps' hosts a team visitor's pages are recorded too (link
    access or a roll person's session, never a share link's guest): apps' proxy hands the
    upload to `Engine::keep_recording` through its feedback port, and a roll person's session
    kept without a note to `Engine::keep_session` ("Sessions kept without a note"). A recording made before styles were inlined names its stylesheets by
    `<link>`, which the player never makes: it plays unstyled.
  `a_notes_session_replay_is_kept_sealed_and_masked_for_its_readers`,
  `preview-replay.test.tsx`.
- **Sessions kept without a note** (LogRocket's and PostHog's session replay, which keep the
  sessions where something went wrong and let a team browse a site's visits): with the project's
  `sessions` rule on, a team visitor's replay is kept when their page hits an error, a failed
  request or a rage click, so the team can watch what happened without anyone having left a note.
  - **How others do it, and what roll keeps of it.** LogRocket records every session whole and
    marks the ones with errors and rage clicks; PostHog records a sample of sessions (and every
    one matching a trigger: an event, a URL, a feature flag) with a minimum length; both keep
    them 30 days or more and mask inputs. roll records nobody it can't name and keeps nothing
    that holds nothing: a preview is the team's own work, so a session is a team member's, kept
    a few days, only around what went wrong (or a small sample), within caps a preview can't
    pass. Whole-visit recording and long retention are what a production analytics product is
    for; a preview's sessions are there to see a bug.
  - **Off by default, a project's say** (`sessions: {on, days}`; `on` false, `days` 3, 1 to 14).
    Turning it off deletes every session the project's previews keep, at once; shortening `days`
    deletes the ones now past it. The rule is read again in the write that keeps a session, so an
    upload read just before it was turned off keeps nothing. Canvases are in a session only where
    the project records them (`replay_canvas`, "Canvases" under "Feedback on the preview page").
  - **Whose.** Only a team-access visitor: a person signed in to roll whose live session of the
    preview roll's gate let in (`access: "team"`, asked again every 5 minutes, "Access"), so a
    member of the project whom roll names. Never a link-access visitor (the link can be passed to
    anyone, so roll can't say who's there), a share link's guest, a public preview's visitor or the
    CI bypass. Never a fork's preview's pages unless the head they're serving is one a writer
    approved (`trusted`, or the approved head running: roll code's `approve-run`, `…/approve`).
    Never where roll keeps nothing sealed (no deployment key). The proxy decides this per
    request, and the upload asks it all again (the rule, the visitor, the head) before it reads a
    byte.
  - **On roll apps' `pv-…` hosts too**, through the port their notes' replays take
    (`FeedbackNotes`, rolld's `services::Notes`): a person roll apps let in by their own roll
    session (`signed_in`, its person asked again as apps' sessions are) gets the same script,
    told the days (`FeedbackNotes::session_days`, previews' `Engine::session_days`: the rule, the
    deployment key, the head), and their `POST /__roll/session?why=` (from the page's own origin,
    the rule asked again before a byte is read, read in chunks up to 2 MiB, a 413 past it) is
    handed to `Engine::keep_session` with apps' lines of their requests (below): the same caps,
    sampling, days, masks, list, search, waterfall and player. Counted as their note's replays
    are (`person:<usr_…>` their visit), and named by their roll handle (`Visitors::names_of`:
    they have no visit of previews' own). A link's visitor, a share link's guest and anyone on
    an open preview keep none there either (a 404, the page told 0 days). Canvases aren't
    recorded there (apps' script isn't told `replay_canvas`).
    `api.rs::a_roll_persons_session_is_kept_through_previews_and_nobody_elses`,
    `visit::tests::a_session_from_roll_apps_is_kept_capped_and_listed_as_the_proxys`.
  - **Told on the page.** While a session can be kept, the toolbar says so: "Session kept for
    your team" next to the feedback button, with what that means on hover and focus ("if
    something goes wrong on this page, roll keeps a replay for the project's members for N days;
    nothing you type is in it"). Nobody else's pages get the recorder's triggers.
  - **What triggers one, on the page** (`feedback.js`): an uncaught error or unhandled
    rejection; a request to the page's own origin answered 400 or more (the browser's resource
    timings; roll's own `/__roll/` paths aren't the page's); a rage click (3 clicks within a
    second inside 30 px, PostHog's rule). The page waits 5 s after the first trigger (what the
    error did next is in the replay), then sends the recorder's last minute up to then
    (`POST /__roll/session?why=error,request,rage`, the same recording a note takes, from the
    page's own origin, the visit's cookie the credential). At most 3 sessions a page load, each
    a minute after the last one's moment so they don't overlap. A page load with no trigger is
    sampled 1 in 10: once, after a minute on it (`why=sample`). The reasons are the page's word
    (its code shares the recorder's realm); what bounds the storage is roll's caps, never them.
  - **Kept as a note's recording is, and bounded.** The same reading: 2 MiB at most (413 past
    it), counted against the visit's and the preview's uploads an hour (`notes::UPLOADS_PER_HOUR`,
    `PREVIEW_UPLOADS_PER_HOUR`) before it's read, cleaned by `recording::clean` unchanged (masked
    again, nothing active kept, its CSS read as a browser would, its pictures listed), packed and
    sealed with the deployment key, bound to its preview and its row. Kept at most 50 a preview
    (`recording::SESSIONS_KEPT`), of them 5 sampled ones at most (`SAMPLED_KEPT`), and 64 MiB of
    sealed bytes a project (`PROJECT_SESSION_BYTES`: the sessions' and the pictures and fonts they
    show, each once, "Its pictures and fonts, from roll"): past any, the oldest go in the same
    write, sampled ones first, with what only they showed. Gone when the preview goes (with its notes' recordings), and after the
    project's `days` (a timer pass deletes them; a read never shows one past it).
  - **Read as a note's is.** `GET …/sessions` lists them (newest first: who, the page, why,
    when, how long, its size), `GET …/sessions/{session}` is the recording for the player, and
    `…/sessions/{session}/pictures/{n}` and `…/fonts/{n}` its pictures and fonts as roll kept them
    (or read through roll's own way in): the same
    routes' shapes as a note's, and the same check, the one that lets a caller read the preview's
    notes (`read` on the preview, roll-access's prefix row; a member's role, a token's grant). A
    fork's preview's are `outside`. The list is a tool for agents (`previews_list_sessions`: who
    hit what, where, when); watching isn't (a page's DOM for a player, as a note's recording).
  - **On the sheet.** The preview's sheet has a Sessions list (who, the page, why, how long
    ago), each opening the note's player. "Note this moment" under the player opens the note's
    form at the moment shown (the session's page, no element), and posting it attaches the
    session's recording as the note's (`POST …/notes/{note}/recording {session, at}`: the note's
    author only, once a note, ending at that moment), so the note flow, its mail and its pull
    request comment are the ones a page's button makes. The session itself stays until its days
    end.
  - **A kept session's errors and requests** (LogRocket's console and network tabs, PostHog's
    timeline): a kept session carries what a note carries of its page, at its moment in the
    replay, and the player lists it beside the page; pressing a line shows the page at that
    moment.
    - **Its page's errors**, as the recorder heard them (`recorder.js`, `{k: "error", t, m}`): an
      uncaught error or a rejected promise, at most 20 a segment and one again the same as the
      last only after a second, each on one line and cut at 2,000 characters (`LINE_MAX`). roll
      masks its words with the preview's values as they came, as a note's request lines are, and
      only then cuts it to a note's error line (`notes::page_line`: 200 characters), so a value
      past the cut (`console.error("auth failed " + token)` after 188 characters of words) goes
      whole, never leaving its start at the line's end; a recording keeps the last 20
      (`recording::LOG_ERRORS`). A note's recording carries them too, masked and cut the same,
      and the paths of the pages it went to masked as a kept session's are
      (`recording::for_note`); with the masks unreadable it keeps none of either. Until
      2026-12-09 a note's recording cut its error lines without masking them, and kept its page
      paths as the page sent them, so a token in a line or an address reached whoever read the
      note (`a_notes_session_replay_is_kept_sealed_and_masked_for_its_readers`).
    - **Its page's console** (LogRocket's console tab, PostHog's console logs): `console.error`
      and `console.warn` (`{k: "console", t, l, m}`; `l` is `error` or `warn`), heard only where
      the page's sessions can be kept (the recorder is told, `logs`): those two methods are
      wrapped there, the page's own call made first as it was (devtools names roll's script as
      their caller), and put back when the recorder stops. Each call's arguments are one line (a
      string as it is, an error its name and message, an object `{…}`, an array `[…]`, a function
      `ƒ`: never read into), at most 50 a segment, one again the same only after a second.
      `console.log` and the others aren't kept: they're a page's chatter, and the likeliest to
      print someone's data. roll cleans and masks each as an error's line and keeps the last 50
      (`LOG_CONSOLE`). A note's recording keeps none (`recording::for_note`): only a session's
      lines are masked with the preview's values.
    - **Nothing typed in a line** (the toolbar's "Nothing you type is in it"). A page's code can
      put a field's value in a line (`console.warn("invalid card", input.value)`, a React `%s`
      warning, an error's message), so before a line is kept the recorder puts dots for what its
      person typed and what the page masks: the values of the last 32 fields typed into
      (`TYPED_MAX`; inputs, textareas and editable regions; a password field's too, read only to
      be compared, never kept) and the text of a `[data-roll-mask]` region's first 200 text nodes
      (`MASKED_TEXTS`), each on one line as the line is. An argument that is one of them is dots,
      however short; one of 3 characters or more is dots wherever a line holds it. It costs a walk
      of those fields and regions a line, at most 70 lines a segment. Errors and console lines
      alike. What it can't know isn't caught: a value the page changed before logging it (its
      digits only, in capitals), or one typed into a field since removed from the page.
    - **Where its page went** (`{k: "nav", t, path}`): the page's path at each segment's start and
      whenever its address changes (a single-page app's route), never its query; cleaned as the
      recording's own path is and masked, the last 50 (`LOG_NAVS`). What a "visited" filter reads
      (below).
    - **Its visitor's requests through roll, as a waterfall** (LogRocket's network tab), added by
      roll as it keeps the session (`{k: "req", t, method, path, status, ms}`,
      `recording::session_log`): every line roll's proxy kept for that visit in the last 2 minutes
      (as a note's `/__roll/requests` reads them) sent in the time the replay covers, at `t` when
      it was sent and lasting `ms`. Each is a note's request line (`notes::request_line`: a method
      that isn't HTTP's own said as `OTHER`), its path masked as a note's is, never its query, a
      header, a body or a trace; placed on the replay's clock from when roll got the upload (the
      page sends it at its moment; roll reads the clock as the upload starts, before its body's
      trip), unless the browser timed it too (below). Only roll says what its proxy answered: a
      `req` a page sends is dropped. On a cluster only the node that served the page's requests
      has their lines (as for a note). The player shows them in a Network tab beside a Console tab
      of its errors, console lines and page changes.
      - **Named in each answer** (`runtime.rs`, `timed_by_roll`): every answer roll's proxy serves
        on a preview's host carries `Server-Timing: roll;desc="<id>"`, the id of its request line
        (16 random hex digits, nothing else of the request, kept only in the node's memory with the
        line), appended after any `Server-Timing` of the app's own, which stays as the app sent
        it but any `roll` entry of its own (an app could echo another visitor's line's id, and the
        page show that visitor's line): only roll's reaches the browser, and the recorder takes the
        last; and `Timing-Allow-Origin` naming the preview's own hosts (its services' origins, never
        `*`, appended to the app's own), so a page on one of them can read that and the phases of
        its requests to the others. roll's own answers (the gate's, its pages) carry neither.
      - **On roll apps' `pv-…` hosts** (`apps-control/src/feedback.rs`, `RequestLog`,
        `timed_by_roll`): apps' proxy does the same for a visitor whose sessions previews may
        keep there (a roll person let in by their own roll login, "On roll apps' `pv-…` hosts
        too" under "Sessions kept without a note"), and only for them: each answer the app gave
        them (never roll's own: the gate's, `/__roll/…`, its pages) carries `Server-Timing:
        roll;desc="<id>"` after the app's own and `Timing-Allow-Origin` naming that preview's
        own hosts (the `pv-` environment's names across the project's services, as a fork's CSP
        names them; never `*`) after the app's, and its line is kept in the node's memory as
        previews' proxy keeps one: the method, the path as it came (300 characters, no query),
        the status, the time to its answer's head and the id, never a header or a body, 200 a
        preview a node (`feedback::REQUESTS_KEPT`), none older than 2 minutes read
        (`REQUEST_LINES_MS`; rolld asserts both equal previews'). The session's upload hands
        its visitor's own lines and the preview's others then to `Engine::keep_session` through
        the port (`FeedbackNotes::keep_session`'s `RequestLines`, the clock read before the
        body's trip), each under the name previews knows its service by (a line of a service that
        isn't the preview's dropped), where they're masked, joined by id and capped as previews'
        proxy's are. A link's visitor, a share link's guest, anyone on an open preview and any
        environment that isn't a `pv-` one get neither header, and their requests are kept for
        nobody. As on previews' proxy, only the node that answered has its lines.
        `api.rs::a_session_keepers_answers_on_a_preview_name_rolls_line_for_the_waterfall`,
        `visit.rs::a_session_from_roll_apps_joins_its_requests_to_apps_lines_by_id`.
    - **Every request its page made, as its browser timed it** (a browser's network tab,
      LogRocket's): where its sessions are kept, the recorder reads the browser's own Resource
      Timing (`PerformanceObserver`, `resource` and `navigation`, from the page's load on) into
      `{k: "res", t, ms, u, i, s?, z?, p?}`: when it started and how long it took on the page's
      clock (`performance.now()`, the recording's clock since 2026-12-12, so the page's own load
      has its place), its URL (`u`: its own origin's path; another host's origin and path), what
      made it (`i`: `fetch`, `script`, `img`, `navigation`…), its status and transfer size where
      the browser says (`s`, `z`), its phases where the browser gives them (`p`: redirect, DNS,
      connect, TLS, request to first byte and download, each `[from, ms]` after its start), and
      the id of roll's line of it where its answer's `Server-Timing` named one (`r`).
      Another host's request without `Timing-Allow-Origin` comes from the browser with its phases
      zeroed: it's kept as one span with none, and no phase is ever made up. roll's own requests
      (`/__roll/…`) aren't the page's and aren't kept.
      - **No more than the recorder keeps already**: never a query, a fragment, a header or a
        body; what its person typed is dots in a path as in a line ("Nothing typed in a line");
        another site's path with its credentials masked (below); at most 150 a segment and 32 KiB
        of them (`RES_SEG`, `RES_BYTES`), the oldest going first and counted (`res_dropped`), all
        inside the recording's 2 MiB.
      - **Another site's path, its credentials masked** (`recording::without_credentials`, the
        recorder's `withoutCredentials`; the Rust side is the rule, since the upload is the page's
        word): a host that isn't one of the preview's own keeps its origin and its path, with every
        segment that looks like a credential as `…` (an image CDN's signature,
        `/image/upload/s--SIG--/…`; a magic link's `/verify/<token>`). A segment is read with its
        percent-escapes decoded, each of its `:`-joined parts on its own (a signer's
        `value:time:signature`), and one looks like a credential when it's 16 or more of
        `[A-Za-z0-9_-]` with a digit and both cases, or 32 or more with a digit and a letter that
        aren't a slug (words and numbers joined by `-` or `_`); has `--` in it, unless between
        lowercase words (`icons--sprite.svg`); has a JWT's shape (three parts of `[A-Za-z0-9_-]`,
        the first 8 or more and the second 8 or more, or the last 20 or more as itsdangerous's),
        unless every part is a lowercase word (`react-dom.production.min.js`); is 12 or more hex
        digits; or is 20 or more of base64's alphabets (`[A-Za-z0-9+/=_-]`) with both cases, a
        `+`, `/` or `=`, or a digit and not a slug. A masked last segment keeps its file extension
        (`….jpg`). Words, slugs and short ids stay (`user-123.jpg`, `/blog/2024-year-in-review`,
        `getting-started-with-react`). The preview's own hosts' paths (its services', and a host
        whose answer named roll's line) keep only the masking they had: the preview's values, as
        a page's path. Until 2026-12-12 another site's path was kept whole for the project's
        session days, and searchable.
      - **Untrusted when it comes** (`recording::clean`): a URL is its page's own origin's path,
        or another host's origin as parsed (`http:` or `https:`, its name in ASCII, no user or
        password; anything else isn't kept) and its path, a page's path's rules on both, a site
        not the preview's with its credentials masked again; an id that isn't 16 lowercase hex
        digits none, and a service the page names dropped (only roll says which); what
        made it one of the browser's words or `other`; a status outside 100–599 none; a duration
        past 10 minutes 10 minutes and a size past 1 TiB none; each phase inside its request;
        none started after the recording's moment. The newest 300 (`LOG_RESOURCES`) and 64 KiB
        (`RESOURCE_BYTES`) are kept, and `res_dropped` adds what roll left out. A kept session
        masks their paths with the preview's values as its page changes' are, and keeps none
        without its masks; a note's recording keeps none (`recording::for_note`).
      - **One row a request**: a request the browser timed is joined to roll's line of it
        (`recording::session_log`, `join`) by the id its answer named (`r`), whatever their
        times. Only where it has no id (a recorder from before, a browser that didn't say) is it
        matched by time: of its page's own service, the same path, a method it could be (a
        `fetch`, an XHR or a beacon any; anything else made it a `GET`), times overlapping within
        half a second (`JOIN_SLACK_MS`), the nearest. An id roll has no line of joins nothing. The
        joined line keeps roll's method, path and status and takes the browser's start,
        duration, size and phases. The rest (other sites', and the preview's that roll has no
        line of: a cluster's other node's, past roll's 200) stay the browser's, with no id.
        Until 2026-12-12 every join was by time, with roll's lines placed from when the upload's
        body had all come: a phone's 1.6 s upload of 2 MiB joined nothing (each request showed
        twice), and a trip of a few hundred ms could join a 500 to its neighbour's timing.
      - **The preview's other services** (a page on `web` calling `api`): their origins count as
        the preview's own. The browser's row of one is that service's path, shown with its name
        (`sv`), and joins that service's line by its id. Such a line has no visit of its own (the
        visit's cookie is the page's host's), so roll looks it up among the preview's lines of the
        last 2 minutes only by the id the page's browser named, which only the browser that got
        the answer has; a line the page doesn't name isn't kept.
      - **The Network tab** (`preview-replay.tsx`): roll's lines and the browser's in time, other
        hosts' with their host beside their path and the preview's other services' with their
        name, as a waterfall from the first request (the
        page's load can be before the replay starts) to the replay's end. Each bar is split into
        its phases in the chart tokens (`--viz-*`; `phaseBars` in `preview-recording.ts`), a
        request with none is one plain bar (red when it failed), and a row's hover (a `pop`
        card) lists its phases in ms and its size, or says why it has none.
    - **Bounded, and counted.** At most 20 errors, 50 console lines, 50 page changes, 200
      requests of roll's (`LOG_REQUESTS`, all roll's proxy keeps of a preview) and 300 the browser
      timed (`LOG_RESOURCES`, 64 KiB, the newest, the rest counted), roll's 48 KiB at most
      (`LOG_BYTES`): failed or slow ones (400 or more, or a second or longer: `SLOW_MS`) first,
      then the newest. All of it is inside the recording, so it counts toward its 2 MiB, the
      preview's 50 and the project's 64 MiB sealed (with the list's sealed summary, below).
      Without the preview's masks (they can't be read) a session keeps no errors, console lines,
      page changes or requests, as a note's lines wait for theirs.
    - **Before this**, a session has fewer of them or none: it plays as it did, with what it has
      beside it.
  - **A project's sessions in one list** (PostHog's and LogRocket's session lists):
    `GET /v1/previews/projects/{project}/sessions` lists every preview's kept sessions the caller
    reads, newest first, 50 a page (100 at most) by `next`: each with its preview (title, change,
    number), its first error's words, how many errors, console lines and requests its timeline
    holds, and its link (below), and the people they're of for the filter. Filters: a person
    (`by`), a page (`path`, exactly), why (`error`, `request`, `rage`, `sample`), a preview or a
    branch, time (`since`, `until`), and what its person did (below); `q` searches the page, the
    errors' words, the requests' paths and the console lines (any case). What the list says and
    searches is kept sealed beside the recording (`log`, `recording::LogSummary`, bound to its row:
    the errors' words, the counts, the requests' paths, 50 at most, the console lines' words, and
    what its person did), so neither a search nor a filter opens a recording. A page reads at most 500 of the sessions of the
    previews it lists (`SESSIONS_SCANNED`, 100 a read, newest first: the previews the caller reads,
    and only `preview`'s or `branch`'s where it names one, in the query itself, `preview_id IN …`)
    and opens a summary only to search or filter it or to list its session: a search or filter
    that finds fewer than the page's in them ends the page there, with a `next` that goes on from
    the last one read, so a page costs the same however many the project keeps. Until 2026-12-07
    the query read the whole project's and dropped the others' after: a page's `next` could name
    another preview's session, a grant on one preview could count another's matching sessions by
    its paging, and a quiet preview asked for by `preview` said "No kept session matches" behind
    500 of a busy one's.
    - **Searching what the console said** (LogRocket's and PostHog's console search): the summary
      holds a kept session's console lines' words as the recording keeps them, so only ever masked
      (it's made from the kept recording, after the preview's values are masked in each line and
      the line is cut to a note's: `recording::session_log`), and a session kept without its masks
      has none to search. Each line once, the newest kept first (the ones nearest what went wrong),
      at most 50 (`LOG_CONSOLE`) and 8 KiB (`recording::SUMMARY_CONSOLE_BYTES`; a line is 200
      characters at most, so about 40 of ordinary length). The summary is sealed in the session's
      row and its bytes are in the row's `stored`, so they count toward the project's 64 MiB as the
      recording does. A search still reads only the summaries of the 500 a page scans: no search
      opens a recording, and a page costs what it did. A session kept before 2026-12-10 has no
      console lines in its summary, and a search finds it by its page, errors and requests only.
    - **Filtered by what people did** (PostHog's event and sequence filters, LogRocket's
      "clicked on" and "visited URL"): `did` is one step, and `then` one that happened after it;
      `then` given again is a funnel (below). A step is `click:<selector>` (clicked the element a flow's selector names, exactly as
      the recorder named it), `visit:<path>` (its page was that path, exactly, at some moment),
      `error` (an uncaught error) or `status:<n>` (a request answered `n` or more); `did=visit:/
      checkout&then=error` is "visited /checkout, then errored". Each session's summary holds
      what its person did as a short list (`did`: each selector clicked, page visited and status
      answered once, with the first and last time it happened on the recording's clock; at most
      32 selectors, 16 pages and 16 statuses, and past that the half its person did first and the
      half they did last, so a long session's last clicks are filtered on as its first are), made
      from the cleaned, masked recording as it's kept, so "A then B" is the first A at or before
      the last B. The first step, when it's an error or a status, narrows the rows before any
      summary is opened: the session's row says how many errors it had and its highest status in
      the clear (`errors`, `top_status`: numbers, nothing of the page's words). A later step
      doesn't, so a funnel's counts are of the same rows at every step. A step roll can't read is
      a 400 (a selector outside the recorder's grammar, a path not from `/`, a status outside
      100–599), as is `then` without `did`. A session kept before summaries had steps still lists,
      and matches no step.
    - **Funnels** (PostHog's funnels): `did` and up to four `then`s, in order
      (`?did=visit:/checkout&then=click:%23pay&then=error`), five steps at most
      (`recording::FUNNEL_STEPS`; 400 past it). Each step is placed at a time the summary proves:
      the first step at its first time, and each one after at its first time when that's at or
      after the step before, else at its last time when that is (`recording::reached`). For two
      steps that's "the first A at or before the last B" exactly. Past two it never counts a
      session that didn't do its steps in order, but it can miss one: the summary keeps a thing's
      first and last time, not every time, so one done in between is never seen (B at 0, 3 and
      10, A at 1, C at 5: A, B, C happened, but B's only times after A the summary knows are 10,
      after C). Five is PostHog's usual funnel,
      and keeps the address short and a session's check a few dozen comparisons: past it, the
      first-and-last summary would miss more than it found. The answer's `funnel` says how many
      of the sessions the page read (passing every other filter and the search) reached each step,
      `{read, reached: [n1, …]}`; the list's sessions are those that reached the last. A page
      that's full ends just before the next match, so each session is counted on one page and a
      list's pages add up ("Show older sessions" adds them: "of 16 sessions read"). The previews
      page shows a "Then" picker after each whole step, up to five, and the funnel above the list,
      each step's count and share.
    - **Saved filters** (PostHog's saved filters): a project's named filters of its sessions,
      kept by roll (`GET`, `POST …/projects/{project}/session-filters`, `DELETE …/{filter}`). A
      saved filter holds only the list's own fields as its address gives them (`by`, `path`,
      `why`, `preview`, `branch`, `q`, `did`, `then`), checked as the address is, and never a
      session's data; never its time either (a moment isn't worth keeping: the project's days
      bound it). Made and deleted by whoever manages the project's previews' rules (roll-access's
      row: admin on the project, as `PUT …/settings`), listed to whoever reads its previews (read
      on the project, as its flows are), except one naming a preview the caller doesn't read. A
      name once a project (409), 1 to 60 characters, at most 50 a project
      (`store::SAVED_FILTERS`), gone with the project's settings. On the previews page, "Saved
      filters" applies one in a pick, "Save filter" names the one shown, and × deletes the one
      applied; someone who can't is told by the server.
    - **A link to a session at a moment** (LogRocket's and PostHog's share-at-timestamp): each
      session has a `link`, roll's dashboard's previews page naming it and its preview
      (`/dashboard/projects/{project}/previews?session=pvs_…&of=pv_…`, whole on rolld's `web_url`); a
      project's list's is at its first error's moment (`&at=`, on the recording's clock, ms), a
      preview's own at its end. The player's "Copy link" copies it at the moment shown. The link
      names the session and nothing it holds: the page opens the player through
      `GET …/{of}/sessions/{session}`, so it plays for whoever reads that preview's notes (the
      same check as every route here) and is a 404, "isn't yours to watch", for anyone else. The
      MCP tools' results carry it, for an agent to hand a person.
    - **Access unchanged.** Each preview is asked as its notes are (the gate's decision for a
      person's role, a token's grant: the project's notes' `reads`), and only those previews'
      sessions and people are read; roll-access's row is a list whose items are their
      `preview`'s, as the project's notes' is. Someone the project isn't open to gets a 404. A
      fork's preview's are `outside`. The list is a tool for agents
      (`previews_project_sessions`); watching one isn't.
    - **On the previews page**, "Sessions" (where the project keeps them) shows the list in the
      previews' place, with a search box and the filters, among them "What they did" and "Then";
      a row opens the player in place, with its console and network beside it, "Only this page"
      filters by its page, and "Open its preview" opens the preview's sheet. A session's link
      opens the list with that session's player above it, at the link's moment.
  - **Cost, measured.** An ordinary page's minute is 30–40 KiB sealed, a long text page's about 220 KiB, so a preview's 50 sessions are a few MiB, within the project's 64 MiB ("Session replay's storage" under "Cost").
  `a_team_visitors_session_with_an_error_is_kept_and_listed`,
  `a_guests_or_link_visitors_session_is_never_kept`, `sessions_off_keep_nothing`,
  `sessions_hold_their_caps_and_their_days`, `only_note_readers_list_or_watch_sessions`,
  `a_kept_session_carries_its_console_and_waterfall_cleaned_and_capped`,
  `the_proxy_names_its_line_in_server_timing_for_the_previews_own_hosts` (`runtime::tests`),
  `a_request_named_by_its_line_id_joins_it_whatever_the_time`,
  `another_hosts_credential_looking_segments_are_masked` (`recording::tests`),
  `a_projects_sessions_filter_by_what_people_did_without_opening_recordings`,
  `saved_session_filters_hold_only_a_filter_and_list_what_the_caller_reads`,
  `a_sessions_link_opens_at_its_moment_for_note_readers_only`,
  `a_projects_sessions_list_only_what_the_caller_reads_and_filters`,
  `a_projects_sessions_search_reads_a_bounded_part_a_page`,
  `a_grant_on_one_preview_never_pages_through_anothers_sessions`
  (`visit::tests`, `store::tests`, `rolld/tests/auth.rs`),
  `a_value_past_a_lines_cut_leaves_no_part_of_itself`,
  `a_long_sessions_last_clicks_are_still_filtered_on`, `a_funnel_counts_only_steps_done_in_order`,
  `a_sessions_summary_holds_its_masked_console_lines_within_its_bytes` (`recording::tests`),
  `saved_session_filters_are_their_projects` (`store::tests`),
  `a_console_or_error_line_never_carries_what_was_typed` (`tests/shot.rs`: the real
  `recorder.js` in Playwright's image), `preview-sessions.test.tsx`,
  `preview-replay.test.tsx`.
- **Flows: recorded sessions as regression tests** (Meticulous): a team member's session replay,
  kept without a note or with one, becomes a flow in one click ("Make a flow from this" under the
  player). roll replays it against every later head's preview, and the screenshots it takes on the
  way are pages of the visual review, compared with main's preview replaying the same flow.
  - **How others do it, and what roll does instead.** Meticulous records every session of a
    site (its snippet, on staging or production), picks a set that covers the most code, and
    replays it against each pull request's head in its own deterministic browser, with each
    network response served from the recording, so no backend runs; it screenshots many moments
    and diffs them with the base commit. Nobody writes a test, and nobody sees a test either: the
    selection and the steps are Meticulous's. Chromatic records nothing: interaction tests are
    Storybook `play` functions a person writes, and its Playwright and Cypress capture snapshots
    the team's own end-to-end tests. Percy snapshots what a team's scripted tests reach
    (`percySnapshot`) or a URL list with scripted steps. roll sits between them: a flow is made
    from a real session, as Meticulous's are, but a person makes it, from a session they watched,
    and its steps are a short list anyone can read and edit, as Chromatic's are. It replays
    against the preview's own code, not a recorded network, so it covers the backend a change
    touched too, on a copy of the preview's data made for the run and deleted after it (below)
    where Meticulous serves recorded responses and Chromatic and Percy fixtures. Both sides are
    replayed the same way (the change's preview, and main's at the change's merge base), so what
    differs is the change's, or each preview's data ("On a copy of its data" says how much).
    roll never replays a typed value it recorded, because it never kept one.
  - **What a flow holds**, derived on the server from the cleaned recording (the dashboard sends
    which recording, never steps): the page the recording was on (its path, never its query),
    then the steps a person took there, in order:
    - `{"click": selector}`: a click on an element the recorder named by a stable selector
      (below). A click it couldn't name is left out, and the answer says how many.
    - `{"type": [selector, null]}`: typing into a field. The recorder keeps what the field showed
      as dots, never the value, so every typed step comes without one. A step with no value is
      never replayed: the flow stops before it, and its checkpoint is taken as the page was then,
      saying `type #email: its value wasn't kept; give one in the flow`. The team fills it in the
      flow's editor with a value that isn't a secret (`{"type": [selector, "ada@example.com"]}`),
      kept sealed with the deployment key (bound to the project, the flow, the step and its field;
      with no key, none is kept). The app's code can print what it's sent, so a given value is
      masked (`***`, 6 characters or more) wherever the preview's words are kept, its logs and its
      checkpoints' page text among them, as `checks.login`'s typed values are. A fork's preview is
      never given one, even at a head a writer approved (its code would get it, as `checks.login`
      signs a fork's run in with nothing): its replay stops before the step, saying `type #email: a
      fork's preview isn't given the flow's values`, and that checkpoint is compared only with
      main's taken the same way (the digest). Whoever reads the project's previews lists the flow with the
      value only said to be given (`{"type": [selector, {"set": true}]}`); its editors, the
      project's admins, read it with the flow itself (`GET …/flows/{flow}`). A password field
      ends the flow there for good, named or not (the recorder says one it can't name, with an
      empty selector), and nothing can be filled in for it: signing in is `checks.login`'s, whose
      `$NAME` values come from the preview's own variables.
    - `{"press": key}`: Enter, Escape or Tab on a named element (a search submitted with Enter).
    - `{"scroll": y}`: where the page scrolled to (the window only), the last of a run of
      scrolls.
    - `{"wait": ms}` (up to 5 s): never derived; the editor can add one.
    - `"shot"`: a checkpoint, where the flow takes a screenshot. A derived flow has one at its
      end; the editor can add more after any step, 3 at most.
    - Assertions, never derived: the team adds them in the editor, at any point before the last
      checkpoint (one after it would never run, so it's a 400). `{"text": words}`: the words are
      on the page (its rendered text, spaces collapsed; 1 to 100 characters, no control
      characters); `{"present": selector}` and `{"absent": selector}`: an element the selector
      matches is shown (it has a box: `display: none` and a detached one aren't), or none is;
      `{"path": path}`: the page's URL path is it (a page path, no query). Selectors are the
      recorder's grammar (below), and an assertion's words and selector go into the browser as
      JSON string literals, only ever compared: nothing a page, a recording or the team supplies
      is run. Each is waited for up to 5 s, as a step's element is (the page may still be
      answering the step before), then fails the flow at its step.

    A recording is one page load (the recorder starts again on each), so a flow starts with
    loading its page. A click that navigates (a link, a form) is replayed as the click, and the
    next steps run on the page it opens. A recording holds about its last minute, so a flow holds
    what was kept; whatever happened earlier isn't in it.
  - **Stable selectors, from the recorder.** On a click, an input and a key, the recorder names
    the element in a grammar roll checks again when it cleans the recording: `#id` (when it is
    unique in the document), `[data-testid="…"]` or `[data-test="…"]`, `tag[name="…"]`, or a path
    of `tag:nth-of-type(n)` steps joined by ` > `, 8 at most, from the nearest ancestor named in
    one of those ways (or from `html`). A clickable thing's own element counts, not a span inside
    it (a link, a button, a label, a field, `[role=button]`). It never names an element in a
    shadow root or a frame, nor roll's own toolbar. The cleaner keeps a selector only when it
    parses in that grammar, has no other attribute and is 200 bytes at most
    (`recording::selector_ok`), so a selector can't carry typed text or anything the page didn't
    mark up itself.
  - **Exported as a Playwright test** (Meticulous's and Chromatic's tests a team keeps in its own
    repo). An opened flow in the previews settings has "Export as Playwright test", which saves
    `<name>.spec.ts` for `@playwright/test` (1.51 or later), made in the dashboard from the flow's
    saved steps (`lib/flow-playwright.ts`; no route of its own). It holds:
    - its page, loaded from `BASE_URL` (`process.env.BASE_URL`, else the plain address of the
      service it was recorded on, while that preview is still there: never the address carrying
      the preview's access token), then its steps in roll's order with the selectors it recorded:
      a click, typing (`fill`), a key on its element, the window's scroll and a wait, each line
      saying its step's number as roll counts it;
    - its checks as `expect`: words on the page (`toContainText` on the body's rendered text), an
      element shown or none shown (only visible ones count), the URL's path; each waits up to 5 s,
      as roll's does;
    - each checkpoint as `await expect(page).toHaveScreenshot('<name>-<n>.png')`, compared with the
      pictures the test saves on its first run (roll's baseline is main's preview, which a file
      can't hold);
    - the sign-in roll takes first on its service ("Signed in on every service": its
      `checks.logins` entry, else `checks.login` on the first service) as a `test.beforeEach`.

    A typed value is never written in it, even for an editor who reads it: a given value becomes a
    variable the test reads (`process.env.CHECKOUT_EMAIL`, the flow's name and the field's), as
    does a value a sign-in types of its own (`SIGN_IN_PASSWORD`), and a sign-in's `$NAME` reads
    `process.env.NAME`; the file's header names each variable and where it's typed. It leaves out
    what it can't say: a step with no Playwright equivalent and a step after the last checkpoint
    (where roll's replay ends) stay as comments saying what they were, so the file always runs;
    roll's copies of the data, its masks, its other engines and its `replay_login` aren't in it
    (it runs against whatever `BASE_URL` serves). A flow's sign-in whose service roll can't tell is
    the first (its preview gone) is left out.
  - **Made from a Playwright test** (Meticulous's and Chromatic's interaction tests, the other way):
    the previews settings' "Import a Playwright test" takes a `.spec.ts`, picked or pasted, and
    reads it in the browser (`lib/flow-playwright-import.ts`; nothing of it is run). Each `test(…)`
    is a flow, named after its title: its first `page.goto` is the flow's page (a path; a full
    URL's path, its query dropped and said), then, in order:
    - `locator(S).click()`, `.fill(V)` and `.press(K)` (Enter, Escape or Tab), with `.first()` or
      without, and `page.click`, `page.fill` and `page.press`; `getByTestId(T)` is
      `[data-testid="T"]`;
    - `page.keyboard.press(K)`: on the element the step before acted on (said);
    - `page.waitForTimeout(ms)` up to 5 s, and the export's `scrollTo`;
    - `expect(locator).toBeVisible()`, `toBeHidden()`, `not.toBeVisible()` and the export's
      `toHaveCount(0)` as `present` and `absent`; `toContainText`, `toHaveText` and
      `expect(page.getByText(T)).toBeVisible()` as `text` (on an element other than the body,
      looked for on the whole page, said); `expect(page).toHaveURL(path)` and the export's
      `expect.poll` as `path`;
    - `toHaveScreenshot()` as a checkpoint (an element's, the page's, said).

    A selector is kept only in the recorder's grammar ("Stable selectors"), a typed value only as a
    string or `process.env.X`, and everything else is listed as not imported, line by line, with
    why: a `getByRole`, a CSS class, `selectOption` (a flow has no step that chooses an option), a
    second `goto`, a pattern, a `beforeEach` (roll signs a service in with `checks.logins`). Nothing
    is guessed. A spec ends at a checkpoint: one is added after its last step where it doesn't, and
    only its first 5 checkpoints and 30 steps are kept, said. A spec the export wrote reads back to
    the same steps (its typed values aside: the export never wrote them). The person sees what was
    understood and what wasn't, picks the service it runs on, and gives its typed values: the
    literal the test typed, or `$X` for `process.env.X` (its `?? "…"` or `|| "…"` literal offered
    beside it, one click to give that instead), typed at each run from the preview's own
    environment as a sign-in's `$NAME` is (read as `flows` in roll secrets' audit; a preview without it stops the flow there, saying so;
    one left empty is given later in the flow's editor). Then `POST …/flows` with its steps: roll
    checks them as it does an edit's (`flows::check_steps`), a given value is sealed and masked as
    an edited one is (a `$NAME`, being no value, stays as written and what it reads is masked at
    each run), and an edit is held to the test's steps as a recorded flow's is to its recording's.
    It runs on that service of the repo whose previews have it (`repo` names which, where several
    do), as a recorded flow does where it was recorded.
  - **Where it runs.** In a browser run of its own beside the first service's screenshot run
    (`shot.js`, its checks' world, its budgets), on a copy of the preview's data run by the
    service its recording came from again (below), against each new head of every preview of the
    repo its recording came from, on that service (a project with several repos runs each flow only
    where it was recorded), main's preview too. A flow recorded on another service than the first
    (`api`) replays on that one, in a flows' run of its own on fresh copies (`api@flows`), shut in
    as the first's is ("What the run on the copy reaches": its own network, no other service's
    address): runs of each service's flows side by side ("Hundreds of flows, side by side"). Its
    flows sign in with that service's own sign-in ("Signed in on every service" below), or run
    signed out where the project gives it none. Until 2026-12-09 only the first service's recordings made flows, because the run on copies
    was the first service's; nothing in it was, and `<service>@flows` resolves any service's. Each checkpoint is a page of
    its own, `flow:<name>.<n>`, taken on one replay of the flow: the run loads the flow's page,
    replays its steps to its first checkpoint and takes the picture and its checks as it does a
    state's, then goes on from that page to the next checkpoint, and so on. A flow with three
    checkpoints places its order once, as the person who recorded it did, not once a checkpoint.
    They're
    screenshotted, checked, compared with main's same checkpoint, grouped, reviewed and accepted
    as every other page, so a required `visual_review` holds the change on them. A flow made, or
    its steps changed, is replayed at once by main's preview only (its repo's default branch's,
    or the project's baseline: what stories are taken again for), at the head it serves, so a
    change has main's checkpoint to be compared with; branch previews and the changes' own replay
    it at their next push. Main's preview keeps which flows it was last asked to replay, as the
    run starts: a run that fails is tried once more, as any screenshot is, and then waits for the
    flows or the head to change instead of starting a browser at every converge. A checkpoint is
    one of its flows' run's pages, which takes every checkpoint of its share: 40 at most
    (`flows::RUN_PAGES`), a hard budget of its own beside the screenshot run's 10
    (`runtime::pages_budget`; `shot.js` and `browsers.js` take as many), and a project's flows hold
    200 checkpoints in all (a make or an edit past it is a 409: `flows::MAX_FLOW_PAGES`), so a
    project at its limits has none cut. A checkpoint its run brings nothing back of
    (a page that broke without a word, a report that couldn't be read) is no pass: it fails its
    flow at that checkpoint's step, `its checkpoint wasn't taken`, and holds as any failure does.
  - **Compared only with the same steps.** Each checkpoint's picture keeps a digest of what it
    shows: the flow's page and its steps up to that checkpoint (its earlier checkpoints among
    them: the one replay took every step before it, assertions too, and why it stopped, where it
    stopped short), the flows replayed before it in the same run (its share of its service's), whole (the data it
    starts on is what they left on the copy), whether it ran on a copy or on the preview's own
    data, and the engine where it isn't Chromium (Chromium's digests are as they were before other
    engines). A change's checkpoint is compared with main's at the change's merge base
    only when the digests match, so a flow edited after a change branched (the change still on
    the old steps, or main's history still on them) is never a diff of the edit's, and one made
    after the merge base has nothing there. Such a checkpoint isn't compared and never holds the
    change: it says `no baseline yet` (the page's `base_none`, in the sheet under its picture)
    until the change's next push meets main's of the same steps. A step changed after a
    checkpoint keeps that checkpoint's baseline; a flow added, edited or deleted before it (by
    name, the order they run in) doesn't.
  - **A failed flow's run as a replay** (Playwright's trace viewer, Meticulous's replays). A
    failed flow used to leave one picture and one sentence: its result is the step it failed at
    and why (`last_run.failed`, `{step, why}`), and the checkpoint taken where it stopped. Now its
    run is kept too, as a session replay, so the team watches what the page did step by step,
    with its console and network.
    - **Recorded.** Every Chromium flows' run puts session replay's own recorder (`recorder.js`)
      into each of its pages, in the page's own world before its scripts, as a person's page has
      it (its console's errors and warnings, its uncaught errors, the requests its browser timed),
      with nowhere to send anything. Main's runs have it too, so both sides' pages run the same
      code, but hand nothing back. A run that may keep recordings (below) takes a failed flow's
      where it stopped, while the page is still the preview's: a step that couldn't run, an
      assertion that didn't hold, its 20 s up, its page broken. `shot.js` hands it back with the
      run's result, the way coverage is (`$OUT.recordings.json`): the recorder's JSON as the page
      gave it, and when each step up to there started on the page's clock, roll's word (a step
      before its page's document began isn't on it). At most 5 a run and 8 MiB in all
      (`recording::FLOW_TAKES`, `FLOW_LINE_MAX`), the first that fail. A flow that passed, or that
      roll stopped before a value to give, hands back none, and so does a checkpoint whose
      picture differs from main's: that's a page under review, not a failed run. A flow that
      failed on timing and was tried again keeps its second try's, where it failed again. A run
      whose page left the preview's origin keeps none (its page is another site's). Firefox's and
      WebKit's runs (`browsers.js`) record nothing yet.
    - **Kept.** Only on a preview that isn't main's, where recordings can be kept sealed, and on a
      fork's preview as its sessions are: only at a head a writer approved. The project's
      `sessions` rule doesn't decide it: that's about its people's sessions, and this is roll's
      own browser. Cleaned as a session's recording is, by the same Rust (`recording::clean`: no
      script, nothing active, what was typed masked again), its lines masked with the preview's
      values (none kept where the masks can't be read), then roll's steps placed on its clock
      (`{k: "step", n}`, `why` on the step it failed at; one a page sends is dropped:
      `recording::flow_run`). Its page was served inside the run's container, so it lists no
      pictures or fonts for roll to keep: its pictures show as boxes, and its text in the
      player's fonts. It's kept sealed and bound to the project, the flow and the run
      (`flow_recordings`), beside the flow's last run: the next run replaces it (main's with
      none), and it goes with its flow and its project. It counts toward the project's sessions'
      bytes (`PROJECT_SESSION_BYTES`), and is capped the same way: past them the oldest go,
      sampled sessions first, then sessions and flows' recordings alike by when each was kept.
    - **Watched.** A failed flow's row in the flows list has "Watch the run" where its last run
      kept one (`last_run.recording`): the session player, loaded on first use, opens on the step
      it failed at, which is marked on the scrubber, with each step's start in the console tab
      (why it failed on that step) beside the page's errors, and the Network tab's waterfall of
      what its browser timed. Read as the flow's results are (`GET …/flows/{flow}/recording`).
    - Tests: `shot::a_failed_flows_run_comes_back_with_its_recording_and_a_passing_ones_without`
      (real Chromium), `store::tests::a_failed_flows_recording_is_masked_capped_and_goes_with_its_run`,
      `engine::a_failed_flows_run_on_a_change_keeps_its_recording_and_mains_keeps_none`,
      `preview-replay.test.tsx` ("watches a failed flow's run from the step it failed at").
  - **On a copy of its data.** A flow's steps act: a "Place order" places one. Replayed on the
    preview's own branches, every run added to what the last one left (main's preview too, at
    every flow made or changed), so the checkpoints drifted run after run, and a flow's writes
    stayed in the data a person was using. So a screenshot run's flows run on a copy.
    - **When.** Once a screenshot run, before its flows: a copy-on-write copy of every one of the
      preview's branches (`Brancher::snapshot`, as a restore point and an earlier push's copy are
      made), named `<preview's branch>-f`, so one a crash or a failed delete left behind is found by
      that name where its product makes it (a branch of the project for Postgres; of the
      preview's own branch for Redis, NoSQL, buckets and search: `Brancher::find_snapshot`) and
      deleted before the next is made, and the teardown deletes one too (before the preview's
      branches: roll storage won't delete a bucket that has a branch). Never the preview's own
      branch or its parent, whatever a product answers; a search copy found that way has its data
      keys revoked by their name, as it has no record of them. The first service runs
      again on them as `<service>@flows` (the revision the preview serves, the copies' variables
      in place of its branches', a host of its own no visitor reaches) and the flows' checkpoints
      are taken there, in a browser run of their own (`PAGES_ONLY`: its first page is loaded and
      signed in on, but its link check, accessibility and phone width are left to the run beside
      it). Then that run stops and the copies are
      deleted (`delete_snapshot`), whatever happened. A product that fails to make a copy fails
      the screenshot run, which is tried once more as any is: never run on the real data instead.
    - **Nothing is put back.** The preview's branches are never written by a flow, so there's
      nothing to undo: the next run starts from them as people and the preview's own code left
      them. Putting a restore point back after each run was the other way, and it costs more and
      holds less: a put-back is a converge step, so the services sleep while it's replaced and
      visitors wait (12.8 s back to ready for Postgres, #897); Redis and NoSQL go back to a
      whole second, so what was written in the fraction of a second before the point was taken
      is lost; a stream
      comes back under a new id and its services are deployed again; buckets can't be put back
      at all; and whatever a person wrote while the flows ran would go with the flows' writes.
      Taking a point only when nobody visited since the last run would leave main's preview,
      which people use, drifting. A copy costs what saving a point does plus one cold start, and
      it never touches what serves.
    - **Within a run.** A run's flows (its share, below) run one after another, by name, on its
      one copy, each replayed once from its page's load: so a checkpoint shows the copy plus what
      the flows before it in its run did and its own flow's steps up to it, each once. Its digest
      covers all of that (above), so it's compared only with main's checkpoint that got there the
      same way. A fresh copy and run per flow would cost about 12 s a flow more (the copies, a
      cold start, a browser run and the deletes, measured below), up to 20 minutes of runs for a
      project's 100, for comparisons the digest already keeps honest.
    - **Main's and the change's.** Equivalent data here: each side's flows start from a copy of
      its own preview's branches as they are when its run starts, both branches of the same
      parents, masked by the same rules, seeded by the project's seed and migrated by each head's
      release, and neither holding anything a flow wrote before. What can still differ is what
      differs for every page roll screenshots: the parent's rows between the two branches being
      made (main's preview was branched earlier; `reset_every` and a reset narrow it) and what
      people did by hand in either preview. A flow's own writes, repeated at every run, no longer
      do.
    - **What the run on the copy reaches**, as a replay's run: nothing outside roll (`egress:
      "roll"`, no `egress_hosts`), so no payment, webhook or message leaves, and the intercepted
      connections ("Keys a preview never holds") are never made: a page that needs one shows its
      error, alike on main's and the change's. Its mail is caught, as replay's run's is, into the
      preview's own Mail tab (bounded as every caught mail), so a flow that sends one shows what
      it sent and nobody gets it. No crons, no traces, no `ROLL_PREVIEW_KEY`, and none of the
      services' `ROLL_PREVIEW_URL_*`: the preview's other services aren't run on the copies, and
      the run reaches none of them. Its service and the browser that takes its pictures share one
      network namespace on the preview's internal network (`egress: "roll"` whatever the
      project's), whose resolver answers only the network's own names: another service's address
      on roll (`api-pr1-shop.preview.roll.sh`) doesn't resolve there, the internet and the
      preview's open network (where an `"open"` project's services run) are unreachable, and without
      `ROLL_PREVIEW_KEY` roll's proxy would refuse it anyway. So a page that calls another service
      by the URL it was built with gets an error on the copy, alike on main's and the change's,
      and nothing it does reaches that service's data. Measured on ai-server (2026-12-07): a
      container made as the run is (an internal network, `--dns 192.0.2.1`) got `SERVFAIL` for a
      public name and "Network unreachable" for 1.1.1.1 and for a container on the default bridge,
      and reached only a container on its own network by its Docker name. The activity says so on
      each run of a preview with more than one service ("api didn't run on the copies and the run
      reached none of it"). Running the others on copies too would cost a cold start each (about
      the run's own 5.7 s with its browser run, below) and still not reach them: a page's URLs for
      them name the preview's own hosts, which the browser would have to be pointed elsewhere for.
      Until 2026-12-07 this said the opposite (that such a call reached the service as it
      serves), which the network never let it.
    - **Masks, release, seed, sleep.** The copies are made from the masked branches, so they're
      masked as the preview serves them, and they live only for the run: none outlives a change
      of the rules, so none is ever read under other masks than the branch had. They're made after
      the converge that readied the head, so its release has run and its seed's rows are there;
      neither runs on a copy. The flows wake nothing of the preview's own: only `<service>@flows`
      starts (the run's other pages wake the first service, as they always have).
    - **On roll apps.** A service roll apps runs (its proxy takes no run from roll) gets the same
      copies, and its flows run in a view of its `pv-` environment instead of `<service>@flows`
      (roll apps' `PUT …/views/flows-<n>`, docs/apps/http-api.md "Views"; `n` the run's, as the
      copies' `-f`, `-f2`… names): the environment's active deployment again, its image never
      rebuilt, with the copies' variables over the environment's own (the branches' names as roll
      swaps them for `<service>@flows`, and each link to a branched parent from its copy, as a
      deploy sets them; only names the environment has, never `ROLL_PREVIEW_KEY`). The deployment
      is read once a view and every ask names it, so a push deploying while the view starts
      doesn't move it; roll apps' 409 `name_taken` (a view of that name of another deployment)
      fails the run, tried again later, never on the preview's own data (its other 409s are
      "Where it can't" below). roll asks for it
      again every 0.5 s until it's `ready` (within the flows' time: past it, the run is `late`),
      then the browser joins that view's instance on the service's holder (`ShotOptions.view`),
      never the live one. A view is shut in whatever the environment's egress, takes no traffic
      but its own and has the environment's `untrusted` (a fork's preview runs no flows anyway). A link
      it has no copy of (a Redis or a bucket previews doesn't branch) gets no relay on the view's
      network (roll apps' `unreached`, #2544), as `<service>@flows` reaches nothing it wasn't given
      copies of: the activity names those variables ("web's view on the copies reaches none of
      CACHE_URL (no copy of theirs), …") when they aren't what it last named for that service,
      so a flow that failed calling one says why.
      It's deleted with the copies after the run, whatever happened: the run failed, or the flows'
      time ran out. One a crash left goes by its name, as the copies do: before a run makes
      `flows-<n>`, and every `flows-<n>` of the preview's services with its leftover copies. Each
      run is a view of its own (side by side up to roll apps' 8 an environment).
    - **Where it can't.** A branch whose product can't copy one (queues and tasks), or a service
      on roll apps where no view can be had: a roll apps that predates views (its health has no
      `views: true`), a view that fails or can't be made (the environment at its 8, `limit_reached`;
      a runtime that can't shut one in, Fargate's 409), or a holder that predates views (its hop
      answers 404, and the run is never taken in the live instance instead). The flows then run on
      the preview's own service and data, as before, and what they write stays; nothing is held
      (the view and the copies go first), and the activity says why ("…: web runs on roll apps,
      which here takes no run on a copy of the data (it predates views)"). Never some branches copied and
      the others shared: a run on copies beside the real queue would be a second consumer of it,
      taking messages the preview's own service should. Each such run says so: in the activity
      ("its flows ran on the preview's own data, and what they wrote stays: queue:jobs can't be
      copied"), on each flow's last run (`own_data`) and in the flows list. Its checkpoints are
      compared only with main's taken the same way (the digest).
    - **Cost**, measured ("Measured on this machine", "Flows on a copy"): about 16 s more for a
      screenshot run with flows, most of it Postgres's copy (4.4–5.2 s; every other kind's is
      under 0.3 s) and the run's cold start and browser run (5.7 s); nothing while no flow runs.
      Putting a point back instead would cost about as much for Postgres, and the services'
      sleep and cold start on top, in front of the people using the preview.
  - **In Firefox and WebKit too** (Percy's and Chromatic's browsers; `checks.flow_browsers`:
    `firefox`, `webkit`, `webkit-phone`, opt-in per project, beside the flows in the previews
    settings). Each engine is a flows' run of its own, beside Chromium's (side by side, as
    `checks.browsers` runs beside the screenshot run), on fresh copies of every branch of its own
    (made and deleted as Chromium's are, `<branch>-f2` and on) by a `<service>@flows-2` and on of
    its own: never the copy Chromium's run writes to, so each engine's flows start from the data
    Chromium's did. Its checkpoints are pages of their own, `flow:<name>.<n>@firefox`, with a digest of their own
    (the engine in it), compared only with main's in the same engine and the same steps, and
    reviewed, accepted and held as Chromium's are. Each engine's replay is its own result
    (`visual_review.flows[].engine`): a flow that fails only in WebKit is `failed` there, its
    checkpoint under review, and named so everywhere ("Flow checkout in WebKit failed at step 3"
    in `roll/visual`, the comment and the landing's blocker; "checkout flow in WebKit failed at
    step 3" in the sheet), while its Chromium result passes. A timing failure is tried once more
    in the engine it failed in, as Chromium's is. The flow's last run keeps each engine's outcome
    (`last_run.engines[]`: `{engine, failed?, retried?}`), and each engine its own history
    (`engine_recent`, "A flow that flakes on main, set aside per engine").
    - **How.** `browsers.js` in the other browsers' image (Playwright's Firefox and WebKit, the
      one `checks.browsers` builds), in the service's network and locked down as that run is,
      signed in first as Chromium's run is. It replays as `shot.js` does: each element waited for
      up to 5 s, the 20 s a flow, the origin kept, timing told apart by the page's own document's
      unanswered requests and its load, writes to another origin said (`sent_elsewhere`). Its
      lookups and assertions go through Playwright's locators, which run in Playwright's utility
      world (the page's DOM, none of its JavaScript), as `shot.js`'s run in roll's own world; a
      click is dispatched to the element as `shot.js`'s `el.click()` is, typing sets the field's
      value and fires `input` and `change` as `shot.js` does, a key is the engine's own key press,
      and `present` is "some match has a box", Chromium's rule. It takes the picture and none of
      the checks (accessibility, links, words): those are Chromium's run's, so a given value is
      never in another engine's report. What its pages served (documents, the origin's own
      scripts, fetch and XHR answers: 40 bodies, 2 MiB each and 8 MiB in all, each path once, as
      `shot.js` keeps them) comes back with its pictures and is looked through for the preview's
      secret values with Chromium's (`check_served`): before 2026-12-09 only Chromium's were.
    - **Not on the preview's own data.** Where a service's flows ran on its own data (a roll apps
      with no view to be had, a branch that can't be copied), no other engine replays them: it would write into what
      people use once an engine more. The activity says so.
    - **Best effort.** A copy that fails or a browser that breaks in another engine leaves
      Chromium's results standing, said in the activity ("its flows on web couldn't be replayed
      in Firefox: …"); that engine's checkpoints from an earlier push are dropped rather than
      compared as this one's. Its containers' time until it broke is charged as Chromium's is.
      The change says so too (Percy's "browser not captured"): `visual_review.engines_missed[]`
      (`{engine, why}`, why `copies`: copies of the data couldn't be made for its run; `broke`: its
      run broke; `out_of_time`: the flows' 10 minutes ran out first; `nothing_back`: it brought
      back none of its checkpoints; `own_data`: the flows ran on the preview's own data), kept for
      the head the screenshot run took (`flows_missed`), in the sheet and the change's preview
      panel ("Flows not replayed in WebKit at this push: the flows' 10 minutes ran out first.
      Nothing waits on it.") and the pull request comment ("**Flows not replayed at this push** in
      WebKit: …. Nothing waits on it: Chromium's results stand."). It holds nothing: before
      2026-12-10 another engine's run the flows' time stopped failed its checkpoints, holding the
      change for a run roll didn't finish; now it's said, as one that broke is. Until 2026-12-10
      only the activity said any of it.
    - Turning an engine on replays main's flows there at once, at the head main serves, so the
      changes' next pushes have main's to be compared with. Main keeps how each engine went at its
      head and flows (`flows_engines`): one that came back with its checkpoints (or can't run
      there: on the preview's own data, copies a product can't make) is done; one whose run broke,
      ran out of its time or brought back none of its checkpoints is asked once more at the same
      head, as a failed screenshot run is, and then waits for the head or the flows to change.
      Until 2026-12-09 it kept only which engines it was asked for, before any ran: an engine
      whose first run broke was never replayed again at that head, so main had no checkpoint
      there and a change failing the way main does showed as `failed`, held under `required`,
      instead of `broken_on_main` (`mains_run_in_another_engine_that_broke_is_asked_once_more`).
      With runs side by side ("Hundreds of flows, side by side"), an engine is done only when
      every one of its runs (each share, on each service) came back with its checkpoints: one
      share's broken or stopped run asks the engine once more.
    - **At a phone's size** (`webkit-phone`: WebKit at 390 by 844 px, twice the density, touch on,
      as `checks.browsers`' `webkit-phone` takes the first page). Flows are recorded at a desktop's
      width, so a step's element is the first match shown there (a box: a menu hidden at that
      width is passed over for one that's shown), and a click, typing or key whose selector
      matches only what's hidden at that width (a desktop's nav link) fails the flow at its step,
      `click #cart: it isn't shown at a phone's size (390 px wide); the flow was recorded at a
      desktop's`, never dispatched to the hidden element as a desktop engine's step is. That's the
      flow's result at that size, its checkpoint pages `flow:<name>.<n>@webkit-phone`, compared
      only with main's in the same engine and size (the digest's engine). A flow that can't run at
      a phone's size fails the same way on main, so it's `broken_on_main` there and holds
      nothing; one a change breaks only at that size holds, as any engine's failure does. A
      flow's steps aren't adapted (a scroll is where it was on a desktop, and a hover menu a
      desktop opens by a click is a tap): the team edits the flow, or turns the size off.
  - **Hundreds of flows, side by side** (Meticulous replays hundreds of sessions at once). A
    service's flows are shared out, by name, in runs of 40 checkpoints at most
    (`flows::shares`): a run is filled before the next starts, so a flow's run and the flows
    before it there depend only on the flows before it, and one added, edited or taken out after
    it never moves it (its checkpoints keep their baselines; a project with 40 checkpoints or fewer
    on a service has its one run, and its digests, as before). Each share is a run of its own in
    Chromium and in each other engine, each on copies of every branch of its own
    (`<branch>-f`, `-f2` on, a name a run: `flows::run_index`) by a `<service>@flows`,
    `@flows-2`… of its own, made and deleted as the one run's were, so they go side by side:
    `flows::MAX_FLOW_RUNS` (6) at once a preview, and a node's every preview's within
    `ROLL_PREVIEWS_FLOW_SLOTS` (else one for every 4 cores, 1 to 12; a run is two containers of
    1 CPU), the others waiting for a slot. A service whose flows run on the preview's own data
    (roll apps, a branch that can't be copied) has its shares run one after another there, in
    Chromium only, as before. The whole flows' stage of a screenshot run has 10 minutes
    (`flows::FLOWS_STAGE`, about twice what a project at its limits takes in every engine): a
    run it leaves under 30 s to doesn't start, and one still going is stopped then (its browser's
    budget is what's left); in Chromium either fails its flows at their checkpoints, `its run got
    no time: the preview's flows have 10 min a screenshot run`, and holds as any checkpoint not
    taken does, said in the activity; in another engine it's that engine not run at this push,
    said on the change and held by nothing ("Best effort"). A timing failure's second try is in the same run's tag, on fresh copies
    again, within the same 10 minutes.
  - **The flows a change touches.** A change's push replays a flows' run (one share of a
    service's flows, in one engine) only when something it starts from changed since it last
    passed whole on that preview: the service's build (`revision`: a service of another repo
    the change doesn't build keeps its own), the release's head (`released`: its migrations ran
    on the data), the data's branches, the run's flows whole (its share's steps, stops and order),
    the engine, the project's rules (masks, hidden parts and sign-in among them) and whether the
    preview is given the flows' values (`flows_passed`, a runtime fact: each run's digest of these
    and the head it passed at, cleared before a screenshot's pages are kept and written after, so
    it never names checkpoints another run replaced). A run on copies shuts its service in (no
    other service's address resolves there), so a change to another service can't reach a flow:
    a change to `api` replays `api`'s flows and keeps `web`'s where `web` is another repo's
    build. Previews already keeps a push that touches only ignored paths from rebuilding at all
    (`ignore_paths`): no screenshot run, no flows. A run not replayed keeps its checkpoints as
    they are (their pictures, words, digests and results, compared again with main's at the
    change's merge base as any page is), and its flows keep their last run (`last_run`); a
    checkpoint kept says so (`pages[].kept_from`, `visual_review.flows[].kept_from`: the head it
    was taken at), in the activity ("its flows checkout on web weren't replayed at this head:
    nothing their runs start from changed since cs_2…"), the sheet and the change's preview
    panel ("passed at cs_2, not replayed since"). Only a run that passed whole is kept: one that
    failed anywhere (broken on main too), ran on the preview's own data (what it wrote stays, so
    the next starts elsewhere) or lost a checkpoint is replayed at every push, so a chance
    failure never stays. Main's preview always replays everything, so the baselines stay whole;
    branch previews too. What a run's digest doesn't hold: people's writes to the preview and the
    parent's rows between pushes (what already differs between main's and the change's data), and
    the values of its secrets (the project's, not the change's). A run whose only change is its
    service's code can be kept too, by what its flows ran on main (below).
  - **Flows picked by what a change's code reaches** (Meticulous replays the sessions that cover
    the code a change touched). Main's preview replays its flows in Chromium with V8's precise
    coverage on (the DevTools protocol's `Profiler.startPreciseCoverage`, function by function,
    `shot.js`'s `$COVERAGE`; Chromium only). At each of a flow's checkpoints the scripts from the
    preview's own origin that ran since the flow began are its, and so is what ran between flows
    (every flow's). Each script names the files its source map names (`sourceMappingURL`, else
    `<script>.map`; fetched only from that origin, no redirects, 16 MiB and 5 s at most, 20 s for a
    run's maps; a data: URL read in place). The map is read as JSON for its `sources`, its
    `mappings` and a digest of each file's `sourcesContent`. A bundler's runtime, a virtual module
    and `node_modules` aren't the repo's. A script with no map roll can read is said by its path
    (`unmapped`), an inline script by its page's. Where the mappings place the script's code (each
    segment by its generated line and column, in the script's own text, which V8 hands over and
    roll keeps only as its line starts) and the map carries a file's content, the flow also says
    that file's lines (`coverage::Lines`, as `<digest>:<runs>`): which hold code of a function that
    ran in the flow, by V8's innermost function range around the segment, and which only code of
    functions that never did. A file whose every naming script can't say so (no content, mappings
    that don't decode or fall outside the script, a script whose text changed between loads, past
    2,000,000 segments a map) says no lines.

    Workers' code runs in isolates of their own, and their coverage is taken there the same way:
    every dedicated worker (the page's, and a worker's own), shared worker and service worker is
    held at its start (`Target.setAutoAttach` with `waitForDebuggerOnStart`: the page's session
    for dedicated workers, the browser's for shared and service workers, as Playwright attaches
    them), its precise coverage started, then let go (`Runtime.runIfWaitingForDebugger`). Its
    scripts are taken at the page's takes and folded in by the same maps and digests: a dedicated
    worker's into the flow running when it ran them (it goes with its page); a shared or service
    worker's, all of them, into every flow it ran code in, and into every flow where it ran some
    between flows, as the page's code between flows is. Before each navigation of roll's own
    (a flow's start), each dedicated worker is paused (`Debugger.pause`) and taken once more, so
    nothing it runs before its page goes is missed. Soundness fails closed:
    - a worker script with no map roll can read: no flow of the run says lines (the script is
      `unmapped`, so its runs replay anyway);
    - a worker roll may not have seen all of: one already running when roll attached, one the
      browser made that roll didn't attach to (a cross-origin frame's), one whose coverage the
      browser refused, or one that ended between two takes without roll pausing it first (it
      closed itself, its page called `terminate()`, a flow's own click navigated away, a shared
      worker whose last page went, a service worker replaced): the run's flows keep no coverage at
      all, so their runs replay, and a change's flows view says why where one does ("replayed: a
      worker ended before roll could take its coverage"; `visual_review.flows[].replayed_why`:
      `worker_ended`, `worker_not_attached`, `too_many_worker_scripts`, from `shot.js`'s `why`
      through `coverage::Off` and the flow's kept coverage at that head; `worker_unmapped` for the
      lines only). Its scripts may be missing from the files the flows name, not only
      from their lines, and a file no flow names could otherwise be kept as another run's code.

    Measured on ai-server (2026-12-13, under a load of 36 to 53 from other work; the run of 8 flows
    and 24 checkpoints the lines' overhead was measured on (#2500), its 300-file map carrying its
    content; 3 interleaved runs each, medians; `~/.cache/rpv/cw/measure`): with a dedicated worker
    running the 4,000-function script at every click, the run took 46.1 s and said all 300 files'
    lines, where main's took 45.7 s and said none (+0.4 s, under 1%); with no worker, 45.7 s
    against 45.5 s (within the runs' spread).

    What a flow that passed ran is kept per flow and per revision of its service main ran
    (`flow_coverage`, keyed by its steps' digest): file names, digests and line states only, never
    a script's source, bounded ("Bounds").

    A change's push then keeps a flows' run that would replay (its service rebuilt; nothing else
    it starts from changed but the release's head, whose code is never a browser's) only when
    every file that differs between the change's merge base and either the revision its kept
    result ran or the one the push builds is one roll can see and none is its flows' code, by
    main's coverage at that merge base (`coverage::pick`). Main's coverage is the merge base's, so
    what the change did before the kept run counts too (a change that made the run reach a file
    at its last push makes that file the run's code at this one), and so do a revert and main's
    changes a rebase brought in. Every file must be:
    - in the service's `checks.browser_paths` (gitignore-style, as `paths`): the paths only its
      browser runs. Coverage is the browser's; code the server runs too (rendered there, an API
      route, a server component) is never in it, so a project that sets none keeps replaying
      every run, as before;
    - changed in place (an added, deleted or renamed file may be found by a glob or a router);
    - none of what coverage can't see: `roll.toml`, a lockfile or what the build installs, a
      migration, a stylesheet (or a component with styles of its own), a page template, build or
      run configuration (`coverage::unseen_kind`);
    - either named by none of the run's flows' scripts and by some flow's on the service at the
      merge base (a file no flow's scripts name may have had all its code inlined into another's
      by the minifier, a constant or a small function, where no map names it, so it always
      replays), or named by the run's flows' scripts and changed only inside functions none of
      them ran (`coverage::inert`): every place the push changes it, in the merge base's lines
      (a Myers line diff against each revision), is inside the body of a function of at least three
      lines, not on its first or last line (which it may share with code outside it); the
      function's own lines (inside it, in no function of its) hold some code the maps place, so
      its code is where they say rather than inlined away; and none of its inner lines ran in any
      of the run's flows. Functions come from parsing the merge base's file (oxc: `.js`, `.mjs`,
      `.cjs`, `.jsx`, `.ts`, `.mts`, `.cts`, `.tsx`; a file that doesn't parse whole, one with a
      lone CR or a U+2028/U+2029 a bundler may count as a line, or one past 512 KiB has none), and
      every flow of the run that names the file must say its lines, of the merge base's very
      content (its digest), so a line is the line main built. A changed line outside every function
      (a top-level statement, a constant a minifier may have inlined anywhere) replays. A push reads
      at most 40 such files (`MAX_SHAPES`; past it, a file the run's scripts name is its code).
    And every flow of the run has coverage of its steps there, with no `unmapped` script (a script
    roll can't see into could be any file's). Otherwise the run replays, the activity saying why
    ("its flows checkout, cart on web are replayed: the change touches src/cart.ts, which its flow
    cart runs"; "…at line 16, outside any function of it that roll saw on main and none of its
    flows ran"). A run kept so keeps its checkpoints and last runs as one nothing changed for does
    (`kept_from`), saying why (`visual_review.flows[].kept_why`: `not_its_code`, else
    `unchanged`), in the activity ("…weren't replayed at this head: their code isn't in this
    change…"), the sheet and the change's preview panel ("passed at cs_2, not replayed since: its
    code isn't in this change"). It's a run's, not a flow's: a run's flows go one after another
    on the same copies, each from what the ones before it left, so one replayed means all of them
    are. So a service with one run (40 checkpoints or fewer, most projects) keeps it at a push
    that changes only functions its flows never called: a click handler no flow clicks, a page
    component no flow visits in the same bundle. Only Chromium's runs are
    picked: another engine's may run a script Chromium never loads (a polyfill for it), so its
    runs replay as before. Main's and branch previews always replay everything.

    What this rests on, past the browser's own: a minifier that moves a function's code into
    another keeps mappings to where it came from, as a source map is meant to (a constant it folds
    keeps none, and its line then replays), and doesn't keep a copy of a function it also inlined
    elsewhere and folded away; and what
    the build reads from the source as text rather than runs (a class name Tailwind scans for, an
    `import.meta.glob(…, { eager: true })` Vite hoists to the module's top) changes nothing a flow
    sees unless a function that ran says so. The server's code, other engines' and a flow rather
    than a run are in "Next".
    `a_change_keeps_the_flows_runs_its_code_isnt_in`, `a_flows_coverage_names_the_files_its_scripts_maps_name`,
    `a_single_run_service_keeps_its_run_when_the_push_changes_only_functions_its_flows_never_ran`,
    `a_flows_coverage_says_the_lines_of_a_worker_it_started`, `a_worker_roll_cant_cover_soundly_says_no_lines`.
  - **Bounds.** 100 flows a project, 30 steps a flow, 5 checkpoints a flow, 40 a run and 200 in
    all (five runs' worth, taken side by side). Picked from a flows' run measured on ai-server (2026-12-09,
    under a load of about 60 from other work; Playwright's image at the run's 1 CPU and 1 GiB,
    a small page whose flows click, place an order and check, `~/.cache/rpv/a67a-measure`):
    Chromium's run is linear at about 1.75 s a checkpoint (its checks included) after about
    3.5 s to start: 15 checkpoints 28.7 s, 30 in 54.9 s, 40 in 74.8 s, 60 in 107.7 s. Firefox's
    and WebKit's runs take the picture only: 30 checkpoints in 27.3 s and 26.5 s, 40 in 37.8 s and
    36.0 s. So a run of 40 takes about 75 s of Chromium, plus its copies and cold start (about
    16 s, "Flows on a copy"), and each other engine's about 40 s and its own copies; side by side,
    a project at its 200 takes about what one run of 40 does, about 90 s, where one run after
    another would take five times that (and every engine as long again before this, in one
    screenshot slot while other previews' screenshots waited). That's what a run of 40 is for: a
    real app's pages are slower than the measured one, and a page that breaks takes up to its
    90 s, so a run's own budget is bounded by its checkpoints (`90 + 55` s each, as before) and
    the stage's by its 10 minutes. Every run is charged as any screenshot run is ("Cost": its
    browser container's time at 1 GiB, each engine's and each share's run its own), and its
    copies and `<service>@flows…` as the preview's data and services are, while they live; side
    by side costs what one after another would (the same containers' time), only sooner. At the
    measured rate a project at its 200 checkpoints in Chromium is about 375 s of browser at
    1 GiB a push ($0.0015 at $0.0143 a GiB-hour), plus its five `<service>@flows` and their
    copies for about 90 s; each other engine about 200 s more. A run not replayed costs nothing
    ("The flows a change touches", "Flows picked by what a change's code reaches"). Main's
    Chromium runs read their coverage within their own time, charged as theirs: 500 scripts a
    flow, a map 16 MiB and 5 s, 20 s for all of a run's maps, 4,000 files a flow (`coverage::
    MAX_SOURCES`, 300 characters each) and 20 scripts without a map, the run's line 4 MiB; past
    any, the flow keeps no coverage there, so it replays. For lines: a script's text 16 MiB (only
    its line starts kept), 200,000 function ranges a script and 2,000,000 segments a map (past
    either, its files say no lines), 256 KiB of line states a flow (`coverage::LINES_BYTES`; past
    it, none) and 3.5 MiB for all of a run's (the flows with the most saying none first); a file
    that says none is its flows' whole code, as before. Kept for each flow's newest 5 revisions
    of its service on main (`HEADS_KEPT`) and 8 MiB a project (`PROJECT_BYTES`, the oldest going
    first), both in rolld's database beside the flows; a change reads at most 2,000 files a push
    (`MAX_CHANGED`; past it, every run replays). Measured on ai-server (2026-12-11, under a load of
    about 45 from other work; `~/.cache/rpv/cov/measure`): a run of 8 flows and 24 checkpoints
    whose page runs a 4,000-function script with a 300-file map took 44.3 to 49.6 s without
    coverage and 45.3 to 47.4 s with it (medians 44.8 and 46.5, three runs each, interleaved):
    about 1.7 s, 4%, within the load's spread, and its line 72 KiB (8 flows naming 300 files each). With lines (2026-12-12, under a load of 25 to 170 from other work; `~/.cache/rpv/covmap/measure`):
    the same run, its map now carrying its 300 files' content and mappings for every function and
    the click calling half of them, took 45.6 to 47.1 s (median 46.4) against main's coverage's
    45.1 to 50.8 s (46.5) and 44.9 to 46.2 s (45.0) without coverage, three runs each, interleaved:
    reading the maps' mappings and the script's text adds nothing past the spread, and its line is
    311 KiB (each flow's lines 39 KiB), what `flow_coverage` keeps a revision of it. `max_usd_month` caps it all, as every run. A replay waits for each step's
    element up to 5 s (the page may still be loading what the click asked for) and has 20 s for
    all of its steps, the whole flow's. The first step that fails ends it, and fails the flow
    there (below; a failure on timing is tried once more). A page that breaks while it's taken (a call the browser refuses, a renderer
    that crashed, or one that answered nothing for 90 s: its script is stopped) is said as broken
    and the run goes on to the next page; a flow's checkpoint fails its flow there, on a blank
    picture where the page gives none, and its later checkpoints are taken where it stopped. A
    flow stays on the preview's own origin: before each step, a page that has
    left it (a link to another host, a redirect) ends the replay there, failing at that step,
    and nothing is clicked or typed on it. A checkpoint is checked too, after its picture: a page
    another origin serves then (a click that navigated away just before it) is replaced by a
    blank page, its picture and checks with it, and the flow fails at the checkpoint, saying "the
    page left the preview's origin". A replay types and clicks only what the recording held: the
    editor may remove steps, fill a typed step's value, and add waits, checkpoints and assertions,
    but a click, typing or key on an element the recording didn't name is a 400.
  - **A failed flow is its own result**, not only a picture (Meticulous flags a replay that
    diverges; Chromatic's interaction tests fail on their own). A replay fails at its first step
    that can't run (an element that never appears, a key on nothing, a page that left the
    origin, the 20 s spent) or assertion that doesn't hold, and says which: `step_at` (1 on, of
    the flow's steps as listed, checkpoints counted) and why (`step`: `click #pay: nothing
    matched`, `text "Order placed" isn't on the page`, `path is /orders: it's /cart`). A reason
    never quotes what a flow of its run or their sign-in types, of whatever length: one that
    would, or that was too long to keep whole, says only what kind of thing wasn't so ("the text
    it expects isn't on the page"). The
    checkpoint after it is taken where it stopped, and so are the ones after that (the flow
    goes no further). roll stopping it before a typed step without its value isn't a failure:
    that checkpoint says only `step`, and the flow is `stopped`.
    - **Each flow's result** on a change's preview is in its visual review
      (`visual_review.flows[]`: `{name, state, failed?: {step, why}, page?, stop?, retried?:
      {step, why}, steady_on_main?, sign_in?, quarantined?}`): `passed`, `failed`, `broken_on_main`,
      `needs_sign_in` ("Signed in on every service"), `stopped` or `flaky` (below); and on
      the flow's last run (`last_run.failed`).
      Main's result for the same steps is the checkpoint's `against.flow_main` (`null`: it
      passed there), read from main's run at the change's merge base, else from main's latest
      run (which replays a flow at once when it's made or edited), whichever replayed the same
      steps (the digest above).
    - **It holds the change** through the project's `visual_review` rule, as a page under review
      does: a flow failed on the change and not the same way on main (main's same steps pass,
      fail at another step or for another reason, or main hasn't replayed them) puts its failing
      checkpoint in `visual_review.pages` with `failed`, whatever its picture, and the review is
      `changed` until someone accepts that page (not the change's author, as for any page) or a
      push fixes it. An acceptance carries to a later head only where that head's checkpoint
      didn't fail: a push that still fails there asks someone again, however alike its picture. `roll/visual` fails ("Flow checkout failed at step 1: click #add: nothing
      matched: fix it, or accept it in roll"), the comment says it, and with `required` roll
      code's landing waits ("its flow checkout failed at step 1, where main's doesn't: fix it, or
      someone else accepts it on its preview": at which step, not why, since every reader reads a
      blocker). On a public repository the status, the comment and the change, for who can't
      write there, say why only while anybody can open the preview (`access: "public"`); else
      they say at which step too. The same goes for the page's words against main's and an
      accessibility finding's markup: how many, and a link to roll. A rule of its own
      (`flows: off | check | required`) was the other way; the flows' checkpoints are already
      the visual review's pages, accepted, refused and carried forward there, so a failure joins
      them rather than needing a second rule, status and setting for the same pages.
    - **Broken on main.** A flow that fails at the same step for the same reason on main's same
      steps is main's, not the change's: `broken_on_main`, said in the sheet, on the change and
      under the checkpoint ("fails the same way on main"), and it holds nothing.
    - **A flow that fails only on timing is replayed once more** (Playwright's and Cypress's
      `retries`, Trunk's and BuildPulse's flaky tests). Flows replay the preview's own code on a
      cold copy of its data (above), so a replay can fail with nothing wrong in the change: a slow
      first request, an element that comes late, the 20 s spent. Meticulous serves recorded
      responses, so its replays are deterministic and it needs none of this; roll tells timing
      apart from a step that can't run, and tries a timing failure once more.
      - **Timing, or a step that can't run.** A failure is timing (`timing` on its checkpoint's
        report) when the flow's 20 s ran out, or when a wait ran out (a step's element, an
        assertion's 5 s) while the page was still loading: a request it sent in the last 10 s
        still unanswered, or its document not loaded yet. Anything else is a step that can't run
        and is never tried again: an element that isn't there on a page at rest, an assertion
        that's false on a page at rest, a page that left the origin, a page that broke while it
        was taken, a checkpoint the run brought nothing of. The browser decides, where it saw
        the page (`shot.js`). A request counts only when the page's current document sent it (a
        document that's gone, or a renderer that crashed, answers nothing for what it sent), and
        during the step whose wait ran out or the one or two before it (the page's load counts as
        one): what those steps asked for. One open since before them (a long poll, a beacon held
        open) was out before any of them asked anything, so the page is at rest for it; a miss
        then is a step that can't run. A long poll opened by the step before still reads as
        loading, which costs only the second try. (Until 2026-12-07 any request out in the last
        10 s counted, a gone page's too.)
      - **How.** Once a screenshot run, after its flows' run: the flows that failed on timing are
        replayed in one more flows' run, on fresh copies of every branch (made and deleted as the
        first run's are, `<branch>-f` again) by a fresh `<service>@flows`, with the same limits.
        The flows before the last of them are replayed too, in the same order, so each starts
        from the data it started from in the first run and in main's (what its digest says);
        only the flows that failed on timing take the second run's checkpoints, and every other
        flow keeps its first. Never on the same copy: a flow that placed an order before its 20 s
        ran out would place a second, and its checkpoint would show two where main's shows one.
        Never on a warm service, and never with longer limits: the second try starts as cold as
        the first and main's did, so a change that made the cold start slower, or a flow that now
        takes 25 s, fails both tries and holds; only chance is forgiven. Not where the flows ran
        on the preview's own data (a roll apps with no view to be had, a branch that can't be copied): a second try would
        write a second time into what people use, so the failure stands, and the activity says it
        wasn't tried again and why. Nor where a page of the flows it would replay sent a write
        (POST, PUT, PATCH, DELETE, anything but GET, HEAD and OPTIONS) to another host than its own
        origin during the first try (`sent_elsewhere` on its checkpoint, the browser's word, 5
        hosts at most): that host is outside the copies, so a second try would send it again. The
        run's network lets nothing out (above), so this only holds if that ever changes, and it
        costs a set of host names in the browser. Bounded: one more run a screenshot run and never a third try,
        at most the first run's checkpoints (40) under the same budgets, about 16 s more ("Flows on
        a copy"), only when a flow failed on timing. A second run that can't be made (a copy that
        fails, a browser that breaks) leaves the first try's failure standing, said in the
        activity.
      - **Flaky.** A flow that failed on timing and passes on its second try is `flaky`: it holds
        nothing, its checkpoints are the second try's (compared with main's as any are), and its
        result keeps how the first try failed (`retried: {step, why}`). It's said in the visual
        review (`visual_review.flows[].state`: in the sheet and the change's preview panel,
        "passed on its second try; its first failed at step 3: its 20 s were up"), in the
        activity, and on the flow's last run (`last_run.retried`).
      - **A timing failure that persists holds**, as any failure does: failed on both tries, it's
        `failed` at the second try's step and why (`retried` keeps the first's), unless main's
        same steps fail at the same step the same way (`broken_on_main`, above). Main's result is
        after its own second try: a flow flaky on main counts as passed there. Holding only where
        main's same steps passed within the limits was the other way, and it lets a failure
        through: a change whose page never stops loading at step 2 would pass whenever main is
        slow at step 9.
      - **How often.** Each flow keeps its last 20 runs' outcomes on main's previews
        (`last_run.recent`: `passed`, `failed`, `flaky` or `stopped`, oldest first) and, apart,
        its last 20 on every other preview (`recent_changes`): a change's code is its own, so its
        flakes say nothing of main's and main's say nothing of it. An edit of its steps starts
        both again: how often the old steps were flaky says nothing of the new ones (a run of the
        old steps that ends after the edit records nothing). The flows list says
        "flaky in 3 of its last 20 runs on main" and "… on changes": a flow that's often flaky
        wants a wait, or an assertion where it's slow. (Until 2026-12-07 one list held every
        preview's runs, whatever the steps.)
      - **Flaky only on the change.** A change's flow that's flaky where main's last runs of the
        same steps (at least 5, `STEADY_RUNS`) never were says so
        (`visual_review.flows[].steady_on_main`: how many of main's runs there are; in the sheet
        and the change's preview panel, "main's last 7 runs of these steps never needed a second,
        so this change may have made it slower"), and still holds nothing. Holding it was the other
        way: one flake is chance as often as not, and the second try passed under the same limits
        on as cold a start; a change that really made the flow slower fails both tries more often
        than not, and that holds. Said, a person can look; held, every chance flake on a steady
        flow would wait for someone to accept it, which is what the retry is there to spare.

  - **Signed in on every service** (Meticulous's and Cypress's per-app sessions;
    `checks.logins`). `checks.login` signs the first service's pages in; an admin or API service
    recorded signed in would replay signed out, fail at its first step on main too, and read as
    `broken_on_main`: holding nothing and saying nothing. So a project gives each other service a
    sign-in for its flows, by the service's name (`{"admin": {"page": "/login", "steps": […]}}`,
    10 services at most), the same shape as `checks.login`: a page of that service's and its
    steps, a `type` step's text `$NAME` (a variable of the preview's own environment, resolved at
    the run, never kept) or a value of its own, which is sealed whole with the deployment key
    (bound to the project and `checks.logins.<service>`), answered `***` by `GET …/settings` to
    every reader (a write that sends `***` back keeps it), and masked wherever the preview's words
    are kept, as `checks.login`'s. Every flows' run on that service (`<service>@flows…`, each
    engine's and each share's) signs in with it first, on its own copies; the first service's runs
    take `checks.login` where `checks.logins` names it not. A fork's preview is never given one,
    even at an approved head (its code would get what's typed): its flows run signed out, said in
    the activity. The activity says how each service's flows signed in ("its flows on admin signed
    in through /login first", or "ran signed out: the project gives admin no sign-in for its flows
    (checks.logins.admin)" once the project signs in anywhere). The sign-in is part of what a run
    starts from ("The flows a change touches"), so giving or changing one replays that service's
    flows.
    - **Saying it needs one.** The browser says when a flow's replay failed on a page that asked
      to sign in: a password field shown (a box, in roll's world), or the preview's origin
      answering 401 or 403 to the flow's document or a fetch since its replay began (`signin` on
      the checkpoint's report; `shot.js` and `browsers.js` alike). roll keeps it only from a run
      that wasn't signed in. A change's flow that fails at the same step the same way as main's,
      and stopped at a sign-in, is `needs_sign_in` (`visual_review.flows[].sign_in`: the service),
      not `broken_on_main`: it holds nothing either, and the sheet, the change's preview panel and
      the comment say what's missing ("users flow stops at a sign-in on main too (step 1: …):
      admin has no sign-in for its flows, so they run signed out; give it one in the previews
      settings"). The flow's last run says so too (`last_run.needs_sign_in`). A change's own
      failure at a sign-in, where main's passes, is the change's: `failed`, held as any is.
    - **On the dashboard**, beside the flows in the previews settings ("Flows' sign-ins": a JSON
      object of each service's `{page, steps}`, as a page state's, shown as roll answers it).
    `a_flow_on_another_service_signs_in_with_its_own_and_says_when_it_needs_one`
    (`tests/engine.rs`), `a_flow_that_fails_at_a_sign_in_says_so` (`tests/shot.rs`: Chromium's and
    Firefox's runs), `preview-settings.test.tsx`.
  - **A flow that flakes on main, set aside per engine** (Cypress Cloud's flaky-test management,
    Buildkite's quarantine). A flow that needs its second try on main often enough fails both
    tries now and then, and then holds changes it has nothing to do with; one flaky only in WebKit
    is no reason to set Chromium's aside.
    - **History per engine and per version.** Each engine's runs are kept apart: `recent` and
      `recent_changes` are Chromium's, and `engine_recent[]` (`{engine, recent, recent_changes}`)
      each other engine's, the same 20 runs each (`RECENT_RUNS`), oldest first, on main's previews
      apart from the others'. They're of one version of the flow's steps (`last_run.version`): an
      edit starts every engine's again, and a run of the old steps that ends after the edit
      records nothing (until 2026-12-10 it counted toward the new steps).
    - **Quarantine.** A flow is in quarantine in an engine while main's runs there since its last
      clean streak, within those 20, hold 3 or more that passed only on their second try
      (`QUARANTINE_FLAKES`: one run in seven needing a retry, about what fails both tries often
      enough to hold someone). A clean streak is 5 runs on main in a row that passed on their
      first try (`QUARANTINE_CLEAN`, the `STEADY_RUNS` that make a change's flake worth saying):
      it comes out after one, and a flake after it starts the count again, so one chance flake
      never puts it straight back. Both read main's runs only: a change's flakes are its own code's.
    - **What it does.** It still runs, in every engine, and reports: its checkpoints are taken,
      compared with main's and shown, its result says how it went
      (`visual_review.flows[].quarantined`: `{flaky, runs}`). But it never holds the change in
      that engine: none of its checkpoints there are under review, whatever their pictures or
      failures, so `roll/visual` and roll code's landing don't wait on it. The sheet, the change's
      preview panel and the comment say it's in quarantine and why ("in quarantine in Firefox:
      flaky in 3 of main's last 8 runs, so it holds nothing until main runs it cleanly 5 times in a
      row"). Its other engines are as they were.
    `a_flow_flaky_on_main_is_quarantined_in_that_engine_until_a_clean_streak`,
    `a_flows_history_keeps_main_apart_from_changes_and_restarts_after_an_edit` (`tests/engine.rs`),
    `preview-flows.test.tsx`.
  - **Whose recordings.** Only a team visitor's: a session (only ever kept for a team visitor), or
    a note's recording that a team visitor's page sent (never a share link's guest's). Never from
    a fork's preview, whose page is a stranger's code, and so are its selectors. Any of the
    preview's services' (the flow replays on that service). A flow never runs on a fork's preview
    until a writer approved the head it serves (`trusted`, or the approved head running, as sessions
    are kept), and runs signed in where its service has a sign-in (`checks.logins`, the first
    service's `checks.login`), never on a fork's preview.
  - **Kept per project** (`flows`): each flow's name (as a state's, `a-z 0-9 -`), page, steps,
    the steps its recording gave (what an edit is checked against), where it came from (the
    preview, and the session or note), who made it and when, who last changed it, and a version
    that each change raises. A write that names an older `version` is a 409. Every make, change
    and delete is written to `flow_log` (who, when, which version), which the list answers. A
    flow's last run is on its row: the preview, the head, when, what each checkpoint said, and
    the data it ran on (`on_copy`, or `own_data`: why it ran on the preview's own), how its first
    try failed where it was tried twice (`retried`), and its last 20 runs' outcomes on main's
    previews and on the others, since its steps last changed (`recent`, `recent_changes`).
    Only people who manage the project's previews make, change or delete flows (roll-access's
    `admin` on the project, as the project's rules are: a project's admins and owners); whoever
    reads the project's previews lists them.
  - **On the dashboard.** Under a session's or a note's player, "Make a flow from this" asks for
    a name and makes it, saying what the recording gave ("6 steps; 1 typed value to give"). The
    project's previews settings list its flows (name, the service it runs on and its page
    (`admin:/users`), steps, values still to give, last run) under how many of the project's 200
    checkpoints they take ("199 of 200 checkpoints"), each opening its steps: give a typed step's
    value, put a checkpoint after a step, take a step out, rename it, delete it. A checkpoint
    past the project's 200 can't be put in (the editor says how many the other flows take), rather
    than being refused by the save's 409. A flow's checkpoints show in the visual review as
    "checkout flow · 1", with the step it stopped at, in the sheet's States row. A flow whose last
    run was on the preview's own data says so under it in the list, and why. A flow's last run
    says "passed" or "failed at step 3: …" in the list, and the editor marks that step. The
    editor adds a check after any step or first ("text is visible", "element is shown",
    "element isn't shown", "URL path is"). The preview's sheet and the change's preview panel list
    each flow that didn't pass: failed (red), broken on main, stopped, or flaky (passed on its
    second try, with how its first failed); a failed checkpoint in the review says "failed at
    step 1" where a page says its percent. A flow's last run in the list says when it passed only
    on its second try, and "flaky in 3 of its last 20 runs on main" (and "… on changes") where it
    was; a change's flake where main never was says that main's last runs of it never needed a
    second. With other browsers on (a toggle beside the flows), each engine's failure is said with
    its engine: "checkout flow in WebKit failed at step 3" in the sheet and the change's panel,
    "failed in WebKit at step 3" in the list, where Chromium's passed (and "in WebKit at a phone's
    size" for `webkit-phone`, its checkbox "WebKit, phone"). A flow not replayed at the change's
    head is listed there even when it passed, saying whose result it is ("checkout flow passed at
    cs_2… , not replayed since: nothing its run starts from changed").
  `a_flow_from_a_recording_replays_and_its_checkpoint_is_reviewed`,
  `a_typed_step_without_its_value_is_never_replayed`, `a_forks_preview_runs_no_flow_before_approval`,
  `a_flow_edited_after_a_change_branched_is_no_false_diff`,
  `a_flow_edit_rescreenshots_only_main_and_a_failed_run_waits`,
  `a_failed_flow_holds_the_change_unless_main_fails_the_same_way`,
  `a_timing_failure_that_passes_on_its_second_try_is_flaky_and_holds_nothing`,
  `a_step_that_cant_run_is_never_tried_again_and_holds`,
  `a_timing_failure_that_persists_holds_unless_main_fails_the_same_way`,
  `a_flows_retry_never_sends_a_write_outside_the_copies_twice`,
  `a_flows_history_keeps_main_apart_from_changes_and_restarts_after_an_edit`,
  `a_project_at_its_flow_limits_gets_every_checkpoint_taken`,
  `a_flow_replays_in_each_engine_the_project_asks_for_and_fails_there_by_name`,
  `a_flow_recorded_on_another_service_replays_there_on_a_copy`,
  `a_change_replays_only_the_flows_its_push_could_change`,
  `a_flows_given_value_is_masked_in_its_page_and_logs` (`tests/engine.rs`),
  `flows_share_out_in_order_and_a_later_flow_never_moves_an_earlier_one` (`flows::tests`),
  `a_flow_at_a_phones_size_fails_where_a_step_needs_a_desktops_width` (`tests/shot.rs`),
  `a_flow_with_several_checkpoints_replays_once`,
  `an_assertion_that_doesnt_hold_fails_the_flow_at_its_step`,
  `a_flows_run_takes_every_checkpoint_at_the_limits`,
  `a_flow_replays_in_firefox_and_webkit_as_in_chromium`,
  `a_page_that_breaks_doesnt_drop_the_flows_after_it`,
  `a_wait_that_runs_out_while_the_page_loads_is_timing`,
  `a_long_poll_doesnt_make_a_missing_element_timing` (`tests/shot.rs`: the real `shot.js`
  in Playwright's image, skipped without it), `assertions_go_anywhere_and_stay_bounded`,
  `an_unnamed_password_field_ends_the_flow`, `a_listed_flow_says_a_given_value_is_set_without_it`
  (`flows::tests`), `flow_routes_are_the_project_admins` (`roll-access`'s catalogue),
  `blockers_keep_changes_out_of_the_queue` (code-control's `tests/queue.rs`: a failed flow's
  blocker), `preview-flows.test.tsx`; on a copy of its data:
  `a_flows_writes_never_reach_the_data_the_next_run_starts_from`,
  `data_a_person_wrote_isnt_lost_to_a_flows_run`,
  `a_branch_that_cant_be_copied_runs_flows_on_the_previews_own_data_and_says_so`,
  `a_leftover_flows_copy_is_found_where_its_product_made_it`,
  `a_flows_run_on_roll_apps_runs_in_a_view_on_copies_and_deletes_both`,
  `a_roll_apps_without_views_runs_flows_on_the_previews_own_data_and_says_so` (`tests/engine.rs`),
  `a_flows_view_gets_the_copies_variables_under_its_environments_names` (rolld's
  `previews::services::tests`), `preview-flows.test.tsx` (`says when a flow ran on the preview's own
  data`). The checkpoint's origin check (`shot.js`) was checked by hand in
  headless Chromium.
- The open notes reach the pull request (Vercel's comments): the preview's own comment, updated
  in place, lists them (newest first, at most 10), each with its page, who and what as plain
  words (one line, markdown escaped: a note can't link, embed an image, mention or close
  anything), and a public preview's signed link to its crop (`screenshot.png?note=<id>`, a
  signature of its own per note, as the screenshot's). Resolved ones drop out on the comment's
  next update. `the_pages_notes_are_listed_as_plain_words`.
- Open notes across a project (Vercel's comments inbox, and its count on each deployment): a
  team with ten open previews sees which ones hold feedback nobody has answered, without opening
  each.
  - **The count.** Each row of `GET /v1/previews` says `notes: {open, unanswered}` when its
    preview has any: the notes nobody has resolved, and how many of those nobody but their author
    has said anything under. `?notes=open` keeps the previews with any, `?notes=unanswered` those
    with one that waits. A preview being deleted counts none (its pages are going).
  - **One read, not one per preview.** The list reads its rows' notes together: one query of roll
    code's reviews for all their changes (`Db::preview_note_reviews`: comment reviews that start
    as a note or a reply, not dismissed; 200 changes a query), one of the notes previews of no
    change keep themselves, and one of what previews keeps as resolved (`Engine::open_notes_in`).
    A preview's own `GET …/notes` reads through the same three.
  - **The project's notes.** `GET /v1/previews/projects/{project}/notes` lists them across the
    project's previews, newest first, a page at a time (50, at most 100; `next` is the `after` of
    the page that follows). Each note names its preview, that preview's title, its change (or
    `null` and its `branch`), repo and number, and says `unanswered`. `?state=unanswered` keeps
    those. A preview being deleted has none.
  - **Who reads what.** A note is its preview's. A signed-in person gets the notes of the
    projects they're a member of (another's project is a 404, as every project route is), and
    within one only the previews their role reads. A token gets the notes of the previews its
    grant reads: one that names two of a project's previews sees those two's notes and no
    others. The handler narrows by the gate's own decision before it pages (`roll_auth::Reach`
    for a person, the token's `Grant` otherwise), and the catalogue filters the answer by each
    note's `preview` too.
  - **Outside words.** A guest's note is `outside`, as in `GET …/notes`. So is every note on a
    fork's preview, replies too, whoever left it: its page's code chose the path and the
    element's selector, and its title is its author's. roll MCP's lockdown withholds them
    (`previews_project_notes`), and the dashboard shows them as text with an "outside the team"
    tag.
  - **Where.** The Previews tab's rows say `2 notes`, in the accent only while one has no answer
    yet; "Has notes" filters the list, and a note nobody answered counts for "Needs you". The
    tab's **Notes** button (with the project's count) shows the project's open notes in the
    list's place (`?view=notes`), All open or Unanswered. Pressing one opens its preview's sheet
    with that note's thread, to reply or resolve; a resolve there reads the notes and the counts
    again. `roll preview ls --notes [unanswered]` and `roll preview notes --project <project>
    [--unanswered]` from a terminal; `previews_list` (`notes`) and `previews_project_notes` in
    roll MCP.

  `a_projects_open_notes_across_its_previews`.
- A note is a thread (Vercel Comments' replies): its Reply opens roll (`?fb_reply=<review id>`)
  on the same view, the note with its replies, a reply box and Resolve. A reply is a `comment`
  review on the change starting "**Reply on the preview** · `<the note's id>`"
  (`roll_previews::notes::thread` reads them back, the latest 20 per note, oldest first; one
  naming any other review joins nothing), so it reaches the pull request as a GitHub review like
  the note did. The page lists the replies under their note, as text, and `roll preview notes`
  under each note too (live: a reply listed under its note).
- People are told by mail (Vercel's comment notifications; `note_mail`, on unless turned off):
  a new note goes to the change's author, a reply to the note's author, and a resolve to the
  note's author ("bob resolved your note"), each to their own address through roll's accounts
  (`Accounts::mail_user_with`, never an address a caller names), and only while their own role
  in the project opens its previews (being roll's admin isn't a role in the project). Never to a
  guest (no account), nor to whoever wrote it. A note's or a reply's author is told only when
  roll recorded them as one of its people (`notes::Comment::person`: a review a person made in
  roll, a note a signed-in person said in roll), never by a name that only looks like a handle: a
  review mirrored from GitHub carries a GitHub login, and a roll account that happens to have
  that name is nobody in its thread. roll code tells previews of each review as it's made
  (`PreviewBackend::reviewed`, after its event); previews keeps what to send (`note_tells`, once
  per review and person) and its loop sends it, each claimed first so one node does, tried
  again after 1 and 5 minutes when it couldn't go. GitHub tells a mirrored pull request's
  people already; this is for a roll-only change. `a_notes_people_are_told_by_mail`.
- **Mentions** (Vercel's comments). `@handle` in a note's or a reply's words names a person: a
  roll account whose own role on the preview's project opens its previews (the project's admin or
  owner, a developer whose environments take in `preview`; never a viewer, and never roll's own
  admins by being admins: a project's developer can't mail them, or learn their handles from the
  event, with `@ops-alice`) (`Visitors::mentionable`). A review mirrored from GitHub mentions
  nobody: its `@`s are GitHub's. Each one mentioned is mailed ("carol mentioned you in a
  note"), and the `note` event's `mentions` names them. Only a note's own words count (not the
  page's errors or requests under it), only an `@` that starts a word (`ada@example.com` names
  nobody), and only its first 10 handles (`notes::MENTIONS_MAX`); the rest stay text. A handle
  that names nobody, and one whose person isn't on the project, get the same answer: plain text,
  no mail, nothing in the event and no error, so a mention never says whether an account
  exists. Words from outside the team mention nobody: a share link's guest isn't the project's,
  and neither is a reader who can't push, unless the project made them one of its own (their
  role opens its previews: they're the team for notes, and their notes mention and mail as a
  writer's, though roll code still marks their words `outside` for verdicts and MCP's lockdown);
  a guest's note still mails whom it always did (the change's author, the branch's person). The dashboard's note and reply boxes suggest the
  project's members who can open previews as `@` is typed (`GET
  /v1/workspace/projects/{id}/members`, filtered by role), and show a member's `@handle` in a note
  in the accent colour, as text: a note is never rendered as HTML.
- **The whole thread.** A reply mails everyone in its note's thread: the note's author,
  everyone who replied under it, and everyone mentioned in the note or a reply (from the team:
  a guest's words name nobody), plus whom the reply itself mentions. Its people are the ones roll
  recorded writing in it and whom their words name; a mirrored GitHub review's login and its `@`s
  are nobody's. Never the person replying,
  and each person once a reply (`note_tells` is keyed by review and person). A resolve still
  tells the note's author only. A guest's reply tells the note's author only, never the thread.
  Membership is checked again when each mail goes (`Visitors::mail`), so someone removed from the
  project, or whose role no longer opens previews, stops getting mail at once, whatever the
  thread said when it was queued. `mentions_and_replies_mail_the_thread`,
  `notes::tests::mentions_are_handles_after_an_at_the_first_ten_once_each`,
  `rolld previews::team_access_tests::an_admin_who_isnt_a_member_isnt_mentionable`.
- **Your own mail** (Vercel's and Netlify's per-person comment settings). `note_mail` is the
  project's switch; each person also has their own, in every project (`GET`/`PUT
  /v1/previews/mail/me`, the dashboard's Account page): `all` (the default), `threads` (replies
  in threads they're in and mentions, no new notes on their changes and branches) or `off`. It
  only narrows what the project sends. Each tell keeps why it's sent (`note_tells.why`: author,
  thread or mention, a mention standing over a change's author) and the setting is read when it
  goes, so changing it holds back what's queued. Every mail carries its person's one-click
  unsubscribe link (RFC 8058, as Gmail's and Yahoo's sender rules ask): `List-Unsubscribe:
  <…/v1/previews/unsubscribe?t=…>` with `List-Unsubscribe-Post: List-Unsubscribe=One-Click`,
  and the link in the text. One click is HTTPS only (those rules again): without
  `code_public_url` the link is rolld's `http://` address, sent as `List-Unsubscribe` alone, a
  link to the page that asks. Its token is the person's account, the one thing it does
  (`previews-note-mail`), an end 90 days on and when the person's setting last changed, signed
  with HMAC-SHA256 under the store's key (sealed with the deployment key, the same on every
  node): no session, nothing looked up before the signature checks, and it only turns that
  person's previews mail `off`. A link made before their last change does nothing while their
  mail is on, so a forwarded mail can't turn it off again once they've turned it back on (the
  next mail carries a new link); while it's off, a second click answers as the first. A GET
  shows a page with a button and never acts (mail scanners open links); the POST acts. Both
  link to the person's settings (`/dashboard/account`, on roll's own URL). Its route is public at
  rolld's gate; `/v1/previews/mail/me` is a person's session's only (roll-access's
  `OPERATOR_ONLY`: no token sets someone's mail). `a_persons_own_mail_setting_and_one_click_unsubscribe`.
- **Told when your push broke its preview** (Vercel mails a deployment's author when it fails).
  When a preview's converge fails, its change's author is mailed, once a head: the preview keeps
  the head it told of (`previews.failed_told`), moved in the same write that queues the mail (a
  compare-and-swap), so a retry that fails again at the same head, or a second node that saw the
  same failure, queues nothing, and the next push's failure is told again. The author is a roll
  account: a GitHub pull request's author as GitHub checked it (`verified_author` on a change
  whose `origin.host` is `github`, `ChangeInfo::github_login`: a GitHub login one account linked,
  `Visitors::account_of_github`; a login two accounts claim names nobody), never the name a
  change gives itself. Another host's merge request (GitLab, Bitbucket, Gitea, Azure DevOps)
  names an account on that host, and roll's accounts link no identity there (only GitHub's), so
  its opener reaches nobody, by its login or by the name the host shows for them (the change's
  `author` roll code took from the host): GitLab's `alice` is not the person whose GitHub login
  is `alice`. A roll change's own author (its handle) counts only when the change is trusted,
  since a fork's names whoever its pusher wrote, so a fork's preview mails only a person its host
  vouched for; a preview of no change, the person who made it (`created_by`). These are the names
  `GET /v1/previews?by=me` matches a person by (`Engine::authored_by`). Nobody else is told (the project's watchers have the `failed` event and the
  "Tell me when a pull request's preview fails" automation). The mail says the preview's
  change (`acme/web #4`) and title, its project's name, the head, the error's first 10 lines and
  the end (20 lines) of the newest output kept for that head that didn't come up ("Kept output"),
  each line at most 300 characters with control characters dropped, all masked as its logs are,
  together and again (a value that became a secret since is masked too; when the masks can't be
  read, no details at all), then a link to its sheet (`/dashboard/projects/{project}/previews?preview=`,
  on roll's own URL). It goes through the tells' queue (`note_tells`, `why = 'failed'`, to the
  account), claimed by `next_at` and dropped once sent, to the person's own address only while
  their own role in the project opens its previews (`Visitors::mail`, checked when it goes), with
  their one-click unsubscribe link: the same link and signing as the mail about notes, its token
  signing a scope of its own (`previews-failed-mail`), which turns only `preview_mail` off (the GET
  page says so). `preview_mail` is each person's own (`note_mail_prefs.preview_mail`, on by
  default, `GET`/`PUT /v1/previews/mail/me`, the Account page's "Failed previews, assigned notes
  and sign-offs" switch: it decides a note's assignment mail and a sign-off's request too, "Notes
  assigned, with a priority", "A sign-off from the people you name"), read
  when the mail goes, so turning it off holds back what's queued. There's no project switch: it's
  one mail a push, to the person who pushed. `a_failed_preview_mails_its_changes_author_once_a_head`,
  `preview_mail_off_sends_nothing`, `another_hosts_opener_is_nobody_in_roll`,
  `a_github_openers_linked_login_is_theirs`.
- **Notes assigned, with a priority** (Linear's assignee and priority on an issue; Marker.io's
  on a report). A note has an assignee and a priority (`urgent`, `high`, `medium`, `low`, or
  none), set together or apart with `PUT …/notes/{note}/assignment` by whoever writes the
  preview; a field not given stays, `null` clears it. They're previews' own
  (`note_assign`, by the note's review id, as resolved notes and work items are kept): nothing is
  said on the change, so nothing reaches a pull request, and the page's own list of notes (a
  share link's guest reads it) never carries them.
  - **Who.** An assignee is one of the project's own people: a roll account whose own role in the
    preview's project opens its previews now (`Visitors::opens`: the people a note may mention and
    the ones its mail reaches; never a viewer, never roll's admin by being one). Anyone else is a
    400, and it says the same whether the handle names nobody or someone who isn't the project's,
    so it never says whether an account exists. The note keeps their account (`usr_…`), not
    their handle.
  - **After they leave.** An assignment counts only while its assignee's own role still opens
    the project's previews, asked on every read (`Engine::assignments`). Once they leave the
    project, or their role stops opening its previews, the note reads as nobody's to everyone
    (`GET …/notes`, the project's notes and their `assignee=` filter, where it's `none`), nothing
    of the project is in their `for=me` (it spans only the projects they're on, and a note only
    where their role opens previews), and mail still queued for them isn't sent
    (`Visitors::mail` asks again when it goes). The priority is the note's and stays. What's kept
    isn't rewritten: someone given their role back finds the note theirs again unless it was
    assigned to someone else meanwhile, as they'd find the rest of the project.
  - **Mail.** A new assignee is mailed once per assignment ("carol assigned you a note"), with the
    note's words, its page, its priority and a link to its thread in roll: queued in the write
    that changes the assignee (`Store::assign_note`), so saying the same assignment again, moving
    only the priority, or a second node's same request queues nothing, and assigning it to
    someone else drops what was still queued for the one before. Never the person who assigned
    it. It goes under the assignee's own `preview_mail` (the Account page's switch, with failed
    previews: mail that asks something of them, where `note_mail` is about threads), read when it
    goes with their role, and carries `preview_mail`'s one-click unsubscribe link; nothing when
    the project's `note_mail` is off (its switch for all mail about notes).
  - **Filters.** `GET /v1/previews/projects/{project}/notes?assignee=<handle>|me|none&priority=`
    keeps those, decided before the page is cut. In the dashboard the project's Notes show each
    note's assignee and priority and filter by "Assigned to you" and a priority; the note's
    thread on the sheet has the picker (the project's members who open previews, as `@` suggests
    them) and the priority. `previews_assign_note` and `previews_project_notes` (`assignee`,
    `priority`) in roll MCP.

  `a_note_is_assigned_to_a_member_with_a_priority_and_mailed_once`.
- **Waiting on you** (GitHub's `review-requested:@me` and Linear's "My issues", for previews).
  `GET /v1/previews?for=me` lists the previews with something waiting on the caller, across the
  projects they're on, newest first, each saying what in `waiting`:
  - `review`: its change asks them for a review of its current head and hasn't had it: roll
    code's own review requests (docs/code/reviews.md), read through previews' code port in one
    batched read (`Source::review_asked`, `Db::review_requests_of`) by the person's own roll code
    owner (`Names::owner`, from their account), never by a handle alone (an owner of that name
    may be someone else's). A pull request's reviewers on its host aren't roll's requests.
  - `assigned`: how many of its open notes are assigned to them (by account).
  - `sign_off`: it asked them to sign off at its head and they haven't ("A sign-off from the
    people you name"), while the project still asks for one and their role opens its previews.
  - `mentions`: how many of its open notes mention them (`@handle`, in the note or a reply) with
    nothing of theirs said under it since; answering takes it off the list. Whose words name
    someone is what "Mentions" decides when they're written: one of roll's people who can push,
    or a member whose own role opens the project's previews though they can't (asked again now);
    never a guest's, nor a review mirrored from GitHub. A note both assigned and mentioning
    counts as assigned.

  The person is matched as `by=me` matches them (`Visitors::names_of`), signed in or behind their
  own token; the operator is nobody (400). A note waits only in a project where their own role
  opens its previews now, as its mail would only reach them there; a review request needs only
  that they're on the project (roll code asked them). A preview being deleted waits on nobody.
  It runs on any node of a cluster, as `by=me` does: the list reads previews' shared store and
  roll code's database, never a preview's holder. `by=me&for=me` is both.
  "Your previews" has it as a second view (`/dashboard/previews?view=waiting`, "Waiting on you"),
  each row tagged with why; `previews_list` (`for`) in roll MCP.
  `for_me_lists_what_waits_on_you_across_your_projects`,
  `a_review_request_in_roll_code_waits_on_its_reviewer`.
- **A sign-off from the people you name** (Chromatic's UI Review, of the preview as a whole). A
  project names who signs off on its changes' previews; each of them accepts a change's preview
  as a whole at its head, and `roll/sign-off` passes once every one asked has. The visual review
  is about pages that differ; this is about people: the designer, the product owner, whoever the
  project says looks before it lands.
  - **The rule.** `sign_off` is `off` (the default), `check` or `required`, with
    `sign_off_people`: roll handles, at most 10, written with or without `@` and kept in lower
    case. `check` asks them and posts the `roll/sign-off` commit status on the change's head (on
    every host that has statuses): pending until every one asked has signed off there, in counts
    only ("1 of 2 signed off on the preview"), since a status is public and its people are the
    project's. `required` also keeps the change from landing in roll: the `sign_off` blocker
    through `Code::blockers`, read from the project's rules as `visual` is (never the change's),
    held from the change's first head, and kept when its preview goes (`preview_hold`: a preview
    past its TTL at a head everyone signed off doesn't hold it; the author can't take the rule
    off by taking the preview away). A rule with nobody named is a 400.
  - **Who.** Each name is one of the project's members whose own role opens its previews
    (`Visitors::opens`, what a note's assignee is), checked when the rules name them
    (`Engine::check_sign_off_people`: anyone else is a 400 that says the same whether the handle
    names nobody or someone who isn't the project's) and read again every time a head asks.
    A change adds people with `@roll preview sign-off @ada @bob` from someone who can push,
    where the other `@roll preview` commands are read; `@roll preview sign-off none` takes the
    change's own additions back, and `@roll preview sign-off` alone answers who is asked and who
    has signed off. A change only adds (at most 10 of its own): the project's people are the
    project's to change. One surface each: the project's in its preview rules, a change's in its
    conversation.
  - **Asked at a head.** Once a change's preview is up at a head (`ready` or `sleeping`), each
    name is read (`Engine::ask_sign_off`, on every report, nothing once everyone named was read
    at that head): a member whose role opens the project's previews is asked; the change's own
    author is never asked (`not_asked: "author"`, matched by every name they go by, as accepting
    a visual change matches them); a handle no such member has is `not_asked: "gone"`. Until
    then the sign-off is `pending`, which holds a `required` one. Nobody left to ask (`nobody`)
    holds it too, and says to name someone other than its author.
  - **Signing off.** `POST /v1/previews/{id}/sign-off` `{head?}`, from the sheet's "Sign off" in
    the dashboard. It's a person's, signed in to roll: a token (their own too), a bot and the
    operator get 403, in the permissions catalogue (`reveal` on the preview, on their standing
    role, `session_only`) and again in previews. Only someone asked at this head signs off, their
    own role still opening the project's previews then; the author never does. The head is read
    and the sign-off written in one write (`Store::sign_off`), so a push landing in between
    can't be signed off: a `head` that isn't the current one is a 409, and nobody is asked at
    the new one until its preview is up there (403). Signing off twice changes nothing. A
    sign-off stands for the head it was given at, by someone who could give it then.
  - **From the toolbar.** The preview page's toolbar shows "Sign off · 1 of 2" where the project
    asks for one (`/__roll/review.json`'s `sign_off`: `{state, signed, asked, head}`, counts
    only, never who). The button opens roll's sheet (`?fb_sign_off=1`), where the person signs
    off: the page only opens a link, so nothing on it (its own script included) can sign off for
    anyone, as with "Accept in roll".
  - **A new head asks again.** A sign-off is of a head: rows of an earlier head count for
    nothing and go when the next head is asked. There is no `sign_off_keep_on: "same-pages"`:
    an empty visual diff says the pictures roll took are the same, and a sign-off is of the
    preview as a whole (what it does, its data, the pages no screenshot takes), so carrying it
    across a push would say someone accepted what they never saw. Pages accepted in the visual
    review already carry to a head that looks the same; the people are asked again.
  - **Mail.** Each person asked is mailed once per head ("Sign off on the preview of acme/web
    #12", with its link and the sheet's), queued in the write that asks them
    (`Store::ask_sign_offs`), under their own `preview_mail` and role, read when it goes, with
    its one-click unsubscribe link. Never the author. It's also under "Waiting on you"
    (`waiting.sign_off`).
  - **After they leave.** A name stays in the rules until someone who manages them takes it
    out. Read at the next head, someone whose role no longer opens the project's previews is
    `gone` and isn't asked, so the rest decide; with nobody left the rule holds.

  `the_people_named_sign_off_on_a_changes_preview_at_its_head`,
  `blockers_keep_changes_out_of_the_queue`.
- **Ask a bot**. On a note's
  thread, and on a failed preview's error, a person picks a bot and says what they want; roll
  posts it as their comment on the preview's change, mentioning the bot, and the bot answers
  there. `GET /v1/previews/{id}/ask` lists who can be asked, `POST /v1/previews/{id}/ask`
  `{bot, note?, text?, key?}` asks (no `note`: about the preview's failure, 409 unless it's
  `failed`).
  - **roll code decides everything about the bot.** The comment goes through roll code's own
    conversation path, as the person (`Code::ask_bot_on_change`, which calls the route's own
    `post`): the mention acknowledges in the comment's write, opens or steers the bot's session
    on the change and writes its `bot_inbox` row, exactly as one typed on the change does
    (docs/code/bots.md §5.2). Previews starts, steers and authorises nothing, reads no event to
    do it, and keeps no record of the ask but a line in the preview's activity and a reply under
    the note ("Asked rev (a bot) about this note"). The bot then acts at the least of its own
    access, the asker's rights and its person's, pushes only to `bot/<handle>/…` or this change,
    and its work waits for a person's approval, all roll code's.
  - **Who may be asked** is roll code's mention list for the change's repo
    (`GET /v1/code/repos/{owner}/{repo}/mentionable`, the bots only): the bots this person's
    mention summons there now (`comments::summoner`), read on every call. Naming any other bot is
    a 404, the same for one that doesn't exist, so the route tells nobody which bots there are.
  - **Who may ask**: a person who can write the change's repo now (roll code's rule for whose
    mention summons a bot; 403 otherwise, and their list is empty). A person means their session
    or their own token, as roll code's comments take either; the operator and a token with
    nobody behind it are refused with roll code's own answer (`not_a_person`; rolld's gate
    refuses the token first). An agent's token (`agent:<name>`) never asks on someone's behalf:
    it's roll code's own credential, which rolld's gate doesn't take on previews' routes at all,
    and a bot's turn has roll code's MCP only. A token must write the repo's code as well as the
    preview (`writes_code`, as a note's work item): rolld's gate decides that as it would the
    token's own comment on the change (`POST /v1/code/changes/{id}/comments`, through
    `Access::acting_may`), so previews and roll code never disagree about it. A person's own
    token is held within their session on the preview, as on every project product; roll code
    isn't one, so there the token's rules decide and roll code asks the person.
  - **What the bot is given.** A bot reads its asker's comment as its asker's words, not as
    data (docs/code/bots.md §7.1), and its turn's credential opens no route of previews'. So the
    comment is all of its context, and roll chooses what goes in it:
    - the person's own words (`text`, 2,000 characters; a default sentence when they give none);
    - a note left by someone on the team: its words quoted (1,500 characters, what can hide
      instructions removed as roll code removes it from an outsider's text), with its page, its
      element and who left it as code. A quote and code name nobody: roll code reads no mention
      in either, so a note that says `@lint` summons no second bot;
    - a note from outside the team (a share link's guest, a reader who can't push): nothing of
      it, not its words, its page or its author's name. The comment says a note from outside the
      team is meant and links to it; the person's own `text` is required (400 without);
    - a failed preview: that it failed, at which head and attempt, and that why is on the change,
      in its preview's error. Never the error itself: everybody who reads the repo reads the
      comment, and why a preview failed is for who can write to it. A bot that can write reads it
      on the change (`preview.error`), one that can't gets no more than its asker says. The comment
      asks it to answer without quoting the error: its answer is a comment too;
    - links to what the preview already serves, never copies: the note's thread in the dashboard
      (its crop and session replay are there), its crop and its replay where it has them, and
      the preview's logs. They're for the people reading the change, and for a bot only where
      its own rights open them.

    What roll takes from the preview (a note's words and place) is masked as
    the preview's logs are (`Engine::mask_text`: its secrets, variables and branches'
    credentials), and an ask whose masks can't be read fails rather than say it unmasked. The
    links are roll's own ids and stay whole (a preview's id is among what its logs hide, so a
    mask over them would only break them). What the comment holds is what the asker reads
    themselves: the note is a review on their change, and the logs are the preview's
    read routes.
  - **A fork's preview asks no bot** (403, and its list is empty with why). Everything such a
    preview shows and prints (its pages, its logs, its error, a replay of its pages) is what code
    from outside the repo wrote, and the comment would hand it to a bot as the words of a person
    who may summon it, with rights to push to the change. Masking doesn't help: the risk is what
    the text says, not what it leaks. Refusing is the safer of the two answers, and it costs
    little: the person can still mention the bot on the change itself, where roll code treats a
    fork's change as outside (the turn is marked untrusted) and nothing of the preview's goes
    along.
  - **Bounds.** One comment an ask, at most roll code's ten a minute per person on a change
    (429). The same `key` again answers the comment it made then (200), so a second click posts
    nothing. A preview of no change (a branch's, main's) has no change to ask on: 409.

  The dashboard has "Ask a bot" on a note's thread and under a failed preview's error
  (`components/workspace/preview-ask-bot.tsx`): the bots with their faces and the "bot" chip,
  what a turn of each would wait on, a line for the person's words, and what roll will add.
  `previews_askable_bots` and `previews_ask_bot` in roll MCP, for an agent working with a
  person's own token.
  `asking_a_bot_from_a_note_posts_the_comment_that_wakes_it`,
  `only_a_person_who_writes_the_change_asks_a_bot`, `a_forks_preview_asks_no_bot`.
- Notes as Slack threads (Vercel's comments in Slack), both ways, through roll code's chat ops
  (docs/code/chatops.md): the "Preview notes as Slack threads" automation template (trigger
  `code` on `review` events, step `slack.note` with a channel) posts each new note as a message
  (the page, linked to the preview, the element, the note quoted) and binds its thread to the
  note (`chat_notes`). A message in that thread, from someone the Slack install allows, becomes
  the note's reply on the change, signed "— Ada, in Slack" (the person's Slack name), made as
  the automation through roll's API, and a reply made on the page goes into the thread. What
  came from Slack is never posted back to it, and a note is posted once. Resolving a note (roll's
  Resolve) leaves the reply "Resolved." on the change as the person who resolved it, so the pull
  request and the note's Slack thread hear it too (`a_pages_notes_by_its_environment_name`). The note's format is roll code's (`code_control::review::preview_note`,
  read back by `roll_previews::notes`). `preview_notes_are_slack_threads_both_ways`.
- Previews deployed on roll apps go through apps' own proxy, which adds it for its link
  visitors and, under team access (apps' `signed_in` environments), for people signed in to
  roll (#1151).
- Public previews don't get it (anyone could see the button).

## Data model

`code_sql` like the workspace: SQLite at `<home>/previews.db` on one node, or the system
database's `previews` schema shared by every node. Every read-then-write is one `Db::write`
closure.

The SQL is written once, in SQLite's dialect, and `code_sql` translates only placeholders and
`INSERT OR IGNORE` for Postgres, so a statement must be one both run: `IS [NOT] DISTINCT FROM ?`
(never `IS ?`), no operator between two parameters (compute it first), a `CAST(? AS TEXT)` on a
parameter that is only compared with `NULL`, and never a negative `LIMIT`. The crate's tests run
on Postgres too with `ROLL_CODE_TEST_DATABASE` (`pnpm test:code --docker`): run it after
touching the store's SQL.

A converge holds its preview with a lease in `next_at` (5 minutes; a crash is retried when it
ends). A request meanwhile (a variable removed, a push, a keep, a rules change) sets `next_at` to
0, which bumps `generation`, and the converge settles only if `generation` didn't move, so the
request is converged next, never lost. A deploy a backend accepted but hasn't finished counts as
sent: what it carried is recorded, so a change back to how it was before is sent again.

`previews` has an index on `next_at` (`previews_next_at`): a pass reads the previews that are due
by it, and a settled one's `next_at` is the largest there is. `next_at` is the converge's due
time, on the preview's holder (a retry's backoff, a converge's lease, a deploy's poll).
`discover_at` is the discovering node's (`previews_discover_at`): when the preview's project is
next discovered whatever is heard of it, which is when its warning starts and then when it goes;
`NULL` for one that's going, or a baseline its changes hold. Discovery writes it, and never in
the past for a preview it leaves standing. `discover_wanted` holds the projects a node that
doesn't discover asked the one that does to look at, until that node takes them.
`settings.egress_watch` (`settings_egress_watch`) is 1 for a project whose rules hold any of its
previews to listed hosts (`egress` or `egress_forks` is `roll`, with `egress_hosts`).

```sql
settings(project_id TEXT PRIMARY KEY, json TEXT NOT NULL, updated_at INTEGER NOT NULL,
         egress_watch INTEGER NOT NULL DEFAULT 0)
discover_wanted(project_id TEXT PRIMARY KEY, at INTEGER NOT NULL)   -- `*`: every project
previews(id TEXT PRIMARY KEY, project_id TEXT NOT NULL, slug TEXT NOT NULL UNIQUE,
         repo TEXT NOT NULL, change_id TEXT UNIQUE, branch TEXT, number INTEGER, title TEXT NOT NULL,
         github_pr INTEGER, head TEXT NOT NULL, trusted INTEGER NOT NULL,
         desired TEXT NOT NULL,            -- active | deleted
         state TEXT NOT NULL,              -- see Preview.state
         error TEXT, attempts INTEGER NOT NULL, next_at INTEGER NOT NULL,
         asleep INTEGER NOT NULL, reset_requested TEXT, last_reset_at INTEGER,
         last_active_at INTEGER NOT NULL, expires_at INTEGER,
         created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
         discover_at INTEGER)              -- its project's next discovery by time alone
resources(preview_id TEXT NOT NULL, kind TEXT NOT NULL, parent TEXT NOT NULL, mode TEXT NOT NULL,
          ref TEXT, state TEXT NOT NULL, error TEXT, bytes INTEGER NOT NULL, updated_at INTEGER NOT NULL,
          PRIMARY KEY (preview_id, kind, parent))
services(preview_id TEXT NOT NULL, name TEXT NOT NULL, repo TEXT NOT NULL, host TEXT NOT NULL UNIQUE,
         revision TEXT, deployed TEXT, state TEXT NOT NULL, error TEXT, memory_mb INTEGER NOT NULL,
         active_ms INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (preview_id, name))
dismissed(change_id TEXT PRIMARY KEY, head TEXT NOT NULL, at INTEGER NOT NULL)
spend(project_id TEXT NOT NULL, month INTEGER NOT NULL, usd REAL NOT NULL, PRIMARY KEY (project_id, month))
activity(preview_id TEXT NOT NULL, at INTEGER NOT NULL, seq INTEGER NOT NULL, message TEXT NOT NULL,
         PRIMARY KEY (preview_id, seq))   -- newest 200 per preview
restore_points(preview_id TEXT NOT NULL, point TEXT NOT NULL, label TEXT NOT NULL, by TEXT NOT NULL,
               at INTEGER NOT NULL, kind TEXT NOT NULL, parent TEXT NOT NULL, name TEXT NOT NULL,
               ref TEXT NOT NULL, kept TEXT, source TEXT NOT NULL,
               mask TEXT NOT NULL,         -- the masking rules' digest it was masked by
               PRIMARY KEY (preview_id, point, kind, parent))   -- a row per branch it holds
replay_writes(id TEXT PRIMARY KEY, preview_id TEXT NOT NULL, at INTEGER NOT NULL, service TEXT NOT NULL,
              size INTEGER NOT NULL,
              sealed TEXT NOT NULL)    -- {method, path, content_type, body} sealed to (preview, id); newest 20, 256 KiB a preview
replay_assets(preview_id TEXT NOT NULL, digest TEXT NOT NULL,   -- HMAC-SHA-256 of its bytes under the preview's key
              kind TEXT NOT NULL, size INTEGER NOT NULL, stored INTEGER NOT NULL,   -- its type; its bytes; sealed, what's counted
              sealed TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (preview_id, digest))
replay_asset_uses(preview_id TEXT NOT NULL, rec TEXT NOT NULL,   -- a note's recording's token, or a session's id
                  slot TEXT NOT NULL, digest TEXT NOT NULL,      -- `p3`: its pictures[3]; `f0`: its fonts[0]
                  PRIMARY KEY (preview_id, rec, slot))           -- an asset goes in the write that drops its last use
replay_asset_keys(preview_id TEXT PRIMARY KEY, sealed TEXT NOT NULL)   -- the preview's digest key, sealed
kept_output(preview_id TEXT NOT NULL, head TEXT NOT NULL, attempt INTEGER NOT NULL,
            what TEXT NOT NULL,            -- service:<name> | release | seed | rehearsal | teardown
            at INTEGER NOT NULL, ok INTEGER NOT NULL, cut INTEGER NOT NULL,
            text TEXT NOT NULL,            -- masked as its logs are, its end, 1 MiB at most
            PRIMARY KEY (preview_id, head, attempt, what))   -- the newest 3 heads, 5 attempts each
```

- A preview id is `pv_` followed by 12 random characters of lowercase base32. Times are unix
  milliseconds.
- `resources.ref` is null until the branch exists. `bytes` is refreshed every 5 minutes.

## HTTP contract

Bodies are JSON. Every error is `{"error": string}`. Previews are a member product
(docs/members.md): a signed-in person who isn't an admin reaches the previews of the projects
they're a member of, each route as their role there allows, by roll-access's catalogue (a preview
is in its project, and its environment, `preview`, is never protected): a viewer reads a preview,
its logs, traces and screenshots; a developer also reveals what holds credentials (`…/env`,
`…/connect`, mail, share links) and writes (sleep, wake, refresh, its variables); an admin or owner
also opens shells, files and ports, deletes and resets, accepts reviews and manages the project's
rules, bypass secret and hooks. Another project's preview, or a project they aren't in, is a 404;
what their role lacks is a 403 naming it. Starting a preview by hand (`POST /v1/previews`, `roll
preview up`) makes something in the project: an admin's, the request naming the project in
`X-Roll-Project` (as roll-access reads every create; the dashboard and the CLI send it). The handlers see the person
(their session's grant isn't a token): their name on an accept, a person's accept for a required
rule. Tokens (their scopes are roll MCP's catalog, and a rule naming a project reaches the
previews in it), the operator and admins see every project.

A grant that can't reveal (a viewer, a developer whose environments leave out `preview`, a token
without `reveal`) never gets a credential in an answer, whichever route answers it: every route
that answers a `Preview` (the list and one, its create when it's there already, keep, refresh,
sleep, wake, a push started again, reset, restore, rehearse, accept, refuse, approve, delete)
hides `share_url` (the preview's, each service's, each earlier push's: they carry the link's
token) as `[redacted]`, and `PUT …/projects/{project}/settings`, as its `GET`, hides `env` and
`env_for`. Each has a catalogue row of its own for it: a `reveals` on the prefix rows would refuse
the prefix's answers that aren't JSON (a crop, a recording, a 204) to such a grant.
`rolld/tests/auth.rs::no_previews_answer_shows_a_credential_to_a_grant_that_cant_reveal` calls
every route rolld serves under `/v1/previews` with one.

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/previews?project=&state=&notes=&by=&for=` | | `Preview[]`, newest first, light (`Preview::light`): each with `notes: {open, unanswered}` when it has open notes (counted for all rows in one read; `notes=open`: only those with any, `notes=unanswered`: only those with one nobody answered; 400 for another word); `by=me`: only the previews of the caller's own changes ("Your previews": the change's author by roll handle or a linked GitHub login, roll code's `author` as the change's own word or a GitHub pull request's checked opener by a linked GitHub login; another host's merge request's opener, by login or by the name the host shows, is nobody's, as roll's accounts link only GitHub; a preview made by hand without a change, by who made it), the person signed in or behind their token, in the projects they're on (a person's token: its person's memberships, as their session's); 400 for the operator (no person) and for another word; `for=me`: only the previews with something waiting on the caller ("Waiting on you"), each saying what (`waiting: {review, assigned, mentions}`: its change asks them for a review of its head by roll code's review request; how many of its open notes are assigned to them; how many mention them with no word of theirs after), the person as `by=me`'s, in the projects they're on, and a note only where their own role opens the project's previews; 400 for the operator and for another word; both may be given, and every count and state a row reads, without each page's accessibility issues, links and comparison, the first page's issues' markup and axe-core's words, or the words against main (by the bounds, about 130 KB a preview whose pages have the most violations, down to a few KB); `GET …/{id}` has all of it |
| `POST /v1/previews` | `{project, repo, branch? , change?, page?}` | 201 `Preview` (or 200 with the project's existing one). `page` (`/checkout`; `/` for none) is the page it's about, set on the one made or the existing one ("The page a change is about"); 400 saying why when it isn't a page of the preview, before anything is made. 404 unless the repo is on the project's canvas and the project stands for it (`Workspace::trusts`, as for the previews it makes itself: a preview builds and runs the repo). 409 when the change's preview is another project's (a change has one; it's never handed to another project); 400 when `X-Roll-Project` (the project roll-access decided the create on) names another project than the body |
| `GET /v1/previews/events?after=&limit=&latest=&wait=` | | `{events: Event[], next}`: what happened to previews after the seq `after` (0 by default), oldest first, at most `limit` (1–500, 100 by default); `wait` (1–25 seconds, not with `latest`): with none the caller sees yet, the answer waits that long for one (a long poll: woken by an event this node records, another node's read within 5 s), then answers empty. Only an event of a project the caller sees ends the wait: another project's is read past while it waits, so a follower isn't told when others' previews change and doesn't ask again at once on a busy node; `next` is where to ask from again (the newest seq read, past events the caller doesn't see too: a signed-in person sees their projects'). `latest=1`: `{events: [], next}` with the newest seq, to follow from now on (400 with `after`). `type Event = {seq, at, kind: "created" \| "ready" \| "failed" \| "visual_change" \| "browser_checks_passed" \| "browser_checks_failed" \| "note" \| "deleted", project, preview, change: string \| null, data: {head}}`: `ready` is up after a push or the first deploy (asleep once up counts), never a sleeping preview waking; `visual_change` is a visual change waiting for review, once a head; `browser_checks_passed` and `browser_checks_failed` say production's browser checks have all run on the head, once a head; `note` is a note or a reply said on the preview's pages (a branch's, main's or a Git URL service's own, in the write that keeps it; a change's, as roll code takes its review, once a review), `data: {head, id, reply_to: string \| null, path: string \| null, branch: string \| null, by, outside, note, mentions: string[]}`: `id` the note's or reply's (a change's: its review's), `reply_to` the note a reply answers, `path` its page, `note` its words on one line, cut to 280 characters (`…` where cut), `mentions` the handles it mentions that name someone who can open the project's previews (at most 10; never one that names nobody, and none from outside the team); `outside` a share link's guest's, a reader's who can't push, or any on a fork's preview, which roll MCP's lockdown withholds (`note`, `path`, a guest's name). Each event's `seq` is taken in the write that made it so, so commit order is seq order and a follower past one never misses an earlier one; kept 7 days. roll MCP's event feeds follow it |
| `GET /v1/previews/health` | | `{reseal: {key, resealed: "all" \| n, unopened, finished_at} \| null}`: the reseal after a deployment-key rotation ("Credentials at rest", "Key rotation"); null with no deployment key. The operator's and an admin account's (roll-access's catalogue: a token or another person gets 403) |
| `GET /v1/previews/mail/me` | | `{note_mail: "all" \| "threads" \| "off", preview_mail: boolean}`: the signed-in person's own settings for the mail about notes ("Your own mail") and about their pushes' failed previews and the notes assigned to them ("Told when your push broke its preview", "Notes assigned, with a priority"; `true` until they turn it off), in every project; 400 for the operator (no person). Never a token's (403) |
| `PUT /v1/previews/mail/me` | `{note_mail?: "all" \| "threads" \| "off", preview_mail?: boolean}` (one at least; 400 with neither) | `{note_mail, preview_mail}`: what of previews' mail reaches the caller from now on, queued mail too |
| `GET /v1/previews/unsubscribe?t=` | | An HTML page that asks (it never acts); 400 for a link roll didn't sign, that expired, or made before the person last changed their setting (while their mail is on). Public: the token is the credential |
| `POST /v1/previews/unsubscribe?t=` | (`List-Unsubscribe=One-Click`, not read) | An HTML page: the mail the link is about is off now for its person (RFC 8058): `note_mail` `off` from a mail about notes, `preview_mail` `false` from a failed preview's; 400 for a bad, expired or superseded link |
| `GET /v1/previews/{id}` | | `Preview` |
| `DELETE /v1/previews/{id}` | | 202 `Preview` (`desired: "deleted"`) |
| `POST /v1/previews/{id}/refresh` | | `Preview`: redeploy now |
| `POST /v1/previews/{id}/sleep` | | `Preview`: stop its services now |
| `POST /v1/previews/{id}/wake` | | `Preview`: start its services now |
| `POST /v1/previews/{id}/reset` | `{resources?: ["postgres:prj_…"]}` | `Preview`: re-branch from the parents |
| `POST /v1/previews/{id}/pushes/{revision}/start` | `{service?}` (which service's push, when several went at `revision`) | `Preview`: an earlier push it no longer keeps (`gone`) kept again in place of the oldest kept push of its service (whose container goes), at its own link, which starts it on the next request, on the preview's data; said in its activity ("ada started web's earlier push 8a again from roll"). The same rules as its 410 page's: at most once a minute a preview (409), a trusted preview's only (409 for a fork's), a service it still runs on roll's runtime (409 for a roll apps service's build: roll apps' own), 409 for one it still keeps, 404 for a revision that isn't one of its gone pushes (another preview's too), 400 when several services' went at it and `service` doesn't say which. Write, so a public preview's too (its page's button is a private one's only). Runs on the preview's holder. `roll preview start-push`, roll MCP's `previews_start_push`, the sheet's "Start again" |
| `POST /v1/previews/{id}/rehearse` | | 202 `Preview`: its next converge rehearses the change's release on fresh, masked branches of its Postgres parents as they are now (`rehearsal`); 400 for a default branch's preview, 409 without a `release` or a Postgres branch |
| `GET /v1/previews/{id}/restore-points` | | `{points: [{id, label, by, at, data}], max}`: oldest first, `data` the resources it holds (`postgres:prj_…`) |
| `POST /v1/previews/{id}/restore-points` | `{label?}` (one line, 60 characters at most) | 201 `{id, label, by, at, data}`: its Postgres, NoSQL, Redis, stream and search data saved now; 409 while it isn't ready, past `max`, or with nothing to save |
| `POST /v1/previews/{id}/restore-points/{point}/restore` | | `Preview`: the data put back as the point left it, on its next converge (no seed), for each of its Postgres, NoSQL, Redis, stream and search branches; `delete`, as a reset is |
| `DELETE /v1/previews/{id}/restore-points/{point}` | | 204 |
| `GET /v1/previews/{id}/screenshot` | | `image/png`: the first service's page at the preview's head (404 when it has none); `?previous=1` the one before, `?view=phone` at a phone's width, `?base=1` the default branch's preview's, `?page=/pricing` another of `checks.pages`, `?diff=base` or `?diff=previous` where it differs from that one or the one before (the page faded, changed pixels marked red) |
| `GET /v1/previews/{id}/screenshot.png?exp=&sig=` | | `image/png` behind a signed, expiring link, without credentials (403 otherwise): the pull request comment's image; `&diff=base` under its own signature, the diff against main |
| `GET`/`POST /v1/previews/{id}/shares` | `{hours, label?, notes?}` (1–720 hours; `label` who it's for, one line of 60 characters at most; `notes` its visitors may leave notes as guests) for a new one | `Share[]` (never a token), or 201 `Share` with `url`, the only time the link is shown; 409 for a public preview or past 20 live ones. A link works only while its maker (the person, or the person behind the token, that made it; not the operator's) may still open the project's previews: an account that still signs in, with a role that reveals a preview. Asked again at most every few minutes while it's used; one whose maker may not ends at once ("ada's share link ended: …" in the activity). `visit::tests::a_signed_in_person_gets_into_a_team_preview` |
| `DELETE /v1/previews/{id}/shares/{share}` | | 204: the link stops at the visitor's next request |
| `GET`/`POST /v1/previews/{id}/webhooks` | `{path, label?}` (`path` its first service's own: no query, `#`, `%`, `\`, `.` or `..` segment, nor `/__roll/`; `label` what it's for, 60 characters at most) | `GET`: `[{id, service, path, label, created_by, created_at, revoked, hits, last_at}]` (never the URL); `POST`: 201 with `url` (`<first service's URL><path>?roll_hook=<token>`), shown only here; 409 for a public preview, a fork's, or 20 already |
| `DELETE /v1/previews/{id}/webhooks/{webhook}` | | 204: it lets nothing in from the next request |
| `GET`/`PUT /v1/previews/{id}/env` | `{vars: {NAME: value \| null}}` (`null` removes; at most 100, 32 KiB each; a value may be `roll://ENV[/folder]/KEY`) | `{vars}`: the preview's own variables; its services redeploy with them. 403 for a reference to an environment other than the base without the caller's reveal on its folder, or into one that asks for approved reveals (put it in the project's rules, "Secrets"); 400 for a malformed one or a look-alike |
| `POST /v1/previews/{id}/approve` | `{head}` (the head looked at) | `Preview`: that head of a fork's pull request on a Git URL service runs (`pull.approved_head`); the next push waits again. 409 when the preview moved on to another head or isn't a fork's pull request. Admin in the permissions catalogue, and no MCP tool: letting outside code run with the project's data is a person's call |
| `POST /v1/previews/{id}/visit` | `{to}` (a URL at one of the preview's service hosts, under roll's preview domain or its project's own) | `{url}`: a one-use way into a team-access preview (`access: "team"`) at `to`'s host, good for a minute, for a person signed in to roll (a session; a token is a 403). 400 when the project's previews aren't `team` or `to` isn't the preview's; 403 for a person who may not open the project. Operator-only in the permissions catalogue: no grant ever gives one |
| `POST /v1/previews/{id}/keep` | `{hours}` (0–720; 0 releases) | `Preview`: kept past its TTL until then (`kept_until`); a landed or closed change still ends it |
| `GET /v1/previews/{id}/notes` | | `{notes: [{id, path, selector, note, by, at, replies: [{id, note, by, at}], crop, crop_as?, crop_own?, work?: {number, url}, assignee?, priority?, requests?: [{at, service, method, path, status, ms, trace?, outside?}], recording?}]}`: the notes left on its pages that nobody has resolved, every page's (the latest 500); `at`: when it was left, in milliseconds (a reply's too; decided 2026-11-30, #1450: it was seconds before, roll code's review time passed through, and the page's own button already read milliseconds, as every other `at` here is); `crop`: a picture of it is kept, `crop_own` when its reviewer took it of their own tab; `assignee`: the roll handle of whom it's assigned to, only while their own role opens the project's previews, and `priority`: `"urgent" \| "high" \| "medium" \| "low"` ("Notes assigned, with a priority"; never on the page's own list of notes); `requests`: its reviewer's own requests through roll in the 2 minutes before its form opened (at most 50, newest first, paths masked; `trace` only one the preview still keeps; `outside` on a guest's note's and on a fork's preview's); `recording`: it keeps a session replay |
| `POST /v1/previews/{id}/notes` | `{body}`: a note in the dashboard's shape ("**Feedback on the preview** · …") or a reply to one of the preview's notes ("**Reply on the preview** · `<note>`"), 64 KiB at most | `{id}` (201, `pvn_…`): posted by roll's window as the caller on a preview of no change, which keeps it itself ("Notes on every preview"). 400 for any other body, 404 for a reply to a note that isn't the preview's, 409 on a change's preview (its notes are reviews on the change) and past 5,000 notes and replies. No MCP tool: a person's call from roll's window |
| `GET /v1/previews/{id}/notes/{note}/crop` | | `image/png`: the note's element as a screenshot run cropped it from its page (`X-Roll-Crop-As`: how, when as its reviewer saw it), or the picture its reviewer took of their own tab (`X-Roll-Crop-Own: true`; `image/png`, `image/jpeg` or `image/webp`; a guest's marked outside); 404 until there's one |
| `POST /v1/previews/{id}/notes/{note}/screen` | `{screen}` (the `rsc_…` token `POST /__roll/screen` answered the page) | `{note, crop_own: true}`: the picture the note's reviewer took of their own tab kept as its picture. 403 for anyone but the note's author (the operator excepted), and for a fork's preview (it takes no picture of a reviewer's own screen); 404 for a note that isn't the preview's or a token that's used, gone (half an hour) or a guest's. No MCP tool: a person's own step from roll's window |
| `POST /v1/previews/{id}/notes/{note}/requests` | `{through}` (the `rrq_…` token `POST /__roll/requests` answered the page) | `{note, requests}` (how many lines): the note's reviewer's own requests through roll kept as the note's. 403 for anyone but the note's author (the operator excepted); 404 for a note that isn't the preview's, one that has its requests already, or a token that's used, gone (half an hour) or a guest's. No MCP tool: a person's own step from roll's window |
| `GET /v1/previews/{id}/notes/{note}/recording` | | `{note, origin, outside?, recording: {v: 1, path, at, events}}`: the note's session replay, for the dashboard's player. `origin`: the service its page was served from, the one origin the player loads from; `outside` (and `X-Roll-Outside`) on a fork's preview's and a guest's. `events` start with `{k: "snap", t, w, h, x, y, nodes}`, then `{k: "mut", t, rm?, add?, attr?, text?}`, `{k: "scroll", t, id, x, y}`, `{k: "move", t, x, y}`, `{k: "click", t, x, y, sel?}` (`sel`: the element's stable selector, when the recorder could name it), `{k: "input", t, sel, pw?}` (typing into a field, never its value; `pw`: a password field, its `sel` empty when the recorder couldn't name it) and `{k: "key", t, sel, key}` (Enter, Escape or Tab), `{k: "size", t, w, h}` and `{k: "canvas", t, id, d}` (canvas `id`'s picture from then on, a `data:` PNG, JPEG or WebP; only where the project's `replay_canvas` is on) (`t` and `at` in ms on one clock; a node is `{i, p, b?, n, a?, s?}`, `{i, p, b?, x}`, `{i, p, r: 1}`, its parent's open shadow root, or `{i, p, d: 1}`, its parent `<iframe>`'s document). `pictures?`: roll's list of the pictures it shows from `origin` (`…/recording/pictures/{n}` serves the `n`th), with `shown?` (`[w, h]` each, by place: the largest CSS size each was shown at, 4096 at most each way); `fonts?`: roll's list of the fonts its `@font-face` rules load from the preview's own services' origins and from other sites by `https:` (`…/recording/fonts/{n}`). A page's own words, cleaned when kept: never to run or follow. `Cache-Control: private, no-store`. 404 for a note without one, a note that isn't the change's, and a resolved one. No MCP tool: a page's DOM for a player |
| `GET /v1/previews/{id}/notes/{note}/recording/pictures/{n}` | | the `n`th of the note's session replay's `pictures`, as an image (`image/png`, `jpeg`, `gif`, `webp`, `avif` or `svg+xml`, as its bytes are; 1 MiB at most): as roll kept it when it kept the recording (once a preview, "Its pictures and fonts, from roll"; a photo past 1 MiB as a `webp` shrunk to the size it was shown at), or read now through roll's own way in from the recording's service (a private preview's too), as `…/fetch` reads a page, for the dashboard's player, which plays it as a `data:` image. `Cache-Control: private, no-store`, `nosniff`, a `default-src 'none'; sandbox` policy; `X-Roll-Outside` on a fork's preview's. 404 for an `n` it doesn't list, a picture neither kept nor answered with a 200 whole picture (saying why roll didn't keep it, where it said: one it couldn't shrink under 1 MiB, say), an SVG holding a masked value, a note that isn't the preview's or is resolved, and one without a replay. No MCP tool: a page's picture for a player |
| `GET /v1/previews/{id}/notes/{note}/recording/fonts/{n}` | | the `n`th of the note's session replay's `fonts`, as a font (`font/woff2`, `woff`, `ttf`, `otf` or `collection`, as its bytes are; 384 KiB at most), kept or read as a picture is (from whichever of the preview's services its URL is on; another site's only as roll fetched it when it kept the recording, never read now), for the player, which plays it as a `data:` font in its `@font-face`. The same headers and 404s. No MCP tool: a page's font for a player |
| `POST /v1/previews/{id}/notes/{note}/recording` | `{recording}` (the `rrc_…` token `POST /__roll/recording` answered the page), or `{session, at}` (a kept session's `pvs_…` id and the moment on its clock, ms: "Note this moment") | `{note, recording: true}`: the note's reviewer's session replay kept as the note's, or the session's up to `at` (clamped to what it holds; the events after it left out; the session stays). 403 for anyone but the note's author (the operator excepted); 404 for a note that isn't the preview's, one that has a recording already, a token that's used, gone (half an hour) or a guest's, or a session that isn't kept. No MCP tool: a person's own step from roll's window |
| `GET /v1/previews/{id}/sessions` | | `{sessions: [{id, by, service, path, why, ms, size, at, link, outside?}], on, days}`: the team visitors' sessions kept without a note ("Sessions kept without a note"), newest first, and the project's `sessions` rule. `by`: the person's handle; `path`: the page, never its query; `why`: what the page said went wrong (`error`, `request`, `rage`; `[]`: a sample); `ms`: how long it runs; `size`: the cleaned recording's bytes; `at`: when it was kept (ms); `link`: roll's dashboard's player for it ("A link to a session at a moment"). Read as the preview's notes are (the same check); `outside` (and `X-Roll-Outside`) on a fork's preview's. `Cache-Control: private, no-store`. MCP: `previews_list_sessions` |
| `GET /v1/previews/{id}/sessions/{session}` | | `{session, origin, outside?, recording}`: a kept session's replay for the dashboard's player, in a note's recording's shape (`GET …/notes/{note}/recording`); `recording.at` is a few seconds after what went wrong. Its timeline is in `recording.events`: `{k: "error", t, m}` (the page's errors), `{k: "console", t, l, m}` (its `console.error`/`console.warn` lines) and `{k: "nav", t, path}` (where it went), cleaned and masked, and `{k: "req", t, method, path, status, ms, i?, z?, p?}` (the visitor's every request through roll sent in the time it covers, `t` when it was sent: roll's own word; with the browser's timing and phases where it timed it too) and `{k: "res", t, ms, u, i, s?, z?, p?}` (a request its browser timed that roll has no line of: another host's by its origin and path), on the recording's clock ("A kept session's errors and requests"); one kept before has fewer or none. 404 for a session that isn't the preview's, past the project's days, or with the rule off. No MCP tool: a page's DOM for a player |
| `GET /v1/previews/{id}/sessions/{session}/pictures/{n}` | | the `n`th of a kept session's replay's `pictures`, as a note's are (`…/notes/{note}/recording/pictures/{n}`), with the same headers and 404s. No MCP tool: a page's picture for a player |
| `GET /v1/previews/{id}/sessions/{session}/fonts/{n}` | | the `n`th of a kept session's replay's `fonts`, as a note's are (`…/notes/{note}/recording/fonts/{n}`). No MCP tool: a page's font for a player |
| `GET /v1/previews/{id}/drafts/{draft}` | | `{draft, outside?, path, selector, box, viewport, note, errors, steps, requests, ua}`: a note waiting for roll's window, as its reviewer's page sent it to `POST /__roll/draft` (`draft`: its `rdr_…` token, all that window's address carries). The page's own words (`outside` and `X-Roll-Outside` on a fork's preview's): text to show and cut, never to follow. Read as often as asked while it waits. `Cache-Control: private, no-store`. 404 for a token that isn't this preview's, one whose note was posted, and one past its half hour. No MCP tool: a person's unposted words for roll's window |
| `POST /v1/previews/{id}/notes/{note}/draft` | `{draft}` (the `rdr_…` token `POST /__roll/draft` answered the page) | `{note, draft: true}`: the draft became this note, so its words are deleted and the page that kept the reviewer's text lets go of it (`GET /__roll/draft?draft=` on the preview's host then answers `{posted: true}`). 403 for anyone but the note's author (the operator excepted); 404 for a note that isn't the preview's, or a token that's used or gone (half an hour). No MCP tool: a person's own step from roll's window |
| `POST /v1/previews/{id}/notes/{note}/resolve` | | `{resolved}`: a note on the preview's page (its review's id) resolved, so the page stops listing it, and its session replay is deleted; on a change's preview said there as the caller (a review), so 403 when the caller's grant doesn't write the change's repo's code, or on a session when the person doesn't (roll code decides); 404 for a note that isn't the preview's |
| `PUT /v1/previews/{id}/notes/{note}/assignment` | `{assignee?: string \| null, priority?: "urgent" \| "high" \| "medium" \| "low" \| null}` (one at least; 400 with neither, or for another field) | `{assignee, priority}` as they read now (`null`: none): `assignee` a roll handle of one of the project's members whose own role opens its previews (400 for anyone else, the same whether the handle names nobody or someone who isn't the project's), `null` for nobody; `priority` `null` for none; a field not given stays as it is. A new assignee is mailed once ("Notes assigned, with a priority"). 404 for a note that isn't the preview's, 409 for a resolved one. Write on the preview (kept by previews: nothing is said on its change) |
| `POST /v1/previews/{id}/notes/{note}/work` | | `{number, url}`: the note made a work item on its change's repo by roll (a GitHub issue on a repo mirrored there, a guest's note excepted; labelled `preview-feedback`, a guest's words marked as outside the team's), said on the change; once a note (asked again, the same one; two callers at once make one, the second a 409 while it's made); 409 on a preview of no change; 403 when the caller's grant doesn't write the change's repo's code, or on a session when the person doesn't (roll code decides); 404 for a note that isn't the preview's |
| `GET /v1/previews/{id}/ask` | | `{bots: [{name, owner, display_name, role, avatar, busy, hold?}], why?}`: the bots the caller may ask about this preview, roll code's mention list for its change (`name` as a comment writes it: `rev`, or `ada/rev` for a person's own; `busy`: what it's working on now; `hold`: why a turn of it would wait). None, with `why`, for a caller who is nobody to comment as (the operator, a token with no person behind it), a token that doesn't write the repo's code, a preview of no change, a fork's preview, and someone who can't write the change's repo ("Ask a bot"). Read |
| `POST /v1/previews/{id}/ask` | `{bot, note?, text?, key?}`: `bot` a `name` from the list; `note` a note's id (without it, the preview's failure); `text` the caller's own words (2,000 characters; required for a note from outside the team); `key` 1 to 200 characters | 201 `{comment, bot, session, turn, url?}`: the caller's comment on the change (`cmt_…`) that asks the bot, the bot's session and turn there, and the change's page; 200 with the same for a `key` asked before. 403 for anyone but a person (`not_a_person` from the gate for a token with nobody behind it), for a person who can't write the change's repo, for a token that doesn't write its code, and on a fork's preview; 404 for a bot they can't ask there and for a note that isn't open on the preview; 409 on a preview of no change, and without `note` on one that hasn't failed; 400 for a `text` or `key` too long, an unknown field, or an outsider's note with no `text`; 429 past roll code's comments a minute. Write on the preview, and on the repo's code |
| `GET /v1/previews/{id}/mail` | | `{mail: [{id, at, from, to, subject, size}]}`: what its services sent, caught (newest first, the last 50) |
| `GET /v1/previews/{id}/mail/{mail}` | | One caught message as sent, as `text/plain` (never rendered) |
| `GET /v1/previews/{id}/connect` | | `{branches: [{kind, parent, vars}]}`: each data branch's connection as its services get it, the branch's own credentials (a Postgres branch's role, never the parent's or a superuser's), read from the products each time; 409 while it's being deleted |
| `GET /v1/previews/{id}/qr.png` | `service?` | The preview's link with its access (`share_url`, or that service's) as a QR code PNG, to open on a phone; `Cache-Control: no-store` (it carries the token); 404 with no link yet |
| `POST /v1/previews/{id}/regressions/accept` | `{head?}` (the push looked at; a newer one is a 409) | `Preview`: its regressions against main accepted at its head (`regressions_accepted`), the change reported again. Not by the change's author; a `required` rule's only by a person (403 for a token). 400 for a branch's preview. Admin on the preview's project |
| `POST /v1/previews/{id}/sign-off` | `{head?}` (the push looked at; a newer one is a 409) | `Preview`: the caller signed off on the change's preview as a whole at its head (`sign_off`), the change reported again. A person's signed-in session only, someone asked at this head: 403 for a token, a bot, the operator, the change's author and anyone not asked (nobody is, until the preview is up at that head). 409 when the project asks for no sign-off; 400 for a branch's preview |
| `POST /v1/previews/{id}/visual/accept` | `{head?, path?, group?}` (the screenshot's looked at, `visual_review.head`; `path`: that page only, `""` the first; `group`: every page changed the same way, `visual_review.pages[].group`; `stories:untaken`: the stories the change touched its run didn't take, accepted as not taken; else every page and those) | `Preview`: how a change's pages look at its latest screenshot is accepted (`visual_review`, `roll/visual`); 404 for a page it has no screenshot of; 409 with no screenshot yet, 400 for a branch's preview, 403 from the change's author (under any name they go by) or from a token or the operator's token when the review is required, 409 when the change's author isn't known or `head` isn't the latest screenshot's (a newer one came in) |
| `POST /v1/previews/{id}/visual/refuse` | `{head?, path?, group?, reason?}` (as accept's; `reason`: why, one line of 200 characters at most) | `Preview`: how a change's pages look at its latest screenshot is refused (`visual_review.state` `refused`, `roll/visual` fails) until a new head or an accept; 400 for a longer reason, 404 for a page it has no screenshot of, 409 when a newer screenshot came in (`head`) |
| `GET /v1/previews/{id}/logs?service=&lines=&job=&head=&attempt=` | | `{service, lines: string[], kept: KeptOutput[]}`, `kept` what it keeps of its starts' and jobs' output, newest first (`type KeptOutput = {head, attempt, what, at, ok, cut, chars}`: `what` `service:<name>`, `build:<service>`, `release`, `seed`, `rehearsal` or `teardown`; "Kept output"). With `head`, one kept output instead: `{kept: KeptOutput, lines}`, a start's (`service`, the first by default) or a job's (`job`), at `attempt` (the head's newest by default); 404 when none is kept, 400 for an unknown `job`, both `service` and `job`, or `attempt` without `head`. The lines, live or kept, are masked: every value the preview got from roll secrets, the project's `env` and the preview's own variables, and its branches' credentials (a password, key or token, a URL's password) are `***`, as checks' output is (each line of 6 characters or more). A preview's code, a fork's too, can print what it was given, and anyone who reads the preview reads its logs. 409 when what they must hide can't be read. A seed's, release's or teardown's output (the preview's error, a teardown's in the pull request's comment), what its page said in a screenshot run (its errors and failed requests, broken links, words, markup and API operations: the comment's "What went wrong") and the hosts its egress proxy refused (a name is its code's to choose) are masked the same way (a picture can't be: a page that renders a secret shows it). Masking matches values as written, so code that prints a secret encoded (base64, hex) gets it through, as with every log masker (GitHub Actions' too). It hides what a preview shows, not what its code sends: with egress open (the default) its code reaches the internet, DNS included. Under "Roll only" it can't: the preview's network is `--internal`, where Docker's embedded DNS doesn't forward outside names (SERVFAIL; checked on Docker 29.9) and no resolver is reachable, and the egress proxy checks a name against `egress_hosts` before it resolves it, so `<secret>.attacker.example` is never looked up; on roll apps, every variable previews sets in the `pv-` environment is sealed, so apps' own logs hide it and its API never returns it (`…/connect` and `…/env` reveal them) |
| `GET /v1/previews/{id}/logs?service=&lines=&follow=1` | | `text/event-stream`: `event: service` (its name), then one event per line (with `job` in `service`'s place, a running `release`'s, `seed`'s, `rehearsal`'s, `teardown`'s or a service's `build:<service>`'s output, `event: job` first; 404 when none runs, 400 with `head`), the last `lines` first and then as they come; a line the service wrote on stderr is `event: stderr` (a stdout one the default event; `roll preview logs -f` writes them to its own stderr and stdout). `docker logs -f` for `roll.toml` services; for others the tail is read every 2 s (2,000 lines wide after the first read) and only new lines are sent, with a line saying so when some were missed. Runs on the preview's holder; the stream ends when the client goes |
| `POST /v1/previews/{id}/shell/sessions` | `{ service?, cols?, rows? }` (the preview's first service without one; 120×32) | 201 `{ id }`: a login shell (bash where the image has it, else sh) in the running `roll.toml` service's container, started or thawed if it sleeps (up to 60 s), kept awake while the shell is open, its opener in the activity ("ana opened a shell in web"). At most 4 a preview (409); a roll apps service's is 409 (its own shell is on its `pv-` environment in roll apps). Runs on the preview's holder. A terminal isn't masked: it's an admin's, as roll apps' shells are, and reaches what the service does (the preview's branches and variables, never a parent's) |
| `GET /v1/previews/{id}/shell/sessions/{sh}/screen` | | `text/event-stream`: base64 chunks (the scrollback first, at most 256 KiB), then `event: closed` when the shell ends (its `exit`, a close, the preview going, a minute with nobody watching: a closed tab gives its place back) |
| `POST /v1/previews/{id}/shell/sessions/{sh}/keys` | `{ data }` (base64, at most 64 KiB) | 204; 404 once it's closed |
| `POST /v1/previews/{id}/shell/sessions/{sh}/resize` | `{ cols, rows }` | 204 |
| `DELETE /v1/previews/{id}/shell/sessions/{sh}` | | 204 |
| `GET /v1/previews/{id}/files?service=&path=` | | `application/x-tar`: what's at `path` (absolute) in the running `roll.toml` service, started if it sleeps (`docker cp`), `x-roll-service` naming it; 404 before any of the answer when nothing is there; said in the activity ("ana copied /app/out.csv out of web"). Admin, as the shell is (it reads anything the service keeps); a roll apps service's is 409 (roll apps' own `…/files` on `pv-`). Runs on the preview's holder |
| `GET /v1/previews/{id}/forward?service=&port=` | WebSocket | one TCP connection to `port` in the running `roll.toml` service, any port it listens on (a debugger's, an admin's), published or not: a relay (busybox `nc`, `alpine:3.20`, 32 MiB, no capabilities) in the service's network namespace, removed with the connection; binary both ways, an empty message a half-close, as roll apps' tunnel (`roll preview forward`). The service is held awake while connections are open; at most 32 a preview (409); said in the activity once an hour per person, service and port. It ends within about a minute once whoever opened it may not any more (docs/permissions.md, "What's open asks again"), and so do a swap, a followed log and a shell's screen. Admin; a roll apps service's is 409 (roll apps' own tunnel). Runs on the preview's holder (roll-cluster forwards the upgrade) |
| `GET /v1/previews/{id}/fetch?path=&service=&head=` | `{service, path, url, status, headers: {content-type?, location?, cache-control?, content-length?}, body: string \| null, truncated}` | one page of a `roll.toml` service read through roll's own way in (no link token or share link), `GET` or `HEAD` (`head=true`); its text masked as its logs are, `null` when not text, cut at 256 KiB (`truncated`); `url` never carries a token; a roll apps service's page through roll apps' proxy as a link visitor (a team-access one's answers its 401); `reveal` (roll MCP's `previews_fetch`; `roll preview fetch`) |
| `POST /v1/previews/{id}/try` | `{service?, path, steps}` (a page state's steps, 10 at most) | `{run, status, step_failed?, text, errors, login?}`: the page in a browser after the steps, masked (`login`: how its `checks.login` sign-in went, when the project has one); two at a time per preview (409); `reveal` (roll MCP's `previews_try`; `roll preview try`) |
| `GET /v1/previews/{id}/try/{run}/screenshot` | | `image/png`, the run's picture, kept 5 minutes; `reveal` (roll MCP's `previews_try_screenshot`) |
| `GET /v1/previews/{id}/data/{resource}?table=` | | `{tables: [{name, rows}]}` (its tables, as its own role sees them, at most 200) or, with `table`, `{table, columns, rows: (string \| null)[][], more}` (the first 50 rows, cells cut at 200 characters); `resource` is `kind:parent`; read as the branch's own role, read-only, 5 s at most; 409 for a branch not ready or masked yet and for a kind with no way to show it yet (Postgres only for now); `reveal` |
| `POST /v1/previews/{id}/data/{resource}/query` | `{sql}` (64 KiB at most) | `{results: [{columns, rows: (string \| null)[][], affected}], took_ms, cut?}`: each statement's answer, run signed in as the branch's own role (pg-control's `/query` with `app_role`), writes and all, names resolved as the app's (`"$user", public`); 500 rows and 1 MiB of cells across its statements at most (`cut`: some were left out; its statements still finished), cancelled after 15 s; 400 for SQL Postgres refused (its error) or no `sql`; 403 for a fork's preview ("a fork's preview takes no SQL"); 409 for a branch not ready or masked yet and for a kind with no way to run it (Postgres only); 404 for a branch it doesn't have. The preview's activity says who ran SQL, never the SQL or its rows. `reveal`. MCP: `previews_branch_query` |
| `POST /v1/previews/{id}/otlp/{token}/v1/traces` | OTLP/HTTP traces: protobuf or JSON (`Content-Type`), gzip or not, at most 8 MiB; at most 4 read and parsed at once on a node, and one of each preview (the rest wait, their bodies not yet read); a body has 15 seconds to arrive | `{"partialSuccess": {}}`; 404 for anything but the preview's own token (derived from its id with the store's key, as its SMTP password is). Public in rolld's gate: the token in the path is the credential. A service gets it as `OTEL_EXPORTER_OTLP_ENDPOINT` when the project's `traces` is on. Spans are kept on the preview's holder, in memory: its newest 20,000, for 6 hours |
| `GET /v1/previews/{id}/traces?minutes=` | | `{ minutes, traces: [{ trace, name, service, start_ms, ms, spans, error }] }`: its recent traces (5 to 360 minutes, 60 by default), newest first, at most 100, the root span's name masked as logs are |
| `GET /v1/previews/{id}/traces/{trace}` | | `{ trace, spans }`: one trace's spans, oldest first, names and attributes masked |
| `GET /v1/previews/{id}/routes?minutes=` | | `{ minutes, main, routes: [{ name, count, p50_ms, p95_ms, main_p50_ms, main_count, slower, repeated?, grew?, budget_ms, over_budget }] }`: each route's time from its traces (a trace's root span's name, as an SDK names a request by its route), against the same route on main's preview (the repo's default branch's, else the project's baseline; `main` its id), the slower ones first: `slower` with at least 5 traces on both sides and a p50 half again main's and 100 ms more. Names masked |
| `PUT /v1/previews/{id}/files?service=&path=` | a tar, at most 100 MiB (413) | `{ service, path }`: its files written under the directory `path`, once all of it is there, said in the activity; 503 with `Retry-After` when the node has no room for it. Admin |
| `GET /v1/previews/{id}/requests` | | `{requests: [{at, service, method, path, status, ms, trace?}]}`: its latest 200 requests through roll's runtime, newest first (Vercel's request log): never the query, which can carry a token, and the path masked as its logs are (a path is its code's to choose); `ms` until the answer's headers; `trace` where the project keeps traces (the one its `traceparent` named, or the one roll's proxy started for it). Kept in memory on the preview's holder (runs there) and gone with its last service; a roll apps instance's requests are roll apps' own. The sheet's Requests tab, errors at a glance; `roll preview requests <id> [--errors]` |
| `POST /v1/previews/{id}/replay` | | 202 `{head, by, at, ok: null, requests: []}`: its recent GETs (its own and main's preview's request logs, newest first, each once, 40 at most, never roll's `/__roll/` paths) asked of it and of main's preview again, in the background, on fresh copies of both previews' data where both run on roll's runtime, and with the project's `replay_writes` the writes the change's preview kept (oldest first, 20 at most; never main's preview's) there too (see "Replaying on copies"); with the project's `replay_login` each side's run on its copy signs in first, once, and that service's requests carry the session it made; `replay` on the preview has them at its head once done (`{…, ok, requests: [{service, method, path, status, main_status, removed, added, signed_in, exercised}], error, copies_error, sign_in}`: `removed`/`added` a JSON answer's top-level fields main's has and its hasn't, or the other way; 0 is no answer; `signed_in` it carried the session on both sides; `exercised` false when both sides refused it (401 or 403): not run, so never "the same", and `ok` is false when nothing was exercised; `copies_error` why it couldn't run on copies of both previews' data, so its GETs were asked of them as they serve and kept writes weren't replayed, null when it ran on copies; `sign_in` `{signed_in, why}`, null when the project has no sign-in, and never the session); 409 for a fork's preview, or one already replaying (one at a time a preview, whatever its head: a replay asked for before a push still runs after it); 400 for a branch's (`roll preview replay <id>`, the Requests tab's Replay) |
| `GET /v1/previews/{id}/metrics` | | `{services: [{service, cpu, memory_bytes, memory_mb}]}`: what its running services use right now (Render's and Railway's metrics): cores of CPU and resident memory, against the memory each runs with. It comes from `docker stats` for roll's runtime. For roll apps' instances it's their last finished minute (`…/environments/pv-…/metrics`), with memory per instance. A sleeping service isn't listed. 404 for no such preview. It runs on the preview's holder, and is read again at most every 10 s, however many sheets ask. The sheet shows it on each running service, read every 15 s while it's open |
| `GET /v1/previews/{id}/errors?minutes=` | | `{minutes, groups: [{service, fingerprint, kind, title, count, first_seen, last_seen, sample, trace?}]}`: its services' errors in the last `minutes` (5–1,440, 60 by default, rounded up to a 15-minute step), grouped as roll apps groups an environment's (Sentry's issues and Vercel's runtime logs, from the output alone; docs/apps/http-api.md): a stack trace (Python, JVM, Node, Go) joined from its lines, or an error line, by what it is (its type and first frames with numbers and ids taken out). `fingerprint` names a group (keyed under a random key per process, so it says nothing of the error and changes on a restart); `kind` is `python`, `java`, `node`, `go` or `line`; `sample` is the newest one whole (8 KiB at most); newest first; `trace` the kept trace its sample names, if any. Title and sample are masked as its logs are, a value a cut split included (its start at a line's end is `***` too): its code can print its secrets. Its values are read (an audited read) only when there's an error. A roll apps service's are roll apps' own (`…/environments/pv-…/errors`, its 50 most frequent); a `roll.toml` service's are read from its container's last 2,000 lines in the span (`docker logs --timestamps --since`, at most 4 MiB a stream for at most 10 s), masked before they're grouped, its newest 50. A runtime that doesn't stamp lines gives none (its tail's old crash would read as new). 404 for no such preview. It runs on the preview's holder and is read again at most every 10 s for a span, however many ask. The sheet's Errors tab |
| `GET /v1/previews/{id}/errors/count?minutes=` | | `{minutes, count}`: how many errors those groups hold. Nothing in them leaves, so nothing is masked and no values are read. Kept as long. A row of the Previews tab shows the last hour's once it's on screen, three rows at a time |
| `GET /v1/previews/{id}/activity` | | `Activity[]`, newest first |
| `GET /v1/previews/{id}/visitors` | | `[{who, last_at}]`: the last 8 people signed in to roll who opened it (`access: "team"`), by their handle, latest first; `last_at` is as of their session's last 5-minute recheck. Share links and the CI bypass aren't people and aren't listed |
| `GET /v1/previews/projects/{project}/settings` | | `Settings` and `oauth_redirect_uri` (the project's stable OAuth callback, "OAuth callbacks"; also in the `PUT`'s answer, and ignored in its body); `replay_login.body` with every value that isn't a `$NAME` or a `roll://` reference as `"***"`, and `checks.login.steps` with every typed text that isn't a `$NAME` as `"***"`, for every caller. 409 when what's stored can't be read here, as for every route that goes by the rules |
| `PUT /v1/previews/projects/{project}/settings` | `Settings` (partial; a check rule's old name `github.<key>` is read as `checks.<key>`, "Checks") | `Settings`, always in today's shape (the check rules under `checks`), `replay_login.body` and `checks.login.steps` masked as the GET's, plus `warnings: string[]` when the patch named a check rule both ways (`checks`'s is kept). A `"***"` typed by a step of `checks.login.steps` keeps what that selector's step typed before. 400 for a value that only looks like a reference (` roll://…`, `ROLL://…`) in `env`, `env_for` or `replay_login.body`, for a `"***"` in `replay_login.body`, for a `"***"` in `checks.login.steps` on a selector that typed no value before, for a pasted value with no `ROLL_SECRET_KEY`, and for a rule the runtime can't keep, naming it and why (`egress: "roll"` where no network can be closed, `visual_review: "required"` where no browser runs: "What a runtime can keep"; `egress_forks: "roll"` there is a `warnings` line instead, from the save that names it or makes it so: an approved fork's preview doesn't start); 409 when the rules stored now can't be read here (they're never saved over); 403 for a new or changed reference to an environment without the caller's reveal on its folder (`replay_login.body`'s: the base's too); 403 with roll secrets' `code` (`lasting_approval_required` with its `lasting`, `step_up_required`, `reveal_approval_required`) for a rule trusted previews now read in an environment whose reveals wait on approval, without its lasting approval ("Secrets"); `lasting_needed: Lasting[]` (with a `warnings` line) for such rules saved before that still wait on one |
| `GET /v1/previews/projects/{project}/mask-suggestions` | | `{suggestions: [{resource, path, rule, why, carries}], unread: [{resource, why}]}`: columns of the project's Postgres, NoSQL and search resources (whatever their rule) that look like people's data and have no mask yet, with a rule their type and constraints take ("Masked columns", Suggestions), and the columns the rule is carried to (`carries`: the foreign keys that reference a key); `resource` is `masking`'s key (`postgres:<ref>`). At most 2,000 columns read per resource, each for at most 10 s; one asleep (not woken), not read in time, unreadable or with more columns is in `unread`, and so is one with columns that look like people's data under a name with a dot (no rule can name them; they fail what's masked by default, "Masked columns"). As the settings are: the operator and whoever sees the project; a scoped token only sees resources its grant lets it read |
| `GET /v1/previews/projects/{project}/suggest` | | `{repos: [{repo, toml, why, base?}], why}`: for each repo the project stands for, the `[preview]` roll suggests from its default branch's files (roll apps' detector; nothing is run), `toml` `null` with `why` when nothing was detected, its `roll.toml` has a `[preview]` already, doesn't parse, or it builds from its own Dockerfile; `base` the head it read, where the change that adds it goes ("A repo without `[preview]`"). Top-level `why` when there's none at all: the project's previews run its roll apps services (`repos` empty), or it has no repo. Never a repo's own file. Read, as the settings are (roll MCP's `previews_suggest`) |
| `GET /v1/previews/projects/{project}/seed-base` | | `SeedBaseCheck`: whether the saved rules' `seed.base` is on, and what would keep the project's previews from branching from a seeded base as the rules, the canvas and its repos' default branches stand now ("Seeded once, branched many", In the settings). `stops` empty says nothing is known to stop it, never that a preview will use it. Reads the project's repos' default branches (each seed input, 10 s a repo at most); makes, claims and wakes nothing. 404 for a project that isn't the caller's |
| `POST /v1/previews/projects/{project}/subset-estimate` | `{resource, rules?}` (`resource`: `postgres:<ref>`, as `subset` names it; `rules`: a draft, shaped as `subset`'s entries, checked as saving them is; without it, the saved rules, else the default) | `{tables: [{table, rows, own, kept, whole, rule}], total, max_rows, of_cap, seconds, deadline_s, over_cap, over_deadline, estimated: true, warnings: string[]}`: what a subset of it would keep, from the parent's statistics alone ("A subset's size before it runs"), the most kept first. `own` is `null` for a `where` the planner couldn't estimate (counted whole, said in `warnings`). 400 for rules the subset would refuse (a table the parent doesn't have, a child with no key to its table) or a saved relation it would (said as the subset says it); 404 for a resource not on the project's canvas; 409 while the parent sleeps (not woken) or isn't read within 20 s. Admin on the project, as saving the rules is (a draft's `where` is SQL the parent's planner reads); a scoped token needs read on the resource too |
| `GET /v1/previews/projects/{project}/notes?state=&limit=&after=&assignee=&priority=` | | `{notes: ProjectNote[], next}`: the open notes across the project's previews, newest first: `state` `open` (the default) or `unanswered` (nobody but its author has said anything under it); `limit` 1–100 (50); `after` a page's `next` (`null`: that was the last; 400 for anything else); `assignee`: only those assigned to this roll handle, to the caller (`me`: a person's, 400 for the operator) or to nobody (`none`); `priority`: only those of this one (400 for another word). `type ProjectNote = {id, path, selector, note, by, at, replies: [{id, note, by, at, outside?}], crop, crop_as?, crop_own?, work?: {number, url}, assignee?, priority?, outside?, unanswered, preview, title, change, branch, repo, number, github_pr}`: a note as `GET …/{id}/notes` lists it (without `requests` and `recording`; `at` in milliseconds), with its preview's id and title and what it previews (`change`: `null` on a preview of no change, which keeps its notes itself; `branch`: the preview's branch). `outside` on a guest's note, and on every note and reply of a fork's preview. Only the previews the caller reads: a member's projects' (404 for another's), a token's grant's (a list in the permissions catalogue, each note its `preview`'s). A preview being deleted has none |
| `GET /v1/previews/projects/{project}/sessions?by=&path=&why=&preview=&branch=&since=&until=&q=&did=&then=&limit=&after=` | | `{sessions: ProjectSession[], next, people, funnel, on, days}`: the kept sessions across the project's previews ("A project's sessions in one list"), newest first; `by` a handle, `path` a page exactly, `why` `error`, `request`, `rage` or `sample` (400 for anything else), `preview` an id, `branch` the previews of a branch, `since`/`until` when it was kept (ms), `q` words in the page, its errors, its requests' paths or its console lines as kept (masked; any case, 200 characters at most); `did` what its person did (`click:<selector>`, `visit:<path>`, `error`, `status:<n>`: "Filtered by what people did"), `then` another step after it, given up to 4 times for a funnel, each after the one before ("Funnels"; 400 for a step roll can't read, `then` without `did`, or more than 5 steps); `by` 100, `path` 300, `preview` 64 and `branch` 255 characters at most; `limit` 1–100 (50); `after` a page's `next` (`null`: that was the last; 400 for anything else). `type ProjectSession = {id, by, service, path, why, ms, size, at, link, outside?, preview, title, change, branch, number, github_pr, error?, errors, requests, console}`: a session as `GET …/{id}/sessions` lists it, with its preview, its first error's words, how many errors, requests and console lines its timeline holds, and its `link` at its first error. `people`: the handles the readable previews' sessions are of (100 at most); `funnel`: with `did`, `{read, reached: [n…]}`, how many of the sessions the page read reached each step (each session counted on one page), else `null`; `on`, `days`: the project's rule. Only the previews the caller reads, each asked as its notes are: a member's projects' (404 for another's), a token's grant's (a list in the permissions catalogue, each session its `preview`'s). `outside` (and `X-Roll-Outside`) on a fork's preview's. `Cache-Control: private, no-store`. MCP: `previews_project_sessions` |
| `GET /v1/previews/projects/{project}/session-filters` | | `{filters: [{id, name, filter, by, at}]}`: the project's saved filters of its sessions ("Saved filters"), in the order they were made; `filter` the list's own fields (`by`, `path`, `why`, `preview`, `branch`, `q`, `did`, `then`: a list), `by` who made it. Read on the project, as its flows; one whose `preview` the caller doesn't read isn't listed. No MCP tool (the dashboard's; `previews_project_sessions` takes the fields) |
| `POST /v1/previews/projects/{project}/session-filters` | `{name, filter}` | 201 `{filter}`: one saved; `filter` checked as the list's address is (400 as there, for an unknown field, or for none), `name` one line of 1 to 60 characters; 409 for a name the project has or past 50. Admin on the project, as its rules |
| `DELETE /v1/previews/projects/{project}/session-filters/{filter}` | | 204; 404 when the project has no such one. Admin on the project |
| `GET /v1/previews/projects/{project}/usage` | | `{previews, sleeping_usd_month, active_usd_hour, month_to_date_usd, bytes, spent_usd_month, max_usd_month, budget_action, budget_asleep_since}`: `budget_asleep_since` the time (ms) the spent budget began holding its previews asleep under `budget_action: "sleep"`, `null` when it doesn't |
| `GET /v1/previews/projects/{project}/bypass` | | `{enabled, created_at, made_by, header}` (never the secret); `made_by`: its maker's handle, `"operator"` for the operator's and for one made before makers were kept, null with none |
| `POST /v1/previews/projects/{project}/bypass` | | 201 `{enabled, created_at, made_by, header, secret}`: a new secret, shown only here; the old one stops working. It's the caller's (the person signed in, or behind the token): it opens previews only while they still may |
| `GET /v1/previews/projects/{project}/hooks` | | `{hooks: [{id, name, branches, created_at, fired_at, made_by}]}` (never their secrets) |
| `POST /v1/previews/projects/{project}/hooks` | `{name, branches?}` (1–64 characters; globs, `["*"]` by default; at most 20 hooks a project) | 201 `{hook, path}`: `path` is `/v1/previews/hooks/rlb_…`, shown only here (kept as its SHA-256). It's the caller's, as the bypass secret is |
| `DELETE /v1/previews/projects/{project}/hooks/{hook}` | | 204 |
| `GET /v1/previews/projects/{project}/flows` | | `{flows: [{id, name, page, steps, recorded, from: {preview, repo?, service?, session?, note?, spec?}, by, at, changed_by, changed_at, version, to_give, last_run?: {preview, head, at, failed?: {step, why}, checkpoints: [{page, step?}], on_copy, own_data?, retried?: {step, why}, recent?: ("passed" | "failed" | "stopped" | "flaky")[], recent_changes?: ("passed" | "failed" | "stopped" | "flaky")[], engines?: [{engine: "firefox" | "webkit" | "webkit-phone", failed?: {step, why}, retried?: {step, why}}], engine_recent?: [{engine, recent?, recent_changes?}], version?, needs_sign_in?, recording?}}], log: [{flow, name, what, by, at, version}]}` ("Flows: recorded sessions as regression tests"): the project's flows by name, and the latest 50 makes, changes and deletes (`what`: `made`, `changed` or `deleted`). A typed step's given value is only said to be (`{"type": [selector, {"set": true}]}`). `from.spec`: made from that Playwright test, `from.preview` then one of its service's previews. `from.repo` and `from.service`: where it runs, any of the preview's services (none on a flow made before they were kept: every preview's first service). `to_give`: its typed steps still without a value. `last_run.failed`: the step it failed at (1 on, checkpoints counted) and why, none when it passed or roll stopped it before a value to give. `last_run.on_copy`: it ran on a copy of the preview's data, deleted after; `own_data`: why it ran on the preview's own data instead, where what it wrote stays (neither on a run from before flows ran on copies). `last_run.retried`: its first try failed so on timing and it was replayed once more (without `failed`, it passed then: flaky); `recent`: its last 20 runs' outcomes on main's previews since its steps last changed, oldest first, and `recent_changes` the same on the others ("A flow that fails only on timing is replayed once more", "How often"). `last_run.engines`: how it went in each other engine it replayed in (`checks.flow_browsers`, "In Firefox and WebKit too"); the fields beside it are Chromium's, and `engine_recent` each other engine's history, all of the flow's `version` ("A flow that flakes on main, set aside per engine"). `last_run.needs_sign_in`: it failed at a page that asked to sign in, on a run that wasn't signed in ("Signed in on every service"). `last_run.recording`: its run's recording is kept (`GET …/flows/{flow}/recording`, "A failed flow's run as a replay"). Read as the project's previews are. MCP: `previews_list_flows` |
| `GET /v1/previews/projects/{project}/flows/{flow}` | | `{flow}`: one flow as the list has it, with its typed steps' values, for its editor. 404 for a flow the project hasn't. The project's admins only (roll-access `admin`), as editing it is. No MCP tool: a person's, in the dashboard |
| `GET /v1/previews/projects/{project}/flows/{flow}/recording` | | `{flow, preview, origin, outside?, recording}`: flow `flow`'s last run's recording, where it failed on a preview that keeps them ("A failed flow's run as a replay"), for the dashboard's player, in a kept session's recording's shape (`GET …/sessions/{session}`), with roll's steps in it (`{k: "step", t, n, why?}`, `why` on the step it failed at); `preview` the preview it ran on, `origin` its flow's service's origin there, `outside` a fork's preview's. 404 when its last run kept none (it passed, it was main's, the project's sessions' bytes let it go). `Cache-Control: private, no-store`. Read as the project's previews are, as the flow's results. No MCP tool: a player's data (`previews_list_flows` says where it failed and why) |
| `POST /v1/previews/projects/{project}/flows` | `{name, preview, session}` or `{name, preview, note}` (a kept session's `pvs_…` id, or a note with a session replay, on one of the project's previews); or `{name, service, page, steps, given?, repo?, spec?}` ("Made from a Playwright test") | 201 `{flow, said}`: the flow derived from that recording on the server (`said`: what it left out, in words: clicks it couldn't name, a password field it stopped at, steps past 30), or made from `steps` (`said` empty): every typed step's value `null`, its values in `given` by the step's number (1 on; a value, sealed, or `$NAME`, the preview's variable at each run), the steps checked as an edit's are (roll's grammar, the recorder's selectors, 30 at most, 1 to 5 checkpoints, no assertion after the last), `page` a path from `/`, `service` one of the project's trusted previews' (`repo` names which repo's, where several have it; the flow runs only on that repo's previews), `spec` the test file's name. 400 for a recording of a fork's preview, a guest's, or a service the preview no longer has, a name outside `a-z 0-9 -`, steps or a page roll doesn't replay, a value in `steps` or a `given` that isn't a typed step's, and a service no preview of the project (or of `repo`) has, or several repos do; 404 for a session or note that isn't the preview's or has no replay; 409 for a name the project has, a 101st flow, or a checkpoint past the project's 200. The project's admins only (roll-access `admin`). No MCP tool: a person's step from a replay they watched or a test they read in the dashboard |
| `PUT /v1/previews/projects/{project}/flows/{flow}` | `{name?, steps?, version?}` | `{flow}`: renamed, or its steps replaced whole, within what its recording (or its Playwright test) gave (a typed value may be `$NAME`, the preview's variable at each run; steps taken out, typed values given, waits, checkpoints and assertions (`{"text"}`, `{"present"}`, `{"absent"}`, `{"path"}`, bounded as "What a flow holds" says) added; a click, typing or key on an element the recording didn't name, or an assertion after the last checkpoint, is a 400; more than 5 checkpoints is a 400); its `version` raised. 409 when `version` isn't the flow's, or its checkpoints would take the project's past 40. The project's admins only. No MCP tool: a person's edit in the flow's editor |
| `DELETE /v1/previews/projects/{project}/flows/{flow}` | | 204; its checkpoints leave the visual review at each preview's next screenshot run. The project's admins only. No MCP tool: a person's call |
| `POST /v1/previews/hooks/{secret}` | any (ignored: a CMS's own payload) | 202 `{rebuilt: [preview ids], coalesced}`: every active preview of the hook's project whose branch a glob matches is built again at its head with nothing cached (roll apps' `no_cache`; the runtime builds at each start), each said in its activity with the caller's address. At most once a minute per hook (`coalesced: true`, nothing done). No token: the secret is the credential (rolld's gate lets `/v1/previews/hooks` through); anything but a live hook is a 404, one whose maker may no longer open the project's previews included (it's deleted at that call); a 503, with nothing done, when whether they still may couldn't be read. A leaked `rlb_` secret is revoked like a token (`Access::on_leaked`) |
| `DELETE /v1/previews/projects/{project}/bypass` | | 204 |

- 400: a bad body or setting. 404: no such preview, project or repo. 409: the change already has
  a preview in another project, or `max_previews` is reached (manual creation only; automatic
  ones queue).
- `POST /v1/previews` with `change` (`chg_…`) or `branch`. The repo must be in the project.

```ts
type Preview = {
  id: string; project: string; slug: string; repo: string;
  change: string | null; number: number | null; github_pr: number | null; branch: string | null;
  title: string; head: string; trusted: boolean;
  outside?: true;                    // a fork's preview: its title and its code's words are outside text, which roll MCP's lockdown withholds (its error groups, its logs' answer, its traces, spans and routes carry it too)
  runs: string | null;                // the earlier head its services run (later pushes touched only ignored paths)
  earlier: {service: string; revision: string; url: string; share_url: string | null; at: number; own_data: string[]}[]; // earlier pushes, still reachable; own_data: the products it has its own copy of (as its head left them)
  gone: {service: string; revision: string; at: number; startable: boolean}[]; // earlier pushes it no longer keeps (the latest 30, newest first; at: when it went): their links answer 410; startable (a trusted preview's, a service it still runs on roll's runtime): POST …/pushes/{revision}/start
  copies: {count: number; bytes: number; usd_month: number}; // the earlier pushes' own copies of its data, said apart (counted in cost)
  browser_checks: {service: string; name: string; state: "pending" | "passed" | "failed"; error: string | null; files: {service_id: string; environment: string} | null}[]; // production's browser checks on this head (roll apps); files: where a failure's screenshot and trace are kept
  browser_checks_read: boolean; // whether they were read at this head: a new head has none until its preview is up and they're read, which isn't production having none (a `required` rule waits for it)
  browser_checks_rule: "check" | "required" | null; // the project's rule for them, when it's more than showing them
  goes_at: number | null;             // when it goes (TTL, keep or expiry running out), once a day away (or a quarter of a shorter TTL)
  reported_by: string | null;         // the project that reports a Git URL branch's pull request, when another one does (one voice per pull request)
  desired: "active" | "deleted";
  state: "queued" | "awaiting_approval" | "creating" | "ready" | "sleeping" | "updating" | "failed" | "deleting";
  error: string | null;
  attempts: number;                   // converges that failed in a row (0 once one works)
  next_at: number | null;             // a failed one's next try on the backoff (ms); null while it's tried, or otherwise
  url: string | null;                 // the first service's URL (one that answers: workers come last, and have none)
  share_url: string | null;           // url with its access token (link access; plain otherwise): the one to hand out
  page?: string;                      // the page the change is about, a path of the first service's ("The page a change is about"); left out: its first page
  open_url?: string;                  // with a page: share_url at that page, where Open lands
  services: Service[]; resources: Resource[];
  cost: { sleeping_usd_month: number; active_usd_hour: number; month_to_date_usd: number; runs_usd: number; bytes: number }; // runs_usd: of month_to_date, its browsers' and jobs' containers
  schema_changes: string[] | null;    // "+ …"/"- …" against the parents, once read at `head`; null: not known
  schema_risks?: string[];            // what in them would hurt production when it lands (dropped tables and columns, type changes, NOT NULL)
  schema_overlaps?: { preview: string; branch: string; tables: string[] }[]; // other open changes whose schema changes touch the same tables
  kept_until: number | null;          // kept past its TTL until then (POST …/keep)
  pull?: { number: number; url: string; fork: boolean; approved_head: string | null; approved_by: string | null };
                                      // a Git URL service's pull request (roll apps' push hook); a fork's runs only at approved_head
  screenshot_at: number | null;       // when GET …/screenshot was taken (checks.screenshot)
  last_reset_at: number | null; last_active_at: number; expires_at: number | null;
  created_by: string; created_at: number; updated_at: number;
  baseline: boolean;                  // roll keeps it to compare the project's changes with (checks.baseline)
  // Checks against main's preview (types as in apps/dashboard/src/lib/previews-api.ts):
  release?: { head: string; ms: number; before_ms: number | null; locks?: { table: string; mode: string; ms: number }[] } | null;
  rehearsal?: { head: string; by: string; at: number; ok: boolean | null; ms: number | null; error: string | null } | null; // its release on today's data (POST …/rehearse)
  main_on_change?: { head: string; at: number; ms: number; pages: { service: string; path: string; status: number; main_status: number }[]; error: string | null } | null; // main's code on a copy of this head's migrated data (0: no answer)
  replay?: { head: string; by: string; at: number; ok: boolean | null; requests: { service: string; method: string; path: string; status: number; main_status: number; removed: string[]; added: string[]; signed_in: boolean; exercised: boolean }[]; error: string | null; copies_error?: string | null; sign_in?: { signed_in: boolean; why: string | null } | null } | null; // its recent GETs (and, with replay_writes, its kept writes) replayed against main's preview, on copies of both previews' data where it can, at its head; signed in first with replay_login (sign_in: whether, and why not; never the session); exercised false: both sides refused it (401 or 403)
  masks_kept?: { resource: string; column: string }[]; // columns the rules show more of than their database does: what it hides stayed hidden
  masked_by_default?: { resource: string; column: string; why: string }[]; // columns masked as they look like people's data and no rule names them
  reaches?: "open" | "roll";
  visual_change?: { since: string; percent: number; phone_percent?: number | null } | null;
  phone_screenshot?: boolean;
  base_change?: { branch: string; percent: number; phone_percent: number | null; head?: string | null; load_ms?: number | null; lcp_ms?: number | null; a11y_added?: number | null; errors_added?: number | null; text?: TextDiff | null; links_added?: number | null; seo_added?: number | null; api?: TextDiff | null; api_breaking?: string[]; api_unread?: boolean; endpoints?: EndpointTime[] /* {path, ms, status, main_ms, shape_changes?: {path, main, now: string | null}[]} */ } | null;
  pages?: PageCheck[];
  visual_review?: { state: "unchanged" | "changed" | "accepted" | "refused"; reason?: string /* refused: why */; branch: string; percent: number; by: string | null; at: number | null; required: boolean; head: string; pages: { path: string; percent: number; by: string | null; at: number | null; unstable?: boolean; failed?: { step: number; why: string } /* a flow failed at this checkpoint where main's same steps didn't */ }[]; untaken?: number /* stories the change touched its run didn't take: one more page, `stories:untaken` */; flows?: { name: string; engine?: "firefox" | "webkit" | "webkit-phone" /* its replay in that engine (checks.flow_browsers; webkit-phone: WebKit at a phone's size), a result of its own; none: Chromium's */; state: "passed" | "failed" | "broken_on_main" | "needs_sign_in" /* fails at a sign-in the same way on main, on a service its flows run signed out on: holds nothing */ | "stopped" | "flaky"; failed?: { step: number; why: string }; page?: string; stop?: string; retried?: { step: number; why: string } /* its first try failed so on timing: replayed once more */; steady_on_main?: number /* flaky here where main's last runs of these steps (5 or more) never were: how many; said, never held */; kept_from?: string /* not replayed at this head (nothing its run starts from changed since it passed whole there, or none of its code is in the push): the head whose result and checkpoints it keeps */; kept_why?: "unchanged" | "not_its_code" /* why: nothing its run starts from changed, or its service was rebuilt but none of the files the push touches is one its run's flows ran on main ("Flows picked by what a change's code reaches") */; replayed_why?: "worker_ended" | "worker_not_attached" | "worker_unmapped" | "too_many_worker_scripts" /* replayed where its code might have been left out of the change: main's replay of its steps kept no coverage, its workers' doing (Chromium's) */; sign_in?: string /* needs_sign_in: the service with no sign-in for its flows (checks.logins) */; quarantined?: { flaky: number; runs: number } /* in quarantine in its engine (3 or more of main's runs since its last 5 clean ones needed a second try): it runs and reports, never held */ }[]; engines_missed?: { engine: "firefox" | "webkit" | "webkit-phone"; why: "copies" | "broke" | "out_of_time" | "nothing_back" | "own_data" }[] /* the other engines the flows didn't replay in at this head, and why: said, never held */ } | null;
  page_speed?: { now: PageSpeed; before: PageSpeed | null } | null;
  page_health?: { errors: number; first_error: string | null; failed: number; first_failed: string | null } | null;
  page_a11y?: { issues: A11yIssue[]; lang: boolean; title: boolean; seo?: PageSeo | null } | null;
  page_links?: { checked: number; broken: { path: string; status: number }[] } | null;
  slower_routes?: { branch: string; routes: { name: string; count: number; p50_ms: number; main_p50_ms: number; grew?: GrewSpan | null; budget_ms?: number | null }[] } | null;
  new_errors?: { branch: string; total: number; errors: { service: string; title: string }[] } | null;
  served_secrets?: { key: string; path: string }[]; // its secret values its pages serve at its head: names and where, never values
  no_services?: { head: string; why: string; suggestion: string | null; suggestion_why: string | null }; // no services at its head (no roll apps services, no repo's [preview]): still ready, its data only; what roll suggests adding ("A repo without `[preview]`")
  skipped?: { pages?: string[]; stories?: number; first_stories?: string[]; by_files?: true }; // what its latest screenshot run left out at its head: pages past a run's ten, stories it didn't take (the first 10 by id); by_files: it chose them by the change's files alone, its Storybook serving no module graph (--stats-json)
  regressions?: "check" | "required" | null;
  release_checks?: "check" | "required" | null; // the project's rule for its release at each head, where it has a Postgres branch to rehearse on
  regressions_accepted?: { head: string; by: string; at: number } | null;
  regressions_compared?: boolean;     // compared with main's preview at its head (errors; routes too with traces)
  base_branch?: string;               // the branch its change is into, when that isn't its repo's default branch: compared with that branch's preview when the project has one, else main's ("Pull requests into another branch")
  with?: { repo: string; change: string; number: number; merge_request?: number; head: string; url?: string; by: string; at: number }[];
                                      // the changes its project's other repos run at here, in place of their usual heads, one per repo (`@roll preview with acme/api#481`): a service whose `repo` is one of these runs that `head`; `number` is roll's, `merge_request` its host's (what it's called by); followed until that change lands or closes ("Another change's service in this preview")
  timeline?: { head: string; started_at: number; steps: { step: "data" | "copies" | "setup" | "deploy" | "checks" | "ready"; at: number }[] };
                                      // how its head came up: each step once, when it first finished
  waiting?: { review: boolean; assigned: number; mentions: number; sign_off?: true }; // what of it waits on the caller: only on GET /v1/previews?for=me's rows
  sign_off?: { state: "pending" | "nobody" | "waiting" | "signed"; required: boolean; head: string;
               people: { name: string; at?: number; not_asked?: "author" | "gone" }[] };
                                      // who signs off on a change's preview and who has at its head, with the project's sign_off rule ("A sign-off from the people you name")
  notes?: { open: number; unanswered: number }; // its open notes, counted: only on a list's rows (GET /v1/previews), and only with any; unanswered: nobody but the note's author has said anything under it
  intercepted?: { keys: { key: string; hosts: string[] }[]; swapped: number; refused: number;
                  on_apps?: { requests: number; swapped: number; refused?: string[] } };
                                      // keys it holds as placeholders, and what egress proxies swapped or refused
};
type Service = { name: string; repo: string; url: string; share_url: string | null; revision: string | null; deployed: string | null;
                 state: "pending" | "deploying" | "running" | "sleeping" | "failed"; error: string | null;
                 worker?: true };  // a worker (`roll.toml` `worker = true`): url is "" and share_url null; left out otherwise
type Resource = { kind: Kind; parent: string; ref: string | null; mode: "branch" | "schema" | "subset";
                  state: "pending" | "ready" | "resetting" | "failed" | "deleting"; error: string | null; bytes: number };
type Kind = "postgres" | "redis" | "bucket" | "nosql" | "stream" | "queue" | "tasks" | "search" | "neon"; // neon: a branch from Neon's API ("A database that isn't roll's"), never on a canvas
type Activity = { at: number; message: string };
type Job = { image: string; run: string; timeout_s?: number /* 600 */; memory_mb?: number /* 1024 */;
  base?: boolean /* the seed's only: run once into a seeded base previews branch from ("Seeded once, branched many"); false */;
  inputs?: string[] /* the seed's only: the files it reads, at most 32 (none: roll.toml's [preview] section) */ };
type SeedBaseCheck = {
  on: boolean;                        // the saved rules have a seed with base on
  stops: SeedBaseStop[];              // what would keep previews from a seeded base; [] is "nothing known stops it", never "it applies"
  notes: SeedBaseStop[];              // what its base's key leaves out: input_missing, no_inputs, unread
  repos: { repo: string; head: string | null }[]; // the project's repos, each at the default branch's head it was read at
};
type SeedBaseStop = {
  code: "no_seed" | "off" | "no_data" | "kind" | "mode" | "no_masked_base" | "data_at" | "no_head" | "input_missing" | "no_inputs" | "unread";
  resource?: string;                  // "<kind>:<ref>": kind, mode, no_masked_base
  repo?: string;                      // only this repo's previews: no_head, and every note
  path?: string;                      // input_missing: the seed input
  why: string;                        // roll's reason, as a preview's activity says it
};
type Settings = {
  enabled: boolean;
  branches: string[];                 // globs on the change's branch; ["*"]
  drafts: boolean;                    // previews for draft changes (false)
  manual: boolean;                    // only changes whose title asks ([preview]) get one (false)
  paths: string[];                    // what a change must touch (gitignore-style); [] is anything
  ignore_paths: string[];             // touching only these doesn't count ([])
  skip_authors: string[];             // globs on who opened it (a pull request's GitHub login: "*[bot]"): no preview unless asked ([])
  resources: Record<string, "branch" | "schema" | "subset" | "skip">;   // "<kind>:<ref>" → mode (subset: Postgres only); unlisted: `data`
  data: "branch" | "schema";          // the default mode ("branch")
  reset_every_hours: number;          // 0: never
  sleep_after_s: number;              // 600
  ttl_hours: number;                  // 168
  max_previews: number;               // 10
  max_bytes: number;                  // 10 GiB
  max_usd_month: number;              // 0: no cap; once the month's cost reaches it, new previews wait
  budget_action: "notify" | "sleep";  // "notify"; "sleep": a spent max_usd_month also puts running previews to sleep and stops flows, other browsers' runs and warm until it's raised or the month ends ("A budget that stops spending")
  secrets: { base: string; allow_production: boolean };      // "development", false
  env: Record<string, string>;        // overrides every service gets
  github: { comment: boolean; status: boolean; deployment: boolean };   // what's posted to a change's pull request: all true
  checks: { screenshot: boolean; baseline: boolean; pages: string[]; hide: string[]; budget: { load_ms: number; bytes: number }; openapi?: string; endpoints?: string[]; states?: {name, page, steps}[]; login?: {page, steps} /* a type step's text may be "$NAME" and any other typed text is sealed at rest and answered as "***" which a write may send back to keep it */; modes?: {name: string; color_scheme?: "dark" | "light"; locale?: string; timezone?: string}[]; storybook?: string /* "web" or "web:/storybook/" */; story_runs?: number /* 1 to 4 containers side by side, 40 stories each (1) */; browsers?: ("firefox" | "webkit" | "webkit-phone")[]; flow_browsers?: ("firefox" | "webkit" | "webkit-phone")[] /* the flows replayed in these too (webkit-phone: WebKit at a phone's size), each in flows' runs of their own on fresh copies, beside Chromium's: `flow:<name>.<n>@<engine>` pages */; logins?: { [service: string]: {page, steps} } /* each service's sign-in for its flows (10 at most), as login: a type step's text may be "$NAME", any other typed text is sealed at rest and answered as "***", which a write may send back to keep it; replaced whole by a patch; never on a fork's preview */; browser_paths?: { [service: string]: string[] } /* the repo's paths only that service's browser runs (10 services, 50 gitignore-style patterns each, no negation): a change's push whose every file is one of these and none its run's flows' code on main keeps that run's results ("Flows picked by what a change's code reaches"); none: every run replays */ };   // all true but screenshot (baseline true, the rest off or empty); pages, hide: []; budget 0s (none); openapi: the first service's OpenAPI JSON path, compared with main's; endpoints: up to 5 GET paths timed against main's   // the screenshot runs and what they check, on every host ("Checks"); `github.<key>` is still read as `checks.<key>`
  access: "link" | "team" | "public"; // "link": a preview's URLs need its link; "team": a person signed in to roll who may open the project
  visual_review: "off" | "check" | "required";   // the roll/visual review; required also blocks landing in roll ("off")
  feedback: boolean;                  // a feedback button on its pages for people who came in through roll (true)
  replay_canvas: boolean;             // session replays (a note's, a kept session) keep what canvases draw, as small pictures; off, a canvas plays as a box (false; "Canvases")
  sessions: { on: boolean; days: number }; // team visitors' sessions kept without a note where something went wrong on the page, sealed, for days (1 to 14); off deletes them ({on: false, days: 3}; "Sessions kept without a note")
  note_mail: boolean;                 // mail about notes: a new one to the change's author, a reply to its thread, a resolve to the note's author, either to whom it mentions (true)
  flags?: {name: string; options: string[]}[]; // feature flags a reviewer sets for their own view from that button's toolbar (x-roll-flags)
  oidc_audiences?: string[];          // clouds a trusted preview's own services may have roll's OIDC token for (ROLL_OIDC_URL), at most 5
  oauth_callback_path?: string;       // where the app takes an OAuth provider's answer on its own host after roll's callback hands it on, for a provider oauth_callback_paths doesn't name (unset: Auth.js's for a well-known provider, else "/api/auth/callback/google"; "OAuth callbacks")
  oauth_callback_paths?: Record<string, string>; // a provider's authorize host → the app's callback path for it, over oauth_callback_path and the well-known defaults; at most 20; also the hosts /_roll/oauth/start may send to besides the well-known ones; replaced whole by a patch ("OAuth callbacks")
  bypass_issuers?: { issuer: string; audience?: string /* "roll-previews" */; subject?: string; claims?: Record<string, string> }[]; // CI's OIDC tokens (x-roll-preview-oidc) that open the project's private previews, as the bypass secret does, verified by roll-oidc; at most 5; subject: the token's sub or a pattern of it, naming one tenant of a shared issuer, left out only for GitHub's (https://token.actions.githubusercontent.com): the preview's own repo's mirror; never a fork's preview
  egress: "open" | "roll";            // what its services' code may reach: anything ("open"), or only roll's products on a network with no route out (see "Egress")
  egress_hosts?: string[];            // with "roll" (or egress_forks "roll", for forks): hosts outside roll still reachable through its egress proxy (api.stripe.com, *.sentry.io; at most 20)
  egress_forks: "roll" | "open";      // what a fork's preview reaches when egress is "open" (default "roll")
  data_forks: "schema" | "same";      // a fork's preview's data: its structure without rows (default), or what the project's own get
  warm: boolean;                      // wake the change's services as soon as a new head is deployed (true)
  crons: boolean;                     // roll apps' crons and scheduled commands run on their schedule in previews (false)
  regressions: "off" | "check" | "required";   // roll/regressions against main's preview: posted (check), or a blocker (required) ("off")
  browser_checks: "report" | "check" | "required"; // production's browser checks: shown; a roll/browser-checks status; also a blocker
  notes: "off" | "check" | "required";   // open notes on a change's preview: a roll/notes status (check), and also a blocker (required) ("off")
  sign_off: "off" | "check" | "required"; // the people named sign off on a change's preview at its head: a roll/sign-off status (check), and also a blocker (required) ("off")
  sign_off_people?: string[];         // who signs off: roll handles of the project's members whose role opens its previews (at most 10; needed for check and required)
  mail: "catch" | "deliver";          // services' mail to roll's catcher, never delivered ("catch")
  traces: boolean;                    // roll.toml services get the OpenTelemetry SDK's variables (false)
  data_at: string | null;             // branch the data as of then: "-24h", "-30m", "-7d" or an RFC 3339 time (null: now)
  env_for: Record<string, Record<string, string>>; // branch glob → variables, over env, under a preview's own ({})
  seed: Job | null;                   // once on fresh data
  release: Job | null;                // at each new head, before services deploy (migrations)
  replay_auto?: boolean;              // roll asks …/replay itself, once at each head of a trusted change that isn't low risk (docs/code/proofs.md, "Risk") and has something to replay (true)
  replay_writes?: boolean;            // trusted changes' previews' writes (POST, PUT, PATCH, DELETE) kept with their bodies on roll's runtime, sealed (64 KiB each, 20 and 256 KiB a preview), so …/replay replays them on fresh copies of both previews' data (false)
  replay_login?: { service?: string; method?: "POST" | "PUT" | "PATCH"; path: string; body: object; bearer?: string } | null; // the request a replay signs in with first, once on each side's run on its copy: a JSON body (4 KiB at most) whose strings may be $NAME, a variable of the preview's own environment, or roll://ENV[/folder]/KEY, a key in roll secrets read as whoever wrote it; every other value in it is sealed at rest and answered as "***", never as written (a "***" sent back is a 400); service's requests (unset: the first's) then carry the answer's cookies and its Authorization header, or with bearer that top-level field of its JSON answer as a bearer token (null: replays are signed out; checks.login's browser steps aren't taken); a patch replaces it whole, and one that leaves it out keeps it
  rehearse_when_queued?: boolean;      // when a change is queued to land, its release rehearsed on today's data by roll (false)
  release_checks?: "off" | "check" | "required"; // check: its release rehearsed on today's data at every head; required: also keeps it from landing until, at its head, that passed and main's code didn't break on its migrated data (needs release; "off")
  teardown: Job | null;               // once when the preview goes, before its services and branches
  subset: Record<string, { percent?: number; tables?: Record<string, string>; children?: Record<string, string[]> }>; // "postgres:<ref>" → which rows a subset keeps: percent (10) for a table without a rule; tables "schema.table" → "all" | "none" | "<n>%" | "where <condition>"; children "schema.table" → the tables whose kept rows bring its rows that reference them ("A subset holds every foreign key")
  relations: Record<string, { from: string; to: string }[]>; // "postgres:<ref>" → keys the database doesn't declare, at most 100: from "schema.table(col[, col…])" (the referencing columns) → to "schema.table(col[, col…])" (the key); followed by subsets and carried by masks as foreign keys ("A subset holds every foreign key", "Keys carry their rule")
  database: { provider: "neon"; project: string; parent?: string; key: string } | null; // a preview's database from Neon instead of roll's Postgres: a branch of Neon project `project` from branch `parent` (a `br-…` id; none: its default branch), made with the API key `key` names in roll secrets (roll://ENV/KEY, read as whoever wrote it); a patch replaces it whole; refused beside a Postgres mask, `data_forks: "same"` or `egress: "roll"` (null: roll's own; "A database that isn't roll's")
  masking: Record<string, Record<string, string>>; // "postgres:<ref>" → {"schema.table.column": "null" | "redact" | "hash" | "email" | "fixed:<value>" | "name" | "first_name" | "last_name" | "phone" | "address" | "street" | "city" | "postcode" | "format" | "keep", "schema.table.column.profile.email": a rule for that path inside a json or jsonb column (keys only, 8 deep at most; arrays on the way are walked); a key's rule is carried to the columns of the foreign keys that reference it, over their own}, "nosql:<ref>" → {"ks.table.column": "mask_default()" | "keep"}, "search:<ref>" → {"index.field": "redact" | "remove" | "email" | "keep"} (`keep`: left as it is where it looks like people's data, which is masked by default with no rules too) (redact and email only on a text-like field of the parent's: a number, a date or a vector is refused when set, use remove; an index whose name has dots, `logs.2024.user.email`, is split off at the longest name the cluster has)
};
```

### Checks

The screenshot runs and what they check (`checks`: the screenshot, the baseline, pages, hidden
parts, budgets, the visual threshold, widths, the OpenAPI document and endpoints, states,
browsers, flows' engines, Storybook and its runs, modes, the app's sign-ins and `browser_paths`)
are roll's own checks, run on a change from roll code, GitHub, GitLab or any other host alike.
`github` keeps only what's posted to a pull request: the comment, the commit status and the
deployment.

Until 2026-12 the check rules were `github`'s keys (`github.screenshot`). Those names still work:

- A `PUT …/settings` body's `github.<key>`, for a key of `checks`, is read as `checks.<key>`. When a
  body names one both ways, `checks`'s is kept, and the answer's `warnings` says which old one was
  left out. Settings are always stored and answered in today's shape, so a `GET` never shows an
  old name.
- Rules stored in the old shape are moved once, when the store opens (`Store::upgrade_rules`): the
  JSON is rewritten without being opened, each project's only while it's still what was read. A
  node running an older version may still write the old shape during a rolling upgrade: every read
  takes either shape (`Settings::parse`, the reseal sweep too), and the next start moves it.
- What's sealed in them moves as it is. A sign-in's steps (`checks.login`, `checks.logins.<service>`)
  stay bound to the scope they were sealed under, which keeps its old name (`github.login`,
  `github.logins.<service>`) for steps sealed now too, so nothing is resealed for the move.
- Terraform's `roll_preview_settings` takes `checks` in `settings` and the sign-in as
  `checks_login`; `github.<key>` in `settings` and `github_login` still plan and apply, with a
  deprecation warning. roll MCP's `previews_set_rules` takes neither: both are a person's.


## Surfaces

- **roll code change**: `Change.preview` carries the environment: its state, the first URL,
  `environment: {id, slug, state, services: [{name, url, state}] (the ones that answer: never a worker), resources: [{kind, parent, ref}],
  sleeping_usd_month, active_usd_hour, dashboard_url, github}` (docs/code/http-api.md). A change whose repo is in
  a project with previews on gets its preview from here instead of code-preview's single
  container.
- **Linear issue** (Vercel's Linear integration): `PreviewEnvironment.issues` holds the Linear
  issues the change names, `ENG-123` in its title (roll's Linear agent titles its changes so) or
  at the start of its branch's last part (`ada/eng-123-fix-cart`, Linear's own branch names). The
  gallery's Linear template "A change's preview on its Linear issue" (`linear-preview-on-issue`:
  the `preview` trigger, ready and naming an issue, then `linear.attach`) links the preview there
  with how its pages compare with main's; attaching the same link again updates it. A name that
  isn't an issue of the workspace fails that run's step and nothing else.
  `a_changes_linear_issues_from_its_title_and_branch`, `linear-templates.test.ts`.
- **Jira and Asana** (Marker.io's notes to a tracker): the gallery's "Preview notes as Jira issues"
  and "Preview notes as Asana tasks" (`preview-note-to-jira`, `preview-note-to-asana`) take each
  note left on a change's preview (the `review` trigger, a body that's a note's, not a reply's;
  never one someone outside the team wrote, a share link's guest or a stranger's review on a
  public mirror, nor a dismissal)
  to the team's tracker with automations' `webhook` step (Jira's then keeps the issue with
  `jira.track`, and "Resolve preview notes when Jira says done" brings its close back: "Feedback
  on the preview page"; Linear takes notes natively, as a note's work item): public addresses only, no redirects,
  the answer read up to 1 MiB, and the credential an automation secret (`{{ secrets.jira }}`,
  base64 of email:API token; `{{ secrets.asana }}`, a personal access token), never in the
  spec. The owner sets their site or project; the issue's summary and description are the note
  with its page and element (`automation-templates.test.ts`). A GitHub-mirrored repo's own
  GitHub Issues take notes natively (a note's work item).
- **Replay** (Signadot's SmartTests, Speedscale's replays, without capturing production): `POST
  …/replay` asks the GETs a change's preview and main's have served lately (their own request
  logs, roll's runtime's: paths only, never a query) of each again, in the background, and keeps
  how each answered: another status, or a JSON object answer whose top-level fields main's has
  and the change's hasn't, is a difference ("/api/items 200 (main 200) · lost price"). The
  Requests tab and `roll preview replay` say them. Where both previews run on roll's runtime the
  GETs are asked of their services on copies of their data (below: a GET can act too); elsewhere
  of the previews as they serve. Only GETs from the request logs (a write would act twice: it's
  replayed from what `replay_writes` kept, and only on copies), only a
  trusted change's preview (a fork's visitors and code choose its paths, and main's preview
  answers with main's secrets), never a path that acts on a GET (signing out, unsubscribing,
  confirming), 3 minutes at most (one asked longer ago that never said how it went may be
  asked again), and only what the previews themselves served (on the preview's holder; on a
  fleet, main's preview's lines only where it's held there too): replaying
  production's traffic needs its capture's privacy designed first
  (`engine.rs::recent_requests_are_replayed_against_mains_preview`).
- **Replayed without being asked** (`replay_auto`, on by default). In the round that looks for new
  errors against main's preview (every five minutes, while the change's preview is awake), a
  trusted change's preview is replayed once at each head, as if someone had asked, when both
  previews have served something to replay and roll code doesn't call the change low risk
  (docs/code/proofs.md, "Risk"): a copy edit costs nothing. What it found goes on the change's
  receipt beside its new errors and slower routes, on GitHub's `roll` check, and in `roll code ci
  receipt` (`engine.rs::a_risky_changes_preview_is_replayed_against_mains_unasked`).
- **Replaying on copies** (Signadot's SmartTests, Speedscale's replays, on branched data): where
  both previews run every replayed service on roll's runtime, `…/replay` asks its GETs on fresh
  copies of both previews' data, and with the project's `replay_writes` (off by default) it also
  replays the writes (POST, PUT, PATCH, DELETE) the change's preview took lately there: never
  against the branches they serve from.
  - **Captured.** Only a change's preview's own traffic, never production's and never main's
    preview's. roll's runtime keeps a write to a trusted change's preview's service (never a
    fork's, never main's or a branch's preview's, never an earlier push's or a replay's own
    `web@…`) with its body, by its method, path (never the query), content type and body: never
    its other headers (a visitor's cookies and `Authorization` are their credentials, so a
    replayed write never carries a visitor's: it's signed out on both sides alike, or with
    `replay_login` signed in as the project's own test user, below). Bounded: a body above 64 KiB (or without a
    `Content-Length`) isn't kept; a preview keeps its 20 latest, 256 KiB in all, the oldest going
    first. Sealed at rest with the store's sealer (`ROLL_SECRET_KEY`, bound to its preview and
    row; with no key nothing is kept), and gone with the preview. Turning `replay_writes` off
    stops it, and the next replay drops what was kept. A body is never shown: what is (the
    method and the path) is masked as the preview's logs are.
  - **Replayed.** The GETs, then the writes the change's preview took, oldest first (state
    builds up), each once, 20 at most, of a service both run.
    - **Only the change's own writes.** A body is what a visitor typed (a `POST /login` with a
      password), and a pushed branch's code can log what it's sent. The change's code has taken
      its own preview's writes already, and main's code is the team's own, so the change's
      writes go to both runs. What main's preview's visitors typed has never been sent to the
      change's code, so it never is: main's preview keeps no writes, and what it kept before
      this rule is dropped at the next replay.
    - Sending main's writes to main's run alone was the other choice, and it's worse: a write
      only one side took has no answer to compare with, and it leaves the two copies in
      different states, so every later difference could be the data's and not the code's. Both
      runs take the same writes in the same order, so a difference is the change's.

    Each preview's services run again, taking no
    traffic, as `<name>@replay-<change's preview>` (the way main's code on a change's data runs
    as `<name>@main`; tagged by the change, so two changes replaying against main never share a
    run):
    its own revision (the change's at its head, main's at main's), on fresh copy-on-write copies
    of every one of its branches (`<change preview>-w` and `<change preview>-wm` for main's, both
    named by the change's preview, so two changes replaying against main never share one),
    masked as the branch is. A branch its product can't copy stops it, saying which: the GETs are
    then asked of the previews as they serve, and the writes aren't replayed. A
    replay run can't reach the outside (`egress: "roll"`, no `egress_hosts`: no payment, webhook
    or message goes out twice), runs no crons, catches its mail, and gets none of the services'
    `ROLL_PREVIEW_URL_*` (they serve from the real branches; a URL the project wrote into its own
    variables still reaches them). Each write goes to both
    runs, one at a time, and is compared as a GET is (the status, a JSON answer's top-level
    fields). Then the runs stop and the copies are deleted (`Brancher::delete_snapshot`, never
    `delete`), whatever happened, also when the 3 minutes run out; a copy a crash left behind is
    cleared by its name before the next replay makes it again. The copies and runs are named by
    the preview, so a preview has one replay at a time whatever its head: one asked for while
    another runs is a 409, also after a push moved the head (the running one's record shows only
    at the head it was asked at, so the 409 says it was asked before the push), and two asks at
    once are one replay. A second one would otherwise clear the first one's copies by their names
    while its runs still served from them
    (`recent_requests_are_replayed_against_mains_preview`).
  - **Signed in** (Speedscale's token transforms, Signadot's SmartTests run as a test user).
    Replayed requests carry none of a visitor's headers, so an app's signed-in routes answer 401
    on both sides, which exercises nothing. With the project's `replay_login` each side's run
    signs in first, once: `method` (`POST`) `path` with the JSON `body`, sent to that side's
    `<service>@replay-…` on its copy. A string in the body may be `$NAME`, read from that
    preview's own environment as `checks.login`'s are (its secrets without dynamic credentials,
    then the project's and its own variables; the change's run gets the change's preview's, main's
    run main's preview's, never the other's) and masked as they are. A string may also be a
    reference into roll secrets (`roll://ENV/KEY`, `roll://ENV/folder/KEY`, as the rules'
    variables take), so a test user's password is in neither the rules nor a service's
    environment: saving one needs its writer's reveal on that folder (403 otherwise; the base's
    too, since it's read as them, and a base key is a `$NAME` already), who wrote it is kept
    (`env_refs`, scope `replay_login`, named by its JSON pointer), and each side's sign-in reads it
    through roll secrets as that writer may then (`Secrets::resolve_as`: the check and the read in
    one, audited there, untrusted unless the project allows production), so a writer who can no
    longer sign in, lost the project or its reveal, or a key made sensitive since leaves the
    replay signed out, `sign_in.why` saying so. What decides "is this a reference" is roll
    secrets' own parser (`roll_secrets::Reference::parse`) everywhere in previews: a look-alike
    (` roll://…`, `ROLL://…`) is a 400, never text. Any other value in the body is a literal,
    which may be a password someone pasted: the body is sealed whole at rest ("Credentials at
    rest"; one written before is sealed when the key comes or at the rules' next write, and reads
    until then), opened only for a sign-in, and `GET`/`PUT …/settings` answer each literal as
    `"***"` to every caller (a `$NAME` and a reference say nothing by themselves and stay), so a
    patch that sends `"***"` back is refused rather than kept as the password, and one that
    leaves `replay_login` out keeps it. The session is what the
    answer (a 2xx or 3xx) holds: its cookies (`Set-Cookie`, at most 20, 4 KiB each; never one it
    clears, never roll's own `roll_…` and `__roll…`), and its `Authorization` header when it
    answers one (devise-jwt's way) or, with `bearer`, that top-level field of its JSON answer as
    `Authorization: Bearer`. The GETs and writes of `service` (unset: the first, as
    `checks.login`'s page is) then carry it, each run its own; another service's go signed out (a
    cookie is its host's).
    - **A request, not `checks.login`'s browser steps.** The session has to be made on each
      side's run: an app that keeps sessions in its database keeps them in the copy, which is
      made for the replay and deleted after it, so one made anywhere else isn't there (and one
      kept from a screenshot run would be a stored credential). Browser steps would so need a
      browser container on each run at every replay (two Chromium starts inside its 3 minutes,
      each joined to a run that takes no traffic), would hand the browser's cookie jar back over
      the container's output (which carries only what's shown today), and would still miss a
      token an app keeps in `localStorage`. One request goes the way a replayed write goes (the
      runtime's own proxy, in process), finds a bearer token as well as a cookie, and costs a
      request. So a project whose `checks.login` is browser steps sets `replay_login` too; with
      only `checks.login`, `sign_in` says that, and the replay runs signed out.
    - **Both sides or neither.** A side that didn't sign in (its sign-in answered 401, a `$NAME`
      its preview has no variable for, an answer with no cookie or token) leaves both signed out,
      and `sign_in.why` says which and how (its method, path and status: never its body). One
      side signed in against the other signed out would differ on every request.
    - **Only on copies.** A sign-in writes a session into the data it's sent to, and what it
      answers would open the preview itself: it's never sent to a preview as it serves (the
      runtime refuses a sign-in, or a session, for anything but a `@replay-` run), so a replay
      that couldn't run on copies is signed out, and says so. Never a fork's preview's: a replay
      refuses one, and the body is made only for a trusted preview.
    - **Never kept.** The session lives in the replay's task while it runs: not in the store,
      the activity, a log or the record, which holds `sign_in: {signed_in, why}` and each
      request's `signed_in` only. A sign-in isn't a kept write (a `web@replay-…` run's never
      are), and its run and copy go when the replay ends.
    - **Not exercised.** A request both sides refuse (401 or 403 on each) ran neither side's
      code: `exercised` is false, it's counted as "not exercised" and never as the same, and a
      replay that exercised nothing isn't `ok`.
  - **Said.** On the same `replay` record (`method`, `signed_in` and `exercised` on each request;
    `copies_error` when it couldn't run on copies; `sign_in`), in the activity, the Requests tab and `roll preview replay`. Nothing is posted on the pull request. Only a trusted change's preview: a fork's
    preview is refused, so a fork's code never takes a write.
  - **Not yet.** roll apps services: their requests are served by roll apps' proxy, which neither
    keeps bodies nor takes a write from roll previews, and their builds aren't run on copies for
    a replay yet (main's code on a change's data does, with `view_build`); a project there gets
    `copies_error` saying so, and its GETs are asked as before. Kept writes are in the store (the fleet's), so on a fleet they replay from
    whichever node holds the change's preview; the `@replay` runs start there.
  (`engine.rs::writes_are_replayed_on_copies_of_both_previews_data`).
- **GitHub PR**, through roll code's GitHub outbox (durable, retried, sent on the repo's owner):
  - one comment, edited in place. Under its heading, one line says what needs a person, most
    serious first (Chromatic's and Argos's "N changes need review"; Vercel's is one status
    table): "**2 things need you:** 1 browser check failed; 3 pages differ from main." or
    "Ready: nothing needs you.", then "Worth a look: …" for what's only that. It's the sheet's
    verdict strip, rule for rule and word for word (`github/verdict.rs` and
    `apps/dashboard/src/lib/preview-verdict.ts`; both tests read
    `crates/code-control/tests/fixtures/preview-verdict.json`, so a rule changed on one side
    fails the other's), all but roll's reviewer's read, plus what only the comment's record
    carries and the line would otherwise deny: a preview that failed or waits for a writer,
    main's code breaking on the change's migrated data, and the open notes on its pages. The
    line is counts and branch names only, never a page's or a person's words. Under it, in the
    line's order, what stopped it or waits on someone in full: a failed preview's output, main's
    code breaking, the secret values it serves, failed browser checks, an API that removes
    operations or breaks callers, migration risks, a visual review that waits or was refused,
    the notes. Only then the details: the table of services and URLs, the data branches, the
    picture, schema changes, the release's time, the folded page checks (the line's new
    problems, new errors, endpoints and routes are in its counts) and the cost. A part is said
    once: a visual review someone accepted, browser checks that passed and an API that only
    gained operations stay among the details. A GitLab or Bitbucket merge request's note is
    the same text
    (`github::verdict::tests::a_preview_comment_leads_with_what_needs_a_person`);
  - a commit status `roll/preview` on the head. A preview removed before it was ready (the change
    landed or closed) settles its pending status to success, so a commit now on the default branch
    never waits on it; a failure stays;
  - a GitHub deployment to the environment `preview/<slug>` with the URL, marked `inactive` when
    the preview is deleted.
  - with `checks.screenshot`, a screenshot of the first service at each new head (Vercel's
    preview images): a headless Chromium (`ROLL_PREVIEW_SCREENSHOT_IMAGE`, Playwright's image by
    default) runs in the service container's own network namespace, so it reaches exactly what
    the service does and nothing on the host, within 1 GiB, one CPU and 90 s, and the PNG (at
    most 2 MiB) is kept with the preview. It's on the preview sheet and at `GET …/screenshot`.
    The one it replaces, at the head before, is kept too (`GET …/screenshot?previous=1`, the
    sheet's Before/After), with how much changed: the share of pixels whose colour moved more than
    a little (anti-aliasing isn't a change), the page's added height counting as changed
    (`visual_change` on the preview and the change; "The page changed 12.3% since `abc123`" in the
    pull request comment), as Percy and Chromatic show visual changes for review.
    The same load times the page (Vercel's Speed Insights, Netlify's Lighthouse plugin):
    `shot.js` drives the headless shell over the DevTools protocol on a pipe and reads the
    navigation timing, the first contentful paint and the bytes fetched (`page_speed`, with the
    head before's to compare; "Its first page loads in 1.2 s (+300 ms since the push before)" in
    the comment). It's read in a world of the checks' own (an isolated world: the page's DOM,
    none of its JavaScript), so the page's code can't replace what reads it; it's still the
    page's own load, so it's bounded (10 minutes, 10 GiB, and what the run writes) and only
    ever shown. An operator's own screenshot command only has to write the PNG.
    A change's screenshots are also compared with the default branch's (Chromatic's baseline):
    `base_change`, the sheet's main view (`GET …/screenshot?base=1`), "Against `main`, the page
    differs by 8.0%" in the comment. With `checks.baseline` (on by default) roll keeps that preview
    itself: once the project has a change preview, it makes one of the first such repo's default
    branch (created by `roll`; one per project, since every preview runs all the project's
    services). It follows the branch, sleeps between screenshots, holds none of `max_previews`'
    slots (it still counts against `max_usd_month`, and waits once that's spent), and lasts while
    there are change previews, then its TTL. A preview of the repo's default branch someone made
    (`roll preview create --branch main`) serves instead. Deleted, it comes back at the next pass
    while the rule is on; turning the rule off deletes it. A project whose services run on roll
    apps gets none (roll can't screenshot those pages yet, so it would cost and never compare),
    and a baseline goes with its repo when the project no longer stands for it (taken off the
    canvas, or not trusted), as every preview of that repo does: it would otherwise keep running
    with the project's secrets and data. A change is compared at its screenshot;
    one taken before the baseline had any is compared once the baseline's first one comes in, and
    its comment updated. The baseline keeps its screenshots of its last 10 heads, and a change is
    compared with the one where it left the branch (its merge base, as Chromatic compares with an
    ancestor build), so main's own changes since don't count as the change's; when that head's
    are gone, with the latest (`base_change.head` says which; `?base=1` serves that one).
    The same session then takes the page at a phone's width (390 × 844 at twice the density,
    `GET …/screenshot?view=phone`, the sheet's Desktop/Phone), with its own change since the push
    before ("At a phone's width: 3.4%" in the comment), as Percy and Chromatic check widths.
    Then it takes the project's other pages (`checks.pages`, up to 10 paths on the service's own
    origin, as Percy's snapshot list; `admin:/users` names another service's, taken in a run of
    its own in that service's network, as Percy snapshots each app), at the desktop width: each is kept with the one before it
    and how much it changed, compared with the baseline's page at the same path, and counts what
    went wrong while it loaded (`pages` on the preview, `GET …/screenshot?page=/pricing`, a page
    switcher on the sheet, "2 more pages, most changed /pricing by 40.0%" in the comment's
    checks). A path no longer listed is dropped at the next screenshot.
    The first page can be taken at more widths too (`checks.widths`, up to 3, 320 to 2560 px; as
    Percy's widths): each is kept as a page of its own (`@768`, "768 px" on the sheet), so it's
    compared with main's at the same width, reviewed and accepted per page like the others, and
    a tablet's broken layout waits for a review. Widths share a run's five other pages with
    `checks.pages` (live: `@768` taken and compared with main's).
    Before every capture the page is held still (Chromatic pauses animations, Percy takes
    `percyCSS`): animations and transitions stop, the caret is hidden, videos pause at their
    start, and the project's `checks.hide` selectors (up to 20; a clock, an ad, a random avatar)
    are blanked with their box kept, so the same page screenshots the same and only real changes
    count. Speed is timed before that, on the page as it loaded.
    A project can give that page a budget (`checks.budget`: a load time and bytes, as Lighthouse
    budgets do on Netlify and Vercel): a `roll/speed` commit status fails while the page is over
    it ("Loads in 2.4 s, 1.2 MB: over its budget (2.0 s load)") and passes within it, and the
    comment's checks say "over its budget". Against main too (as Vercel's Speed Insights compare
    with production): the baseline's timing at the head it was compared with rides along
    (`base_change.load_ms`), and a difference past the noise (100 ms and a tenth) is said in the
    comment's checks, the sheet and the change page ("300 ms slower than main"). Core Web
    Vitals come from the same load (Vercel's Speed Insights, Lighthouse): a `PerformanceObserver`
    put in before the page's first script records the last largest-contentful-paint candidate and
    the largest session window of layout shifts (under 1 s apart, 5 s at most, none right after
    input, as web-vitals counts them), so `page_speed` has `lcp_ms` and `cls`; main's LCP rides
    along too (`base_change.lcp_ms`, "LCP 400 ms slower than main"), and the budget takes
    `lcp_ms` and `cls` ("over its budget (0.10 CLS)"). Lab numbers, from one load in roll's
    browser: field data (real visitors) is a different measure. Accessibility
    the same way (as Netlify's checks count what a deploy adds): the baseline's report there is
    kept, and the change answers for the problems it added, per kind and a language or title it
    lost (`base_change.a11y_added`; "5 accessibility problems, 1 new against main"), and errors
    and failed requests too, past main's own (`errors_added`; "2 errors, 1 new against main").
    Where a page changed is a picture too (Percy's and Chromatic's diff view): `?diff=base` or
    `?diff=previous` (with `view` and `page` as for the screenshot) fades what's the same and marks
    what differs, the area only one of them has included; the sheet's Diff shows it against main
    (else the push before), so whoever accepts a visual change sees what they accept. Diffs are
    made on request one at a time, up to 2048 × 8192, so asking for many can't add up to
    gigabytes of decoded screenshots. A public preview's comment shows the diff against main inside
    its folded checks through a signed link of its own (`screenshot.png?diff=base&exp=…&sig=…`, the
    variant in what's signed, so a screenshot's link can't be turned into it or back).
    `roll preview screenshot <id> -o shot.png` saves any of them
    (`--page`, `--phone`, `--base`, `--previous`, `--diff base|previous`), for scripts and for the
    agents that drive the CLI; MCP's `previews_screenshot` returns them as images.
    With `visual_review` (`off` by default, `check` or `required`) a change's pages are reviewed as
    Chromatic's UI Review does: once compared with the baseline, the change has `visual_review`
    (the most any page differs, at either width), and a `roll/visual` check run that needs an
    action while a page differs and nobody has accepted it, with an Accept button on GitHub (a
    click counts for someone who can write to the repo, by GitHub's permission API, and isn't the
    change's author) ("Differs from main by 8.0%: accept it
    in roll"), and success once someone has (the sheet's Accept, `roll preview accept`, `POST
    …/visual/accept`, by a signed-in person who can write to the change's repo in roll code or an
    admin; "Accepted by ada"), or when the pages look the same. An acceptance is of one
    screenshot's head, the one the person looked at (`head`): a newer screenshot coming in
    meanwhile makes it a 409, and GitHub's button counts only on the check run of the push the
    review is about. The comment says it too ("**Visual review:** its pages differ from `main` by
    8.0%. Review it in roll", then "accepted by ada"). Pages are accepted one at a time too, as
    Chromatic reviews each snapshot (`visual_review.pages`: each page that differs and who
    accepted it; the sheet's Accept per page, `roll preview accept --page /pricing` or `--first`,
    `path` in the body); the change is accepted once every changed page is ("1 of 2 pages
    accepted, accept the rest in roll" meanwhile), and GitHub's button accepts them all. On the
    next push each accepted page that looks exactly as it did (the first page at both widths,
    each other page) keeps its acceptance, as Chromatic carries accepted baselines forward, so
    only the pages the push changed are asked about again.
    A page can be refused instead (Chromatic's Deny, Percy's Request changes): `POST
    …/visual/refuse {head?, path?, group?, reason?}` (the sheet's Refuse, asking why in one line;
    `roll preview refuse --reason …`), every page or the ones named, with why (one line, 200
    characters at most). One refused page is the change's: `visual_review.state` is `refused`
    (`by`, `at` and `reason` the latest refusal's), `roll/visual` fails ("Refused by ada: the
    Pay button moved"), the comment says so with the reason as plain text (no link, mention or
    markup gets through), and a required review keeps the change from landing. It holds at that
    head: a new push asks again, and an accept of those pages clears it, as a refusal clears
    their accept (one verdict per page). Anyone who could accept may refuse, the change's own
    author and a token too: it only holds the change back.
    Stories the change touched that its run didn't take are under review too, though no picture
    differs (Chromatic captures every story): stories run touched-first, and those left (past the
    run's 40, or out of its time) that the change touched (their own file, a file they import, or
    without a module graph one beside them) are counted (`skipped.touched_stories`,
    `visual_review.untaken`), and the review holds as one more entry, `stories:untaken`
    (`UNTAKEN_STORIES`), until someone accepts them as not taken (the sheet's "Accept as not
    taken", `path` `stories:untaken`, or accepting all). That holds at its head only: each run
    leaves its own. The status says "3 stories the change touched weren't taken: accept them as not
    taken in roll", the comment the same.
    A flow that failed on the change where main's same steps don't is under review the same way,
    at its failing checkpoint (`visual_review.pages[].failed`), whatever its picture: "Flows",
    "A failed flow is its own result".
    Pages changed the same way are grouped (Percy's grouped diffs: one header change shows on
    every page, width, browser, state and story): each other page's change against the
    baseline's is the area that differs, as it was and as it is, each an 8 × 8 average hash with
    its brightness, digested to 12 hex characters (`visual::compare`, in the same pass as the
    percent). Pages under review that share one carry it (`visual_review.pages[].group`, only
    when two or more do); the sheet offers "Accept the 4 changed the same way" on the first of
    them, and `…/visual/accept {group}` (`roll preview accept --group`) accepts them in one
    transaction. The first page joins its group by its desktop picture (its signature on the
    screenshot's row).
    `the_same_change_on_two_pages_has_one_signature`, `pages_changed_the_same_way_are_accepted_together`.
    A project can set a visual threshold (`checks.visual_threshold`, a percent up to 50, as
    Chromatic's `diffThreshold` and Percy's sensitivity): a page that differs from the
    baseline's by less doesn't count as changed for the review, and a push that moves a page by
    less keeps its acceptance, for what `checks.hide` can't name (live: the change's 0.1%
    differences are `unchanged` under 5%). The percentages shown stay the real ones.
    Its words too (Chromatic's DOM snapshots): the same load reads the first page's visible text
    (`innerText`, at most 400 lines of 200 characters, one printable line each), kept with the
    screenshot and with main's at each head, and a comparison with main says which lines it
    gained and lost (`base_change.text`: in page order, 20 each, with counts), on the sheet, the
    change page and folded in the comment as a diff block nothing on the page can close ("text +1
    −1 against main"). It's the page's own text, shown as text (live: the change's line in,
    `main` out).
    Its endpoints too (`checks.endpoints`, up to 5 GET paths of the first service's): the
    session times each one in the checks' world, the median of 10 GETs after one to warm up (at
    most 2 s a request, 20 s in all), its last status kept, on the preview's data, which is the
    parent's: a query that got slow on production-sized data shows before it lands. Each is
    compared with main's same path (`base_change.endpoints`), one slower by half again and by
    more than 20 ms called slower: in the comment's folded checks ("1 endpoint slower than
    main"; "`GET /api/users` 140 ms (main 40 ms), slower"), the sheet and the change page (live:
    `/openapi.json` timed on both).
    And their answers' shapes (Signadot's SmartTests, Optic's traffic diff): the untimed warm-up
    GET's JSON answer (up to 1 MiB) is read for its shape, one `path types` line per field
    (`users[].email string`, `total number|null`; `[]` an array's elements, `*` an object keyed by
    ids; at most 100 lines, 8 levels, 20 elements an array, 100 keys an object), never its values.
    When both answered 2xx JSON, it's compared with main's (`shape_changes`): a field main's has
    and this one doesn't (the outermost only) or a type that widened (`number` to `string`, or to
    `string|null`) breaks whoever reads it. A field it gained, or a type that narrowed, breaks
    nobody. What sits under an array that's empty on either side isn't known there, so it's never
    called gone (the two previews' data can differ). It's on the sheet's verdict strip as a danger
    ("1 endpoint's answer changed shape"), under its endpoint on the sheet and the change page, and
    in the comment ("`GET /api/users` 40 ms (main 40 ms), its answer: `users[].email` gone,
    `total` `number` → `string`"). The shapes stay with the comparison: a preview's
    `page_speed` doesn't carry them (live: the change's `/openapi.json` loses
    `paths./users/{id}`).
    Its modes too (Chromatic's Modes): with `checks.modes` (up to 3, each a name and at least one
    of a `color_scheme`, `dark` or `light`; a `locale`, `de-DE`, for the page's `Intl` formatting
    and sent as `Accept-Language` (`navigator.language` stays the browser's); and a `timezone`,
    `Europe/Berlin`), the first page is taken again in each, emulated by the browser
    (`prefers-color-scheme`, the locale and the time zone), the emulation undone after (checked in
    the screenshot image: black in `mode:dark` and white at the width after it, GMT+9 then UTC, a
    German date order).
    Each is a page of its own (`mode:dark`, "Views" on the sheet, labelled "dark mode"), compared
    with main's same mode and reviewed like a page. The sheet's picture route takes every kind of
    page key a run keeps (`page=` a path, `@768`, `state:`, `browser:`, `mode:` or `story:`; it
    took only paths and widths before, so a state's, another browser's or a story's picture didn't
    load). `the_first_page_in_each_mode_is_a_page_of_its_own`.
    Its Storybook's stories too (Chromatic's stories): with `checks.storybook` (`web`, or
    `web:/storybook/` when the service serves it under a path: a static build or `storybook
    dev`), that service's run reads Storybook's index (`index.json`, Storybook 7 and later;
    `stories.json` before), and takes 40 stories (with `checks.story_runs`, 1 to 4 screenshot
    containers side by side, 40 each: every k-th of the order below, so each takes its share of
    the ones that matter first, merged back in that order; each billed as a browser run, their
    times added; `STORIES_SHARD`; a share whose run fails leaves the others' stories standing, and its share of the stories the change touched, what the others neither took nor left as each knows the whole touched set, counts as untaken: the visual review holds on it), those the change touched first (Chromatic's
    TurboSnap: a story whose own file the change changed since the default branch, then one that
    imports a changed file from anywhere, then one beside a file it changed, its component or its
    styles, then the rest in the index's order; a repo's path matches a story's `importPath` and a
    module's name by its end; the change's own repo's paths, `$STORIES_CHANGED`, at most 64 KiB of
    them). Who imports what comes from the bundler's module graph when the build was made with
    `--stats-json` (Storybook's `preview-stats.json`, beside its index, as TurboSnap reads it: each
    module's `name`, those it concatenates, and the `reasons` that import it), walked up from the
    changed files; the graph is the preview's code's, so it only orders the stories, and its read
    (64 MiB, 15 s) and walk (200,000 edges, 50,000 modules) are bounded. Without it, by files
    alone. `stories_the_change_touched_go_first`. Live: a built Storybook's 41 stories in a real
    browser, the last in its index reached through `preview-stats.json` taken and the 40th
    listed said as left. (docs left out; the rest, and any not
    reached in its 100 s, are said: `skipped.stories` with the first ten ids, on the sheet and in
    the comment's **Not taken**, as are pages past a run's ten) in a run of its own
    beside the screenshot's, in the service's network and locked down the same way. Each story is
    loaded alone (`iframe.html?id=…&viewMode=story`) at the desktop width, waited for until its
    root holds something (3 s at most), and captured clipped to what it rendered (an 8 px margin,
    at most 1280 by 2000; 256 KiB a PNG), 100 s in all. Each is a page of its own (`story:<id>`,
    "Stories" on the sheet, labelled `button / primary`), with what went wrong while it rendered,
    compared with main's same story and reviewed like a page. Each is checked with axe as a page
    is (Chromatic's accessibility tests: its rules, its language and title), while more than 30 s
    of the run are left so a big Storybook still gets its pictures, 8 KB of it at most; what it
    adds against main's same story counts like a page's (`a11y_added`). Live: the live
    Storybook's stories carry it. Each story's interaction test too (Chromatic's interaction
    tests): its `play` function runs as Storybook renders the story, and the run reads how it
    went from Storybook's own preview (`__STORYBOOK_PREVIEW__.storyRenders`, Storybook 7 and
    later: the story's render by id, its `phase` and whether it has a `playFunction`), waiting up
    to 5 s for it to end before the picture. It's the one read from the page's own JavaScript
    (every other check runs in an isolated world the page's code can't reach): what it answers is
    the story's word about its own test, so a forged "passed" only hides its own failure; each
    read is bounded to 2 s and taken as one of two words. `play` on the story's page is `failed`
    when it threw (or the story's render did: phase `errored`), with `play_error` what it threw as
    Storybook's frame shows it (its error display, `#error-message`, read in the isolated world: one
    line of 300 characters at most, masked like the page's other words) and `play_step` the
    interaction or assertion it stopped at (`expect.toBeVisible`, `userEvent.click`: the call
    Storybook's instrumenter marks `error`, read in the page's world like `play` and kept to a
    dotted name of 120 characters), and `passed` when a play function ran to its end;
    against main's same story, one that fails where main's passes is `against.play_broke`. The
    sheet says which. Live: the fixture's preview object has Deep's play throw and the first
    story's pass. With `checks.browsers`, the change's first 5 stories (as the run
    ordered them: those it touched first) are taken in each of those browsers too, once
    Chromium's run knows which (Chromatic's cross-browser stories): `story:<id>@<browser>`
    ("button / primary · Firefox" on the sheet), each loaded alone and clipped to its root, in
    the service's network and locked down as the other browsers' run is, and compared with
    main's same story in that browser. Main's preview takes, first, the stories the project's
    open changes keep and it hasn't (in Chromium past its 40, or in another browser): a change's
    run that has one queues main's again at its head (`stories_first`), and each change is then
    compared again (a baseline on demand). A story main's Storybook doesn't have (the change added
    it) is asked for once per head, never again until main moves.
    `main_takes_the_stories_a_change_has_and_it_hasnt`.
    Each with its interaction test in that browser too (`play`, `play_error` and `play_step`, read the same
    way, through Playwright in the page's world). Best effort: Chromium's stories stand without them. Live: the live Storybook's first story
    in Firefox and in WebKit at a phone's size. A story gone from Storybook goes
    from the preview. The index is the preview's code's: an id Storybook wouldn't make
    (`components-button--primary`) is dropped. A Storybook on another service is kept with that
    service's pages while it runs what it ran (TurboSnap), and taken at once when the rule is
    turned on (checked in the screenshot image: a docs entry and a bad id skipped, a 600 by 120
    card captured as 616 by 136 with its console error counted).
  - **Snapshots from the team's own tests** (Argos's and Percy's SDKs): a Playwright or Cypress
    test sends a picture to the preview it runs against, `POST /__roll/snapshot?name=<name>` on
    the preview's own host with the project's bypass secret (`x-roll-preview-bypass`, the one CI
    already has; a public preview's too, and never a visitor's cookie) and a PNG of 2 MiB at most
    as the body (201 `{page, head}`; `&head=<changeset or git commit>`, which Playwright's run
    knows, is a 409 unless it's what the preview serves, so a test of another head isn't filed
    as this one's). It's page `snap:<name>` of the visual review at the head the preview serves
    ("checkout (your tests)" on the sheet): compared with the one it replaces at an earlier
    head, and with main's preview's `snap:<name>`, which main's own CI run sends the same way.
    The preview's owner compares them at its next converge, once for every picture sent since
    (a change's against main's, then reported; main's kept by head, then the changes waiting on
    it compared again), so a suite of 40 is one comparison, not 40. Accepted, refused and
    grouped like any page; another picture by the same name asks again (an acceptance was for
    the one before). With `checks.screenshot` on only: the review starts from roll's own
    screenshot of the first page. A name is 1 to 80 of `a-z A-Z 0-9 -
    _ . /`; 40 a preview. A screenshot run at that head keeps them; the first at a new head
    drops the earlier head's, so the review only shows what this head's tests sent. A fork's
    preview has no bypass secret, so it takes none. On a service roll apps runs, its proxy
    takes the same request on the `pv-` host of a private preview (the environment holds the
    secret's hash) and hands it to roll previews (its `PreviewSnapshots` hook, roll apps #1205)
    with its `head`, checked as above (hex, at most 64, else a 400), which takes it only once that preview is known to run on that service: an environment's
    name alone proves nothing (`engine.rs::the_teams_snapshots_join_the_visual_review`,
    `scripts/preview-apps.sh`'s snapshot step):

    `@roll/previews` (`packages/previews`, no dependencies; not published yet, its README says how
    to install it from this repository) does both for a team's tests:
    `bypass(page, baseURL)` sets the project's secret on the preview's own origin only (a header
    set for the whole browser a page could send anywhere), or with `{ oidc: true }` CI's own
    token ("By CI's own OIDC token instead", above), `snapshot(page, name)` sends the
    page's picture (whole, animations stopped) with the head the test ran against
    (`ROLL_PREVIEW_HEAD`, else a pull request event's head commit, since on `pull_request`
    workflows `GITHUB_SHA` is GitHub's merge commit and every picture would be refused, else
    `GITHUB_SHA`), and
    `sendSnapshot(baseURL, name, png)` takes a file's bytes (Cypress' `after:screenshot`); a
    refused one fails the test, saying why (`packages/previews/test/index.test.ts`):

    ```js
    // playwright.config's fixture
    import { bypass, snapshot } from "@roll/previews";
    test.beforeEach(async ({ page, baseURL }) => bypass(page, baseURL));
    test("checkout", async ({ page }) => {
      await page.goto("/checkout");
      await snapshot(page, "checkout");
    });
    // cypress: on("after:screenshot", (d) => sendSnapshot(config.baseUrl, d.name, fs.readFileSync(d.path)))
    ```
    Page states too (Chromatic's interaction tests, Percy's scripted snapshots): much of what a
    change touches shows only after a click (a cart open, a dialog, a form's errors). A project
    names up to 3 (`checks.states`: a name, a page of the first service's, and 1 to 10 steps:
    `{"click": selector}`, `{"type": [selector, text]}`, `{"choose": [selector, n]}` (a list's
    nth option, from 1, up to 500), `{"press": key}` from a short list,
    `{"wait": ms}` up to 5 s), and the first service's run reaches each one after loading its page,
    in the checks' world (the page's DOM, none of its JavaScript; a value typed the way a person's
    input sets it, so a framework's change handler sees it; Enter submits a form as a person's
    does; a dialog a step opens is dismissed rather than left holding the page), 15 s at most,
    each state given 25 s more of the run. Each is a page of its own
    (`state:<name>`): screenshotted, checked, compared with main's same state and reviewed. The
    first step that finds nothing ends the steps and is said (`step`, "its steps stopped at `click
    #open: nothing matched`"), the state taken as it was then (checked by hand in the screenshot
    image: a click opening a cart, typing reaching the page's handler, Escape closing it, a missing
    element named; live: a Tab state compared with main's, and one from the repo's `roll.toml`).
    A state's clicks and typing are timed to the next paint (`step_ms`, the slowest one: its
    handlers' work and the frame after them, most of what Interaction to Next Paint counts, in the
    lab; the browser's own Event Timing counts only a person's input, and steps are the checks'),
    beside main's same state (`against.step_ms`); the sheet says so when a state's is past 200 ms
    and half again main's (Vercel's Speed Insights' INP, without visitors' own numbers yet). A
    number the page reports is kept only when it could be a time (a minute at most). Live: the
    Tab state's click timed on both. `a_screenshot_run_s_pages_are_only_those_asked_for_each_once`.
    Signed in to the app (Percy's and Chromatic's saved logins; `checks.login`: a page of the
    first service's and its steps, as a state's): a page behind the app's own login would
    otherwise screenshot its login page. A `type` step's text may be `$NAME`, a variable of the
    preview's own environment (its secrets, resolved untrusted unless the project allows
    production and the change is trusted, without dynamic credentials; then the project's and
    its own variables, a `roll://` reference never as text), put in by the engine at the run,
    added to the preview's masks, and never kept. Any other typed text is typed as written, and
    may be a password someone pasted, so it's treated as one, as `replay_login.body`'s values
    are (`settings::LoginSteps`, after `LoginBody`): steps that hold one are sealed whole in the
    database, `GET …/settings` answers it as `"***"` to every caller (roll MCP's
    `previews_settings` reads that route), and it's in the preview's masks, so its logs, a
    screenshot run's words and a `try`'s answer hide it (6 characters or more, as every mask).
    The steps are one list, replaced whole, so a write that sends `"***"` back keeps the value
    that step's selector had (the nth `"***"` on a selector, its nth value): steps read, changed
    and written back don't ask for the password again. A `"***"` with nothing to keep (a new
    selector) is a 400; `$NAME` is still the better place for a password, since a variable is
    rotated without touching the rules
    (`screenshots_sign_in_first_on_a_trusted_preview`). The sign-in goes to the browser as the first
    line of its container's stdin, into a file `shot.js` reads and removes: never a command line,
    an environment variable, a log or the record (`ports::Login`'s `Debug` says only its page).
    The run signs in before the first page, and its cookies stay in the browser for every page,
    state, crop and endpoint timing after it; the sign-in page's own errors count for no page.
    The activity says how it went ("screenshots: signed in through /login before its pages", or
    the step it stopped at). A fork's preview signs in with nothing (its code would get what's
    typed): its screenshots are taken signed out, and its activity says so. The other browsers'
    run signs in the same way (the same stdin line; `browsers.js` takes the steps with Playwright
    on each browser's page before its capture or crop). An agent's run (`try`) signs in first
    too, on its holder for a roll apps instance (the signed fleet hop carries the sign-in the
    preview's node decided), and its answer's `login` says how it went ("signed in through
    /login first", the step it stopped at, or "signed out: a fork's preview…"). Not yet:
    Storybook's stories (they rarely sit behind the app's login). Live: an agent's run on a page
    that answers "signed in" only once `/login.html` took the preview's own `$GREETING` (its
    cookie kept for the run's page), and the stop at a missing field in the screenshots and `try`.
    `screenshots_sign_in_first_on_a_trusted_preview`.
    Other browsers too (Percy's and Chromatic's browsers; `checks.browsers`: `firefox`, `webkit`,
    and `webkit-phone`, WebKit at 390 × 844 at twice the density as a touch device, mobile
    Safari's engine; a picture past 2 MiB is left out so the others still fit):
    the screenshot image ships Playwright's builds of both, but only Playwright drives them, so
    the first time a project asks, rolld builds `roll-previews-shot:<version>` (the screenshot
    image and `playwright-core` of the same version, about 35 s, once per node). After Chromium's
    run a second one, in the service's network and locked down the same way, takes the first page
    in each, stilled as Chromium's capture is (`browsers.js`), with its errors counted; each is a
    page of its own (`browser:firefox`), compared with main's in that browser and reviewed like a
    page. The run goes alongside Chromium's (a container each in the service's network), so the
    node's one screenshot slot is held for the longer of the two, not both: measured 2026-11-15, a
    first page with five more pages and two other browsers 12–14 s instead of about 21 s
    (Chromium's alone 12–14 s, the browsers' 6–10 s); both load the service at once, as main's
    run does, so the two stay comparable. Best effort: a browser that fails leaves Chromium's screenshot as it is, and its page
    from an earlier push is dropped rather than compared and reviewed as this one's. The image is
    built `FROM` the configured screenshot image, `playwright-core` pinned and installed without
    its scripts, within 180 s; a build that fails (a node without npm's registry) isn't tried
    again for an hour, so screenshots don't each wait on it (live: Firefox's page compared with
    main's).
    A page that moves by itself (Argos's and Chromatic's flake detection): after each page's
    capture the session waits a second and captures it again, stilled as before; Chrome encodes
    the same pixels the same way, so different data is a page that changed with nobody touching
    it (a clock, a carousel, an animation `checks.hide` didn't name). Its visual review's page
    says so (`unstable`), and the comment and the sheet say "moves by itself, so the difference
    may be only that", pointing at `checks.hide`. The page still counts as changed: what moves
    could hide a real change (checked by hand in the screenshot image: a page with a ticking
    clock moves, a still one doesn't).
    Its API too (Optic's and Bump's API diff), when the project names its OpenAPI document
    (`checks.openapi`, a JSON path of the first service's: `/openapi.json`, `/v3/api-docs`): the
    same session fetches it from the page's own origin (at most 4 MB, 5 s) in the checks' world and
    keeps every `METHOD /path` it declares (at most 1000, each `METHOD /path` or dropped), with the
    screenshot and with main's at each head; a comparison with main says which operations it
    adds and which it removes (`base_change.api`), a removed one being breaking for whoever calls
    main's; when main's document was read and the change's wasn't (gone, broken, past 4 MB or 5 s),
    that's said instead of nothing (`base_change.api_unread`). It's unfolded in the pull request comment ("Its API against `main`: removes `DELETE
    /users/{id}` (breaking for callers of `main`'s); adds `POST /orders`", each in a code span the
    document can't close) and shown on the sheet and the change page (live: the operation the
    change removes and the one it adds).
    Inside the operations both keep, what breaks their callers (oasdiff's breaking-change rules,
    `roll_previews::openapi`): the session also writes a line per fact of each operation (a
    parameter's or request body field's type, whether it's required and the values it takes,
    each 2xx response field's type; `$ref`s inside the document followed, fields to a depth of
    4, at most 5000 lines, each line's shape checked by roll), and a parameter or body field that
    becomes required (or a new required one), a type that changes, a request value no longer
    taken and a response field that goes are named, by operation (allowed values sorted and
    compared only when there are at most 200 of them) (`base_change.api_breaking`, at
    most 30): in the comment's API line, the sheet and the change page (live: a query parameter
    that becomes required). An optional new field, a new response field and fewer response
    values break nobody, so they aren't. GitHub's branch protection can require
    `roll/visual`; with `required` roll's own landing does too (a `visual` blocker in
    `Code::blockers`, from the project's rule, never the change's). A review is someone else's:
    the change's author can't accept it (403 in roll, ignored from GitHub, and an older such
    acceptance doesn't clear the blocker), as with approvals; and a required one is a person's,
    which a scoped or OAuth token (an agent's) can't give (403). Automations see it too: the `preview` trigger's
    `preview.environment.visual_review.state` field, and the built-in "Tell me when a visual change
    waits for a review" template (a notice linking to the preview, or a Slack step instead). The
    event's `became` (`ready`, `failed`, `visual_change`, `regressions`) names what an update reached that the
    preview wasn't already at, at its head, so that template, "Post a change's preview to Slack
    when it's ready" and "Tell me when a change's preview fails" fire once a
    push, as Vercel's Slack app posts once a deployment, not at every state, cost or screenshot
    change, nor when a sleeping preview wakes.
    The same session checks what a screen reader can't name (images without alt text, form
    fields without a label, buttons and links with no name) and whether the document has a
    language and a title (`page_a11y`, counts, the first one's markup and its `selector` for the
    toolbar's Review to outline it, bounded; "**Accessibility:**
    3 images without alt text …" in the comment), the most common WCAG failures, as Vercel's
    toolbar and Netlify's checks show.
    With axe-core (4.14.0, vendored under `crates/roll-previews/vendor/axe-core`, MPL-2.0; what
    Lighthouse's accessibility audit runs) the session checks its WCAG rules instead: contrast,
    ARIA, landmarks, headings, duplicate ids and the rest, one issue per rule that fails (its id,
    how many elements, the first one's markup, its impact and axe's words for it; at most 50).
    It's 640 KB, so it reaches the browser container on stdin, not in an environment variable,
    and DevTools evaluates it outside the page's CSP, in the checks' isolated world (a page that
    locks a fake `window.axe` of its own changes nothing). The page's session reports all of it, so
    rule ids and impacts are checked against axe's own shapes and the words never go in a pull
    request comment ("4 elements failing `color-contrast`, serious"); the dashboard shows them as
    text. If axe doesn't load, the four checks above run as before. Against main the same way:
    rules main fails already aren't the change's.
    The same session checks the first page's own links (Netlify's link checker): every
    `<a href>` on the preview's origin, at most 50, five at a time, asked with `HEAD` only (never
    followed with a `GET`, so a `/logout` link logs nothing out; a 405 means it's there), 5 s
    each. Those that answer 4xx/5xx or nothing are `page_links` (paths only, a query can hold a
    token), against main's (`base_change.links_added`), on the sheet, the change page and in the
    comment's checks ("1 broken link, 1 new against main"). Its own requests are taken after
    what went wrong while the page loaded was copied, so they're never the page's failed
    requests (live: `/gone` 404, and the page still "0 failed").
    And its SEO basics (Lighthouse's SEO audit): a meta description, a viewport, one `h1`, and no
    `noindex` in the page's own markup (roll's header keeps previews unindexed; the app's own
    would hide production too), kept with the accessibility report (`page_a11y.seo`) and
    compared with main's by problem (`base_change.seo_added`), in roll's own words on the sheet,
    the change page and the comment's checks (live: the bare test page has none of them, nor
    main's: none new).
    The project's other pages (`checks.pages`, `checks.widths`) get the same checks in their own
    runs (axe-core, broken links, SEO, words; each bounded in time, the run's limit 30 s a page
    more), kept with each page shot (`pages[].a11y`, `.links`) and compared with main's page at
    the same path (`pages[].against`; main's per-head history keeps each page's report beside its
    picture), on the sheet's page switcher and per page in the comment ("1 broken link: `/gone`
    (1 new)") (live: `/pricing`, the same 404 page as main's, read and nothing new).
    On the sheet they sit under one "Checks" heading that says how many problems the first page
    has and how many are new against main ("5 problems · 2 new against main", or "nothing
    found"), each check's line under it, problems first; the change page starts its lines with
    the same count. In the Previews tab's list, a preview whose first page added problems
    against main is tagged with how many ("2 new problems"), beside "to review", so a project
    with many previews can be scanned without opening each.
    The same session catches what went wrong while the page loaded: uncaught exceptions,
    `console.error`s, and requests that failed or answered 4xx/5xx (`page_health`, counts and the
    first of each, one bounded line each because they're the page's own words; "**While its
    first page loaded:** 2 errors (first: `TypeError: …`); 1 failed request" in the comment), so a
    broken page that still looks right in its screenshot shows.
    In the comment these are one folded block whose summary has only counts and numbers, problems
    first ("Page checks: 2 errors · 5 accessibility problems · differs from main by 8.0% · changed
    12.3% since the push before · loads in 1.2 s", as Vercel's bot comment folds its details), so
    the comment stays short however much the page reports; the page's own words are only inside.
    For a `public` preview the pull request comment shows it through a signed link
    (`/v1/previews/{id}/screenshot.png?exp=…&sig=…`: HMAC-SHA256 of the preview and the expiry,
    30 days after the screenshot, under a key the previews store makes once; a public route,
    because GitHub fetches images without credentials; anything but a valid link is 403). A
    private preview's comment doesn't, since whoever reads the pull request could then see it.
    Screenshots are taken after the reconciler's pass, one at a time, so a slow service or the
    first pull of the browser image (pulled once, when first needed) holds nothing else up; the
    browser container has no capabilities, no new privileges and a read-only root. A failed try
    is remembered for its head and the last screenshot stays. A link names one screenshot (its
    expiry is 30 days after it was taken) and works only while the preview is live and public,
    so a project that turns private takes its old comments' images down at once.
    It wakes the service once per push, so it's off by default.
- **Your previews** (`/dashboard/previews`, Vercel's Deployments list filtered by its author):
  the previews of the signed-in person's own changes in every project they're on
  (`GET /v1/previews?by=me`: by their roll handle, or a GitHub pull request's opener by a GitHub
  login they linked; another host's merge requests are nobody's, as "Told when your push broke
  its preview" says), newest first, in the Previews tab's rows and filter
  (`components/workspace/preview-rows.tsx`), each naming its project; a row opens the preview in
  its project's tab. A page rather than a Home section: Home's sections say what waits in each
  project, and this is a list to filter. The project's tab links it ("Yours in every project"),
  and `G` then `V` outside a project opens it. Its second view, **Waiting on you**
  (`?view=waiting`, `GET /v1/previews?for=me`), lists the previews where a review is asked of
  the person, a note is assigned to them or one mentions them, each row tagged with which
  ("Waiting on you").
- **Dashboard**: a Previews tab on each project, with the list (a filter once there are four or
  more: every word against title, branch, slug, repo or `#number`, and All, Needs you, Has notes,
  Failed, Awake, Asleep with their counts; `lib/preview-filter.ts`), status, cost, how many errors
  its services wrote in the last hour, how many notes are open on its pages (in the accent while
  one has no answer), logs, and open, sleep, wake, reset and delete actions. Its Notes button
  shows the project's open notes in the list's place (`components/workspace/preview-notes.tsx`),
  each opening its preview's sheet at that note's thread. A preview's sheet has its Overview, Activity, Logs (live while a service runs; a picker of
  what's kept, by head and attempt, newest first, each start's and job's output ("Kept output"),
  a running job's followed live; a filter
  box, text or `/regex/`, and "Problems only", warnings and worse read as roll apps reads a line's
  level, `lib/preview-logs.ts`; "stderr" while it follows, the lines the service wrote there; errors
  in red; all in the browser on the masked lines), Shell
  (a terminal on a `roll.toml` service's shell: "A shell in a preview"; it shares roll apps'
  terminal, `components/terminal-screen.tsx`; under it, a path in the service downloaded as a tar,
  and the `roll preview cp` and `forward` lines), Requests and Errors (its services' errors grouped, newest first, each with how many times, when
  last seen, the service and its title, opening to its newest sample; the last hour, 6 or 24),
  plus a "Previews" overlay on the canvas that draws each
  preview's branches next to their parents.
- **The verdict** (`lib/preview-verdict.ts`, the strip a preview's sheet leads with): what changed
  against main and what waits on someone, most serious first, each jumping to its section
  (failed browser checks, removed API operations and a refused visual review among them). The pull request's comment
  leads with the same items in one line (`github/verdict.rs`; one fixture checks both). When
  the change has roll's reviewer on, its read of the preview leads (Percy's Visual Review Agent):
  "roll's reviewer: the diff explains 9 of 12 changed pages; 3 it doesn't". roll's reviewer gets,
  beside the diff, the facts the change's preview reported at the head it reviews
  (`Change.preview`: each changed page with how much changed and whether someone accepted it or
  it moves by itself, the first page's words against main, the API's breaking changes and the
  migration risks; text only, never pictures). Every string came from the preview's own code, so
  it's bounded (40 pages, 20 lines of each kind, 200 bytes a string), escaped JSON in one tagged
  block of the user message, and never in the cached system prompt. It answers which changed
  pages the diff explains and which it doesn't, one sentence each; pages it wasn't shown or didn't
  judge are listed as not judged, and a page it names that wasn't shown is dropped. The read is
  the review's `ai.preview` and the first line of its body under the header. It's advice: it never
  accepts, refuses or resolves anything, and the visual review still needs a person. The strip
  shows it only while the visual review is `changed` and only for the preview's own head. When
  the pictures come after roll reviewed that head (the usual case), a small job reads them onto
  that review from the diff's file list and hunk headers, on the cheaper model and priced on its
  own tokens, never a second review (docs/code/reviews.md, "Preview results").
- **CLI**: `roll preview ls|show|open|create|rm|sleep|wake|refresh|reset|keep|start-push|accept|screenshot|share|env|connect|mail|notes|points|logs [-f]|activity|requests|visitors|settings|usage|bypass|wait|up|down|masks|errors|metrics|traces|hooks|shell|cp|forward|fetch|try|swap`.
  - `roll preview up [--project P] [--repo owner/name] [--name N] [--no-wait] [--timeout S] [--force]`
    previews a checkout's working tree as it is, as `netlify deploy` and `vercel deploy` do from a
    directory: uncommitted and untracked files included, what `.gitignore` leaves out left out.
    - **The commit.** It's made on the side: in an index of its own (`GIT_INDEX_FILE` in a
      temporary directory) that starts as a copy of the user's (as `git stash` does, so only
      what changed is hashed again; HEAD's tree without one), then `git add -A`, `git
      write-tree` and `git commit-tree -p HEAD` (no parent without a HEAD) with the message `roll
      preview up`. The user's index, HEAD, refs and files never move.
    - **Untracked files are pushed.** Every file `.gitignore` doesn't leave out goes up, and
      anyone who can read the repo can read the branch. `up` lists the untracked files it adds
      and their total size, and refuses one over 50 MB, or one named like a secret (`.env` and
      its local variants but an example or template one, private keys and keystores, `.npmrc`,
      `.netrc`, `*.tfvars`: `named_like_a_secret`), unless `--force`. Submodules go as they're
      committed (their pointers): a submodule's own uncommitted work isn't in it.
    - **The push.** To `refs/heads/preview/<handle>/<name>` at the repo's clone URL. `<handle>`
      is the caller's (`GET /v1/access`: the signed-in person, or a person's own token), else
      `_operator` (no handle can be that: handles are `a-z0-9-`). `<name>` is `--name` or the
      checked-out branch (`local` when detached), made one ref segment (`feat/login` is
      `feat-login`). The CLI's own credential goes as the Basic password, in the push's
      environment (`GIT_CONFIG_*`: never argv, the user's config or a remote), as
      `http.<clone URL>.extraHeader`, so git sends it to that URL only. A git config that would
      rewrite the clone URL (`url.<base>.insteadOf` or `pushInsteadOf`, anywhere git reads it) is
      refused rather than pushed past. No hook runs (`core.hooksPath=/dev/null`: a hook would see
      the credential in its environment), so git-lfs's pre-push doesn't either: LFS files go as
      their pointers, and their objects aren't uploaded. Credential helpers and askpass programs
      aren't asked, redirects aren't followed, and no submodule or tag goes along. The push is
      forced and names that one ref: a run again moves the branch (roll code takes a
      non-fast-forward push to any branch but the default one).
    - **The repo** is `--repo`, else the one a remote of the checkout points at: a remote whose
      URL is that repo's `clone_url`. **The project** is `--project`, else the one project whose
      canvas has the repo.
    - **Then** it makes the branch's preview, or reuses the one it has (`create --branch`'s),
      waits until it's ready (unless `--no-wait`) and prints its URL, as `wait` does.
    - **The branch's change.** A pushed branch is a roll code change, as any is, and its checks
      run, on the uncommitted work. It gets no preview of its own: a `preview/…` branch with a
      preview of its own (`up`'s) has the one, so the rules make none for a change of it, and one
      they made just before (roll code nudges the engine on the push, before `up` asks for the
      branch's preview) is deleted. Both have to hold: a team's own `preview/new-nav` keeps its
      change's preview, and a preview made by hand of a pull request's branch never takes that pull
      request's preview, or its reports, away.
  - `roll preview down [--name N] [--repo owner/name]` deletes that preview and the
    `preview/<handle>/<name>` branch: a delete push, as `up`'s, always sent (a branch already
    gone is gone).
  - `roll preview notes <id> --post <text> [--page /path]` leaves a note on the preview's page
    and `--reply <note> <text>` answers one, as the caller (`-` for the text reads it from
    stdin; 1 to 4,000 characters), in the shapes roll's window posts: `POST /v1/previews/{id}/notes`
    on a preview of no change, and a `comment` review on the change
    (`POST /v1/code/changes/{id}/reviews`) on a change's, so it reaches the pull request as the
    window's does. It prints the new id (`--json`: `{id}`), and the list shows it with its
    replies (`roll-cli/tests/preview.rs::notes_posted_and_answered_from_the_cli`).
  For CI outside GitHub, `roll preview wait --change chg_…` (or `create … --wait`) blocks until
  the preview is ready and prints its URL (`--service` for another), exiting 1 if it fails, is
  deleted or isn't ready within `--timeout` (600 s): the next step tests that URL with the
  bypass secret.
- **Terraform** (`sdk/terraform-provider-roll`, its README): the rules as code, so masks, access
  and egress change through review. `roll_preview_settings` (one a project) has the stable rules
  as attributes and the rest as `settings = jsonencode({...})`; an attribute left out keeps
  roll's. `env`, `env_for`, `github_login` and `replay_login` are sensitive: the state keeps what
  was written, never the `***` roll answers for a sealed value, and a change made elsewhere shows
  where roll's masked answer can tell. `roll_preview_bypass` holds the CI secret from the one
  answer that has it (a new `rotation` replaces it; destroy revokes it), and
  `roll_preview_deploy_hook` a hook's URL. `TestPreviewsAsCode` drives them against a fake.

Every one of them plays the mark states: `deploying` while creating or updating, `success` when
ready, `error` on failure, and `sleep` for a sleeping preview.

## Next

Ranked by what a person notices first. Done so far:

- the crate;
- rolld's adapters for every product (Postgres resets in place and goes cold after an idle
  hour), the secrets, roll apps and search adapters;
- seeds;
- link access, and team access (people signed in to roll, `visit.rs`);
- roll code and GitHub reporting;
- `roll preview`;
- the dashboard's Previews tab and canvas overlay;
- the end-to-end run and its cost;
- an adversarial review and its fixes;
- the private page's way in through roll;
- per-repo build caches;
- a running parent's Postgres copied by reflinks;
- roll apps end to end;
- previews spread across a cluster's nodes, a lease each (tested);
- roll apps' `pv-…` environments private, their 401 page linked through roll;
- search mapping changes with the Postgres schema changes;
- NoSQL column masks per preview that hold against the preview's own queries (filters and
  indexes compare masked values; masked keys and conditions refused), a mask on a key column
  (a table's, or a view's of it) refused where it's set, naming the column, and search field masks (`search:<cluster>`, rewritten in the
  branch only, then every segment that still held a masked value expunged as the branch's own,
  since a term dictionary (`_terms_enum`, suggesters) keeps deleted documents' terms: the
  branch's term dictionary is checked empty of them live);
- copy-on-write stream branches (shared chunks, refcounted deletes) and Postgres `schema` mode;
- a monthly budget per project, `roll preview open`, and following logs in the dashboard;
- a second adversarial review and its fixes (and a stream branch's cut that waits for aborting
  transactions' index rows);
- search branches' cost from roll search's `own_bytes`;
- integration with roll secrets and roll MCP (`wip/previews-on-secrets-mcp`): a preview's
  branches resolve to the `preview` environment in rolld's access resolvers, so a "Previews
  only" token reads and changes the branches and gets 403 on their parents and on the rules
  (measured against a live rolld with the operator token on);
- a project bypass secret for CI (`x-roll-preview-bypass`), so end-to-end tests triggered by the
  GitHub deployment can open private previews.
- a `release` step at each new head (migrations) and the schema changes it left, on the
  preview, the pull request comment, the dashboard and the CLI (measured against real Postgres).
- live logs pushed (server-sent events) to the dashboard's sheet and `roll preview logs -f`.
- the bypass on roll apps' gate too (`bypass_sha256`, feature/roll-apps 31ddb210d).
- a budget alert to the project's repos (its own `budget` event: webhooks, the event stream,
  automations) at 80% and 100% of `max_usd_month`, once a month per budget;
- Postgres column masking per preview (measured: the branch reads `user-…@example.invalid`, the
  parent the real address);
- keeping a preview past its TTL (`POST …/keep`, the sheet, `roll preview keep`), and a warning a
  day before an unused one goes;
- each thread checked live against its latest branch: roll secrets (`wip/previews-on-secrets`:
  the one-call ensure, an untrusted environment expiring in 24 h, a dropped override gone, the
  service seeing development's value), roll apps (`wip/previews-on-apps`: a preview ready only
  once its deploy is live, the branch's Redis seen, nothing left after landing) and roll MCP
  (`wip/previews-on-secrets-mcp`: a "Previews only" token reaches branches, never parents) and
  roll search (`wip/previews-on-search`: the branch reads the parent's documents, its own writes
  stay in it, its bytes are roll search's `own_bytes`, it's gone after landing and the parent
  stays);
- unresolved secrets named in the preview's activity;
- `roll preview wait` for CI outside GitHub (and `create --wait`);
- screenshots of the first service at each head (taken in the service container's network), on
  the sheet, at `GET …/screenshot`, and in a public preview's pull request comment through a
  signed, expiring link;
- a Postgres role of its own per preview branch (no superuser, no file or WAL reads, unknown on
  the parent), so masking holds against the preview's own code too;
- earlier pushes reachable at URLs of their own (the last 3 per service, on the same data);
- services warmed as soon as a push is deployed (`warm`);
- a health check before "ready" (`roll.toml` `health`), and the start/stop race it found live
  (a sleep removing the container a start was making; a request stopping a fresh start);
- a feedback button on a preview's pages for people who came in through roll, posting on the
  change from roll (Vercel Comments);
- a preview's own variables over the project's (`…/env`, the sheet, `roll preview env`);
- `[skip preview]` and `[preview]` in a change's title and `no-preview`/`preview` labels (GitHub's
  or roll's), a `manual` mode, and path filters (`paths`,
  `ignore_paths`) on what a change touches since its merge base, and pushes that touch only
  ignored paths keep the running services;
- the same branch across a project's repos (another repo runs its own branch of the change's name,
  and a push to it reaches the preview);
- a look at the Previews tab and sheet from screenshots of the real thing (each row says its state
  and shows its screenshot, the sheet's schema changes wrap, masked branches say so, the
  screenshot is a thumbnail that opens full size, and on a phone the project's agents panel
  starts closed instead of covering the page);
- branch roles in pg-control (`app_role`, `app_connection_uri`, kept across in-place resets) with
  its e2e test, which previews use;
- this round checked live in `scripts/preview-cost.sh` (a preview's own variable, a kept build,
  `[skip preview]`);
- each change's page compared with the default branch's preview (Chromatic's baseline);
- accessibility per push (what a screen reader can't name, a missing language or title);
- accessibility by axe-core's WCAG rules (vendored, on stdin; the rule ids and impacts checked,
  its words kept out of comments);
- a preview opened on a phone (its link with access as a QR code, `GET …/qr.png`, on the sheet
  and the change page);
- the first page at more widths (`checks.widths`, each compared and reviewed like a page);
- a preview's data from a laptop (`roll preview connect`, `GET …/connect`, the sheet's copy
  button: each branch's own credentials, never the parent's);
- previews never email real people (a mail catcher in rolld, every service's SMTP roll's, mail
  providers' keys removed, what was caught on the sheet);
- feedback resolved from the page (its Resolve opens roll, where it's resolved for the page);
- the first page's words against main's (`base_change.text`, lines gained and lost);
- broken links on the first page (its own origin's, `HEAD` only, against main's);
- data as of a point in time (`data_at`, where the product keeps history: Postgres, NoSQL, Redis);
- SEO basics on the first page (a description, a viewport, one `h1`, no `noindex` of its own);
- previews on roll apps never email real people either (the deploy's variables get roll's SMTP,
  providers' keys replaced over roll secrets');
- the first page's checks on the project's other pages, against main's same page;
- the sheet's checks under one heading that counts problems and what's new against main;
- the Previews tab tags a preview with the problems its page added against main;
- a look at the sheet from screenshots of a live preview with today's checks (desktop and phone):
  the data branch rows kept their names whole and their notes in word groups;
- caught mail bounded by bytes (10 MiB a preview) as well as count;
- page states, pages and hidden selectors in the repo's own `roll.toml` (`[[preview.states]]`,
  `pages`, `hide`; a roll apps service's `[app.previews.screenshots]`), versioned with the code
  they name, with the project's;
- the other browsers' run alongside Chromium's (a screenshot run 12–14 s instead of about 21 s),
  each run's time in rolld's log and the activity, and a node's screenshot slots from its cores
  (one every 8, 1 to 4; `ROLL_PREVIEWS_SCREENSHOT_SLOTS` to set it), the browsers image built once
  at a time whatever runs side by side, and one screenshot task per preview at a time (two
  refused each other's container name under load: main's baseline then never got one, and
  changes weren't compared with it; fixed 2026-11-16);
- dynamic credentials (roll secrets' leases) issued to each start of a service and each job,
  renewed while it runs, revoked when it stops (a sleeping preview holds none);
- with roll apps' #26 on main: Promote (a trusted change's preview's build deployed to
  production as is, through roll apps' own promote with `expect`, as the person), screenshots of a
  roll apps service in its instance's network (`Apps::reachable`), and the feedback button on its
  environment. On a fleet the instance runs on its service's holder (lease `apps:service:<id>`),
  so the preview's node sends the run there as a signed hop to `/internal/previews/apps-shot` (`require_signed`: rolld's gate lets `/internal` through without a token, so an unsigned request is refused there; only a `pv-` environment; two runs at once per node).
  This is the way roll search sends a cluster's REST requests to its owner. The holder takes it
  in its own Docker and answers the `Shot` as JSON (its PNGs base64). Fargate still has no
  container to join, and that's left to the cloud thread;
- alarms on previews' failures in the cloud stack (`preview-converge-failures`,
  `preview-screenshot-failures`: most of a quarter-hour's runs failing, never rolling a deploy back);
- idle services frozen before they stop, so a visit in the next half hour is back in tens of
  milliseconds instead of a 3–4 s cold start;
- a picture of each note's element, cropped by the next screenshot run and shown with the note;
- the sheet leads with what changed (a verdict strip: failed services, breaking API changes,
  migration risks, new problems, pages to review, slower endpoints, pages that move by
  themselves; most serious first, each jumping to its section; `lib/preview-verdict.ts`);
- the page's open notes in the pull request's comment, with a signed picture of each one's
  element for a public preview;
- egress rules: `egress: "roll"` runs a preview's services on a Docker network of their own with
  no route out (roll's products and roll's proxy still reach them);
- allowed outside hosts (`egress_hosts`) through a per-preview egress proxy, what it refused said
  in the activity;
- a note's picture beside it on the change page in roll too (its review in the timeline);
- only the pages a push can change are taken again (Chromatic's TurboSnap): another service that
  runs what it ran at the push before (its revision, what it's deployed with, the same data)
  keeps its pages, checks and all, without a browser run;
- search masks on an index whose name has dots (`logs.2024`): split off at the longest index name
  the cluster has, for masking and for the check when set;
- a tenth review (states, browsers, search masks) and its fixes: a dialog a state's step opens
  dismissed (it held the whole screenshot), Enter submitting a form, an earlier push's browser
  page dropped when the browsers run fails, the image build bounded in time and built from the
  configured image without install scripts, WebKit at a phone at twice the density, room for 10
  pages a run and time for each state's steps, states re-checked before a run, the search mask
  check through aliases and with the right string types, the secrets retry on the exact error;
- the first page in Firefox and WebKit (`checks.browsers`), each compared with main's in that
  browser, through a screenshot image with `playwright-core` built once per node;
- page states reached by a few steps (Chromatic's interaction tests): `checks.states`, each
  taken after its steps, compared with main's and reviewed like a page, a step that finds nothing
  said;
- search masks checked when set against the parent's mapping: `redact` or `email` on a field that
  isn't text (a vector from semantic search, a number, a date) is refused with what it is, where it
  used to fail the masking and the preview; checked live on a number field;
- a ninth review (of the work since the eighth) and its fixes: migration risks read from every
  line, not the 200 shown, `NOT NULL` read before a default, view columns apart; each API line
  bounded in the session so a huge document can't blank the page's report; a change whose API
  document can't be read said so; allowed values sorted and compared whole; a failed job's output
  in a fence it can't close; on the stack, Promote only for a trusted change's preview and only
  for the build the sheet shows;
- endpoint times against main (`checks.endpoints`: the median of 10 GETs on the preview's data,
  a clearly slower one said so in the comment, the sheet and the change page);
- pages that move by themselves told apart (Argos's and Chromatic's flake detection): each
  page captured twice a second apart in its session, and one whose captures differ said to
  "move by itself" in its visual review, the comment and the sheet (its change still reviewed);
- breaking changes inside the operations a change keeps (oasdiff's rules): a parameter or field
  that becomes required, a type that changes, a request value no longer taken, a response field
  that goes;
- the API against main (Optic's and Bump's API diff): `checks.openapi`'s operations compared with
  main's, a removed one named as breaking, unfolded in the pull request comment;
- migration risks named over the schema changes (a dropped table or column, a type change, a
  column made NOT NULL), on the sheet and unfolded in the pull request comment;
- replies on a page's notes (Vercel Comments' threads): comment reviews naming the note, listed
  under it on the page, in the sheet (with a reply box) and by `roll preview notes`;
- a teardown's failure told to the change: the `preview` event's `teardown`, the change's
  `preview_teardown`, and the pull request comment's "deleted. Its teardown failed.";
- the page's checks (speed, Core Web Vitals, accessibility, SEO, links, words) in a world of
  their own, an isolated world with the page's DOM but none of its JavaScript: a page that
  replaced `JSON.stringify` and locked a fake `window.axe` reported a 1 ms load, its own words
  and no problems before, and its real load, text and missing `alt` after;
- an eighth review (of this branch, #28) and its fixes: search masks through arrays of objects,
  literal dotted keys and unindexed fields, failing on a version conflict; `connect` only for a
  branch masked with today's rules; a screenshot run's output bounded (a page's code could have
  made rolld read gigabytes); the mail catcher's slots time-boxed (15 s to sign in, 5 minutes a
  connection, 8 per address); no control characters in a caught mail's addresses or in what
  `roll preview mail` prints; an author's own token can't accept their visual change; an ANN
  search can't be ordered by a masked vector; the diff link's pictures kept, not redrawn per
  fetch;
- a `teardown` job when a preview goes (Heroku's `pr-predestroy`): once, before its services
  and branches, only at a head it ran (a fork's unapproved push never), checked live (it saw
  the branch's URL, its failure didn't keep the preview);
- the sheet's caught mail and open notes from a terminal (`roll preview mail`, `--read`;
  `roll preview notes`, `--resolve`), checked live;
- the stacked `feature/roll-previews-on-apps` refreshed against roll apps' `-next`: it found
  apps' forwarded route turning every unrouted path's 404 into a 401 (previews read secrets'
  404 as "off", so every converge failed), fixed on `feature/roll-apps-next` (9911f6e9d, with a
  test);
- a light previews list (each page's checks only in a preview's own view, which the sheet reads);
- a phone-width screenshot with its own visual change;
- every change compared with the default branch, whose preview roll keeps itself (`checks.baseline`);
- the comment's page checks folded under one line of counts;
- screenshots of the project's other pages (`checks.pages`), each compared like the first, other
  services' included (`admin:/users`);
- a visual review per push (`visual_review`: the `roll/visual` status, Accept in roll, and
  `required` keeping the change from landing in roll);
- what each data branch hands the preview's code (`resources[].data`: `none`, `masked` or `real`),
  said on the sheet and the change page ("production data, unmasked") and, with the way out,
  in the settings (masks, Schema only, a seed, Skip);
- a visual review per page (Chromatic's per-snapshot review): each changed page accepted on its
  own, the change once all are, and a push asking again only about the pages it changed (live:
  "changed, 1 of 2", then accepted);
- comparisons with main at the change's merge base (the baseline's last 10 heads kept);
- stable screenshots: animations stopped and `checks.hide` selectors blanked before each capture;
- where a page changed, as a diff image (`?diff=base|previous`, the sheet's Diff);
- a speed budget per project (`checks.budget`, the `roll/speed` status);
- Core Web Vitals per push (LCP and CLS from the screenshot's load, LCP against main's, both in
  the budget);
- a visual threshold per project (`checks.visual_threshold`): a page that moved less isn't
  reviewed again;
- previews kept out of search engines (`X-Robots-Tag: noindex` on every response through a
  preview's host);
- how long the release (migrations) took on the preview's data, per push, against the push
  before;
- screenshot comparisons off the async runtime, and a test for reading a run's pages;
- the previews waiting for a visual review first in the list, tagged "to review";
- `roll preview screenshot` (any screenshot or diff to a file);
- on roll apps: one deployment per change of what's deployed (an in-flight poll redeployed each
  time: 26 deploys of a preview's environment to 3, ready 63 s to 19 s), and the feedback
  button and screenshots on the stacked `feature/roll-previews-on-apps`;
- the settings' screenshot rules in a section of their own ("Screenshots and checks");
- a second service in the live check (`wiki:/` taken in its own run and compared);
- the diff against main in a public preview's comment (a signed link of its own), and the
  visual review's state in the comment, with the way to review it;
- Accept on GitHub: `roll/visual` a check run with a button, for writers who aren't the author;
- an acceptance of what was seen only (the head looked at; an older push's button ignored);
- from a look at a live preview: an Accept button on the change page's "Before it can land"
  visual blocker (the list's "to review" and baseline tags read as meant);
- a preview's view reads its screenshot row once and never its images (50 previews' views: 300 ms
  to 25 ms on SQLite; about half the queries, which is what counts on the fleet's Postgres);
- metrics: converges, screenshots and their failures as EMF lines (`PreviewConvergeFailures`,
  `PreviewScreenshotFailures`; docs/cloud/README.md);
- visual reviews in automations (the `preview` trigger's field, a built-in template);
- the preview on the change's Linear issue (`issues`, the Linear template);
- an acceptance carried over a push that changes nothing visible;
- speed against main ("300 ms slower than main") accessibility problems and errors new against it;
- a look at the sheet and the change page from screenshots of a live preview (the screenshot's
  modes spaced apart, roll's baseline tagged in the list);
- a screenshot cut short by a redeploy or a sleep tried again once, and turning a project
  public or private restarting nothing on roll's runtime;
- what went wrong while the page loaded (exceptions, console errors, failed requests);
- expiring share links for people outside the team (revocable, shown once);
- page speed per push (timed with the screenshot, compared with the push before);
- the page's feedback listed by its button (who, what, its element outlined; roll apps' proxy
  can ask `Engine::notes_for` by environment name);
- a visual change per push (the screenshot against the one before, Before/After on the sheet,
  the share of pixels changed in the pull request comment);
- per-branch project variables (`env_for`);
- roll apps live in `scripts/preview-apps.sh` (2026-11-13, load 46: a change's `pv-` environment
  built at its commit and live in 39 s, its first request 47 ms, the branch's Redis seen, a
  preview's own variable set and then unset there, nothing left after landing); it found that a
  request during a converge could be lost (fixed in #27);
- removed variables unset from roll apps' `pv-` environments (the names roll set kept in
  `ROLL_PREVIEW_SET` there; a person's own never touched);
- main merged in (roll MCP and accounts), and the previews API scoped to a signed-in person's own
  projects;
- a seventh review and its fixes (health checks never hold a converge slot; a start notices a
  stop while it boots, and a stop keeps a start asked for after it; the feedback tag streams in,
  only on page loads, with the path but never the query; warming skips slept previews and other
  nodes' previews; `preview`/`no-preview` survive a long label list);
- a sixth review and its fixes (only `ignore_paths` keeps a build, never past `roll.toml`; hand-made
  previews outlive the rules; warnings for a keep running out; atomic preview variables; a
  pending `roll/preview` settled when a preview goes before it was ready);
- a fifth adversarial review and its fixes (the superuser never runs what a preview's code
  planted: pinned `search_path`, the schema diff as the branch's role, no in-place rewrite after
  preview code ran, triggers restored exactly; screenshots off the reconciler's pass; links bound
  to one screenshot of a live public preview);
- a fourth adversarial review and its fixes (masks
  without triggers and with a salt, masked branches reset by branching again, changed rules
  masking open previews again, deploys checked again instead of awaited, a failed deploy retried
  as a new one, trust in the deploy fingerprint, `wait` that can't pass on an older push);
- a third adversarial review and its fixes (no bypass for forks, rotation restarts nothing the
  runtime runs, printable schema lines, budget alerts that can't be lost or silenced, followed
  logs that say when lines were missed and stop with a hidden tab);
- masked by default with no rules (2026-12-20): a Postgres, NoSQL or search parent branched with
  its rows has what looks like people's data masked whether or not the project wrote a rule
  (before, only once it had one), for previews and roll apps' lasting environments
  (`masked_branch`) alike; `keep` is the one way to real data, and previews made before are
  branched again, masked;
- roll's headers stop at the proxy (2026-12-20, the fifth gap review's first item): no cluster
  hop's signature or other `x-roll-*` header reaches a preview's service, none of its answer's
  reaches roll, and `/_roll/oauth/start` starts a sign-in only from the preview's own page ("Safety").

Ranked again after an eleventh product review (2026-11-26, night), against Tonic and Neosync's
masking, pgroll and Reshape's expand/contract, PlanetScale's safe migrations, Vercel's bypass,
Argos and Percy's SDKs, Marker.io, Signadot. Its fixes landed with it: a rehearsal swaps the
variables roll makes from a branch's URL too (it could run on the preview's own branch), the
change becoming queued wakes its settled preview, a rehearsal shows only at its head, and schema
overlaps stay within a repo.

Ranked again on 2026-11-27, late evening, after a fourteenth product review (against Vercel and
Netlify's toolbar, comments and protection, Render, Railway and Heroku review apps, Neon and
PlanetScale, Signadot and Speedscale, Chromatic, Percy and Argos, Jam and Marker.io). Its first
fix landed with it: `@roll/previews`' snapshots on `pull_request` workflows carry the pull
request's head, not GitHub's merge commit (#1252).

Landed from it: team access on a project's own preview domain (#1258, roll apps' side #1277), a
live Previews list following the event feed (#1269), what a note's reviewer saw from their own
browser (#1264), writes replayed on fresh copies of both previews' data, GETs too (#1273), a
member's preview of a project with a search cluster checked (#1254), a leaked CI bypass secret
revoked (#1287), a snapshot's head checked on roll apps (#1276), a note resolved when its fix
lands (#1279), the page's own review in the toolbar (#1302), roll's reviewer reading the
preview's results (#1330), restore points for search branches (#1327, on roll search's #1149),
and an earlier push started again from the sheet, the CLI and MCP (#1312).

Ranked again on 2026-11-29, after a fifteenth product review. Its four security fixes landed
with it: a leaked bypass secret's revoke converges the project's previews again, so roll apps'
copy of its hash goes too (#1287's); a replay sends only the change's own kept writes, never what
main's preview's visitors typed (#1273's); a fork's preview takes no picture of a reviewer's own
screen (#1264's); and the event feed's wait ends only on an event the caller sees (#1269's).
Its cheaper fixed-notes pass followed: a note's work item is read when roll code says it
finished, and all of them in one batched sweep every three minutes, where every 15 s pass made
about five queries for each unresolved note (#1393, #1279's).

Landed from it: replays that sign in (#1397), a note carrying its reviewer's own server-side
requests (#1404), two-way note sync with Linear and Jira (#1408), `replay_login`'s body sealed and
masked (#1422), and the toolbar's Review outlining a problem's element on the page (#1432).

Ranked again on 2026-11-29, evening, after a sixteenth product review (against Vercel's previews
and comments, Netlify's Drawer, Render and Railway's PR environments, Neon and PlanetScale,
Tonic and Neosync, Chromatic and Argos, Jam and Marker.io, Qovery, Bunnyshell and Uffizzi). It
found no authorization hole; its one credential finding is first.

Landed from it: a typed value in `checks.login`'s steps sealed and answered `***`, the bypass
secret and deploy hooks following their maker, and one replay per preview whatever its head
(#1447); the pull request comment leading with what needs a person (#1446); session replay on
a note (#1438); a private preview's services reaching each other, with its security review's
fixes (#1451); masks that read like real data, `jsonb` paths too (#1477); open notes across a
project's previews (#1450); a note kept on the preview's host until roll has it (#1474); a roll
code event waking only its repo's previews (#1472); the store's SQL running on Postgres, as a
fleet's store does, where 14 of its tests had failed (#1487); and code-preview's previews and
checks given their branch's own role, never the project's superuser (#1488, found by roll MCP).

Ranked again on 2026-11-30, afternoon, from a seventeenth review done in this thread (three
delegated reviews stopped on the API's rate limit), against Vercel's toolbar and comments,
Netlify's previews, Railway and Render, and the gaps the landings above left written down.

Landed from it: a preview's words reaching a terminal without their escapes (#1500); another
preview's page turned away from this one's scripts and styles (#1502: a foreign `Referer`, or none
for a script-like destination; the Public Suffix List stays the operator's call); a preview's TTL
as its due time and the workspace's changes as nudges, with an idle pass reading only what's due
or runs on the node (#1516; a mirrored branch that moved with no change on it still waits for the
sweep); and, found by roll secrets' 53rd review, masking that fires no event trigger as the
superuser (#1521).

Landed from it: masking a `jsonb` path under a unique expression index in two passes (#1534).

Ranked again on 2026-12-01, after an eighteenth product review (against Vercel, Netlify, Render and
Railway, Neon, Tonic and Neosync, Chromatic, Jam, Signadot). Its first two are security bugs of the
class #1521 began: roll's superuser SQL running the owner's code.

Landed from it: a data branch browsed as its own role, signed in through pg-control's `/query`
`app_role`, never a superuser's session switched to it (#1553); masking that runs none of the
owner's code: rules and every partition's and child's triggers off, a table whose CHECK, index,
default, domain or cast calls a function no superuser owns refused, and a rewrite that reached
fewer rows than the table holds failed (#1562); one end-to-end test that plants for both
(`data.rs::masks_on_real_postgres_run_nothing_a_branch_planted`); the trace intake bounded, four
bodies parsed at once on a node (#1546) by roll apps' parser that builds no tree (#1557); and a
private preview's services reaching each other on roll apps too (#1540, on roll apps' #1547).

Landed from it as well: notes, drafts, replays and the toolbar on every private preview, a branch's,
main's and a Git URL service's too, kept by the preview where there's no change (#1568); and
previews' settings as code, `roll_preview_settings`, `roll_preview_bypass` and
`roll_preview_deploy_hook` in the Terraform provider (#1583: sealed rules sensitive, kept in the
state as written, never roll's `***`).

Ranked again on 2026-12-01, evening, after a nineteenth product review. Five of its twelve are
security bugs, two of them siblings of #1562 reproduced on Postgres 17 and 18.

Landed from it: masking that refuses views, owner functions in partition keys and cascading
foreign keys, and runs as the superuser it is (`SET ROLE NONE`, `row_security = off`, pg-control's
`NO_TRIGGERS` guard from roll MCP's #1605) (#1609); write and admin answers redacting credentials as
reads do, the hand-off and URL grants taken on a top-level navigation only, `__Host-` cookies, and
page uploads counted per visit (#1616, roll apps' gate the same in #1608); a note on any preview
reaching someone through a `note` event and mail (#1612); subsetting (#1623); a branch that moved
with no change waking its preview at the next pass (#1600); and `@mentions` on notes, with a reply
mailing its whole thread (#1719). From the twenty-first review (gap 8): a subset's size before it
runs, from the parent's statistics, in the settings, `roll preview subset --estimate` and roll MCP
("A subset's size before it runs").

Landed from it: CI into a private preview by its own OIDC token, `bypass_issuers` verified by
`roll-oidc` with the shared-issuer rule, never on a fork's preview (#1652; roll apps' `pv-` gate
takes `access.bypass_issuers` too, since roll apps' #1704, its default rule pinned to GitHub's ids
as exact claims since #1710); and
`roll preview notes --post` and `--reply` (#1665); open notes holding a change (#1694: `notes:
check | required`, shaped like `visual_review`); a masked key's rule carried to the columns whose
foreign keys reference it, so every key holds on a masked branch (#1678); and each preview's own
network on a /26 of `10.253.0.0/16` through `roll_net::subnets`, shared with Postgres' and apps'
ranges, instead of one of Docker's shared pools (#1676); and a subset that copies on the hosted fleet,
as two short-lived roles of its own (one that only reads the parent, one that only writes the
branch) pinned at connect, roll's superuser SQL in process, at most 10 million rows, a rule's
error naming its table and code only, keys followed by their own equality, materialized views
refreshed once masked (#1691: the twentieth review's first and its four smaller ones).

Landed from the twenty-first review: a project's `required` previews rules holding a change
whose preview went (`[skip preview]`, the `no-preview` label, its TTL), from what its last
preview said at its head, an admin's bypass the only way past (#1737); a subset's limits on the
parent (60 s a statement, 15 minutes in all, its roles' sessions ended however it ends) and a
carried mask refusing a key whose equality isn't byte equality (#1729); CI's default subject
pinned to the repository's and owner's ids, only through a connected mirror, and sent to roll
apps' gate as exact claims (#1710); @mentions on notes, replies mailing the whole thread
(#1719); CI's OIDC way in set up without hand work, the settings' switch for GitHub Actions in the
project's repos (other issuers' rows, the workflow to copy) and `@roll/previews`'
`bypass(page, baseURL, { oidc: true })` asking for the job's token and asking again before it
expires (#1743); and the visitor's waiting and failure pages saying what's happening ("What a
visitor sees": deleted told apart from waiting for approval, the waking page's services and usual
time, what didn't start, linked to the sheet for a signed-in member) (#1755); and the hosted
fleet's path tested for real, a subset with a foreign key and a mask through a real
`pg_control::Control` with `tenant_superuser` off (`Su::Internal`, the proxy refusing the
superuser: `data.rs::subset_and_masks_on_real_pg_control_take_the_fleets_path`) (#1762); the
masks' salt kept out of a server's log and `pg_stat_activity` whatever its admin set, the
rewrite run after pg-control's `QUIET` as a batch of its own on the same session
(`query_internal_after`), checked on a compute set to `log_statement = all` (#1779); and
relations the database doesn't declare (`relations`: an ORM's keys, followed by subsets and
carried by masks as foreign keys, gap 9 of the twenty-first review) (#1773).

Ranked again on 2026-12-02, evening, after a twentieth review (ten findings; read on `main` and
#1652). Of them:
- a subset that can't copy on roll's hosted fleet (with `tenant_superuser` off its connection string
  has no login and the proxy refuses the superuser's), and its sessions not pinned
  (`catalog_only`, no event triggers): item 1, with the subset's four smaller ones (every chosen
  row id held in memory, a rule's error echoing a parent value, a `citext` key compared as text,
  materialized views refreshed before masking, a stale role the owner granted to stopping every
  later subset);
- a page's uploads counted per visit id the page's own cookie names, so a new id each time got a
  new hour's worth: capped per preview as well, 200 an hour (#1662; roll apps' `pv-` gate counts
  as #1616 did);
- refuted: a member's note authored `token:session` (previews drops a session's grant before its
  handlers, `api.rs::scoped`);
- decided, no change: a viewer reads a note's replay and crop, as they read its logs and
  screenshot (docs/members.md: viewer reads); opening a team-access preview is `reveal` because
  it's what a share link gives, the running app;
- item 5: CI's default subject for GitHub is the mirror's `owner/name`, which a rename frees.

Ranked again on 2026-12-03, morning, after a twenty-first review: everything since the
twentieth, with #1704, #1710 and #1668, and the product against Vercel, Netlify, Neon, Render,
Railway, PlanetScale, Supabase, Tonic and Neosync. No high-severity bug. Its findings that are
roll apps' or pg-control's to fix are told to them (a preview's deploys skipping `release_after`,
apps' `leader_of` waiting on pushes only; the masks' salt, landed above).

Landed from it as well: a subset's size before it runs, from the parent's statistics alone
(`POST …/subset-estimate`, the settings' "Estimate its size", `roll preview subset --estimate`,
roll MCP's `previews_subset_estimate`) (#1765).

Ranked again on 2026-12-04, early morning, after a twenty-second review: everything since the
twenty-first, with #1773. Three of its four bugs are in #1737's holds; one is in #1719's
mentions. Its finding that is the dashboard's (session replays under its enforced CSP) is taken
here at the dashboard thread's choice: replays carry their styles inline.

Landed from it: required rules held per project on the repo row, from a change's first head,
a visual acceptance counted at its head only, and let go when previews are off or the project
goes (#1809); mentions only of the project's members, a person's own previews mail setting and a
signed one-click unsubscribe (#1798); session replays carrying their styles and fonts inline
(#1797) and making no `<base>` (#1812), so they play under the dashboard's enforced CSP (#1810).

Ranked again on 2026-12-04, midday, after a twenty-third review: everything since the
twenty-second, and the product against the same competitors. It found no way past the replay CSS
cleaner, the unsubscribe link or a relation's equality; it found two landing-rule escapes and a
hold that never ended. Landed from it: a required `browser` rule held until the head's checks are
read, a renamed repo keeping its projects' rules, and a change the project's own filters leave out
(`ignore_paths`, `paths`, `skip_authors`) no longer held while an author's own skip still is
(#1830; a twenty-fourth review found `skip_authors` matching an author the change names itself,
which any writer sets, and a renamed repo's old name free to take, which moved its rules to the
new repo: since then only a login GitHub checked releases the rules, and the old name can't be
taken while they stand); replays keeping the styles an app adds after the snapshot (`insertRule`, adopted sheets)
and an unsubscribe link refused once its person changes the setting again, one-click over HTTPS
only (#1831); and roll search called in process, which needed nothing of roll search's #1656 after
all (#1825, replacing #1668). Then replays recording web components' open shadow roots (their
DOM, styles and adopted sheets, masked as the page) and a rule's declarations changed in place
through `setProperty` or `cssText` (#1844), the replay CSS cleaner's output read back by
`cssparser` (Firefox's tokenizer) over tricky and generated CSS (#1849), and the twenty-fourth
review's fixes (#1863). Then a canvas that follows a repo's rename: an event under the new name
reaches the project at once, and roll code's own preview call makes the project's preview, not
roll code's (#1870; roll secrets' repo bindings still go by name, which is roll secrets' to
follow).

Ranked again on 2026-12-05, after a twenty-fifth review: everything since the twenty-fourth
(#1844 on), and the product against the same competitors (Vercel, Netlify, Render, Railway; Neon;
Signadot, Bunnyshell, Release; Chromatic; LogRocket, PostHog and Meticulous for replays). It found
no way past a landing rule. It found an element inside a `<style>` that skipped the replay CSS
cleaner and the copy cap of shared sheets (the copy took the element's text as a stylesheet), a
rename that only changes case not followed, and a lookup that read every project's canvas; all
three were fixed before they landed (#1865, #1870). Landed since: a sheet many shadow roots adopt
sent once and slots walked once (#1865); a search restore point keeping its branch's credentials
(it lost them, and the preview failed until reset) and a project's members whose role opens its
previews counting as the team for a note's mentions and mail though they can't push (#1878, both
found by the dashboard thread driving `scripts/preview-cost.sh`); and a private preview's replay
showing its pictures, served by roll to whoever reads the note (#1887). Then replays of
same-origin frames (a nested document, rebuilt in a frame where nothing runs) and of canvases (a
small picture when one changes, within a recording's budget) (#1929), and replays on roll apps'
`pv-…` previews: apps' proxy puts the recorder in a team visitor's toolbar and hands the upload to
previews through its feedback port, which also closed a way onto that toolbar by a cookie's name
alone (#1939, written by previews, reviewed and landed by roll apps). Then sessions kept without
a note: a team visitor's last minute around an error, a failed request or a rage click (and a small
sample), off by default, capped per preview and project and gone after a few days (#1963); and
recorded flows as regression tests: a session's or note's steps, derived by roll, replayed in the
screenshot run against each head and reviewed as `states` are (#2005).

Ranked again on 2026-12-06, after a twenty-sixth review of #1929, #1939, #1963 and #2005, and the
product against the same competitors. It found no way past a landing rule and nothing kept from
anyone but the team. It found flow checkpoints compared with a baseline from another version of
the flow (or none, for a change that branched before it), canvases recorded unless masked (now
kept in sessions too), a flow edit waking every branch preview and a failed run retried at every
kick, a checkpoint taken after a click left the preview's origin, a password field the recorder
couldn't name not ending a flow, a session upload racing sessions turned off, flows' given values
readable at `read`, and a project's flows running on every repo's previews. roll apps takes one
finding of its own: link visitors on apps' hosts share one upload allowance.

Landed since: the twenty-sixth review's fixes (#2035: a flow's checkpoint compared only with
main's of the same steps, canvases recorded only where the project turns them on, flows run only on
main's baseline and backed off after a failure, a checkpoint's origin checked, an unnamed password
field ending a flow, the sessions switch checked in the keep's write, given values shown only to
flows' editors and sealed, a flow bound to its recording's repo); flows run on throwaway copies of
the preview's data, so their writes never reach what it serves (#2068); a project's sessions in one
list, filtered and searchable, each with its errors and failed or slow requests in a timeline that
seeks the replay (#2079); and a flow's failed step or failed check as its own result, holding the
change through the visual review unless main fails the same way, with each flow replayed once
(#2092).

Ranked again on 2026-12-07, after a twenty-seventh review of #2035, #2068, #2079 and #2092, and
the product against the same competitors. It found no way past the copies' lockdown, the sessions
list's access or the assertions, and no wrong "broken on main". It found four medium bugs and two
low ones, all fixed (#2110): a flows copy left by a crash never found for Redis, NoSQL, buckets or
search (reused dirty, or a bucket's teardown stuck); a project at its flow limits losing
checkpoints that then read as passed; an acceptance carried onto a checkpoint whose flow now
fails; one browser error ending the whole screenshot run; flows' given values not masked, and
given to a fork's preview; and the sessions search unsealing a whole project per request. The
end-to-end run's `/__roll/pass` hop, reported against a dashboard origin, was the script's own
first page load (#2102).

Landed since: a flow whose first failure is timing (an element not there yet while the page's
requests were still loading) tried once more on the same copies, called flaky with its recent
runs, and held only when both tries fail (#2120); and a kept session's console and network
waterfall, sessions filtered by what their person did (`did`, `then`), and a link to a session at
a moment (#2130).

Ranked again on 2026-12-08, after a twenty-eighth review of #2120 and #2130, and the product
against the same competitors. Of its six findings, four were real and are fixed (#2163): console and error lines kept what a visitor had typed; a grant on one preview paged
through the others' sessions (its `next` and counts); a secret was masked after the line's cut, so
a part of one past the cut was kept; and a flow's flaky history mixed main's runs with changes',
while a long session's `did` kept only its first actions. Two were wrong as reported, and each
changed something anyway. A flows run is shut in (its own network, no other service's address),
so a retry can't write twice into another service's data: the docs said it could, and a write a
flow sends to another host now refuses the retry. "Timing" was too broad: only the current page's
requests from the failing step and the two before it count now, so a long poll from the page's
load doesn't make a missing element timing.

Ranked again on 2026-12-09, after a twenty-ninth review of #2178, #2181 and #2210 (flows in
Firefox and WebKit, on every service, 20 flows and 40 checkpoints), and the product against the
same competitors. Landed since the last ranking: the twenty-eighth review's fixes (#2163); every
roll apps deploy saying `untrusted`, and an older roll apps' refusal of a newer field read again
(#2178); a teammate who isn't the project's owner opening a team preview again (#2181); and the
flows in other engines and on other services (#2210). The review found no way past the copies'
lockdown or the sessions' access. It found three medium bugs and five low ones, all fixed in this
round's pull request but one, which waits on roll apps: main never replayed an engine again at a
head where its first run there broke, so its changes' failures that main shares held them as
their own; `untrusted` at the top is refused by today's roll apps, so what the docs promised of a
public fork's environment holds only once roll apps' #2176 lands (said now, and a refused
`untrusted: true` fails the deploy from then); a note's recording kept its page's error lines and
paths without the preview's masks; and, low, another engine's copies that couldn't be made said
nothing, its broken run's container time wasn't charged, what it served wasn't looked through for
secrets, the pull request comment put "in Firefox" inside the flow's name's code span, and the
flows' settings didn't show where each flow runs or refuse a checkpoint past the project's 40
before saving.

Since then: hundreds of flows. A project's flows hold 200 checkpoints, shared out in runs of 40
that go side by side, each engine's beside Chromium's, within a 10-minute stage; a change's push
replays only the runs whose inputs changed (a service of another repo keeps its result); and flows
replay in WebKit at a phone's size, where a step on what only a desktop shows fails, saying so.
Then flows signed in on every service (`checks.logins`, sealed and masked as `checks.login`; a
flow that stops at a sign-in as main's does needs one, and says so, instead of reading as broken
on main), a flow that flakes on main set aside per engine (each engine's history its own, of one
version of its steps; quarantined after 3 flaky runs since its last 5 clean ones, reporting and
holding nothing), and the change saying which engine didn't replay its flows at a push and why.
Then flows picked by what a change's code reaches: main's Chromium replays keep which files each
flow's scripts' source maps name, and which of their lines hold code of functions that ran, and a
change's push keeps a run none of whose flows' code it touches, where every file it touches is one
only the browser runs (`checks.browser_paths`) and one roll can see, a single-run service's too
when the push changes only functions its flows never ran. Then flows made from Playwright tests: the dashboard reads a spec into a flow's
steps, listing what it can't import, and `POST …/flows` checks them as an edit's. And sessions: a search reaches what their console said (its masked words, in the sealed summary
beside each recording), the list filters by a funnel of up to five steps and says how many of the
sessions it read reached each, and a project keeps named filters of it. Then a replay's photos
past 1 MiB, kept shrunk to the size they were shown at (decoded only in roll's browsers image,
with no network), and other sites' fonts past the recorder's budget, fetched from their sites
through rolld's guarded client when the recording is kept. Then every request a kept session's page made in its
waterfall, other hosts' too, as its browser timed it, each bar split into its phases (redirect,
DNS, connect, TLS, first byte, download) where the browser gave them, and joined to roll's own
line of it.
Then sessions on roll apps' `pv-…` previews: a roll person's session kept without a note there too, through the port notes' replays take,
and its waterfall: apps' proxy keeps a session-keeping visitor's request lines and names each in its
answer's `Server-Timing`, as previews' own proxy does.
Then a repo without `roll.toml` getting a working preview: roll apps' detector reads its default
branch and suggests a `[preview]`, "Add this to roll.toml" opens the change that adds it as the
person, and a preview with no services says so ("A repo without `[preview]`").
Then build once, start fast: `[preview] build` runs once per revision and is kept as an image, so a
start (a wake, a restart, an earlier push) runs only `run` ("`[preview]`").
Then a fork approved from GitHub: `roll/approve`'s Approve and run on the head it's on, and
`@roll preview approve` on every host that says who can push ("Forks").
Then your previews in one place: `GET /v1/previews?by=me` and "Your previews" across projects.
Then several services from one repo: `[[preview.services]]`, each named and run in its own `dir`
(checked against the pushed tree, no link out of it), side by side in one preview with their own
hosts and `ROLL_PREVIEW_URL_<NAME>`, and suggested for a monorepo with an app in several folders
("`[preview]`").
Then told when your push broke its preview: a failed preview mails its change's author once a
head, under their own `preview_mail` ("Told when your push broke its preview").
Then seeded once, branched many: `seed.base` runs a slow seed once into a seeded base each preview
branches copy-on-write, keyed by its inputs at the default branch's head ("Seeded once, branched
many").
Then a failed flow's run as a replay: Chromium's flows' runs record their pages with session
replay's recorder, a failed flow's recording kept beside its run on a change's preview, and
"Watch the run" opens the player on the step it failed at ("A failed flow's run as a replay").
Then SQL on a preview's branch: the data sheet's "SQL" runs a person's statements on a Postgres
branch signed in as its own role, writes and all, bounded, with `previews_branch_query` for agents
("A shell, files and ports in a preview"). Then check settings named for what they are: the check
rules moved from `github` to `checks`, the old names still read ("Checks"). Then a suggestion
that's ready when it says so: the detected section's install and build in `build`, its `health`,
and a folder app watching what its build reads outside it ("A repo without `[preview]`"). Then one
author per host: a merge request's opener is a GitHub login only on GitHub, for failure mail and
"Your previews" ("Told when your push broke its preview"). Then built once on the fleet: on
Fargate the files of a `build` that says it stays in its tree (`build_keeps = "tree"`) are kept in
object storage per preview, service and revision, handed over by the build's task, and a start
fetches them and runs only `run` ("`[preview]`", "On the fleet"). Then a repo's package cache on
the fleet: one object per repo beside its kept builds, restored into a build's task and saved by
its guard after a green build, the newest replacing the last under the same cap ("`[preview]`",
"The repo's package cache"). With it, a repo's package cache is only its own code's on either
runtime (a fork's preview has an empty one of its own on Docker and none on the fleet), and its
Docker volume is named for the repo's exact name ("Shared images and caches"). Then notes
assigned, with a priority, and waiting on you: a note's assignee (a project member whose role
opens its previews) and priority, mailed once per assignment and filterable, and
`GET /v1/previews?for=me` with "Waiting on you" on "Your previews": reviews asked of you, notes
assigned to you or mentioning you, across your projects ("Notes assigned, with a priority",
"Waiting on you"). Then `seed.base` in the settings: its switch and inputs beside the seed in the
dashboard's preview rules, and `GET …/seed-base` saying, when it's saved, what would stop it (a
resource that can't take a base or isn't branched in full, masks with no masked base, `data_at`,
a default branch with no head) and what its key leaves out, never that a preview will use it
("Seeded once, branched many", In the settings). Then ask a bot: on a note or a failed preview, a
person asks one of the bots their mention summons on the change, as their own comment through roll
code, with the note quoted or that it failed (never why) and links to its crop, replay and
logs; never on a fork's preview ("Ask a bot"). Then a repo's own
Dockerfile: `[preview] dockerfile` is built once per preview, service and revision into the kept
image its starts run from, under a build's rules (no secret, its context a copy, a fork's only
once approved, on a BuildKit of its project's own with no way to this host), refused on Fargate
saying why, and suggested for a repo that has one ("`[preview]`", "A repo's own Dockerfile"). Then a
budget that stops spending: with `budget_action: "sleep"`, a project whose month's budget is spent
has its running previews put to sleep and its flows, other browsers' runs and `warm` stopped until
the budget is raised or the month ends; someone who can write the project still wakes one, any
other visitor gets a page saying the budget is spent, and its owners and admins are mailed once
a month ("A budget that stops spending"). Then workers in a preview:
`worker = true` is a service with no port, health or host, started beside the preview's web services
and slept with them, keeping nothing awake, started again after a growing wait when it exits, a task
of its own on the fleet, and listed with no link ("`[preview]`", "Workers"). Then two security fixes
from the third gap review: a rule the runtime can't keep is refused, not ignored (Roll-only egress
and a required visual review on Fargate: "What a runtime can keep"), and on Docker every preview has
a network of its own, hardened as a check is, with its services' disks bounded ("A network of its
own", "A service's disk"). Then the page a change is about: `@roll preview open /checkout` from
someone who can push, or a `Preview: /checkout` line in its description (a fork's only at an
approved head), sets where the comment's link, `roll preview open` and the dashboard's Open land
and the page a screenshot run takes first, a path on the preview's own address and nothing else
("The page a change is about").
Then checks on the fleet: on Fargate a preview's screenshots, its pages'
checks (accessibility, links, words, speed), its notes' crops and so its visual review come from a
browser task of its own, which gets its job in its bundle, comes in through roll's proxy with a
key for that one run (one preview, minutes, reads only unless the run signs in, never code held
to roll, ended with the run) and hands its results back through a presigned PUT; on only when
the stack's template and the node both say so, and a node that hasn't read the template yet
gives no answer, so no rule is let go of meanwhile ("Checks on the fleet"). Then pull requests into another branch: a pull request whose base
isn't the default branch (a stack's upper one, one into a release branch) is a change with its
base branch kept, on GitHub and every other host, with its preview and comment; it's compared with
its base branch's preview when the project has one and with main's otherwise, the comment saying
which; roll never lands it (its host does), and retargeted, the same change follows ("Pull
requests into another branch").
Then your own tests on the preview, run by roll: a `roll.toml` check that says `preview = true`
waits until its change's preview is ready at the same head, then runs on roll's runner with
`ROLL_PREVIEW_URL` (and each service's) and, for the repo's own code only, a key for that one
preview and run in `ROLL_PREVIEW_BYPASS`, sent as the bypass secret is and ended with the run;
it reports as any check, fails saying why when its preview failed or didn't come up in its
timeout, and a new head cancels it ("Your own tests on the preview"). Then a sign-off from the people you name: a project's rules name
who signs off (its members whose role opens its previews; a change adds to them with
`@roll preview sign-off @handle`), each is asked and mailed once its preview is up at a head and
signs off from roll, never its author and never a token, and `roll/sign-off` passes, and a
`required` one stops holding the change, once every one asked has at that head ("A sign-off from
the people you name").
Then another change's service in this preview: `@roll preview with acme/api#481`, from someone
who can push to both repos, runs the project's other repo at that change's head here and follows
it as it's pushed, until it lands or closes or `@roll preview without acme/api` is said; only a
repo the project stands for, and never a fork's head, approved or not; the comment and the sheet
say which head of which change each service runs ("Another change's service in this preview").
Then builds shared across previews: a service whose `roll.toml` says `build_env = "project"` is
built once per revision for its project, with the project's plain variables only (no preview's
secrets environment, branches' URLs, host or own variables), kept under a keyed digest of them
as a Docker image or, with `build_keeps = "tree"`, the fleet's files, and started from by every
preview of the repo's own code at that revision; a changed variable builds again, a fork's
preview never shares, and it's swept and capped once, as its project's ("Builds shared across
previews").
Then sign in with Google in a preview: each project has one stable OAuth callback on roll's
preview domain (`oauth--<project>`), registered once with the provider and shown in its preview
rules; a trusted preview's services get it as `ROLL_OAUTH_REDIRECT_URI`, roll's proxy signs the
`state` of their redirects to an authorize URL naming it, and the callback hands the provider's
answer on to that preview's own host, checking the MAC, the expiry, the project and that the
preview is still trusted; never a fork's ("OAuth callbacks"). Then two tests: a pairing
whose change turns into a fork's, leaves the project's canvas or is deleted is let go of on the
discovery a roll code event wakes, and a sign-in through the node that doesn't hold the preview
is wrapped once and its answer comes back through any node. The second found that a private
preview's visitor let in by a node that doesn't hold it got a 401 from the holder (its gate ran
again on a hop the first gate had taken roll's cookies off); the holder now proxies the hop as
the first node decided, read from the hop's signed mark.
Then a database that isn't roll's: a project's rules can take its previews' database from Neon
(`database`), each preview a branch of the project's Neon project made with its own key in roll
secrets, read as whoever wrote it and never handed to a service, its connection string as
`DATABASE_URL` with a password of the branch's own, deleted with the preview (and expiring by
itself if roll can't); masks, `data_forks: "same"` and `egress: "roll"` refused beside it ("A
database that isn't roll's").
Then more than one sign-in provider and sign-ins a page starts: the app's callback path is chosen
by the authorize URL's host (the project's `oauth_callback_paths`, then its one
`oauth_callback_path`, then Auth.js's path for a well-known provider), so Google and GitHub each
come back to their own; and a single-page app sends the browser through `/_roll/oauth/start` on
its own host, behind its gate, which wraps the `state` of an authorize URL on a provider host the
project named or roll knows whose one `redirect_uri` is the project's callback, and refuses
anything else with a 400 ("OAuth callbacks").
Then the same on roll apps: a trusted preview's `pv-` environment gets `ROLL_OAUTH_REDIRECT_URI`,
and apps' proxy wraps its app's redirects and answers `/_roll/oauth/start` behind the
environment's gate, through roll previews (self-hosted; roll apps is off on roll.sh).
Then roll-only egress on the fleet: with the stack's `PreviewsClosedEgress`, a preview whose code
is held to roll's products (`egress: "roll"`, and approved forks' by default) runs on roll.sh in a
VPC of its own with no public IP, whose only ways out are an egress proxy every node serves (the
project's `egress_hosts`, the list picked by the task's address as ECS says, never by what it
sends) and the endpoints a task starts with, each held to this account, its names answered by a
DNS firewall for those endpoints only and its images pulled through ECR's pull-through cache; it
needs the operator's stack update, and until then nothing changes ("Roll-only egress on the
fleet").

1. **Branch, pull request and commit variables**: `ROLL_BRANCH`, `ROLL_PULL_REQUEST` and
   `ROLL_GIT_SHA` at build and start (Vercel's system environment variables). Started and parked
   at the 2026-12-20 wind-down: `feat/roll-previews-git-variables` (untested, not gated; a shared
   build keeps only `ROLL_GIT_SHA`).
2. **Setup jobs that hand values back**: `seed` writes `KEY=VALUE` to `$ROLL_PREVIEW_ENV`, kept as
   the preview's own sealed variables and given to `teardown` (Signadot's resource plugins).
3. **A per-preview generated secret**: `env = { X = { generate = true } }`, derived from the store
   key and the preview id (Render's `generateValue`).
4. **A private registry for a service's image**: one registry login per project in roll secrets,
   used only for that pull.
5. **Ask for access, a password, internal-only services**: an "Ask for access" button on the 401
   page; `access: "password"`; `internal = true` on a service (admits only `ROLL_PREVIEW_KEY`).
6. **A lasting approval's end date in the settings**: each rule's lasting approval's expiry and a
   renew link, and a warning before it ends (#3075).
7. **The egress proxy under slow DNS**: a per-task semaphore around resolve-and-dial, a short DNS
   cache, and a per-address accept rate.
8. **A wake on the fleet in seconds**: Fargate has no pause, so every visit after `sleep_after` is a
   cold task start. Measured first, then a change's services kept up through a working window after
   a push or a visit, capped per project and counted in the budget.
9. **Flows, `try` and the other browsers on the fleet**: the browser task takes Chromium's pages
   only ("Checks on the fleet"). Flows need their copy shut in and a way to it that isn't a
   visitor's (after "Roll-only egress on the fleet"); `try` needs a browser that's up before it's
   asked (a task kept for a working window, or an answer that's fetched later); Firefox, WebKit
   and Storybook's stories need their image where a task can pull it.
10. **A Dockerfile on the fleet**: a `dockerfile` service built on an isolated builder off the node,
   under the same `dockerfile_ok` rules, into a registry of the project's own, then run as its task
   (Render and Railway build a repo's Dockerfile for every pull request).
11. **What coverage can't yet pick by** ("Flows picked by what a change's code reaches"). Each is
   left out because roll can't do it soundly today, so those pushes replay:
    - the server's code. Node's own `NODE_V8_COVERAGE` on main's flows' copies would say what the
      server ran per run, but three things are missing: the copy's process must write it at the
      run's end (Node writes it only on a clean exit, so roll would need its own preload calling
      `v8.takeCoverage()`); paths must be mapped through Node's source-map cache; and, the one that
      decides it, the build's own coverage. A static or prerendered page (Next.js's static pages,
      an SSG) runs its components and data loaders at build time, where no flow's coverage sees
      them, so a function no flow ran at runtime can still be what a page shows. Until a build's
      coverage counts as every flow's, every file outside `checks.browser_paths` replays its runs,
      and so does every other language's and roll apps' services;
    - a change outside every function (a top-level statement, a constant), in a function a
      minifier inlined away, or in a file whose map carries no content: the build's own module
      graph would say which module each line of a script came from;
    - another engine's runs: Chromium's coverage doesn't say what Firefox or WebKit load (a
      polyfill only they ask for), so theirs replay;
    - a flow, not a run: a run's flows share their copies, so keeping one and replaying the next
      would start it from other data than main's.
12. **roll's products from a closed task on the fleet** ("Roll-only egress on the fleet"): a
   closed preview's branches answer at the edge's public names, which its task can't reach; a
   private way in the closed security group may use (an internal load balancer in the fleet's
   VPC, or a PrivateLink endpoint in the closed one) and names for it that the closed VPC's DNS
   firewall answers, so its Postgres, Redis, streams, NoSQL and queues branches work there as on
   Docker. Until then such a preview doesn't start there (`Settings::unkept_products`).
13. **A closed task's way out that outlives its node** ("Roll-only egress on the fleet", "A node
   that goes"): a task is told its launching node's proxy, so one whose node is replaced has no
   way out until its preview's next start. An internal NLB on 3128 in the fleet's VPC, with
   client IP preservation so the proxy still knows the task by its address, and every node
   behind it answering for every closed task (the lookup by the cluster's tags it does for a
   previous process's tasks today), or stopping the gone node's closed tasks when the new owner
   takes the preview.
Blocked on other threads or unowned:

1. **Postgres and roll apps on roll.sh**: the fleet's `ROLL_PRODUCTS` has neither, so a preview
   there has no copy-on-write Postgres and nothing routed through a `pv-` environment (Compose
   import, template data); a database from Neon ("A database that isn't roll's") and item 10 above
   are the previews side's way around it meanwhile.
2. **The event feed waiting for your own events in roll MCP's follower too**: its feeds follow
   `GET /v1/previews/events`.
3. **Restore points for buckets**: buckets need a put-back on roll storage's side (roll storage
   refuses to delete a bucket that has branches). Search's landed, on roll search's reset from a
   copy (#1149).
4. **Writes replayed on roll apps services** (their proxy keeps no bodies yet).
5. **Previews for the members thread's next products**: search is a member product (#808).
    Checked on 2026-11-27: a member's previews of a project with a cluster keep their role (the
    data sheet is `reveal`, and a search branch answers 409 there; mask suggestions read only
    clusters the project trusts, which every member role reads; the columns are read as the
    operator behind that filter). Teardown is previews' own: the operator changes the password,
    then deletes. A branch that fails, a 503 included, fails the converge with the product's
    error and is tried again on the backoff. By design, the preview's branch is in no project:
    roll search homes only a person's branches (`Control::branched`), so through `/v1/search` it's
    a 404 to every member, and members reach it through previews' own routes, by role (its
    credentials are `reveal`). Homing it would take two changes outside previews:
    - roll-access finding a cluster's project from its home, not only from canvases (previews'
      copies can't go on the canvas, or the next preview would branch them);
    - search's project-delete hooks skipping previews' branches (previews deletes them only after
      the project is gone).

    That isn't worth it while previews' own routes cover what members need.

    roll apps follows once its routes become member routes.
6. **Watches on pg-control**: the data step's Postgres compute start; cheap branches on ext4
    through overlay volumes; recovery to a time seconds old (unowned).
7. **TLS on a project's own preview domain**: roll apps' wildcard certificates (their blocked
    item).

Not to build: more lab checks on the first page (each adds noise to every pull request), or a
Kubernetes cluster per preview (roll apps' Compose import covers multi-service apps, and a
cluster would break "costs nothing asleep").

Landed 2026-11-27, late evening: the Next list ranked again (#1250), and snapshots' head on `pull_request` workflows (#1252).

Landed 2026-11-27, evening: the thirteenth review's fixes (#1237), `@roll/previews` (#1240), older pushes started on demand (#1232), and lean tests with SQLite's allocations no longer counted under one process-wide lock (#1248: 188 Rust tests to 87, the engine suite 33 s to 4 s).

Landed 2026-11-27, early: a failed story shard's share of the touched stories counted as untaken (#1175), and masking that's safe by default for NoSQL and search, with the project told of each column masked by default (#1177), and main's code on a copy of a change's migrated data, on roll apps (#1183) and roll's runtime (#1185), webhook URLs into private previews (#1187), the twelfth review's fixes (#1200), snapshots from the team's own tests (#1192), a note's work item made by roll (#1196), a team note opening a GitHub issue on a mirrored repo (#1209), and snapshots, notes and share links on roll apps services checked by service (#1212), release_checks (#1204), and preview notes to Jira and Asana (#1220).

Landed 2026-11-26, midday: restore points for streams (#1112), the TurboSnap test's race under
load (#1114), the tenth review's fixes (#1119), the visual review holding on stories a change
touched that its run didn't take (#1120), a visual change refused (#1125), masked bases (#1130), more stories per run (#1135), open
changes that change the same tables named on each other (#1136), the toolbar's Main (#1138), a release
rehearsed on today's data (#1140), and roll apps previews' feedback button for team access
(#1151), a rehearsal when a change is queued to land (#1155), the eleventh review's fixes (#1160), masking that's safe by default (#1166), and the locks a
release holds, measured (#1169).

Landed 2026-11-26, morning: stories' interaction tests (#1087), what a failed one threw (#1091), both in the other browsers (#1100), the step a failed one stopped at (#1105), and restore points for Redis (#1109).

Landed 2026-11-26, early: a baseline on demand for stories (#1082); a change's first stories in the other browsers (#1064); roll apps lookups that miss remembered (#1066); a settled running preview's usage read alone too (#1069).

Landed 2026-11-25, night: a note's reply and resolve in roll's small window (#1052); branches' handed-out credentials sealed at rest (#1058).

Landed 2026-11-25, afternoon and evening:
- browser runs and jobs in the cost (#1010), and roll apps services' own bill, builds included, with
  the sign-in proven live behind a login (#1011);
- stories by the module graph, and the first live Storybook run (#1014);
- a note in one click (#1016);
- sleeping previews' usage read alone between hourly converges (#1017);
- a fork's data its structure only (#1020: `data_forks`);
- a capped preview's roll apps services paused there (#1027);
- NoSQL restore points (#1028);
- every story checked with axe, and a run chosen by files alone said (#1031; the stories run had
  never had axe-core);
- a fork's pages on roll apps held to its own hosts, checked live (#1034, roll apps' #1032), with
  `semantic_text` masking on a search branch (roll search's #988, checked live in #1047).

Landed 2026-11-25, noon: the stories a change touched taken first (#1005).

Landed 2026-11-25, late morning: what a screenshot run left out, said (#997: `skipped` on the record, the sheet and the comment); a branch's `PGOPTIONS` and `PGSSLMODE` (#999, found by roll apps' review).

Landed 2026-11-25, morning: screenshots signed in to the app (#980: `checks.login`, `$NAME` from
the preview's environment, trusted previews only), in every engine (#986), and agents' runs
(#991).

Landed 2026-11-25, night: the fifth review's security fixes (#943); roll apps on par (#947: one
feedback button); `note_mail` in the page and `roll preview try` (#948); share links on the
previews roll apps serves (#952); a note's typing (#953) and choices (#955: a `choose` step) taken
again for its crop; a fork's preview's pages kept to its own hosts (#963: a Content-Security-Policy);
a preview over its `max_bytes` stays asleep (#964); GitLab and Bitbucket merge requests hear back
(#967).

Landed 2026-11-24, night: a note's element cropped in its reviewer's engine (#938: WebKit for Safari and iOS, Firefox; their viewport, after their clicks).

Landed 2026-11-24, evening, later: a note's element cropped as its reviewer saw it (#932: their viewport, after their clicks).

Landed 2026-11-24, evening: the first page in its visual group (#926), and a note's people told by mail (#929).

Landed 2026-11-24, afternoon, later: guests' notes outside the team's for MCP's lockdown (#916), and pages changed the same way grouped and accepted together (#919; the first page in them with #926).

Landed 2026-11-24, afternoon: a page state's steps timed to the next paint (#915, INP in the lab, against main's).

Landed 2026-11-24, early afternoon: notes from people outside the team (#911: a share link's guests, `guest:<name>`).

Landed 2026-11-24, midday: notes as Slack threads both ways (#904, `slack.note`) and a resolve said on the change (#906).

Landed 2026-11-24, morning, latest: restore points (#897: a preview's Postgres data saved and put back in place, pg-control's reset `from`; 12.8 s asked to ready again).

Landed 2026-11-24, morning, later still: agents drive a preview's page (#885: `POST …/try`, steps in a browser, its text and picture; #893: roll apps services' too, on the node that runs the instance).

Landed 2026-11-24, morning, later: a note says what the reviewer did before it, and the note's form works again after #861 (#879, the toolbar now driven in a browser live).

Landed 2026-11-24, morning: screenshot modes (#877: dark, a language, a time zone), and the sheet's pictures of every page kind.

Landed 2026-11-24, early morning: OIDC tokens for a preview's own services (#865, roll secrets' `Subject::Preview`), a roll apps service's page read through roll (#870), a fork's preview and its code's words marked outside for roll MCP's lockdown (#873).

Landed 2026-11-24, later: feature flags a reviewer sets for their own view (#861: the toolbar's Flags, `x-roll-flags`).

Landed 2026-11-24: a data branch looked at from the sheet (#858: its tables and first rows, as the branch's own role; live, `public.users` masked).

Landed 2026-11-23, after midnight: a page read through roll for agents (#852: `GET …/fetch`, `roll preview fetch`; roll MCP maps it as `previews_fetch`).

Landed 2026-11-23, at midnight: a note or an error made a work item (#851), and a user name isn't a served secret.

Landed 2026-11-23, near midnight: secret values in what a preview serves (#846: named with where, never the value; live, `DATABASE_URL` in `/env.txt`).

Landed 2026-11-23, late night: a service swapped for a process on a laptop (#842: `roll preview swap`, checked live through the preview's host and back).

Landed 2026-11-23, night: Storybook stories as snapshots (#837: each story a page, compared with main's and reviewed).

Landed 2026-11-23, evening, later: endpoint answers compared with main's by shape (#834: a field gone or a type widened; live, `/openapi.json` loses `paths./users/{id}`).

Landed 2026-11-23, evening: feedback notes that carry the page's uncaught errors, failed requests and browser (#823, checked in headless Chromium).

Landed 2026-11-23, late afternoon: skew protection for `roll.toml` services (#822: a page loaded before a push keeps reaching that push; checked live).

Landed 2026-11-23, mid-afternoon: a failed browser check's screenshot and trace from the sheet (#815: the record names where roll apps keeps them).

Landed 2026-11-23, afternoon: production's browser checks checked live in `preview-apps.sh` (#812: one passed, one failed with its error).

Landed 2026-11-23, early afternoon: browser checks in the event feed (#807: `browser_checks_passed`, `browser_checks_failed`, once a head).

Landed 2026-11-23, midday: the project's `browser_checks` rule (#802: `check` posts `roll/browser-checks`, `required` also a roll blocker), and a preview's tasks tenant giving its services its own webhook signing keys (#801, for roll apps' #792).

Landed 2026-11-23, late morning: production's browser checks on each preview head, on the record, the sheet, `roll preview show` and the PR comment (#791, on roll apps' #790).

Landed 2026-11-23, mid-morning: an evicted push's copy that can't be deleted doesn't hold the push up (#788).

Landed 2026-11-23 morning, later: a copy that fails doesn't hold the push up (#783), and `preview-intercept.sh`'s echo step allowing the cut that follows roll secrets' #705.

Landed 2026-11-23 morning: what the earlier pushes' copies hold, said apart on the sheet and in `roll preview show` (#776, found in the 2026-11-23 review pack).

Landed 2026-11-23 night: the copies as a timeline step of their own (#770: live, data 2 ms · copies 2.6 s · setup 1.8 s).

Landed 2026-11-22 evening to 2026-11-23: earlier pushes on their own data, for every product a preview branches and for roll apps services (#726 Postgres, #731 their cost, #740 Redis and search, #746 shown on every surface, #752 buckets, streams and NoSQL, #756 roll apps on roll apps' #750), the copies taken all at once (this PR).

Landed 2026-11-22, late afternoon: a preview event feed (#713, roll MCP's ask: `GET /v1/previews/events`, created, ready, failed, visual_change and deleted, each seq taken in the write that made it so; checked live by `scripts/preview-cost.sh`), which roll MCP's Events follow.

Landed 2026-11-22, afternoon: a preview's interception CA kept until its hosts change or it nears its end (#686, on roll secrets' #705: no more hourly restarts of an intercepted preview's services), and a roll apps service's earlier pushes at each build's own deployment URL (#709, on roll apps' #711: they had been `roll.toml` services' only).

Landed 2026-11-22, late morning: a search branch's inherited connector checked live, its sync waiting for adoption while the parent's runs (#690, roll search's #318), and an index production makes after the branch (a connector's first sync, a rollover) no longer read as a drop; schema changes that name only what the change made (#695: each branch's own schema kept as it's made, so another change's migration landing on production first isn't read as this one dropping its table); and a search branch masked again in place keeping the schema it was made with, #702).

Landed 2026-11-22, mid-morning: a share link works only while its maker may still open the project's previews (#679: someone who left the project no longer keeps a working link), and the live run checks that another consumer's placeholder is refused on a preview's socket (#685, roll secrets' #665).

Landed 2026-11-22, later that morning: roll secrets' response scrub wired into `roll-intercept` (#630: an echoed key stopped, its placeholder ended; and the `maker_unreachable` fallback checked live), a preview's crons and scheduled commands off unless the project says so (#656, on roll apps' `scheduled`), the API contract's `Preview` and `Settings` complete again with a test that keeps them so (#656: 23 fields had fallen out), and a leaf's private key zeroized in memory with `preview-apps.sh` no longer leaking Docker networks (#671: 23 had used up the address pools).

Landed 2026-11-22 morning: a preview's bucket key checked live against production's bucket (#643), and `roll preview show`/`wait` printing the timeline (#651).

Landed 2026-11-22: how each head came up, step by step (#641: the preview's timeline on its record, sheet and every live run), and a preview waiting on a starting service going on as soon as it's up (#646: the health checks went from 20.2 s to 6.1 s in the live run; 13 s had been a poll's wait).

Checked 2026-11-22: every credential a preview's code holds is its branch's own. The live run now proves it for the bucket (the preview's key lists its branch and is refused on production's bucket), beside search's data-only key (#607); Postgres gets a role of its own, Redis, NoSQL and queues their branch's own login, streams and tasks a key of their own.

Dropped 2026-11-21: reusing main's build for a service a change's first deploy doesn't touch. A cached rebuild of an untouched service costs a few seconds of CPU and runs at once with the changed service's build, which sets the wall time (two roll apps services, a push with cached builds: live in 4.2 s, see step 6 above), so a person would see no difference.

Landed 2026-11-21 night: previews on members (#524, after members v1 #501): a member's role decides each previews route by roll-access's catalogue, team access by role, a create only in the project roll-access decided it on.

Landed 2026-11-21 evening: keys on roll apps used as the rules' writer (#608, after apps' #610,
#612 and #617), and the sheet looked at with real data at desktop and phone widths, dark and
light: on a phone the sheet takes the width (a sliver of the list showed beside it), earlier
pushes' links truncate instead of running off it, a wrapped line of details never starts with
"·", the project's footer stays one line, and the screenshot's choices are grouped (pages, views,
states).

Landed 2026-11-21 midday: a search branch's link holds only its data-only credential (#607,
roll search's report: never the branch's own login; old links branched again; its data key revoked
and its password changed before a delete, since roll search's deletes are restorable), the keys a
preview never holds on its record and sheet (#599), roll apps' closed environments on
`roll-intercept` (apps' #603), roll apps' interception counts for a preview's services there on
its record and sheet (#613), and an erasing write's checkpoint tried again until the WAL is empty
(#615: a busy checkpoint had left what #581 rewrote sealed in the WAL).

Landed 2026-11-21 morning: credentials sealed at rest (#581: the rules' pasted values, a
preview's own variables and the screenshot links' key, refused in the clear without a key, an
upgraded database left with nothing in its file or WAL), keys a fork's preview never holds (#535:
placeholders swapped by its egress proxy over roll secrets' batch 6, the intercepting step its own
crate `roll-intercept` shared with roll apps, live-checked by `scripts/preview-intercept.sh`), and
a key bound to a host its egress doesn't allow said in the activity (#593).

Landed 2026-11-21 (main c4b6561c9; turn 15): the gone page tested at the edge (#559), the live
check's leaked build networks fixed (#567), `@roll preview` in any of a change's threads (#568)
and watch paths per service (#570: a push outside them keeps the service's build).

Landed 2026-11-21 (main e947ac207, ca30f77f1; turn 14): an independent review's fixes to
references (#557: a Git URL service's preview read as its service, starts waiting for the
converge that leaves out a reference whose writer lost it, a deleted preview's rows) and
`@roll preview redeploy|reset|wake|sleep|keep` from a pull request (#558).

Landed 2026-11-20 night (main b820c8883, c80a3fb99): a link to an earlier push no longer kept
answers 410 naming the push and linking the service's latest (#545), on a project's own preview
domain too (#553).

Landed 2026-11-20 evening, later (main 089b7fa80): a preview's own variables take `roll://`
references, each read as its setter at every converge (#544).

Landed 2026-11-20 evening (main ed1868373, gated green with both live checks): a rule's reference
to another environment reaches a preview only while its writer still may (#537: roll secrets'
`digest_as` as them at every converge; left out otherwise, said in the activity).

Landed in previews' lock turn 13 of 2026-11-20 (main c256b2f0d, exactly its gated tree): route
budgets (#512: a route held to a p50 of its own, failing `roll/regressions` and blocking without
main's preview, accepted with its budget named) and the author told apart by every name they go
by (#507: their roll handle and each linked GitHub login, refreshed when GitHub renames it). An
independent review of both found 8 things, all fixed before they landed; the live check found
the operator's token refused for a required visual review (#507's own fix) and was changed to
accept as a check.

Landed in previews' lock turn 10 of 2026-11-19 (main 020da3033, exactly its gated tree): the
routes slower than main's preview in the verdict strip, the change page and the comment (#431),
new errors against main's preview (#438), repeated queries in traces (#441), an error group
opening its request's trace (#433), `roll://` references in the preview rules (#436, reviewed by
roll secrets) and a preview's own variables sealed at rest (#452). An independent review of
them found 13 things, all fixed before they landed or written down as limits; a look at them on
real data found the route table cutting names to two characters (fixed on #441).

Landed in previews' lock turn 9 of 2026-11-19 (main 84d246b60, exactly its gated tree): turns 7
and 8's review fixes (span bytes bounded, traces off for roll apps, the intake's token first,
stderr's event order, masks from the store; #419), each route's time from its traces against
main's (#424), and `roll preview up` putting back the remote-tracking refs a push made (#427).

Landed in previews' lock turns 7 and 8 of 2026-11-19 (main 490b68b75 and 7b4063ef2, each exactly
its gated tree; turn 7 landed ahead of roll apps' chain4 with apps' and MCP's agreement, turn 8
rebuilt on the post-chain4 main and gated again):
- turn 6's review fixes: drains compare stamps per stream, forward relays swept, the forward
  WebSocket capped at 1 MiB a message and ended with its preview, the sheet's roll apps shell only
  for a service with the preview's environment (#386);
- a session's WebSocket opens only from the dashboard's origins, in rolld's gate, for every
  product's upgrades (#388, agreed with apps; reviewed by MCP);
- stderr apart in a followed log: `event: stderr`, the sheet's filter, the CLI's stderr (#390);
- files and ports from the sheet (#400);
- traces of a preview's `roll.toml` services, and its roll apps services' on the same list (#403,
  #404); MCP maps them as `previews_traces` and `previews_get_trace`;
- holder routing and the visibility check read a preview's id percent-decoded, as its handler does
  (#405, found by MCP in roll apps).

Landed in previews' lock turn 6 of 2026-11-19 (main 741f8b789, exactly the gated tree; built and
gated before the lock came, rebuilt on the new main when it did, the stack's own diff checked line
for line against the green tree, gated again, landed one at a time, stacked PRs retargeted to
main before the queue):
- a preview's `roll.toml` services and jobs in the project's log drains (#363);
- a shell in a preview's service: the API, `roll preview shell` and the sheet's Shell tab, a roll
  apps service's being roll apps' own (#364);
- search and levels in the sheet's logs (#369);
- files in and out of a preview's service, `roll preview cp` (#372);
- a port of a preview's service on a laptop, `roll preview forward` (#378);
- a cold start that meets a container name still being removed tries again (#374).
Looking at the real sheet (screenshots of a live preview) found three bugs before review: a
terminal that remounted closed its own shell, closed tabs held shells open for ten minutes, and a
short command's last output raced its end.

Landed in previews' lock turn of 2026-11-19 (main 5eb41bf5f, exactly the gated tree: one
combined tree, each step tagged, gated once with both live checks, landing simulated with
`git merge-tree` before the chain, then landed one at a time, each identical to its step):
- team access, people signed in to roll (#285), its feedback button (#300) and who opened it
  (#335);
- `roll preview up` and `down`, a preview of the working tree (#314);
- mask suggestions, every one applying on real Postgres (#324);
- a preview's errors grouped on its sheet (#326);
- `roll preview metrics` and `hooks` (#344);
- `skip_authors` on a Git URL service's pull requests (#305) and a bot's branch push by its
  pusher (#343), after apps' #282 and #317;
- a project's own preview domain wired to roll apps' ingress (#341), after apps' #278;
- the Next list (#296).
The gate's live script caught one thing no suite did: #285's review fix retires a project's
links when it leaves `link` access, and `preview-cost.sh` still used the old cookie (fixed on
#285).

Landed in previews' lock turn of 2026-11-18 (main 440e13ebf; one combined tree, each step
tagged and gated once with both live checks, then landed one at a time, each identical to its
step):
- a Git URL preview's `roll/preview` and pull request comment through roll's GitHub App (#232);
- one voice per pull request: a Git URL service on two projects' canvases is reported by the
  project that has had it longest, one comment across a handover, the other `quiet` (#246);
- a page's words masked whole before they're cut (#233);
- what a preview's services use, CPU and memory (#245);
- a preview made by hand only of a repo the project stands for, never another project's (#259);
- `skip_authors` for dependency bots' pull requests (#266);
- deploy hooks (`rlb_`), a secret URL a headless CMS calls to rebuild a branch's previews (#272);
- a preview's services deploy at once: a cached push live again in 4.2 s against 5.8 s (#280);
- Roll only on roll apps' builds, `closed: true` on each deploy (#234), and `report: false` on
  every `pv-` environment (#251);
- previews' half of a project's own preview domain (#275).

Landed in previews' lock turn of 2026-11-17 (main 42a3bbe1b, one combined gate with both live
checks):
- what a preview shows, masked: logs, job output, a start failure's output tail, page words,
  health answers, refused hosts, request paths (#200, #203, #215);
- roll apps variables sealed;
- forks reach roll only by default, jobs included, with DNS forwarding nowhere (#206);
- Roll only on roll apps' instances (#216, which also gets roll apps' refusals into the
  activity);
- concurrent branching and health checks (#196, #204: change → ready 11–14 s, from 15–19 s);
- `became` ready and failed once a push, with Slack and failure templates (#197);
- fleet screenshots on the service's holder, signed hops only (#214);
- the request log (#215), and Linear, search keys, note pictures, the freeze window and the list
  filter (#118, #153, #111, #174, #192).

Looked at and not planned: sharing the default branch's running services with a preview
(Signadot's sandboxes). A shared service writes to the baseline's data, not the preview's
branches, so it's only right for a stateless service.

Looked at and kept: previews' copy of a preview's variables in its roll apps environment, next
to the `pv-` secrets environment roll apps reads itself (#31's `ForApps`). roll apps reads
secrets only for a project `Workspace::trusts` (the operator's, an admin's); for anyone else's
project the copy is the preview's only source, and the two hold the same values.

Looked at and dropped: branching from a stopped parent without starting it. pg-control already
copies a stopped parent's directory directly; the slow first numbers (9.6–16.8 s) were brand-new
parents being initialized on their first start, and a preview of an existing project is ready in
about 5 s (branch compute 1.3 s, its history's base backup 1.8 s, the other products about 1 s).
