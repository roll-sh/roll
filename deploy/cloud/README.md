# roll cloud on AWS and Cloudflare

## Deploy status

- **Where it stands** (2026-12-20, when the deploy-pipeline thread wound down). Every merge to
  main deploys on its own: every deploy since #2909 (2026-12-16) went green or was superseded by a
  newer one, and a failure opens the "Production deploys are failing" issue, which the next green
  deploy closes. Left for the user, each in its entry below:
  - the Cloudflare cache rule (#2593) applied with `apply.mjs`, and a purge of roll.sh and
    api.roll.sh (a token with Cache Rules Edit and Cache Purge, or an AWS sign-in for the fleet's);
  - room in the system database for a swap plus one more node: `SystemDbConnections=6` (a stack
    update) or a larger `max_connections` at PlanetScale.
- **roll apps is on, for everyone** (stack update of 2026-12-29, 17:48 to 17:57 UTC, UPDATE_COMPLETE;
  the site answered every check meanwhile): the live template with the apps lines alone, so the
  entry below still holds. Two traps on the way:
  - `deploy.sh current` named an image whose `fetch-<tag>` had expired: only the stack's own
    `fetch-<ImageTag>` was kept. The stack would have pointed every check and preview at an image
    that isn't there. `protect_images` keeps the running tag's too since.
  - `get-template` through the CLI turns every non-ASCII character into `?`, which then shows as
    changes. Start from the template as it was uploaded (`s3://roll-cloud-templates-<account>/roll-cloud/`).
- **The live stack's template is behind main's: don't update from main unknowingly** (read on
  2026-12-28). The update of 2026-12-27 was made from the live template with Postgres added, so what
  main's has had since the middle of December isn't live, and the first update from main's brings all
  of it ("Stack updates" says how to see it, and how to leave it out):
  - **on at once, by no parameter:** previews built once on the fleet (`ROLL_CODE_FARGATE_BUILDS`,
    #2830), with up to 200 GB of kept builds in the bucket (`ROLL_PREVIEWS_IMAGES_MAX_GB`) and the
    rule `code-builds-noncurrent-1-day` for them; the labels of the preview tasks' `fetch` container for
    builds and caches; the sandbox task's two users (#3113), if there is a `SandboxImage`; the
    deploy role's right to read the builder's push key; and the cluster table (`roll-cluster`)
    protected from deletion, and kept if the stack goes (changed in place, no node notices);
  - **off until its parameter says so:** closed previews (`PreviewsClosedEgress`, below), the browser
    task (`PreviewsBrowser`), watched checks (`ChecksWatched`), roll sqlite (`Sqlite`) and roll
    apps (`Apps`, docs/apps/README.md "On the fleet's AWS").

  Nothing that is live is missing from main's. Previews' part is to go live in an update of its own, on a
  day of its own (decided 2026-12-28). roll sqlite's trial leaves it out
  ([sqlite-on.md](../../docs/databases/sqlite-on.md), step 1). Take this entry out once an update was made
  from main's template.
- **The fleet builder was dead for six days** (2026-12-16 17:38 to 2026-12-22 UTC). Its VM failed
  to boot ("Cannot open disk path: I/O error"): a volume that errored once kept erroring on its
  host until machined restarts. `wake_builder` started only a `stopped` VM, never a `failed` one,
  and every deploy waited 12 minutes from its push for an image that couldn't come, then built on
  GitHub: 45 minutes merge to live. Nothing said so. Now nothing waits for it (it's raced), a
  deploy starts or replaces it, an issue says when it's down, and its log is in CloudWatch ("Fleet
  builder"). Two of ten deploys had also lost ten minutes to a BuildKit export that never answered:
  it's stopped after 150 s and asked again. Merge to live after it: 19.5 minutes on the new
  builder's empty cache (9b6dd650c), 12 with it filled (0fee52201: 4 compiling, 1.5 publishing, 5
  swapping). A deploy may make a new builder: the push key's secret lets the deploy role read it
  (its own resource policy, which `provision.sh rotate` sets, not the stack).
- **Pending stack update: closed previews on the fleet** (2026-12-19, docs/previews.md, "Roll-only
  egress on the fleet"). Until it's run, a preview whose code is held to roll's products
  (`egress: "roll"`, and approved forks' by default) doesn't start on roll.sh. Once a node image
  with this change is live: optionally put a Docker Hub login (`username`, `accessToken`) in a
  Secrets Manager secret named `ecr-pullthroughcache/docker-hub` and a ghcr.io one in
  `ecr-pullthroughcache/github` (each an account made for this that can see no private image:
  every closed preview pulls through them, so an image only that login reads reaches any preview
  that names it), then update the stack with `PreviewsClosedEgress=true` (and those
  secrets' ARNs in `PreviewsMirrorDockerHubSecret` and `PreviewsMirrorGitHubSecret`). It adds the
  closed VPC (`10.81.0.0/16`), its peering with the fleet's VPC and a route to it in the fleet's
  route table, ECR's and CloudWatch Logs' interface endpoints (about 70 USD a month), S3's gateway
  endpoint there, a Route 53 Resolver DNS Firewall on that VPC only, ECR pull-through cache rules
  (`roll-ecr-public`, `roll-quay`, `roll-k8s`, and `roll-docker-hub`, `roll-github` with their
  secrets), port 3128 on the nodes for the closed group only, `ecs:TagResource` on `RunTask` for
  the nodes, the pull-through rights for the runner's execution role, and the nodes' settings
  (`ROLL_CODE_FARGATE_CLOSED_*`, `ROLL_PREVIEWS_EGRESS` in `ROLL_SWAP_SHARE`). Nothing stateful
  is replaced. With it `false` (the default) the template makes none of it.
- **Docker Hub refused the build** (2026-12-16, e654ab426 and 66c93a6a6, three runs). With the
  fleet builder's image not in ECR 12 minutes after the push (the wait counts from the push, so a
  run that queued behind another build had none left), the build ran on GitHub's runner, and
  Docker Hub answered its pulls of BuildKit and the base images `429 Too Many Requests: too many
  failed login attempts for username or IP address`. The workflow logs in to Docker Hub nowhere:
  it's the shared runners' addresses. BuildKit (`setup-buildx-action`'s `driver-opts`), the
  Dockerfile's base images (`RUST_IMAGE`, `NODE_IMAGE`, `DEBIAN_IMAGE`) and the fleet builder's
  (`builder/setup.sh`, `base.sh`) now come from AWS's mirror, `public.ecr.aws`, pinned by digest
  (#2909). deploy/agent's and deploy/code's Dockerfiles still name Docker Hub (not on this path).
- **AWS's public registry refused the build** (2026-12-30, d75dcb63a4): `docker pull` of BuildKit
  answered `toomanyrequests: Data limit exceeded` five times in 80 s, before anything was built.
  It limits pulls without a login by address too. Both registries have the images under the same
  digests, so each stands in for the other now: `scripts/ci-pull.sh` for BuildKit, `bases.sh` for
  the Dockerfile's base images (deploy.sh, `builder/publish.sh`), and `builder/setup.sh` and
  `base.sh` themselves. When a pin moves, check that Docker Hub has the digest as well.
- **Live:** whatever `deploy/cloud/deploy.sh status` (or `curl https://api.roll.sh/v1/info`, its
  `commit` and `started_at`) says. Merges deploy on their own again since 68c117c (2026-11-28
  18:05 UTC), after 15 days of rollbacks: nine green deploys by 2026-11-29 00:50. On 2026-12-01
  four merges in a row deployed on their own (f29391597, eac210432, 72eec6ae8, 55b89a8c5, live at
  22:33 UTC), and the first build under the 75-minute time box (a9b68c0a3) took 33 minutes at a
  9.8 GB peak with no swap used.
- **The cause of those rollbacks** (#1307): the system database (PlanetScale Postgres,
  `max_connections` 50) ran out of connections. A node of the new build opened about 13 under
  `ROLL_SYSTEM_DB_CONNECTIONS=8`. The canary fit; the roll's extra node exited 1 at startup
  (`53300: remaining connection slots are reserved`) until `task-failures` or the circuit breaker
  rolled the deploy back. The budget is now a hard cap per node (`code_sql::limit_connections`).
- **Still failing some deploys:** `roll-cloud-tcp-resets` counts the NLB's health checks of
  instances without a node (about 970 resets a minute each). It goes to ALARM after every
  deploy, and whenever ECS rebalances zones between deploys, which strands an instance. A
  deploy waits for it to clear before it starts (#1342), but a roll that starts as it climbs is
  rolled back (f2da3472e, 2026-11-29 02:17, issue #1362). `task-failures` also counts a
  placement that lost its CPU during such a rebalance (`TaskFailedToStart: RESOURCE:CPU`), which
  isn't a crash. The template fixes both (#1337, #1366), live since the stack update of 2026-12-06.
  Until then a deploy waits for those instances to go (#1369), up to 50 minutes. After most
  rolls ECS also rebalances zones, and on 2026-11-29 an instance it launched stayed without a
  node from 10:24 to past 11:10. That outlasted the wait and failed 1ecb3cfcb (#1409); the next
  merge deploys.
  The canary's own new instance also has no node for about 3 minutes before the canary starts,
  enough to trip the old alarm in the bake (668f96b07 and b62317055, #1430). So before the bake
  the canary now settles (#1433): no instance without a node and tcp-resets quiet, any other alarm
  still failing it. A deploy that starts within moments of the last one finishing saw none of that
  one's leftover instances yet (the load balancer's metrics lag), then waited them out in the
  settle and failed (a30b64c89, 16:37): the preflight now also waits 5 minutes after the fleet last
  changed (#1444), and up to 60 minutes in all. The roll's spare instances can still trip ECS's own
  alarm check until the stack update.
  16405f0c9 (2026-12-02, #1624) slipped past the settle step: the canary's new instance is
  `initial` to the load balancer, not unhealthy, and CloudWatch evaluated its resets only at
  02:08, 3.5 minutes into the bake. The settle step now lasts at least 8 minutes after the canary
  rolls out (`SETTLE_FLOOR`, #1626), so those minutes are evaluated before the bake starts.
- **Open tabs survive deploys** (#1385): each image carries the last 10 builds' dashboard assets,
  a miss under `/assets/` is a 404 nothing caches (`no-store`, Cloudflare `BYPASS`), and a tab
  whose chunk still fails to load reloads once.
- **Pages of the new build during a roll.** A node of the older build never had the newer
  build's chunks, so a page from the canary (or a replaced node) whose chunks reached an old node
  sat on its skeletons (2026-12-09 14:36, roll-cloud:552: 15 dashboard 404s in two minutes). Now
  `deploy.sh push` uploads every build's own assets to `s3://roll-cloud-data-<account>/dashboard/assets/`
  before anything rolls, and a node answers a local miss from there ("Deploys", step 1). Until
  the stack update that gives the dashboard container `ROLL_DASHBOARD_ASSETS_BUCKET` and the deploy
  role its `dashboard/*` rights, deploys skip the upload and say so. A page whose entry or
  stylesheet still doesn't arrive asks once more, then reloads once a minute, then says so
  (apps/dashboard/src/lib/boot-guard.ts).
- **Agent sandboxes move to roll's machines.** roll no longer has an agent37 backend: a node
  still set to it starts with sandboxes off and says so. The stack update sets
  `MachinesImage=<registry/repo>@sha256:<digest>` (`deploy/agent/Dockerfile`, pushed where
  machines pulls it) after `roll-cloud/machines-api-key` holds the tenant key (`mk_…`);
  `MachinesUrl` stays `https://machines.roll.sh`, and `Agent37Template` and
  `roll-cloud/agent37-api-key` go with the template. Every node then logs `roll code: sandboxes
  on` with `backend: machines`. A sandbox made on agent37 shows as failed and deletes without
  calling agent37: its instance there is deleted on agent37 itself.
- **The stack update is done** (2026-12-06, 11:07-11:12 UTC, UPDATE_COMPLETE, from main's
  template with `ImageTag` the running 3ef54d3fa and `SystemDbConnections=7`). Deploys were paused
  for it and back on at 11:14. It changed, with nothing stateful replaced or removed:
  `roll-cloud-tcp-resets` leaves out the health checks of instances without a node
  (`HealthCheckResetsPerHost` 1000 for each unhealthy one, #1337); `task-failures` no longer
  counts a placement that lost its resources (`TaskFailedToStart: RESOURCE:`, #1366); a node's
  system-database cap is 7; search runs on the fleet (`ROLL_PRODUCTS`); the deploy role reads the
  nodes' logs (`diagnose`); and it added the previews and dashboard alarms (they never roll a
  deploy back) and the empty secrets and parameters of sign-in, mail and the GitHub App, each off
  until set. The fleet rolled onto `roll-cloud:480` with no canary, 3/3 healthy, every alarm OK.
  With the new alarm the preflight turns zone rebalancing back on (#1815), and deploys no longer
  wait out instances without a node or settle the canary first.
- **Swaps leave the system database no room** (2026-12-13, 82791e48b, after be099b2b4: the same
  failure twice). The swap went out (09:00 UTC); at 09:02 one node failed its health checks
  without logging a warning (code's p99 183 s at 09:03), ECS started a replacement, the watch saw a
  node gone and swapped back, and the build before couldn't start on a node (`exited with 1 before
  it served`). `diagnose`'s node warnings (#2625) say why that start failed: the replacement got
  `postgres 53300: remaining connection slots are reserved` (09:05:33). At the time, each process could hold
  seven connections. Six processes could fill all 42 available slots and leave no room for a
  replacement. Swap protocol 2 shares those seven across both processes on a node (see "Swaps").
  The connection error explains the failed replacement. The original health failure remains
  unconfirmed.
- **A node unhealthy after a swap** (2026-12-13, be099b2b4, issue #2620). It changed only roll
  apps (#2613; apps isn't among roll.sh's products), swapped (08:10 UTC), and then one node failed
  its health checks (healthy-nodes 2 of 3 from 08:11, code's p99 30 s at 08:14): ECS started a
  replacement, the watch saw a node gone and swapped back, and on that node (i-0805547a672eee79b)
  the build before `exited with 1 before it served`, so the rollback replaced its task (08:19).
  Neither is a task failure, so `explain` read no node's log and the cause isn't in the issue. It
  now prints every node's warnings and errors over the window, running or stopped since
  (#2625). roll code's slowness after #2614 is the code thread's.
- **Latency rollbacks were roll code's** (2026-12-13, b8ba8539a and ae7f642bf, issue #2612). Both
  swapped and were rolled back by `roll-cloud-latency` in the watch; "p99 latency by product"
  (#2581) named code both times (6.5 s from the swap's minute, then 17-23 s). Its GitHub webhook
  answered only once the work was done or 8 s passed, which held code's p99 over the 2 s line most
  hours since 2026-12-12; #2614 answers within 1 s (the inbox has every part persisted before it
  runs). 045ad4266, with it, deployed green at 07:33 and closed #2612. Both failures raised the
  issue (the first opened it, the second commented).
- **Private pages in Cloudflare's cache** (2026-12-13, SECURITY). Cloudflare proxies roll.sh and
  api.roll.sh, caches by file extension when the origin sends no Cache-Control, and keys on the
  URL, not cookies: `https://roll.sh/<owner>/<repo>/blob/main/app.js` came back `cf-cache-status:
  HIT` with `max-age=14400`, a dashboard page served from the edge to anyone. roll code's and the
  dashboard's answers now say what they are (#2592); `zones.json` adds a cache rule in roll.sh's
  zone, so nothing there is cached at the edge but roll.sh's hashed `/assets/` (`apply.mjs`
  converges it, after any rule it didn't make; #2593). Applying `zones.json` isn't part of
  the pipeline: `CLOUDFLARE_API_TOKEN=… node deploy/cloud/cloudflare/apply.mjs --dry-run --stack
  roll-cloud`, then without `--dry-run`, with a token that also has Cache Rules Edit, and AWS
  credentials for the stack's outputs (or `--origin-dns`). What's cached already goes with a purge
  of both hosts (the fleet's token, `roll-cloud/cloudflare-api-token`, has Cache Purge).
- **A latency alarm in a swap's watch** (2026-12-12, bfc2822aa, issue #2579). The swap went out
  (23:27 UTC) and `roll-cloud-latency` crossed 2000 ms from the minute it began (23:26, up to 4.5 s
  until 23:30), so it swapped back. No node stopped or failed, and the next deploy, b9290a0a5, with
  the same change in it, swapped and watched green at 23:50 and closed the issue: the change wasn't
  the cause. Which product's p99 it was isn't in the log: `explain` (a failure's issue, `diagnose`)
  now lists the products whose p99 passed `LATENCY_P99_MS` (2000), with those minutes. Letting
  scaling go after the rollback also hit `ConcurrentUpdateException` (an update a moment before
  still applying); it's tried three times now (#2581). The runs then building and deploying
  side by side (b9290a0a5's deploy, 11afe77d1's build) can't meet: the build and deploy jobs each
  have their own concurrency group, and a deploy's release pruning keeps the five newest releases,
  a fresh build's among them.
- **Two deploys into a failing node, and a red green one** (2026-12-11, issue #2486). 237c95e3e's
  swap saw `handoff-failures` (21:08, 21:09) and swapped back (one more at 21:11). From 21:17 one
  node (task 9fecb1bb, up since 17:09) answered in about 8 s, then failed its health checks; ECS
  replaced it (21:19) and killed it (21:24, rolld exit 137). Its instance had 46 MiB free at
  21:19, so e0efe7dee's swap couldn't start, and its canary (21:19) baked into `latency`, already
  breaching though not yet in ALARM when it began: CloudWatch trails a node going bad by minutes.
  `diagnose` couldn't say why at first: it dropped every JSON line, and the nodes log nothing else
  (#2491, then #2492 and #2493: a crashed node's warnings and errors over the window). They said:
  at 21:08:25 `handoff timed out waiting for requests in flight` on one repo, whose GitHub import
  (a large repository, failing on its pack since 19:18) ran under `while_owner`, which holds a
  handoff for the whole `handoff_timeout` (30 s), then counts it failed and cuts the work anyway:
  that's the handoff failure that failed 237c95e3e. At 21:18:16 the node's pools waited 30 s for
  a system-database connection: the 8 s answers and failed health checks (what held them isn't in
  its log; the healthy-node wait keeps a deploy from starting beside such a node). Imports (GitHub's and
  other hosts') now run under `while_owner_yielding`, which stops them as soon as their repo starts
  being handed off; the next owner imports again (#2495). Then ec062e0a2 swapped
  cleanly (21:56) but its "Close the failure issue" step failed on a GitHub GraphQL error
  ("Something went wrong"), turning a deploy that went out red. Now `diagnose` prints a crashed
  node's log events (not its access lines or metrics), a deploy waits until ECS counts every node
  HEALTHY (read now, not through an alarm), and `report.sh` retries GitHub four times; closing
  the issue never fails a deploy that went out (a warning, and the next green deploy closes it),
  and a create that errored is retried only if no issue appeared (#2491).
- **A build that hung after its push** (2026-12-10, ea4ccfec4, issue #2340). Its "Build and push"
  step pushed the fetch image at 18:04 UTC, then logged nothing until the step's 75-minute limit
  (19:17): the next call, making the build's release for swaps (`ensure_release`: export the
  image through BuildKit, upload rolld and the dashboard to S3), stopped answering. No call there
  had a limit of its own, and its output is kept quiet, so the log can't say which one; the next
  builds (bc7424ca5: 2 minutes for the step) made theirs in seconds as usual, and the two runs
  between were superseded. Now each of those calls, and the dashboard assets' export, has its own
  limit (`bounded`: 2 to 10 minutes, then it's stopped and named in the log): a stuck release
  costs minutes, and the push goes on, since the deploy makes a missing release itself (#2343).
- **One broken push ended a deploy** (2026-12-30, d6f1f2dea). The fleet's image was pushed; then the push
  of `roll-cloud-cache:dashboard-assets`, a second or two as a rule, took 201 s and ended with "The
  upload with id … does not exist" from ECR. It had one try and no limit. Now each push of an image
  has a limit and three tries in all, from BuildKit's cache (`build_image`, `BUILD_SECONDS`), and the
  sign-in to ECR and the upload of the assets to S3 are tried again too. One that fails for good
  still fails the deploy: the next images carry this build's assets from there.
- **A deploy and a stack update at once** (2026-12-10, 31692c858, issue #2309). The stack update
  for #2302 (agent37 removed) ran while 31692c858 swapped: it took the agent37 secret out of the
  task execution role and began rolling `rolld` onto its new revision (08:38 UTC). The swap's watch
  saw a node stop and rolled back, and the rollback put the old revision, `roll-cloud:574`, back
  over the stack's (08:42). That revision still names `roll-cloud/agent37-api-key`, which the role
  could no longer read (`AccessDeniedException` on GetSecretValue), so none of its new tasks could
  start, until ECS's circuit breaker went back to the three that already ran (08:51). Those keep
  serving 9e699967a, but no node of their revision can be replaced. Deploys had been paused for
  the update (`deploy.yml` disabled, b268b831d's waiting run cancelled at 08:36; the five before it
  were superseded), but 31692c858's deploy was already past its preflight. Now a rollback undoes only what its deploy
  put on the service (`$STATE.ours`), a deploy waits while the stack is `*_IN_PROGRESS`, and a
  deploy builds its revision from the family's newest one that differs from the tasks' in more
  than the image (the stack's), replacing the tasks instead of swapping (#2312). With #2312 on
  main and deploys back on (09:57 UTC), three merges in a row deployed on their own: 2e53c74a7
  (11:24), bed4cd24f (11:36) and 7ebd270d6 (12:55) swapped, and c372a240e between them (docs
  only, the same build) found it live. No swap found a newer revision of
  another shape, so the tasks run the stack's own revision, or the update was rolled back (its
  revision no longer ACTIVE): which one is for `deploy.sh status` with AWS credentials to say.
- **Swaps failed on a node still starting** (2026-12-10, bd29e8400 and 6b39ac01d, issue #2266):
  after b1d81992d's swap let scaling go (01:35 UTC), the service scaled out, and its new task was
  still PROVISIONING (no instance yet) when the next deploys began their swaps (01:44, 01:46).
  Listing the fleet's nodes passed that task's missing instance as `null` to
  DescribeContainerInstances ("instanceId length should be one of [32,36]"), so the swap found "no
  running nodes" and so did its rollback; every alarm stayed OK and the fleet kept serving
  b1d81992d. Now the node list leaves out a task without an instance, and a deploy waits before
  it starts until the service runs as many nodes as it wants (a scale-out finishing first, within
  `ALARM_WAIT`), since a swap holds scaling and counts the nodes until its watch ends (#2268).
- **Builds took 29 minutes whatever changed** (2026-12-09, 4b5ed8475): roll's other crates 7
  minutes, then 16.5 on rolld's link, thin LTO over the whole 1.7M-line binary, then 2.5 exporting
  the image and its cache. Now the `fleet` profile has no LTO, and `deploy.sh build` compiles rolld
  outside Docker with sccache, its objects in the stack's `BuildCacheBucket`, so a build compiles
  only the crates a commit changed and those depending on them; the image takes that binary
  (`rolld-prebuilt`). A commit that changes nothing the image is built from (docs, workflows) gets
  the last image that did (`inputs-<hash>` in ECR) and deploys nothing (`deploy.sh unchanged`).
  Needs the stack update that adds the bucket; until then `build` compiles without the cache.
- **Builds OOM-killed** (2026-12-01, 84c3d7624 and d84eac2af, issue #1561): rustc compiling
  rolld itself as one codegen unit (release's `codegen-units = 1`, thin LTO) outgrew the 16 GB
  arm64 runner and was SIGKILLed about 10 minutes into that crate (`ResourceExhausted`, exit 102);
  6c11aec8b squeezed through, 17.5 minutes on that one crate. The image now builds with the
  `fleet` profile (release with 16 codegen units, Cargo.toml), the build job adds 12 GB of swap,
  and the build prints its peak memory (`peak memory: … MiB`) so the headroom is visible (#1569).
  First build with it (f6f73a274): 9.6 GB peak against 16 GB plus 15 GB of swap, and it deployed.
  The next ten builds took 32-41 minutes at 9.1-10.4 GB peak, never reaching swap. The build step
  is now time-boxed at 75 minutes, so a stuck or swapping build fails and opens the issue instead
  of holding the queue (#1599). A merge that waits long is usually queued behind another
  deploy's alarm waits, not building.
  Twice a build was reported stuck that wasn't (72eec6ae8 on 2026-12-01, 3d4b7dcb1 on
  2026-12-02: 40 minutes, done 10:30 UTC, no swap): the step's start is UTC in the job's API, and
  reading it against a UTC+1 clock adds an hour. Check the age with
  `gh api repos/roll-sh/roll/actions/jobs/<job> -q '.steps[]|select(.name=="Build and push").started_at'`
  against `date -u` before cancelling one.
- **Still failing some deploys (2026-12-01):** after f6f73a274's roll an instance stayed without a
  node behind the load balancer for over an hour (ECS's zone rebalancing left us-east-1b empty), so
  the old tcp-resets alarm stayed in ALARM and 7f218311c gave up after its 60-minute wait. Waiting
  can't fix an instance that lingers that long: this needs the stack update (#1337).
- **Zone rebalancing (2026-12-02, #1673):** ECS rebalances rolld across zones on its own
  schedule, and the instance a rebalance brings up stands without a node for minutes. When that
  lands in a deploy's bake, the old tcp-resets alarm fails it (78932cc9d: rebalance 18:13, about
  970 resets a minute from 18:17), and when it lands just before, the preflight waits up to an
  hour (525f7aeae). The stack update fixes both.
  The same again on 2026-12-03 (39e813a0d, #1730): its preflight began 18 s after the previous
  roll ended, tcp-resets went to ALARM at 06:58 on that roll's leftovers, a rebalance at 07:12
  kept it there, and the 60-minute wait ran out at 07:58. The runs queued behind it weren't hung:
  each deploy waits for the one before it, and their builds run 32-45 minutes. **This needs the
  user's AWS sign-in: the stack update (#1337, #1366).**
  Twice more on 2026-12-04 (#1808): a rebalance at 06:43 kept tcp-resets in ALARM through
  531d79b47's 60-minute preflight wait, and one at 07:45 (a task started in us-east-1a, one
  stopped in 1b at 07:48) tripped it in 08d43db49's bake, rolled back at 07:55. So until the stack
  update the preflight turns the fleet's zone rebalancing off (`availabilityZoneRebalancing`
  `DISABLED`, which starts no deployment), and back on once the alarm leaves those health checks
  out (#1815). The cost: zones can stay uneven (two nodes in one) until the next roll places
  nodes by spread. `deploy.sh status` shows the setting. f5938ce65, from before it, failed the
  same way at 09:33 (#1818: a task stopped in us-east-1b "due to AZ Rebalancing" at 09:27). The
  first deploy with it, 889f39428, logged `zone rebalancing of rolld: DISABLED` at 10:31 and went
  live at 11:28 UTC, after 579ca5b3a (10:30, which closed #1818): two in a row on their own.
- **Cancelled runs are mostly superseded ones** (2026-12-04: 11 between 03:12 and 05:27 UTC,
  while 0de5e75b5, 0994fbcd0, 582cb5f8b and d2ce1b44a deployed on their own). A build or deploy
  job waiting in its concurrency group is replaced by a newer merge's ("Canceling since a higher
  priority waiting request for deploy-production exists"), never started, and the newest commit
  deploys: that's the batching, not a fault, and it opens no issue. A job cancelled while it ran
  (its timeout, or a person) does report, as "failed (cancelled while it ran …)" (#1802).
- **When a deploy fails,** the workflow opens the issue "Production deploys are failing" (label
  `deploy-failure`) with why, or comments on the oldest open one (looked up through the REST
  list, not search, whose index lagged into a duplicate: #1679). A green deploy closes it only if
  it contains every commit that failed there: builds and deploys are separate jobs, and #1561 was closed by an older commit's
  deploy finishing after newer builds had failed (#1569).

How to stand up, deploy, scale and tear down roll cloud: every product on one fleet of `rolld`
nodes in us-east-1, behind Cloudflare. The design is [docs/cloud/README.md](../../docs/cloud/README.md).

| file | what |
| --- | --- |
| `Dockerfile` | the fleet image: `rolld` (release, every product) and the dashboard's Node server; target `fetch`, roll's small image beside customer code in isolated tasks (`roll-fetch`) |
| `entrypoint.sh`, `health.sh` | the image's entrypoint (node id, zone and address from instance metadata) and health check |
| `aws/roll-cloud.yaml` | one CloudFormation stack: VPC, DynamoDB, S3, KMS, secrets, ECR, ECS on Graviton, NLB, alarms, GitHub OIDC |
| `deploy.sh` | build and push, swap (or canary, bake, roll), rollback |
| `cloudflare/zones.json`, `cloudflare/apply.mjs` | DNS records, zone settings and Worker routes for roll.sh and roll.site |
| `../../.github/workflows/deploy.yml` | runs `deploy.sh` on every merge to `main` |

## How it fits together

- Each EC2 instance runs one ECS task with two containers from the same image: `rolld` and
  `dashboard` (the dashboard on 127.0.0.1:3000; rolld proxies to it). Two containers, not one
  entrypoint for both: ECS restarts, logs and limits each process on its own, and a dashboard
  crash never stops the node. In each, `rolld supervise` holds the ports and runs the build the
  fleet serves, so a deploy swaps builds without replacing the task ("Swaps" below).
- The task uses host networking. The node owns the instance's ports, so two nodes never share an
  instance. That includes the canary.
- The NLB's targets are the instances. The instance group registers each one in all nine target
  groups. The health check (`GET :7070/healthz`) decides which instances get traffic: it's how the
  NLB learns that a node is stopping, before the node stops taking connections. The NLB puts its
  PROXY protocol header in front of these checks too, so the internal port skips one. Never swap
  the check for a TCP one: a stopping node still accepts, so the NLB sends to it until it's gone
  (that was so from launch day to 23 December 2026, and every replaced node dropped requests).
  `deploy.sh status` warns when a live check isn't the template's.
- Secrets come from Secrets Manager, sealed with the stack's KMS key. Nodes reach S3 and DynamoDB
  through free gateway endpoints. There is no NAT gateway: instances have public addresses, and
  their security group only admits the NLB and the other nodes.
- Customer code (roll.toml checks, previews, agent sandboxes) never runs on an instance: each run
  is a Fargate task in the same cluster, in three isolated subnets whose network ACL and security
  group keep it away from the nodes (nodes reach a preview on `PreviewPort`, nothing else gets
  in), with a task role that has no permissions and a public IP as its only way out. The
  templates are `<stack>-check`, `<stack>-preview` and, with a `SandboxImage`, `<stack>-sandbox`;
  rolld registers a copy per customer image. Their logs are in the `RunnerLogGroup` output.
  docs/cloud/README.md, "Isolated work".

## Stand it up from zero

You need the AWS CLI, Node 24, pnpm, Docker with buildx, and the GitHub CLI.

### 1. Domains and Cloudflare

1. roll.sh is already a Cloudflare zone. Buy roll.site, add it to the same Cloudflare account,
   and set its nameservers to Cloudflare's. Wait until the zone is active.
2. Make two API tokens (My Profile → API Tokens → Create Token → Custom):
   - **apply**: Zone Read, DNS Edit, Zone Settings Edit and Workers Routes Edit, on roll.sh and
     roll.site. You use it on your machine.
   - **rolld**: DNS Edit on roll.sh and roll.site, and SSL and Certificates Edit on roll.site.
     The nodes use it for ACME DNS-01 and for customers' own domains.
     It goes into Secrets Manager in step 3.

### 2. GitHub

1. Create the environment `production` (Settings → Environments). Under "Deployment branches and
   tags", allow only `main`.
2. Put the ref into the OIDC subject claim. The deploy role only trusts
   `repo:roll-sh/roll:environment:production:ref:refs/heads/main`:

   ```sh
   gh api -X PUT repos/roll-sh/roll/actions/oidc/customization/sub \
     -f 'include_claim_keys[]=repo' -f 'include_claim_keys[]=context' -f 'include_claim_keys[]=ref' \
     -F use_default=false
   ```

   The repository uses GitHub's immutable subjects, so the claim names it by id:
   `repo:roll-sh@343565064/roll@1422227286:environment:production:ref:refs/heads/main` (the stack's
   `GitHubRepo` default). `gh api repos/roll-sh/roll/actions/oidc/customization/sub` shows the
   prefix (`sub_claim_prefix`).

### 3. Create the stack

```sh
aws s3 mb s3://roll-cloud-templates-<account> --region us-east-1   # once: the template is over 51,200 bytes
aws cloudformation deploy --region us-east-1 --stack-name roll-cloud \
  --template-file deploy/cloud/aws/roll-cloud.yaml --capabilities CAPABILITY_NAMED_IAM \
  --s3-bucket roll-cloud-templates-<account> --s3-prefix roll-cloud
```

Every later `aws cloudformation deploy` of the stack takes the same `--s3-bucket` and
`--s3-prefix` (CloudFormation reads templates over 51,200 bytes from S3 only).

- The first create runs no nodes (`ImageTag` is `none`: the image repository is still empty).
  It makes the instances, the NLB and everything else.
- An AWS account holds one GitHub OIDC provider. If yours has one, add
  `--parameter-overrides GitHubOidcProviderArn=arn:aws:iam::<account>:oidc-provider/token.actions.githubusercontent.com`.
- Parameters are listed at the top of the template: instance types, Spot mix, node counts, alarm
  thresholds, Elastic IPs, and isolated work's `PreviewPort`, `ChecksOnSpot`, `ChecksWatched`
  (which files a check used, off unless `true`: docs/code/proofs.md), `PreviewsBrowser`
  (previews' screenshots from a browser task, off unless `true`: docs/previews.md, "Checks on the
  fleet"), `PreviewsClosedEgress` (a closed network for previews held to roll's products, off
  unless `true`, with `PreviewsMirrorDockerHubSecret` and `PreviewsMirrorGitHubSecret` for their
  images, logins of accounts that can see no private image: docs/previews.md, "Roll-only egress
  on the fleet") and `SandboxImage`
  (the agent sandbox image, `deploy/agent/Dockerfile` built for arm64 and pushed where Fargate can
  pull it, for a stack without roll's machines; empty runs no Fargate sandboxes), or
  `MachinesImage` for sandboxes on roll's machines instead: the same Dockerfile's image pinned by
  digest, once `roll-cloud/machines-api-key` holds a tenant API key (`MachinesUrl` is the service,
  `https://machines.roll.sh` by default; docs/code/agents.md, "Sandboxes"). `MachinesImage` is
  only the fallback: `.github/workflows/agent-image.yml` builds the image on every merge that
  changes it and publishes its digest to `releases/agent-image.json` in the data bucket, which the
  nodes read each minute, so a new image needs no stack update. roll CI on roll's machines is
  `CiActionsImage` (GitHub Actions jobs, docs/code/ci-actions.md) and `CiChecksImage` (roll's own
  checks, docs/code/ci-hosted.md), once `roll-cloud/ci-actions-api-key` and
  `roll-cloud/ci-checks-api-key` each hold the key of a tenant of their own; `CiActionsOwners` keeps
  the first to some owners while it's tried. The
  defaults are the testing size in docs/cloud/README.md, "Cost".
- roll code's GitHub App (docs/code/github-app.md) is off until `GitHubAppId` is set, with
  `GitHubAppSlug`: first put the App's private key (the PEM) in `roll-cloud/github-app-private-key`
  and its webhook secret in `roll-cloud/github-app-webhook-secret`. `GitHubAppClientId` turns on
  people's own GitHub authorization (picking and importing their own repositories; callback
  `https://api.<Domain>/v1/code/github/callback`) once `roll-cloud/github-app-client-secret` holds
  the App's client secret. `GET https://api.<Domain>/v1/code/github` then says `configured` and
  `user_auth`.
- roll's Slack app, Rollie (docs/code/chatops.md, "Rollie's manifest"), is off until
  `SlackClientId` is set: first put the app's client secret in `roll-cloud/slack-client-secret` and
  its signing secret in `roll-cloud/slack-signing-secret`. Its OAuth redirect is
  `https://api.<Domain>/v1/code/chat/slack/oauth` (the edge sets `ROLL_CODE_PUBLIC_URL` to
  `https://api.<Domain>`).
- Paid plans ([docs/billing.md](../../docs/billing.md#turning-it-on), "Turning it on") are off until
  `StripePricePro` is set: first put Stripe's restricted key in `roll-cloud/stripe-key` and the
  webhook's signing secret in `roll-cloud/stripe-webhook-secret`. `scripts/stripe-setup.mjs` makes
  the plans, the portal and the webhook at Stripe and prints the template's parameters.

Read the outputs:

```sh
aws cloudformation describe-stacks --region us-east-1 --stack-name roll-cloud --query 'Stacks[0].Outputs' --output table
```

Fill in the two secrets the stack can't generate. `deploy.sh` refuses to deploy until both are set.

```sh
aws secretsmanager put-secret-value --region us-east-1 --secret-id roll-cloud/cloudflare-api-token --secret-string '<the rolld token>'
aws secretsmanager put-secret-value --region us-east-1 --secret-id roll-cloud/system-database --secret-string 'postgres://…?sslmode=verify-full'
```

Until the system database runs on the fleet, `ROLL_SYSTEM_DATABASE` can be any Postgres 18 (RDS,
or another provider). The image trusts Amazon RDS's CA bundle.

The other secrets (cluster secret, `ROLL_SECRET_KEY`, `ROLL_ADMIN_TOKEN`, and
`ROLL_QUEUES_PASSWORD` for roll queues' `roll-admin` login) are generated. Read the admin token
with `aws secretsmanager get-secret-value --secret-id <arn>`. Keep `ROLL_SECRET_KEY`
safe: the stack keeps it when deleted, because the data in the bucket needs it.

In GitHub, set the `production` environment's variable `AWS_DEPLOY_ROLE_ARN` to the
`DeployRoleArn` output.

### 4. Cloudflare

1. Deploy the CDN Worker. Its secrets are listed in `apps/cdn-worker/wrangler.toml`.

   ```sh
   cd apps/cdn-worker
   pnpm exec wrangler secret put ROLL_CDN_ORIGIN_SECRET --env production   # and the others
   pnpm exec wrangler deploy --env production
   pnpm exec wrangler deploy --config clones.toml
   ```

   The second command deploys the separate clone Worker on
   `api.roll.sh/v1/code/clone-files/*`. It needs no secrets. Keep the zone's API
   cache bypass. The Worker uses a named cache and revalidates every hit with
   rolld. Without the Worker, downloads stream directly through the API.

2. Plan the zones. This reads Cloudflare and the stack's outputs and changes nothing:

   ```sh
   export CLOUDFLARE_API_TOKEN=<the apply token>
   node deploy/cloud/cloudflare/apply.mjs --dry-run --stack roll-cloud
   ```

   - `+`, `~` and `-` lines are what it would create, change and delete. It only changes or
     deletes records that carry its comment (`managed by roll: deploy/cloud/cloudflare (us-east-1)`).
   - `!` lines are conflicts: a record it didn't make is in the way (for example the current
     site at `roll.sh`). It never overwrites one. When you're ready to move that name to the
     fleet, delete the old record in Cloudflare, or add the comment to it to hand it over.
   - Zone settings (SSL Full (strict), Always Use HTTPS, TLS 1.2 at least, HSTS on roll.sh,
     authenticated origin pulls) apply to the whole zone. Check that anything else served from
     roll.sh has a valid certificate at its origin before you apply them.

3. Apply. It exits 1 if conflicts remain; run it again after you resolve them.

   ```sh
   node deploy/cloud/cloudflare/apply.mjs --stack roll-cloud
   ```

With Elastic IPs (the default), `origin.us-east-1.roll.sh` is three A records. Without them it's
a CNAME to the NLB. Every other name is a CNAME to it.

The region is one value: `region` in `zones.json` (the names that customers connect to directly,
such as `*.pg.us-east-1.roll.sh`), and the stack's own AWS region (`ROLL_EDGE_REGION` is
`AWS::Region`, so the hostnames always match the region that S3 clients sign with). For a second
region, create the stack there. Then copy `zones.json` with that `region`, keep only the records
whose names contain `{region}`, and drop `workerRoutes`. Apply the copy with `--file <copy>
--stack roll-cloud --region <region>`. Each file's comment names its region, so neither file
touches the other's records. The global names (`roll.sh`, `api.roll.sh`, `git.roll.sh`,
`*.roll.site`) stay in the first file.

#### Customers' own domains

They're Cloudflare for SaaS custom hostnames on roll.site's zone (docs/apps/README.md,
"Networking"). In this order:

1. `apply.mjs` has made `up.roll.site`, the fallback origin, and the cache and configuration rules
   for names outside roll.site. The apply token needs Cache Rules Edit, Config Rules Edit and SSL
   and Certificates Edit for that.
2. The rolld token has SSL and Certificates Edit on roll.site.
3. The stack's `AppsCustomDomains` is `true` (`ROLL_APPS_TLS=cloudflare`).

The first 100 custom hostnames are free, then each is $0.10 a month.

### 5. The first deploy

1. Push the first image. Either run the `deploy` workflow (Actions → deploy → Run workflow on
   `main`): it builds and pushes, then stops at "bootstrap the stack first". Or push from your
   machine (an arm64 machine builds much faster than an emulated build):

   ```sh
   deploy/cloud/deploy.sh push          # tags the image with the current commit
   ```

2. Start the nodes on that image. CloudFormation waits until every node is healthy.

   ```sh
   aws cloudformation deploy --region us-east-1 --stack-name roll-cloud \
     --template-file deploy/cloud/aws/roll-cloud.yaml --capabilities CAPABILITY_NAMED_IAM \
     --s3-bucket roll-cloud-templates-<account> --s3-prefix roll-cloud \
     --parameter-overrides ImageTag=$(git rev-parse HEAD)
   ```

3. Check it: `curl -sI https://roll.sh/`, `curl -s https://api.roll.sh/…`, and
   `deploy/cloud/deploy.sh status`.

From now on every merge to `main` deploys.

## Mail

Sign-in codes and invites go out through SES from the stack's domain (docs/accounts.md, "Mail").
The stack makes the domain an SES identity whether or not mail is on, so the slow parts can
finish first; mail itself turns on with `MailFrom`.

1. Put the records from the outputs in the domain's DNS (DNS only, not proxied):
   `MailDkimRecords` (three CNAMEs for Easy DKIM) and `MailFromRecords` (an MX and an SPF TXT on
   `mail.<Domain>`, the MAIL FROM domain bounces come back to). SES checks them by itself:
   `aws sesv2 get-email-identity --email-identity <Domain>` then says
   `VerifiedForSendingStatus: true` and `MailFromAttributes.MailFromDomainStatus: SUCCESS`.
2. A new AWS account's SES is in the sandbox: it sends only to verified addresses, 200 a day.
   Once the domain is verified, ask for production access (`aws sesv2 put-account-details`, mail
   type `TRANSACTIONAL`, or the SES console). AWS reviews the request by hand, usually within a
   day; `aws sesv2 get-account` reads its status.
3. Turn mail on with a stack update that sets `MailFrom` (e.g. `roll <noreply@roll.sh>`).

## Deploys

### Fleet builder

One reserved x86_64 VM polls the public GitHub main ref every five seconds.
It has no GitHub credentials, webhook or job queue. It fetches only main,
keeps Cargo's target directory across checkouts, compiles incrementally and builds the newest head,
publishing every build it finishes even when main has moved on: a deploy may
be waiting for it. It runs main's copy of its own scripts, so a change to them
reaches it with the next merge. The fleet profile builds
rolld and roll-fetch for arm64. Both must run under QEMU and require at most
trixie's glibc 2.41. BuildKit runs Vite natively beside the compiler and packages
the arm64 dependencies. It pushes `fetch-<sha>` before `<sha>`, then updates dashboard
asset history. The VM has no deployment permissions.

With the repository variable `FLEET_BUILDER=true`, a push to main races it
(`deploy.sh race_builder`): GitHub's runner starts building at once, and stops as soon as the
builder's image is in ECR. Nothing ever waits for the builder, so one that's down costs what
GitHub's own build costs and no more (the repository is public, so its runners are free). With
merges minutes apart the builder may skip a commit: a deploy then ships the newest later main
commit that has an image, which includes its own, and that commit's own run finds nothing to
deploy. If both push, the first immutable tag wins. Unset the variable to build on GitHub only,
and stop the VM as well (`builder/provision.sh stop`) to return all publication to Actions.

**Its size** (`builder/machine.json`: 10 vCPUs, 32 GB) is what the host can spare, not what the
build could use. roll machines places or wakes nothing on a host that was over 65% busy in the last
ten minutes, and the fleet has one 24-thread host: a 16-vCPU builder (tried 2026-12-22) kept every
sandbox and bot asleep with `no_capacity` for as long as it compiled. Raise it only with a host
of its own.

**When it's down.** Each deploy that compiles Rust also runs `builder/provision.sh ensure`: a
stopped or failed VM is started, and one that won't start is replaced by a new one (at most one
in six hours; its disk holds only caches). A builder that only waits for a host with room
is left to it. One that runs but published nothing while GitHub built the whole image is stopped,
unless it's compiling, and the next deploy starts it. If none of that works, an issue
labelled `fleet-builder` stays open until a deploy takes the builder's image again. The dead VM
stays two days for whoever looks into it, then a deploy deletes it.

**Its log** is in CloudWatch, `/roll-cloud/builder`, a stream a start: nobody can log in to it.

```sh
aws logs tail /roll-cloud/builder --since 1h --format short
```

**By hand** (Bash, jq, curl and the AWS CLI with profile `roll`): `builder/provision.sh create`
makes a new one, `reload <id>` puts this checkout's scripts on it, and `rotate <id>` gives it a
new push key and deletes the old one. The key pushes to roll-cloud and roll-cloud-cache and
writes that log, nothing else. It's kept in Secrets Manager (`roll-cloud/builder-push-key`), so
a deploy can make a new VM with it, and reaches a VM as the controller's sealed, write-only boot
environment, over HTTPS. The boot command writes it to a mode 0600 file and removes it from the
service environment. The compiler mounts that file read-only. Keep tracing off. No pull request
checkout or runner may share the VM or its Docker socket.

The pinned Alpine image in `builder/machine.json` includes the startup hook
machined uses for Docker. To rebuild that public base with crane, run
`AWS_PROFILE=roll AWS_REGION=us-east-1 bash deploy/cloud/builder/base.sh`
and update the digest. The hook verifies Docker's archive on the home disk.
That 128 GiB disk also holds Docker data, the compiler container, Cargo and
the checkout. The VM command restarts the compiler on exit. The loop clears
the target above 80 GiB or below 16 GiB free and prunes BuildKit to 16 GB
after publication. Containers use host networking inside this VM.

### Hosted build

The build job checks ECR before installing the Rust build tools. A matching image
can take another commit tag. When only the web side changed, `deploy.sh plan`
looks up the `rust-<key>` and `fetch-rust-<key>` tags on two existing images.
The key covers the Rust workspace, Cargo configuration, vendored code, compiler,
build flags, deploy script and workflow. Both immutable digests must resolve.
Otherwise the job builds with the fleet profile and sccache, then tags the images
for reuse. The tags expire with their images. A manual push never seeds this cache.

The dashboard's production dependencies are packaged in parallel with Vite.
They stay in their own image layer, so a route edit reuses them. The image
stores each client chunk once, alongside the chunks older tabs still need.
An alias for an existing image uses the original build's asset list and freshness date.
After the fleet image is pushed, the fetch image, swap release and dashboard assets
can be prepared in parallel. The deploy still requires the assets and retries a
missing release. Preflight checks up to four supplied secrets at once. It stops
if a required version is missing or unreadable. It uses the build IDs already
resolved from immutable images to find their release manifests. Supervisor reports
are read in parallel, up to eight at once.
Only one node switches at a time. Run `bash deploy/cloud/test-deploy.sh` for the
offline checks of build reuse, upload failures and swap ordering.

Every merge to `main` runs `.github/workflows/deploy.yml`. It runs one deploy at a time; a newer
merge waits. Once the image is pushed, a deploy is a swap when it can be (below: under a minute,
then five minutes of watching), and otherwise replaces the tasks. The job:

1. Builds the image for linux/arm64 on an arm64 runner and pushes it to ECR as `<commit sha>`,
   and roll's `fetch` image as `fetch-<commit sha>`. No layer cache: the runner is outside AWS,
   so a cache in ECR was paid for in downloads on every build (about 0.4 GiB a build, $64 in two
   weeks) to save a `pnpm install`; rolld is compiled before Docker, with sccache. The
   `roll-cloud-cache` repository keeps only the `dashboard-assets` image. Then it uploads the build's own dashboard assets to the data bucket under
   `dashboard/assets/`, with `dashboard/builds/<sha>` listing them, written last. While the
   build rolls, a node still on the older build serves a newer page's chunks from there (the
   dashboard server fetches the one object with the task role, cached for good only when found:
   `apps/dashboard/assets.mjs`); an image only carries older builds' assets. The deploy checks the
   list is there before the canary, and uploads it from the image in ECR if not (a tag deployed by
   hand, or one whose list is 25 days old: the bucket forgets `dashboard/` after 30 days).
2. **Swap**, when the nodes can: see "Swaps". Otherwise:
3. **Canary.** Registers a new task definition revision with the new image and scales
   `rolld-canary` to 1. The capacity provider adds an instance for it. One node of the new version
   joins the fleet and takes its share.
4. **Bake.** Waits 10 minutes. The deploy fails if any of the stack's deploy alarms goes to ALARM
   (`DeployAlarms` output) or the canary stops.
5. **Roll.** Updates `rolld` to the new revision. MinimumHealthyPercent is 100 and
   MaximumPercent allows exactly one extra node (`deploy.sh` computes it for the current count). So
   ECS starts one new node, waits until it's healthy, stops one old node, and repeats. The extra
   node needs an instance of its own; the capacity provider adds one and removes it afterwards.
   The ECS circuit breaker and the alarms roll this step back by themselves.
6. Scales the canary to 0.

Any failure, or a cancelled job, puts the previous revision (and the build its nodes served) back
on `rolld` and scales the canary to 0.

By hand, with credentials for the stack:

```sh
deploy/cloud/deploy.sh push <sha>       # build and push (skipped if the tag exists), then its dashboard assets
deploy/cloud/deploy.sh deploy <sha>     # swap (or canary, bake, roll)
deploy/cloud/deploy.sh rollback         # put back what the last deploy replaced
deploy/cloud/deploy.sh current          # the tag of the fleet's image (ImageTag for stack updates)
deploy/cloud/deploy.sh status
deploy/cloud/deploy.sh diagnose 72     # read only: why deploys of the last 72 hours failed
```

`diagnose` prints each deploy alarm's state and reason, the minutes in which its metric breached
its threshold, 5xx answers by product, the services' last events and the stopped nodes' reasons.
It needs only the deploy role's rights, so it also runs from GitHub: Actions → deploy → Run
workflow on `main` with `diagnose` checked. A failed deploy prints the same, from its own start,
before it rolls back.
It also lists the requests that took over the latency alarm's limit by route (patterns only: these
logs are public), the most time spent first.

`BAKE_SECONDS` changes the bake. To go back to an older build through the same canary, run the
workflow by hand with that commit's tag.

### Swaps

Replacing tasks took about 22 minutes for three nodes (3 for the canary, 10.5 baking, 4.5 waiting
for the capacity provider's spare instance, then a minute a node). A swap keeps the tasks:

1. `deploy.sh push` takes the new image's `rolld` and dashboard from ECR into the bucket as
   `releases/<sha>/` (a manifest with their sha256s, written last), so a deploy starts with them
   there. `deploy.sh deploy` holds the service's scaling still and writes `fleet/release.json`:
   `{"image": <the tasks' image>, "serve": <what serves>, "next": <sha>, "id": …}`.
2. In both containers, `rolld supervise` (crates/rolld/src/supervise.rs) holds the ports for good
   and runs the build as its child, the sockets inherited. It fetches `next` in the background
   (checked against the manifest), and starts it beside the one serving, on the same sockets, in a
   slot of its own (rolld: its own home, node id `<instance>-b` and cluster port 7071 to 7073),
   **held**: it joins the cluster held (a member no node places a key on, owning nothing) and
   accepts no shared traffic. Its cluster port listens from its first moment, so a forward to it is
   never refused. The dashboard's server renders the pages most visits begin with before it says
   it's ready (20 s at most), so their code isn't loaded under its first visitors. A spare (staged,
   or handing over) has a higher OOM score than the process
   serving, so the kernel kills it first. Each node reports to
   `fleet/nodes/<instance>/<component>.json`, naming the record (`id`) and its ECS task; a node whose
   reports never name its task (no task metadata) is replaced, not swapped.
3. Once every node has it ready, the nodes switch one at a time: the record's `nodes` names the
   next node, whose new process takes keys and connections (SIGHUP), says so, and only then the
   old one stops accepting and hands its leases over as on SIGTERM (new owners load from object
   storage, as on any handoff). It still answers on the HTTP connections it took, each closing with
   its answer, and closes the silent ones after 10 s (`roll_edge::drain::HANDOVER_LINGER`): their
   request may be on the way. What it was asked to do (any request but a `GET` or `HEAD`), and an
   answer under way, it finishes within 30 s of the switch (`roll_edge::drain::Asked`; not an event
   stream or a WebSocket). One that crosses such a close gets no answer and is logged ("a
   request came on a connection just closed"). The old dashboard server keeps its connections (the
   edge may reuse an idle one), answers on them with `Connection: close`, and exits once they're
   gone (40 s at most). The sockets stay open in the supervisor throughout, so nothing is refused
   or reset. `deploy.sh` moves on once that node's old processes are gone (its leases moved), then
   waits `FLIP_GAP` (5 s): Kafka, CQL, AMQP and MQTT clients of one node reconnect and its keys
   move before the next node's do, as in a roll, but in seconds.
4. `deploy.sh` watches alarms and task ARNs for `WATCH_SECONDS` (300). It describes the previous
   tasks as well as the current ones, so even a replacement between polls has a stop reason.
   Health-check failures, crashes, unknown stops and alarms roll back. An operator stop, Spot
   interruption, termination notice or scheduler drain, rebalance or scaling event gives ECS up
   to `SWAP_TIMEOUT` (300 s) to restore healthy capacity. The watch checks alarms throughout
   recovery and verifies the supervisors serve the build before releasing scaling.
5. On failure, every node that switched starts the previous build from disk, held beside the new
   one. Rollback skips the memory check. Nodes switch back one at a time, `ROLLBACK_GAP` (2 s)
   apart. Past `ROLLBACK_STAGE_TIMEOUT` (60 s), each remaining node switches back once ready.
   A node still handing over waits for the old process to exit before starting another. A deploy
   given up before any switch drops the held builds and restores the original connection budget.

**Database handoff.** The first deploy from protocol 1 to 2 replaces tasks so every supervisor
and child understands the shared budget. From then on a node with `SystemDbConnections=7` keeps
four connections for the serving process and lends three to the incoming one. Before the new
process opens a session it requests its share under the supervisor's `swap/` directory. The old
process lowers its cap, closes idle sessions and waits for excess leases and their drivers to
finish before releasing the file lock. The survivor reclaims the other share on process exit,
including a cancelled start, crash or rollback. The overlap ends on each node before the watch.

Three nodes therefore have a ceiling of 21 direct sessions during a swap. Size for
`(MaxNodes + 2) × SystemDbConnections` for the separate canary and task replacement path.
See [the system database](../../docs/cloud/README.md#shared-state-the-system-database) for
the split. To exercise it on an **empty disposable** Postgres 18 database, run
`ROLL_SWAP_TEST_DATABASE='postgres://…/swap?sslmode=disable' cargo test -p rolld --test swap three_swapping -- --ignored --nocapture`.
The test starts three supervisors with the fleet product list and in-memory membership, stages
three more processes, blocks repository listings while probing health and another control read,
then flips the nodes in sequence.

A build is named by the commit its image was built from (`ROLL_COMMIT`, which `/v1/info`
reports), not the tag: a commit that changed nothing the image is built from gets the last
image's tag too, and swapping to it is a no-op.

The build that runs only ever comes from roll's own image: the deploy role alone may write
`releases/` and `fleet/release.json` (the bucket's policy denies the nodes' role), every node checks
each file against its manifest when it fetches it, and again before every start against the
hashes it holds in memory, never a copy on disk (a dashboard's unpacked tree too). The dashboard's
`/data` is its own container's volume, not rolld's cache. A supervisor ignores a record for another
image, but for the slow path's `before` (what the image before serves, for its tasks still running
or started meanwhile). A node whose record names a build for its image that it can't fetch, or
that can't read the record, exits and ECS starts it again: it never serves the image's own build
when the fleet has moved on.

The tasks' image stays pullable however many deploys swap on top of it: `deploy.sh` tags it
`live-<tag>` (and the revision a rollback goes back to, and the stack's `fetch-<ImageTag>`), which
the repository's lifecycle policy never expires, and takes the tag off images the fleet no longer
needs. On a stack from before that rule, a deploy replaces tasks once the tasks' image is 25 images
old.

**A crash.** When the process serving dies after at least `ROLL_SWAP_RESTART_AFTER` seconds (600)
and no swap is under way, its supervisor starts the same build again in another slot, on the
sockets that stayed open: a few seconds, in which new connections wait instead of failing. Before,
the task stopped and ECS took about 40 s to bring the node back, long enough on 23 December 2026
for one repeated request to kill all three nodes before the first was back. A process that dies
sooner still stops its task, so a build that crashes is rolled back as in step 4. Either way it's
mailed (["Alerts"](#alerts)). `supervise` itself only changes when tasks are replaced.

A deploy replaces the tasks instead when the new image's base differs from the tasks' (OS
packages, node, `entrypoint.sh`, `health.sh`, the image's environment), when its swap protocol
does (`supervise::PROTOCOL`), when a node hasn't the memory for a second process (`ROLL_SWAP_MIN_MEMORY_MB`,
and at least what the serving one holds without its program's file, and 64 MB more, of what's free under the
container's limit or on the instance), when scaling can't be held, with `SWAP=never`, or on a stack from before swaps. Changes
to the task definition or the stack go through stack updates, as before. `deploy.sh status` shows
what each node serves and stages, and `GET /v1/info` the commit. `deploy.sh rollback` with nothing
recorded only puts back a record a deploy left half-done.

Swaps start once the stack is updated to a template that has them (`ROLL_SWAP_SOURCE` in the task
definition, the slot ports in the security group, the bucket policy, the live- rule and the deploy
role's rights), with `ImageTag` an image that has the supervisor. That update replaces the tasks
once.

### Stack updates

The pipeline registers task definition revisions outside CloudFormation. When you update the
stack, pause deploys first (`gh workflow disable deploy.yml`, and let a deploy already running
finish; turn them back on after), and pass the tag that is running, or CloudFormation deploys the tag it last knew:

```sh
aws cloudformation deploy --region us-east-1 --stack-name roll-cloud \
  --template-file deploy/cloud/aws/roll-cloud.yaml --capabilities CAPABILITY_NAMED_IAM \
  --s3-bucket roll-cloud-templates-<account> --s3-prefix roll-cloud \
  --parameter-overrides ImageTag=$(deploy/cloud/deploy.sh current) [Name=Value …]
```

**First see what the update brings**: everything that main's template has and the live one hasn't,
whoever wrote it and whenever ("Deploy status" lists what is known to wait). This only reads:

```sh
aws cloudformation get-template --region us-east-1 --stack-name roll-cloud --template-stage Original \
  --query TemplateBody --output text > live.yaml
diff live.yaml deploy/cloud/aws/roll-cloud.yaml
```

To bring one change alone, add it to `live.yaml` and pass that as `--template-file`. Say so in
"Deploy status" then, for the rest goes on waiting.

Parameters you don't name keep their values. A change to the task definition (environment,
sizes) rolls the fleet one node at a time, like a deploy, but without a canary. The isolated-work
templates take their `fetch` image from `ImageTag` too, so a stack update moves them to the
running tag's `fetch-<tag>`; deploys don't touch them. A deploy waits while the stack is
updating, its rollback never puts back a revision over one it didn't set (the stack's), and the
next deploy builds from the stack's newest revision when the tasks still run an older one, so a
stack update's change reaches the nodes even if a deploy got in its way.

## Scaling

- Nodes: service auto scaling keeps between `Nodes` (the floor, one per zone) and `MaxNodes`. It
  scales out on CPU (60%), memory (75%) and NLB flows per node (`ConnectionsPerNode`), and with
  roll sqlite or roll mysql on for how long they had no memory to give away (docs/databases/README.md,
  "More than three nodes hold"). Scale-in waits 10 minutes.
- Instances follow the nodes: the ECS capacity provider adds and removes them. Keep
  `MaxInstances` at least `MaxNodes + 2`: a deploy needs a spare instance, and so does the canary. An
  update after which no node fits today's instances (a larger `NodeMemory`) needs `2 × MaxNodes`: empty
  ones go only once no node waits for an instance.
- Every instance is on-demand by default: `OnDemandInstances` (3, one per zone) and
  `OnDemandAbovePercent` (100) for deploy spares, the canary and scale-out. Spot can run out in a
  zone: on the first deploy it left one zone empty and a deploy's spare unlaunchable. Lower
  either to save money once losing a zone's capacity for a while is acceptable.
- `InstanceType`, `InstanceType2` and `InstanceType3` (t4g.medium, c6g.large, c7g.large: same
  size) are tried in order, so one type running out in a zone doesn't stop a launch.
- A stopping node drains: it fails its health check, the NLB takes it out within about 25 s while it
  goes on serving for 40 s, then it hands its leases over and exits, within 120 s. Spot's two-minute notice, scale-in and instance
  refreshes all drain the node first (ECS managed draining).
- New ECS-optimized AMIs: update the stack (the launch template reads the latest AMI from SSM),
  then replace instances gradually:

  ```sh
  aws autoscaling start-instance-refresh --region us-east-1 --auto-scaling-group-name <group> \
    --preferences '{"MinHealthyPercentage": 100, "MaxHealthyPercentage": 200, "ScaleInProtectedInstances": "Refresh"}'
  ```

  ECS protects every instance that has a node, and without the last preference the refresh waits an hour for that to end, and fails.

## Alarms

| alarm | fires when | rolls a deploy back |
| --- | --- | --- |
| `roll-cloud-healthy-nodes` | fewer healthy nodes behind the NLB than `Nodes`, for 3 minutes | fails the bake |
| `roll-cloud-tcp-resets` | more than `ResetsPerMinute` resets from nodes and the NLB, in 3 of 5 minutes, beyond the health checks of instances without a node (`HealthCheckResetsPerHost` for each unhealthy one) | yes |
| `roll-cloud-task-failures` | a node's task stopped: it crashed soon after its start, failed to start or failed its health checks, in the last 5 minutes | yes |
| `roll-cloud-errors` | more than `ErrorsPerMinute` HTTP 5xx answers, in 3 of 5 minutes | yes |
| `roll-cloud-latency` | the slowest p99 time to the response head of code, postgres, redis, storage, nosql or tasks above `LatencyP99Ms`, in 3 of 5 minutes. Waiting for somebody's sandbox to answer isn't in it (`logs.rs`, `route_product`) | yes, for 3 slow minutes since the switch |
| `roll-cloud-handoff-failures` | a lease handoff failed (timed out with requests in flight, its release not written, or left by a drain), in the last 5 minutes | yes |
| `roll-cloud-lease-takeovers` | a node took over leases their holder never released (it died or lost DynamoDB), in the last 5 minutes | yes |
| `roll-cloud-preview-converge-failures` | over half of roll previews' converges failed, with at least 10 in each of three 5-minute periods (one project's broken `roll.toml` fails only its own) | no |
| `roll-cloud-preview-screenshot-failures` | over half of roll previews' screenshots failed, with at least 4 in each of three 5-minute periods | no |
| `roll-cloud-dashboard-errors` | browsers reported more than `DashboardErrorsPer5Min` broken dashboard pages in each of two 5-minute periods (the dashboard server's `dashboard_client_error` lines) | no |
| `roll-cloud-dashboard-stale-chunks` | more than `DashboardStaleErrorsPer5Min` reports in 5 minutes of a replaced build's chunk failing after the tab's reload (`stale`): look at the assets path (apps/dashboard/assets.mjs) | no |

The bake watches every alarm in the `DeployAlarms` output; ECS rolls a deploy back on all but
`healthy-nodes`. The request and lease metrics come from rolld's JSON logs as Embedded Metric
Format records (docs/cloud/README.md, "Logs" and "Metrics"), and the error-log count from a
metric filter. Logs are in the `/roll-cloud/nodes` log group for 30 days. A shell on a node: `aws ssm start-session
--target <instance id>`; there is no SSH.

### Alerts

The alarms above only roll deploys back. `aws/roll-alerts.yaml` is the stack that tells people, by
mail through an SNS topic whose subscriptions are confirmed already (`TopicArn`):

| alarm | mails when |
| --- | --- |
| `roll-cloud-site-down`, `roll-cloud-api-down` | `https://roll.sh/` or `https://api.roll.sh/v1/info` fails from outside AWS (Route 53's checkers, every 30 s) |
| `roll-cloud-crashes` | rolld or the dashboard's server died while serving, whether or not its task stopped |
| `roll-cloud-bodies-busy` | the gate answered more than 10 requests with 503 `busy` in five minutes, as much was being read already (docs/permissions.md, "What the gate reads of a body") |
| `roll-cloud-fleet` | `healthy-nodes`, `task-failures` or `errors` is in ALARM |

`latency` isn't mailed: it goes off by itself. The stack is its own, so a change to it never touches
the fleet:

```sh
aws cloudformation deploy --stack-name roll-alerts --template-file deploy/cloud/aws/roll-alerts.yaml \
  --parameter-overrides TopicArn=<topic>
```

On 22 December 2026 three alarms fired for the crash that took roll.sh down a day later, and nobody
was told. A crash on one node is mailed because the next request may repeat it on another.

## Check the files locally

```sh
cfn-lint deploy/cloud/aws/roll-cloud.yaml
node --test deploy/cloud/cloudflare/test.mjs     # apply.mjs against a fake Cloudflare API
shellcheck deploy/cloud/*.sh
docker run --rm -v "$PWD:/repo" -w /repo rhysd/actionlint .github/workflows/deploy.yml
docker build -f deploy/cloud/Dockerfile --build-arg PROFILE=dev -t roll-cloud-test .
```

## Tear down

1. Remove the Cloudflare records the script made. Run it with a zones file that lists no records:

   ```sh
   echo '{"comment": "managed by roll: deploy/cloud/cloudflare (us-east-1)", "zones": {"roll.sh": {}, "roll.site": {}}}' >/tmp/empty.json
   node deploy/cloud/cloudflare/apply.mjs --file /tmp/empty.json
   ```

   Worker routes and zone settings stay. Remove the Worker with `pnpm exec wrangler delete --env production`.
2. Delete the stack: `aws cloudformation delete-stack --region us-east-1 --stack-name roll-cloud`.
   The image repositories are emptied and deleted with it. Instances are protected from scale-in
   while they run a node; if the delete waits on the instance group, remove the protection:
   `aws autoscaling set-instance-protection --no-protected-from-scale-in --auto-scaling-group-name <group> --instance-ids …`.
3. The stack keeps what holds data: the data bucket (`roll-cloud-data-<account>`), the KMS key and
   the `ROLL_SECRET_KEY` secret. It keeps the cluster table (`roll-cluster`) with them: the data
   refuses owners whose lease epochs are lower than the last ones ("The cluster table", below). To
   delete the data for good, empty the bucket (every version), delete it, delete the secret and the
   table (`aws dynamodb update-table --table-name roll-cluster --no-deletion-protection-enabled`
   first), and schedule the key's deletion. That can't be undone. A new stack can't be made while a
   table of that name is there: import it, or delete it with the data.

### The cluster table

Every lease has a number, its epoch: one more than before with each new holder, or the time in ms
if that's higher. Roll queues, roll apps and roll code's prepared checkouts store it and refuse a
lower one, so that an earlier owner can't write any more.

**First stop all nodes,** whether the table is made anew or restored. One that still runs goes on
with its leases until they run out, or longer, while another takes them from the new table.
Without the table no node can renew its leases anyway. Suspend the scaling of `rolld`, or it
starts nodes again, then set `rolld` and `rolld-canary` to 0 tasks.

- **Lost:** make an empty one. The numbers begin at the time, which is higher than all before, so
  nothing has to be restored. The stack doesn't notice that a table is gone, so make it as the
  stack does:

  ```sh
  aws dynamodb create-table --table-name roll-cluster --billing-mode PAY_PER_REQUEST \
    --deletion-protection-enabled \
    --attribute-definitions AttributeName=pk,AttributeType=S AttributeName=sk,AttributeType=S \
    --key-schema AttributeName=pk,KeyType=HASH AttributeName=sk,KeyType=RANGE
  aws dynamodb wait table-exists --table-name roll-cluster
  aws dynamodb update-continuous-backups --table-name roll-cluster \
    --point-in-time-recovery-specification PointInTimeRecoveryEnabled=true
  ```

- **Restoring it all the same:** a restore always makes a new table, and the stack and the nodes'
  rights know only the name `roll-cluster`. Restore under another name, delete the old one (its
  deletion protection off first), back the copy up and restore that as `roll-cluster`. Then turn
  on point-in-time recovery, which a restore doesn't bring along, and look whether deletion
  protection is on.
- **Rolling back to a version from before this rule,** on the same table, is harmless for a lease
  that has a record there: its nodes add one to the number they find. But one that was given up
  and is taken again begins at 1, far below what's stored, and never gets there by counting:
  prepared checkouts of repositories that were idle aren't made any more. So go forward again
  soon.
- **Never make the table anew, or restore a copy, with such a version.** Its nodes begin at 1, or
  at the copy's numbers, and the data refuses them for good. Then only the newer version helps.
