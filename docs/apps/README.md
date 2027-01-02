# roll apps: run your own code

roll apps hosts the user's own code next to their roll databases: a **service** in a workspace
project, built from a roll code repo (deploys on push), a GitHub repo mirrored into roll code, a
Dockerfile, a public image, or an auto-detected build. HTTP services **scale to zero, wake on the
first request, and cost nothing while idle**. Workers stay up, cron jobs run on a schedule, and
every deployment is immutable with instant rollback.

New to roll apps? [Getting started](getting-started.md) is a first deploy in steps. [Moving from
another platform](moving-from.md) maps Heroku, Railway, Render, Fly.io and Vercel onto roll apps.

- Code: `crates/apps-build` (source detection and build plans; no I/O but reading the tree),
  `crates/apps-control` (the store, deploy queue, runtimes, the waking proxy, logs, metrics,
  metering, `/v1/apps`), mounted by `crates/rolld/src/apps.rs`.
- Contract: [http-api.md](http-api.md), with `apps/dashboard/src/lib/apps-api.ts`. Change both
  together.
- CLI: `roll up`, `roll deploy`, `roll logs`, `roll domains`, `roll apps …` (`crates/roll-cli/src/apps.rs`).
- Dashboard: services on the project canvas (`/dashboard/projects/$id`) and a service's page over it
  (`/dashboard/open/service/$id` finds the canvas it's on; `components/resource/service/`): its overview,
  deployments, a template database's data, logs, numbers, alerts, variables, jobs, shell, domains and settings.

```
  browser / curl ──▶ <slug>.up.roll.site, custom domains
                          │
                    rolld (any node) ─ edge: Host → service ─┐
                          │                                   │ dispatch to the owner of
                          ▼                                   │ apps:service:<id>
               the service's owner node ◀────────────────────┘
               ├─ the waking proxy: queue the request, wake an instance, forward
               ├─ the deploy queue: build → image → roll out → health check → switch
               ├─ the autoscaler: concurrency per instance → instance count (min..max)
               └─ the meter: CPU-seconds, GB-seconds, requests, egress, cold starts
                          │
               Runtime: Docker on this host (one node, development)
                        Fargate tasks, CodeBuild builds (ROLL_APPS_RUNTIME=fargate; no customer
                        code on a node)
```

## What we learned from the others

| platform | what it gets right | what we take |
| --- | --- | --- |
| Railway | the project canvas; services, variables and private networking per project; environments (production, staging, PR envs) that copy a project; Railpack auto-detection; a deploy per push, rollback to any deployment; usage billing per second of real CPU and memory | the whole model: a service is a card on the project canvas, deploys per environment, variables per service and environment, `${{ postgres.DATABASE_URL }}`-style links, `railway up` as `roll up` |
| Render | blueprints, preview environments per PR, health-checked zero-downtime deploys, cron jobs as a service type | service types `web`, `worker`, `cron`; a health check gates every switch |
| Fly.io | Firecracker machines that **suspend** (memory snapshot) and resume in a few hundred ms; the proxy starts machines on request (`auto_start_machines`) and stops them when idle | the waking proxy and the tiered idle states: running → suspended → stopped |
| Cloud Run | request-based autoscaling on concurrency per instance, scale to zero, per-100 ms billing, startup CPU boost, min instances to avoid cold starts | concurrency target as the scaling signal; min/max instances; billing only while serving |
| Knative | the activator: requests for a scaled-to-zero revision are held in a buffer while the autoscaler brings a pod up; revisions are immutable | the owner's proxy is the activator; deployments are immutable revisions |
| Vercel | immutable deployments with their own URLs, instant rollback by moving the alias | every deployment keeps its image; rollback moves the environment's pointer, nothing rebuilds |
| Koyeb, Northflank | scale-to-zero on microVMs, BYO cloud, build + deploy pipelines with logs streamed live | build logs streamed as they happen; a deploy queue per service and environment |

## Decisions

### A service, an environment, a deployment

- **Service** (`svc_…`): what to run and how. It belongs to one workspace project and is a
  resource kind on its canvas (`service`, docs/workspace.md). Source, build settings, run
  settings (type, port, start command, scaling, resources, health check, volume) live on the
  service and apply to every environment.
- **Environment**: a name (`production`, `staging`, `development`, a custom one, a preview's
  `pr-42`). A service runs in an environment once it has been deployed there. Per environment:
  the branch that deploys on push, the variables, the active deployment, the domains, and the
  instances. This is Railway's model and roll secrets' (feature/roll-secrets): a service deploys
  into one of the project's environments and that environment's secrets are injected.
- **Deployment** (`dep_…`): an immutable record of one rollout: the source revision, the image
  it built (by digest), and a frozen copy of the service's settings and the variable names. A
  rollback deploys an older deployment's image and settings again, without building: it is a
  new deployment whose `rollback_of` names the old one, so history only grows. The volume is
  the exception: it's the service's as it is now (its data lives there), so rolling back past the
  volume's addition keeps it mounted (`a_rollback_restores_its_deployments_variables`). A rollback holds
  the environment's deploys (Vercel's Instant Rollback; `Environment.held_after`): a push, a CI
  wait whose checks pass, a deploy hook (409) and a moved tag aren't put live, each said in the
  environment's log, so the next merge doesn't put back what was just rolled away from. A person's
  deploy, redeploy or promotion lifts it, as does letting pushes deploy again (`PUT …/environments/{env}
  {held: false}`, `roll apps env --resume-deploys`, the Overview's "Let pushes deploy"). A secrets redeploy still
  runs: it's the live image again, with new values. A crash loop's rollback holds too.
  `a_rollback_holds_the_next_push_until_deploys_resume`.

### Builds

- **How long a build may take**: the node's limit (`ROLL_APPS_BUILD_TIMEOUT`, in minutes, 30 by
  default), or the service's own `build.timeout_s` (Settings' "Give up after", `roll apps set
  --build-timeout 1800`; Render's, Cloud Build's) from a minute to six hours, held to the node's
  (the build log says when it is). A build past it fails as `the build took longer than N
  minutes`.
- **A roll code repo's submodules** (Vercel's, Netlify's, Render's): left out (empty directories)
  unless `build.submodules: true`, as a Git URL service's are. Then each one `.gitmodules` names
  that the tree has a gitlink at is written at its path, at the commit the gitlink pins, two
  levels deep and 32 at most (`crates/apps-control/src/submodules.rs`). A relative URL resolves
  as git reads it (`../lib.git` beside the repo); one on roll code's own Git address is a roll
  code repo, built from roll code with the hostile-tree rules if it's public, or if it's private
  and the service's `build.submodule_repos` names it (`roll apps set --submodule-repos
  acme/lib`). The catalogue lends read on each name, so a token can only name what it can read,
  and a writer to the service's repo can't build a repo it can't read into its code by pinning
  it. Any other private one fails the build: "acme/lib isn't public; name it in
  build.submodule_repos". A URL anywhere else is fetched from its public address with no login,
  as a Git URL service's submodule is
  (`api.rs::a_repos_submodules_come_from_roll_code_and_from_elsewhere`). A roll code repo's Git
  LFS pointers stay text: roll code has no LFS server yet.
- **Auto-detect** (`crates/apps-build`): Railpack/Nixpacks-style providers read the tree and
  produce a **plan**: a base image, install, build and start commands, the port, and the
  Dockerfile they make. Providers, in order: Dockerfile (when one exists, it wins), Node (npm,
  pnpm, yarn, bun; Next, Remix, Astro, Vite, Nuxt, SvelteKit), Python (uv, poetry, pip; Django,
  FastAPI, Flask), Go, Rust, Ruby (Rails, Rack), PHP (Laravel, plain), Java (Maven, Gradle;
  Spring Boot), static sites (an `index.html`, or a framework build's output dir served by a
  tiny static server). The generated Dockerfile is shown in the UI and in the build log, so a
  build is never magic, and the service settings or `roll.toml` `[app]` can override any
  command. A multi-stage Dockerfile whose last stage isn't what runs is built at its stage with
  `build.target` (`--target`, a stage's name and never a flag; the tree's own Dockerfile only;
  Fly's `build.target`, Render's Docker target; `docker.rs::generated_node_python_and_go_images_build_and_answer`).
- **Base images** (`apps_build::check_base`): every image a build pulls (a Dockerfile's `FROM`s,
  `COPY --from=<image>`, `RUN --mount=…,from=<image>` and its `# syntax=` frontend, plus
  `builder_image` and `run_image`) comes from a public registry, as `source.image` does: never one
  at a private or loopback address (the daemon fetches it and says what answered), and never one
  of roll apps' own images (`roll-apps-…`, another service's build, which a build without
  `--pull` takes from the daemon's local tags). A setting is refused with a 400; a Dockerfile's
  fails the build before it runs. A name made of a build argument (`FROM $BASE`) is only known
  as the build runs, so it gets past this check. `api.rs::a_buildpacks_service_builds_with_the_lifecycle`.
- **Fetched by the build** (`apps_build::check_fetches`): BuildKit fetches an `ADD <url>` itself,
  from the build server's network rather than the build's, so it could reach the host's loopback,
  private addresses and the cloud's metadata service, outside the environment's egress rules. Every
  Dockerfile roll builds (the tree's own, generated ones and buildpacks', on every builder) fails
  before it runs when an `ADD` (or `ONBUILD ADD`) has a URL source (`http://`, `https://`, `git://`,
  `ssh://`, `git@host:repo`, anything with `://`, with `--checksum` or in the JSON form) or a source
  made of a variable (a build argument can make it a URL). Download it in a `RUN` step instead
  (`RUN curl -fsSLo <file> <url>`), which runs on the build's own network under the environment's
  egress rules, and `COPY` a file of the tree. `ADD` of the tree's files and archives and of a
  heredoc stays. A custom frontend (`# syntax=` other than `docker/dockerfile`) can fetch anything
  the same way, so it's refused too. `api.rs::a_buildpacks_service_builds_with_the_lifecycle`.
  This check reads only the Dockerfile roll builds. A public base image's own `ONBUILD ADD <url>`
  isn't in it, so on Docker every build's BuildKit fetches through the build's proxy, which dials
  public addresses only ("A build's network"), and on CodeBuild the buildspec locks the VM's
  bridges first ("A CodeBuild build").
- **Buildpacks** (`builder = "buildpacks"`, as Heroku, Fly and Cloud Run offer;
  `apps-build/src/buildpacks.rs`): the builder image's Cloud Native Buildpacks detect and build
  the tree instead of roll's providers. Set it in Settings → Build, with `roll apps set --builder
  buildpacks`, in `build.builder`, or in `roll.toml` `[app] builder`. It's never switched on by
  itself. When roll's detection can't build a tree, the error suggests it, and says why when the
  tree looks built with buildpacks: a `project.toml`, a `.buildpacks`, an `app.json` naming
  buildpacks, or a `Procfile`.
  - **The builder**: Heroku's `heroku/builder:24` (Ubuntu 24.04, amd64 and arm64; Node.js,
    Python, Ruby, Go, Java, Scala, PHP, .NET and the Procfile), pinned by its index digest
    `sha256:c9d2766e…`, with its run image `heroku/heroku:24@sha256:99154626…`. It's what Heroku
    runs and what Fly launches with, and it reads a Procfile as Heroku does, so an app moved from
    either builds the same way. Paketo's builders hold more stacks but none of Heroku's
    behaviour. `build.builder_image` names another builder. A builder's run image is recorded in
    its own metadata, which a Dockerfile can't read, so with another builder the app runs on the
    builder image itself unless `build.run_image` names its run image.
  - **How it runs**: there's no `pack` and no Docker socket. `pack` drives the lifecycle in
    containers on a Docker daemon and exports to that daemon or a registry, so a build container
    would need the socket, which is the host. Instead the generated Dockerfile runs the
    lifecycle's `detector` and `builder` phases in one `RUN` step on the builder image, as its
    own user. A last stage on the run image does the exporter's work: it copies the app, the
    launch layers (build and cache layers stay behind), the launch SBOM and the launcher.
    Platform API 0.12. So it's an ordinary BuildKit build on every builder (one node's Docker,
    CodeBuild), with what a Dockerfile build has:
    - BuildKit's sandbox and the node's limits;
    - a closed environment's network and proxy;
    - the variables as BuildKit secrets. Each is also written where the lifecycle hands a
      platform's variables to buildpacks (`<platform>/env/<NAME>`), in a directory removed
      before the step ends, so it's in no layer;
    - the deployment's own tag and `sh.roll.apps` labels, so rollbacks, scanning and provenance
      work unchanged.
    The generated Dockerfile is in the build log, as every generated one is.
  - **What runs**: the image's entrypoint runs the buildpacks' process for the service: `web`, a
    worker's `worker`, or else their default process. If none of these exists, the build fails
    and names the processes they made. A start command (`build.start`) runs instead. roll runs
    every command in an instance with `sh`: `run.start`, a cron's command, pre-deploy, `roll
    apps shell`. In the image, `sh` on the PATH runs the command through the launcher, so it gets
    the buildpacks' PATH and variables (`node` is on it) once. The Procfile's `release:` is the
    web service's pre-deploy, as with roll's own providers.
  - **Not carried over, and noted**: install and build commands (the buildpacks decide),
    `packages` (Heroku's builder installs `.deb` packages from `project.toml`), and the OTel agent
    and profiler. Nothing is cached between builds but BuildKit's layers: saving the lifecycle's
    cache is the exporter's job. Each build downloads its runtime again; a tiny Node app takes
    about a minute from upload to live with the builder images already pulled (`docker.rs::a_buildpacks_build_runs_on_the_pinned_builder`).
  - **Imports** set it where the source chose buildpacks, with a note that names them:
    Railway's `HEROKU` and `PAKETO` builders, and Fly's `[build] builder` or `buildpacks`. Heroku
    builds every app with buildpacks, so its imports (`app.json` `buildpacks`, a live app's
    buildpack installations) only name them in a note: roll's own detection builds faster and
    smaller, and its error offers `builder = "buildpacks"` when it can't.
- **System packages** (Nixpacks' `aptPkgs`, Heroku's Aptfile): `build.packages` or roll.toml
  `[app] packages = ["ffmpeg", "chromium"]` (Settings → Build, `roll apps set --packages`), so
  an app that needs ffmpeg, Chromium or libvips doesn't need a Dockerfile. A generated
  Dockerfile installs them after each `FROM` of an image (a stage built on an earlier one has
  them), with apt (`--no-install-recommends`, the lists removed) or apk on an Alpine image; the
  plan's notes name them. A name is lowercase letters, digits and `+ - . : = ~ _` (a pinned
  `libvips42=8.14.1-3` too), at most 50, so nothing in one is a shell's. A static site (no
  container) and a distroless runtime (Go's, no package manager) refuse them; the tree's own
  Dockerfile is left alone (it says what it installs).
- **Other builders' files** (`apps-build/src/builders.rs`): a repo that comes from Heroku or
  Railway has an `Aptfile`, a `nixpacks.toml` or a `railpack.json` at its root, and a build
  reads them. What the service's settings or `roll.toml` set wins over them, and they win over
  what roll detects. Every value taken is a note that names its file (`start from
  nixpacks.toml: gunicorn app.wsgi`, `packages from Aptfile: ffmpeg`), and so is everything
  roll has no equivalent for. A file that doesn't parse, isn't UTF-8 or is over 64 KiB is a
  note too, never a failed build.

  | File | Read | Said in a note, not carried over |
  | --- | --- | --- |
  | `Aptfile` | a package a line (`#` comments) → packages | a `.deb` by URL, a `:repo:` line, a name `packages` doesn't take (by line number, never the line: a URL can hold a login) |
  | `nixpacks.toml` | `[phases.<name>] aptPkgs` → packages; `[phases.install] cmds` → install; `[phases.build] cmds` → build; `[start] cmd` → start; `providers` → the provider | `nixPkgs` and `nixLibs` (roll has no Nix; named), `[variables]` (named), another phase's `cmds`, every other key |
  | `railpack.json` (comments and trailing commas allowed) | `buildAptPackages` and `deploy.aptPackages` → packages; `steps.install.commands` → install; `steps.build.commands` → build; `deploy.startCommand` → start; `provider` → the provider | `packages` (tool versions, not apt packages: roll takes a runtime's version from the repo's own files), `variables` of a step or of `deploy` (named), another step's commands, a command that copies a file, writes one or adds to `PATH`, every other key |

  - Packages from the files are added after the ones set (`build.packages`, `roll.toml`), each
    name once; where both pin a package, the set pin stays. Where nothing can install them (a
    static site, a distroless runtime) a file's packages are a note, where set ones are an
    error.
  - A list of commands runs joined with `&&`. `"..."` in one stands for the command roll
    detects, as it does in both builders.
  - `variables` never become values in the image or on the service: the note names them, and
    the person adds the ones the app needs to the service's variables.
  - A provider a file names builds the tree when its files are there, whichever provider comes
    first in roll's order (a `package.json` beside a `deno.json`). The note says so only when
    it changed the answer. Nixpacks' `providers = ["...", "python"]` adds to what's detected,
    and roll builds with one provider, so it's said and changes nothing.
  - A `Procfile` line for the service's process stays its start command, over a file's start.
    A static site stays one: a file's start isn't run. With `railpack.json` and
    `nixpacks.toml` both there, `railpack.json`'s commands and provider win.
  - The tree's own Dockerfile says how it builds, so none of them is read beside one (said).
  - Their commands and provider apply to a service made since roll reads these files, so its
    first deploy builds as they say and so does every one after. A service made before keeps
    its build: a leftover `railpack.json` or `nixpacks.toml` can't change its commands at its
    next push. Its plan notes say what each would change (`nixpacks.toml's start would be …:
    not taken`), and `build.read_builder_files = true` takes them (`false` never does). Their
    packages, and `Aptfile`'s, only add to the image, so every service installs them.
- **Config as code** (`roll.toml` `[app]` in the service's root, like `railway.json`): `builder`,
  `dockerfile`, `builder_image`, `run_image`, `install`, `build`, `start`, `pre_deploy`, `health_path`, `watch`, `packages`. Read at each build;
  what it sets wins over the service's settings and is named in the build log and the plan's
  notes (`POST /v1/apps/plan` shows it too). It's checked as the API checks settings, an unknown
  key is an error (a typo never silently does nothing), and it must be a regular file. The
  parser is `apps_build::app`, so the CLI reads the file as a build does: `roll apps plan DIR`
  applies it (`-e` for an environment's block) and `roll up` refuses a malformed one before
  anything is made or uploaded; its values (a port, a size) are checked at the deploy, by the
  API's rules. Editors get its shape from `docs/apps/roll.schema.json` (JSON Schema: Taplo and
  Even Better TOML take a `#:schema` line), whose keys and types tests hold to the structs.
  `[app.previews.screenshots]` (only there) is roll previews' (`pages`, `hide`, `[[states]]` as
  its `[preview]` takes them): opaque to roll apps and never read by a build; roll previews reads
  it from the tree at the preview's own revision (`apps_build::app::screenshots`, the same
  regular-file and 64 KiB rules) and checks it with code-preview's rules. The
  file's other sections are roll code's; code-preview allows `[app]` in it. `[app.run]` sets any
  run setting (`type`, `port`, `min_instances`, `concurrency`, `cpu`, `memory_mb`, `schedule`,
  timings) but the volume, and `[app.environments.<name>]` (with its own `.run`) goes on top in
  that environment only, as Railway's environment overrides do. Without a file, an environment
  sets its own size and scale (`PUT …/environments/{env}` `run`: instances, CPU, memory,
  concurrency, suspend and sleep; `roll apps env --run min_instances=1`; Settings' Size, for the
  environment that's open) over the service's, checked with them as one run. The file still goes on top of
  both, as config as code wins on Railway. Changing one marks the environment `needs_deploy`,
  and an environment's own `min_instances` keeps the service owned, as the service's does. `[app.previews]` (and `.run`)
  goes on top in preview environments (ephemeral ones, `pv-<id>`), before a named block. A
  preview scales to zero unless that block sets `min_instances`, whatever production keeps up,
  so an open pull request costs nothing until someone opens it (Render's `previews.plan` and
  `numInstances`); an image service's previews do the same. A redeploy or a promotion
  applies the file at the deployment's revision for the target environment, so neither drops
  what the file set. What a push can't touch stays the service's: its volume, domains, access
  and variables.
- **Why a generated Dockerfile instead of Nix or buildpacks' lifecycle**: BuildKit's layer cache
  makes dependency installs incremental, multi-stage builds give slim runtime images (cold
  starts scale with image size), and one build path (Dockerfile → BuildKit) serves detected and
  user Dockerfiles alike. Buildpacks take the same path: their lifecycle runs as a build step
  ("Buildpacks" above).
- **Where builds run**: locally, BuildKit on this host (the project's own builder, "A build's
  network" below), at most `ROLL_APPS_BUILDS` (2) at once per node; more wait their turn, saying so in their log. A build
  that isn't a preview's has one more slot of its own when every one is taken (Vercel's
  prioritized production builds), so a burst of pull requests' builds never holds up a hotfix.
  BuildKit takes no per-build CPU or memory limit, so the cap on
  concurrent builds is what bounds them on one node. A service's `build.size` (Vercel's, Render's
  and Netlify's bigger build machines: `small`, 2 vCPU and 4 GiB, the default; `medium`, 4 and 8;
  `large`, 8 and 16; Settings' "Build machine", `roll apps set --build-size`) is CodeBuild's
  compute type on the fleet, its build minutes metered by that factor; one node's Docker can't
  size a build, says so in its log and meters it as small
  (`api.rs::a_closed_environments_build_gets_no_secret_values`). On the
  fleet, a build is customer code and never runs on a node: it is an AWS CodeBuild build
  (serverless, per-minute, privileged BuildKit inside CodeBuild's own VM) that pushes to the
  service's ECR repository (`<ROLL_APPS_ECR_REPO>/<service>`, made on the first build), behind
  the same `Builder` trait (`runtime/codebuild.rs`). CodeBuild was chosen over Kaniko in Fargate
  (Kaniko is unmaintained since 2025 and slow on big layers) and over BuildKit in Fargate (needs
  privileges Fargate doesn't grant).
- **A build's network** (`Runtime::open_build_egress`, `runtime/docker.rs`): BuildKit fetches
  some things itself, from its own network: base images, `ADD <url>` (refused in a tenant's
  Dockerfile, but a public base image's `ONBUILD ADD <url>` still runs one), a git context, a
  custom frontend. The daemon's BuildKit does that from the host's network, so such a fetch
  reached the host's loopback, rolld's API included (measured on ai-server: `ADD
  http://127.0.0.1:<port>/` fetched it). And its `RUN` steps, on Docker's default bridge,
  reached every container on that bridge (another tenant's, measured), and, where the host's
  firewall lets the bridge in, the host's listeners and the cloud's metadata endpoint (ai-server's
  firewall drops them). So no build runs on the daemon's BuildKit:
  - **Each project has a builder of its own** (`roll-apps-buildkit-<project>`, `docker buildx`
    with the docker-container driver, its image pulled into the daemon after: "Images into the
    daemon"), so no other
    tenant's steps run in its network namespace or read its cache. Each builder runs on a
    network of its own, named as the builder, made as a closed build's is ("Egress":
    `--internal`, with Docker 28's isolated gateway): no route out and no address of the host's.
    rolld refuses to build on one that isn't all of that, or on a Docker before 28 (it asks the
    server's version): remove a network made on an older one after the upgrade. The builder's BuildKit is pinned by digest, as roll previews'
    builder's is (#2860), and a builder made with another is made again. It's a /28 of `ROLL_APPS_NETWORKS` ("Isolation", "Networks' addresses"), made with
    the builder and removed with it. Nothing else is on it but the rolld's build proxy relay
    (and the layer cache's), one container connected to every builder's network with
    forwarding off (IPv4's, and IPv6's where the host has IPv6; review 31, finding 4), so a step (which has `NET_RAW`) shares a layer 2 segment with no other
    project's builder: it can't ARP-spoof or sniff another project's way to the proxy, nor
    reach a listener another project's step opens. Until 2026-12 every builder shared one
    network, `roll-apps-build`: a builder still on it is made again on its own, and the build
    networks' sweep removes it once nothing is on it. `RUN` steps keep BuildKit's default
    capabilities, `NET_RAW` included: the builder is privileged, and `buildkitd.toml` has no
    setting for the steps' capabilities. The network of its own is what keeps a step's raw
    packets from other projects.
  - **Its only way out is an egress proxy** that lets any host through on 443 and 80. It dials
    public addresses only, never:
    - loopback, RFC 1918 or CGNAT (100.64/10);
    - link-local (169.254/16: neither 169.254.169.254 nor ECS's 169.254.170.2), unique-local
      (fc00::/7: not fd00:ec2::254) or fe80::/10;
    - any address of the machine's own (its public one would reach its own listeners on 443 and
      80).

    The proxy resolves a name once and dials the address it checked, so a name that resolves
    elsewhere the second time (DNS rebinding) can't steer it. A step that resolves a name itself
    has nowhere to go anyway: the network has no route out.
  - **Steps get the proxy as `HTTPS_PROXY`/`HTTP_PROXY`** (and lower case), which npm, pip, apk,
    apt, Go, cargo, curl and wget read. BuildKit pulls base images and fetches URLs through it.
  - **The proxy is the rolld's own**: its relay is named for the rolld's home, so two rollds on
    one host (a test's, a developer's) never use each other's. A relay whose home is gone is
    removed at the next build.
  - **A closed environment's builds keep their own builder and network**
    (`roll-apps-build-<project>`), so a fork's code never shares a cache or a network with
    trusted builds. Both builders go, with their caches, when the project's last service is
    purged or moves away; on other nodes, the ten-minute sweep removes a project's builder once
    it is ten minutes old and the project has no service. The node's network stays.
  - **A builder's cache is bounded**: BuildKit's garbage collection keeps it under 5 GB
    (`maxUsedSpace`, its `buildkitd.toml`). A builder made before the bound is made again at its
    next build.
  - **What it costs** (ai-server, load 45–50, 2026-12-02): a warm build of python:3.13-slim with
    one `RUN pip install` (its download through the proxy) takes 5.4–6.4 s against 4.7–5.7 s on
    the daemon's BuildKit, about 0.75 s more in each of three interleaved rounds (the image is
    loaded into the daemon after, which takes longer for a bigger image). A project's first build
    starts its builder and pulls its base images into its own cache: 13.0 s against 6.2 s. An
    idle builder holds about 12 MiB. Base images are no longer shared between projects' caches.
  - **Limits**:
    - Other projects' builders are on the same network. Nothing listens on a builder's address,
      except a step of a build running there that listens itself. The daemon's default bridge
      was shared the same way, with every container on it.
    - A tool that ignores the proxy variables gets no network, and so does anything that isn't
      HTTP on 443 or 80: a migration against an outside database during the build (run it as
      `pre_deploy`, which runs as an instance), git over SSH or `git://`, a registry on another
      port.
    - A link (a roll database) was never reachable from a build on one node (its
      `roll-link-<port>` relay isn't on a build's network), and still isn't.
    - The remote build cache reaches a build only at a public `ROLL_APPS_OTLP_URL` on 443 or 80.
      The loopback default never reached one.
    - With the layer cache on, each builder's network has the relay to this node's S3 listener
      ("A layer cache every node reads"), so a step reaches roll storage's S3 API there. It
      answers only signed requests, and no step holds a session.
    - Docker without egress proxies (a remote daemon, macOS, `ROLL_APPS_LINK_RELAY=0`) builds on
      the daemon's BuildKit as before. rolld warns at start, and it can't build a closed
      environment.

  `docker.rs::a_build_reaches_public_hosts_and_nothing_of_the_hosts_or_a_private_networks`.
- **A CodeBuild build**: the context goes up as a zip (CodeBuild's S3 source takes zips;
  symlinks stay symlinks) to `<prefix>builds/<deployment>-<random>.zip` in the stack's bucket.
  `StartBuild` on `ROLL_APPS_CODEBUILD_PROJECT` takes it as the source with an inline buildspec
  roll writes: log in to ECR, then `docker buildx build` in a `docker-container` builder with
  the job's Dockerfile, `--cache-from`/`--cache-to type=registry,ref=<repo>:buildcache`
  (mode=max, ECR's OCI form, so a rebuild on any node reuses the layers), and `--push` of
  `<repo>:<deployment>`, the image the deployment keeps. `BatchGetBuilds` is polled until it's
  done and its CloudWatch log is followed into the build log; the build timeout is CodeBuild's
  timeout and a local deadline, and a cancel is `StopBuild`. Deleting a deployment's image is
  ECR `BatchDeleteImage` of its tag (the repository and `buildcache` stay). The zip is deleted
  when the build ends.
  - **Its network**: BuildKit's builder runs on Docker's bridge inside CodeBuild's VM. So a step,
    or what BuildKit fetches itself, would reach whatever the VM reaches. That includes the
    credentials endpoint (169.254.170.2, the project's role: every service's pushes and build
    secrets), the VM's own Docker daemon if it listens on TCP, and, in a VPC, its subnets.
  - **Before the builder starts, the buildspec locks it** (`codebuild::NETWORK_LOCK`): an
    iptables chain on traffic from Docker's bridges, in the VM's own network namespace (never a
    node's). It refuses the VM itself, loopback, RFC 1918, CGNAT, link-local and the other
    special ranges, and IPv6's unique-local and link-local where the VM has `ip6tables`. Port 53
    to the VM's own resolvers is excepted, or nothing resolves. A rule that can't be added fails
    the build. The VM's own commands (the ECR login) don't come from a bridge, so they keep
    their access.
  - **Checked in a privileged `docker:dind`** (CodeBuild's model) with the buildspec's builder:
    - before the lock, a step reached the inner daemon's API (2375) and an address on the outer
      bridge, and BuildKit's `ADD` fetched from it;
    - after it, every one is refused at once, while a public URL and base image pulls still
      work.

    On CodeBuild itself it was checked on 2026-12-29: the same addresses are refused there.
  - **The project must have no VPC configuration.** In AWS's own network it can't reach the
    fleet's subnets. In a VPC it could, and ECR's interface endpoints there are private
    addresses, which the lock refuses.
- **Uploads** (`roll up`): the CLI sends what git would (`.gitignore`, a parent's too, as in a
  monorepo), less `.dockerignore` and `.rollignore`, and never a `.env` file other than
  `.env.example`/`.sample`/`.template`. rolld unpacks it under hostile-tree rules (roll-fetch:
  plain relative paths, no hard links, nothing written through a symlink, names and link targets
  at most 4 KiB read without trusting a header's size, PAX refused) and deletes it once its build
  ends; a sweep removes those of deployments that never built. An upload is stored while it arrives, never held
  whole, and counted for its project and for the node (`uploads.rs`); one that finds no room is a 503 the CLI answers by
  sending it again. A build root or Dockerfile is
  reached only through real directories, never a symlink in the tree.
- **Lean Node images**: after the build, devDependencies are pruned (`npm prune --omit=dev`,
  `pnpm prune --prod`), as Heroku's Node builds do, unless the start command uses one (`ts-node`,
  `nodemon`: the plan says so) or only a framework's output directory is copied. An express app
  with TypeScript and ESLint as devDependencies: `node_modules` 45 MB → 4.4 MB, the image 381 →
  332 MB (the rest is `node:22-slim`). A Next.js app whose `next.config` sets
  `output: "standalone"` ships only `.next/standalone`, `.next/static` and `public`, started with
  `node server.js` (a real Next 15 app: `/dashboard` is 53 MB, its page and `public/` answer).
- **A build is skipped when its inputs were built before** (Railway's skipped builds): every
  build has a key (its context's every file, its Dockerfile, target, builder and build
  variables; `deploy::build_key`), and a deploy whose key a kept image of the same project has
  runs that image, saying which deployment built it. So a web service and a worker of one
  repository build once, and pushing the same tree again builds nothing. roll's names for the
  service itself (`ROLL_SERVICE`, `ROLL_SERVICE_ID`, `ROLL_PRIVATE_HOST`, `ROLL_PUBLIC_URL`) aren't
  in the key, so a build that bakes one of them in should deploy with `no_cache` (which always
  builds); the environment's name is, so a preview's build is never production's.
  `api.rs::the_same_inputs_are_built_once`.
- **Workers for the instance's size** (Heroku's `WEB_CONCURRENCY` by dyno size): every instance
  gets `WEB_CONCURRENCY`, gunicorn's 2 × cores + 1 from its `cpu`, at most one per 256 MB of
  `memory_mb`, 1–16, which gunicorn, uvicorn and Rails' Puma read for their worker count, so a
  Django or FastAPI app serves more than one request at a time without a setting. The service's
  own `WEB_CONCURRENCY` wins; it isn't a build's (it follows the run settings, which a deploy
  already says) and isn't in the deploy's variables fingerprint. A Python plan says so.
  `model::tests::settings_are_checked_and_types_imply_their_rules`.
- **A remote build cache** (Vercel's Remote Cache, for Turborepo and Nx): each project
  environment has a cache in roll's object storage for each source its services build (a repo, a
  Git URL; an image or upload service its own: `build_cache::scope`), and its builds get `TURBO_API`, `TURBO_TOKEN`
  and `TURBO_TEAM` and Nx's `NX_SELF_HOSTED_REMOTE_CACHE_SERVER` and `…_ACCESS_TOKEN` (as build
  variables, so a step's `turbo run build` or `nx build` reads and fills it with nothing to set
  up; one the environment's own variables name, Vercel's say, is left alone). A monorepo's
  unchanged packages are read back after a change instead of built again, across its services
  and deploys. It's served on the apps listener at `/_roll/cache` (Turborepo's `/v8/artifacts`:
  status, `PUT`/`GET`/`HEAD` with `x-artifact-duration` and `x-artifact-tag`, so signed
  artifacts work; Nx's `/v1/cache`, which never overwrites: 409), streamed both ways, 256 MiB an
  artifact, each upload under an object key of its own (a row points at it, swapped in one write,
  so no read or expiry meets another upload's bytes). The token is the cache's (`rlr_`, sealed,
  hidden in build logs), so a preview's builds never write production's cache and a service
  built from someone else's repository never writes the team's; a closed build (a fork's code)
  and a deploy without the cache get none, since what a fork wrote trusted builds would run. A
  leaked token is dropped and its cache emptied (anyone could have written it); the next build
  gets a new one. Any node answers. An artifact unused for a week goes (hourly), a cache's least
  recently used past 10 GiB as each upload lands, and an environment's caches with its last
  service there. What a cache holds is metered hourly as `stored_gb_hours` (priced as stored logs
  are), shared by the services that build from it, each node metering the services it owns, each
  hour once (marked in the same write, so a restart or a takeover never counts it twice).
  `api.rs::builds_share_a_remote_cache_for_turborepo_and_nx`.
- **A layer cache every node reads** (Railway's and Render's shared build caches, Cloud Build's
  cache; `layer_cache.rs`): a Docker build reads and writes its project's BuildKit layers in roll
  storage (`--cache-from` and `--cache-to type=s3,mode=max`). A project's first build on another
  node, after a takeover or on a builder made again then starts from what its builds made on any
  node. `ROLL_APPS_BUILD_LAYERS` decides: `auto` (the default) turns it on for a fleet whose nodes
  run roll storage, `remote` turns it on whenever this node runs storage, and `local` turns it
  off. A single node keeps only its builders' own caches, as before. CodeBuild already shares its
  layers in the service's registry.
  - **Where the layers are**: in one bucket roll owns, `roll-apps-build-layers`, in the
    operator's account. It's made once. Names starting `roll-apps-` are reserved for that account
    (`validate::new_bucket_name`), so no tenant can take the name first. Each
    project has its own prefix (`<project>/blobs/`, `<project>/manifests/`) and never shares
    layers with another project, so a poisoned layer can't reach another tenant. A build reads
    its environment's manifest, then its service's. A lasting environment's build writes both; a
    preview's writes only its own.
  - **Who can read them**: each build gets its own session from roll storage's role sessions. The
    role, `roll-apps-build-layers`, can write that bucket only. A session policy narrows each
    session to its project's prefix: read, write, multipart uploads, and listing under the
    prefix (so a missing layer is a 404, not a 403). The session lasts the node's build timeout
    plus 15 minutes. BuildKit reads it from a 0600 AWS credentials file in the builder's
    container, written through `docker exec`'s stdin before each build. The CLI reads no AWS
    credentials of its own (buildx would add them to the cache's attributes). So the session is
    never in argv, a build argument, a log or those attributes: BuildKit keeps the attributes in
    every build's history (`history.db`), where the first version's session turned up. A closed
    environment's build (a fork's) gets no session: its code would write layers that trusted
    builds run, and could read what trusted builds made with their secrets.
  - **How a build reaches them**: the builders' network has no route out. The endpoint is this
    node's S3 listener on loopback. A relay on the builder's network answers for it
    (`roll-layers-<home>`, one per rolld connected to each of its builders' networks, through a
    link's socket as links reach loopback), and
    BuildKit dials the relay directly (`NO_PROXY`), not through the proxy. A public endpoint
    would go through the proxy.
  - **Bounds**: once an hour, on the node that owns the project's first service:
    1. What no build wrote or touched for a week goes. BuildKit touches every layer it exports.
    2. Past 5 GiB (the local cache's bound), everything older than two hours before the newest
       manifest goes.
    3. If that's still too much, the whole prefix goes.

    Manifests go before layers, so a build never reads a manifest whose layers are gone. A
    project's prefix goes with its last service (purged or moved away), through storage's own
    delete path, and the hourly pass empties the prefix of any project with no service left
    (asked again just before, and never one with an object written within a build's run: a
    project made during the pass is having its first build). A pass lists at most 200,000
    objects of a prefix at once. Past that it lists `manifests/` on its own (one per
    environment and preview), so what they name is known whole, lets the old ones go, then reads
    `blobs/` a page at a time: a layer no manifest left names goes once nobody touched it for a
    week, and, if the cache is still past its bound, once nobody touched it within a build's
    run. At that size manifests go by age only (dropping them by size needs every layer's size
    at once), and a cache still past its bound is logged.
    What a cache holds is metered hourly as `stored_gb_hours` (`layers`), shared by the
    project's services.
  - BuildKit's S3 cache works with roll storage as it is: path-style requests, SigV4 with a
    session token, HEAD, multipart uploads and its touch of what exists. Nothing was missing, so
    no registry fallback was needed.
  - **When storage is down**, builds go on without the cache. BuildKit skips a cache it can't
    read, a failed write is ignored (`ignore-error`), and a build whose session can't be minted
    or handed over leaves the cache out. Tried with an endpoint that refuses: the build exited 0.

  `api.rs::a_layer_caches_session_reaches_only_its_own_projects_prefix`,
  `api.rs::a_closed_build_never_gets_the_layer_cache`,
  `docker.rs::a_fresh_builder_reads_the_projects_layers_from_roll_storage`.
- **Next.js across instances and after sleep** (Vercel's ISR and Data Cache, OpenNext's on
  Netlify): a Next 16 server's generated image gets roll's adapter in `/opt/roll-next` and
  `NEXT_ADAPTER_PATH` in every stage (`apps_build::next_cache`; Next runs an adapter's
  `modifyConfig` for `next build` and `next start`), which copies roll's handlers into the
  project's `.roll-next` (Next's bundler takes a handler only from inside the project, and its
  file tracing then carries them into a standalone build) and points Next's `cacheHandler` (ISR
  pages, route handlers, optimized images, `fetch`) and `cacheHandlers` (`"use cache"`, `"use
  cache: remote"`) at them unless the app set its own. They reach roll through `node:http`, never
  the global `fetch`: Next patches that, and with Cache Components holds a fetch it sees inside a
  render forever. Its instances get
  `ROLL_NEXT_CACHE_URL` and `ROLL_NEXT_CACHE_TOKEN` (`rlr_`, sealed), so a page one instance
  rendered is what the next instance, or the first after a wake, serves, and `revalidateTag` or
  `revalidatePath` on any instance is seen by all of them at once: roll keeps each entry's tags and
  every invalidation (`updateTag`/`revalidateTag(tag)` expire, `revalidateTag(tag, "max")` makes
  stale until its expiry) and answers each read against them (`next_cache::serve`, on the apps
  listener at `/_roll/next`). A deployment's pages are its own; Next's fetch cache is shared by the
  environment's deployments (it holds data, keyed by request). Entries are streamed into roll's
  object storage (32 MiB each, a key of its own per upload), go unused after a week or at their
  `expire`, and an environment's least recently used past 5 GiB as each lands; 20,000
  invalidations are kept an environment, an older one going with every entry written before it.
  A purge (`…/cache/purge`, below) reaches it too. Not a closed environment's (a fork's code would
  fill the fetch cache trusted deployments read), nor a view's with values of its own (what it
  caches from a copy's data would be the environment's); a leaked token is dropped and its cache emptied,
  and the environment redeploys with a new one. Metered as a build cache is. The handlers are plain
  Node with no packages and do nothing without roll's variables (`next dev`, a build), with
  `ROLL_NEXT_CACHE=off`, or on Next 15 and older (the plan says so). A page the build prerendered
  that roll's cache doesn't have yet (the first request after a deploy) is read from the build's
  output by Next's own reader (its `FileSystemCache`, built from the context Next hands the
  handler, never writing), served as Next would serve it, and put into roll's cache as it's read,
  so no instance renders it once more (Vercel's prerendered pages at deploy).
  `api.rs::next_shares_its_cache_between_instances`; a real Next 16.4 app in
  `docker.rs::a_next_apps_cache_outlives_its_instance` (the build's prerendered page is the first
  request's and the next instance's; a `"use cache"` value one instance made is what the next
  serves after a sleep, and `revalidateTag` makes it again).
- **Variables in builds**: every install and build step sees the environment's variables
  (`NEXT_PUBLIC_*`, `VITE_*`, a Prisma `DATABASE_URL`, an `NPM_TOKEN`), as Railway's builds do,
  except those marked runtime-only (Vercel's and Netlify's scopes; `PATCH …/variables
  {runtime_only: {NAME: true}}`, `roll apps vars --runtime-only NAME`, the variables editor's
  server toggle): only its instances get those, so a dependency's install script can't read a
  production database's password (`api.rs::a_closed_environments_build_gets_no_secret_values`).
  They're BuildKit secrets mounted as environment variables (`RUN --mount=type=secret,id=K,env=K`),
  so no value is in a layer, the image's history or the build cache's keys. A secret one a step
  prints is `***` in the build log (see "Secret values in logs"). Each stage declares `ARG ROLL_BUILD_ENV`, a hash of the values, so a changed
  value rebuilds what read it and an unchanged set keeps the cache (`ROLL_DEPLOYMENT` and `PORT`
  stay out). On Docker each value is a secret read from a 0600 file, and the `docker` CLI runs
  with a cleared environment (how to reach the daemon, nothing else), so no variable steers a
  process of roll's (`LD_PRELOAD`, `BASH_ENV`, `DOCKER_HOST`). A tree's own Dockerfile also gets
  the build arguments its `ARG` lines declare, minus names that steer a process
  (`runtime::steers_a_process`), each set for that one `docker` command and never on argv. Every
  `AWS_` name is one (buildx reads AWS credentials and settings for the layer cache), and so is
  every `GIT_` name but those git itself never reads (`GIT_SHA`, `GIT_COMMIT`, `GIT_BRANCH`,
  `GIT_TAG`, …). A declared `ARG` left out gets a line in the build's log naming it and the
  secret mount that has its value. Docker
  records an `ARG`'s value in the image's history where a `RUN` uses it, so a secret belongs in
  `RUN --mount=type=secret,id=NAME,env=NAME`, which every variable is too. In CodeBuild
  the values are in a Secrets Manager secret of the build's own
  (`roll-apps/builds/<service>-<deployment>-<random>`, a JSON object), and each variable is an
  environment override of type `SECRETS_MANAGER` naming `<secret>:<NAME>`: no value is in the
  `StartBuild` request, the buildspec or the build's record, and the secret is deleted without
  recovery when the build ends. `CODEBUILD_*` and `AWS_*` aren't passed there either.
- **Private registries** (`PUT …/registry`, the settings page): an image source can pull with a
  login (a username and a password or token), sealed like variables and never returned. It goes
  to dockerd with each pull only (`X-Registry-Auth` on the Engine API), never `docker login`,
  which would keep it in the host's docker config for everyone. An image on a registry on this
  host or a private network (loopback, RFC 1918, link-local, unique-local, `localhost`) is
  refused: dockerd would fetch it on a tenant's say-so, and so is one whose name resolves to such
  an address. The login goes only to the registry the image names (a source moved to another
  registry forgets it), and New service (`registry` on create) takes it before the first pull.
  An image on ECR (`<account>.dkr.ecr.<region>.amazonaws.com/…`; Render's ECR credentials) takes
  an access key instead (`{kind: "ecr", access_key_id, secret_access_key}`, the secret sealed),
  since ECR's own passwords last 12 hours: a pull exchanges it for ECR's token
  (GetAuthorizationToken in the registry's region, user `AWS`), kept until it has an hour left,
  and the reaper's pass, on the service's owner, fetches the next one before then (and one at once
  after a restart or a takeover, since a token isn't kept) and hands it to what runs (wakes and new
  instances pull with it). A key for another region is refused. A workload identity instead of a
  key waits on roll secrets' #357. `api.rs::an_ecr_image_pulls_with_a_token_from_its_access_key`.
- **Public images** skip the build: the deployment pins the image's digest at deploy time, so a
  moving tag never changes a running deployment.
- Build logs stream line by line to the dashboard and `roll deploy` as they're written
  (server-sent events), and are kept with the deployment.

### Deploys

- **A directory knows its service** (`.roll/app.json`, local state, never committed): `roll up`
  writes it the first time, `roll apps use <service>` (Railway's `railway link`) for one made
  elsewhere (the dashboard, a repo), `--clear` forgets it. Every command but `roll up` finds it
  in a parent directory too, as git finds its repo, so a monorepo's app directory and its root
  both work; `roll up` uploads its own directory, so it reads only that one's, and refuses a
  repo or image service (its own source deploys: `roll deploy`).
- **One queue per service and environment.** A new deploy waits for the one in flight; a newer
  push supersedes queued ones that haven't started (`superseded`), as on Railway, and stops a
  push's build that's still running (`superseded`, "a newer push replaced it": its build minutes
  saved, the newer one next). Newer is by landing (a push whose checks passed late never stops a
  later push's build), else by when it was queued. The build's owner looks for one every 3 s,
  whichever node queued it, and a build that lost its status while it ran never rolls out; a
  deploy already rolling out finishes, and a deploy someone asked for (not a push) is never
  stopped. Different environments deploy in parallel.
- **What a deploy brings** (Render's deploy view): `GET …/deploys/{dep}/commits` and an opened
  deployment list the commits a repo deployment has over the live one (for the live
  one, over the one live before it), newest first, at most 50, through roll code's first-parent
  history (`Sources::commits`); one not in its history (a rollback) says so. A Git URL
  service's come from its host the same way (Render's for GitLab and Bitbucket): one fetch of
  commits only (`tree:0`, the earlier revision as what's had, as deep as 51), walked back by
  their parents (`git_source::commits`). `roll apps deploys --commits DEP` prints them.
- **A deploy says what changed** (Heroku's "Set LOG_LEVEL config vars"): a redeploy without a
  message of its own records what `…/pending` named, as `Redeploy: API_KEY added; LOG_LEVEL
  changed; run.memory_mb; the project's secrets` (names only, never a value), so the deployments
  list reads as a history; `roll apps deploys` shows each one's age.
- **A failed deploy says how to fix it** (Heroku's error codes, Render's pointers): a deployment's
  `fix` (read from its error and detail, never stored; `model::fix_for`) names the setting and its
  command for what roll knows: a pull the registry refused (a private image's login), memory
  (exit 137), the build's time limit, a lockfile `npm ci` or `--frozen-lockfile` refuses, a
  health check never answered (listen on 0.0.0.0 at `$PORT`, the health timeout), no start
  command, a tree nothing builds, an image for another processor ("exec format error"), a
  second server on the port, a start script without its execute bit, and a script with Windows
  line endings (its `#!` names a program that isn't there). Shown under the failure in
  Deployments, `roll apps deploys` and
  `roll up`/`deploy`'s end.
- **"Why did it fail?" from a model** (Netlify's and Vercel's): for what `fix` doesn't know, a
  failed deployment's error, plan, steps and the newest lines of its build log and output (24 KB
  at most, how many older lines were left out said in the prompt and the answer; secret values
  masked as they're written) go to the model of the owner of the service's roll code repo, through
  roll code's reviewer providers: their own key, else the server's within their monthly cap,
  metered on their roll code usage as `explain` (`Code::ask_model`). The answer is a JSON schema's
  summary, cause, at most five steps and a confidence, each checked and bounded, kept with the
  deployment (asking again reads it back; `again` asks anew, at most once a minute, and one
  question a deployment runs at a time, so clicks don't add up on the owner's bill) and shown as
  text, never markup:
  model output is untrusted. `POST …/deploys/{dep}/explain`, "Ask why it failed" on a failed deployment in
  Deployments, `roll apps deploys --explain DEP [--again]`. A service that doesn't deploy from a
  roll code repo (an image, an upload, a Git URL) has no owner to ask and isn't explained.
  Tests: `api.rs::a_failed_deploy_is_explained_once_by_its_repo_owners_model` (a fake model),
  roll code's `reviewer.rs::another_products_question_is_metered_and_capped` (a mock provider).
- **States**: `queued → building → deploying → active`, or `failed`, `canceled`, `superseded`;
  an active deployment becomes `inactive` when another replaces it. The dashboard maps them onto
  the shared mark states through `MarkStateProvider` (`deploying` while building or rolling out,
  then `success` or `error`).
- **Zero-downtime rollout**: new instances start next to the old ones, each must pass the
  health check (`GET <health_path>` answering 2xx–3xx, or the port accepting a connection when
  no path is set) within `health_timeout`; then the environment's pointer moves in one write,
  new requests go to the new instances, and the old ones drain (requests in flight finish, up
  to 30 s) and stop. A failed health check fails the deploy and leaves the old deployment
  serving. A service scaled to zero rolls out without starting anything: the pointer moves, and
  the next request wakes the new deployment (a health check runs at the first wake instead, and
  failing it there rolls the pointer back automatically). The router moves to the new
  instances just before the pointer, keeping the old ones aside, so once the store says the new
  deployment is live no request reaches the old one, and a move the store refuses (another
  deploy won, the lease was lost) puts the old routing back and drains the new instances
  (`live.rs::a_switch_routes_before_the_store_and_a_refused_one_puts_the_old_routing_back`).
  On real Docker, a request every 10 ms through a redeploy is answered 200 every time
  (`docker.rs::a_deploy_under_traffic_answers_every_request`).
- **Environments**: production comes with the service; more are made with "New environment", in
  the menu of environments on a service's page or in the project's (a name, the branch that
  deploys to it, and the environment whose variables it starts with: `variables_from`), or
  `roll apps env`. One for the whole project at once (Railway's) is every service ticked there, or
  `roll apps env --all-services`: each
  service's own `PUT …/environments/{env}`, each result reported and any that failed named.
  Deliberately not a project route: the permissions catalogue decides by the service and the
  environment in the path (`apps:service:<id>`, production deploys being `deploy`), and one
  request touching every service would need its own check per service inside the product,
  which products never make (decided 2026-11-14; reversible). A service's Settings, in the environment
  that's open, change its branch,
  make it private (a fresh 32-character token from the browser's CSPRNG; the link is shown
  once, only its hash kept) or public again, and delete it (production stays); "Promote" puts what
  another environment runs live in it. **Promotion** (`POST …/promote {from}`, `roll apps
  promote --from staging`, Railway's) deploys the image `from` runs, with no build or pull, under
  the target's own variables and the service's current settings: staging's tested image goes to
  production as it was tested. With `expect` (a deployment id; `roll apps promote --expect`,
  roll previews' sheet) it's that deployment or nothing: a 409 when `from` runs another, checked
  against the read the promotion is made from, so a push that went live between a reviewer's
  look and the click isn't what's promoted. A whole project is promoted the same way (Heroku
  Pipelines' promote): `roll apps promote --from staging --all-services` and "Promote"
  in the project's Settings → Environments read what each service runs in `from` once, list it,
  then promote each through its own call with that deployment as its `expect` (so a service
  that changed since the list is refused, not promoted unseen), naming what failed. A service
  with nothing live there is said and left alone. As with `roll apps env --all-services`, there's
  no project route: each call is authorized for its own service
  (`roll-cli/tests/apps.rs::a_project_is_promoted_whole`).
- **Who deployed** (`Deployment.actor`): a push names its commit's author as `git:<name>` (what the commit claims, shown as such; it can't pass for a token or `operator`); the API, the CLI and
  the dashboard name the caller rolld's gate saw (`operator` for the operator's token; on
  roll-mcp a scoped token's or connection's name, from `roll_auth::Grant`), never anything a
  client says about itself; deploys roll makes on its own (cron, a settings redeploy it starts)
  name nobody. The deployments list, `roll apps deploys` and notifications ("deploy failed … by
  Ada") show it.
- **Health checks while running** (Render's, Fly's `checks`): with a `health_path`, every
  running web instance is checked every `health_every_s` (2–300, default 10); `health_failures`
  in a row (1–10, default 3: an app that hangs or answers errors with its port still open)
  replace it: out of rotation, stopped, counted as a crash (so a loop of them notifies), and the
  next request or `min_instances` starts a fresh one. Each failure is a line in the
  environment's log. Without a path, a port that stops answering is noticed by the proxy and the
  reaper. A worker has no port, so its check is `health_command` (Docker's `HEALTHCHECK CMD`,
  Kubernetes' exec probe): a shell command Docker runs in the instance at the same interval,
  healthy on exit 0, counting only after `health_timeout_s`. One that fails `health_failures`
  times in a row (a consumer stuck on a lock with its process up) is replaced as a crash, by its
  `restart` policy, and says so in the log. The command runs in production, so changing it is a
  deploy in the permissions catalogue; the interval and failures are a write. The command needs
  a shell in the image, and Fargate doesn't run it yet.
- **One-off jobs** (`POST …/jobs`, `roll apps run -- <cmd>`): a command in a fresh container of
  the active deployment, with its variables on the project network (no port, no volume: the
  service's instance may have it), as Render's one-off jobs and `heroku run` are. Its output is a
  log of its own (followed over SSE, kept like build logs); it ends at its exit, `timeout_s` or a
  cancel, and its container goes. `roll apps run` exits with the command's exit code. It runs at
  the service's size unless it names its own (`cpu` 0.25–8, `memory_mb` 256–16384; `roll apps run
  --cpu 4 --memory 8192 -- …`, Heroku's `run --size`, Cloud Run jobs' resources), metered at it; a
  schedule's command can too (`run.schedules[].cpu`, `memory_mb`)
  (`api.rs::a_one_off_job_runs_the_live_image_to_its_exit_and_can_be_canceled`). A node
  that takes the service over marks jobs a lost node was running as failed. With `tasks`
  (`roll apps run --tasks N`, Cloud Run Jobs'), it's N containers, ten at a time, each with
  `ROLL_TASK_INDEX` (0…) and `ROLL_TASK_COUNT` to split the work by; their output is the job's one
  log, each task's end a line in it, and the job fails as its first failing task does.
  `parallelism` (1–10, `--parallelism`; Cloud Run Jobs'; a node's 50 job containers are shared by
  every environment on it) runs that many at a time instead, and
  `retries` (0–5, `--retries`; Cloud Run Jobs' `--max-retries`) tries a failed or timed-out task
  again in a fresh container with `ROLL_TASK_ATTEMPT` (1…), as a cron run's retries wait (30 s,
  doubling), its slot let go meanwhile, never after a cancel, and never once another deployment
  went live (a try runs the job's own deployment); each try's end is a line in the log. `api.rs::a_one_off_job_runs_the_live_image_to_its_exit_and_can_be_canceled`.
- **Sandboxes** (`POST …/sandboxes`, `roll apps sandbox create`; Vercel Sandbox's, Fly
  Machines'): a short-lived container to run commands in, for code nobody vetted (an agent's, a
  tenant's) or a quick try. It's the live deployment's image, or a public one (`image`), up for
  `ttl_s` (60 s to a day, ten minutes by default) and then removed by the owner's minute sweep; a
  takeover keeps it until then. By default it has none of the environment's variables or files
  and a network of its own: the internet, nothing of the project. `variables: true` gives it the
  live deployment's, as a console has them (its links' databases reached through them), and
  `network: "environment"` the environment's network; a closed environment's are always on its
  network (`none` asked there is a 400), so they reach nothing but roll, as its code does.
  `POST …/sandboxes/{id}/exec` runs `sh -c <command>` for its exit code, stdout and stderr (1 MiB
  each, `truncated` past it), killed in the container at `timeout_s` (`roll apps sandbox exec`
  exits with the command's code); `GET` and `PUT …/files?path=` read and write one file of up to
  1 MiB (`roll apps sandbox cp`). At most ten an environment, 0.25–4 vCPUs and 256–8192 MB, metered
  as a console for as long as each ran; refused at the spend limit or paused, and stopped by the
  minute's sweep once either happens. A command reaches the container on stdin, never in the
  host's process list. Everything but
  listing is admin, as a shell is; a command is audited by its length and exit code, never its
  text. The MCP tools are `apps_create_sandbox`, `apps_sandbox_exec`, `apps_list_sandboxes`,
  `apps_get_sandbox` and `apps_delete_sandbox`. In the dashboard they're in the service's Shell
  (`components/resource/service/shell-apart.tsx`): each with its image, size, network, when it
  started and when it ends, a form to start one, a command run in one with its exit code and
  output, and stop-and-remove.
  `api.rs::a_sandbox_runs_commands_apart_from_the_environment_until_its_end`.
- **Files to and from an instance** (Fly's `sftp`, Render's `scp`): `GET …/files?path=` answers
  what's at an absolute path in an instance as a tar, `PUT …/files?path=` (a tar, at most
  100 MiB) writes its files under a directory there; Docker's `docker cp` both ways. The
  instance is the one a shell would get (a web service woken and held for the copy), or
  `?instance=`. `roll apps cp ./seed.db :/data/` and `roll apps cp :/app/report.csv .` (`:`
  marks the instance's side; unpacked here with nothing outside the target). Admin, as a shell
  is (files hold what the app keeps, its secrets too, and what's written runs next), behind roll
  secrets' reveal rule, and each copy is `audit.files.read`/`audit.files.written`. "Files", under the
  dashboard's Shell, does both from the browser: a path taken out (one file as itself, a folder as
  a tar), and files or a folder chosen or dropped in and written under a directory, 100 MB at once
  (a plain tar made in the page, `lib/bundle.ts::tarOf`), in the instance chosen for the shell.
- **A shell** (`GET …/shell`, a WebSocket; `roll apps ssh`), as `railway ssh` and
  `fly ssh console`: `bash` (else `sh`) in a running instance through a TTY exec over the Engine
  API, the terminal raw on the CLI's side and resized with the window. A web service asleep is
  woken and held awake while the shell is open; a worker's running instance is used; a cron
  service has none (a job does that). It needs Docker on a local socket. The dashboard's Shell
  is the same shell over HTTP sessions (a browser can't send the token on a WebSocket): the
  screen over SSE with its scrollback, keys and resizes as POSTs, at most 8 open per
  environment, closed on leaving the page or after 10 idle minutes. Plain `ssh`, `scp`, `sftp`
  and `rsync -e ssh` with a key on the person's account are the same shell ("Plain SSH, scp and
  rsync").
- **Sidecars** (`run.sidecars`, roll.toml's `[[app.run.sidecars]]`, Settings' "What runs beside it"), as Cloud
  Run's sidecars and Fly's multi-container machines: up to four containers beside each instance
  of a web service or a worker (a database proxy, an agent, a collector), in its network
  namespace, so the app reaches one on localhost: its sandbox's when it has one, else its own.
  Each is started after the app (again at every start: a container joined to one that restarted
  keeps a dead namespace), frozen and thawed with it, stopped after it when it sleeps (an idle
  service still costs nothing) and removed with it, restarted up to five times if it fails. Its
  image is pulled and pinned with each deployment (stored in the deployment's run, so a rollback or
  a redeploy runs the same one). It gets its own `env` (plain settings, shown as they are) and only
  the environment's variables it names (`variables`, its secrets too), never the rest; hardened as
  the instance is (no new privileges, dropped capabilities, a PID limit), sized by `cpu` (0.1–2,
  default 0.25) and `memory_mb` (64–4096, default 128), its usage metered with the instance's.
  Its output is in the environment's log under its own container's name (`<instance>-sc-<name>`).
  Sidecars stay out of the runtime's lists (nothing takes one for an instance of its own) and go
  by their instance's label. Docker only for now: the fleet refuses a deploy with them, as it
  does volumes. `sidecars_run_beside_each_instance_with_only_what_they_name`,
  `a_sidecar_answers_the_app_on_localhost_across_a_sleep` (real Docker, with and without a
  sandbox).
- **A console** (`…/shell?console=true&command=`, or `"console": true` on a session; `roll apps
  run -i -- rails console`), as `heroku run bash` and `fly console`: a fresh container of the live
  deployment (its image, variables and network; no port, no volume, no traffic) with the command
  in a terminal (a login shell when there's none), sized by `cpu` (0.25–8) and `memory_mb`
  (256–16384) or the environment's own size, and removed when the terminal closes. The serving
  instances are never touched. Metered as an instance while it runs; capped and paused services
  have none. Opening one is `audit.console.opened` (whether a command was given and its size,
  never the command, which can hold a credential); Shell's "A copy of what's live". With
  `deployment` (`roll apps run -i --deployment dep_… -- sh`, Fly's `fly console --image`) it's
  another kept deployment's image and settings instead, the one that won't come up, to see why
  (the environment's variables as they are now; 404 for another environment's, 409 for one never
  built or cleaned up).
- **Single-page apps**: a static build (served by busybox httpd) whose `package.json` has a
  client-side router (`react-router-dom`, `@tanstack/react-router`, `vue-router`, …) is a
  single-page app (`Plan.spa`): roll's proxy answers a GET for a page (HTML, no file extension)
  that the app 404s with its `/index.html` and a 200, so deep links work (Vercel's and Render's
  rewrite). A missing file (`/logo.png`) stays a 404. `build.spa` or `roll.toml` `[app] spa`
  forces it either way.
- **JS workspace monorepos**: a service whose root directory (`apps/web`) is a package of a
  pnpm, npm or yarn workspace at the repo's root (`pnpm-workspace.yaml`, or `workspaces` in the
  root `package.json`) builds with the whole repo as its context, as Vercel and Railway build
  one: the install is the workspace's, once at the root (the lockfile and `packages/*` are
  there), the build runs the app's `build` script through the manager's workspace command
  (`pnpm --filter <name> run build`, `yarn workspace <name> run build`,
  `npm run build --workspace <dir>`), and the start runs its `start` script in its directory
  (`cd apps/web && exec npm run start`: npm ships in the image, so nothing downloads at a cold
  start; Yarn Berry's Plug'n'Play uses yarn). A command set in the service or `roll.toml` wins,
  and a root with its own Dockerfile keeps the root as its context. The plan (`POST
  /v1/apps/plan`) says so in its notes. With watch paths set, such a service also follows what its
  live build read elsewhere in the repo (Vercel's affected projects, `turbo-ignore`): the
  workspace's packages it depends on, transitively and by name (`packages/ui/**`), and the root's
  manifest, workspace file, lockfile, `turbo.json`, `nx.json` and `.npmrc`, kept on the
  deployment's plan as `watch_derived` when it builds. A change in `packages/ui` deploys the apps
  that use it and no other; a new dependency is picked up by the build that adds it (the app's
  own `package.json` is in its folder). `api.rs::a_repo_service_builds_its_plan_deploys_on_push_and_rolls_back_without_a_build`.
- **A push can skip its deploy** (Render's `[skip render]`): `[skip deploy]`, `[skip ci]` or
  `[skip roll]` (or `[ci skip]` and the rest the other way round), in any case, anywhere in the
  commit's message. The environment's log and the timeline (`deploy.skipped`, with the revision
  and the tag) say so; nothing is built.
- **Several folders at once** (Railway's monorepo import): New service's folder chips (the
  roots that build on their own) take more than one; with two or more, Deploy makes a service
  per folder, named after it (`apps/web` → `web`, a number after a name the project has), each
  watching only its own folder (`build.watch`: `apps/web/**`) and what its build reads elsewhere (below),
  with the same branch, links and variables, side by side on the canvas (`new-service.test.tsx`).
- **Watch paths** (monorepos; `build.watch`, `[app] watch`, the settings page): a push deploys a
  repo or Git URL service only when a path that differs between what the environment runs and
  the pushed commit matches one of its patterns (gitignore-style from the repo's root, roll code's
  CODEOWNERS matcher, so a node without roll code deploys every push; roll.toml's are read at the
pushed commit, the service root's for a Git URL too). For a Git URL the paths come
  from one shallow fetch of both commits with no blobs, trees compared by id (an unchanged folder
  isn't walked; past 10,000 paths, deeper than 64 folders, or if the fetch fails, the push
deploys, and the log says why). A Git host that takes no fetch filters gets the same fetches
whole. The environment's log
  says which pushes it skipped, and the hook answers `{ ignored }`. Nothing set: every push
  deploys, as before.
- **Pre-deploy command** (`run.pre_deploy`, `roll apps set --pre-deploy`, the settings page):
  once per deploy, after the image is ready and before anything starts, in a container of the
  new image with the deployment's variables on the project network (not the volume: the old
  instance may still have it), as Railway's pre-deploy command and Render's do. Its output is in
  the deploy log; a non-zero exit, a timeout (the build timeout) or a cancel fails the deploy, and
  the old one keeps serving. For migrations, which must suit both the old and the new code, and be
  safe to run again: when the service moves to another node meanwhile, the command starts over there.
- **One release across a project's services** (`run.release_after`, `roll apps set
  --release-after web`, roll.toml's `[app.run]` or `[apps.<name>.run] release_after`; Heroku's
  release phase, Fly's `release_command`, Northflank's release flows): a service names another of
  its project as its leader, so a worker never goes live on new code before web's migration ran.
  When one landing or Git push deploys both, the follower's deploy (a push's) waits for the
  leader's newest deployment of that commit in the same environment, whatever made it (the push,
  or a manual or API deploy of the same commit the landing matched). It builds as before, then waits at `ready`
  (`release.state: "waiting"`; the opened deployment says it waits for web to go live with the same
  push, `roll apps deploys` and the build log too) until the leader's deployment has passed its
  pre-deploy and gone
  live; only then does it switch, through the same compare-and-swap, with the image it built (no
  second build). Its own pre-deploy runs after the leader's release, unless it's the same command
  as the leader's, which ran once already: the log says it's skipped. When the leader's deploy
  fails, is canceled or is replaced by a newer push, or isn't live within `run.release_wait_s`
  (60–21600, 30 minutes when unset), the follower fails as `held_by_release`: its error and log
  name the leader's deployment ("the leader never went live" past the wait), and its
  `deploy.failed` event has `reason: "held_by_release"` and `leader`. Something newer going live
  in the follower's environment meanwhile passes it over (`superseded`); `…/cancel` cancels one
  that waits, and a rollback to it ("Put live") is a 409 while it waits. A follower deploy with no deploy of its leader for that commit (a deploy of the
  worker alone, a redeploy, a rollback, a push the leader's watch paths skipped) goes live as it
  always did, and the log says it isn't waiting. The wait is a row in the store (`release_waits`)
  that the follower's owner reads each few seconds with the leader's deployment, whichever node
  owns the leader: a restart or a takeover picks it up from the store (`resume_service`), and
  nothing waits in memory. A landing queues leaders' deploys before their followers'. The leader
  is named, so settings refuse one that isn't a service of the project, the service itself, or a
  cycle (`worker` after `web` after `worker`): 400s. A follower's build waiting for its leader
  has no URL of its own (it would run before the migration). Heroku's `release:` and Fly's
  `release_command` with several processes import as the web service's pre-deploy and
  `release_after` on the others. `api.rs::a_worker_goes_live_after_its_leaders_release`.
- **A preview's teardown command** (`run.teardown`, roll.toml `[app.run] teardown`; Heroku's
  `pr-predestroy`): once before a preview (ephemeral) environment is deleted, whether a person,
  roll previews' adapter or a closed pull request deletes it, in a container of its live
  deployment's image with its variables on the project network, as the pre-deploy command runs:
  a preview's own data cleaned up, its webhooks or OAuth clients removed. Two minutes at most
  (well under what a deleting client waits: roll previews' ten), once per deployment (a retried
  delete doesn't run it again), in a task a dropped request doesn't stop, so its container always
  goes; a
  non-zero exit or a timeout is said in the log and as `job.failed` (`command: teardown`), and
  the delete goes on either way. Never for a lasting environment. `api.rs`'s pre-deploy test.
- **A preview's first-deploy command** (`run.preview_seed`, roll.toml `[app.run] preview_seed`;
  Heroku review apps' `scripts.postdeploy`, Render's `initialDeployHook`, Railway's seed
  command): the app's own command, once in a preview (`pv-`, ephemeral) environment after its
  first deploy goes live, as a job (its row in the environment's jobs, its log `job:<id>`) in
  the app's image with the preview's own variables and links: its template previews (MySQL,
  MongoDB, RabbitMQ, "Templates in previews"), whose passwords nothing outside apps holds,
  filled without production's rows. It waits until those template previews take connections
  (a deployment live past its health check, none on the way; 5 minutes at most, then it fails
  saying which).
  - **Two seeds, one job each.** roll previews' project-level `seed`
    ([docs/previews.md, "Seeds"](../previews.md#seeds)) fills roll's branched data (Postgres
    branches) before anything serves it; `run.preview_seed` is the app's own first-deploy
    command. In order: previews' `seed` on the fresh branches, then the deploy, then
    `preview_seed`. On a previews reset: the data branched again, then apps' data reset (below),
    then previews' `seed`, then the redeploy, then `preview_seed` again.
  - **A data reset** (`POST …/environments/{env}/data/reset`, roll previews' reset; `pv-` only):
    each template preview of the environment's is emptied, deleted (its instances, then its
    volume, as any environment's delete) and made again as at its making (an empty volume, new
    sealed passwords, deployed), and the seed is set `due` again, for the next deploy that goes
    live (the one that carries the new passwords). Safe twice; with no template previews nothing
    is emptied. A seed still under way is cancelled (its job stopped), and keeps the reset's
    time, so a run-again landing before the reset's next write still waits for what the reset
    leaves. A template preview that was left out at the deployment's cap is made again as a new
    one is, so a reset tries it again ("Templates in previews", "Bounded per node").
  - **Run it again** (`POST …/environments/{env}/preview-seed`, `roll apps seed -e pv-…`,
    `apps_run_preview_seed`; any writer, who may run any job there; Render reruns a deploy hook,
    Heroku only by recreating the review app): a `failed` or `cancelled` seed (or a `skipped` one
    that now has a command, no volume and no linked database left out) is set `due` again, a
    compare-and-set from what it read (a reset's time kept), and runs now when the live
    deployment is the one it
    would run from (live, awake, none on the way, nothing changed since it went live), else after
    the next deploy goes live. One that succeeded runs again only on fresh data (a reset: 409
    saying so), one under way is a 409, one already `due` a 200 that changes nothing.
  - Never in production, a lasting environment or a person's own ephemeral one, and never twice
    for one environment as made, short of a reset: the switch that puts its first deployment
    live writes the record (`due`) in the same transaction, and only the service's owner moves
    it on, each move a compare-and-set from what it read, with ownership checked again before
    the job starts and before its end is written. A restart or a takeover runs a `due` one and
    calls one a lost node had started interrupted; the old node never writes over that. A new
    environment of the same name is a new record.
  - The command is always the repo's: the service's settings with `roll.toml` at the default
    branch's head on top, never the change's (the landing rules' "read from the default
    branch's head"). What it runs is the preview's build: a fork's preview runs the repo's
    command in the fork's image (its `db/seeds.rb`), against its own empty template previews
    only, as its web process runs with the same variables and egress. So an author can't try a
    new seed command in their own preview (Heroku and Render read the change's file); that's
    the price of a fork never choosing it.
  - A service whose data is its own volume (`run.volume`) doesn't run it: a job doesn't mount
    the volume, so the seed would fill the job's own filesystem and vanish. It's `skipped`, and
    the environment says why ("a job doesn't mount the volume: a seed fills linked databases
    only").
  - Nor does one whose linked template database was left out at the deployment's cap ("Templates
    in previews", "Bounded per node"): the app's command would fail on a missing variable,
    saying nothing about why. It's `skipped` with "a linked database was left out at the
    deployment's cap", naming it, and Run it again is a 409 saying the same. When the preview's
    next deploy takes the database back in, the seed is set `due` again and runs after that
    deploy goes live; a data reset does the same.
  - Where it is shows on the environment (`preview_seed`: `due`, `running`, `succeeded`,
    `failed` or `skipped` with why); a failure is said in the environment's log and as
    `job.failed`, and the deployment stays live. A preview's Overview says so
    ("This preview's first data is missing") with why, "See why" (the job's output, in Jobs) and
    "Run it again" on a failed, cancelled or skipped one; it says the environment's `left_out` too
    (a template's preview left out, and how it's tried again) and `restore_refused` (why no backup
    is restored into it). Both settings are in the service's Settings, under Start ("In a new
    preview", "Before a preview goes"). `roll apps seed
    --follow` prints the job's output to its end (running it again first when it failed, was
    cancelled or skipped) and exits as the job did. The importer carries app.json's
    `scripts.postdeploy` into it. `api.rs::a_previews_seed_runs_once_after_its_first_deploy`,
    `api.rs::a_previews_data_reset_empties_its_template_previews`,
    `roll-cli/tests/apps.rs::a_previews_failed_seed_is_run_again_and_followed`, the dashboard's
    `components/resource/service/model.test.ts`.
- **Deploy another revision once** (Render's, Railway's and Vercel's manual deploys; Deploy's
  options, `roll deploy --revision`): `revision` is a commit, or a branch or tag by name. A
  repo service takes a full or short sha or a branch; a Git URL service a full commit, or a
  branch or tag its remote lists (a tag peeled to its commit), the message saying which
  (`branch feature-x at 1a2b3c4d5e6f`). It's one deploy: the environment keeps following its own
  branch, so its next push deploys that again.
  `api.rs::a_public_git_url_deploys_its_branch_and_follows_new_commits`.
- **Redeploy** (`POST …/redeploy`, `roll apps redeploy`, the Overview's "Deploy them" once
  changes of variables or settings wait for a deploy): the active image again with the service's
  current run settings and
  variables, same revision, no build. It's how a `roll up` service takes new variables.
- **Retries**: `POST …/deploys` takes an `Idempotency-Key`; a retry answers the first call's
  deployment. roll keys its own deploys in the same table (`deploy.rs`, `OWN_KEYS`), so a caller's
  key that starts like one of them is a 400.
- **Instant rollback**: the old image is still in the registry, so a rollback is a rollout with
  no build: seconds, not minutes. On real Docker, v1 answers again from its own image after v2,
  and once v2 is pruned past what's kept, a rollback to it says to deploy its revision again
  (`docker.rs::a_rollback_runs_the_old_image_and_a_pruned_one_is_refused`).
- **A failed deploy says why**: a build's failing step (how it ended, and that step's last line
  of output, as BuildKit said it), not only its exit code; a rollout that fails copies the new
  instances' output into the deploy's log and its last line into the deployment. What the app or
  the build printed is `error_detail`, shown to its owner and never sent out: the commit status,
  the `deploy.failed` event and its notifications carry only roll's words (a stack trace or a
  printed connection string must not reach a public repo's checks or a chat). While the
  health check waits, the sandbox's listening sockets are read: an app on its port but only on
  loopback fails once it stays so for 10 s ("listen on 0.0.0.0:8080"; MongoDB's image listens
  on 127.0.0.1 while it makes its root user). A service whose `health_timeout_s` is longer than
  the default 60 (templates' 300) says its start is slow, and may stay on loopback until that
  deadline: stopping a database part way through its first init leaves a data directory its image
  never initializes again. One on another port is named when it times
  out ("listens on 0.0.0.0:3000, not on port 8080: listen on $PORT"), as Render's "no open ports"
  (`api.rs::a_deploy_that_fails_its_health_check_leaves_the_old_one_serving`, `docker.rs::an_app_on_loopback_fails_its_deploy_saying_so`).
- **What's kept to roll back to**: each environment's newest 10 built deployments
  (`ROLL_APPS_KEEP_DEPLOYMENTS`), its live one, any pending, live or ready (a no-traffic deploy),
  and any that ended in the last day (draining, skew protection) unless its environment was
  deleted. Every ten minutes the service's owner prunes the rest: still in the history (paged with
  `?before=`), `pruned_at` set, its image, static site and build log gone once no deployment left
  names the image (a promotion or a rollback runs the same one). A rollback to a pruned one is a
  409 saying to deploy its revision again; the dashboard and `roll apps deploys` show it as pruned
  (`api.rs::old_deployments_are_pruned_past_what_an_environment_keeps`). Before this, nothing but
  a service's deletion removed an image: every push, and every deleted preview, kept its own.
  A **pinned** deployment (Heroku's releases, Vercel's retention exceptions; `POST
  …/deploys/{dep}/pin`, an opened deployment's "Keep it for good", `roll apps deploys --pin DEP`, MCP's
  `apps_pin_deploy`) is never pruned, nor counted toward the ten, so a known-good release stays
  one rollback away however many deploys follow; `DELETE …/pin` lets it go again, and a pruned one
  has nothing to pin (409). Both are audited. An environment's `keep_days` (1–90; Settings'
  "Keep older versions for", `roll apps env --set keep_days=30`; Vercel's retention by age) keeps every
  built deployment of those days too, however many deploys come.
  A folder upload's **source** (Vercel's Source tab) is kept with its deployment once it built,
  and goes when the deployment is pruned or the service deleted: `GET …/deploys/{dep}/source`
  lists its files and `?path=` reads one (UTF-8, at most 1 MiB), the opened deployment's "The files
  that were sent",
  `roll apps deploys --source DEP [--path FILE] [--out FILE]`,
  MCP's `apps_deploy_source`; source can hold credentials, so reading it is `reveal`. It's
  unpacked by roll-fetch's hostile-tree rules (at most 512 MiB, two reads at once a node) into a
  directory of the request's own, and only the tree is read, never the environment a bundle can
  carry; a file named as a secret's (`.env*`, private keys, `.npmrc`, `.netrc`…) is never listed
  or read, whatever an older client uploaded; a link is listed, never followed. A repo's deployment has its commit instead, an image's none.
  Each hour its owner meters the kept bundles' bytes as stored data (`stored_gb_hours`, priced as
  stored logs and build caches are). A static build's **output** (Vercel's Output tab) is read the same way
  from its site's own index, no unpacking: `GET …/deploys/{dep}/output` and `?path=`, the
  opened deployment's "The files it serves", `roll apps deploys --build-output DEP [--path FILE] [--out FILE]`,
  MCP's `apps_deploy_output`.
  The list is narrowed in the database (Vercel's Deployments filters): `?status=` (`failed`,
  `active`…), `?actor=` and `?q=` (in its message, or the start of its commit) on `…/deploys`, and
  `GET /v1/apps/services/{id}/deploys` lists every environment's at once (previews' too); the
  search and choice of state in Deployments, MCP's `apps_list_deploys` and `apps_service_deploys`.

### The runtime: scale to zero, wake on request

- **What a visitor sees when roll answers instead of the app**: one small page with the Horizon
  mark (`assets/horizon.svg`, `@roll/brand`'s export, a test keeps it equal), dark or light as
  their system is: "Starting up" or "Restarting" (503, `Retry-After`, and it reloads itself after
  5 s), "Paused" (402, the project's spend limit), private (401), not deployed (404). An app's
  failure (a connection closed before it answered) is a 502 that says so without the error, which
  goes to the environment's log.
- **A request that finds its instance gone** (killed or out of memory, before roll noticed:
  nothing listens on its port, or a kept-alive connection to it broke and the instance is gone:
  the runtime says it isn't running, or, since a runtime learns of a kill a moment late, nothing
  accepts a fresh connection to it; one that accepts is alive, slow or closing the connection
  itself, and gets a 502, nothing counted against it) goes, if it's a GET, HEAD or OPTIONS with no body (by its headers and the body
  itself: a safe request, which RFC 9110 lets be repeated, as browsers do when a reused connection
  closes), once more to a fresh instance (Fly's proxy retries the same way), the instance counted as
  crashed and the environment's log saying so (and why, when no fresh one starts); a request
  with a body gets the "Restarting" 503, never sent twice
  (`api.rs::a_get_to_a_vanished_instance_goes_to_a_fresh_one`, with `Fake::vanish`: a kill roll
  isn't told of). The fake runtime's kill ends kept-alive connections too, as the kernel's does.

- **The waking proxy** (Knative's activator, Fly's proxy) runs on the service's owner node. A
  request for a service with no running instance is held (up to `wake_timeout`, 60 s, then a
  503 with `Retry-After`), one wake starts, and every held request goes through as soon as the
  instance answers its port. Requests arriving while it wakes join the same wait; nothing
  starts twice.
  - The wake runs on its own task, so a client that goes away mid-wake leaves nothing half
    started. At most 1,000 requests wait per environment (more get a 503 with `Retry-After`),
    and after a failed wake the requests behind it get its error for a backoff (1 s doubling to
    30 s) instead of each trying again. Calls to Docker have timeouts, so a hung daemon fails a
    wake instead of holding it.
  - An instance that dies on its own (killed, out of memory) is noticed by the next reaper tick,
    or by the proxy when its port refuses a connection (a 503 with `Retry-After: 1`); the next
    request starts a fresh one.
  - A service with a volume has one writer: a rollout stops the old instance and keeps the
    environment locked until the new one is live, so requests wait for the new deployment
    instead of starting the old one on the volume.
  - Deleting an environment deletes its row first, then tears down its live state, which
    refuses to make or adopt anything afterwards. A node that loses a service's lease cancels its
    deploys in flight and doesn't switch an environment it no longer owns; on a shared cluster
    backend the switch is fenced too (`fences`: the service's lease epoch, checked in the
    switch's own transaction), so an older owner finishing late can't move the pointer.
    The next owner begins them again, but after three runs that ended with their node
    (`deployments.runs`; a node that stops in good order says that its run ended) a deploy fails.
- **Idle states**, cheapest last:
  1. **running**: serving, billed per second of CPU and memory it actually uses.
  2. **suspended**: after `suspend_after` (default 30 s) without a request, the instance is
     frozen (Docker `pause`, the cgroup freezer: memory kept, no CPU). Resuming takes
     milliseconds. Not billed to the user; roll pays for the memory, so it lasts only until
     `sleep_after`.
  3. **stopped**: after `sleep_after` (default 10 min) the instance stops. Its container stays
     created, so waking is a start of the app, not a pull or a create. This is the cold start.
  An HTTP service with `min_instances: 0` reaches stopped; `min_instances ≥ 1` keeps that many
  running (no cold starts, billed while up).
- **Why tiered** and not one idle timeout: most wakes come soon after the last request
  (a user clicking around, a webhook burst), and a frozen process answers them in
  milliseconds; the long tail of idle time costs nothing because it ends stopped. This is Fly's
  suspend/stop split, done with the freezer locally.
- **On the fleet** (`ROLL_APPS_RUNTIME=fargate`, `runtime/fargate.rs`), instances are Fargate
  tasks, with the isolation of docs/cloud/README.md's "Isolated work" but no template:
  - A task definition per deployment image, registered by roll and reused: family
    `roll-apps-<service>-<hash>` (the hash over the image, the size, the port, whether a start
    command replaces the image's own, the roles, the log group, the architecture, the guard and
    its idle). `app` has the image's own entrypoint (or `sh -c <start>`), `awslogs` to
    `ROLL_APPS_FARGATE_LOG_GROUP`, the execution role, and a task role only if one is set (none
    by default: no AWS credentials in the task). A web task also has `guard`, roll's small image
    (`roll-fetch proxy`, `ROLL_APPS_FARGATE_GUARD_IMAGE`): the only port nodes reach is its
    `ROLL_APPS_FARGATE_PORT` (the stack's PreviewPort, 9970, the one the isolated subnets'
    security group and network ACL admit, as for previews), forwarded to the app's own port
    over the task's shared localhost; it ends the task once nothing has moved for well past the
    service's `sleep_after` (never for `min_instances` above 0), so a task whose node went away
    still stops. `create` registers or finds it and runs nothing.
  - `start` is `RunTask` (awsvpc, `ROLL_APPS_FARGATE_SUBNETS` and `_SECURITY_GROUP`, on demand,
    `startedBy roll-apps-<service>`, tags `sh.roll.apps=<service id>` and
    `sh.roll.apps.instance=<name>`). It waits for RUNNING and answers the task's private address
    on the guard's port, which the owner's proxy health-checks and forwards to as it does a
    container's. `stop` is `StopTask` (SIGTERM, then SIGKILL after the task definition's 30 s
    `stopTimeout`), and the next start is a new task. `wait` polls `DescribeTasks` to STOPPED and
    answers the `app` container's exit code (cron runs, jobs, pre-deploy commands). `list` is
    `ListTasks` by `startedBy` with tags, so a node that takes a service over finds an earlier
    owner's tasks and stops them.
  - **Variables never go in a `RunTask` request** (it shows in `DescribeTasks` and CloudTrail).
    Each start writes them to an object of its own, `<prefix>env/<instance>-<random>.env` in the
    stack's bucket, and the request names only its ARN as the `app` container's environment
    file. ECS reads it with the execution role before the app starts, and roll deletes it as
    soon as the task is RUNNING (or stopped, or failed to start). This is code-preview's bundle
    with ECS as its `fetch`. It was chosen over a `fetch` container because an app keeps its
    image's own entrypoint (sourcing an env file needs a shell, and distroless images have none)
    and no roll image goes in the task. An environment file is one line per variable, so a value
    with a line break (a PEM key) comes from the deployment's own secret instead (below).
  - Public images are pinned by a manifest `HEAD` on their registry (anonymous, or with the
    registry's anonymous token), through a client that refuses private addresses.
  - Fargate can't freeze a task, so there the states are running → stopped (`can_suspend` is
    false, and `settle` does nothing: no CPU boost, the size is the task's). A cold start is a
    task launch, so services that must answer instantly set `min_instances: 1`. Measured on
    2026-12-29 with a small Node app (80 MB image): 21 to 26 s from the request to its answer, of
    which 4 to 7 s are the task's network interface, 6 to 13 s its machine, 4 s the pull and under
    1 s the app. So a deploy's health-checked task isn't stopped after the switch, as it is where
    an instance can be frozen: it serves until `sleep_after`. A warm window (a task kept up a few minutes past
    `suspend_after`, unbilled) isn't built: an idle task stops at `sleep_after`. The fast path on
    the fleet is in `## Next`: Firecracker microVM hosts with snapshot restore (what Fly and
    Lambda SnapStart do), behind the same `Runtime` trait.
  - Metering: `usage` answers nothing on Fargate (a task's cgroup isn't read). Fargate bills size
    × time, so the meter charges the allocation while an instance runs (its CPU × seconds and
    its memory).
  - Settings (`runtime::aws::FleetConfig::from_lookup`): `ROLL_APPS_RUNTIME=fargate` (default
    `docker`), `ROLL_APPS_FARGATE_CLUSTER`, `_SUBNETS` (comma separated, the isolated subnets),
    `_SECURITY_GROUP` (the isolated one), `_PORT` (9970), `_GUARD_IMAGE`,
    `_EXECUTION_ROLE`, `_TASK_ROLE` (optional), `_LOG_GROUP`, `_PUBLIC_IP` (`1`), `_ARCH`
    (`ARM64` or `X86_64`), `ROLL_APPS_CODEBUILD_PROJECT`, `ROLL_APPS_ECR_REPO` (`apps`),
    `ROLL_APPS_BUCKET` (default `ROLL_S3_BUCKET`), `ROLL_APPS_PREFIX` (`apps/`) and `AWS_REGION`.
    Unset, rolld runs and builds on Docker as before.
- **Autoscaling**: the owner counts requests in flight per instance every second; the target is
  `concurrency` (default 50) in flight per instance. Instances needed = ceil(in flight /
  concurrency), between `min_instances` and `max_instances`, scaling up at once and down only
  after 60 s below target (no flapping). Workers run exactly `min_instances` (at least 1).
- **Workers** have no port and no proxy: they run `min_instances` (default 1) and restart on
  exit with backoff (1 s doubling to 60 s). A crashed instance waiting out its backoff counts
  toward the floor, so nothing new is made in its place meanwhile (which would skip the backoff
  and, once it started again, run two where one was wanted).
  Crashed ones beyond what's wanted (a backlog fell while they waited) are removed, not started
  again to be scaled in; their crashes stay in the crash list.
- **Commands on a schedule on any service** (Heroku Scheduler, Vercel crons): `run.schedules`,
  at most 20 of `{name, schedule, command, timezone?, timeout_s?}` (Jobs' "On a
  schedule", `roll apps jobs --schedule NAME --at "0 3 * * *" --command …`, roll.toml
  `[[app.run.schedules]]`), so a nightly cleanup doesn't need a cron service of its own. The
  owner's reaper pass starts each due one as a job of the live deployment (`jobs`: its
  variables, its network, its log `job:<id>`), skips it while the last job it started still
  runs, and counts a schedule from when it's first seen, so nothing is made up for the time
  before it existed or while the environment was paused. An environment's own run can set its
  own list. A start that fails (spend limit, five jobs already running) is said in the
  environment's log. The environment's `schedules` say when each is next due and the job it last
  started (Heroku Scheduler's "Next due"): Jobs shows both with a Run now (the same
  command as a job, its schedule untouched), `roll apps jobs` lists them.
  A schedule that no date matches (`0 0 30 2 *`, the 30th of February) is refused where it's set, in
  the API and in roll.toml, a cron service's too; one that was set before stays as it is and never
  runs, which the environment's log says once. vercel.json's are left out of the deploy, its log
  saying so.
- **An environment whose schedules don't run** (Heroku review apps don't get the scheduler):
  `scheduled: false` on an environment skips what falls due on it, a cron service's schedule and
  `run.schedules` alike, and nothing is made up when it's turned back on. Deploys and Run now
  still go, so a broken cron build in a change still shows. roll previews sets it on its pv-
  environments unless the project's rule turns their crons on, so a preview doesn't email real
  users from its copy of the data on a schedule nobody watches
  (`api.rs::cron_fires_on_its_schedule_and_skips_while_the_last_run_goes`).
- **Schedules that call a path** (Vercel's crons): a web service's schedule can be `{name,
  schedule, path: "/api/cron"}` instead of a command (`roll apps jobs --schedule NAME --at …
  --path /api/cron`; in Jobs, a "command" starting with `/`). Each due time the owner
  GETs it through the environment's own proxy (it wakes a sleeping service), past its allow
  list, firewall, rate limit and access gate (`public::Scheduled`, an extension no client can
  send), with `User-Agent: roll-cron/1.0` and `Authorization: Bearer $CRON_SECRET` when the
  environment has a `CRON_SECRET`, as Vercel sends it; with `auth: "oidc"` (Cloud Scheduler's OIDC
token) it's roll's token for the service instead, as a push carries it ("A stream pushed to a web
service"), and a call the issuer gives no token for is `cron.failed` saying so. A call still out skips the next due time;
  each call's status and time are the schedule's `last_call`; one that answers 4xx/5xx or not at
  all (`timeout_s`, default 300) is `cron.failed`, naming the path. vercel.json's `crons` become
  `vercel-N` schedules at build time unless the service already calls that path, so an app from
  Vercel keeps them. `api.rs::a_web_service_runs_a_command_on_its_schedule`.
- **Cron jobs** are a service type with a schedule (five-field cron, in `run.timezone` — IANA, its daylight saving kept, Cloud Scheduler's — or UTC). Each run is a fresh
  instance of the active deployment that runs to its exit, with a timeout (default 1 h) and its
  output as a log; a run that is still going when the next is due is skipped (Railway's rule).
  Each run is read on its own (`…/runs/{run}`), its output is its own (`…/runs/{run}/logs`: its
  container's lines, named by the run's id, which stay in the environment's log for drains, so
  read as that log is), a hung
  one is canceled (`…/runs/{run}/cancel`), and a run a dead node left `running` fails with its
  `cron.failed` when the service is taken over, instead of holding every later run back; `roll
  apps runs [--now | --logs RUN [--follow] | --cancel RUN]`, and Jobs, a cron service's own runs
  among them, opens one's output (Render's, Cloud Run Jobs').
  A run that fails or times out is tried again as `run.retries` (0–5; Cloud Run Jobs'
  `--max-retries`; `roll apps set --retries`, Settings' "Try again when it fails") allows: after 30 s,
  then twice
  as long each time (10 min at most), each try its own run with its `attempt`, and only the last
  failure is a `cron.failed` (a team hears about a run that kept failing, not each try). A
  canceled run isn't tried again, nor one whose service moved or whose environment was paused
  meanwhile. `a_failed_cron_run_is_retried_and_only_the_last_failure_is_an_incident`.
  The schedule lives with the service and fires on the owner node; roll tasks wasn't used for
  this because a cron run must start an instance on the owner (a runtime action, not a webhook
  delivery), and keeping the schedule next to the deployment keeps a rollback's schedule right.
- **Resources**: `cpu` (0.25–8 vCPU) and `memory_mb` (256–16384) per instance, as Docker
  `--cpus`/`--memory` (no swap) and a pids limit, or the Fargate size rounded up (the default
  0.5 vCPU and 512 MB is a 0.5 vCPU, 1 GB task). On Docker `/dev/shm` is half the memory, not
  Docker's 64 MB (a headless Chrome's tabs and PyTorch's data loaders crash on 64 MB); tmpfs
  pages count against the instance's own memory limit, so it costs nothing on its own. Fargate
  has no such setting.
- **How full a volume is** (Railway's and Render's disk charts): measured once an hour on the
  service's owner (`Runtime::volume_used`: on Docker `du -skx` in a helper container that
  mounts it read-only, after `docker volume inspect`, since `-v` would make a missing one), kept
  in `state` and answered as the environment's `volume_used`; Numbers' "Disk" shows
  it. Passing 90% of its size is `volume.full` (notified by default) once, again
  only after it went under 80%: a host without disk quotas doesn't stop a volume growing past
  its size, and a full disk takes its database down. Each hour's size is kept too (90 days,
  `volume_hours`), so Numbers' "Disk" charts it against its size and says when it'd be full at its last
  week's pace, before `volume.full` fires. **Egress per minute** is in Numbers' "Over time" ("Traffic
  out": the proxy's bytes answered, what egress is billed by) and the Prometheus text.
- **Volumes**: a service may have one volume (a mount path and a size). Locally it's a named
  Docker volume `roll-apps-vol-<service>-<env>`; a service with a volume runs at most one
  instance (`max_instances` is forced to 1, as on Railway), the old stopped before the new
  starts. A **shared** volume (`volume.shared: true`, Settings' "Shared by all instances"; Cloud
  Run's NFS and Cloud Storage mounts) is mounted by every instance instead: the service scales
  past one, deploys overlap (rollout steps, approvals, holds, deployment URLs and no-traffic
  deploys work as without a volume), and backups read it as ever. Writers at once are the app's
  to coordinate: a CMS's uploads or a cache, never SQLite. Instances run on the environment's
  owner, so locally one named volume is every instance's. On the fleet it's an EFS access point
  per service and environment (in `## Next`). `model::tests` (`a shared volume: many
  instances`).

### Isolation

- Customer code never runs on a fleet node: instances, cron runs and builds are Fargate tasks
  and CodeBuild builds. Locally they're Docker containers with no host mounts (sources are
  copied into the build context, never bind-mounted), CPU and memory limits (memory without
  swap), a pids limit, `no-new-privileges`, Docker's default seccomp/AppArmor profiles, and the
  capabilities nothing here needs dropped (`NET_RAW`, `MKNOD`, `AUDIT_WRITE`, `SETFCAP`). Disk
  isn't capped locally: a writable-layer quota (`--storage-opt size=`) and `volume.size_gb`
  need overlay2 on XFS with project quotas, which a plain ext4 host doesn't have; on the fleet
  Fargate's ephemeral storage bounds it.
- **A sandboxed runtime on a Docker node** (Cloud Run's gVisor, Fly's Firecracker VMs):
  `ROLL_APPS_DOCKER_RUNTIME=runsc` (any OCI runtime in the Docker daemon's `runtimes`; unset, the
  daemon's default) is the Engine API's `HostConfig.Runtime` (`--runtime` over the CLI) of every
  container that runs a customer's code or reads its bytes: instances and their sidecars, cron
  runs, jobs, pre-deploy and teardown commands, sandboxes, and the containers that read an
  image's files or a volume. `roll apps shell` and a sandbox's commands are `docker exec`s into
  those containers, so they run under it too. roll's own helpers (network sandboxes, wakers, link
  and egress relays, the scanner) run no customer code and keep the default. At start rolld asks
  the daemon (`GET /info`'s `Runtimes`) and refuses to start when it has no runtime of that name,
  naming the variable and the runtimes it has. `GET /v1/apps` shows it (`node.oci_runtime`).
  - Builds: BuildKit runs a Dockerfile's `RUN` steps itself, with its own runc (in the project's
    `docker-container` builder), and Docker can't give them another runtime;
    roll starts no container of its own for a build step. Sandboxing builds is the host's choice: a
    BuildKit worker that itself runs under runsc (`docker buildx create` with such a worker). On
    the fleet, builds are CodeBuild's.
  - What changes under gVisor: runsc moves a container's addresses into its own network stack, so
    a second container joined to its network namespace finds no network there. Under any runtime
    but runc, crun and youki, network sandboxes are off, as with `ROLL_APPS_NETNS=0` (unless that
    is set; don't set it to 1 under runsc). So a wake starts the app with a network of its own
    (the slower cold start in "Measured"), and a sleeping instance wakes only through rolld (no
    waker for private callers). Closed networks keep the host's gateway, as they do with sandboxes
    off. Sidecars are refused, because they share the instance's localhost. A tunnel to another
    port of the app reaches it at its address on its network, so a port bound only on its
    loopback isn't reached. roll previews' screenshots of an instance are skipped, as on the
    fleet. roll sets no host networking and no sysctl on a customer's container, so nothing there
    changes. CPU and memory are still read from the container's cgroup, which under runsc also
    holds gVisor's own processes (some tens of MB).
- **The metadata endpoint, checked at start.** A container on an open environment's network
  reaches what the host reaches, and on a cloud VM that includes the metadata endpoint
  (169.254.169.254), which hands out the VM's credentials. At start rolld probes it from a
  container like an instance's: busybox under the instances' runtime, on a network made as an
  open environment's is, both named `roll-apps-probe-<random>` and labelled
  `sh.roll.apps=probe`, and removed whatever happens. The probe sends a GET with GCP's and Azure's
  headers to the paths AWS, GCP, Azure, Hetzner, DigitalOcean and OpenStack serve, and AWS's
  IMDSv2 token `PUT`, each with a 2 s limit. When one of them returns data, rolld logs an error
  and `GET /v1/apps` shows `node.metadata_endpoint: "reachable"`. The other values are `blocked`
  (nothing returned data), `checking` (the probe is running) and `unchecked` (skipped with
  `ROLL_APPS_METADATA_CHECK=0`, or the probe couldn't run). Closed environments and builds never
  reach it (their networks have no route out, and their proxies dial public addresses only). To
  close it for open environments' instances:
  - AWS: require IMDSv2 with a hop limit of 1 (`aws ec2 modify-instance-metadata-options
    --instance-id <id> --http-tokens required --http-put-response-hop-limit 1`, or
    `MetadataOptions` in the launch template). The token's answer can't cross Docker's bridge,
    so a container gets only 401s, and the probe says `blocked`.
  - GCP and Azure have no hop limit, and the header they ask for is one any container can send:
    block 169.254.169.254 from Docker's networks on the host (`iptables -I DOCKER-USER -d
    169.254.169.254 -j REJECT`).
- Variables reach a container as values of the Engine API's create call: never argv, never a
  file, and multi-line values (PEM keys) work. Only over the CLI (a daemon that isn't a local
  socket) do they go through a 0600 env file, removed right after the create; that path refuses
  a value with a line break.
- Every container, network, volume and image roll apps makes is named `roll-apps-…` and carries
  the label `sh.roll.apps=<service id>`, so leftovers are found and removed by exact name.
- **Networks' addresses** (on your own host; `runtime/subnets.rs`, `roll_net::subnets`). Every
  network roll apps makes takes its subnet from a range of roll's own, `ROLL_APPS_NETWORKS`
  (`--apps-networks`), by default `10.252.0.0/16`, never from Docker's default pools. Those are
  shared by every network on the host and hold about 30 (a /16 or a /20 each), so a node topped
  out at about 30 environments, previews included, and then every network Docker made, roll's or
  anyone's, failed with "all predefined address pools have been fully subnetted" (ai-server,
  2026-12-01 and 12-02). Sizes:
  - an environment's network (open or closed) is a /24, 254 addresses: it holds the instances
    of the project's services in that environment (a sandbox's address each; sidecars and
    wakers share it), one service at `max_instances`' cap of 100 twice over while a deploy
    overlaps, plus its jobs, sandboxes, runs, relays and peer;
  - a project's builder's network is a /28 (14): its builder and its rolld's two build relays
    (the proxy's and the layer cache's). One a project that built on the node: the default /16
    holds 4,096, fewer by sixteen for every environment;
  - every other network (a closed build's, a sandbox's own, a private network peer's way out,
    the metadata probe's) is a /27 (30).

  So a node holds 256 environments in the default /16, fewer by one for every eight small
  networks. Blocks are taken lowest first, so small ones pack together and leave the /24s whole.
  The search reads every network's subnet on the host (another rolld's too), and when another
  process takes the chosen one first ("Pool overlaps") it looks again. Networks made before this
  keep their Docker-pool subnets until their environment goes. Each product has its own range:
  Postgres projects `ROLL_PG_COMPUTE_NETWORKS` (`10.251.0.0/16`), apps `10.252.0.0/16`, previews
  `ROLL_PREVIEWS_NETWORKS` (`10.253.0.0/16`). rolld refuses to start when apps' range overlaps
  either of the others or a route of the host's (a VPN's, a LAN's; Docker's own networks
  aside). To change it, set `ROLL_APPS_NETWORKS` to an IPv4 range from a /8 to a /22 that the
  host doesn't route, for example `10.240.0.0/14` for 1,024
  environments. Change it only on a node with no environments: existing networks keep their
  subnets, and a network outside the new range isn't moved.
  Every network carries `sh.roll.apps.home=<rolld home>/apps` too: at start rolld removes its own
  home's networks that nothing is on (stopped containers count) and that are more than five
  minutes old, with their relays (an environment that went while rolld was down, a sandbox's
  left behind). It never removes another home's network, nor a builder's (the build networks'
  sweep removes those with their builders), nor the retired `roll-apps-build`.
  Containers (instances, sandboxes, sidecars, relays, helpers, the metadata probe) and volumes
  carry the same label, so `docker ps -a`, `docker volume ls` and `docker network ls` with
  `--filter label=sh.roll.apps.home=<rolld home>/apps` list everything a home made but
  BuildKit's builders (buildx makes those). The images it builds and the image scanner's
  short-lived containers carry it too (review 28), from a builder that knows its home (rolld's
  does: it's beside its layouts).
- A service's variables reach only its own instances. They're stored sealed
  (the deployment key rolld holds, `ROLL_SECRET_KEY` or the same key wrapped or sealed, AES-256-GCM;
  a rotation's previous and next keys open them too, docs/secrets.md "Key rotation"; only a node
  with no deployment key uses a key file under `<home>/apps/key` made 0600 on first start; a node
  given the deployment key since, such as one whose key came from a key service before rolld read
  that for apps, still opens what the file sealed, after the deployment's keys, and seals with the
  deployment key only; its start logs that once, and the file stays until you remove it). While
  any key but the current one opens, every node's reseal seals each kept value again with the
  current key, deployments' copies, logins, targets and links included (`reseal.rs`), and `GET
  /v1/apps/health` (`roll apps health`) says `"resealed": "all"` once a pass finished that
  resealed nothing and opened every value (a pass that moved anything is confirmed by another), so the previous key or the key file can go (and the pass started after
  every node on the old key stopped being live: each node writes a heartbeat a minute, live for 5
  minutes after; docs/secrets.md, "Key rotation")
  (`api.rs::a_rotated_key_reseals_what_apps_keeps_so_the_previous_key_can_go`). Never
  logged, and never in a `RunTask` or `StartBuild` request (a task's come from its
  own environment file, a build's from its own Secrets Manager secret, each deleted once read; an
  environment file a node died before deleting is swept by any node every ten minutes once it's
  twice the start timeout old, `Runtime::sweep`).
  They're returned in the clear only by the `reveal` route.

### Networking

- **Public URLs**: every service in an environment gets
  `https://<service>-<project>[-<env>].up.roll.site` (production omits the env, and the project
  is left out when it has the service's name, as `roll up` names both; a taken name
  gets a 4-character suffix). The name can be changed, as Railway's can: in
  Domains, `roll domains rename NAME`, or `hostname` in `PUT …/environments/{env}`
  (`an_environments_generated_name_can_be_changed`). The old name stops answering at once and is
  anyone's after. A few names are roll's (`www`, `api`, `status`…), and a name with `--` would
  read as a deployment's own (`<id>--<name>`). Where custom domains' CNAMEs name the old one
  (locally; the fleet's target is fixed), the rename waits until they're removed. `up.roll.site` keeps apps off the bucket namespace
  (`<bucket>.roll.site`) and on roll.site, which only serves user content. On roll.sh it's DNS only,
  straight to the edge, which has the wildcard's certificate from ACME DNS-01 like the other site
  names (Cloudflare's own covers one label: proxying `*.up.roll.site` takes Advanced Certificate
  Manager, a fixed $10 a month, and `Host::proxied` saying so). There's no plain HTTP there, so an
  address is `https://`. Locally the domain is
  `apps.localhost` on the apps listener (`ROLL_APPS_LISTEN`, `127.0.0.1:7080`), and each service
  can also get a port of its own (`ROLL_APPS_PORTS=58100-58199`) so it opens on a machine without
  wildcard DNS (a Tailscale name).
- **Your app's own cookies**: at any roll.site address (an app's, a preview's), start the name of
  a session's cookie with `__Host-`, so that browsers keep it for that address alone. Such a cookie
  needs `Secure` and `Path=/`, and has no `Domain`:

  ```
  Set-Cookie: __Host-session=<value>; Path=/; Secure; HttpOnly; SameSite=Lax
  ```
- **Notifications** (`…/projects/{project}/notifications`; the project's Settings → Notifications): a project's
  failed deploys and crash loops, and whatever waits on a person (`rollout.waiting`: a manual
  rollout's step passed; `deploy.ready`: a deployment built beside the live one, under a hold or
  `no_traffic`), and when asked every new live deployment, go to its targets:
  a webhook (JSON, signed with HMAC-SHA256 over `<timestamp>.<body>`), a Slack incoming webhook,
  a Discord webhook, a Microsoft Teams workflow (`teams`: an Adaptive Card, no mentions) or a
  Google Chat space's webhook (`googlechat`: text with `<` and `>` taken out, so an event can't
  mention `<users/all>`), cards with buttons through one of roll code's chat installs (`chat`:
  "Answering from Slack or Discord"), email to the project's people, or an on-call service (Heroku's and Cloud
  Monitoring's PagerDuty and Opsgenie): `pagerduty` with its integration's `routing_key` (Events
  API v2) or `opsgenie` with an API integration's `api_key`, each sealed as a target's secret and
  never returned, `region` `us` or `eu`, sent only to the service's own API (no URL of the
  tenant's). A failure opens an incident keyed `roll:<service>/<environment>/<event>` (a repeat
  updates it), its severity by what failed (a crash loop or the spend limit critical, a failed
  deploy, error rate or job an error, the rest warnings); `alert.resolved` closes its alert's, and
  a deploy that goes live closes a failed deploy's (an on-call target that pages on `deploy.failed`
  hears `deploy.active` for it). An on-call target's deliveries go one at a time in the events'
  order, a retry included, so a close never overtakes its open; others go side by side.
  `roll apps notifications --add - --kind pagerduty` reads the key from stdin.
  `on_call_targets_open_and_close_incidents`. Email goes to the project's people, never to an
  address: its `to` is `owner` (the default), `admins` (admins and owners), `members` (everyone
  with a role, through a group too: Render's, Railway's and Heroku's mail to the team) or
  `author` (who started the deploy: Vercel's and Netlify's mail to who pushed), resolved from
  the project's memberships (docs/members.md, `Workspace::roles_in`) at each send, so a member
  removed since gets nothing and one who can't sign in is skipped. `author` is the person who
  asked through roll (their session or their own token: `deploy_people`), or the GitHub user
  whose push roll's GitHub App delivered (its verified `sender.id`, kept in `deploy_pushers`)
  when a roll account linked that GitHub user (by id, never a login, which a rename frees), and
  only while they're a member; never a commit's author or a hook body's sender, which anyone
  can write. With no one to mail, the delivery fails at once (not retried) and its log says
  why. Each person is mailed once an event, at most 50 (the highest roles first), at their own
  account's address through roll-accounts' mailer (`integrations::Mailbox`,
  `Accounts::mail_user`), so no tenant can make roll mail a stranger; the target shows its rule
  (`to`, `host`), and no address is in an event, a delivery's log (a mailer's error has them
  taken out) or a log line. A delivery counts as sent once one person got it (a retry would
  mail the rest again). The owners' email is on by default (Render's, Vercel's): a project's
  first service adds an `email` target with the default events, once per project (`state`
  remembers it, so a removed one stays removed; `roll apps notifications --email` adds it back,
  `--to members` for the team's); an operator's project has no owner (`admins` or `members`
  mail its members), and a deployment without mail has no email targets
  (`api.rs::a_failed_deploy_emails_the_projects_people_as_they_are_now`). A target still on the
  default events of when it was made or last saved hears the ones added since: each time the
  defaults grow, the first start after moves those targets to them, once (`notify-defaults` in
  `state`, `Store::follow_default_events`), so one that leaves a newer event out keeps it out
  (review 31, finding 8). Each person narrows
  their own (Vercel's, Netlify's, Render's and Railway's per-person settings): `PUT
  …/notifications/me` (Project settings → Notifications → Your notifications, `roll apps
  notifications me`) takes `none`, or only some `events` and `environments`, and applies at each
  send to every email target that reaches them; it never widens what a target sends, and `{}` is
  everything again. "Me" is the signed-in person or the person whose own token it is: the operator
  and a token that's no one's get a 400 (they get no project email to narrow). It's the one roll
  apps route a member who isn't an admin reaches with their session (rolld's `RULES`), decided by
  their memberships' grant: read on the project. Every mail carries
  its person's own one-click unsubscribe (RFC 8058: `List-Unsubscribe` with
  `List-Unsubscribe-Post: List-Unsubscribe=One-Click`, and the link in its text): a token signed
  for that person and project (HMAC-SHA256 under a key derived from the sealing key, 90 days, any
  node checks it) that a mail program POSTs with no session to `/v1/apps/unsubscribe`, which sets
  their `none`. The link is there only when `ROLL_CODE_PUBLIC_URL` is `https://` (RFC 8058). A GET of the link shows a button and never acts (mail scanners open links), and a
  bad or expired token says only that, before anything is looked up
  (`api.rs::each_person_narrows_their_own_email_and_unsubscribes_in_one_click`). One node (the singleton `apps:notify`) follows the event log after a
  cursor in `state`; a page of events' deliveries and the cursor's move are one transaction, so
  an event is queued once and never skipped. A delivery is tried at once, then after 30 s, 2 min,
  10 min, 30 min and 1 h, then marked failed; each target keeps its delivery log, and Test sends
  one now. URLs are sealed (a Slack URL is a credential), HTTPS, fetched with public addresses
  only and no redirects (`apps_control::net`, which the Fargate runtime's registry client uses
  too), answers read bounded; Slack must be `hooks.slack.com`, Discord `discord.com/api/webhooks`,
  Teams a Workflows (`….logic.azure.com`, `….powerplatform.com`) or `….webhook.office.com` URL,
  Google Chat `chat.googleapis.com/v1/spaces/…` (`api.rs::a_failed_deploy_is_sent_to_the_projects_targets_signed_and_retried`).
  A target follows the environments and services it names (`environments`, `services` by name
  or id, kept by id; empty: all), and leaves preview environments out unless `previews` is set
  or it names one, so each pull request's failed deploys don't reach the team's channel; a
  project's own events (spend) always come. Targets made before this follow everything, as
  they did (`roll apps notifications --add URL --only-env production --previews`; Vercel's and
  Render's). A target's latest deliveries (status, tries, how it answered) are in Project
  settings and `roll apps notifications --deliveries ID`. One delivered or failed is sent again
  from its first try with Redeliver (`POST …/deliveries/{did}/redeliver`, `--deliveries ID
  --redeliver DELIVERY`; GitHub's, Stripe's): its `X-Roll-Delivery` id is kept, so a receiver
  that dedupes on it sees one event. To PagerDuty or Opsgenie, an event of an alert that a later
  event opened or closed since isn't sent again (409): a trigger would open a resolved incident,
  a resolve close an open one.
  - **Why this, not roll code's webhooks or chat ops** (decided 2026-11-13; reversible): roll
    code's delivery queue is per repository, and an upload or image service has none; chat ops
    drives roll from chat through installed apps and bound threads, more than an alert needs,
    and a Slack or Discord incoming webhook needs no install. Railway and Render notify the same
    way. The event log is the seam: a platform-wide notifications product (email, roll code's
    owner-level webhooks, chat ops) reads the same cursor, and this deliverer goes then. Buttons
    need an installed app, so a `chat` target goes through roll code's installs (2026-11-28); the
    incoming webhooks stay for teams that only want to be told.
- **The event log** (`GET /v1/apps/events?after=`): `deploy.active` (written in the switch's
  transaction), `deploy.failed` (in the failure's), `crash_loop` (once per loop, by the reaper),
  in order, kept 7 days, for anything that must not miss one (roll code's webhooks, chat ops, an
  MCP client) to read after its cursor. Sequence numbers come from a counter row updated in the
  event's own transaction, not an identity (taken before commit, so on Postgres a slow
  transaction could land an older number after a reader moved past it): they commit in order
  with no gaps.
- **Crash loops**: every crash (an exit, a start that fails or never answers, a port that stops
  answering) is counted per environment, with why: the runtime's exit code and whether the kernel
  killed it for its memory ("it ran out of memory (its limit is 256 MB)", from the Engine API's
  `State.OOMKilled`/`ExitCode`, or Fargate's container `reason`/`exitCode`); the Memory chart
  draws the limit; three in ten minutes is a crash loop, said once in the
  environment's log and on `Environment.crash_loop` (the count, when, and why), which the
  service's Overview says, its last lines a click away.
- **Private environments** (previews): an environment with an access token answers only
  visitors who bring it: `?roll_access=<token>` once sets a host-only `HttpOnly; SameSite=Lax`
  cookie and redirects to the URL without the token; a request without it is a 401 that wakes
  nothing. Only the token's SHA-256 is stored, compared in constant time, and the cookie is taken
  out of what the app receives. roll previews sets it on every `pv-…` environment. An automation
  (a CI run's end-to-end tests) can be let in with the project's bypass secret, as Vercel's
  protection bypass does: `X-Roll-Preview-Bypass: <secret>` on the request, only its SHA-256
  stored (`bypass_sha256`), the header never reaching the app. A preview's webhook URLs (roll
  previews', for Stripe's and GitHub's webhooks, which can't send a header: `access.webhooks:
  [{path, token_sha256}]`, at most 20, a `pv-` environment's only, at the gate too) let in a request to that exact path
  (as it came: `/a/../b` and `%2F` never match one) with `?roll_hook=<token>`, any method, with
  no cookie or redirect, and take `roll_hook` out of the query before the app sees it; a wrong
  token or another path gets the gate's own answer, never a hint. Only their paths are listed
  back (`webhook_paths`); roll previews sends the access again when one is made or revoked.
  CI can open a preview with its own OIDC token instead of the bypass secret (roll previews'
  `bypass_issuers`, Vercel's Trusted Sources): roll previews sends its project's issuers on each
  trusted private preview's `access.bypass_issuers`, each subject resolved for that preview (the
  operator's only, a `pv-` environment's only), and a request whose `X-Roll-Preview-Oidc` one of
  them takes goes in as the secret's does, the header never reaching the app. `roll-oidc` checks
  it at every request (the issuer's keys through rolld's guarded client, cached; `iss`, `aud`,
  times, `sub` against the subject's pattern, the claim rules; a shared issuer's subject names
  one repo). Never on an `untrusted` preview, and without the fetcher never at all.
  `api.rs::ci_opens_a_private_preview_with_its_oidc_token`.
  A private preview's services reach each other as on roll previews' own runtime (its #1451 and
  #1502; `preview_gate.rs`). Its hosts are the same `pv-` environment's names across the
  project's public services: on the apps domain, under the project's active preview domain, and
  active custom domains (a fork's CSP names the same ones).
  - **The key**: `access.key_sha256` (roll previews' `ROLL_PREVIEW_KEY`, only its SHA-256, set
    only by the operator on a `pv-` environment) lets in a request with `X-Roll-Preview-Key:
    <key>`, compared in constant time, no cookie or redirect; the header never reaches the app.
  - **Own pages' preflights**: an `OPTIONS` with `Access-Control-Request-Method` whose `Origin` is
    one of the preview's hosts gets roll's 204 (that origin, credentials, the method and headers
    asked, `Max-Age` 600) and never reaches or wakes the app; any other preflight meets the gate.
    A request from one of those pages without the visitor's cookie gets a 401 it can read, saying
    to send `credentials: "include"`.
  - **The hand-off**: cookies stay host-only (every preview shares the preview domain). A page
    load (`Sec-Fetch-Dest: document`) let in by a cookie is sent through `/__roll/pass` on each
    other private service's host of the same kind (at most 8) and back: the link's token, a share
    link's, or for a signed-in person a one-use ticket (a minute) whose session ends when the one
    it came from does. A ticket goes only to a host that takes its login (a roll login where
    `signed_in`, a provider's where `sso` names it), skipping the others. Each hop is `no-store`
    with `Referrer-Policy: no-referrer`; `roll_pass_<env>` (a hash of the way in, never a token)
    remembers the round for as long as the way in lasts (a link's for the browser's session).
    `/__roll/pass` sends only to the preview's own hosts and sets nothing for a grant that doesn't
    hold: a link's or share link's token goes on to the next host, a ticket back. A visitor's link
    and share tokens come off the URL before the app sees it.
    A grant in a URL (`/__roll/pass`, `/__roll/visit`, `?roll_access=`, `?roll_share=`) becomes a
    cookie only on a top-level navigation (`Sec-Fetch-Mode: navigate`, `Sec-Fetch-Dest:
    document`): any other page can put such a URL in an `<img>` and plant its owner's link in a
    reviewer's browser. Anything else is a 403 (`no-store`, `no-referrer`) that sets nothing and
    leaves a ticket unused. Browsers send Fetch Metadata over HTTPS, so there a request without it
    is refused too; on plain HTTP (local development) one without any goes on. roll previews'
    gate takes the same rule.
    A ticket is bound to no browser, as on roll previews' runtime (#1451): a member who reads their
    own ticket off the redirect can plant their identity in another browser within its minute (login
    CSRF).
  - **From elsewhere**: a request a visitor's cookie lets in is a 403 (no CORS header, never the
    app) when its `Origin` is neither this host nor one of the preview's (`null` only with
    `Sec-Fetch-Site: same-origin`), or, without `Origin`, when the browser says another host
    asked (`Sec-Fetch-Site` `same-site`/`cross-site`, not a navigation) and its `Referer` names a
    host outside the preview, or it names none and asks for something that runs in its page
    (`Sec-Fetch-Dest` `script`, `style`, `worker`, `sharedworker`, `serviceworker`, `json`,
    `audioworklet`, `paintworklet`, `xslt`). A preview's own page that loads a sibling's script
    with no `Referer` gets the 403 too: `referrerpolicy="strict-origin"` on its tag fixes it.
  - **No service worker from a fork**: on a preview roll previews marks `access.untrusted`, or one
    built closed for a fork, `Service-Worker: script` is a 403.
  `api.rs::a_private_previews_services_reach_each_other`.
  A team's own tests can send a preview's snapshots to roll previews' visual review: `POST
  /__roll/snapshot?name=` on a `pv-` host with `X-Roll-Preview-Bypass` (the project's bypass
  secret, constant time; or CI's token in `X-Roll-Preview-Oidc` that its `bypass_issuers` take;
  never a visitor's cookie, on a public preview too), a PNG of at most
  2 MiB, handed to roll previews (`PreviewSnapshots`) and never to the app: 401 without the
  secret, 413 past the size, 400 for what isn't a PNG or a name roll previews refuses, 409 when
  the preview can't take one, a 404 where roll previews isn't on the node or no bypass is set.
  roll previews is told the service too, and checks the preview runs on it. `&head=` (the head
  the test ran against; hex, at most 64, else a 400) is passed on and checked as on roll's own
  runtime: a picture of a head the preview doesn't serve is a 409. A `pv-<id>`
  environment is roll previews' preview `pv_<id>` (its share links, notes and snapshots find it by
  that name), so only roll previews (the operator, in process) makes one: a person's or a token's
  PUT of a new one is a 403, a deploy into one that isn't there a 404.
  `api.rs::a_previews_snapshot_goes_to_roll_previews_with_the_bypass`.
- **Never indexed**: every answer of a preview's (ephemeral) environment, and of a deployment's
  own URL, carries `X-Robots-Tag: noindex`, whatever the app sets (Vercel's previews do the
  same): the app's pages, roll's pages, the 401 and the access link's redirect. Production is
  left as the app says.
- **Custom domains**: the user adds `www.example.com`, points a CNAME at the service's
  `up.roll.site` name, and roll verifies it (the CNAME, or a `_roll-challenge.<host>` TXT with the
  domain's token for apex domains behind an ALIAS/flattening provider), checking pending ones
  every minute. Domain states: `pending` (waiting for DNS) → `active`, or `failed` with the
  reason. A wildcard, `*.example.com` (Railway's and Render's), serves every name one label
  under it that no exact domain claims: a CNAME on `*.example.com`, and the TXT proof on
  `_roll-challenge.example.com`. Its certificate needs DNS-01, so where custom domains get
  certificates and they can't be wildcards (`DomainTls::wildcards`, the edge's HTTP-01 today)
  it's refused at once rather than left pending; on a node serving plain HTTP it just works. A domain that doesn't verify says what DNS answered and the likely mistake: where its CNAME
  points instead, addresses where a CNAME belongs (Cloudflare's proxy on, an apex without
  flattening), no record yet, the TXT on the hostname instead of the challenge name or with more
  around the token (quotes); `domain.active` when it goes live, `domain.expiring` a day before an
  unverified one goes (with what DNS said) and `domain.expired` when it does, `domain.tls_failed`
  when its certificate fails (once, in the same transaction as the state), the last three
  notified by default, and Domains counts the days left (Vercel's "Invalid
  configuration"; `model.rs::domain_diagnosis`, `api.rs::a_custom_domain_routes_once_its_dns_points_at_roll`).
  A domain still unverified 7 days after it was added is removed (`PENDING_CLAIM_TTL`), so
  a squatted hostname comes free for its real owner; one verified once never expires. A name
  another environment holds, verified or not, is taken by whoever proves its DNS (Vercel's "this
  domain is linked to another team"): adding it answers a 409 pointing at `POST
  …/domains/{host}/claim` (adding it in Domains offers "Show me what to add", `roll domains claim <host>`), whose
  first ask answers a TXT record of the claimant's own at the name's `_roll-challenge` (beside any
  value there, the holder's own token proving nothing for it; kept a week); once DNS has it, one
  write moves the domain there, verified, the holder's `domain.expired` (`reason: claimed`) said
  in the same transaction, and the certificate's provider lets the name go and is asked again.
  `api.rs::a_held_domain_is_claimed_by_proving_its_dns`. A domain
  whose DNS is on Cloudflare can have its records written there (Vercel's and Netlify's own DNS:
  `POST …/domains/{host}/configure {cloudflare_token}`, Domains' "Let roll add
  them", `roll domains verify <host> --cloudflare-token roll://…`): the token is a roll secret
  the caller names by its `roll://` reference, scoped to Zone:DNS:Edit on that one zone, bound to
  them for this call only (roll secrets' `use_once`: refused unless they may reveal it, where an
  approved `ask` is enough; a `sensitive` key only once an admin of its folder opted it in for
  this use, `apps.dns` (`roll secrets allow-use apps.dns CF_TOKEN`, the tag `use-apps-dns`),
  else a plain key the person may reveal), audited as theirs (sent only to Cloudflare's API host) and never kept, so it stops
  working the moment they lose the project. The TXT
  challenge is written first where the domain needs one, then its CNAME, unproxied (flattened at
  an apex); a name still holding A or AAAA records (its old host) answers a 409 naming them, and
  `replace: true` (Domains' "Take those out and add roll's") deletes them for the CNAME. All of it goes through
  roll-edge's Cloudflare client (a fixed host, no redirects, bounded answers), and then it's
  verified. `api.rs::a_domains_records_are_written_with_the_customers_token`. The same call
  writes at three more providers (`provider` in the body; the same form's choice of provider; `roll
  domains verify <host> --provider …`), each behind `DnsWriter` (`apps-control/src/dns.rs`):
  - **Route 53**, with no key: `{provider: "route53", role_arn, hosted_zone_id}`. roll's issuer
    signs a five-minute token for the service in this environment (`sub =
    roll-apps:<project>:<service>:<env>`, `aud = roll-apps-dns`; "Instances' identity
    (OIDC)"), AWS STS's `AssumeRoleWithWebIdentity` swaps it for a 15-minute session of the
    customer's role, and `ChangeResourceRecordSets` is signed with it (s3-proto's SigV4). The
    account has an IAM OIDC provider for roll's issuer (`https://<roll host>/v1/secrets/oidc`)
    with `roll-apps-dns` among its client ids, and the role's trust policy is this one, both
    conditions under `StringEquals`:

    ```json
    {
      "Version": "2012-10-17",
      "Statement": [
        {
          "Effect": "Allow",
          "Principal": { "Federated": "arn:aws:iam::<account>:oidc-provider/<roll host>/v1/secrets/oidc" },
          "Action": "sts:AssumeRoleWithWebIdentity",
          "Condition": {
            "StringEquals": {
              "<roll host>/v1/secrets/oidc:aud": "roll-apps-dns",
              "<roll host>/v1/secrets/oidc:sub": "roll-apps:<project>:<service>:<env>"
            }
          }
        }
      ]
    }
    ```

    Each condition closes what the other leaves open:
    - `aud` says what the token was signed for. `roll-apps-dns` is roll's own, for a person's
      `…/configure` call, and no instance is given it, even listed in `run.oidc_audiences` (a
      403, however it's cased). Without the condition the role takes any token of the
      environment's subject, and the app's own instances have that subject under the audiences
      the service lists (`sts.amazonaws.com`): the app's code, and whoever can run code in it,
      would hold the zone.
    - `sub` says whose token it is. roll's issuer is one for every tenant, and every
      `…/configure` call of every tenant carries `aud = roll-apps-dns`. Without the condition
      any roll customer who names the role's ARN in their own call gets a session of it. The
      subject is exact, its environment included: never `StringLike` with `…:*`, which takes
      the service's other environments and trusted previews too.

    The role's permissions policy needs `route53:ListResourceRecordSets` and
    `route53:ChangeResourceRecordSets` on the zone. The session lives for the call and is
    dropped with it. The addresses `replace` deletes go in the same change as the CNAME (one
    `ChangeBatch`, all or nothing), each named exactly as it was listed, so an alias to a load
    balancer or a distribution goes too.
  - **Cloud DNS**, through workload identity federation: `{provider: "clouddns",
    workload_identity_provider, project, managed_zone, service_account?}`. The token is the
    same one (`aud = roll-apps-dns`, the same subject). Its audience is never the provider's
    resource name, Google's default: that is a name a tenant knows, so an environment's writer
    could list it in `run.oidc_audiences` and the app's instances would get a token Google
    takes. Google's STS exchanges it for a federated access token (the exchange's `audience`
    parameter names the pool's provider,
    `//iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>`:
    which provider checks the token, not what the token was signed for), which writes as the
    subject's principal or, with `service_account`, as that account (`generateAccessToken`,
    five minutes, the Cloud DNS scope). `changes.create` deletes and adds in one change. The
    trust is three things, and each is required:
    - The provider takes only roll's DNS audience and only this environment's subject:

      ```sh
      gcloud iam workload-identity-pools providers create-oidc <provider> \
        --location=global --workload-identity-pool=<pool> \
        --issuer-uri=https://<roll host>/v1/secrets/oidc \
        --allowed-audiences=roll-apps-dns \
        --attribute-mapping=google.subject=assertion.sub \
        --attribute-condition='assertion.sub == "roll-apps:<project>:<service>:<env>"'
      ```

      `--allowed-audiences=roll-apps-dns` takes the place of Google's default (the provider's
      own name) and keeps the app's instances out: none is given that audience. The attribute
      condition keeps other tenants out: roll's issuer is shared by every tenant, so a provider
      without it federates every roll customer's every service into the pool.
    - `roles/dns.admin` on the zone is bound to the one subject,
      `principal://iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/subject/roll-apps:<project>:<service>:<env>`.
      With `service_account`, that principal has `roles/iam.workloadIdentityUser` on the
      account, and the account holds `roles/dns.admin` on the zone. Never the pool, and never a
      `principalSet://…` (`…/*`, `…/attribute.…`): a set is everyone the pool's providers let
      in, and a binding is checked after the provider, whatever its condition becomes later.
    - DNS gets a pool of its own. A principal is its pool and subject, whatever the provider:
      a pool the app's instances also log in through (another provider, another audience)
      gives them the same principal, and the zone with it.
  - **DigitalOcean**, with the customer's API token: `{provider: "digitalocean",
    digitalocean_token: "roll://…"}`, a roll secret read as Cloudflare's is (`use_once`,
    audited, sent only to `api.digitalocean.com`, never kept), under a use of its own: a
    `sensitive` key is opted in with `roll secrets allow-use apps.dnsdigitalocean DO_TOKEN`
    (the tag `use-apps-dnsdigitalocean`), and Cloudflare's `apps.dns` opt-in sends nothing to
    DigitalOcean, since a use is one fixed host. The domain is the account's that holds the
    name. DigitalOcean's API changes one record a call, so `replace` isn't one change there as
    it is at the two clouds: the name's addresses are deleted, then the CNAME is written. A
    name holding anything but A, AAAA and CNAME records (mail's MX, a TXT) is therefore refused
    before a record is touched (a 400 naming them: a CNAME can't stand beside them, and the
    name would only go down), and a call that fails after a delete names the values it
    deleted, for the person to put back.
  At all three the challenge is added beside what its name already holds, a record is only
  touched at the name asked for (each listing is filtered again here), and a zone's apex is
  refused for the CNAME (none of them flattens one; its TXT challenge is still written): use a
  name under it and redirect the apex. An untrusted preview's environment and a project that
  doesn't stand for the service get no token, so nothing is written (a 403 saying why). The
  hosts are fixed (`AppsConfig::dns_apis`), what a tenant names is checked before it goes in a
  path, redirects aren't followed, and answers are bounded. Every call that reaches a provider,
  Cloudflare's included, is in the service's audit trail as the caller's
  (`audit.domain.configured`: the hostname, the provider, `replace` and its `result`, `written`,
  `blocked` by the name's addresses or `failed`, since a refused call may have written the
  challenge or deleted an address first; for the keyless providers the role and the zone, or the
  pool's provider, the zone and the service account). No token is in it, nor the reference to
  one: roll secrets audits that read (`secrets.use`).
  `api.rs::a_domains_records_are_written_at_route_53_cloud_dns_and_digitalocean`. Removing an
  environment or a service removes its domains (rows and provider records alike). Where the CNAME
  target is shared by every tenant (`cloudflare` below: `up.roll.site`), a CNAME proves nothing
  (a hostname someone already points there, or left pointing, would go to whoever claims it
  first), so `Domain.record` is `both` and only the TXT challenge activates it. A service holds at
  most 50 custom domains and a project 200 (`MAX_DOMAINS_PER_SERVICE`, `_PER_PROJECT`):
  certificates and their orders are shared, and the edge's pass over active hostnames takes turns
  (one past its `max_domains` waits a pass, never loses its certificate). A custom domain can redirect
  to another of the environment's hostnames (`PATCH …/domains/{host} {redirect_to}`, Domains):
  a 308 with the path and query, as Render does for www and apex; it can't point at
  itself, at one that redirects, or redirect while another points at it. Adding an apex
  (`example.com`, `example.co.uk`) or its `www.` name offers the other half too, as Vercel and
  Render add both: Domains' "Add www.example.com too, and send its visitors to example.com"
  (ticked by default) and `roll domains add example.com --www` add it and point it at the one
  typed, which serves (`components/resource/service/domains.tsx`).
- **Custom domains' certificates** (`Domain.tls`: `none`, `pending` → `issued`, or `failed`, with
  `tls_error`): one seam, `integrations::DomainTls`, chosen by `ROLL_APPS_TLS`:
  - `cloudflare` (the fleet): each domain is a **Cloudflare for SaaS** custom hostname on the site
    zone (`roll_edge::saas`: `POST /zones/{zone}/custom_hostnames`, HTTP DCV, a DV certificate),
    created when roll apps accepts and stores the domain, never before; verifying (and the
    minute loop, until it's issued) reads its state; removing the domain deletes it. Customers'
    CNAME target is the zone's fallback origin `up.roll.site`. Cloudflare issues and renews at its
    edge and connects to the origin with the custom hostname as the server name; the edge answers
    names it has no certificate for with the fallback origin's (`CertStore::set_unknown_name`),
    which Full (strict) accepts. Answers are read at most 1 MiB, and only `[a-z0-9.-]` hostnames
    outside roll's zones are sent. Tried against Cloudflare on 2027-01-01 with a throwaway origin:
    - A subdomain answers over HTTPS 75 to 85 seconds after its CNAME is there. Until then it
      doesn't, so moving a live site has about that much of a gap.
    - An apex whose DNS flattens the CNAME (ALIAS, ANAME) gets a certificate and then a 403 from
      Cloudflare, until the TXT record `_cf-custom-hostname.<host>` is there too: `tls` is
      `issued` only once the hostname is `active` as well, and until then `tls_error` names that
      record (`model::proof_missing`), which the dashboard and `roll domains add` show with the
      others. Where the apex's DNS is Cloudflare's own, its CNAME is enough.
    - Cloudflare looks less and less often, up to 4 hours apart, so `ensure` asks it to look again
      while a hostname waits (`saas::again_after`: every minute at first, then up to every 15).
    - Cloudflare shows its origin-pull certificate for these too, so the edge serves them only
      through Cloudflare (`Host::Custom`) and believes its `CF-Connecting-IP`.
    - The zone's own settings apply to them: `deploy/cloud/cloudflare/zones.json` turns off the
      edge cache, the rewriting of pages and Cloudflare's own refusals of visitors for every name
      outside roll.site. Cloudflare's limits stay: 100 MB a request body, and an answer that says
      nothing for 100 seconds is cut.
  - `acme` (a node alone, no Cloudflare): the edge orders a certificate per **active** custom
    domain over ACME HTTP-01 (`roll_edge::domains::DomainCerts`, on the `acme` singleton like the
    edge's own sets). It learns the domains through `roll_edge::domains::CustomDomains`, which
    rolld implements over `Apps::active_custom_domains` and `Apps::set_domain_tls` (apps-control
    and roll-edge don't depend on each other). The plain-HTTP listener (`ROLL_EDGE_HTTP`, port 80
    from outside) answers `GET /.well-known/acme-challenge/<token>` for any host from the
    in-memory tokens of the orders in flight, and redirects everything else to HTTPS. Each
    certificate is stored sealed (`system/certs/domains/<host>.sealed`), served by SNI, renewed 30
    days before it expires, and uninstalled and deleted when the domain goes. At most 5 orders a
    pass (every 30 s); a failing hostname waits 5 minutes, doubling to a day. The ACME account
    (`ROLL_ACME_DIRECTORY`) is the one the edge's DNS-01 certificates use.
  - `none` (the default): `tls` is `none`; locally services are plain HTTP on the apps listener.
- **Private networking**: a project's services reach each other at
  `<service>.<env>.internal:<port>` and by bare `<service>`. Locally every project and
  environment has a Docker network `roll-apps-net-<project>-<env>` and each instance joins it
  with its service name as an alias. On the fleet, tasks of one project and environment share a
  security group that admits only itself, and names resolve through Cloud Map (in `## Next`).
- **A private caller wakes a sleeping service** (Railway's private network, Fly's Flycast).
  rolld never sees that traffic, so it reads the instance's own network numbers instead
  (`runtime/netns.rs`, the sandbox's `/proc/<pid>/net/…`, readable by anyone and still while the
  app is frozen). Cheaply: TCP `PassiveOpens` in `snmp` counts the connections the namespace
  accepted (34 µs a read), marked when the instance goes to sleep and asked five times a second.
  The socket tables (`tcp`, `tcp6`) would say who's connected, but for another namespace the
  kernel walks the whole host's table: 5.6 ms a read on ai-server, so the first version, which
  read them five times a second per sleeping instance, would have spent a core on 36 of them.
  They're read now only where nothing else tells: a running instance about to sleep (at most
  every 5 s), and arming a waker (a few reads, off any request's path):
  - Frozen (suspended): a connection in the app's backlog resumes it (about 100 ms more than
    an awake call).
  - Stopped: a waker in the sandbox (`<instance>-wake`, busybox `nc` with no capabilities, a
    read-only root and 16 MiB) listens on the app's port. Accepting the first caller closes its
    listener, so rolld sees a connection with nothing listening and starts the app, and the
    waker joins the held caller to the app once it listens. The first call is answered, not
    refused.
  - Before any other start (a public request, a cron run) the waker lets go of the port: rolld
    calls it once through the published port, which frees it in a millisecond (killing its
    container took Docker 70), and the app's bind never races it.
  - Running: connections from peers other than the host (rolld's own come through the
    network's gateway) count as use when it would otherwise sleep, so a service in use only
    privately doesn't. An idle pooled connection counts too, as on Railway.
  - Measured on real Docker (`a_private_caller_wakes_a_sleeping_service`, a caller on the
    project network with `docker exec … wget`, which is about 90 ms of the time): awake 86–115
    ms, stopped 281–457 ms, frozen 185–214 ms. A public cold start with the waker armed was
    167–210 ms, and five alternating pairs with and without the waker (sandbox medians 165 and
    200 ms against 175 and 212) showed no cost.
  - A sandbox's pid is believed only while its cgroup names the sandbox's container (after a
    Docker restart it may be another process's).
  - Not on the fleet yet (Cloud Map, in `## Next`). A second caller arriving while the app
    starts from stopped is refused (the waker holds one); the app's port must listen on
    loopback too (`0.0.0.0` or `::`, as every generated start command does).
- **roll databases**: a service links to the project's Postgres, Redis, search clusters, buckets,
  streams, queues and NoSQL. A link injects the resource's connection variables (`DATABASE_URL`
  with its parts as libpq reads them, Railway's `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`,
  `PGDATABASE`, plus `PGOPTIONS` and `PGSSLMODE` from its query, for apps that take no URL;
  left out when the service's own `DATABASE_URL`, or roll secrets', replaces the link's, so
  they never name another database than the URL;
  `REDIS_URL`, `ELASTICSEARCH_URL` and `ELASTICSEARCH_API_KEY` or an OpenSearch-flavor cluster's
  `OPENSEARCH_URL`, `OPENSEARCH_USERNAME` and `OPENSEARCH_PASSWORD`, `S3_*`, `KAFKA_*`, `AMQP_URL`,
  `CASSANDRA_*`), named with the resource's prefix
  when a service links two of a kind (`ORDERS_DATABASE_URL`). A bucket's, a stream's and a search
  cluster's link get credentials of their own, through roll secrets' providers as its managed links
  get them (rolld's `RollResources::link`): a storage key named `roll apps <service>` for that
  bucket only (`S3_BUCKET`, `AWS_ENDPOINT_URL`, `AWS_REGION`, `AWS_ACCESS_KEY_ID`,
  `AWS_SECRET_ACCESS_KEY`), a stream's own SASL user (`KAFKA_BROKERS`, `KAFKA_USERNAME`,
  `KAFKA_PASSWORD`), a search cluster's data-only API key (an internal user with a data-only role
  on an OpenSearch-flavor cluster), never the cluster's password. Each is made once when the link
  is, kept sealed with it, and revoked when the link goes. A search link can be narrowed (roll
  search's keys, `indices` and `access` on the link; `roll apps link search <cluster> --index
  'tenant-*' --access read`): its key reaches only those indices (names or patterns), and `read`
  makes it read-only (a frontend's) or `append` lets it only create documents in exact names (a
  log shipper's, a data stream's), refused on an OpenSearch-flavor cluster, which has no such
  privilege. They go to roll secrets' search provider as its link options (`names`,
  `permission`), and roll search checks the key it made has exactly them. Changing them makes a
  new key and revokes the old one (a compare-and-swap, so two changes at once can't both replace
  it); setting the same again keeps it (`api.rs::a_link_puts_its_variables_in_the_instances`). A NoSQL database, which has no keys of
  its own, gives its contact point and login (`CASSANDRA_*`). Postgres and Redis give their URLs,
  read again at each deploy. **A Postgres link's `DATABASE_URL` signs in as the database's owner
  role, never the project's superuser** (Neon's `neondb_owner`): the main branch's own role from
  pg-control (`ensure_app_role`, named as the branch, its own password), made the first time the
  link is read. It owns the `main` database and the schemas, tables, views, sequences, routines
  and types in it, so migrations run, and it's a member of `roll_owner` (what a write-only
  token's SQL or a data copy left stays its to change). It isn't a superuser and holds no
  predefined role: it can't run a program on the compute (`COPY … TO PROGRAM`, which the
  superuser's string could, on the Docker network every compute shares), read or write the
  server's files, make roles or databases, or install an extension that isn't trusted. A service
  linked before this had the superuser's string: its next deploy has the owner role's, and each
  deploy first hands the role what the superuser owns in the app's schemas (`ALTER … OWNER TO`,
  object by object, roll's own SQL resolving only the catalog's names), so tables an earlier
  deployment, the SQL editor or a restore left the superuser's are the app's to migrate. Left
  as they are: an extension and its members, large objects, publications, event triggers,
  foreign-data wrappers and servers, operators, collations and text search objects the
  superuser made (hand one over as the operator: `ALTER … OWNER TO "<branch id>"`), and any
  role the old string was used to make. If that step fails (the compute won't start), the
  deploy's log says so and the deploy goes on. A restore in place makes the role again with
  the same password; a branch of the database (an environment's own data, a preview) gets a
  role of its own that takes the tables from the main branch's
  (`pg-control/tests/e2e.rs::the_root_branchs_owner_role_migrates_and_is_no_superuser`). A queue's link gets a vhost user of its own through roll secrets'
  `queue` provider (`AMQP_URL` with that user, never the vhost admin's; `permission` configure by
  default), deleted when the link goes, which closes its connections. On one node a URL naming the host's
  loopback reaches it through a relay (below, "Links on one node"); on the fleet they're the public
  edge names over TLS, as previews use, so there's no path from a task into the fleet's network.
- **Tasks links** (Vercel Queues and Workflow, Render Workflows, Cloud Tasks with Cloud Run): a
  `tasks` link to a roll tasks tenant (`default` for rolld's own) gets an API key of the link's
  own (`ROLL_TASKS_TOKEN`, made once, kept sealed, deleted with that key itself when the link
  goes) and, read at each deploy, `ROLL_TASKS_URL` (the tenant's API base) and the tenant's
  Standard Webhooks signing keys (`ROLL_TASKS_SIGNING_KEY`, `ROLL_TASKS_NEXT_SIGNING_KEY` for a
  rotation), read as the tenant with the link's own key (the tenant's routes take only its keys), the names roll
  previews' empty tenant branch sets, so the same code runs on a preview. The service publishes
  messages, schedules and workflow events to its own public URL; roll tasks delivers them with
  retries and backoff, which wakes a service asleep, and the app checks each delivery's signature
  with the keys. `rolld apps::tests::a_tasks_link_gets_a_key_of_its_own_and_the_signing_keys`.
- **Service links** (Render's `fromService`, Railway's reference variables): a `service` link
  to another web service of the project gives `<NAME>_URL`, its private
  `http://<name>.<env>.internal:<port>` in the linking environment, and `<NAME>_PUBLIC_URL`
  when it's public there. They're read at each deploy (a renamed service's new name, a new
  port), checked to be the same project each time, and the links to a deleted service go with
  it. The canvas draws them like a database's. A scoped token needs `reveal` on the linked
  service, as on any linked resource. A service made from the MySQL template gives
  `DATABASE_URL` and `MYSQL_*` instead, one made from the MongoDB template `MONGODB_URL` and
  `MONGODB_*`, and one made from the RabbitMQ template `AMQP_URL` and `RABBITMQ_*`, with no
  prefix unless one is asked for ("MySQL", "MongoDB", "RabbitMQ").
- **Credentials per link**: a kind whose product can make a credential per consumer does so
  once, when the link is made (`Resources::link`: a roll search API key, a native user for
  OpenSearch), instead of the resource's own password. Its variables are kept sealed with the
  link (AAD names the service, kind and resource) and are what deploys and listings read;
  setting the link's prefix again keeps the same credential. Unlinking, or deleting the service,
  revokes it at once, whatever still runs with it (`Resources::unlink`). The write that drops the
  link records the credential in `link_revocations` first (window 0 to 0: nothing holds it), so a
  revoke that fails, or a node that ends before it, is tried again as a rotated one's is ("Rotating
  a link's credential"), on one node, also once the service is deleted. After an hour of failing,
  `link.revoke_failed`: a deleted service's, or one that moved since, is its former project's own
  event (`data.service`, `data.project`). A link that can't be stored revokes what
  it just made the same way. Kinds that don't (Postgres and
  Redis today) read the resource's variables fresh at each deploy. A `search` link makes its own: it goes
  through roll secrets' search provider like a bucket's (rolld's `secrets::Search`, through search's
  keys route with `access: "data"`): an API key with a data-only role, or on an OpenSearch-flavor
  cluster an internal user with a data-only role of its own. The keys route runs on the cluster's
  owner on a fleet, wherever the service's owner is. roll.toml declares one as a
  `[databases]` entry with `kind = "search"` (`roll up --all` makes the cluster if it's missing,
  and `roll apps export` writes it).
- **Rotating a link's credential** (Heroku's `pg:credentials:rotate`, Render's): `POST
  …/links/{kind}/{ref}/rotate {environment?}` (`roll apps rotate-link search logs [-e staging]`,
  "Make a new login" on the link in the dashboard's Variables, the MCP tool `apps_rotate_link`; admin
  on the service)
  makes a new credential through `Resources::link`, as linking does, and stores it sealed in place
  of the old one: a compare-and-swap in the same transaction that records the old one's pending
  revocation (`link_revocations`: every deployment made up to then may hold it). Then it redeploys
  the environments that use the link (not previews, nor one with data of its own), or the one
  named, and follows them until they're live. The old one is revoked by a pass every 10 s on the
  service's owner (`Apps::revoke_pass`), never by the request: only once no deployment made before
  the rotation is live, still to go live, or still has an instance (draining, a run, one asked for
  at its own URL) in an environment that uses the link, and no template or instance there read
  its variables while the credential was current (each template is stamped with when it read
  them, so a sleeping environment's template made again for its old deployment, as a renewed
  interception CA does, counts too). An environment that wasn't redeployed keeps it until its
  next deploy (the answer's `waiting`). A redeploy that fails, or can't start (a freeze, the spend
  limit), puts the old credential back and answers a 409 saying so: nothing is revoked that runs,
  and the new one waits for the same pass in its place (revoked at once when nothing went live
  with it). The rotation runs on a task of its own that the request waits on, so a client that
  goes away never stops it between the swap and that rollback. The rows survive a restart, so a
  crash midway never leaves an old key valid for good. A revoke that fails is never dropped: it's
  tried again after a wait that doubles from 10 s to an hour at most, until it works. The link
  shows `revoking: <n>` meanwhile (a count, never which), and one failing for an hour is
  `link.revoke_failed` (once; a target asks for it, it isn't sent by default) and a line in the
  log of each environment that uses the link. A Postgres link's credential is the database's
  own role (`DATABASE_URL`, read at each deploy): its password is replaced at the database
  (`Resources::rotate`; pg-control's `rotate_app_role`, the one behind `POST …/app-role
  {"rotate": true}`, set on the compute as roll's own SQL before roll keeps it), and the role can't have two, so the old one stops working for new
  logins at once. That route itself, called directly, is 409 while a service links the database
  or an environment's own data is the branch (rolld's `apps::guard_app_role_rotation`, as roll
  secrets' rotation of the link refuses; also while roll apps runs only on other nodes), so only
  roll apps' rotation, which redeploys them, changes it under running apps
  (`rolld/tests/secrets.rs::links_resolve_to_working_credentials_and_follow_rotations_in_every_product`). So it rotates only when no other service links the database (400 naming
  them: their new connections would fail), and every environment that uses it is redeployed (a
  named one is 400 while others run with it). Its "revocation" ends the role's sessions that
  began before the change (`pg_terminate_backend`, on the same pass and the same rules, once
  nothing that may hold the old one runs). A failed redeploy puts the old password back only
  when no redeploy went live with the new one; otherwise the new one stays and the 409 says
  which environments run with it. A kind with no credential of its own (`redis`, `nosql`,
  `service`) answers 400: their variables are the resource's, read at each deploy. Audited as `audit.link.rotated` as soon as the new credential is stored, and again with
  `rolled_back` when a failed redeploy puts the old one back, never with a value
  (`api.rs::a_link_puts_its_variables_in_the_instances`).

### Secrets and environments

- **roll secrets** (feature/roll-secrets, docs/secrets.md) owns per-project secrets per
  environment. roll apps reads a deploy's secrets through one port,
  `integrations::SecretSource::resolve(project, env, service)`, and never stores a second copy
  of a project secret (rolld's `secrets::ForApps`; `NoSecrets` stands in where roll secrets
  isn't on).
- Instances' OIDC tokens (`sub = roll-apps:<project>:<service>:<env>`, for clouds' federation
  and roll secrets' workload logins) come from roll secrets' issuer through
  `SecretSource::issue(project, service, env, aud, ttl)`: docs/secrets.md, "roll's tokens for
  other products".
- Service variables per environment (Railway's service variables), sealed at rest, were roll
  apps' own; they move into roll secrets, below. Project secrets come from roll secrets, and a
  service's own win on a clash.
- **roll secrets as the env store** (Vercel's and Railway's shared variables). Each service has a
  folder of its own in every environment of its project's roll secrets: `/services/<service id>`
  (`model::service_folder`). It's keyed by id, never the name (the UI shows the name): access
  rules, folder policies and remembered approvals narrow by path, so a rename never moves it and a
  new service with an old name inherits nothing granted for the old one. roll apps owns that path
  in every environment (docs/secrets.md, "Folders").
  - **What a deploy reads**: the environment's root (`/`) and the service's folder, nothing else
    under `/services` (`ForApps`'s `service_paths`: two folder reads, each that path's keys
    alone, so a sibling's folder never reaches another service's resolve). The folder wins over
    the root on a clash; whatever stays roll apps' own wins over both. The digest that says
    "needs a deploy" covers both folders, and stays the root's alone while the folder is empty,
    so a service that never used one keeps the digest its deployments went live with. A reveal
    asks roll secrets about each key in the folder it came from; the listing says which (`path`).
    Reading a folder's listing needs the environment's `read` (a rule's `paths` narrows it).
  - **The move**: one change per environment, made as whoever deploys (their grant, never the
    operator's for them), so roll secrets audits it as theirs and asks for approval wherever a
    protected environment or a folder policy does (then a change request opened as them, and the
    variables stay roll apps' until it's applied; a request that ends unapplied isn't asked again
    by deploys). A deploy started by a person or a token does it on the way (`variables_move` in
    its answer, a line in the environment's log), and so does `POST …/variables/move` (the
    "Move them" under "Where they're kept" in Variables, `roll apps vars --move`, `apps_move_variables`). A
    deploy nobody started (a push, a schedule) doesn't. Refused (they may not write the folder
    outright: a rule that asks is refused there, never held; docs/permissions.md, "A deploy writes
    roll secrets as its caller"), the deploy says so and goes on with roll apps' sealed copies,
    untouched. The refusal is kept for that caller (a token's grant, a person, the operator), so
    their next deploys don't ask again (no audit row or log line each time) until the variables
    change or someone asks for the move (`POST …/variables/move`). Sealed variables
    become `sensitive` keys. What stays roll apps' own, with why: `${{ … }}` references (roll apps
    fills them), `roll://` ones (they read roll secrets already), files and runtime-only ones. No
    value goes through a log, an error or an audit row: names only.
  - **After it**: the moved variables are read from the folder at once; roll apps' sealed copies
    stay (read by nothing) until an instance's variables next resolve from the folder, then
    they're deleted (`Store::confirm_move`). From then a plain variable set through roll apps (a
    new one, or one only the folder has) is written into the folder as the setter, and an unset
    deletes it there; references, files and runtime-only ones stay roll apps'. A rollback to a
    deployment from before the move brings its variables back as roll apps' own (they win over
    the folder until unset); the folder has roll secrets' own history and rollback. A service
    moved to another project leaves its folders in the old one (named with the old project's
    secrets it was using).
  - **Deleting the service**: its folder stays through the 48 hours a restore can bring the
    service back ("Deleting and restoring a service"), so a restored service has its variables.
    Deleted for good, the service's `/services/<id>` folder goes from each of its project's
    environments that has one, through roll secrets' folder delete (`SecretSource::delete_folders`)
    before anything else of the service: as whoever deletes it for good (Delete now: their grant),
    or, when the prune sweep does, as whoever deleted it (taken from the request that deleted it
    and kept with the service as roll secrets' `Caller::made_by` records a maker: `operator`, the
    person behind a session or their own token, or `token:<grant id>`), at their rights then
    (`Secrets::delete_folder_as_maker`, audited as `apps:purge:<id>` acting for them; a folder it
    keeps is named `forbidden` or `approval_required` with why). A sync on the folder pauses in
    the same write and its target keeps what it was pushed (docs/secrets.md, "Syncs"). Where they
    may not delete it (their rights, a protected environment, a folder policy, a project that no
    longer stands for the service; or nobody is known to have deleted it, a service deleted before
    roll apps kept who did), the folder stays and the service still goes: Delete now's answer
    (`{"secrets": {"deleted": [env…], "kept": [{"environment", "kept": why}]}}`, `*` when roll
    secrets couldn't be asked) and the service's `audit.purged` entry (its activity and the
    project's audit log) say which and why, in roll secrets' words (names, never a value).
    `rolld/tests/secrets.rs::each_service_reads_its_own_folder_and_its_variables_move_there_as_the_caller`.
  - **Read by other services**: a link to a template's database (MySQL's `DATABASE_URL` from its
    `MYSQL_*`, MongoDB's `MONGODB_URL` from its `MONGO_INITDB_*`, RabbitMQ's `AMQP_URL` from its `RABBITMQ_DEFAULT_*`) and another service's `${{ <this>.NAME }}` read this service's own variables as its
    deploy reads them: its folder (resolved as this service, audited as it), then roll apps' own
    rows over it (`Apps::own_values`), never the environment's root or a closed environment's key
    bound to hosts, and never the service's link keys. A folder's `sensitive` key read by a reference seals the reference.
    `api.rs::a_link_to_a_template_database_reads_its_credentials_after_they_move`.
  - **Links** (docs/apps/links-in-secrets.md): a Postgres link's `DATABASE_URL` and a Redis
    link's `REDIS_URL` (and its REST pair, where the database has one) move with the variables, in
    the same change as the caller, as roll secrets' own live links to the resource's field in
    each environment's folder, tagged `no-inherit`: an environment based on it (a preview) never
    inherits them, so a preview reads its branch's URL, which roll previews sets at its root, and
    never production's, even for a parent it didn't branch. A link made after the move goes in
    each moved environment's folder as whoever links it; unlinking deletes its keys there first,
    as the caller (refused: it stays linked), and deleting the service deletes them at once as
    whoever deletes it (the folder goes at the purge; refused, they wait for it). Either way a
    managed key's issued credential ends at once (`retire_now`), not after the grace a rotation
    keeps. Only the names
    roll apps wrote for the link go, never a person's key; an unlink waits (409) while a change
    request for them is open. A link roll secrets refuses stays roll apps' and the variables move
    without it (`links_refused`); deploys don't ask again until linking or a move asks. Roll apps
    doesn't resolve a link whose keys it wrote are all in the folder (it always does in a preview's
    or a `data: "branch"` environment, for their branches); a Postgres URL's parts (`PGHOST`…) still come from it, and a
    deleted linked database leaves its variables out with a notice. Not moved: a preview's and
    a `data: "branch"` environment's (their branches come through roll apps), a name roll secrets
    already holds for the service (it wins over the link, as before), a tasks link (roll secrets
    has no tasks provider: its key stays roll apps') and `service` links.
  - **Links with credentials of their own** (a bucket's access key, a stream's API key, a search
    cluster's key, a queue's user): their keys move the same way, as roll secrets' provider for
    the kind suggests them, the credential `managed`: roll secrets issues each environment's own
    in the move's change, with the link's options and a 7-day grace, so production's and
    staging's differ and a preview gets neither. Each service's folder gets its own: roll secrets
    shares an issued credential only within one folder, so two services linking one bucket hold
    different keys, and rotating one's never ends the other's. One of a credential's names someone else holds
    keeps the link roll apps' there. Once every environment that used the link's own credential
    (minted once, shared by them all) has its keys in the folder, that credential is handed over:
    roll apps stops keeping it and revokes it through `link_revocations` once no deployment made
    before then runs (an environment made since, or whose move was refused, gets one minted again
    at its deploy). That revocation has no deadline: a held or frozen environment never loses it.
    Rotating the link (`POST …/links/{kind}/{ref}/rotate`, as the caller) checks every moved
    environment first (refused anywhere, nothing rotates), rotates each one's keys in roll secrets, then
    redeploys; roll apps ends the old credential through roll secrets' `retire_previous_now`, as
    whoever rotated it, once nothing made before the rotation runs there, and the key's 7-day
    grace ends it otherwise: a day before, the environment says which deployment will lose its
    credential (`credentials_ending`). A rotation roll secrets makes on its own (scheduled, a
    person's) keeps its grace. A search link's `indices` or `access` don't change once its keys are
    in a folder (409: unlink and link again).
    `rolld/tests/secrets.rs::a_links_url_moves_into_the_folder_and_a_preview_gets_its_branchs_never_productions`.
- Reference variables (Railway's): a variable's value may hold `${{ VAR }}` (another of the
  environment's variables as it resolves: roll's, a link's, a secret, its own) or `${{ api.VAR }}`
  (another service of the project in the same environment: its own variables, from its roll
  secrets folder too once they moved, `PORT`,
  `ROLL_PRIVATE_HOST`, `ROLL_PUBLIC_URL`), filled in at each deploy one level deep (`refs.rs`).
  One naming nothing is empty, and the deploy's log says so; one naming a service the project
  doesn't have is refused when it's set. A reference reads another service's values, so setting
  one needs what reading them would (a token's `reveal` on that service, and for a name in its
  roll secrets folder, roll secrets' own reveal there, as revealing it on that service asks);
  once set, the value is part of this service's own (its reveal shows it, as with a link). One
  that reads a folder key is a secret as that key is: its reveal, a shell and a job's output ask
  roll secrets for that key as the other service, its logs redact it, and a closed
  environment's build doesn't get it. The listing shows the
  template (names, never a value), and the dashboard edits that, not what it resolves to.
- A variable may name one of roll secrets' keys (`DATABASE_URL=roll://production/db/URL`). It's
  bound to whoever sets it (roll secrets' maker references: a 403 unless they may reveal it for
  the service now; the maker, who chose it and never a credential, kept beside the variable), and
  each deploy reads it as them (`resolve_as`, which checks again that they can sign in, reach the
  project and reveal the folder), sealed. It's never kept, and it's shown only as roll secrets
  reveals it. This is how a key gets its own name or comes from a folder. One in its own
  environment, set by someone who may deploy the service there, is a runtime read
  (`SecretSource::bind_ref_runtime`: sensitive keys too, as the service reads them, while its
  maker may still reveal the folder); anyone else's, and any other environment's
  (`roll://staging/API`), reads only as they may (`bind_ref`: no sensitive key). Never as the
  service's runtime alone: a writer whose reveal stops at the service's folder can't reach
  `/admin` of its environment through a variable. Its folder's digest, read as the maker
  (`digest_as`), is part of what the environment goes live with, so a change there, or the maker
  losing it, reads as needing a deploy. Without a person (an internal write) it's refused, and a
  variable copied into another environment loses its maker: setting it again binds it. A
  rollback restores a reference with the maker it had then (each deployment's variables snapshot
  keeps its makers, sealed with it), read as them again. One from a snapshot that kept none (made
  before makers were kept, or before a move to another project) is bound to whoever rolls back,
  as their `PATCH …/variables` would bind it: a 403 naming it when they may not reveal it. A
  rollback without a person (one with its data, finishing later) leaves it to the deploy, which
  binds it to whoever the restore's audit entry names, as below.
- Same-environment references kept before makers were (roll secrets' 70th review, §2) are bound
  by the first deploy after the upgrade to the person the audit log says last set the variable
  (a `PATCH …/variables` entry or a rollback's restore, by a `usr_…`; never a token or the
  operator, and never a guess),
  as their write would be now (`SecretSource::bind_ref_person`), each in the audit trail as
  roll's (`audit.variables.bound`, no actor, naming the variable and the person). The rest still read as the
  service (`resolve_ref`, roll secrets' `resolve_for`) for 14 days from the first start of that
  version (`UNBOUND_REF_WINDOW_MS`, `state`'s `unbound-refs-since`), while the environment lists
  `VAR (roll://…): re-save this reference to keep it working…` in its `notices` and each deploy's
  log says it. Past the window they're refused (`…it's refused since <date>`), so the deploy fails
  naming them. Saving the variable again binds it. `notices` leave out one the next deploy binds
  on its own (never tried, and the audit log names a person). One a deploy couldn't bind (nobody
  named, or roll secrets refused them) is recorded (`variable_bind_tries`) and not tried again
  until the variable is written, so no deploy reads the audit log for it again. One that names a project
  (`roll://acme@production/…`) is a 400, and so is one that reads as a reference only once
  trimmed or lowercased (` roll://…`, `ROLL://…`): roll secrets' parser trims, so only the exact
  form is let through, read the same everywhere. A reference that doesn't
  resolve fails the deploy, naming the variable, and so does a link that gives no variables or
  only half of them (its resource deleted or not answering, another service deleted, a template's
  database without this environment): checked before the build and again before the rollout, so
  what's live stays as it is (`api.rs::a_deploy_without_a_links_variables_stops_and_whats_live_stays`).
  A link whose variables are all set some other way stops nothing. What's left out on purpose
  doesn't either: a preview's links, a kind that can't be branched and data an environment with
  data of its own goes without. Rotating a link is checked the same way for every environment it
  would redeploy, before the new credential is made. A preview copies its base's variables, so a
  reference there names the base and is left out, as an untrusted preview's secrets are. The
  dashboard's Variables moves one there in one step (an opened variable's "Keep it in Secrets", on
  an unsealed one): its value goes into the environment's folder of the service's own,
  `/services/<service id>`, and the variable becomes
  `roll://<env>/services/<service id>/<NAME>`. Its value is read as any reveal is. A reference
  to another service's `/services/<id>` folder is a 400, at set and at deploy, so that folder is
  each service's own. A protected environment's secrets change only through an approved request:
  the move says so and changes nothing. The deployments kept from before the move still hold the
  plain value in their snapshot of the variables (sealed under the deployment key, not the
  project's data key), and a rollback to one brings it back as a plain variable: rotate the
  secret after moving it when the point was to get the value out of roll apps. Listings and the staleness check never read a reference's
  value (no read audited as the service for a page view): a deploy does, and it's judged stale
  by its text and the environment's secrets digest.
  `api.rs::a_roll_reference_variable_reads_its_environments_secret`,
  `rolld/tests/secrets.rs::a_variables_reference_reads_only_what_its_setter_may_reveal`.
- The dashboard's Variables edits one at a time, stages a pasted `.env` for review, copies another
  environment's (as a reveal there), or edits them all as one `.env` text (Railway's raw editor:
  `toEnv` writes what `parseEnv` reads back exactly, quotes and line breaks included; saved as
  the difference, a line removed is unset; links, secrets, roll's own and sealed ones aren't in
  it).
- Every `.env` roll apps writes (`roll apps vars --reveal` and `--pull`, `roll apps import
  --vars-out`, the raw editor's text) quotes a value as roll secrets does
  ([docs/secrets.md](../secrets.md), "Quoting"), because anyone who can write an environment's
  variables chooses what's in the file, and the file gets sourced (`set -a; . ./.env`, direnv):
  - a plain value (letters, digits and `-_./:@+,=%`) as it is;
  - otherwise in single quotes, line breaks included, unless it holds a `'`, a carriage return or
    `\\`, or ends with `\`;
  - otherwise in double quotes, with `\`, `"`, `$` and `` ` `` escaped by a backslash, line breaks
    as they are and a carriage return as `\r`.

  So a shell gets each value back and runs nothing in it: ``it's `touch x` $(touch x)`` is a
  string. The CLI calls roll secrets' function (`roll_secrets_ref::dotenv_value`); the
  dashboard's `toEnv` is the same rules in TypeScript; both are checked against roll secrets'
  table, `crates/roll-secrets/src/dotenv-cases.json`
  (`roll-secrets-ref`'s `dotenv_files_read_back_what_dotenv_value_writes`, `apps-api.test.ts`), and `sourcing_a_written_dot_env_runs_nothing` sources a written file in
  `sh`. (Before this, a value with a `'` or a line break went out in double quotes with `$` and
  `` ` `` as they were, which a sourcing shell ran.)
- The readers (`roll apps vars --from-file`'s `parse_env`, the dashboard's `parseEnv` for a pasted
  `.env` and the raw editor) are roll secrets' (`roll_secrets_ref::parse_dotenv`, and
  `lib/dotenv.ts` in the dashboard), so they read that back exactly, by the same rules: a quoted
  value goes on to its closing quote, over as many lines as it takes; single quotes are literal;
  inside double quotes `\\`, `\"`, `\$` and `` \` `` are the character and `\r` a carriage return;
  `\n` and `\t` are a line break and a tab, which files written before this quoting have (they
  still read as they did); a backslash before anything else stays, as in a shell. A comment may
  follow a closing quote. A quote nothing closes, or one followed by more text, is an error on
  the line it opens on, and the lines after it are still read. Any other value is trimmed and
  ends at ` #`.
- A reference is completed as it's typed (Railway's): in a value, `${{` offers this service's
  variables and the project's other services, `${{ db.` that service's variables and roll's own
  (`ROLL_PRIVATE_HOST`, `PORT`…); arrows, Enter or Tab take one (`lib/var-refs.ts`). The names
  are read the first time a reference is typed, never a value.
- Secret-looking names are sealed by default (Vercel's sensitive-by-default): a new variable
  named like `*_KEY`, `*TOKEN*`, `*PASSWORD*`, `*SECRET*`, `*_DSN` comes with Seal checked in the
  dashboard (a pasted `.env` too, unless its seal is changed by hand), and `roll apps vars` seals
  such new names unless `--plain NAME` keeps one revealable (one already there keeps what it
  was). The rule is `lib/secret-names.ts` and the CLI's `looks_secret`.
- Sealed variables (Railway's): `PATCH …/variables {seal: [names]}` (`roll apps vars --seal
  NAME`, the lock on a row) seals one of the environment's own variables for good. The app's
  builds and instances get it as before; nothing shows it again: `…/variables/values` leaves it
  out, for every caller, and the listing shows `sealed` and the same eight dots whatever its
  length. A new value keeps it sealed, removing it is the only way out. A reference that reads a
  sealed value (`${{ db.PASS }}`, its own or another service's) is sealed in its own listing, so a
  reference is no way round it. A rollback brings variables back sealed as they were (and keeps
  what's sealed since), and `variables_from` leaves them out (as Railway's copies do: deploying the
copy would read them, and that can take less than deploying where they are). A shell into an instance, or a
  job, runs with them as the app does, which is why those need admin and reveal.
- What the next deploy changes (Railway's staged changes): `GET …/pending` names the
  environment's own variables added, removed or changed since its live deployment (from the
  snapshot sealed at its switch, values never shown) and the run settings the service sets that
  it doesn't run with; the Overview and Variables say what waits for a deploy, `roll apps pending` as
  `+`/`-`/`~` lines. Across a project (Railway's "Deploy N changes"): every list's environments
  carry `needs_deploy` (cached a minute per environment, as an environment's read is; a node
  that doesn't own the service sees another node's change within the minute), the canvas's cards
  say "Changes to deploy", Home counts them per project, and the project's header
  counts them ("2 changes to deploy"): pressed, it opens one popup naming what changed in
  each environment (not previews), fires each picked one's own redeploy (the same image, no
  build, so permissions stay per service) and says how each went, a failed one offered again.
  `roll apps open` opens the environment's address (`--print`: only prints
  it; Railway's and Vercel's `open`).
- The wiring (rolld's `secrets::ForApps`, on main with #62): a new apps environment that isn't a
  preview is ensured in roll secrets (`SecretSource::ensure`; `qa` is made, the defaults come
  with the project, a preview's `pv-<id>` is previews' to make with its base); apps never
  deletes a secrets environment; a missing one means no secrets; `needs_deploy` compares
  `Secrets::digest` instead of resolving values; `Values.linked` says which addresses to rewrite
  for containers, and `sensitive` keys are sealed in apps' listing. Previews' environments are untrusted in roll secrets itself (an ephemeral
  environment not made `trusted` never reads a protected one), so the port carries no trust flag.
- What a deploy injects, lowest to highest precedence: roll's own (`PORT`,
  `ROLL_SERVICE`, `ROLL_ENVIRONMENT`, `ROLL_DEPLOYMENT`, `ROLL_PUBLIC_URL`,
  `ROLL_PRIVATE_HOST`; for a repo or Git URL service `ROLL_GIT_COMMIT`, the deployment's commit, and
  `ROLL_GIT_BRANCH`, the branch the environment follows, with `ROLL_GIT_URL` for a Git URL; for a
  `roll up` from a Git checkout (Vercel's `VERCEL_GIT_COMMIT_SHA` on a CLI deploy) the checkout's
  commit and branch as `ROLL_GIT_COMMIT` and `ROLL_GIT_BRANCH`, and `ROLL_GIT_DIRTY=1` when its
  tree had local changes (never its remote, which can carry a credential); and in each container
  `ROLL_INSTANCE`, its name as roll's log lines give it: Railway's `RAILWAY_GIT_COMMIT_SHA` and
  `RAILWAY_REPLICA_ID`, Heroku's `DYNO`, for an error tracker's release and a log's source),
  links, the environment's project secrets (`/`), the service's folder (`/services/<id>`), the
  service's variables roll apps still holds. The commit and branch never
  mark an environment "needs deploy", and the commit stays out of the build's steps and their
  hash (or no build would keep the cache past a push); a tree's own Dockerfile gets it as an
  `ARG ROLL_GIT_COMMIT` it declares, which Docker caches by its value.
- A deployment records the variables' names and a hash of their values: changing a variable
  marks the environment "needs deploy" (like Railway's staged changes; `roll apps vars K=v
  --deploy` saves and redeploys in one step, as Heroku's `config:set` does). When a deployment goes
  live, the environment's own variables are kept with it, sealed under the deployment
  (`deploy_vars`), and a rollback to it brings them back as they were then (Heroku's and
  Railway's rollbacks: a bad variable change is undone by rolling back), the change in the
  activity as `variables.restored`; `keep_variables` (`roll apps rollback --keep-variables`) runs
  its image with today's. Links' and roll's own variables are resolved again, as at any deploy;
  a deployment that never went live (a no-traffic try-out) has none kept. A template's server
  (MySQL, MongoDB, RabbitMQ) holds its users and passwords in its data, so a rollback of it keeps
  those variables as they are (the entry's `kept` names them; Render's and Heroku's managed
  databases never let a code rollback touch credentials).

### Preview environments

The previews thread (feature/roll-previews) drives roll apps through two calls, both on the
public contract so they need no private hook:

- `PUT /v1/apps/services/{id}/environments/{env}` with `{ "branch": null, "ephemeral": true }`
  makes the environment (an ephemeral one is never the target of deploy-on-push and is
  listed apart), then `POST /v1/apps/services/{id}/environments/{env}/deploys` with
  `{ "revision": "<sha>" }` deploys that revision into it.
- `DELETE /v1/apps/services/{id}/environments/{env}` tears it down: instances stopped and
  removed, domains released, variables deleted, deployments kept in history as `removed`.
- Preview environments scale to zero like any other, so an open pull request costs nothing
  until someone opens its URL.
- A preview of a service that links a MySQL, MongoDB or RabbitMQ template gets a database of its
  own ("Templates in previews").

roll previews' feedback button works on a preview environment of roll apps too, when roll
previews turns it on for the project (`feedback` on the environment): a visitor who came in
through the preview's access link (its cookie; an automation's bypass header doesn't count) gets
`<script src="/__roll/feedback.js" defer>` before `</body>` of a page load (a browser's document,
else a GET that asks for HTML), the page asked of the app uncompressed and sent `private,
no-cache` with no length or ETag; the script itself comes from the preview's own host. It holds no
credential: notes go to the preview in roll's dashboard. The button also lists what's been said
about the page (Vercel's comment pins): `GET /__roll/feedback.json?path=<pathname>` on the same
host and for the same visitors, answered from roll previews through a port
(`integrations::FeedbackNotes`, `Apps::set_feedback_notes`) as previews' own proxy answers it:
`no-store`, the latest 200, a 404 where previews isn't on the node and a 502 when it fails (the
button then shows no list). The script is roll previews' own (`roll-previews/src/feedback.js`),
so a note carries what went wrong on the page and what the reviewer did before it, as on roll
previews' proxy; a reviewer's flags are previews' proxy's only. The tagger is a copy of
previews' (`feedback.rs`).
A team visitor's note (through the access link, its cookie checked, or a roll person's session)
carries a session replay as on previews' proxy: where roll previews keeps recordings
(`FeedbackNotes::keeps_recordings`) their script gets previews' `recorder.js`, and
`POST /__roll/recording` from their page is read in chunks up to 2 MiB (a 413 past it) and handed
to previews (`FeedbackNotes::keep_recording`), answered `201 {"recording": …}` or `{}`; anyone
else, and any other method, gets a 404 (`api.rs::a_team_visitors_note_carries_a_session_replay`).
A roll person's session (signed in to roll, the environment's `signed_in`) is also kept without a
note where roll previews keeps the project's sessions (docs/previews.md, "Sessions kept without a
note"), as on previews' proxy: their script is told for how many days
(`FeedbackNotes::session_days`, asked of previews for that preview), and `POST
/__roll/session?why=` from their page is asked of previews again before a byte is read, read in
chunks up to 2 MiB (a 413 past it) and handed on (`FeedbackNotes::keep_session`, with their
`usr_…`, their visit and the page's `why`), answered `201 {"session": …}` or `{}`. Previews keeps
it as its own proxy keeps one (its caps, days, masks, list and waterfall). A link's visitor, a share link's guest, anyone on an open preview, and any other method get
a 404, and their page is told 0 days
(`api.rs::a_roll_persons_session_is_kept_through_previews_and_nobody_elses`).
**A waterfall** for such a session, as on previews' proxy (docs/previews.md, "Named in each
answer"): each answer the app gives that person on a `pv-` host (never roll's own: the gate's,
`/__roll/…`, its pages) carries `Server-Timing: roll;desc="<id>"` after the app's own and
`Timing-Allow-Origin` naming only that preview's own hosts after the app's, and its request line
is kept in the node's memory (`feedback::RequestLog`: the method, the path as it came, no query,
the status, the time to its answer's head and the id; never a header or a body; 200 a preview a
node, the preview being its project's `pv-` environment, since the name alone repeats across
projects; none read older than 2 minutes). Their session's upload hands their lines and the preview's
others then to previews with it (`FeedbackNotes::keep_session`'s `RequestLines`), which masks and
joins them by id as its own proxy's. Nobody else's answers carry either header, and nobody else's
requests are kept
(`api.rs::a_session_keepers_answers_on_a_preview_name_rolls_line_for_the_waterfall`).
**Sign-ins** through the project's OAuth callback (docs/previews.md, "OAuth callbacks") go
through the same port: on a `pv-` environment's own host, an app's 3xx has its `Location` wrapped
when roll previews wraps it (`FeedbackNotes::oauth_wrap`: a trusted preview's authorize URL naming
the callback; nothing else in the answer changes), and `/_roll/oauth/start?to=` is answered after
the environment's gate from roll previews (`FeedbackNotes::oauth_start`: 302, else a 400 page;
`no-store`). Other environments, a deployment's URL and roll's own answers are never asked about
(`api.rs::a_trusted_previews_sign_in_is_wrapped_for_the_projects_callback`).
Each browser a link lets in is its own visitor for previews' replay limits: redeeming the link
sets a random host-only `HttpOnly` visit cookie (roll's alone, never logged) when it has none.
It's taken out of every request to a `pv-` environment before anything else, so the app never
sees it, even once the preview is open to all.

roll previews' share links (someone outside the team, until the link ends) open a preview
environment too, through a port roll previews fills (`integrations::PreviewShares`,
`Apps::set_preview_shares`): on a `pv-` environment, after the bypass and callers and before
sign-in, `?roll_share=<token>` is asked of previews, and a live link sets a host-only
`roll_share_<env>` cookie that lasts as long as the link, then sends the visitor on without the
token. Every later request asks previews again, so a revoked link stops at once; the cookie is
taken out before the app sees it, and the guest is no visitor session (`…/visitors` and its
sign-out stay about people). A person signed in to the environment stays themselves: their session
is read before a share link's cookie, which then goes nowhere. A link that takes notes gets its guest the button, posting from the
page (`POST /__roll/notes`: JSON from the environment's own origin, 64 KiB at most) and listing
only that link's notes; the guest's script isn't told where roll is.

### Permissions and MCP

roll apps adds no token or scope checks of its own. Its routes sit behind rolld's gate
(`crates/roll-auth`; scoped tokens and the catalogue in `crates/roll-access` on
feature/roll-mcp), and every route is classifiable from its pattern alone:

- the service id is in the path, and the environment too wherever an action targets one;
- production is the environment name in the path, so `deploy` (deploy, rollback, promote to
  production) is separable from `write` (deploy to a non-production environment) by the route;
- revealing variables is its own route (`…/variables/values`), so `reveal` is separable from
  `read`;
- deleting a service, an environment or a domain is a `DELETE` on its own path.

The product name is `apps`; the actions are `read`, `write`, `deploy`, `delete`, `reveal` and
`admin`. The route table with each route's action is in http-api.md, "Routes and actions".

roll apps is a member product (docs/members.md, "Built-in roles"): `/v1/apps` is a person's route
at rolld's gate, and a project's members reach its services as their role there allows, decided by
roll-access's rows like any token (a viewer reads; a developer deploys, writes and reveals in an
environment that isn't protected, and changes a service's settings and links only while it has no
production; an admin or owner does the rest, production's `deploy` included). Production is
protected, a preview never is, and any other environment is while it has no data of its own on a
service that links a resource with data (production's links reach it then). `/v1/apps` itself and
its event feed (every service on the deployment), the deployment's `health`, roll previews'
`views`, the GitHub App's installations, plans, imports and SSH stay the operator's. One function
decides it (`Apps::env_protected`), asked by rolld's resolver and by apps' own second checks
(`gate_resource` takes its answer), and a second check asks every grant a request carries (a
person's token and the session it acts within: `api::may`), the environment diff's too.

**Step-up** is roll secrets' (docs/secrets.md, "Step-up"): a signed-in person's session, an
admin's too, must have signed in or confirmed it's them in the last two hours (roll accounts' sudo
mode, `roll_auth::SignedIn::fresh_until`, resolved by rolld's gate on every request and never
cached) before anything that reads production's values, opens a way into it, mints a credential
for it, deletes it or lowers its gates (review 28, finding 1, matching what roll secrets asks of a
step-up environment; `api::need_fresh_on`):

- reading: its variables (`GET …/production/variables/values`), its registry login (`POST
  …/registry-login`), its image (`GET …/deploys/{dep}/image`: layers can hold baked values, and so
  promoting it elsewhere, `POST …/{env}/promote {from: "production"}`; any promote also needs
  `reveal` on `from` and roll secrets' reveal rule there, review 30, finding 2), a job's output
  (`…/jobs/{job}/logs`), and a restore of its volume's backup, into another environment (`from:
  "production"`) or over its own;
- copying its values elsewhere (review 29, finding 2): `PATCH …/{env}/variables {copy_from:
  "production"}`, and a new environment's `PUT {variables_from: "production"}`. A copy from a
  roll secrets step-up environment whose values it would reveal asks too
  (`Apps::need_fresh_to_reveal`);
- running code of the caller's choosing with its values (review 29, finding 3): a job (`POST
  …/jobs`), and a deploy of code from outside the service's source (a tree or an image uploaded,
  an `image` other than the service's own). Both also ask roll secrets' reveal rule on any
  environment, as an exec does. On production each chooses the code it runs, and is asked as the
  next item says (review 32, finding 1);
- changing the code production runs (review 30, finding 1), once the service has a production
  environment: a `PATCH …/services/{id}` that changes its `source`, its `build` (but for `watch`,
  `timeout_s`, `size` and `spa`), `run.start`, `run.pre_deploy` or `run.health_command`, or adds a
  schedule's command or a sidecar (`run.preview_seed` and `run.teardown` run only in previews), and
  a production deploy of a `revision` other than the head of the branch production follows (any
  other branch, tag or commit). Each runs with every production value, so it asks a fresh session,
  `reveal` on production as well as `deploy` (a `deploy`-only token is refused: the second action
  asked inside the request with `Grant::allows`), and roll secrets' reveal rule there
  (`Apps::check_production_code`). Review 31 found the rest of that line, asked the same: a
  promote into production (`POST …/production/promote`, its image is another environment's
  code; from a `pv-`, ephemeral or untrusted environment it's a 400, as Heroku's and Vercel's
  promotions never take a fork's build), a `PUT` of production that changes the `branch` it
  follows or adds or changes one of its `snippets` (HTML in every page it answers; removing one
  isn't asked), and any write of production's variables (`PATCH …/production/variables`: `set`,
  `unset`, `copy_from`, `seal`, `files`, `runtime_only`), from a person or a token, since a
  variable such as `NODE_OPTIONS` or `LD_PRELOAD` steers the runtime itself. That matches roll
  secrets' step-up on a write into a step-up environment (#2806); other environments' variables
  ask nothing more. Review 32 found the last doors, asked the same: a job in production and a
  deploy there of code from outside the service's source (above); a `PUT` of production that
  sets `deploy_tags` to a new pattern (a tag is deployed wherever it points), gives `routes` a new
  or changed entry (another service answers its paths, cookies and all), sets or changes one of
  its `pages`, or sets, moves or widens its `split` (its visitors served by another environment's
  code); and a restore of another environment's volume backup over production's (`POST
  …/production/volume/backups/{bid}/restore {from}`: a 400 from a `pv-`, ephemeral or untrusted
  environment, as a promote is). Removing a route or a page isn't asked. Review 33 found four
  more, asked the same: a data copy into production's database (`POST …/production/data/copy`:
  its source's dump runs as the database's owner; a `from_secret_ref` into a `pv-`, ephemeral or
  untrusted environment is a 400, as a promote is) and a cutover onto another (`…/cutover`); a
  `PUT` of production that sets or changes a `config` key (what it reads without a deploy;
  removing one isn't asked); a link made or changed on a service with a production (`PUT
  …/links/{kind}/{ref}`: production's variables come from it at its next deploy); and the
  service a site's edge functions go to, which is only the one "Run its functions" made for it
  (`functions_for`, kept by id, never a service by its name: "Edge functions"). Two links that
  give one variable are refused, the second a 409 naming both, rather than the later by `kind,
  ref` winning at a deploy. Review 34 found the copy keyed on the path: an environment without
  data of its own copies into the linked database itself, which is production's, so its copy and
  cutover ask the same whenever the service links data (`Apps::copy_targets_production`, which is
  `Store::env_protected`, members' rule too: another service's production may use that database,
  so deleting this one's production changes nothing; one with data of its own copies into its
  branch and asks nothing more), and a `from_secret_ref`
  is checked trimmed, as the copy reads it. Review 34's product gap 1 closed the way such an
  environment comes about: a new environment has data of its own by default, so sharing
  production's database with one (`data: "none"` on a new environment, or turning a branch off,
  on a service that links data) asks the same ("An environment's own data"). Until it's asked for,
  a new environment is judged as one without data of its own at rolld's gate (it isn't made yet),
  so a developer's default rules still don't make one on a service that links data. What production runs without them is the service's settings as
  someone who could read its values left them, at the head of its branch, or its own image: a
  plain redeploy, or the deploy a landing makes, asks nothing more.

  So a `deploy`-only token deploys production from its branch, redeploys, rolls back and
  promotes nothing; for the rest it needs `reveal` on production too. `roll apps deploy .` (an
  upload) and `roll apps run` from CI into production, and Terraform's `roll_app_variable` and a
  `roll_app_environment "production"` with a `branch`, `snippets`, `routes`, `pages`, `split` or
  `config`, and a link on a service with a production, take a token with `reveal` on production
  as well as `deploy`. The 403 names what was asked
  ("changing production's variables needs reveal on production as well as deploy: …");
- a way in: a shell (`…/shell`, the dashboard's `POST …/shell/sessions`), `…/exec`, `…/files` (`GET`
  and `PUT`), a `…/tunnel` (to its database's port too) and its sandboxes (`POST …/sandboxes`, a
  sandbox's `…/exec` and `…/files`); a stream asks before the WebSocket upgrade. A sandbox with
  `variables: true` holds every value, so it also asks roll secrets' reveal rule on any
  environment, as a shell does (review 32, finding 2);
- credentials: its deploy hook (`POST …/hook`), its runtime config address (`…/config/rotate`),
  its database password (`…/template/rotate`), and a link's credential (`POST
  …/links/{kind}/{ref}/rotate`, on any environment: a link is the service's);
- deleting it (`DELETE …/environments/production`), and a `PUT` of it that lowers a gate: fewer
  `approvals`, a `freeze` lifted or changed, any change to `access` (a new token, password, sign-in
  or bypass secret is a new way in; `null` none), `allow_ips` widened or emptied, `firewall`
  changed other than by adding deny rules (blocking an address from the logs isn't asked),
  `wait_for_ci` off, `egress` opened (review 29, finding 9), or a `mirror` set, moved or widened
  (review 30, finding 5; a `split` chooses its code, above).

On any environment it also asks to make a saved query's link (`POST …/template/queries/{q}/links`: a
link hands out rows), to change the text of a query with live links (`PATCH …/template/queries/{q}
{query}`, or restoring a version: what its links hand out; that takes `admin` at the gate too,
review 28, finding 3), to delete a service, or to offer it to another project (`POST …/transfer`).
Reading rows in Data isn't asked: it's the person's own read, as a database console is.
Otherwise it's refused as secrets refuses it, 403 `step_up_required` saying what was asked
(`api::need_fresh`, the one check), and the dashboard's "Confirm it's you" dialog asks and runs the
call again (every apps call goes through `withReauth`). Where roll apps writes into roll secrets
as the person (a variable in the service's folder or a `roll://` one bound to them, a link's keys
moved in or deleted, a link's key rotated, a `secrets: "switch"` move's keys left behind, a
reference used once) and secrets asks their session for step-up, it answers the same 403
`step_up_required` (`integrations::StepUp`), never a plain refusal: a new link is kept, and setting
it again moves its keys. Its reads do the same (review 29, finding 6): a shell, exec, files, a
job's output or `…/variables/values` in a step-up environment answer `step_up_required`, never
"you may not reveal" (`SecretSource::may_reveal` carries the `StepUp`). A deploy's own move of
the variables into roll secrets that meets it records nothing and waits: the next deploy or move
from a session that confirmed it's them makes it (finding 7). Nothing without a session is asked: the
operator's token, an open daemon, a roll-access token (`rlt_…`, `rlo_…`: `roll login`'s
connection, an MCP client), an agent, or a person roll acts for without a session (their SSH key,
added only from a fresh session as a token is; a chat button). Such a token can't skip it: roll-access gives rules that
`reveal` or `admin` on any product (an `ask` too) only from a fresh session, whether a token is made,
widened, approved, given a new secret or an OAuth client connected, and a machine client made or
given a new secret (review 28, finding 4, and review 29, finding 1; docs/permissions.md,
"Step-up"). The CLI signs in with a token, so it never meets it.

**An agent's call** through roll MCP (`/v1/mcp`, its request carrying
`roll_access::evaluate::McpCall`) asks roll secrets as roll secrets' own routes answer one (#2933,
review 33, finding 1): roll apps' `Asker::mcp` marks the caller rolld builds for it
(`Caller::through_mcp`), so a job, its output, a sandbox with variables, production's code and a
data copy's reference never spend a person's approved reveal for their agent; the agent is told
that the person asks for it themselves (403 `reveal_approval_required`).

### On the fleet

- Ownership: lease `apps:service:<id>`. The owner runs the service's deploy queue, waking proxy,
  autoscaler, cron schedule and meter. Any node accepts a request for a service's hostname and
  hands it to the owner with `Cluster::dispatch` (WebSockets included). The forward goes to the
  owner's own route for it, `/internal/apps/public` (`public::with_forwarded`, merged into
  rolld's internal API behind `require_signed`: only a node's signed request gets in), with the
  service, environment and deployment (`x-roll-apps-target`) and the visitor's own path and
  query (`x-roll-apps-uri`) in its headers, as storage's internal routes carry theirs; roll's own
  headers are taken off a visitor's request where it comes in. Never as a call to the API (an
  app's paths aren't the API's), and never trusting a header another product's forward could
  carry: a first version marked public traffic with a plain header that any product's forward
  (S3, deploy hooks, roll code) passed on from a visitor, which would have reached any
  service by id past a private environment's access (an independent review found it before it
  reached main; `a_visitor_cant_reach_a_service_through_the_internal_route` keeps it out).
  Without the route at all, a visitor who reached a node not owning the service got the API's 404
  (`apps-control/tests/cluster.rs`: two nodes in one process, each with its own server and fake
  runtime, sharing a store: a visitor and an API call through the other node, a static site's
  rewrite to a service the other node owns, a killed owner's service woken and deployed on the
  node left once its lease expires, a deploy in flight on a killed owner finishing on the node
  left with the dead one fenced off, and a joining node taking services with no visitor's request
  failing, a static site served by the node that takes it over from its tar in object storage
  with nothing built again, a tunnel opened at a node that doesn't own the service, and a cron
  service's schedule and runs on the node that takes it over). The
  join test found a roll-cluster bug: mid-handoff the joining node still sent a
  service's requests to the old owner, which sent them back, until the hop limit answered 508;
  now a forward that would go straight back to the node that sent it asks the backend instead of
  the node's memory (`Cluster::dispatch`). A node that takes a
  service over starts from the store, and keeps what the previous owner left running of each
  environment's live deployment (its instances' names say their deployment; one that answers is
  taken as running: `EnvLive::adopt` with `Runtime::adopt`, which makes it this process's own,
  its output followed from then, the instance numbers after it), so a node's death or a rolld
  restart costs visitors no cold start. Docker checks the container runs and reads its port (a
  web instance's is its network sandbox's, `<instance>-net`;
  `docker.rs::a_restart_keeps_the_running_container`, frozen too);
  Fargate takes a task `list` found from another process (its newest RUNNING one, its private
  address; any other task of that name stops), so a sleep or a scale-in stops it as any other. If ECS doesn't
  answer within 5 s, the task is taken as it was listed, and looked at again later. Of the app's output around such a move, a few seconds can
  be missing from the environment's log or be in it twice (CloudWatch has all of it).
  Only a web service's or a worker's, of the deployment its label or tag names (a cron run's or
  a job's container is `…-run<n>`, never kept); a frozen one is kept asleep with nothing asked of
  it, a TCP service is checked by its port accepting, an HTTP one by an answer; new names start
  past every one seen, and never one this process made (a request that loads the environment
  mid-deploy once removed the deploy's own instance being health-checked). Anything else of the service's (older deployments, jobs, one that doesn't
  answer) is removed, and so is all of it if the environment can't be loaded (tried three times,
  a second apart at most), unless the service moved on meanwhile. **Variables that can't be read
  then take nothing down** (`live::Unread`; `api.rs::a_restart_while_variables_cant_be_read_takes_nothing_down`):
  - A `roll://` reference that doesn't resolve, roll secrets not answering, an image's login that
    can't be read, or whether its person may still deploy it can't be told
    (`api.rs::a_deployment_whose_maker_cant_be_checked_yet_isnt_held`): what runs is kept with what
    it has, one that crashes starts again as the same instance, and nothing else starts (a data
    copy's own tools do: they get nothing of the app's). A restart is refused (409), and a visitor
    to a sleeping one gets a 503 with `Retry-After` ("Not available right now"), which names nothing.
  - A product or a store that doesn't answer at all counts as one that can't be read after five
    seconds (`LiveConfig::load_within`). All who come at once wait for one reading, which goes on
    if they leave; where nothing runs, they wait for a second one too, as long at most. Nothing
    starts then, also where only a link's product is silent: unlike one that answers with an error
    (below), it may be back in a moment, and nobody knows yet what's missing.
  - Only a link's variables missing: they're read once more before anything starts (a database
    product is often up only a moment after roll), and if they still can't be, or the product
    hasn't answered in five seconds, an instance starts without them, so a database that was
    deleted after its app went live never keeps the app asleep. `run.restart_every_h` never
    replaces an instance that has them by one without.
  - The environment's log and its `notices` say what's missing and why. It's read again after a
    minute, twice as long each time up to an hour, and as soon as rolld has started roll-access and
    roll previews, which it does after roll apps. With nothing running, a visit reads it too: a
    second after the last time at the soonest, twice as long after each visit's reading up to a
    minute, since every reading of a secret is audited and a stranger's visits may never end. Then
    a sleeping one starts with all of it, and an instance that started without some of it is
    replaced.
  - Until all of its variables can be read, nothing a kept instance prints, traces or measures is
    kept, since which values to take out of it isn't known
    (`live.rs::what_a_kept_instance_prints_is_kept_only_once_its_values_are_known`): the
    environment's log and `notices` say so, and then how many lines it was. After a link's
    resource went for good, that ends with the next deploy.
  - Fargate starts a new task each time, with what the instance was adopted by. So there one that
    crashes isn't started again until nothing it needs is missing, and it isn't put to sleep, by
    itself or by a person (409)
    (`live.rs::a_kept_instance_never_starts_without_its_variables`). Workers aren't scaled in
    while none could be made again, on any runtime.
  - A rotated credential isn't revoked while a kept instance may hold it, and a preview's
    `run.teardown` doesn't run without what it needs (a `job.failed` says why).

  On a runtime the nodes share (Fargate), a node giving a service up (a
  handoff, or fenced) lets its instances go untouched (`EnvLive::let_go`; on a runtime it alone runs, `EnvLive::retire`:
  its instances leave rotation and stop once their requests in flight end, not under them. No node
  but the owner ever has live state, and a request with no body that met the service moving is sent
  on to the new owner a moment later; a takeover's sweep spares a deploy this node is running,
  which a new service's lease taken mid-deploy used to remove.
  `cluster.rs::a_joining_node_takes_services_with_no_request_failing` passes 72 parallel runs, was
  1 in 12 failing; `Runtime::release`
  forgets the tasks and stops following their logs, which the next owner reads from its
  adoption on; stops and removes it had already spawned, a drain or a scale-in, don't run), and
  only a service's owner adopts (a request that reached the old node as the service moved is
  refused, not served by taking the instances back), so it never stops what the next owner just kept
  (`a_takeover_keeps_the_instances_the_dead_owner_ran` and
  `a_handoff_on_a_shared_runtime_keeps_the_instances`, two nodes on one runtime;
  `fargate.rs::a_restart_keeps_the_running_task`, on the fake ECS; an independent review found
  the job, handoff, TCP-probe and naming cases). A deploy in flight when its
  service leaves the node goes on at the new owner, from the start (builds are idempotent: same
  revision, same image tag). The node that lost the service stores no end of it and reports none,
  whether its lease ran out or was handed over (`Apps::goes_on`,
  `cluster.rs::a_deploy_in_flight_on_a_killed_owner_finishes_on_the_node_left`); one a person
  canceled stays canceled. An image that was built already goes on as it is
  (`a_deploy_in_flight_goes_on_with_the_image_its_dead_owner_built`). An upload stays until the
  owner that goes on has built from it; one whose deploy ended without that is deleted by the
  service's owner within a minute (`sweep_uploads`), or with the service. Jobs, cron runs and data copies aren't run again: the new owner ends
  those it finds running as failed (`Apps::end_of`,
  `cluster.rs::a_run_stopped_with_its_nodes_lease_isnt_canceled`); so one a person canceled shows
  as failed when the service leaves the node before it has stopped.
- Every catalog write that belongs to a service is a `code_sql` write closure; the switch of an
  environment's active deployment is a compare-and-swap on the previous pointer, so two nodes
  that briefly both think they own a service can't both switch it. An owner first raises the
  service's fence to its lease's epoch (`Apps::fence`), then reads what it acts on: a switch an
  earlier owner sent has landed by then, or is refused
  (`cluster.rs::a_switch_that_lands_after_a_takeover_is_refused`). Where the fence can't be raised
  (the cluster's table was made anew, so its epochs are lower than the fences), the service is
  loaded and serves as ever, and only its deploys wait, with a warning in the node's log
  (`cluster.rs::a_fence_that_cant_be_raised_stops_deploys_and_nothing_else`).
- The store is `code_sql`: SQLite at `<home>/apps.db` on one node, the system database's `apps`
  schema in a cluster.

## Observability and cost

- **Runtime logs**: each instance's stdout and stderr, line by line with the time, stream and
  instance, kept in memory per environment (the last 5,000 lines) and appended to log chunks in
  object storage (`apps/logs/env/<service>/<env>/<first ms>-<seq>.ndjson`). They're kept 7 days,
  or 30 or 90 with the environment's `log_retention_days` (Railway's and Render's longer
  retention; a preview's stay 7), its access log, traces, OTLP metrics, events and Vitals with
  them: each hour the service's owner deletes the chunks past it, and a deleted environment's or
  service's go with it (`api.rs::logs_past_their_retention_are_deleted`). `roll logs -f`
  and the dashboard follow them over server-sent events. They're read back by time (`before=`,
  `since=`: memory, then the stored chunks newest first, one that starts after the window
  skipped by its name) and narrowed to an `instance`, a `deployment` or a `stream`, a search
  (`q=`) included; a route's own narrowing (one cron run's lines, the access log's `status`)
  holds for all of them (`roll apps logs --before 2h --instance 1`; the dashboard's Logs read up to a
  time, "Now" or one that's picked, and go back from there with "Earlier"; Railway's, Render's,
  Cloud Run's). Logs search everything the environment keeps (`log_retention_days`), show a search
  hit's neighbours ("The lines around it": up to half a minute
  after it, read back from there), and download what's shown as text or as one JSON object a line
  (Railway's Log Explorer, Cloud Run's Logs Explorer). A search takes `"a phrase"`, `-word` and `OR` (`logs::Search`;
  every word otherwise, any case; the live filter reads them the same way), and what it found is drawn
  over its time as 60 bars above
  the lines, what went wrong in red (Railway's Log Explorer). A search is kept in the page's URL
  (`place=logs&find=…`), and
  opening such a link runs it, so a teammate sees the same lines; one that looks like a password or a
  key stays out of it.
- **Metrics** per service and environment, per minute: requests, 2xx/4xx/5xx, latency p50/p95/p99
  (a fixed-bucket histogram at the proxy), CPU (cores used), memory (bytes resident), instances,
  cold starts and their duration (from wake to the first byte the instance answers). Kept 7 days
  at minute resolution in the store, then 90 days as hourly rollups ("Metrics past a week"). The
  charts of the Overview and of Numbers' "Over time" mark each deployment that went live
  in the window; a mark opens it in Deployments, with its commit, message and who (Vercel's
  and Render's deploy markers: did that deploy move the errors or the latency).
  Each instance's own CPU and memory over the last hour (Railway's per replica, Render's, Fly's)
  come with them (`by_instance`): the samples the reaper already takes for metering and
  `cpu_target`, kept by minute on the instance (60 a piece, in the owner's memory, gone with the
  instance), in Numbers' "Instances" with each one's CPU (of its cores) and memory (of its limit)
  and its line: one instance pinned while the others idle is a hot key or a stuck
  request, not load. A runtime that can't measure an instance (Fargate) has none.
- **Errors and latency by route** (Vercel's Observability, Render's slowest requests):
  `GET …/routes?minutes=` (5–60) groups the environment's access log by method and route, an
  id-like segment folded as `:id` (a number, a UUID or hash, a generated `usr_8f3k2j9d`; never a
  word, `v2` or `page-2`) and the query dropped: requests, 5xx, 4xx, p50, p95 and the slowest.
  A WebSocket counts as a request. How long it was open isn't a latency, here and in every alert
  and objective; its access line says it.
  It answers the busiest, the most 5xx and the slowest (5 requests or more), 50 of each, read
  from the newest 50,000 lines (`cut` says when it stopped there) with at most 1,000 routes kept
  apart (the rest one `*`). Nothing new is stored: the proxy already writes the line. Numbers'
  "Routes" shows it (by requests, by what failed or by the slowest); `roll apps routes --sort errors`.
  The same requests come split by the deployment and the instance that answered
  (`deployments`, `instances`; Render's instance breakdown, Railway's per-replica graphs): each
  access line names its deployment, so during a gradual rollout the canary's 5xx and latency
  sit beside the live one's, and Numbers shows "By deployment" in Routes, and each instance's in
  Instances, when more than one answered.
- **Metering**: usage per service and environment per hour: CPU-seconds used, GB-seconds of
  memory resident while running, requests, egress bytes, build minutes. A WebSocket's and a TCP
  connection's bytes are metered once a minute while it's open and the rest when it ends
  (`carried.rs`): a WebSocket's to the client, a TCP connection's both ways. Connections that break
  off are counted like any other. What counts is what roll has sent, so of one that breaks off up
  to a few MB may not have arrived. Suspended and stopped instances meter nothing. A finished
  minute is written once: while the database can't be reached it isn't kept for later
  (`Apps::flush_meters`), unlike the other products' usage.
- **Prices** (roll cloud, per second of real use; the dashboard shows them and the month so
  far):

  | what | price |
  | --- | --- |
  | CPU | $0.000012 per vCPU-second used ($31 per vCPU-month flat out) |
  | memory | $0.000004 per GB-second resident ($10.4 per GB-month) |
  | egress | $0.05 per GB |
  | builds | $0.005 per build minute (×2 medium, ×4 large on the fleet) |
  | stored | $0.10 per GB-month: logs past a week (an environment keeping them 30 or 90 days) and build, layer and Next.js caches, metered hourly as `stored_gb_hours` |
  | requests | free |

  An idle service costs $0.00: it is stopped, and a stopped instance meters nothing. A
  low-traffic site (a request a minute, 50 ms of CPU each at 100 MB) is about 1,440 s of
  running a day if each request keeps it awake 1 s, a few cents a month.
- **A quote before it's made** (Supabase's cost confirmation, PlanetScale's `confirm`):
  `POST /v1/apps/quote {run}` answers what a service run so costs at most: an instance's hour
  at its whole CPU and memory (its sidecars' too), its `min_instances`' hour while idle (none
  when it sleeps), and a month at `min_instances` and at `max_instances`. A ceiling: instances
  meter what they use. New service shows it, and MCP's `apps_quote` lets an agent say
  it before it makes one. `api.rs::a_project_over_its_spend_limit_is_paused_until_the_limit_is_raised`.
- **What roll pays for idle**: locally nothing but disk (images, stopped containers). On the
  fleet, the image in ECR ($0.10/GB-month) and the warm window's Fargate seconds.

## Errors

An environment's errors, grouped from its log with nothing to install (Cloud Run's Error
Reporting; `errors.rs`): `GET …/errors?minutes=`, "Errors" in the dashboard's Logs (the newest of
each opens whole), `roll apps errors [--sample]`.

- **A trace is one error.** Each instance's and stream's lines are followed: Python's
  `Traceback (most recent call last):` to its last line (`ZeroDivisionError: …`), a JVM's
  `Exception …` or `com.acme.Oops: …` with its `at`, `Caused by:` and `... N more` lines,
  Node's `TypeError: …` with its `at` lines, Go's `panic:` with its goroutines, Ruby's
  `…:in '…': msg (Error)` or a Rails log's `Error (msg):` with its `from` lines, PHP's
  `PHP Fatal error:  Uncaught …` with its `#N` frames and `thrown in`, .NET's `Unhandled
  exception. System.…` with its `at` lines, Rust's `thread '…' panicked at` with its message and
  backtrace or note, Elixir's `** (Error) msg` with its `(app …)` frames
  (`errors.rs::traces_join_across_their_lines_and_group_by_their_error_and_frames`); another instance's lines in between
  don't break it.
- **The same error is one group:** a trace's error type and first three frames, with line
  numbers, addresses, ids and quoted values taken out (so `line 10` and `line 42` of the same
  bug count together); an error line with no trace (its level `error` or worse; a JSON line's
  `msg`) by its message the same way (`payment 17 failed` and `payment 98 failed`).
- **Each group:** its count, first and last seen, how many instances, and the newest whole as
  its sample (8 KiB). The most frequent first, at most 50, from at most the newest 100,000 lines.
- **A bundled Node server's frames name its source** (Vercel's, Sentry's source maps): a Node
  build that writes source maps (`--sourcemap` on its build command or a script it runs, as
  esbuild, tsup, rollup and swc take it; `tsc` with `sourceMap` or `inlineSourceMap` in the
  tsconfig it builds with) starts with `--enable-source-maps` joined into `NODE_OPTIONS` (after
  the app's own value), so a stack says `src/orders.ts:42` rather than `dist/index.js:1:88213`,
  and an error group's frames and fingerprint follow the source across rebuilds. The plan says so
  (`source_maps`). Without maps it stays off: Node pays for it on every stack it formats.
  `source_maps::tests`.

- **A trace is one entry in the log too.** The same joining marks each line as it's written
  (`trace: start` on the first, `more` on the rest from its instance and stream), so the dashboard's Logs
  show a trace as one entry at its first line, however other instances' lines fall between
  (the rest folded under it), and `roll apps
  logs` prints its lines together under the first (`┆`, no times of their own; a followed log
  marks them as they come). Drains and stored chunks keep the mark.
- **A new one tells someone** (Sentry's and Error Reporting's new-issue alerts): each minute
  the owner reads what's new in the log, and a fingerprint the environment has never had is an
  `error.new` event, once ever (`error_groups` keeps them, so a restart doesn't repeat one; at
  most five said an environment a minute and 1,000 kept, so an error line whose words vary can't
  flood anyone), for
  notifications (on by default) and webhooks. It names the error's type (`ValueError`, `panic`,
  `an error line`), never its message, as `alert.log` names its pattern and never a line.
- **Its lifecycle** (Cloud Run Error Reporting's, Sentry's resolve and ignore): a group is open,
  resolved or muted (`PATCH …/errors/{fingerprint} {state}`, the dashboard's "It's fixed", "Mute it" and
  "Open it again"; a write, the team's triage). A resolved one seen again is open again and an
  `error.regressed` event (on by default), naming the deployment it came back in; a muted one is
  never said. Each group says the deployment it was first seen in (`first_deployment`, the
  instance that wrote it), as the listing shows (`state`, `first_deployment`).

`errors.rs`' unit test joins and groups Python, Node, JVM and Go traces and JSON error lines;
`api.rs::a_new_error_is_an_event_once` reads them back over the API (a trace's lines one group, the
newest its sample), and sees one event for an error, none for it again, one for another,
and never the card number in its message.

## Log levels

An app's line says its level the way its logger writes it (Cloud Run's severity, Railway's
`@level`): a JSON object's `level`, `severity`, `lvl` or `log.level` (a name, or pino's and
bunyan's numbers), logfmt's `level=`, or an upper-case level word among its first three
(`2026-11-14 10:00:00 ERROR …`, `[WARN]`), or a bracketed one in any case (nginx's `[notice]`,
Apache's `[error]`); prose that mentions an error isn't one. It's read
once, as the line is written, and kept with it (`LogLine.level`, absent when it says none), so a
read costs nothing more; lines written before levels were read have none. `?level=warn` (`roll
logs --level warn`, "Warnings and errors" in the dashboard's Logs) keeps warnings and worse, live and back
through the stored days, and the dashboard draws error and fatal lines in red (an nginx notice on
stderr isn't an error) and says "warning" before a warn line whose first words don't.
`an_apps_log_filters_by_the_level_its_lines_say`.

**By a line's fields** (Railway's `@attr:value`, Cloud Run's `jsonPayload`): `?where=level:error
user_id:42` keeps the lines whose fields say all of it, a JSON object's (a dotted key reaches
in: `req.method:POST`) or logfmt's pairs; `key:*` asks only that it's there, `-key:value` that it
isn't that, a quoted value holds spaces, values compare as text in any case (so `user_id:4`
isn't `42`, and `ok:false` matches JSON's boolean). Read back through the stored days and
followed live (`roll apps logs --where …`); at most ten terms (`log_where.rs`). The dashboard's
filter box takes both: its field terms go to `where`, its other words stay a text search, and
the live view matches them the same way (`lib/log-where.ts`).

## A project's logs together

A project's Logs view (beside Canvas and Previews; Railway's Log Explorer) follows every
service's runtime log in one environment and merges them by time, each line named by its
service, with a level and a text filter as a service's Logs have. It reads each service's own
stream (the same route and permission as those, so nothing new can read them) and keeps the
newest 2,000 lines on screen; Enter in its filter searches the last 7 days across the services.
Looked at against a live rolld with two nginx services (2026-11-15), wide and at phone width,
where the time moves into the service's title and lines wrap only where they must.
`roll logs --all-services [-p project]` does the same from a terminal: each service's newest
`--tail` merged by time, or followed together with `-f`, with the filters `roll logs` takes
(`--level`, `--http`, `--since`, `--grep`). `a_projects_services_logs_read_together`.

A project's Metrics view (beside Logs; Railway's Observability, Vercel's) puts its web services
side by side in one environment over the last hour or day: each one's requests, its share
answered 5xx, its worst minute's p95, its open error groups and a line of its requests. The
worst comes first (5xx, then open errors, then p95), and each row opens that service's
Numbers. Each row reads its service's own metrics and errors routes, so nothing new reads them and
each read is allowed as on that page.

Above the table is the project's board (Railway's observability widgets, Cloud Monitoring's
dashboards): charts someone picked, kept with the project for everyone on it
(`GET`/`PUT /v1/apps/projects/{project}/board {panels}`, at most 24, in order). A panel is one
service's metric in one environment: requests, 5xx, the 5xx share, p50, p95, p99, CPU, memory,
instances, cold starts, egress or requests over capacity, or `app:<name>`, one of the app's own
series (what it sends or roll scrapes, and its log metrics). The board holds only what to draw:
each panel reads its service's own Metrics routes, so it shows nothing its reader couldn't read
there, over the view's range. Only the project's own services go on it.
`api.rs::a_status_page_shows_the_projects_checks`.

## Traffic between services

The project canvas draws the calls between a project's services (Railway's network flows, GA
2026-02) on the lines between their cards: a linked pair's line carries them, a pair with no link
gets a dashed one. A line is as wide as its last five minutes were busy, carries a dot while
calls flow (none under reduced motion), and turns the danger colour when some were refused or
broken off. Its middle shows the rate; hovered or focused, the connections, bytes each way and
resets. `GET /v1/apps/projects/{project}/traffic?since=` (the `apps_traffic` MCP tool) answers the
same as edges `{from, to, environment, conns, bytes_in, bytes_out, resets}`: `from` the caller,
`bytes_in` what it sent, `bytes_out` what it got back.

Private calls go container to container, so rolld never sees them, and reading a namespace's
netfilter state takes `CAP_NET_ADMIN` there. So each web instance's network sandbox gets a counter,
`<instance>-flows` (`runtime/flows.rs`): a container in the sandbox's network namespace with
`NET_ADMIN` and no other capability (as root, which `nft` needs; read-only root, 32 MiB, a tenth
of a CPU, no logs), from the WireGuard image roll already pins for private networks (its nftables
1.1). It's made and started in the background once its instance is made, so a new instance
never waits for it. It loads one table and then every 10 s writes its counters as `nft -j` JSON into a directory
of rolld's (`<home>/apps/flows/<instance>/`, `0733` under a `0700` one), renamed into place:
- The table counts per peer address, in sets the kernel keeps (at most 4,096 addresses a set; a
  new peer past that isn't counted and its packets pass): TCP SYNs in (connections), bytes in to
  the instance's own ports, bytes out from them, and resets either way (a refusal, or a
  connection broken off). The rules accept everything; nothing leaves the kernel per packet, and
  there's no connection tracking, so nothing is kept per connection.
- Only the instance's ports count: what it calls itself goes out from other ports and is counted
  at the service it calls, so a call is counted once, where it lands. Bytes are the IP packets'.
  Loopback (a sidecar), the host's own connections (rolld's proxy and probes, from the gateway)
  and anything not a service count for nothing.
- Every 15 s the owner of each service reads its instances' files, takes what grew since the last
  read (a counter that went down started again: counted from zero; one adopted after a restart
  starts from its first read), and names each address's service from Docker's own map of the
  project network (`GET /containers/json` on it: instances, sandboxes, workers, cron runs and
  jobs, never relays, proxies or peers). The minutes are written with the other metrics and kept
  as they are (minutes 7 days, then hours, `traffic_metrics`).
- A project's network is its own, so a peer of another project's can't be on it. That's checked
  anyway: an address the map gives another project's service (or another environment's) is never
  counted and is said in rolld's log, and the route answers only edges whose both ends are the
  project's.
- Its cost per instance, measured on ai-server (2026-12-04, a counter beside a busybox `httpd`
  under a client calling it in a loop): one more container beside the sandbox (made with it,
  started off its path, so a deploy or a cold start waits for nothing more; removed with it),
  1.4 MB of memory between writes and 7.6 MB at its peak while `nft` runs, and 59 ms of CPU in
  70 s (some 8 ms a write, 0.08% of a core). In the kernel, a set update on each packet to or
  from the instance's ports: 2,000 calls (`wget`, a process each) took 5.1–6.3 s with it and
  5.1–5.9 s without, about 7% more in both orders (at most 0.2 ms a call), under other tenants'
  load of 45–64, so partly that load's noise.
- Where it isn't counted the route says `counted: false` and the canvas draws no traffic rather
  than numbers that miss calls: on the fleet (Fargate's tasks have no namespace roll can join;
  VPC flow logs would count by ENI, not by service, and lag minutes), on Docker without network
  sandboxes (`ROLL_APPS_NETNS=0`, gVisor), and with `ROLL_APPS_FLOWS=0`. Any instance can be a
  caller (a worker, a cron run, a job); only calls to an instance with a sandbox (a web or TCP
  service's) are counted.
`api.rs::calls_between_a_projects_services_are_edges_of_its_traffic`.

## Request logs

Every request through the proxy is a line in the environment's access log (`http:<service>/<env>`,
`?http=1` on its logs route, "Requests" in the dashboard's Logs, `roll logs --http`), as Railway's HTTP
logs: method, path (no query string: it can carry tokens), status, milliseconds, bytes out, the
instance, the request id (`X-Request-Id`, made when the client sent none) and a cold start's wait.
Every line carries who asked: the client's address (the one the fleet vouches for), its user
agent and the host, which is what an allow list or a firewall rule is written from. An answer
roll gives itself before any instance is a line too, with `by` saying why (`allow_list`,
`firewall`, `rate_limit`, `private`, `maintenance`, `wake`, `capped`, `not_deployed`, `moving`,
`unavailable`), and it's metered: a service that can't wake shows its 503s as errors, so
`alert.errors` fires (`api.rs::requests_are_access_lines_filtered_by_status`). `status` (`500`,
`5xx`, `400-499`), `min_ms` and `by` (one reason, or `any`) filter it, read or followed. It's
apart from the app's own output, so a busy service's requests don't push its logs out of memory.

## Metric and log alerts

Each minute the owner of an environment reads its last five finished minutes against the live
deployment's `run.alerts` (Railway's monitors, Heroku's alerts): memory at or above
`memory_pct` of the limit per instance in every minute (default 90), 5xx answers at or above
`error_pct` of at least 20 requests (default 5), p95 latency at or above `p95_ms` in three of the
minutes (default off), each instance's CPU at or above `cpu_pct` of its vCPU in every minute
(default off; Railway's CPU monitor). Each is one event (`alert.memory`, `alert.errors`,
`alert.latency`, `alert.cpu`) when it starts, notified like a crash loop, and can fire again once
it has cleared. The dashboard's Alerts has the thresholds ("What counts as a problem"), as does
`roll.toml` `[app.run.alerts]`.

**Alerts on the app's own gauges** (Cloud Monitoring's metric alerts): `alerts.metrics`, at
most 10 entries like `{ name = "queue_depth", above = 1000, minutes = 5 }`. They're Alerts'
"Its own numbers" and `roll apps set --alert-metric
'queue_depth>1000 for 5m'`. Each is read once a minute, the same way scaling on a gauge reads
one: each series' newest point in the last minute, from its Prometheus endpoint, OTLP or a log
metric, taking the largest, or the sum with `sum`. It fires as `alert.metric` (naming the gauge,
its value and the threshold) after `minutes` judgments running (1–5, default 3) find it past its
one threshold, above or below. A judgment that finds it back, or finds nothing, starts the run
again, and the resolution names the gauge (`api.rs::a_5xx_rate_past_the_alert_is_an_event_once`).

**Unusual for the hour** (Vercel Observability's anomaly alerts): with `alerts.anomaly` on
(Alerts' "It isn't as usual", `roll apps set --alert-anomaly on`, default
off), each minute's judgment also reads the last hour against the same hour of the week over the
last four weeks (`metrics_hourly`; at least two of them must have rows), taking the median of
each. It fires `alert.anomaly`, notified by default, with `data.kind`, `value` and `usual`, when
requests fall below a fifth of a usual 100 or more (`traffic`), when the error rate is at least
three times its usual and at least 1% of 50 or more requests with 10 errors (`errors`), or when p95
is at least twice its usual and at least 200 ms (`latency`). These catch what no fixed threshold
would: a service whose traffic stops at noon, or one that's twice as slow but under `p95_ms`.
`api.rs::a_5xx_rate_past_the_alert_is_an_event_once`.

**Metrics past a week** (Cloud Run keeps six weeks): minute rows are kept a week; before they go
they're rolled up into hours in the same transaction (`metrics_hourly`: counts summed, latency,
CPU, memory and instances their peak), kept 90 days. A range past a week (the page's 30
days, `?minutes=` up to all of them) answers a point an hour (`step: 60`), those hours and the week's
minutes grouped
(`metrics_past_a_week_come_from_hourly_rollups`).

**Saturation** (Cloud Run's max-instances warning, Heroku's queue time). At `max_instances` a
request isn't queued: it goes to the least busy instance even past its `concurrency`. Each such
request is counted that minute (`over_capacity`, "Found all busy" in Numbers' "Over time", and
`roll_apps_over_capacity_per_minute` for a scraper). `alert.capacity` fires when at least
`capacity_pct` of five minutes' requests (at least 20) were over capacity. It's on by default at
10%, notified by default, and its message names the instances and concurrency to raise.
`saturation_is_counted_and_alerted` covers it.

A hard limit instead (Cloud Run's, Fly's `hard_limit`): with `run.queue_s` (1–60; Settings'
"Let a request wait"), a request that finds every instance at its `concurrency` at
`max_instances` waits up to that long for one to finish a request (no polling: each finished
request wakes one waiter). If none does, it gets a 429 ("Every instance of this service is busy")
with `Retry-After` and counts as over capacity, so `alert.capacity` reads it. The wait is in the
access line's `waited_ms`. Below `max_instances` nothing waits: a new instance starts and the
least busy takes the request meanwhile, as without it. Every request the app gets carries
`X-Request-Start` (Heroku's: unix ms when roll took it), so an APM agent shows the time it queued.
`api.rs::requests_past_an_instances_concurrency_scale_it_out_and_back_in`.

**One route** (Cloud Monitoring's path filters): `alerts.routes` (at most 10; Alerts' "One of
its routes") watches a route
group as Routes shows it (`/users/:id/orders`; a path given is folded the same way) or every route
under a prefix (`/api/*`), for one method or all, with a 5xx share (`error_pct`), a p95
(`p95_ms`) or both. Each is judged with the same minute from the access log's last five minutes
(20 requests at least; WebSockets don't count towards a p95's), and fires `alert.route` once per route and kind (`errors` or `latency`; an on-call incident each)
until it clears (`alert.resolved` naming the route): a checkout failing while the rest of the
service is fine, which the service's own share hides. `roll apps set --alert-route 'POST
/api/checkout 5xx>=2%'` sets one (again for more, `none` for none). An objective for one route
isn't there yet (`## Next`). `api.rs::a_5xx_rate_past_the_alert_is_an_event_once`.

A log alert (`alerts.log_match`, `alerts.log_count`: Alerts' "Its log says") is
`alert.log` when that many lines of its output, stdout and stderr, match it (default 10) in the
five minutes. It's the search of the dashboard's Logs (Cloud Logging's and Datadog's alerts take the
explorer's query): words in any case, `"a phrase"`, `-word` absent, `OR` between alternatives,
so `timeout OR refused` fires on either (a pattern of several words matches lines with all of
them: quote it for the phrase). Logs' "…" has "Tell us when it says" for what's searched, which makes it the
service's log alert, its count and the other alerts kept. It's judged each minute from the lines still in memory
(nothing stored is read, so a quiet minute costs a scan of at most 5,000 lines). roll's own and
the build's lines don't count (the
alert's own names the pattern), and the event holds the pattern and the count, never a line,
since a line may hold anything the app printed. It's on for new notification targets.

An alert that was firing and isn't (its five minutes under the threshold again) is an
`alert.resolved` event naming it (`data.alert`), said once, and sent to the targets that get that
alert (there's nothing else to ask for). The firing is remembered on the owner, so an alert that
clears after the owner restarts or hands the service over isn't said to (its next firing is).
A target's events and filters change in place (`PATCH …/notifications/{nid}`, `roll apps
notifications --edit ID --events …`, the dashboard's Events), keeping its URL and secret.


### Silencing alerts

An environment's alerts can be quiet for a while (Cloud Monitoring's snoozes, Better Stack's
maintenance windows): `POST …/environments/{env}/silences {until, reason, alerts?}` (Alerts'
"Keep it quiet", `roll apps silence --for 2h --reason "db migration"`, MCP's
`apps_silence_alerts`), at most 30 days ahead and 20 open at once. Until then those alerts (every
kind, or the ones named: checks, heartbeats, crash loops, the metric, log, route, objective and
anomaly alerts, failed runs and deploys) reach no notification target, on-call included; the
events are still kept and listed, and an `alert.resolved` always goes out, so an incident opened
before still closes. A status page's scheduled maintenance makes one for each environment its page
shows, for its window, of their uptime checks and heartbeats only (what the page is about: a
maintenance anyone who may post incidents schedules never quiets production's other alerts),
audited, and ended with the maintenance (resolved early, too). Only events after a silence began
are held back, and one still open when it ends (by time or `DELETE`, nothing closing its key
since: a check back up, a metric alert resolved) is sent then, as Cloud Monitoring and Better
Stack notify on what's still open when a snooze ends. Making one is `audit.silence`; `DELETE …/silences/{sid}` ends it early.

A repeating one (Better Stack's recurring maintenance windows, Cloud Monitoring's recurring
snoozes) quiets only inside its weekly `every: {windows: [{from: "sat 02:00", to: "sat 04:00"}],
timezone?}` (the pause schedule's windows; 1–14, the time zone's daylight saving followed) for a
year, or until its `until` within one: a nightly backup's load alerts, a weekly maintenance's
checks (the same place's choice of every week, `roll apps silence --every "sat 02:00-sat 04:00"
--timezone Europe/Berlin --reason backups`). An alert held back in a window is sent as it closes,
as a snooze's end does. A held alert keeps its event until it goes out, past the week events are
kept, and one environment's held alerts never wait behind another's (one still quiet is looked at
again within 30 s, at once when a silence is ended early). `api.rs::on_call_targets_open_and_close_incidents`,
`silences::tests::a_repeating_silence_quiets_only_in_its_windows`.

### Acknowledging and escalating

Without PagerDuty (Better Stack's escalation policies): an alert is **open** from its opening
event (a check down, a heartbeat missed, a failed deploy, a metric, log, route, objective or
anomaly alert) until an event closes its key (the on-call key, `roll:<service>/<environment>/…`:
its `alert.resolved`, or a deploy that goes live for a failed one). The notifier keeps them as it
reads the event log, in the cursor's own transaction, so each is opened and closed once on any
node; a repeat while it's open is the same alert, and previews' aren't listed. `GET
/v1/apps/projects/{project}/alerts` (Project settings → Notifications' "Open alerts", `roll apps
alerts`, MCP's `apps_list_alerts`) lists the open ones, newest first (at most 100), each with an id
stable for the incident (its key and opening event, hashed), what it's about (the message's
title), when it opened, and who acknowledged it. `POST …/alerts/{id}/ack` (`roll apps alerts --ack
alr_…`, `apps_ack_alert`; write on the project) acknowledges one: idempotent (who did first
stays), a 409 once it's closed, a 404 for another project's, audited (`audit.alert.acked`), and an
`alert.acked` event a target can ask for (never an on-call page). An acknowledged alert stays open
until it clears. `GET …/alerts/{id}` (`apps_get_alert`) reads one by id, open or closed, however
far past the newest 100 it is: the ack page reads it so.

**History** (Better Stack's incident history, Railway's and Render's past alerts): the same
route with `state=closed` lists the ones that closed, and `state=all` both, newest first by the
event that opened them, a page of at most 100 at a time (`before=<seq>`: older than that alert,
the last one of the page before). Notifications' "History" shows them under the open ones, each
with when it opened and closed, how long it lasted and who acknowledged it, with "Earlier" for
the next page; `roll apps alerts --closed` (or `--all`, `--before SEQ`, `--limit N`) prints them,
and `apps_list_alerts` takes `state`. A closed alert is kept 30 days (Railway, Render and Better
Stack keep 30 to 90), and a project keeps its newest 10,000 closed ones at most, so one that
flaps every few minutes can't grow the table without end. Its row holds what it was about, so it
outlives its opening event (events are kept a week). The hourly prune that drops old events
(`Store::prune_events`) is the one place both are decided.

A target's `escalate: {after_min, to}` (5–1440 minutes, another of the project's targets; never
itself, nor a loop back through theirs: `roll apps notifications --edit ntf_… --escalate-after 15
--escalate-to ntf_…`, the target's "Escalate" in Notifications) sends an alert it was sent that's
still open and unacknowledged `after_min` later to `to`, once, as "Escalated: …" (a webhook's body
says `"escalated": true`), and `to` hears it close too. A `to` that also got the alert first-hand
still gets the escalated copy: a target's deliveries are one per event, and one more escalated.
One hop: what's escalated doesn't escalate
again. The clock starts when the alert is queued to the target (a silence's held alert: when it's
let go), and the notifier's pass claims each escalation in one write with its delivery, so a
restart or another node never sends it twice. Nothing escalates while its environment is silenced
for its kind; it's looked at again each minute, and goes once the silence is over if it's still
open. Deleting a target clears escalations to it.

Slack, Discord, Teams, Google Chat and email messages of an open alert carry an "Acknowledge"
link to the dashboard (`https://<dashboard>/dashboard/apps/alerts?project=…&alert=…`), and a
webhook's body its `alert` and `ack_url`: the page asks the person to sign in and acknowledges as
them, so a link holds no token and a forwarded one acknowledges nothing by itself. An open alert
is kept however long it's open (its ack link keeps working), unless its environment or service is
deleted; a closed one is dropped after 30 days
(`api.rs::on_call_targets_open_and_close_incidents`).

## Commit statuses and waiting for CI

A repo deployment reports on its commit as a roll code status (`roll/apps/<service>/<env>`,
mirrored to GitHub with the rest), pending while it's on its way and then success or failure,
linking to the environment, as Railway's and Vercel's GitHub deployments do. An environment with
`report: false` (Settings' "Show each deploy on its commit") posts none of it, nor a GitHub
Deployment, on any host: roll previews sets it on every `pv-` environment it makes, so a pull
request hears one voice (its `roll/preview` status and comment), as Vercel's does. An environment with
`wait_for_ci` (on by default for production, off for the others; Settings' "Wait for its checks",
`roll apps env --wait-for-ci true`) deploys a push only
once its commit's checks pass (Railway's "Wait for CI", Render's "after CI checks pass"). On a
roll code repository those are roll CI's own checks on the landed head, its post-merge run
(`Code::landed_ci`: pending until the run decides each check the default branch's `roll.toml`
declares, a check roll itself couldn't run pending while it's tried again), and the commit
statuses outside CI posts other than roll's deploy statuses (roll apps' own `roll/apps/…`, and
roll previews' `roll/preview`, which is about a preview environment, not the code). A failure in
either fails it. Post-merge runs check the branch's head and coalesce, so a queue batch's member
under its tip, or a landing that came while a run was going and was replaced in its queue (or whose
checks roll couldn't run, and whose retry a newer landing replaced), has no verdict of its own: it's
decided by the heads checked after it that contain it (those among the newest 200 post-merge
records, each judged by all of its own records, never the part of them inside that window).
Once one of them passes, that head's commit deploys, never the landing's own tree, which ran no
checks (nothing the service watches changed in between, or the wait would have moved to that
push), once its own outside statuses pass too; while they fail it's held, and the log says why if
the hour ends on it (`service.rs::a_landed_heads_post_merge_verdict_is_what_a_deploy_waits_on`).
Post-merge runs check only the default branch's landings, so on an environment that follows
another branch (Railway's environment per branch) roll CI has nothing to say: the outside CI's
commit statuses alone decide its landings, as above, and with none it deploys at once. Its log says
so with each push it waits on ("roll CI checks only main's landings: outside statuses decide
here"; `api.rs::deploys_report_on_their_commit_and_can_wait_for_ci`). To have a branch's own
checks hold it, post them from that CI as commit statuses. With no runner on the server, no
declared checks and no statuses, it deploys at once. One that's pending waits (a
newer push takes its place, as it would supersede the deploy; `Environment.waiting_for_ci` names
it), is settled by the landing follower every couple of seconds, and is dropped after an hour. A
failed one isn't deployed, which the environment's log says. One whose checks passed and that can't
be deployed (the project past its spending limit) is tried again for an hour; then it's a failed
deploy that says why, and no longer waits.

A Git URL service on roll's GitHub App (`PUT …/github`) waits the same way (Railway's "Wait for
CI" on GitHub): its pushes, from the App, its hook or the watch, go into the wait, whose checks
are GitHub's check runs and commit statuses for the commit, read through the installation
(`Code::github_ci`), roll's own (its App's check runs, `roll/…` statuses) left out. GitHub's
checks may not exist yet when the push arrives, so none at all is waited on for a minute before
it counts as none. `api.rs::a_git_url_service_connects_to_rolls_github_app` pushes through the
App with `wait_for_ci`: waiting while checks run, deployed once they pass, dropped when one fails.

GitLab and Bitbucket work the same way with the service's Git login (`ci_hosts.rs`; GitLab is
gitlab.com or a host named `gitlab.…`): its token reads the commit's statuses (GitLab's
pipeline jobs, each one's newest run; Bitbucket's builds), roll's own left out, and roll's deploy
status (`roll/apps/<service>/<env>`, running, then success or failed) is posted there, all
through the client for tenant-chosen URLs (public addresses, no redirects, bounded reads). The
token needs the API (a GitLab personal or project access token with `api`, a Bitbucket app
password with repository and pipeline access), not only Git. `ci_hosts.rs`' tests read and post
against fake GitLab and Bitbucket APIs, each with its token as that host takes it.
roll previews reports a preview of such a service there too, through `Apps::commit_status`
(`roll/preview`, never apps' own contexts) and `Apps::pull_request_note` (one note on the merge
request or pull request, edited in place, made again when it was deleted there; nothing when the
service's source is another repository now), on the service's owner only (previews' fleet hop
brings it there). `ci_hosts::tests::statuses_are_read_and_posted_as_each_host_takes_them`.

## Audit trail

Every change someone makes to a service is an event in the event log, `audit.<what>` with the
actor (as `Deployment.actor`: what rolld's gate saw): settings, variables (the names set and
removed), a reveal of the values, an environment's settings or deletion, domains (added, removed,
redirected), links and the registry login. A settings change says each key it set with its value
before and after (`data.changes`: `run.min_instances` 1 → 2, as the service's or environment's GET
shows them), so a reviewer sees what moved, not only that something did. Never a secret's value:
variables by name, and an environment's access (its token, password), runtime config, data,
checks, heartbeats, headers and snippets by key only, as is any value over 1 KiB.
`GET /v1/apps/services/{id}/activity` reads it, newest first: `roll apps events --changes` shows who
changed what, and "Everything" in
the dashboard's Deployments and `roll apps events`
(`?all=1`) the whole timeline, roll's own events too, paging back with `--before`. Audit events
are kept 90 days (the rest of the log 7).

An entry commits in the same transaction as the change it records (`Apps::audited`,
`Apps::audit_change`: the change's first store write takes its entries), so a change that commits
always has its entry and one that fails has none. An entry that names what the change made (a
hook's or a view's deployment) commits with the write that makes it, so an ignored hook has none.
A change of many writes whose entry says what it did only once it's done (an environment's
settings before → after) keeps the entry in `audit_pending` with its first write and moves it to
the log whole when it's done (`Apps::audit_deferred`); one a crash left there is published within
an hour as it was kept, at the time it was kept and marked `unfinished`.
Only what happens outside the database (a container's action, a read of values or files, another
product's call) is recorded after it's done.

A project has an audit log too (Vercel's, Netlify's, Render's and Northflank's team audit logs;
Heroku's audit trail): `GET /v1/apps/projects/{project}/activity`, Project settings → Services →
Audit log, and `roll apps events --project <p>` (no `--service`). It holds the project's own
changes, log drains (added, changed, removed: the host, format and sources, never the URL's path
or a header's value), spend limits (before → after), notification targets (the kind and host,
never a URL or key), chat bindings and the signing rule, and every service's entries in the
project it was in when each was made, so a service moved or deleted for good keeps its history
where it happened. Narrow it by `service`, `actor` or `action` (`drain` also takes
`drain.added`; `--actor`, `--action` in the CLI) and page back with `before`, 50 at a time. Each
event carries its project and actor in their own columns, so a page is one indexed read whatever
the filter. The project's own entries go to its webhooks and to drains that take `audit` and
aren't narrowed to services or environments.

## Incidents

A crash loop is said on the service's Overview, its last lines a click away, with **Roll back** to the
deployment that was live before while nothing answers (its image again, no build);
`roll apps rollback` with no id
does the same, as `heroku rollback`. The server picks the target (`POST …/rollback`): it follows
the `rollback_of` chain, so after B → A the next goes before A, never forward to B. A failed or
timed-out cron run is a `cron.failed` event,
notified by default; a failed one-off job is `job.failed`, off by default (someone ran it and saw
it). Both carry the exit code.

## Functions in a static site

A static site's functions (Netlify Functions in `netlify/functions/`, Vercel's `api/`) run as a
service of their own beside it, so the site stays files that answer with nothing running. The
site's plan names them (its `functions`), and "Run its functions" on the deployment (or `roll
apps functions`) makes a web service of the same source, named `<site>-fn`, built by the
`functions` builder and kept as the site's by id (`functions_for` on `POST /v1/apps/services`;
its edge functions go only to it, never to another service that took the name; review 33,
finding 3; one deleted, rebuilt or moved is replaced when it's run again, and deleting it forgets
it: review 34, finding 2), and routes `/.netlify/functions/*` and `/api/*` in the site's environment to
it (the environment's routes). That builder writes a Node 22 image with a small server
(`apps_build::functions`) that imports each function once and calls it as its platform does:
- Netlify's `export default (request, context)`: a Web `Request` to a `Response`.
- Netlify's `exports.handler(event, context)`: Lambda's event, an answer of `{statusCode,
  headers, body, isBase64Encoded}`.
- Vercel's `export default (request)`: Web.
- Vercel's `(req, res)`: Node's, with `req.query`, `req.body` (JSON parsed), `res.status()`,
  `res.json()` and `res.send()`.

A function is `<name>.mjs|.js|.cjs|.ts|.mts`, or a directory with an `index` of one. TypeScript
runs as Node strips its types. Its `package.json` dependencies are installed. A request is at most
6 MiB, an unknown function is a 404, and one that throws is a 500 with its error in the log.
Edge functions run in the same service, on Deno ("Edge functions", below).
`docker.rs::a_static_sites_functions_build_and_answer` builds one of each style and calls them.

## Edge functions

A static site's edge functions (Netlify Edge Functions, Vercel's Middleware) run before its files
on the paths they name, to answer themselves, change the request, or change the file's answer. A
web service's run the same way before the service (Vercel's Routing Middleware, Netlify's edge
functions on a server's routes): auth, geo or A/B rewrites without waking it, as `context.next()`
is the only thing that does. A Next.js app's own `middleware.ts` is Next's, so roll leaves it
alone; its Netlify edge functions still run. A tree with its own Dockerfile has none:
- Netlify's `netlify/edge-functions/<name>.{ts,js,mjs,mts,tsx,jsx}` (or `<name>/index.*`), on
  their `export const config = { path, excludedPath }` or netlify.toml's `[[edge_functions]]
  function path`, as `export default (request, context)`: `context.next()` (the site's own
  answer, to return or change), `rewrite(path)`, `geo.country.code` (the edge's country), `ip`,
  `cookies`, `json()`, `requestId`, and `Netlify.env`. Nothing returned is the site's answer.
- Vercel's `middleware.{ts,js}` at the root, on every path or its `config.matcher`: a `Response`
  answers, `next()` (`x-middleware-next`, with `x-middleware-request-*` headers set on the
  request) and `rewrite()` (`x-middleware-rewrite`) as `@vercel/edge` makes them.

Paths are patterns: `*` is any rest (`/shop/*`), `:name` one segment, `:name*` any rest, and a
segment may glob (`*.png`). The first function whose patterns take a path (and whose excluded ones
don't) runs; at most 20 functions, 20 paths each. The site's plan lists them (`edge`), and Run its
functions makes the same `<site>-fn` service the site's functions run in; its image adds Deno
(pinned by digest, its binary only) and a server of edge functions on 127.0.0.1, which the Node
server hands `/.roll/edge/<name>` to. The build fetches their imports (`deno cache`: URLs,
`npm:`, Netlify's types), so they start without the network. They run with network, the
environment and reads of their own files (`--allow-net --allow-env --allow-read=/dashboard,/roll`).

A request on an edge function's path goes to the functions service's environment of the same name
as `/.roll/edge/<name>`, past its access gate (the site's let the visitor in), with the visitor's
path in `x-edge-path` and in `x-edge-next` where `context.next()` asks for the site's answer: the
path `/_roll/edge/{service}/{env}/{deployment}/{until}/{sig}` on the apps listener, which the
functions service reaches at its `ROLL_EDGE_BASE` (set at its start, as instances reach the
listener for traces; never an address a request gave it), signed for that deployment for a minute (an HMAC under a key every node shares),
which answers the same deployment's files (a web service's instance, woken if asleep) and never
runs an edge function again. Anything
unsigned or expired there is a 404. Without the functions service running, the files answer as
they would, and the environment's log says once which function isn't run.
`api.rs::an_edge_function_runs_before_a_site_or_a_service`, `apps_build::edge::tests`.


## Functions from the dashboard

A function (Railway Functions, Cloud Run's inline editor, Netlify's and Vercel's functions without
a repo) is a web service made from one file in the dashboard: "Function" in what a project's canvas adds
makes the service with a handler in its `index.ts`. Its
**Code** (`/dashboard/open/service/$id?place=code`) is an editor of its files (`index.ts`
or `index.js` at the root, a `package.json` if it has dependencies, and a few beside them:
`./lib/util.ts` imports work) that marks mistakes as they're typed; ⌘S or "Save and deploy" uploads
them, and the deploy's build log is in Logs. `roll apps function hello.ts [--name hello] [-p project]` does the
same from a terminal: the file becomes its `index` (`hello.ts` → `index.ts`, with the `package.json`
and `package-lock.json` beside it), deployed to the function of that name, made if it's new.

- **What it is.** An upload service (`source: {kind: "upload", function: true}`) built by the
  `functions` builder ("Functions in a static site"): a tree with an `index.*` at its root and no
  `netlify/functions/` or `api/` runs it on every path (`ROLL_FUNCTION`), as Vercel's
  `export default (request)` (a Web `Request` to a `Response`), Node's `(req, res)` with
  `res.status()`, `res.json()` and `res.send()`, or a Worker's `export default { fetch(request) }`.
  TypeScript runs as Node strips its types. Everything else is any web service's: it sleeps when
  idle, its variables are `process.env`, and it has domains, logs, metrics and rollbacks.
- **Saving is a deploy.** The editor bundles the files in the browser as `roll up` would
  (`lib/bundle.ts`) and uploads them to `…/deploys`: no second build path. The build reuses its
  layer cache, so an edit is live in seconds (`docker.rs::a_function_from_one_file_builds_answers_and_an_edit_goes_live`
  prints it).
- **Bounds.** A function is at most 20 files of 256 KiB each, UTF-8 text, no links, nothing named
  as a secret's (`.env*`, keys, `.npmrc`): every upload to it is checked before it's stored, the
  dashboard's, the CLI's or `roll up`'s, and refused with a 400 saying why. Keys go in its
  variables.
- **Reading it back.** `GET …/environments/{env}/function` (MCP's `apps_function_code`) answers
  the files of the environment's newest upload (one still building, else the newest that built),
  which the editor opens. It's `reveal`, as a deployment's source (`…/deploys/{dep}/source`) is:
  the bounds refuse files named as a secret's, not a key pasted into `index.ts`, and a service
  turned into a function reads its older folder uploads there, so a `read` grant (a dashboard's,
  an agent's for logs) sees neither (review 25, finding 2). Its editors deploy, so they have it.
  `api.rs::a_function_from_one_file_answers_and_an_edit_deploys_it_again`. A service turned into
  a function, whose newest upload is an older folder's, opens on the starter: an upload over a
  function's size (20 files of 256 KiB and their headers) isn't read, and one that isn't a
  function's answers no files.
- **Beside the editor.** "Try it" sends a method, a path, headers and a body to the
  environment and shows the answer's status, headers and body (the first 256 KiB): `POST
  …/environments/{env}/fetch` (MCP's `apps_send_request`), sent as `GET …/fetch` reads a page,
  through its own proxy in process, past its gates. It takes a path, never a host, so it reaches
  the environment and nothing else; roll's headers (`x-roll-*`), `Host` and the connection's are
  refused. Every request sent is audited as `audit.fetch.sent` (its method, its path without the
  query string, and the status it got; never its headers or body), so a write past the gates
  shows in the activity feed (review 26, finding 6). It stays `reveal`, writes too: `reveal`
  already reads the environment's variables, the database passwords and API keys among them,
  which reach more than any one request to the app can.
- **On a schedule.** New → Function → On a schedule makes it a cron service (`run.type: "cron"`,
  `run.schedule`): each run calls its handler once (`GET /`, `User-Agent: roll-cron/1.0`; the
  functions server's `ROLL_FUNCTION_ONCE`, which roll sets for a function's runs) and ends with
  its answer, a 4xx or 5xx (or a throw) failing it, retried and alerted on as any cron run is.
  `api.rs::a_function_on_a_schedule_is_a_cron_and_takes_no_image`.
- **Imports without a package.json.** When it imports packages bare (`import { z } from "zod"`)
  and has no package.json, the editor's bundle writes one, each at `latest`, marked
  `"roll": {"written": "imports"}`; while the mark is there it follows the imports (a version
  pinned in it stays), and the build log says so (`plan: package.json: written by the editor …`).
  Node's own modules, relative paths, URLs and type-only imports aren't packages.
- **No image.** A function deploys its files: an uploaded image and a deploy that names one
  (`{image}`) are both refused with a 400.

## Base image updates

A built service learns when what it builds on gets fixes (Railway's automatic security patches,
Heroku's stack updates). Each build keeps the digests of its Dockerfile's base images (its
`FROM`s, not its own stages, `scratch` or a pinned one; `apps_build::base_images`) in the plan's
`bases`: the digest BuildKit resolved the tag to and built on, read from its own record of the
build (the provenance's materials in `buildx --metadata-file`, which no build step can write;
never a pinned `FROM tag@sha256:…`'s material, whose purl keeps the tag, and the registry's
answer instead when two materials of one tag disagree),
or, where the builder can't say (CodeBuild, an image reused without a build), as the registry
says it right after (a manifest `HEAD`). Both are the tag's digest in its registry (an index's,
for a multi-platform image), so the hourly comparison reads them alike. Each hour the owner asks the
registries again for every built environment's live deployment (a manifest `HEAD` per image a
pass, no pull): a base that moved is `base_updated` on the environment (the Overview says its base
image has an update, with "Build
on it") and a `deploy.base_updated` event once per new digest (off by
default in notifications). With `run.rebuild_on_base` (Settings' "Build again when its base is updated",
`roll apps set --rebuild-on-base true`) the same revision is built again without the cache, a
deploy like any other (health-checked, a gradual rollout if it has one). An upload has no
revision to build again, so it only says so. A plan also names a runtime past its end of life,
or within 90 days of it. `api.rs::a_moved_base_image_is_said_and_built_again`.

## Secret values in logs

A secret value never reaches a log (GitHub Actions' masking, Netlify's secret scanning): every
line written to an environment's log, a build's and a job's, and its access log, spans and
metrics (the app's output, a build step's, OTLP records, a request's path, roll's own lines) has the environment's sealed variables, every value roll
secrets gives it (a secret is one whatever its name or tag, but for the linked fields it says
are plain: a host, a port, a user, a database), its links' credentials (by name: `PASSWORD`, `SECRET`, `TOKEN`, `API_KEY` …)
and the password in any URL variable taken out as `***` before it's kept, followed, stored or
drained (`logs::Redact`, one Aho–Corasick pass a line, set as each deployment is made and kept for
the eight before it). A value under six characters is left, and so is each line of a multi-line
value under that; a value split across lines by the app isn't found. Unsealed variables are
shown in Variables anyway and aren't hidden. A static site's published files are checked for
them too (Netlify's secrets scan): a file that holds a secret's value (sealed, a roll secrets
value that isn't plain, a link's credential, eight characters or more) fails the deploy, naming
the file and the variable, never the value, since a container would serve the same file; a site
exported before (the same image) is checked again against today's secrets
(`api.rs::a_single_page_apps_deep_links_answer_its_index`). `logs.rs::secret_values_are_taken_out_of_a_logs_lines`
and `api.rs::variables_are_sealed_masked_and_revealed_only_on_their_route`.

## Variables a repo expects

A repo's `.env.example` (or `.env.sample`, `.env.template`, `.env.dist`, `example.env`, the first
there) names what it needs (Railway's suggested variables, Heroku's `app.json` and Render's
`sync: false`): the plan lists the names (`plan.variables`, at most 100; never a value from the
file), New service shows those not set yet ("Its example file expects STRIPE_KEY, …", a database
it links counting for `DATABASE_URL`/`REDIS_URL`) with "Add them" putting `NAME=` lines in its
variables, and a deploy's log names those the environment still doesn't set before it builds
(`the repo expects variables this environment doesn't set: …`), rather than a crash after.
`apps_build::expects::tests`.

## Variables as files

A variable can be kept as a file in its instances instead of in their environment (Render's
Secret Files, Fly's `[[files]]`, Cloud Run's secret volumes): `files: {NAME: "/etc/secrets/key.json"}`
on `PATCH …/variables` (an opened variable's choice of "A file", `roll apps vars --as-file
NAME=/etc/secrets/key.json`). From the next deploy the Docker runtime writes it there (0444, so the
app reads it whatever user it runs as; its folders made) before the instance first starts, and it
isn't in the environment. It's how a credentials JSON, a client certificate or an `.npmrc` gets
in, and a value may hold newlines, which the environment's own file can't. A sealed variable stays
sealed as a file. Fargate refuses them for now. Builds get them as files too: each install and
build step of a generated Dockerfile mounts one at its path as a BuildKit secret
(`--mount=type=secret,id=NPMRC,target=/root/.npmrc`), so a private registry's `.npmrc` or a
`pip.conf` works and is never in a layer, the image's history or the cache's keys (a path with a
character a mount can't name, a comma say, is in the step's environment instead). A tree's own
Dockerfile mounts it itself: every variable is a BuildKit secret by its name
(`RUN --mount=type=secret,id=NPMRC,target=/root/.npmrc npm ci`). `api.rs::variables_are_sealed_masked_and_revealed_only_on_their_route` (a path checked,
out of the environment) and
`docker.rs::generated_node_python_and_go_images_build_and_answer` (the app serves the file it reads).

## Holding deploys

`held: true` on an environment (Settings' "A push": "Waits for a yes", `roll apps env --hold`)
is a person's hold, as Netlify's locked deploys and Vercel's production builds that aren't
assigned to the domain are: pushes, CI waits, deploy hooks, the Git watch and tag moves still
build, but to `ready` (`no_traffic`: built and health-checked beside what's live, on their own
URL), and a person puts one live from Deployments ("Put live", a rollback to it, which keeps the
hold). A service that can't run beside the live one (a worker, a volume) isn't deployed while
held, the log saying why (a hook's answer is a 409). Deploying by hand works as ever. `held:
false` (or the Overview's "Let pushes deploy") ends it, as it ends a rollback's hold; a rollback never replaces a
person's hold with its own. `api.rs::a_rollback_holds_the_next_push_until_deploys_resume` holds
production, pushes (ready, not live), puts it live (still held) and resumes.

`roll up --no-traffic` (Vercel's preview deploy, Netlify's draft) uploads a tree the same way, to
`ready` on its own URL (`X-Roll-No-Traffic: 1`), and prints that URL and the `roll apps rollback`
that puts it live; `roll deploy --no-traffic` ends the same way.

## Status badges

An environment's `badge: true` (Netlify's deploy status badges; Settings'
"Badge", with a copy button for its Markdown) answers `GET /_roll/badge/<service>/<env>.svg` on the
apps listener to anyone (`badge_url` is on the environment's own public name): a flat SVG naming the service and environment and what its deploys stand
at (`live`, `deploying`, `waiting` for a person or approvals, `failed`, `paused`, `not
deployed`), cached a minute. Off (the default), it's a 404 as any path that isn't one, so a
private service says nothing. `api.rs::a_status_badge_says_what_deploys_stand_at`.

## Deploy approvals

An environment's `approvals: 1–3` (GitHub Environments' required reviewers, Cloud Deploy's
approvals; Settings' "Who says yes"; setting it, or taking it off, is an admin's
call in the permissions catalogue, as a freeze is) puts a second person between a build and
production: deploys, redeploys and promotions by a person, and pushes, hooks, tag moves and the
Git watch, build to `ready` and wait, and nothing of a waiting build runs before it's approved
(GitHub withholds an environment's secrets until then): no instance starts with the
environment's values, and its own URL answers 409 (a service that can't wait beside the live one
is a 409 or skipped, saying why). One goes live when that many people other than whoever started
it approve it (`POST …/deploys/{dep}/approve`, Deployments' "Approve", `roll apps approve DEP`):
the approval that makes the count (recorded and counted in one write) puts it live as a "Put live"
does, which a freeze still stops (the answer's `waiting` says why); a later one, or one of a build
older than what went live since (a 409), puts nothing back. An approval is a person's, signed in
or the operator; a token's (an agent's, a CI's) is a 403, and so is the author's own, the author
being the person behind the deploy however it was made (their session, their own token, the
operator; a push's is its committer's claimed name, so anyone may approve a push).
Putting a `ready` build live without its approvals is a 409, unless an admin sends
`X-Roll-Override: 1` (audited `approvals.bypassed`, as a freeze's override is); rolling back to
what was live before needs none. A `ready` build goes live (approved, or put live by a person)
only while it's still what's next: once a newer deployment went live after it, or while it's
live or on its way there already, putting it live is a 409, so a page or a card left open puts
no older build back (the same override does, audited `deploy.older_put_live`). Approvals are audited (`deploy.approved`) and shown on the
deployment (`approved_by`). A preview asks for none.
`api.rs::a_deploy_waits_for_another_persons_approval`.

## Paused by the clock

An environment's `pause_schedule: {windows, timezone?}` (Railway's app sleeping, a scheduled
scale to zero; for staging at night and over weekends) pauses it as one of its weekly windows
starts (`{from: "fri 19:00", to: "mon 07:00"}`, as a freeze's, in its time zone) and resumes it
as the window ends: paused exactly as `PUT {paused: true}` pauses ("Pausing": nothing runs,
wakes, deploys or is scheduled; roll's 503 "Paused" page meanwhile). Only what the schedule
paused is resumed by it: a person's pause or resume inside a window holds until that window
ends (`sched-paused` in the store's state, so another node's pass sees the same), and the next
window pauses again. Checked each cron pass (every ten seconds) on the owner.
`api.rs::a_pause_schedule_pauses_and_resumes_an_environment`.

## Deploy freezes

An environment's `freeze: {until?, windows?, timezone?, reason?}` (GitLab's deploy freeze
periods, a change window; Settings' "Stop all deploys", which the Overview says while it's on)
stops what goes live without stopping work: while it's on, pushes, tag
moves, deploy hooks and the Git watch build to `ready` beside the live deployment, exactly as a
person's hold ("Holding deploys") does (a service that can't wait beside the live one isn't
deployed, the log saying why), and a person's deploy, redeploy or promotion is a 409 that says
the reason, unless it carries the header `X-Roll-Override: 1`, which goes through and is written
in the audit log (`audit.freeze.overridden`, with who). The override is `admin` in the permissions
catalogue (MCP's review: a freeze is the team saying nothing goes live now, and a token that may
only deploy can't go past it), so it's a header the gate reads, never a body field (a body's
`override` is a 400). Setting or lifting a freeze is `admin` too (an environment PUT with
`freeze` in it), or a deploy token could lift the freeze and then deploy. The CLI says it as
`--override`. Rolling back to what was live is
never frozen: it's the way out of a bad deploy. Putting live a build that never was (one held at
`ready`, freeze or not) is a deploy, so it needs the override too. A base image's rebuild
(`rebuild_on_base`) builds to `ready` as a push does. The secrets watch's redeploy waits for the
freeze to end: the change counts as unseen until then, so the first pass after it redeploys. It's on until
lifted (`freeze: null`) when it names no `until` and no `windows`; before `until` (unix ms); or in
any of its weekly `windows` (`{from: "fri 17:00", to: "mon 09:00"}`, wrapping past Sunday, at
most 14) in its `timezone` (IANA, UTC by default). `frozen` says whether it's on now. From the
CLI: `roll apps env --freeze "the launch"`, `--unfreeze`, `roll apps redeploy --override`,
`roll apps rollback <id> --override`, and `roll deploy`/`roll up --override`; any setting the
environment takes goes as JSON with `roll apps env --set FIELD=JSON` (a window's freeze,
`mirror`, `pause_schedule`, `heartbeats`, `checks`).
`api.rs::a_deploy_freeze_holds_deploys_but_never_a_rollback`, `freeze::tests`.

## Gradual rollouts

A deploy starts the new instances beside the old ones and switches once they're healthy, so
nothing waits. A worker that must run alone (a chat bot, a scheduler, a consumer that keeps a
single connection) sets `run.rollout.overlap: false` (Fly's `immediate` strategy, Heroku's
workers; Settings' "A new version": "Starts when the old one has stopped",
`roll apps set --overlap false`, roll.toml): the old
instances stop first, draining for `drain_s` (as a volume's single writer does), and the
environment stays locked until the new ones are healthy, so two never run at once. A web
service's requests wait for the new instance meanwhile, and there are no gradual steps without
overlap (400). `api.rs::a_worker_without_overlap_never_runs_twice`.

**A push nothing tested.** With no `steps` set, a push to production from a roll code repo that
declares no checks and has no commit statuses goes to 10% of requests for 30 seconds first
(less with a shorter `step_s`), and is undone if it errors, by the rules below. Checks in `roll.toml`
end it, and `run.rollout.untested: false` (`roll apps set --rollout-untested false`) turns it off. A
rollback, a redeploy, a preview, and a service that can't run two deployments at once are never
tried this way. `api.rs::a_push_nothing_tested_is_tried_on_a_few_requests_first`.

`run.rollout` (Vercel's rolling releases, Cloud Run's traffic splits): `steps` are increasing
percents (`[10, 50]`, at most five), each lasting `step_s` (default 120). After the new
deployment's instances pass their health check, they join the old ones instead of replacing
them, and the proxy sends each step's share of requests to them by turns (request *n* goes to
the new one when `(n × 37) mod 100 < share`, so each hundred requests sends exactly that many,
spread out). The proxy counts each deployment's answers and 5xx while a canary runs. The
rollout reads them every quarter of a step (5 s at most), and a step fails when the new
deployment answered `error_pct` (default 5) or more of at least 20 requests with a 5xx and more
often than the old one did (a step that saw fewer than 20 by `step_s` goes on until it has, for
at most three times `step_s`: a 1 s step that got too few requests is no pass; past that it
passes unjudged, so a service too quiet to judge still deploys, and its log says so; a step no
request came to at all, to either deployment, ends at `step_s`), or, with `run.slo`, spent the objective's error budget
`rollout.slo_burn` (default 14.4, the fast burn alert's) times as fast as it lasts (Argo
Rollouts' analysis: a 99.9% objective fails a step at 1.44% of 5xx, well before the 5% rule;
`judge_tests`), or, with `rollout.p95_pct`, answered more slowly than the old one by more
than that many percent at the 95th percentile (Flagger's request duration check: each
deployment keeps a histogram of the proxy's answer times, to the answer's headers, in steps of
about 19% from 1 ms, its p95 read between a bucket's ends; each side needs 20 requests; a
mirrored copy is never judged). An outage both share, like a database that's down, isn't the new
code's fault. What no answered request shows counts too: a request routed to the new deployment
whose wake failed is one of its 5xx, and two or more crashes of its instances (a failed health
check, a process that exits) roll it back when the old one crashed less. The wake backoff is per
deployment, so a canary that won't start never holds back the old one's wakes, and each
deployment's instances are health-checked on its own path. A failure rolls it back: every request goes to the old deployment again, the new
one's instances drain, and the deploy fails with the numbers ("rolled back at 10% of requests:
14 of its 40 requests were 5xx…"). After the last step, the store switches the active
deployment (`switch_active`, the same compare-and-swap) and the old instances drain. Canceling
the deploy, or "Stop it" on the Overview, does the same as a failed step. The environment
shows `canary` (deployment and share) while one runs, and each step is in the deployment's
steps (`canary_10`). A visitor stays on one deployment through a step (Vercel's rolling
releases): while a canary runs, the proxy gives a visitor without one a `roll_bucket` cookie
(0–99, a day) and sends buckets under the share to the new deployment; the cookie never reaches
the app. A client that keeps no cookies is routed by turns, as above.

With `rollout.manual` (Vercel's manual rolling releases, Cloud Run's held split), a step that
passes holds its split instead of moving on: the environment's `canary` says `waiting`, the
Overview shows "Next step", "Give it to all" and "Stop it", and `roll apps rollout
advance|all|abort` does the same (`POST …/deploys/{dep}/rollout`, audited as
`rollout.decided`). It's still judged while it waits, so a deployment that starts failing at
10% rolls back by itself whether or not anyone is looking. Advancing past the last step puts it
live. A held rollout is a running deploy: the environment's next deploy queues behind it until
it's decided or canceled. The wait is in the owning node's memory: after a takeover the new owner
rolls the deployment out again from its first step, as it does any rollout, and until then every
request stays on the old deployment.

With `rollout.checks` (Checkly's deployment checks, through Vercel; Settings' "Its browser checks
fail", among the reasons to go back, `roll apps set --rollout-checks true`), the canary starts with
none of the requests and the
environment's browser checks ("Uptime checks") run against its own URL first, each a step
(`check_<name>`); one that fails rolls it back before any visitor reaches it, saying which check and
why, and the old deployment never stops serving. Then its steps go on as above.
`api.rs::a_gradual_rollout_shares_requests_and_rolls_back_a_deployment_that_errors`.

A rollout splits requests, so it needs a web service whose old deployment is running, outside
a preview environment (a reviewer or two is nothing to judge a canary by). The first
deployment, an environment that's asleep, a worker and a cron service switch at once, and a
service with a volume refuses `steps` (one instance writes it). The state lives on the owner.
If the owner changes mid-rollout, the new owner runs the deploy again from the start, like any
other deploy it takes over.

## Answering from Slack or Discord

A project's waiting deploys, held rollouts and crash loops can be answered where the team talks
(Heroku ChatOps, Vercel's Slack app): a notification target of kind `chat` posts its events as
cards through one of roll code's chat installs (docs/code/chatops.md, "Other products' cards"),
with buttons on the ones a person can act on:

| Event | Buttons | What a press calls |
| --- | --- | --- |
| `deploy.ready`, where the environment asks for approvals | Approve | `POST …/deploys/{dep}/approve` |
| `deploy.ready` otherwise (a hold, `no_traffic`) | Put live | `POST …/deploys/{dep}/rollback` |
| `rollout.waiting` | Next step, Put it all live, Roll back | `POST …/deploys/{dep}/rollout` `advance`, `all`, `abort`, with `share`: the step the card is about |
| `crash_loop` | Roll back | `POST …/environments/{env}/rollback` with `from`: the deployment that was crashing |

Every other event the target asks for is a card without buttons. The design, decided 2026-11-28:

- **Which project.** `POST /v1/apps/projects/{project}/chat {install, channel}` makes the target
  (`roll apps notifications --chat chi_… --channel C…`). It's the only way to make one (`kind:
  "chat"` on `POST …/notifications` is a 400), it's `admin` on the project in the permissions
  catalogue, and it's a person's call: a token's is a 403, and the person must administer the
  install too (the operator, or someone whose roll code owner connected it), asked through
  `integrations::ChatOps::install`. A canvas proves nothing here: nothing is read from one. Its
  events, filters, delivery log, Test and Redeliver are a target's own; removing the target ends
  its cards (a press on an old one says so).
- **Who pressed.** roll code's chat ops verify the platform's signature and timestamp, record the
  press in `chat_actions` by the platform's id before acknowledging it, and take it only from the
  install's members. Then the member's chat identity has to be linked to a roll account, by that
  person: an unlinked member's press answers only them with a link that works once, for fifteen
  minutes, and the dashboard's page behind it (signed in) names the workspace and chat user it
  would link before they confirm. Nobody links someone else's identity, so nobody can press as
  someone else: an admin who could name who a chat user is could approve their own deploys.
  A link is a standing credential (that chat user acts as the account until it's unlinked), so
  making one takes what making a token does: a session that proved who it is in the last two
  hours (sudo mode, 403 `reauth_required` otherwise), the account is mailed, an account has one
  chat user an install, and the link is in the audit log with the install and the chat user
  (docs/code/chatops.md, "Other products' cards").
- **As that person, decided now.** A press becomes the route in the table, called through rolld's
  gated API in process with `roll_auth::ActAsPerson(usr_…)`: the gate looks the person up as they
  are now (disabled or gone: refused) and goes on exactly as their session would, without a
  cookie, CSRF or a token. Their company's sign-in policy holds for it (`Sessions::acting_lacks`):
  where it requires a second factor the person must have one, where it requires signing in with a
  passkey a press is refused (it isn't one), and where it limits networks a press, which has no
  address, is refused too. So what a press may do is
  whatever that person may do signed in, today an admin's reach (a member's once apps serves
  members), an approval is theirs (`approved_by` names them, their own deploy's is a 403), and the
  audit entries name them. An admin's press acts as the operator, as their session does: it may
  do whatever an admin may signed in, on any project. A person signing in only through their
  company's SSO is their provider's to check, as their sessions are: no second factor at roll is
  asked of them. Nothing in roll apps checks a scope or a token for it. On a fleet the
  call is forwarded to the service's owner as any is, the person carried in the signed hop
  (`x-roll-code-acting: person:usr_…`) and looked up again there. Every press that reached the
  API is an `audit.chat.pressed` entry on the service (the person, the card, the action, the
  install, the platform and the chat user, and the status it got), beside the route's own entry.
- **Once, for what the card showed.** A card is `open`, `answering` or `done` (`chat_cards.state`).
  A press takes it in one write before it calls (`open` → `answering`), so of two presses at once
  one calls and the other is told so; a refusal gives the card back, an answer makes it `done`
  (an approval that isn't the last gives it back for the next person). And a press does nothing
  once what its card showed is no longer so, wherever the card was left:
  - Put live and the approval that makes the count go through `rollback`'s check for a build at
    `ready` (`still_next`): 409 once a newer deployment went live after it (an approval is
    refused for that before it's recorded), and while it's live or on its way there already. An admin's `X-Roll-Override: 1` still
    puts an older build back from the dashboard or the CLI (audited `deploy.older_put_live`); a
    card never sends it.
  - A crash loop's Roll back names the deployment that was live then (`from`): 409 once another
    is live, or while a rollback is on its way, so two presses walk back once.
  - A rollout's buttons name the step it was held at (`share`): 409 once it's at another.
  A call whose end isn't known (502–504: on a fleet the service's owner may have run it) is never
  made again. The person is told to look in roll, and the card stays taken for five minutes
  (`HOLD_MS`), after which the checks above decide what a press still does. The same holds for a
  press whose node died mid-call. Cards are kept two weeks.
- **What's shown.** A press that worked edits the card (who, and what: "approved, 1 of 2", "put
  live", "rolled back"); an Approve card keeps its button until the count is reached. A refusal
  (a freeze, a deploy that's no longer waiting, someone who may not) is told to the person who
  pressed, alone (Slack: an ephemeral message; Discord: a follow-up through the interaction's
  token), and changes nothing. A press is tried again only when it never reached the API (the
  database or the API not there yet), never after the call was made, so one press acts once.

Code: `apps_control::chat` (cards, presses), `integrations::ChatOps` (the seam rolld wires to
`code_control::chatops::product`), `rolld/src/apps.rs` (`CodeChat`).
`api.rs::a_press_in_chat_approves_a_waiting_deploy_as_the_person`,
`chatops.rs::a_products_card_is_pressed_by_a_linked_member`.

## A project in one file

A root `roll.toml` can declare a whole project (Render's Blueprints), next to whatever else is in
it:

```toml
[apps.web]
root = "apps/web"          # uploaded by roll up; its own roll.toml [app] still applies
links = ["db", "cache", "uploads", "jobs"]  # databases below, and another app (its URLs)
[apps.proxy]
image = "nginx:1.27"
port = 80                  # and [apps.<name>.variables]: both set when the service is made
[apps.jobs]
repo = "acme/shop"         # a roll code repo: deploys on each landing on `branch`
root = "jobs"              # with repo or git: the directory in it that builds
branch = "main"            # (`git = "https://github.com/acme/shop"`: a public Git URL instead)
type = "worker"            # web, worker or cron (with `schedule`), `start` too
[apps.jobs.run]
min_instances = 2          # any run setting, checked as the API checks them
[apps.jobs.environments.staging]   # besides production: a branch, its own size, variables
branch = "develop"
run = { max_instances = 1 }
variables = { LOG_LEVEL = "debug" }        # set when it's made, as they are
[apps.jobs.variables]
NODE_ENV = "production"                    # set as it is
SESSION_SECRET = { generate = "secret" }   # 32 random bytes in hex, made once when it's made
STRIPE_KEY = { ask = "Your Stripe secret key", default = "sk_test_…" }  # asked of whoever makes it
[databases.db]
kind = "postgres"
[databases.cache]
kind = "redis"
[databases.uploads]
kind = "bucket"            # postgres, redis, bucket, stream, nosql or search
```

An app may be `template = "mysql"`, `template = "mongodb"` or `template = "rabbitmq"` in place of
a source (`[apps.db]`, "MySQL", "MongoDB" and "RabbitMQ" below): its image, run settings and
sealed passwords are filled in when it's made, and an app that links it gets `DATABASE_URL` and
`MYSQL_*`, `MONGODB_URL` and `MONGODB_*`, or `AMQP_URL` and `RABBITMQ_*`. A Compose file's `mongo`
container comes in as `template = "mongodb"` and its `rabbitmq` container as `template =
"rabbitmq"`, linked from what depends on it. A variable of the app's that pointed at a linked
container under a name of its own (`MONGO_URL`, `MONGODB_URI`, `DATABASE_URI`, `RABBITMQ_URL`) is
kept as a reference to the link's URL (`MONGO_URL = "${{ MONGODB_URL }}"`, `RABBITMQ_URL =
"${{ AMQP_URL }}"`), and the import's note names it; one of the link's own name (`DATABASE_URL`
for Postgres, `AMQP_URL`) is left out, as the link sets it. `[databases]` declares what a service links by name: Postgres and Redis give their URLs, a
bucket and a stream credentials of their own, a NoSQL database its login. A link may also name
another app of the file, for its private and public URLs (Render's `fromService`); those are
made after every app is, so the order doesn't matter, and a name can't be both an app and a
database. An app whose `[apps.<name>.run] release_after` names another of the file is made after
it ("One release across a project's services"); naming itself or a cycle is refused. An app's build (`[apps.<name>.build]`, Fly's `[build]`: `dockerfile`, `target` a
stage of it, `install`, `build`, `start`, `output` a static build's directory; never an image's) is the service's build settings when
it's made, and export writes them back; a Compose build's `dockerfile` and `target` come in as
it. An app's other environments (`[apps.<name>.environments.<env>]`, never
`production`: that's the app's own settings) are made with it, or brought to the file's branch
and run settings when it's read again; their variables are set only when they're made, and
export writes them back without values. Import, export, the dashboard's "From a file" and `roll up --all` all read them
(`project.rs::a_file_links_buckets_streams_and_other_apps`).

**A "deploy to roll" link** (Heroku's button and `app.json`, Render's `generateValue`,
Railway's templates): `/dashboard/deploy?repo=owner/name` reads that repo's root `roll.toml`
from roll code (`POST /v1/apps/import {repo, revision?}`, its default branch's head), makes a
new project of yours and applies the file with New service's import: its databases, services and
links, a `generate = "secret"` variable made in the browser once, an `ask` one asked on the page
(its default offered; Apply waits for every answer). A repo's README can carry the link. `roll up
--all` does the same from a checkout: it makes the secrets and asks the questions on the
terminal (without one, an asked variable stops it, named). A service already there keeps its
variables. Reading a repo this way needs read on it, as planning from it does. `?git=https://github.com/owner/name`
does the same for any public Git repository with no app and no mirror (Railway's and Render's
buttons for a GitHub repo): rolld resolves its branch, fetches the head shallowly without any
blob over 64 KiB (`git_source::read_root_file`), reads its root `roll.toml`, and an app that
names only a folder becomes a Git URL service at that folder, following that branch
(`a_compose_file_is_read_as_a_project_without_making_anything`). The same holds for a roll code repo's link, whose
folders are now built from the repo instead of waiting for `roll up`. The secrets made
for a new service, and any variable whose name reads as a secret (`*_KEY`, `*TOKEN*`,
`*PASSWORD*`, `*SECRET*`), are sealed from the start (`sealed` in `POST /v1/apps/services`):
whoever deploys a file never sees them again, and nor does anyone who later reads its settings.

**Starter templates** (Railway's, Render's and Vercel's galleries) are project files in the
dashboard (`apps/dashboard/src/lib/templates/*.toml`), each on a public image: n8n and Uptime Kuma
on a volume; Umami, Directus, Metabase and Listmonk on a roll Postgres database; and Mattermost on
both. Listmonk takes no URL, so it reads the link's `PGHOST`, `PGUSER`… parts (its `options`
parameter carries the endpoint). Each of the five on Postgres was started for real against a
product-only rolld's own Postgres through `roll up --all` and answered through the apps listener:
Mattermost's `/api/v4/system/ping`, Listmonk's login page, Umami's heartbeat, and Directus's and
Metabase's health. That run is why Metabase stays up too: its JVM took minutes to start again
after a sleep, and its heap now has three quarters of its memory (`JAVA_OPTS`). Plausible isn't one yet: its
Elixir driver takes no `options` parameter from a URL, which a local endpoint needs. MySQL is in
the gallery too (`mysql.toml`, a template service: "MySQL"), which is what Ghost and WordPress
run on (that section has WordPress's file), and so are MongoDB (`mongodb.toml`: "MongoDB"), which
Payload runs on, and RabbitMQ (`rabbitmq.toml`: "RabbitMQ"). Their variables point
at what roll gives them (`${{ DATABASE_URL }}`, `${{ ROLL_PUBLIC_URL }}`). They're offered on an
empty project's canvas and in New service's "A template or a file", and listed at `/dashboard/deploy`.
`/dashboard/deploy?template=umami` makes a new project from one, and `&project=<id>` applies it to
a project you have. The page shows the file before anything is made, and applies it with the same
import as a repo's (`ImportPane`), so the generated secrets and asked values work the same way.
`a_compose_file_is_read_as_a_project_without_making_anything` reads each template through `/v1/apps/import` and checks its run
settings as creation does, so a template can't drift from what the API takes. Three of them stay
up (`min_instances = 1`): n8n's schedules, Uptime Kuma's checks and Metabase's alerts run only
while it's awake.

**Code starters** (Vercel's Clone, Render's and Railway's starter repos) are for code of your
own rather than someone's image: New service's sources have "Start from a starter". It
offers Next.js, Astro, Hono, FastAPI and Go. Pick one, an owner and a name, and the dashboard
makes a private roll code repo and lands the starter's files as its first commit (`POST …/land`
with no base). The repo is then picked like any other, so the service follows its default branch
and its first deploy is that commit; from then on every landing deploys it. A starter is one JSON
file in the dashboard (`apps/dashboard/src/lib/starters/*.json`), the repo's name filled in where
it says `{{name}}` as package.json and go.mod take it (lowercase, no leading or trailing `.`,
`_` or `-`). Pressed again after a failure, the repo it made (native, private, not importing,
still empty) gets them; any other repo of that name is refused. `every_code_starter_has_a_plan` (apps-build)
checks that each is detected as its framework with a start command and no settings, and
`new-service.test.tsx` covers the flow. Each starter was also built and answered in a real build.

`roll up --all` (the project is `--project` or the directory's name, made if missing) prints the
plan first (`+` made, `=` there, `~` linked, `↑` deployed; `--dry-run` stops there). A database
counts as there only when it's on the project's canvas (another project's `db` is never this
one's), and a service the file names with another kind of source stops it (renaming one is the
fix, never a quiet conversion). Then it makes the missing databases and places them on the project's canvas, makes the missing services with
their links so the first deploy has the variables, links what an existing service lacks,
uploads each `root`, and redeploys an image service whose image changed. Names are matched, so
running it again only does what changed, including the run settings an entry names (`~
settings`, only those that differ; the rest stay as they are). On a push there's nothing more
to sync: a repo service's own `roll.toml` `[app]` (in its root) applies over its settings at
every deploy, and every landing deploys, which is what Render's Blueprint sync does for an
existing service. Making new services and databases needs a project and other products, so
that stays `roll up --all`'s, or the dashboard's: a project whose services follow a repo whose
root `roll.toml` declares an app or a database the project doesn't have (by name, read with the
same import as a "deploy to roll" link, at the default branch's head, at most three repos)
shows "roll.toml: N new" in its header, which opens that import's plan and Apply for the
project. Nothing is made until it's applied. Nothing is ever deleted: a service or database removed
from the file stays until removed by hand. The file is checked before anything is made: one of
`root` or `image`, a root inside the directory, links to declared databases, kinds `postgres`
or `redis`. `roll apps import [file] [--write]` turns another platform's file into these entries
locally, knowing each by its name (a Compose file, render.yaml, fly.toml, railway.json or
railway.toml, Heroku's app.json with the Procfile beside it, or a Procfile alone; `--from` when
the name doesn't say; `--from heroku --app NAME` reads a running Heroku app, `--from render
--service NAME` running Render services and `--from railway --project NAME` a running Railway
project, "From another
platform"; `import-compose` is the same command), with the converters the API's import uses. A Compose file goes in like this
(Railway's Compose import): image and build services become `[apps]` (the container's port,
its environment as variables), Postgres and Redis containers become roll databases linked from
what `depends_on` them, and what isn't carried over (volumes, networks, commands, health checks)
is said. The dashboard does the same from New service's "A template or a file" (Railway's templates, Render's
Blueprints): rolld reads the file (`POST /v1/apps/import`, the parser `roll up --all` uses, in
`apps_build::project`; nothing is made), the dashboard plans it against the project with the
same lines (`+`, `=`, `~`, `↑`, and `!` for a service of another kind of source, which stops it),
and Apply makes the databases (placed on the canvas), then the services with their links,
settings, variables and branch (a repo service is made following it, so its first deploy is
that branch's head), the usual calls a person makes. Its databases are named by their products'
listings, never a cache that may have failed (which would read as none and make a second `db`);
an existing service's other repo or root is said (`·`), not changed; a new image is deployed
before the service is set to it, so a refused deploy is still in the plan when the file is read
again. A Compose file is read on the server, so its aliases are counted as they'd expand before
any value is built: past 100,000 nodes it's refused (a few KB of YAML aliases can be gigabytes). A `root` service is made as an
upload service: the browser can't send a directory, so `roll up --all` uploads it. A Compose
file's roll.toml can be saved from there. The plan is tested in `import.test.ts`, the route in
`a_compose_file_is_read_as_a_project_without_making_anything`. The other way (Fly's `fly config save`):
`POST …/projects/{project}/export` (`roll apps export [-o roll.toml]`, Project settings →
Services → Download roll.toml) writes the project as that file, its services' sources and
branches, the run settings that differ from a new service's, and the postgres and redis
databases they link (named by the caller, who lists those products; roll apps keeps their ids).
A value is never written: variables go by name in the file's header, with what a file doesn't
declare (other links, an upload service's directory). It's parsed back before it's answered, so
what's written is what `roll up --all` and the import read.
`a_project_is_written_as_roll_toml_that_reads_back`. The plan, the checks and the import are unit-tested in roll-cli and apps-build, and the whole run was
checked against a live rolld (apps and Redis on Docker, 2026-11-13): the plan, a Redis database
made and placed, the image service made with its link, port and variables and deployed, and a
second run finding everything there. The calls are the API's routes
as documented.

### From another platform

`POST /v1/apps/import` also reads another platform's file as roll.toml (Render's Heroku
migration, Railway's and Koyeb's imports; `apps-build/src/imports.rs`), and the dashboard's "From
a file" takes it by its name: Render's `render.yaml` (web, private, worker and cron services,
`keyvalue`/`redis` and `databases` as roll's own, `fromDatabase` as a link, `generateValue` and
`sync: false` as variables generated or asked for, a `disk` as `run.volume`), `fly.toml` (each
of its processes a service, its build image, env, internal port, `min_machines_running`, release
command (with several process groups, the others go live after the web one's: `release_after`), VM memory, its `[mounts]` as `run.volume` with the destination and `initial_size`, 1 GB
when unset), `railway.json` or `railway.toml` (start, pre-deploy, health path, replicas, cron,
restart policy) and Heroku's `app.json` with its Procfile (a service per process, `release` the
web one's pre-deploy, Heroku Postgres and Redis as roll's databases linked from every service,
`generator: secret` and required variables). What doesn't map is a note (build commands, roll
detects builds; env groups, roll secrets hold shared values; a second mount, a service has one
volume),
and the file is checked as `roll up --all` checks it before it's answered. The converters' unit
test reads one of each; `api.rs::a_compose_file_is_read_as_a_project_without_making_anything`
reads a Render Blueprint over the API. `roll apps import` also reads a Procfile with no
`app.json` ("A Procfile's other processes", below).

**A running Heroku app**: `roll apps import --from heroku --app NAME [--write] [--vars-out FILE [--force]]` reads the app
through Heroku's Platform API v3, from the CLI only (`roll-cli/src/heroku.rs`): the Heroku token
never reaches rolld, so the API's import and the dashboard don't have it. The token is
`HEROKU_API_KEY`, else the password of the netrc entry for `api.heroku.com` that `heroku login`
writes (`~/.netrc`, `_netrc` on Windows); with neither, the command says how to get one
(`heroku auth:token`, or `heroku authorizations:create --scope read-protected` for one that only
reads). It reads the app (stack, region), its formation, its own add-ons (not ones another app owns and
this one attaches), domains, the latest release with its slug's commit (left out if they can't
be read, or if it isn't the one that runs) and, only with `--vars-out`, its config vars. `apps_build::imports::heroku_app_to_toml` builds what the `app.json` importer builds, and
is given the config vars' names only, so no value can reach roll.toml or a note:

- each formation type is a service (`<app>-web`, `<app>-worker`; `<app>` alone for one), its
  command `start`, its quantity `run.min_instances` (and `max_instances` past 3; an Eco dyno
  sleeps, so none is kept), its dyno size `run.memory_mb` and `run.cpu` (Standard-1X 512 MB and
  0.5 vCPU, Standard-2X 1024 and 1, Performance-M 2560 and 2, Performance-L 14336 and 8, a Fir
  `dyno-2c-4gb` by its name; over an instance's most, the most and a note; an unknown size, a
  note);
- `release` (the formation's, else the Procfile's here) is the web service's `run.pre_deploy`,
  and every other process type's `run.release_after` is the web service (Heroku runs the release
  phase once, before any process type moves);
- Heroku Postgres and Redis are roll's databases linked from every service, one of each kind;
  any other add-on, and a second of a kind, is a note;
- each custom domain is a note with its `roll domains add <host> -s <web service>`;
- the stack, the region and the release that runs (version and commit) are notes;
- the variables an add-on set (its `config_vars`) and Heroku's own (`PORT`, `HEROKU_*`;
  `imports::HEROKU_OWN` has each one's `ROLL_*`) are notes, and stay out of the variables.

`--vars-out FILE` writes the remaining config vars as a `.env` file `roll apps vars --from-file`
reads back (quoted as every `.env` roll apps writes, "Secrets and environments": sourcing it runs
nothing a config var holds): a new file only its user can open (0600; on Windows an access list of the user and
the Administrators before its first byte), refused if the file exists unless `--force` (checked
before Heroku is asked anything), written last so a refusal leaves no values behind, with a
warning if git doesn't ignore it. Config vars are never printed and never in roll.toml. Every
answer is read up to 4 MiB with a 30 s timeout and no redirects, and its body is never quoted in
an error: a 401, 403 or 404 says what to check (the token, the token's scope or the account's
access, the app's name). `ROLL_HEROKU_API` points the CLI at another API for roll's own tests,
and only takes plain http on a loopback address, never through a proxy (`HTTP_PROXY`), so it
can't send a token off the machine.
`roll-cli/tests/apps.rs::a_running_heroku_app_is_imported_through_its_api` runs the CLI against a
fake API.

**Running Render services**: `roll apps import --from render --service NAME_OR_ID [--write] [--vars-out FILE [--force]]`,
or `--project NAME --environment NAME` for every service of a Render environment, reads them
through Render's API v1, from the CLI only (`roll-cli/src/render.rs`; the client, its bounds and
its token checks are `roll-cli/src/platform_api.rs`, shared with Heroku's). The key is
`RENDER_API_KEY` and nothing else; without it the command says where one is made (Account
Settings → API Keys). Render has no single app, so the command picks services: one by its name
(`GET /services?name=`, only an exact match counts; two with the name are refused with each
one's id, type and URL) or by its id (`srv-…`, `crn-…`), or a project's environment by their
names or ids (`/projects`, `/environments?projectId=`, `/services?environmentId=`, without
previews). Every list follows Render's cursors, 100 items a page, up to 2,000 items; a full page
that comes with no cursor (a list answered bare) may not be the last, and a note says so. It then
reads the workspace's Postgres and Key Value instances (`/postgres`, `/key-value`, and `/redis`
where Render still answers it: only a 404 there reads as none, any other refusal fails the
import; names and ids only, never a connection), its env groups (the ones
linked to a service read, each with its variables), and per service its variables, its secret
files (names kept, contents dropped) and, for a web service or a static site, its custom domains.
`apps_build::imports::render_services_to_toml` builds what the Blueprint importer builds, and is
given the variables' names only, so no value can reach roll.toml or a note:

- a web service, a private one (`run.public = false`), a background worker and a cron job (its
  `schedule`) are services of those types; a static site is a web service with a note of its build
  command and publish directory;
- `root` is the root directory, or `image` an image-backed service's image; `start` the start or
  Docker command; `build.dockerfile` a Dockerfile path that isn't the root's `Dockerfile`;
  `run.pre_deploy` the pre-deploy command; `run.health_path` a web service's health check path;
  `run.drain_s` a shutdown delay other than 30 s;
- the instance type is `run.memory_mb` and `run.cpu` (Free 512 MB and 0.25 vCPU, a roll
  instance's least; Starter 512 and 0.5, Starter Plus 1024 and 1, Standard 2048 and 1, Standard
  Plus 3072 and 1.5, Pro 4096 and 2, Pro Plus 8192 and 4, Pro Max 16384 and 4, Pro Ultra 32768
  and 8; a `_legacy` type as the one it's named after; a sized `2c-4g` by its name; over an
  instance's most, the most and a note; `custom` or an unknown one, a note);
- the instance count is `run.min_instances` (and `max_instances` past 3; a Free instance sleeps,
  so none is kept); autoscaling is its range, with `run.cpu_target` and `run.memory_target` for a
  web service (a worker's targets are a note: it follows its work with `run.scale`);
- the disk is `run.volume` with its mount path and size (500 GB at most), and a note that the
  volume is new and empty: the data doesn't move. One instance writes a volume, and on Render it's
  always on, so `run.min_instances = 1` (a new roll service keeps none), with a note; a Free one
  keeps none;
- a Postgres or Key Value instance is a roll database with its name (`-db` or `-kv` after it if
  a service has the name), linked from a service with a variable whose value names the
  instance's id (its connection string, internal or external, or its host). A link in roll.toml
  has no prefix, so a service links one of a kind: the one its own `DATABASE_URL` (or
  `REDIS_URL`) connects to, else the first its variables name. A second one is declared and not
  linked, with a note that has its `roll apps link <kind> <ref> --prefix … -s <service>` (a
  Postgres database's id, a Redis one's name); so is
  one whose service keeps that name for something else. One of the environment that nothing
  connects to is a note. Render's API answers a variable's value, not where it comes from, so a
  database's password, user or name held in a variable of its own isn't recognised (a note names
  the ones under a link's name, `PGUSER` and the like, which would replace the link's);
- a variable that names a linked database is left out of the variables only under a name the link
  sets (`DATABASE_URL` and its `PG*` parts, or `REDIS_URL`). Under another name
  (`CELERY_BROKER_URL`, `DB_HOST`), roll.toml gives it a reference to the link's
  (`${{ REDIS_URL }}`, `${{ DATABASE_URL }}`, `${{ PGHOST }}`: the CLI says only whether the value
  is the database's URL, its host or something else, never the value), and one that's neither
  its URL nor a Postgres host is a note that names it and says to set it;
- each custom domain is a note with its `roll domains add <host> -s <service>`, a name and its
  `www` pair (`redirectForName`) one command with `--www`;
- secret files, a registry credential, a build filter, an IP allow list, the region, a suspended
  service and services of more than one repository are notes;
- the variables that name a Render database and Render's own (`PORT`, `RENDER_*`;
  `imports::RENDER_OWN` has each one's `ROLL_*`) are notes, and stay out of the variables.

The variables are read either way (which database a service uses is only in their values), and
written only by `--vars-out FILE`, as Heroku's are: a new 0600 file, refused if it exists unless
`--force` (for `--service`, before Render is asked anything; otherwise before anything is
written), written last, with a warning if git doesn't ignore it. A service's file holds its own
variables, then those of each env group linked to it (the service's own value wins, then the
first group's, and a note names the variable). Several services get a file each, the service's
name before the extension (`old.env`: `old.api.env`), so an env group that several services
share is in each one's file, and a note says that roll secrets keep one copy instead. An env
group whose variables Render leaves out for the key is a note. Variables are never printed and
never in roll.toml. Every answer is read up to 4 MiB with a 30 s timeout and no redirects, and
its body is never quoted in an error: a 401, 403 or 404 says what to check (the key, the
account's workspace, the id). `ROLL_RENDER_API` points the CLI at another API for roll's own
tests, and only takes plain http on a loopback address (reached without a proxy), so it can't
send a key off the machine.
`roll-cli/tests/apps.rs::running_render_services_are_imported_through_its_api` runs the CLI
against a fake API that pages as Render's does.

**A running Fly app**: `roll apps import --from fly --app NAME [--write] [--vars-out FILE [--force]]`
reads the app through Fly's Machines API (`https://api.machines.dev/v1`), from the CLI only
(`roll-cli/src/fly.rs`, on the shared client). The token is `FLY_API_TOKEN` and nothing else: a
macaroon (`FlyV1 fm2_…`, what `fly tokens create` prints) goes as it is in `Authorization`, any
other as a bearer token; without one the command says how to get one (`fly tokens create
readonly`, or `fly auth token`). It reads `/apps/{app}/machines`, `/volumes`, `/certificates`
(following `next_cursor`) and `/secrets` (names only: Fly never answers a value), and fly.toml
here for its `[deploy] release_command`, which no machine says (the web service's pre-deploy, and
every other process group's `run.release_after` the web service). A 404 on the certificates or the
secrets is a note that they weren't read; any other refusal fails the import.
`apps_build::imports::fly_app_to_toml` builds what the `fly.toml` importer builds, and is given the
variables' and the secrets' names only, so no value can reach roll.toml or a note:

- each process group (`config.metadata.fly_process_group`; Fly's own `fly_app_*` groups left
  out) is a service named as fly.toml's are (`<app>` for one, `<app>-<group>`), read from its
  newest machine: web when it answers on a port, `cron` with a `schedule` (hourly, daily, weekly,
  monthly as a cron line in UTC, with a note), a worker otherwise;
- `start` is its `init.cmd`; `image` its image unless Fly built it (`registry.fly.io/…`: `root`,
  with a note, since only Fly's registry has it);
- `port` is the internal port of the service that answers HTTP (else the first; `run.tcp` for a
  raw TCP one, `run.udp` for UDP), and an HTTP check with a path (the service's, else the
  machine's) `run.health_path` with its interval as `run.health_every_s`;
- the largest guest of its machines is `run.memory_mb` and `run.cpu` (over an instance's most,
  the most and a note; machines of several sizes, a note);
- the machine count is `run.min_instances` (and `max_instances` past 3); with autostop it's
  `min_machines_running`, the count the most. A note gives the count per region: roll runs in
  one;
- its first mount is `run.volume` at its path, of the volume's `size_gb`; one instance writes it,
  so it keeps one (with autostop, `min_machines_running`), and a note says Fly's machines each
  had their own;
- `config.metrics` is `run.metrics`, a worker's restart policy `run.restart` (`on-failure` with
  `max_retries` as `restart_tries`), a stop timeout other than 30 s `run.drain_s`;
- each certificate is a note with its `roll domains add <host> -s <web service>`; the secrets are
  one note naming them for `roll apps vars --from-file` (and `DATABASE_URL`, a Postgres attach's,
  says how a roll database replaces it); statics, files, an entrypoint and GPUs are notes;
- Fly's own variables (`PORT`, `PRIMARY_REGION`, `FLY_*`; `imports::FLY_OWN` has each one's
  `ROLL_*`) are notes, and stay out of the variables.

`--vars-out FILE` writes each service's machine variables (`config.env`) through
`apps.rs::imported_services`, as Render's: a new 0600 file per service, refused if it exists
unless `--force`, written last. `ROLL_FLY_API` points the CLI at another API for roll's own tests,
and only takes plain http on a loopback address. Nothing here was run against Fly itself: the
calls were written from the Machines API reference, and
`roll-cli/tests/apps.rs::a_running_fly_app_is_imported_through_its_api` runs the CLI against a
fake API.

**A running Railway project**: `roll apps import --from railway --project NAME_OR_ID [--environment NAME] [--write] [--vars-out FILE [--force]]`
reads one environment of a project (`production` when none is named) through Railway's public
GraphQL API (`https://backboard.railway.com/graphql/v2`), from the CLI only
(`roll-cli/src/railway.rs`, on the shared client's `post`: the same bounds, and no answer quoted).
The token comes from the environment only, and each kind goes in the header Railway takes it in:
`RAILWAY_TOKEN`, a project token, as `Project-Access-Token`; else `RAILWAY_API_TOKEN`, an
account's or a workspace's, as `Authorization: Bearer` (a project token first, as Railway's own
CLI does). Without one the command names both and where each is made. A project token says
which project and environment it's for (`projectToken`), so `--project` must name that project
and `--environment`, when given, that environment. With an account's token a project is found by
its id (a UUID) or by its name among `projects` and the `projects(workspaceId:)` of each of
`me.workspaces` (a workspace's token can't ask `me`, and lists its own); a name two projects
have is refused with each one's id and workspace. Every list is a Relay connection followed by
`pageInfo` (`hasNextPage`, `endCursor`), 100 nodes a page, up to 2,000. The queries name only
fields of Railway's published schema (`environment.serviceInstances`, `environment.volumeInstances`,
`variables(unrendered: true)`); a GraphQL error is told by its kind (not authorized, not found,
rate limit, a query Railway no longer takes), never by its message.
`apps_build::imports::railway_project_to_toml` builds what the `railway.json` importer builds, for
every service, and is given the variables' names and the names their references read, never a
value:

- Railway has one kind of service. One with a cron schedule is a `cron` service; one with a
  domain, a health check, or a reference from another service's variable is a web service
  (`run.public = false` without a domain); any other is a worker, and a note says how to make it
  a private web service;
- `root` is the root directory, or `image` the source image; `start` the start command;
  `build.dockerfile` a Dockerfile path that isn't the root's `Dockerfile`; `run.pre_deploy` the
  pre-deploy command (a list joined with `&&`); `run.health_path` and `run.health_timeout_s` a
  web service's health check; `port` its domain's target port; `run.drain_s` a draining time
  other than 30 s; `run.restart` (and `restart_tries`) a worker's restart policy;
- the replicas are `run.min_instances` (and `max_instances` past 3), unless the service sleeps
  when idle (no count: it sleeps on roll too) or has a volume;
- a volume is `run.volume` with its mount path and its size in GB rounded up (500 at most), and a
  note that it's new and empty: the data doesn't move. One instance writes a volume, and on
  Railway it's always on, so the service gets `run.min_instances = 1` (a new roll service would
  sleep when idle) unless it sleeps when idle there;
- a database is a service whose image is a database's own (`imports::railway_database`: an exact
  list, so `postgrest` or an exporter isn't one). A Postgres or Redis service that a variable
  reads is a roll database with its name, linked from each service that reads it, and so is a
  MongoDB or RabbitMQ service, as an app of the `mongodb` or `rabbitmq` template ("MongoDB",
  "RabbitMQ"); one nothing reads, and a MySQL
  service, is a note. A database service's own variables are never
  asked for;
- each custom domain is a note with its `roll domains add <host> -s <service>`; a `railway.app`
  domain is a note that the name doesn't move;
- the build command, watch paths, a config file in the repository, the region and services of
  more than one repository are notes.

The variables are read unrendered, so a reference (`${{ Postgres.DATABASE_URL }}`) is seen as
it's written. A shared variable a service references is filled in with its value (three rounds,
for a shared variable that reads another, up to 64 KiB: a value that would grow past that, such
as references repeated thousands of times, is left out with a note), and a note names it and the
services that share it.
Each other reference is resolved by name (`RailwayRef`: its namespace only when it's a service
or database of the environment, its variable only when it's a variable's name, so nothing else
of a value reaches the mapping):

- a variable that is one reference to the variable a link sets under the same name
  (`DATABASE_URL=${{ Postgres.DATABASE_URL }}`) is left out: the link sets it;
- a reference roll has a counterpart for is written as roll's and the variable is kept
  (`RailwayImported::rewrites`): a database's variable under another name is `${{ DATABASE_URL }}`
  (or `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`, `REDIS_URL`; a MongoDB service's
  `MONGO_URL`, `MONGOHOST`, `MONGOPORT`, `MONGOUSER` and `MONGOPASSWORD` are `MONGODB_URL` and its
  parts; a RabbitMQ service's `RABBITMQ_URL`, `RABBITMQ_PRIVATE_URL`, `RABBITMQ_DEFAULT_USER` and
  `RABBITMQ_DEFAULT_PASS` are `AMQP_URL` and its parts), which reads the
  link's variable; another service's variable or `PORT` keeps its shape with the service's name
  here, and its `RAILWAY_PRIVATE_DOMAIN` is `ROLL_PRIVATE_HOST`; one of Railway's own with a
  `ROLL_*` of the same meaning (`imports::RAILWAY_OWN`) is that;
- a reference roll has nothing for leaves the variable out with a note that says what to set: a
  database's public URL, a Redis service's parts, a public domain (a hostname where
  `ROLL_PUBLIC_URL` is a URL), a MySQL service, a service the environment doesn't
  have, a service that links two databases of a kind (their variables take a prefix), and
  anything that isn't `name` or `service.name`;
- a value with no reference that holds a database service's private host
  (`<name>.railway.internal`) is left out, and the service is linked;
- `PORT` and Railway's own (`RAILWAY_*`) are notes with each one's `ROLL_*`.

They're written only by `--vars-out FILE`, by the writer Render's import uses
(`apps.rs::imported_services`): a new 0600 file per service, refused if it exists unless
`--force`, written last. A sealed variable's value isn't answered by Railway's API, and a note
says to set each one by hand. `ROLL_RAILWAY_API` points the CLI at another API for roll's own tests, and only takes
plain http on a loopback address. Nothing here was run against Railway itself: the queries were
written from Railway's published schema, and
`roll-cli/tests/apps.rs::a_running_railway_project_is_imported_through_its_api` runs the CLI
against a fake API that pages as Relay does.

**A running Vercel project or Netlify site**: `roll apps import --from vercel --project NAME_OR_ID
[--team ID]` and `roll apps import --from netlify --site NAME_OR_ID`, each with `[--target
production|preview|development] [--write] [--vars-out FILE [--force]]`, read one project or site
through the platform's REST API, from the CLI only (`roll-cli/src/vercel.rs`,
`roll-cli/src/netlify.rs`, on the shared client: the same bounds, and no answer quoted), and the
checkout the command runs in. The token comes from the environment only: `VERCEL_TOKEN` (a
bearer token to `api.vercel.com`, with `--team` sent as `teamId` on every call) or
`NETLIFY_AUTH_TOKEN` (a bearer token to `api.netlify.com/api/v1`); without one the command says
where it's made. Vercel's reads are `GET /v9/projects/{idOrName}`, `/v9/projects/{id}/domains`
(100 a page, following `pagination.next` as `until`, 20 pages at most) and
`/v10/projects/{id}/env?decrypt=true`; Netlify's are `GET /sites/{id}` (a name is found among
`/sites?name=&filter=all`, only an exact match; two are refused with each one's id and team) and
`/accounts/{account_id}/env?site_id=`. `apps_build::imports::vercel_project_to_toml` and
`netlify_site_to_toml` build one web service and are given the variables' names only, never a
value:

- `root` is Vercel's root directory or Netlify's base; `build.install` and `build.build` the
  install and build commands (netlify.toml's `[build] command` over the site's, as Netlify reads
  them); `build.output` the output or publish directory, for a static site only;
- a project is a server (no `build.output`) when its Vercel framework is one roll runs as a
  server (Next.js, Remix, Nuxt, SvelteKit, SolidStart and the server frameworks), when Netlify
  builds it with `@netlify/plugin-nextjs` or publishes `.next`, or, for Vercel's "Other" and any
  Netlify site, when its package depends on Next.js, Nuxt, Remix or SvelteKit; a framework whose
  build only writes files is a static site; Astro, Angular and an unknown preset are left to the
  build's detection. SvelteKit or Astro on the platform's adapter is a note saying which adapter
  roll runs;
- Vercel's crons (`crons.definitions`, unless `crons.disabledAt` is set) that the checkout's
  vercel.json doesn't declare become `run.schedules` entries (`vercel-cron-N`) calling the same
  path; the file's are a note, since every build adds them (`site_configs::vercel_crons`, read
  for both);
- each domain is a note with its `roll domains add`, a name and its `www` pair one command with
  `--www` (`imports::domain_notes`, Render's too); a `vercel.app` or `netlify.app` name and a
  Vercel domain of one Git branch are notes;
- from the checkout, read as the build reads it (`site_configs`, `edge`, `functions`):
  vercel.json's and netlify.toml's rules (applied at each build of a static site; each one roll
  can't say named), `_redirects` and `_headers`, middleware (Next's own, or an edge function),
  `api/` or `netlify/functions/` (`roll apps functions -s <name>`), Netlify's edge and scheduled
  functions, build plugins and `[context]` blocks. Run elsewhere, a note says what wasn't read;
- the Node version, development command, functions' region, ignored build step, deployment
  protection and Netlify Forms, Identity and Blobs are notes.

The variables are `--target`'s (production by default): Vercel's whose `target` holds it,
Netlify's value for its context (`production`, `deploy-preview`, `dev`) or else for `all`. Vercel's
sensitive variables, legacy secrets (`@name`) and an encrypted value it didn't decrypt, and
Netlify's secret ones, are never written: a note names each one to set by hand. One set for a
single branch only is a note. The platform's own (`imports::VERCEL_OWN`, `imports::NETLIFY_OWN`
with Netlify's build settings such as `NODE_VERSION`, Vercel's `system` variables) and `PORT` are
notes with each one's replacement, and stay out. They're written only by `--vars-out FILE`, by
the writer Render's import uses (`apps.rs::imported_services`): a new 0600 file, refused if it
exists unless `--force` (before the platform is asked anything), written last. `ROLL_VERCEL_API`
and `ROLL_NETLIFY_API` point the CLI at another API for roll's own tests, and only take plain http
on a loopback address. Nothing here was run against Vercel or Netlify themselves: the calls were
written from their published API references, and
`roll-cli/tests/apps.rs::a_vercel_project_and_a_netlify_site_are_imported_through_their_apis` runs
the CLI against a fake of both.

**A running Cloud Run service**: `roll apps import --from cloudrun --service NAME --region R
[--project P] [--write] [--vars-out FILE [--force]]` reads one service through the Cloud Run Admin
API, from the CLI only (`roll-cli/src/cloudrun.rs`, on the shared client: a fixed host, no
redirects, 4 MiB and 30 s, no answer quoted). The token is `GOOGLE_OAUTH_ACCESS_TOKEN`, else what
`gcloud auth print-access-token` prints (run on the user's machine, its output never printed); the
project is `--project`, else `gcloud config get-value project`. Its reads are `GET
/v2/projects/{p}/locations/{r}/services/{s}` and `…:getIamPolicy` on `run.googleapis.com`, and v1's
`/apis/domains.cloudrun.com/v1/namespaces/{p}/domainmappings` (v2 has none) on the region's own
`{r}-run.googleapis.com`, following `metadata.continue`. A 403 or 404 on the policy and a 404 on the
domain mappings are notes that they weren't read; any other refusal fails the import, and a 401,
403 or 404 says what to check (the token's hour, Cloud Run Viewer, the name and region). The CLI
takes every variable's `value` out of the answer before
`apps_build::imports::cloudrun_service_to_toml` sees it, telling it only whether a value names a
Cloud SQL socket (`/cloudsql/`):

- the service is one web service; `image` its serving container's image (the one with a port), or
  `root = "."` for an image Cloud Run built from source (`…pkg.dev/…/cloud-run-source-deploy/…`,
  `gcf-artifacts`, or a `buildConfig`), with a note; an image in Artifact Registry or Container
  Registry is a note on `roll apps registry`;
- `port` the container port when it isn't 8080 (roll's PORT is 8080 too), `run.h2c` an `h2c` port;
  `start` the command with its args (args alone are a note: they follow the image's entrypoint);
- `run.cpu` and `run.memory_mb` the limits (Kubernetes quantities; outside 0.25–8 vCPU or
  256–16384 MB, the nearest and a note); `run.min_instances` and `run.max_instances` the revision's
  scaling, a service-level floor over it, or a manual count as both; `run.concurrency`
  `maxInstanceRequestConcurrency`; `run.timeout_s` a request timeout other than 300 s;
  `run.affinity` session affinity;
- the probes are the health check: an HTTP path (the startup probe's, else the liveness probe's)
  `run.health_path`, a gRPC probe `run.health_grpc` with `h2c`, the startup probe's whole span
  `run.health_timeout_s` (1–900), the liveness probe's period and threshold `run.health_every_s`
  and `run.health_failures`;
- internal ingress is `run.public = false`; a load balancer's ingress, a policy with no `allUsers`
  invoker (unless `invokerIamDisabled`), or a policy that wasn't read, is a note on how to close
  the roll service (`run.public = false`, `roll apps env --sso` or `--signed-in`);
- a `secretKeyRef` variable is a note naming it and its secret (with `roll secrets import --from
  gcp`), never read; a secret volume a note with `--as-file`; each Cloud SQL instance (its volume,
  or v1's annotation) a note with a database to declare and `roll apps data copy`, and a variable
  naming its socket is left out; the service account (workload identity federation through
  `run.oidc_audiences`), a VPC connection, sidecars, Cloud Storage, NFS and in-memory volumes,
  CPU always allocated, a GPU, split traffic, the `run.app` URL and the region are notes; each
  domain mapping of the service is a note with its `roll domains add`.

Cloud Run jobs aren't read (a job's schedule is in Cloud Scheduler, another API): moving-from.md
says how to make one a cron service. `--vars-out FILE` writes the serving container's plain
variables through `apps.rs::imported_services`: a new 0600 file, refused if it exists unless
`--force` (before Google is asked anything), written last. `ROLL_CLOUDRUN_API` points the CLI at
another API for both hosts, for roll's own tests, and only takes plain http on a loopback address.
Nothing here was run against Google itself: the calls were written from the Admin API reference,
and `roll-cli/tests/apps.rs::a_running_cloud_run_service_is_imported_through_its_api` runs the CLI
against a fake API and a fake `gcloud`.

## A Procfile's other processes

A service runs one process, so a deploy takes one line of a Procfile: `web:` for a web service
and `worker:` for a worker ("Builds in detail"). Heroku runs every process of the file as one
app. Here each of the others needs a service of its own, and the plan says so instead of
dropping them: `the Procfile's clock, worker aren't run by this service: make a service for each
with its command as the start command, or run roll apps import for a roll.toml with a service
per process`. The note is in `roll apps plan`, the build log and New service's plan. A worker's
plan also says that it doesn't run the Procfile's `release:`, which is a web service's
pre-deploy. A service that names its own start command reads no Procfile and says nothing of
one, and neither does a cron, a static site or a tree with its own Dockerfile.
`tests.rs::a_plan_names_the_procfiles_processes_it_leaves_out`.

To run the other processes:

- **By hand**: make a service for each. A worker service runs the `worker:` line
  (`roll apps create jobs -p shop --repo acme/shop --type worker`). For a process of another
  name, give a worker its command (`roll apps set -s clock --start "python clock.py"`).
- **As a file**: `roll apps import` in a checkout with a Procfile and none of the other files it
  knows prints roll.toml with an `[apps.<process>]` per process. `web` is a web service, every
  other process is a worker with its command as `start`, and `release:` is the web service's
  `run.pre_deploy` (with no `web:` it's a note: no service runs it) with the others'
  `run.release_after` the web service, so they go live after its release. `roll up --all` makes them.
  Nothing is left out without a word: two processes whose names come to one name here
  (`worker_1` and `worker-1`) are refused until one is renamed, a line that isn't
  `name: command` is noted by its number, and a Procfile with only `release:` is noted as a web
  service with no start command.
  Beside another platform's file, that file is the import and `roll apps import Procfile` reads
  this one; `--from procfile` reads a Procfile of another name. A Procfile's lines are read by
  one parser for a build and an import (`apps_build::procfile_lines`). The API's import and the
  dashboard's "From a file" take a Procfile only beside an `app.json` (`heroku` with
  `procfile`). `imports.rs::render_fly_railway_and_heroku_files_read_as_roll_toml`.

## An environment's own data

A staging environment that writes to production's database isn't staging: a staging migration
that drops a column drops production's (review 34, product gap 1). Railway's environments each
have their own databases, Render's and Northflank's add-ons are per environment, Supabase branches
its database per environment. So in roll a new environment other than production and previews
gets data of its own unless it's made with `data: "none"`: `data: "branch"`
(`roll apps env staging --data branch` asks for it on an existing one) gives it a branch of each
resource the service links, in place of the resources themselves: roll Postgres, Redis, NoSQL, storage
buckets, streams, queues and search clusters (a zero-copy branch of its indices), made the way roll previews branches its data (its adapters, through
rolld's own API, so on a fleet each reaches the resource's owner):
- **Credentials of its own:** a Postgres branch gets a role of its own (never the project's
  superuser login, which would reach production's endpoint too), and every kind connects as the
  branch.
- **An unguessable name:** `roll-apps-<random>`. Redis' names are global, and a name someone
  made first is refused, never adopted (the adapters check it's the parent's branch).
- **Shared:** an environment's services share one branch per resource (review 37, finding 3).
  Making it is claimed first (`branch_claims`, one `db` write per project, environment and
  resource, holding the name it's made as), so two requests at once (two services' first
  deploys, a create still masking while a deploy starts) never make two: the second waits for
  the first's and takes it in the same write that checks it's still there, so a delete running
  beside it sees the new user and keeps it. The maker keeps its claim fresh while it works; a
  claim left stale for 5 minutes (a crash between a branch made and recorded) is taken over, and
  the branch of its name goes to the minute's orphan retry
  (`api.rs::two_services_making_one_environments_branch_at_once_share_one`).

A linked kind that can't be branched (another service's URLs, a tasks queue) is left out of such
an environment, said in its log. Branches are made by the products when it's set, and at each deploy for a link
made since. Their
credentials are sealed with the environment (`env_branches`), and its view lists the branches by
kind and ref, never with what reaches them. Its link variables are the branch's. A database
without a branch yet is left out (the log says so), never production's. So is every key roll
secrets links to a resource the service links itself (`Values.links` names each key's kind and
resource; its credentials and address name the resource, production's database): left out,
named in the log, while its branches come through its apps links. roll secrets' links to
anything else (a bucket the service doesn't link, a SaaS key a rotator keeps) stay. Turning it off (`--data
none`), deleting the environment, unlinking the database or deleting the service deletes each
branch that no other environment still uses. Production's data is the databases themselves, and
a preview's is roll previews' to branch: both are refused (400)
(`api.rs::an_environment_with_its_own_data_gets_a_branch_of_each_database`).

**The default** (`api.rs::a_new_environment_gets_its_own_data_unless_it_shares_production`):
- **A new environment gets its own.** Left out of its `PUT` (a deploy that makes it, the
  dashboard's new environment, `roll apps env`), `data` is `"branch"` for any environment but
  production and previews (ephemeral and `pv-` ones, which roll previews branches). That holds
  with nothing linked yet too: a database linked later gets its branch at the next deploy, never
  production's in between. A roll Postgres branch costs nothing while it's idle (its compute
  sleeps like any other). A template (MySQL, MongoDB, Redis, RabbitMQ) is a service of its own
  whose every environment already holds its own data, so an app's link to it reaches its
  environment of the same name either way. The create answers at once: its branches are made in
  the background (a mask can take minutes), the environment protected until they're recorded,
  and a deploy into it waits for them. A branch that can't be made at the create (the product
  away, its masks failing) leaves that database out, said in the log, never production's, and the
  next deploy makes it (a deploy whose branch can't be made fails before anything starts); the
  create never fails for it.
- **A copy of production's, masked and subset as the project's previews are.** Each branch is
  made in the mode roll previews' settings give that resource (their `data` and `resources`: a
  full copy, its structure only, or a subset of its rows) and masked with the project's masks
  (their rules, what's masked by default, the project's salt) before anything connects to it:
  roll previews' own `Engine::masked_branch` (rolld's `Resources::branch`), never a second
  masking in roll apps. Settings that can't be read (roll previews not started yet, or failing),
  or a mask that fails or refuses (a schema past roll previews' column cap): no branch, that
  database left out, never production's, its answer's `data.failed` and its log saying why in
  roll previews' words, and a deploy fails with that reason before anything starts. A resource
  the settings leave out (`skip`, or a data mode its kind hasn't, such as `schema` for Redis) is
  left out of the environment for good (review 37, finding 2): it gets no copy of it, never
  production's, its answer's `data.left_out` and its deploy's log say why, the deploy goes on
  without it, and each deploy asks the settings again. On a node without roll previews (no roll
  code: `ROLL_PRODUCTS=postgres,apps`) nothing masks a copy: a branch is a full one, its record says it isn't masked, and the
  environment stays protected for members as one sharing production's is (an admin's copy, never a
  developer's). Its branch is made again, masked, only by `--data none` then `--data branch` once
  roll previews runs there.
  A branch is recorded for the environment only once it's masked. **Members reach an
  environment's own data only once its every copy is known to be masked** (review 37, finding 1):
  a branch counts as masked only when its record says what roll previews masked in it and under
  which rules (`"masked": {"fields": <n>, "rules": "<digest>"}`, from `masked_branch`'s
  `MaskedBranch`: `n` above 0), and those rules are the ones its resource is masked under now
  (`Resources::mask_digest`, roll previews' `Engine::mask_digest`, asked on every check; an
  empty digest is never masked). Until then the environment is protected for members
  (`Store::env_protected`), as one sharing production's is; then it's a developer's, as a
  preview is. A Redis, bucket, stream or queue branch is never masked (nothing masks those
  kinds), and neither is a record from before roll previews reported what it masked
  (`"masked": true`): those stay an admin's. The environment's answer says per branch
  `masked: true|false`, and Settings' "Its data" says "A copy of everything in it" on such
  an environment. A branch is masked once, when it's made: a rule changed later makes it count
  as unmasked, the environment protected again, until it's made again (`--data none`, then
  `--data branch`), never masked under code that's running.
- **`data` is still an admin's field** at the gate (`admin_if_field`): choosing an environment's
  data (`"branch"` too) is the admin's; anyone else's new environment takes the default.
- **A kind that can't be branched keeps sharing.** A service whose linked data is only kinds no
  branch is made of (a roll tasks tenant) shares production's, said by the environment's
  `cannot_branch` and Settings' "Its data".
- **Sharing is the choice that needs power.** `data: "none"` (or null) on a new environment, or
  turning a branch off, on a service that links data, hands that environment's code production's
  databases: it asks production's check ("Permissions and MCP"), 403 "sharing production's
  database with staging … needs reveal on production as well as deploy" for a token without
  reveal there, `step_up_required` for a stale session. So does every other way to a lasting
  environment that shares (review 36): a new one on a service whose linked data can't be branched
  ("sharing production's tasks tenant with tmp …"), and `ephemeral: false` on an ephemeral
  environment with no data of its own (keeping it, unless the same `PUT` gives it
  `data: "branch"`), whose links a preview never got.
- **Existing environments keep what they have.** One made before this default that shares
  production's data isn't changed behind it: its answer says `shares_production_data: true`,
  Settings' "Its data" says it's production's own (with "Give it copies",
  which is `data: "branch"`), and `roll apps env` says so.

## Edge settings as code

fly.toml's, vercel.json's and render.yaml's headers, firewall and limits live in the repository,
reviewed with the code they protect. roll.toml's `[app]`, `[app.previews]` and
`[app.environments.<env>]` take the same shapes as an environment's settings:

```toml
[app]
headers = [{ path = "/assets/*", set = { "cache-control" = "public, max-age=31536000, immutable" } }]

[app.environments.production]
firewall = [
  { action = "deny", path = "/debug/*" },
  { action = "limit", path = "/api/login", methods = ["POST"], per_minute = 10 },
]
rate_limit = { per_minute = 600 }
```

They belong to the deployment built from that tree. The build checks them as the API checks an
environment's (a bad rule fails the build, and the build log says what the file set). They go
on the environment's gate when the deployment goes live, and they travel with its image to a
promotion or a rollback. Each block is kept, so a staging build promoted to production reads
`[app.environments.production]`. The last block that sets a key decides it, as with the file's
other keys.

A file in the tree only ever tightens what the environment's own settings let through. A writer
to the repository is not necessarily someone who manages the environment.
- Firewall rules are `deny`, `limit` or `challenge`; an `allow` fails the build. They're judged
  on their own, beside the environment's, and the stricter answer wins: deny, then a challenge,
  then the lower limit, each in a bucket of its own. So a deny in the file holds past the
  environment's allow, and a limit in the file never lets in what the environment denies.
- Headers are added after the environment's and never over a header the environment set.
- The rate limit is the lower of the two, and so is the burst.
- On a private environment (a fork's preview) the file never reaches its grants. Its firewall
  rules never judge `/__roll/…` and never see the link's, a share link's, a ticket's or a
  webhook's query parameter, roll's cookies or `x-roll-*`. Its headers never go on an answer
  roll gives itself (the gate's redirects, 401s and pages, `/__roll/…`), which carry
  `Referrer-Policy: no-referrer`. No answer of a private environment's carries `NEL`,
  `Report-To` or a `Reporting-Endpoints` other than roll's. On any environment, roll's own
  answers never take the file's `Refresh`, `Referrer-Policy`, `Location`, reporting headers or
  `Content-Security-Policy`.

The environment's settings stay its own (Settings, `roll apps env`, the API).
`api.rs::a_trees_edge_settings_only_tighten_its_environment` covers a deny past an allow, the
environment's header winning, the lower limit holding, and an `allow` refused;
`api.rs::a_forks_tree_cant_read_a_private_previews_grants` covers a fork's file on a private
preview.

## Comparing two environments

Settings' "Compare with another environment" (Railway's environment sync; `roll apps env-diff --from
staging`) shows what an environment doesn't share with another: its own variables missing, extra
or set to another value (by name, never a value, and a sealed one can't be compared), and each
setting that differs (`run.*` scale, the CI and tag switches, traces and vitals, egress, the allow
list, rate limit, firewall, headers, routes, and its own pages). Each is made the other's through
the usual routes: a setting with the `PUT …/environments/{env}` body the diff gives, variables
with `PATCH …/variables {copy_from, copy}` (never a sealed one: set it by hand); `--sync` does
all of them. A scoped token needs read on the other environment, and is told which values differ
only with reveal on both (a value set and compared would tell the other's); `copy_from` needs
reveal there, as `variables_from` does. Not compared: the branch, access, domains and what's
state (paused, maintenance, holds). The flow is `two_environments_are_compared_and_synced`.

## Image optimization

Every environment's host answers `/__roll/image?url=/hero.jpg&w=640&q=75` (Vercel's and
Netlify's image CDN, Next.js's `/_next/image`, which a Next.js app points at it with a custom
loader): the image at that path of the environment's own, resized to `w` (one of 16, 32, 48, 64,
96, 128, 256, 384, 640, 750, 828, 1080, 1200, 1920, 2048 and 2500; never larger than it is) at
quality `q` (20–100, 75 by default), as WebP when the browser takes it (`Vary: Accept`) and
otherwise in its own format, or as `f=avif`, `webp`, `jpeg` or `png`. It's roll storage's engine
(`s3_image`: JPEG, PNG, GIF and WebP in; EXIF orientation applied, colour converted to sRGB,
metadata dropped; inputs over 25 MiB or 50 megapixels refused before decoding). The source is
fetched in process as the visitor's own request for it would be (through the environment's
proxy with their headers), so its access, allow list, firewall and rate limit hold, and a static
site's files and an app's answers both work; only a path of its own, never a URL elsewhere, and
only an answer that says it's an image. What's made is kept on the node (64 MiB, the newest kept;
`x-roll-image: hit`) under the environment, the source's bytes and the plan, so the same bytes are
worked on once, whoever they're for; what the app marks `no-store` isn't kept. Where every visitor
is answered alike, the source isn't asked for again either: the environment's gates are, and its
rate limit counts it. A site's files are alike for all, and so is an app's answer unless it says
`private`, `no-store` or `no-cache`, sets a cookie or varies by anything but `Accept`,
`Accept-Encoding` and `Origin`; for a visitor with a cookie or `Authorization` the app says so
itself, with `public` or `s-maxage`. Nothing is where an edge function runs, a site's rule has a
condition or sends the path elsewhere, traffic is split or a rollout is under way. It's keyed by
the live deployment, the host, the path and the plan, so a deploy never answers an old file's
image. An answer carries the source's own `Cache-Control`, or a minute.

Transforms run on half of a node's processors, two at most, and one at a time for an environment
while others wait. A request that waits holds no image: sources are read as there's room for them
(128 MiB on a node, 32 MiB an environment's), and what's made is at most 128 MiB (64 MiB an
environment's), kept or on its way to visitors, who have five minutes to take one. A page's
pictures may all be asked for at once (4,096 requests an environment, 8,192 a node). Past that, or
after 50 s of waiting, the answer is a 503 with `Retry-After`.
`images.rs`'s tests, `a_pages_resized_pictures_all_come`.

## Views

roll previews replays a preview's flows (scripted browser runs) on copies of its data, up to six
side by side, so a flow's writes never land in the preview's own. For a service on roll apps it
asks for a view of each copy (`PUT …/environments/{pv-…}/views/{name}`, docs/apps/http-api.md
"Views"; operator only): a deployment of the environment run again, its image and settings as
they were, with the environment's variables that point at the data given the copy's values.
Nothing is built.

- **Shut in.** A view runs on a closed network of its own (`roll-apps-view-<deployment>`, made with
  it and removed with it), whatever the environment's own `egress`: roll's databases (the copies)
  through the relays of the links whose variables its `PUT` gives values of its own, and nothing
  else, outside roll or in the preview. It fails closed: every other link variable (apps' own
  links, roll secrets' keys of a linked resource, the names the service's links give, which
  roll previews writes into the preview, and any other value naming a link's relay but roll's
  own) is left out of it, so no relay is made for it there, and a flow can't write into the
  preview's own Redis or bucket: such a link fails as a call to a sibling service does. The
  view's answer names them (`unreached`), so roll previews can say why. A copy's URL on this
  host's loopback is reached through its relay, as a link's is. It answers to none
  of the service's names (`web`, `web.<env>.internal`), so no live service of the preview reaches
  it by them, and none of the preview's services is reachable from it. It keeps the environment's
  `untrusted` and never gets `ROLL_PREVIEW_KEY`. A runtime that can't close a network (Fargate)
  refuses one. What a crashed process left goes with the runtime's sweep of networks nothing is
  on, at its next start.
- **One service.** A flows run on copies covers one service: its calls to the preview's other
  services get no answer (they aren't on its network, and their data isn't on the copy). roll
  previews runs a flow that needs them on the preview's own data (docs/previews.md, "What the run
  on the copy reaches"), as roll's own runtime does.
- **Never live.** It's a no-traffic deployment of its own: reached at its own URL and by roll
  previews' browser on the service's holder (`Apps::reachable_view`, the screenshot run's `view`),
  never by the environment's hosts. `Store::switch_active` never sees it; no one is told to put it
  live.
- **Kept by its record.** `env_views` names each, made in one write with its deployment and its
  sealed values (`deploy_overrides`), so nothing runs it before it's known as a view. The same
  name and body answers the view that's there; another body is a 409, and an environment has at
  most 8. It goes, values and all, on `DELETE`, with its environment, its service or a transfer,
  and with the prune a day after anyone last asked for it (a crashed caller's). Instances an
  earlier process left are removed on takeover (labelled `sh.roll.apps=<service>`, named
  `roll-apps-…`, of no live deployment). Its instances are the environment's: metered with it,
  asleep a minute after the last request. `api.rs::a_view_runs_its_deployment_on_its_own_values_shut_in`;
  on real Docker, `docker.rs::a_view_runs_on_a_network_of_its_own`.

## A project's preview domain

A project can have a domain of its own for its previews (Vercel's preview deployment suffix), so
a preview answers at `web-pr12.preview.acme.dev` and cookies on the team's domain and OAuth
redirect allowlists work: `POST /v1/apps/projects/{project}/preview-domain {hostname:
"*.preview.acme.dev"}` (the project's Settings → Environments, "A domain for previews"; `roll apps
preview-domain <service> --set '*.preview.acme.dev'`, then `--verify`, or `--remove`). It's a wildcard verified
as a custom domain is (the CNAME to its own target, `previews-<project>.<domain>`, or the
`_roll-challenge` TXT), one a project, and no other project's or service's domain. Each preview
environment answers to its `preview_host`, one DNS label unique in the project, which roll
previews sets on the `pv-` environment it makes; `host_target` maps `<label>.<base>` to it once
the domain is active, after any exact or wildcard custom domain. Any other label under it goes,
in process and with its Host as it came, to roll previews' router (`Apps::set_preview_router`,
which rolld fills: previews on roll's own runtime, from roll.toml's `[preview]`), so the wildcard
points at one place, roll apps' ingress; without the router it's a 404. Plain HTTP for now: a wildcard's
certificate needs DNS-01, which isn't issued here yet. Team access works there too: a signed-in
person's visit ticket may land on the environment's own label under the active preview domain
(never another label, nor another project's domain). The flow is
`a_preview_environment_answers_under_its_projects_preview_domain`, and the ticket's
`a_signed_in_person_gets_into_a_gated_environment`.

## A custom domain on another port

A custom domain can go to another port of the app than the service's own (Railway's target
port, Fly's services): an admin UI on 9000 beside the app on 8080, on `admin.example.com`
(Domains, an opened one's "The app's port", `PATCH …/domains/{host} {port}`, `roll apps domains
port admin.example.com 9000`). From the next deploy each instance publishes that port too, on
loopback as it does its own (`InstanceSpec::ports`; a sandbox's port bindings, the main one
labelled `sh.roll.apps.port` so it's never mistaken for another), and the proxy sends that host's
requests to the same instance there (`Inst::port_addr`). Until a deploy publishes it the host
answers 502 rather than the main port. The service's own names, health checks, wakes and
scaling stay on its port: a request to the other port wakes the instance as any does. A closed
environment's instances are reached through their sandbox's socket on their own port only (409).
The flow is `a_custom_domain_routes_once_its_dns_points_at_roll`.

## Deleting and restoring a service

A delete can be undone for 48 hours (Railway's). `DELETE …/services/{id}` (Settings → Delete,
`roll apps delete`) cancels the service's pending deploys, removes its instances and hides it:
its hostnames, custom domains and hooks answer nothing, every route of it is a 404, and no sweep
(schedules, prunes, domain checks, resume on a new owner) touches it. What it needs to come back
stays: its environments, volumes, images, backups, domains, links and their credentials, and its
name (creating another of that name says to restore it or delete it for good). The project's
Settings → Recently deleted lists it (`GET /v1/apps/services?deleted=true`,
`roll apps restore --list`); Restore (`POST …/services/{id}/restore`, `roll apps restore -s
<name>`) clears the mark, places its card on the canvas again and loads its environments' live
deployments as a new owner would (a token needs `deploy` for it: production runs again). Its activity says who deleted and restored it. A deleted
service's delete (Delete now) deletes it for good at once; otherwise the prune sweep does 48
hours after the delete, on its owner (a node takes the lease of one nobody holds): everything
the old delete removed goes then, its volume after a last backup kept a week. Its roll secrets
folders (`/services/<id>`) stay until then and go with it, as whoever deletes it for good or, for
the sweep, whoever deleted it ("roll secrets as the env store", "Deleting the service"). The flow
is `a_deleted_service_is_restored_or_goes_for_good`.

## Moving a service

`POST …/services/{id}/move {project}` (`roll apps move -s api --to beta`, `apps_move_service`;
Render's, Vercel's and Heroku's transfers) moves a service to another project of the same owner.
What only means something in its old project is refused first, each named in the 409: links
either way (their credentials were made for this project's consumer), routes either way (by name
in the old project), `roll://` references in its variables or Git login (the old project's
secrets), a private network and running sandboxes (on the old project's network), and routes in
the target project to a service of its name. Its environments' project secrets are named next: they
become the target project's of those names (or none), so the move goes ahead only with `{"secrets":
"switch"}`. Then, in one write (links checked again there), an incident its checks opened ends on
the old project's status page, its open alerts close there (their waiting escalations dropped: what's
still wrong opens again in the new project), what it used so far stays the old project's month (as when a service
is deleted, so moving never brings a spend down), it joins the new one, and its previews' hostnames
move to the target's preview domain (a label taken there is a 409); its canvas card and its home go
with it. Every live environment then redeploys its live deployment onto the new project's network
and rules (its signing rule, egress, spend limits) without holding later pushes; an environment
that didn't is in the answer's `failed`. A preview environment of it seeded with another
environment's data (a restore `from` it) is deleted instead: that data was for the old project's
preview of that name, and the new project's is another one. The old project's networks go once
nothing runs on them.
Its domains, variables, environments and history go with it. Link keys roll apps wrote in its
folders leave the old project first, as a transfer's do (below; a move with links is refused, so
these are only keys a refused delete left there before), as the mover; what stays is in the
answer's `left_out`, kept to be tried again as the mover (as a transfer's are, as its offerer).
Admin on the service, and admin on apps in the target project for a scoped token or a person's
session (a rule on the service's id alone would match it anywhere); another owner's project is a
403. `api.rs::a_service_moves_to_another_project`.

### Moving to another owner

`POST …/services/{id}/transfer {project}` (`roll apps transfer offer -s api --to prj_…`,
`apps_offer_transfer`; Heroku's `apps:transfer`, Vercel's and Railway's transfers) offers a service
to a project of another owner: a pending transfer for 7 days. The offer checks its own side only,
and is refused, each named, while it has routes to or from its project's other services, a private
network, running sandboxes, open preview environments (they're their pull requests', in its old
owner's repo), or tokens that name it by its id. Such a token's rule matches the service in
whatever project it's in, so it would still reach it at its new owner's: its owner revokes it, or
narrows it to the project, first. What would hold it in the target project (a route there to a
service of its name, a service of its name) isn't the offerer's to read: the accept checks it.

The target project's admin accepts it (`POST /v1/apps/transfers/{tid}/accept`, `roll apps transfer
accept`, or the project's settings in the dashboard, which say who offers it, what code it runs and
what it would get from the project; no MCP tool: taking a service in is a person's call). rolld's
gate reads the target project from the transfer, so a rule on the service, its old owner's, never
reaches the accept. Accepting checks both sides again (what holds it on its old owner's side is
only counted there, and tokens that name it by id too), then one write claims the transfer, pending
to accepted, so it happens once. That write checks what holds it once more (routes either way, a
private network, sandboxes, preview environments: one made since they were read is a 409, and
nothing moved), and in that same write:

- **It moves**, as a move does: `services.project` is the new project, which is what rolld's gate
  reads for every apps route (never a canvas card), so its old project's tokens and members lose it
  as its new one's gain it. An incident its checks opened ends on the old project's status page,
  and its open alerts close (their waiting escalations dropped, and the ones a silence held back):
  an alert is its project's to acknowledge and escalate, so what's still wrong opens again in the
  new one.
- **It lands stopped.** Every environment is paused, and nothing of a pause schedule resumes it.
  Its code is someone else's: none of it runs with the new project's secrets, on its network or on
  its bill until its new owner resumes an environment (`roll apps env -e production --resume`,
  `PUT … {paused: false}`), which loads its live deployment with the project's variables as they
  are then. A paused environment deploys nothing, from a push, a hook, a tag or a person.
- **Its link keys leave the old project's folders**, right after the write: the keys roll apps
  recorded writing for its links (`link_keys`: only the folder's own `no-inherit` keys linked to
  that resource, never a key a person put there) are deleted from each environment's
  `/services/<id>` with roll secrets' immediate retire (#2016), so the bucket, stream, queue and
  search credentials it issued for them end at once. Nothing reads them once the service has
  moved, and its new project's links write their own. They go **as whoever offered it**, at their
  rights now: the offer records them as roll secrets records a maker (`operator`, `usr_…`,
  `token:<id>`, from what rolld's gate put on the offer), and roll secrets'
  `delete_keys_as_maker` checks those rights at the delete and audits it as `apps:move:<id>`
  acting for them. The accepter is the other owner, whose token or session usually can't touch
  the old project; only if the offerer may not (their rights went since, or the environment asks
  for approval) is it tried as the accepter. An accept the write refuses (cancelled or expired
  meanwhile, a name or a route taken in the target, something new on the old side) deletes
  nothing, so the service keeps running on working credentials. A delete refused both ways never
  holds the transfer: the keys stay, `left_out` counts them, the old side's trail names them and
  why (`service.transfer_keys_left`), and they're kept (`left_link_keys`, with the offerer and
  the refusal) to be tried again as the offerer every hour by the prune sweep, and at the
  service's next move or delete. That record outlives the service's purge: it goes only once its
  keys are gone. Whoever may write that project can also delete them there. The old folder itself
  stays: it holds the variables the service moved there, the old owner's.
- **What was its old owner's is dropped**: links either way (their own credentials go to the
  revocation queue, their branches to the branch cleanup, both retried until done), `roll://`
  references, logins (Git, registry, roll's GitHub App), deploy hooks, the image tag it followed
  (`follow_tag`) and the repository tags it deployed, and a roll code repo as its source (it's an
  upload service until it's given one). A Git URL or an image stays its source, and the answer's
  `source` says which. A Git URL's branch is no longer followed (`dropped` names it): the
  repository is still its old owner's to push to, so no commit there is built and put live until
  its new owner gives an environment a branch (`roll apps env -e production --branch main`).
- **What its old owner removed stays removed.** The variables each deployment went live with
  (what a rollback restores) and a view's own values go: a rollback after a transfer runs the old
  image with the variables as they are now, as `keep_variables` does, and never brings back a
  value its old owner took out before offering it.
- **Every credential its old owner knows goes or is made anew**: protection bypass tokens, each
  private environment's access token, password, callers, sign-in provider and webhook URLs (the
  environment stays private, with no way in until it's given new ones), visitors' sessions,
  heartbeats (their ping tokens were shown once, to its old owner: add them again), and the tokens
  in its instances' addresses (runtime config, traces, the Next.js cache, OIDC).
- **Its custom domains go pending** under new tokens. Their CNAMEs still point at it from before,
  so a CNAME proves nothing here: each is active again only once its new token's TXT record
  (`_roll-challenge.<host>`) is in DNS, put there by whoever holds the name.

Then, before it answers, what follows the write: every stream of the service that was open ends
(log follows of its output, its requests, builds, jobs and runs, its change events, shells and
tunnels: opened by its old owner's people, they'd go on reading what it prints and who visits it;
none opens while the accept is being finished or for 30 seconds after it, a 503, so a request let
through as its old owner's just before the write opens nothing after);
queued and running deploys are cancelled; the instances that ran before the accept are stopped and
removed, with the old project's secrets they held, and the runtime is read again to see them gone;
a token made to name it by id after the accept looked is revoked; its card and home go to the new
project's canvas; its lines go to the new project's log drains at once. Each step can run again,
one try at a time for a service, and the transfer is settled only once all are done: an accept
that failed part-way answers an error, and accepting again finishes and answers what the first
would have (once it's settled, accepting again is a 409, as for any transfer that isn't pending).
The service's owner node finishes it too when it resumes the service after a crash, and resuming
an environment finishes it first: a 503 until every step is done, so nothing starts while a token
that named it is still live or its card is still the old project's. What ran before is stopped
once and those tokens are revoked once: what its new owner starts, and a token they make for it,
isn't touched by a later finish.

The answer names nothing of the old owner's: `dropped` counts its links and names what was the
service's own, `left_out` names the `roll://` variables (the service's own names) and counts the
link keys left in the old project's folders and the old project's secrets (never copied across owners: its environments get the new project's),
`domains` are the ones to prove again, `paused` its environments. Names stay on the old side:
`service.transferred_out` in the old project's trail has them, `service.transferred` on the
service (its new owner's from here) hasn't. Both are written in the accept's write.

Its variables, environments, deployments and their images, volumes, backups, stored logs, form
submissions and audit history move along with it: offer a service only with data its new owner
may read. `GET /v1/apps/projects/{project}/transfers` lists a project's transfers both ways.
Either side cancels a pending one (`…/cancel`: the offerer, or the target declining). The flow is
`a_service_is_transferred_to_another_owner_who_accepts_it`.

## Duplicating a service

Settings' "Duplicate it" (Railway's; `roll apps duplicate <name>`) makes a new service in the project,
beside the original on the
canvas, with its source, build and run settings, links, and production's own variables (a
reference's template as written). It's made with the calls a person can make, so it copies only
what that person can read: sealed variables are never shown again, so they're named for the copy
to set, and other environments, domains and a registry login stay with the original. A repo or
image copy deploys at once, as any new one does. What's copied is
`components/resource/service/settings-save.test.ts` and `settings_through_the_cli`.

## A service and its database

Railway's and Render's templates make an app and its database together. roll does it without a
template: the plan reads what the code talks to (`Plan.uses`, from the root's manifests: `pg`,
`psycopg`, `pgx`, `sqlx` with `postgres`, `org.postgresql`, and `redis`, `ioredis`, `sidekiq`,
`go-redis`… in package.json, requirements.txt, pyproject.toml, Pipfile, Gemfile, go.mod,
Cargo.toml/Cargo.lock, composer.json and Maven/Gradle files; only `dependencies` in
package.json, since a dev dependency is usually a test's), with the reason in the notes. New
service ticks the project's one database of that kind, or a New Postgres/New Redis chip when the
project has none (with two or more, the user picks), and stops guessing once the user touches a
chip. On Deploy the sheet makes each new database in its product (`roll db`, `roll redis`),
places it beside the service on the canvas, and creates the service linked to it, so
`DATABASE_URL`/`REDIS_URL` are in the first deploy. A database made before a failed create stays
in the project, and a retry links it rather than making another. The first `roll up` in a
directory prints the same finding with the two commands that do it, or on a terminal asks what
New service asks (`fly launch`'s, `railway add`'s questions), all before its first upload: the
project (an existing one's name, or a new one), whether to make and link each database the code
uses (then its URL is in the first deploy), whether to set the local `.env`'s variables (never
uploaded; names that read as secrets, and URLs with a password in them, sealed; what a link or
roll sets, like `DATABASE_URL` and `PORT`, left out and said), and each name `.env.example` lists that's still
missing. Without a terminal (CI, a script) it asks nothing and does what it always did.

## The data rolled back with the code

Heroku Postgres' rollback, Render's and Railway's point-in-time restores, with the code:
`roll apps rollback --data` (`POST …/rollback {data: true}`; "The data too" when rolling back in the
dashboard) rewinds the environment's linked roll Postgres and Redis too.

- **Restore points.** Before a deployment's pre-deploy command runs (`deploy.rs`, the step before
  `pre_deploy`), each roll Postgres and Redis the environment links is asked where it is, all at
  once: a Postgres branch's WAL position (`pg_current_wal_lsn()` from a running compute as the
  project's superuser through `SqlAs::Internal`, else where its WAL in object storage ends) and
  timeline; a Redis' time now (roll Redis restores to a second). An environment with data of its
  own records its own branches. Nothing is copied, at most a round trip each. A point that can't
  be read is kept with why, the deploy goes on, and a rollback to before it says that database
  can't be rewound to that deployment. They're kept with the deployment (`restore_points` on its
  GET, its log says each) and go when the service does.
- **Which points.** A rollback to deployment A goes back to the restore points of the first
  deployment after A that recorded them: the data before anything after A could change it (a
  failed deploy's migration included).
- **Checked first.** Before anything changes, every database must be rewindable (recorded, still
  linked, inside its product's history window) and the caller must be allowed each product's
  restore route: roll-access decides it as it would the caller's own request
  (`Access::acting_may`: the catalogue's row for the route, the caller's grant or session now).
  The restore routes are `delete` on the database (a rewind drops what came since), so a rule
  that only writes doesn't reach them. A database another environment or service uses too (its
  main branch, linked by one without data of its own; previews aside) can't be rewound: the 409
  names who, since rewinding it would rewind their data and stop none of their writers. Give the
  environment data of its own (`data: "branch"`) first. Otherwise it's refused (403 naming what the caller lacks,
  409 naming what can't be rewound), as it is while a deploy would stop on the environment's
  variables as they are (409: a link that can't be read), and `dry_run: true` lists the same without asking: each
  database, the time it goes back to, whether the caller may. A preview's data is roll previews'
  (400), and one never live has no data of its time (400).
- **The steps**, each kept before the next (`data_rollbacks`) and each in the audit log
  (`audit.data_rollback.started`, `.maintenance`, `.rewound` per database with what keeps its
  state, `.deploying`, then `.done` or `.failed`):
  1. Nothing of the environment's writes to its databases, as a data copy's cutover stops it:
     maintenance on ("Maintenance and draining"), paused (its instances scaled to zero: workers,
     in-process jobs, callers on its private network) and its schedules off. What it stopped is
     kept in its record before any of it is, so a resumed one puts back exactly that; one in
     maintenance already keeps its note, and is left so.
  2. Each database is rewound through its own product's restore route, as the caller: through
     rolld's gate with `ActAsPerson` or `ActAs` (`secrets::Api::post_as`), never roll apps'
     rights, so the product audits it as them (a request that is neither a person's, a token's
     nor the operator's is refused). Each call is waited for 20 minutes at most: past that the
     rollback fails, and the call may still finish. roll Postgres keeps what the branch held as a
     branch (`before-<rollback>`), roll Redis as an archive to branch from
     (`<database>.before-<rollback>`).
  3. The image is rolled back as any rollback is: a new deployment that goes live through
     `Store::switch_active`, with the variables as they were (or `keep_variables`), within 30
     minutes of its being made. The
     environment is resumed first (a paused one deploys nothing) on the image it rolls back to,
     so the code the data was rewound from never starts again.
  4. Once it's live, what it stopped starts again: maintenance lifted, its schedules on.
- **A crash midway** resumes on the service's owner from the last kept step: when a node takes
  the service (`resume_service`), and from the keeper, which gives a service with an unfinished
  one an owner and drives it there. A rewind that may have run before the crash is asked again:
  the same point twice leaves the same data. Each backup's name (`before-<rollback>`) is kept in
  the record before its product is first asked (`backup_name` on Postgres' restore, `archive` on
  Redis'), and a product asked again with a name it made keeps that first backup, the only copy of
  what came since, rather than making another of already-rewound data. Ownership is checked again
  before each database. A rollback deployment a
  crash left made is found again, never made twice. One at a time per environment (409 `stale`).
- **Nothing else deploys meanwhile.** Until it's done or failed, every new deploy of the
  environment is refused with 409 (a push, auto-deploy, a landing, a person's or the API's:
  `Store::queue_deployment`, which every deployment is made through; only its own image's
  rollback is let through), and so are resuming it and turning its schedules on.
- **A failure** ends it as `failed`, in the log and the audit log. Before any database was
  rewound, what it stopped starts again; after, it stays stopped (in maintenance, paused, its
  schedules off), since the live code would meet data from before it: a person ends it (`roll
  apps env --serve` and `--resume`, `scheduled: true`) or rolls back again. `GET …/data-rollback` (`apps_data_rollback`) shows where it is.
- `api.rs::a_rollback_with_its_data_rewinds_each_database_as_the_caller` (fake link providers).

## Moving a database's data in

Heroku's `pg:copy`, Fly's `fly pg import` and Render's restore from a dump, for moving in:
`roll apps data copy -s api --from-var OLD_DATABASE_URL` (`POST …/environments/{env}/data/copy`)
copies a Postgres database somewhere else into the database the service is linked to. A
`redis://` or `rediss://` source is copied into the roll Redis it's linked to instead ("A
Redis' keys", below): the source's URL says which.

- **Where it runs.** One-off containers of the official `postgres` image (its client tools, at
  the linked database's major version; 18 when the product doesn't say) on the environment's
  network, 1 vCPU and 1 GiB, metered to the service as a job is. The image is pinned by digest,
  the one roll Postgres' computes run (`pg_control::config::IMAGES`), never a tag that moves:
  what a source's dump is run through is the tools roll checked. The first container looks (the
  target's tables, the source's extensions); the second pipes `pg_dump --no-owner --no-acl
  --no-subscriptions` into `psql`: the rows never touch a fleet node's disk. It is
  a job (`job_…`): `roll apps jobs` lists it, its output is the job's log (the dashboard's Jobs open it),
  and canceling the job cancels it. One runs at a time in an environment, for 12 hours at most;
  a second is refused before anything is made for it.
- **The source's URL** is never an argument. `--from-var NAME` names a variable of the
  environment that holds it (one `roll apps vars --from-file` set, sealed by its name),
  `--from-secret roll://production/OLD_DATABASE_URL` a key in roll secrets,
  read once as whoever asks (roll secrets' `use_once`, the use `apps.datacopy`; never a
  sensitive key, which no person's request reads), and `--from-url`
  reads it from stdin and keeps it as a sealed variable first (`--from-var`'s name, or
  `OLD_DATABASE_URL`). It reaches the container as variables only, and the tools read it from
  their environment (`PGHOST`, `PGPASSWORD`…): it is in no command line, in no record of the job
  and in no error. The job's log has both sides' passwords taken out, whatever a tool prints;
  `psql`'s and `pg_dump`'s own errors do name the host they couldn't reach. Only `sslmode`,
  `channel_binding` and `options` are taken from the URL's parameters; another one (`host`,
  `hostaddr`, a file) is refused by its name.
- **The target** is the linked database, signed in to as a role made for this copy (roll secrets'
  Postgres provider: `CREATE ROLE … VALID UNTIL`, write on the data, create in `public` and in
  the database), never the database's own password.
  - **Who owns what it made.** The role is dropped when the copy ends, and what it made (tables,
    functions, schemas) is given first to the database's owner role, `roll_owner`: no superuser,
    no login, the role SQL that may write runs as a member of. Never to the project's superuser
    `roll`: a dump holds whatever its source's server said, and a `SECURITY DEFINER` function
    owned by a superuser would be a superuser's rights for every role that may call it. A
    function the source had still runs as its owner, which is now `roll_owner`: it reads and
    changes what the owner of the copied tables may, as it did for its owner on the source.
    Only the role is made for this: the database's own owner and a writer's drop guard are left
    as they were.
  - **Who can change it afterwards.** The link's own `DATABASE_URL` signs in as the database's
    owner role (the main branch's, no superuser), and the copy's end makes it a member of
    `roll_owner`, as a writer's query does: right after the copy, with no deploy in between, its
    migrations `ALTER TABLE` and `CREATE INDEX` on what was moved in. An app that signs in as a
    role of its own instead (roll secrets' managed `role_url`, in a variable of the environment
    that points at this database) is made a member too, if that role already writes all the
    database's data and is nothing more (no superuser, no `CREATEROLE`…). A role that only reads
    is never made one. A managed role made later (a rotation's) isn't a member until roll
    secrets grants it.
  - **roll's own SQL.** Making the role, the extensions and the end run as the project's
    superuser through pg-control's internal path (`SqlAs::Internal`), never the SQL console's
    route: the session resolves only the catalog's names from the moment it connects (the
    database's owner may set its `search_path`), and fires no trigger of the owner's
    (`session_replication_role = replica`).
  - **A copy that doesn't end normally.** The role is named and recorded (`copy_logins`: the
    database and the role's name, never its password) before it's made, and forgotten once it's
    dropped; dropping one that was never made, or whose database is gone, counts as done.
    A rolld that restarts or stops mid-copy leaves the record: whoever has the service next (the
    same node again, or the one that takes it over) fails the job and drops the role, and a
    drop that fails is tried again each minute. `VALID UNTIL` only stops the role's logins (a
    little after the copy's 12 hours); it's the record that gets the role dropped.
  - An environment with data of its own (`data: "branch"`) takes its branch, with the branch's
    own role (it owns that database, and is no superuser). With several Postgres links,
    `--link <database>` says which.
- **Extensions** aren't restored from the dump: `CREATE EXTENSION` needs the database's owner for
  one that isn't trusted (`pg_stat_statements`), and fails on one that's already there (its
  `COMMENT ON EXTENSION` isn't the copy's role's to write). The dump is taken without them
  (`--exclude-extension '*'`; with the tools of a Postgres 16, `--extension plpgsql`, which
  writes none either). Instead the look reads the source's `pg_extension`, and before the
  restore roll Postgres makes each one the source uses as the project's owner, in the schema it
  has on the source, if the compute has it (`pg_available_extensions`); the job's log names
  them (`the source's extensions, made first: citext, pgcrypto`). They stay if the copy then
  fails.
  - One the compute doesn't have (PostGIS or pgvector on the stock image) refuses the copy by
    its name before anything is copied, exit code 69: drop it on the source, or copy without it.
  - An extension's script runs as the superuser with only its schema (and `pg_temp`) on the
    `search_path`, and `public`, or a schema that's there already, is the app's to write: a
    function or an operator of the app's there could stand in for one the script calls. So one
    is made only while its schema holds no routine, operator or type (an enum, a domain, a
    table's row type and an array don't count) that is neither a superuser's nor an
    extension's, checked under a lock that keeps new ones out until it's made. Otherwise the
    copy is refused by the extension's name, exit code 69: make the extension yourself first
    (the SQL editor, `roll db sql`), or move those objects to another schema. One that's there
    already is left as it is. Making it in a schema of roll's own and moving it after would need no check,
    but PostGIS and TimescaleDB can't be moved.
  - One in a schema of its own (Supabase's `extensions`, Heroku's `heroku_ext`) is made with
    that schema, and the dump leaves the schema out (`--exclude-schema`). One in a schema it
    shares with the source's own tables or functions (other than `public`) refuses the copy:
    the dump would make that schema only after the extension needs it. `ALTER EXTENSION … SET
    SCHEMA public` on the source first.
  - A branch's copy (`data: "branch"`) has no owner to ask: the branch's role makes them itself,
    which works for trusted ones.
  - The names are the source server's words: one that isn't letters, digits, `_` or `-` refuses
    the copy, and none is ever shown or run unchecked.
- **One transaction.** The restore is `BEGIN` … `COMMIT`, and `COMMIT` is only sent once `pg_dump`
  ended well. A copy that fails (a statement the target refuses, a source that goes away, a
  cancel) leaves the target's tables as they were, so it can be run again.
  - That guarantee covers failures, not a source server that lies. `pg_dump` writes the
    definitions the server gives it (a view's, a function's, a default's) as they come, so a
    hostile server can put a `COMMIT;` into one and end the transaction early, or any other SQL
    the copy's role may run. Copy from a database you trust. What a hostile one can do is bounded
    by the copy's role (the linked database's data and schema, nothing of the server's), and
    what it leaves behind is `roll_owner`'s, never a superuser's.
  - It can't run `psql` meta-commands (`\!`, `\copy … program`): `pg_dump --restrict-key` wraps the
    dump in `\restrict <key>` … `\unrestrict <key>` with a key made in the container, and `psql`
    refuses every other backslash command in between. The pinned images have it (16.10, 17.6 and
    18 on); a tools image without it refuses the copy (exit code 70).
- **Refused.**
  - A target that isn't empty, unless `--into-existing` (`into_existing`). The check runs in the
    container with the copy's own login and counts tables (ordinary and partitioned) in every
    schema but Postgres' own (`pg_catalog`, `information_schema`, `pg_toast`, `pg_temp`), an
    extension's tables not counted. The job fails with exit code 64 and says how many it found.
    With `--into-existing`, a name the dump also makes fails the copy, and nothing is changed.
  - A source that is a roll database of another project, unless the caller may read it (`read` on
    that database; the operator always may). A person's token acts within their session, so both
    are asked: the token's rules and the session's it acts within. One of the same project is
    fine, and is reached as a link reaches it. Which roll database a URL means is read as roll
    Postgres' proxy reads it (the last endpoint `options` names, `--endpoint=` and `-c
    endpoint=` too, before the host's), so the check and the connection never differ. The
    source can't be the database it would copy into.
  - A source at a private address (a 400 with none of the URL in it), as for any URL a tenant
    chose: an address written out is checked as written, a name is
    resolved by rolld, and the tools then dial the address rolld checked (`PGHOSTADDR`), so the
    name can't answer differently inside the network. The operator's `ROLL_APPS_ALLOW_PRIVATE`
    allows private ones (local development).
  - A preview environment (its data is roll previews' branch), a closed environment (`egress
    roll`: nothing in it reaches a database outside roll), one that's paused, capped, or has
    nothing deployed yet (the container runs on the live deployment's network).
- **What it prints.** A line a table as its rows land (`public.users: 48211 rows`, the count
  `COPY` answered), then the totals from rolld: `copied 12 tables, 913004 rows in 41.7 s`. The
  CLI exits as the copy did: 0, 64 for a target that isn't empty, 65 and 66 when the target or
  the source couldn't be reached, 67 when the target refused a statement, 68 when reading the
  source stopped, 69 for an extension of the source's that can't be made in the target, 70 for
  tools without `--restrict-key`.
- **Permissions.** `deploy` on production, `write` on another environment, as a deploy there is;
  reading the job's log is `reveal`, as any job's. Starting one is `audit.data.copy_started`
  (the variable's or the reference's name, never a URL). There is no MCP tool: which source to
  copy into which database, and when, is a person's call.
- **What it doesn't do.** `pg_dump` reads servers as old as 9.2, but not one newer than the
  tools' image. An extension the source uses must be one roll Postgres has, or the copy is
  refused naming it (above). Subscriptions and publications aren't copied (a subscription would
  start replicating from the old database's publisher; a publication for all tables is a
  superuser's to make). A transaction pooler in front of the source (PgBouncer in transaction mode) breaks
  `pg_dump`: use the database's direct URL. Volume copies come later.

### A Redis' keys

Upstash's migration and Redis Cloud's replica import, for moving in: `roll apps data copy -s
worker --from-var OLD_REDIS_URL` with a `redis://` or `rediss://` URL copies every key of a Redis
somewhere else (Heroku Redis, Upstash, Render Key Value, ElastiCache through a public endpoint)
into the roll Redis the service is linked to. Sidekiq's scheduled and retry sets live there, so a
move that leaves them behind loses jobs.

- **Where it runs.** A one-off container of the official `python` image (pinned by digest) on
  the environment's network, 1 vCPU and 1 GiB, metered and listed as a job (`job_…`), as the
  Postgres copy's are, one copy at a time in an environment (of either kind). The tool speaks
  the Redis protocol itself with Python's standard library (sockets and TLS): `SCAN` the source,
  `PTTL` and `DUMP` each key, `RESTORE` it in the target with what's left of its time to live, a
  page of keys at a time, pipelined, one key's bytes held at a time. A key that expires or is
  deleted between the `SCAN` and its `DUMP` is counted, not copied. Every two seconds a line says
  how far it got (`48000 of 120000 keys`, the total the source's `DBSIZE` said), then rolld's
  totals: `copied 120000 keys (812.4 MiB) in 41.7 s`.
- **The source's URL** is read as for Postgres (`--from-var`, `--from-secret`, `--from-url`) and
  reaches the container as variables only: never a command line, the job's record, the log or an
  error, and the job's log has both sides' passwords taken out. `AUTH` with the URL's password
  (and its user, when it's another than `default`), `SELECT` with its path's number. Only
  `ssl_cert_reqs` (`none` or `required`) is taken from its parameters: Heroku Redis signs its own
  certificates, so its `rediss://` URL needs `?ssl_cert_reqs=none`; every other TLS source's
  certificate is checked against the image's roots for the URL's name. Another parameter is
  refused by its name.
- **The target** is the link's own `REDIS_URL` (the environment's branch of it with data of its
  own; with several Redis links, `--link <database>` says which). roll Redis' `RESTORE` reads
  `DUMP`s up to RDB version 15: any Redis 7 or 8's.
- **Refused.**
  - A target that has keys, unless `--into-existing`: the tool's `DBSIZE` on the target, before
    anything is read from the source; the job fails with exit code 64 and says how many it found.
    With `--into-existing` a key the target already has is kept as it is and counted (`RESTORE`
    without `REPLACE`): nothing of the target's is ever overwritten.
  - A source at a private address, as for Postgres: the name is resolved by rolld and the tool
    dials the address rolld checked, keeping the name for TLS (the operator's
    `ROLL_APPS_ALLOW_PRIVATE` allows them). The source can't be the Redis it would copy into.
  - What a source sends is read against a bound: a key's `DUMP` of more than 256 MiB, a name
    over 1 MiB, or more than 64 GiB from the source in all stops the copy (exit code 71), and so
    does a reply the tool doesn't read. What a server says is shown as 200 printable characters
    at most, after words of the tool's own; no key's name is ever printed.
  - The same environments as Postgres': a preview, a closed one, one that's paused, capped or
    has nothing deployed yet.
- **Not one transaction.** Redis has none across keys: a copy that fails leaves the keys it
  copied, and says so. Run it again with `--into-existing` to go on: what's there is kept, the
  rest is copied. Exit codes: 0, 64 for a target with keys, 65 when the target couldn't be
  reached or signed in to, 66 the source, 67 when the target refused a key or stopped answering,
  68 when reading the source stopped (a source that refuses `DUMP` too), 71 past a bound.
- **Permissions** are the Postgres copy's (`deploy` on production, `write` elsewhere;
  `audit.data.copy_started`). `api.rs::a_data_copy_of_a_redis_restores_its_keys_into_the_linked_redis`,
  and on real Docker between two `redis:7` servers, a 2 MiB value, a time to live and a name that
  isn't text among them, `docker.rs::a_data_copy_moves_keys_between_two_redis_servers_on_docker`.
- **What it doesn't do.** An uploaded RDB file isn't taken: the source has to be reachable. A
  source that refuses `DUMP` (some hosted Redis-compatible services) can't be copied this way.
  Keys of a Redis Cluster's other shards aren't read: point it at each primary in turn, with
  `--into-existing` after the first. Writes on the source while it runs may or may not be
  copied, as `SCAN` promises: stop the old app's writers first.

### Following the source until a cutover

A copy is one dump, so the old database takes no writes for as long as it runs: an hour for 50
GB. Neon's logical-replication import, Heroku's follower-then-promote and AWS DMS do it with
minutes of downtime instead, and so does `roll apps data copy --follow` (`follow: true`): the
copy as above, then the target keeps taking the source's changes until a cutover
(`--cutover <copy>`) moves the environment onto it.

- **Lined up.** The copy makes a publication for all tables on the source (`roll_copy_<id>`;
  `--publication NAME` takes one of the source's own instead, when its role may not make one),
  then a logical replication slot of the same name with its snapshot exported, over a
  replication connection it keeps open while `pg_dump --snapshot` reads at that snapshot. After
  the restore, the target subscribes on that slot copying no rows (`copy_data = false`): every
  change is in the dump or in the stream, never both, never neither. The job ends `succeeded`
  with a line that says it follows; the follow itself is `GET …/data/copy/{copy}` (`roll apps
  data copy --status <copy>`): its state and how far behind the target is, as the target's
  subscription reads it (what it received, what it applied, the bytes between, its apply
  errors). The environment's log says when the subscription stops receiving changes, and once an
  hour how far behind it is.
- **Refused** (exit code 71), with what to change:
  - a source whose `wal_level` isn't `logical`: on RDS the parameter group's
    `rds.logical_replication = 1` (Aurora: the cluster's), on Neon the project's logical
    replication setting, on Cloud SQL the `cloudsql.logical_decoding` flag, Supabase's projects
    have it (through their direct connection, not the pooler), and elsewhere `ALTER SYSTEM SET
    wal_level = logical` and a restart. Heroku Postgres doesn't replicate to a server outside
    Heroku at all: copy once there, with the old app in maintenance.
  - a source older than Postgres 10, which has no logical replication.
  - a table with no primary key or replica identity, named (three at most): under a publication
    for all tables, an `UPDATE` or `DELETE` on one fails on the source. Give it a primary key, or
    `ALTER TABLE … REPLICA IDENTITY FULL`. Not checked for a publication of your own.
  - a role that may not make the publication (it's a superuser's, `rds_superuser`'s on RDS): the
    copy says the one command to run there as one (`CREATE PUBLICATION roll_copy FOR ALL
    TABLES`), then `--publication roll_copy`. A role without `REPLICATION` (`rds_replication` on
    RDS), or a server with no free slot, can't make the slot.
  - an environment with data of its own (a follow copies into the linked database itself), and a
    second copy in an environment where one follows (409 `limit_reached`).
- **The subscription is roll's.** It's made as the target's superuser through pg-control's
  internal path (`SqlAs::Internal`, starting with `NO_TRIGGERS`), never the app's role: its
  `CONNECTION` holds the source's password, which `pg_subscription.subconninfo` keeps where only
  a superuser may read it (checked on 16, 17 and 18), and only its owner may alter or drop it.
  The session that makes it logs no statement (an error's neither) and `pg_stat_statements`
  keeps none of it; the connection string is an escape string, so it reads the same whatever
  `standard_conforming_strings` the database's owner set. It applies as each table's owner
  (`run_as_owner = false`, which 16 brought), so a trigger the owner set `ENABLE ALWAYS` runs
  with the owner's rights. The target must be Postgres 18 or later: applying as each table's
  owner makes a catalog's owner the bootstrap superuser, and on 16 and 17 a source that publishes
  a table it calls `pg_catalog.pg_authid` would have the subscription write the target's real one
  (18 refuses a catalog when the subscription is made). So the subscription is made disabled, and
  dropped (the copy failing with exit code 71) if any table it took is a system one or isn't owned
  by the roles that own the app's tables; only then is it enabled, and roll never refreshes its
  publication. A follow into 16 or 17 is refused the same way: copy once instead. The target's compute has no route out (docs/cloud/README.md,
  "Postgres computes' networks"): it dials the source through a relay roll Postgres makes for this
  subscription alone, which forwards to the address the copy checked (`hostaddr`, the same SSRF
  guard) and nowhere else, and goes when the subscription does. While the subscription's worker
  isn't running, the minute's pass opens its relay again (made anew if it's gone) and, if it came
  back at another address (a relay keeps its address across restarts, but one made anew may not),
  points the
  subscription at it (`ALTER SUBSCRIPTION … CONNECTION`, as quietly as it was made), saying so in
  the environment's log. A source named by a host name
  over TLS is checked and named as that host, `verify-ca` and `verify-full` against the server's
  own roots (`sslrootcert=system`). A source on the host's loopback can't be followed (local
  development: use an address a container reaches).
- **The subscription always dials over TLS.** A URL with no `sslmode`, or `prefer` or `allow`
  (which fall back to plain text), is dialed with `sslmode=require`; `sslmode=disable` is refused
  before the copy starts (the source's data and password would cross the internet in the clear);
  `require`, `verify-ca` and `verify-full` are kept as given, and `channel_binding` is libpq's
  default (`prefer`) unless the URL sets it. `require` stops an eavesdropper but not an active man
  in the middle, unless the source does SCRAM channel binding (`channel_binding=require` makes
  sure) or the URL asks for `sslmode=verify-full`. `verify-full` isn't the default because
  `sslrootcert` can only be `system` (the server's own roots, no file of yours on it): a source
  whose certificate comes from a private CA (RDS, Supabase, Heroku) couldn't be followed at all.
  The copy itself (`pg_dump`) uses the URL's `sslmode` as given.
- **Nothing is left on the source.** What a follow makes is recorded before it's made
  (`copy_follows`, the source's URL sealed). A copy that fails after the slot was made, a cancel,
  a cutover and a process that stopped mid-copy all end the same way: the target's subscription
  dropped without touching the source (disabled, its slot let go, dropped: this works with the
  source gone), then the source's slot (its sender ended first) and the publication the copy
  made, from a container on the environment's network as the copy's own (this works with the
  target gone). A side that couldn't be dropped is tried again every 10 minutes, and the follow
  names the SQL to run on the source yourself meanwhile (`said`). A follow nobody cuts over is
  abandoned after 7 days: a `data.copy_expiring` event (notified by default) and a line in the
  environment's log a day before, then it's ended. A slot that still can't be dropped after
  three tries (about 20 minutes) is a `data.copy_slot_left` event (notified by default) with the
  SQL to run on the source. The service, or the environment, isn't deleted while a follow in it
  isn't ended (409 naming it): only its environment reaches the source to drop the slot. One
  whose source is gone for good, left with only its slot to drop, is forgotten with
  `roll apps data copy --cancel <copy> --forget` (`?forget=1`), which answers the SQL to run there
  should it come back.
- **The cutover** (`POST …/data/copy/{copy}/cutover`, `roll apps data copy --cutover <copy>
  [--timeout SECONDS]`) answers each step's outcome, in order, and stops at the first that fails:
  1. `maintenance`: nothing of the environment's writes to the source any more. A web service's
     maintenance goes on (roll's 503 on its public names); its instances are scaled to zero
     (paused), as a worker's or a cron's are, so in-process jobs and callers on its private
     network stop too; and its schedules (a cron's, `run.schedules`) are paused. One already in
     maintenance or paused stays so afterwards.
  2. `caught_up`: the source's current position read, then waited for (60 s, `timeout_s` up to
     600) until the slot has confirmed it: the target has every change made before the source
     stopped taking writes.
  3. `sequences`: each sequence the source used set to its `last_value` in the target (logical
     replication carries rows, not sequences).
  4. `source_quiet`: the source's next transaction id and position read again. If a transaction
     started there since `caught_up` (or, when one was running as `caught_up` began, the
     position moved), something still writes to it, and what it writes from here would be lost:
     the cutover stops and puts the environment back. The server's own WAL (a checkpoint, the
     standby snapshot the background writer logs about 10 s after the last write) takes no
     transaction id, so it doesn't stop a cutover.
  5. `ended`: the subscription, slot and publication dropped, as above.
  6. `redeployed`: the environment's own variable named as the link's URL (`DATABASE_URL`, or
     with the link's prefix), which pointed at the old database, removed (unless it's this
     database already), then redeployed and followed until it's live. Before it resumes, what the
     paused environment starts with is made again and its stopped instances go, since both have
     the old database's URL and nothing copies from there any more. If another link can't be read
     by then, it stays paused.
  7. `serving`: what the cutover stopped starts again (schedules on, maintenance lifted).

  It's refused (409, nothing stopped) while a deploy would stop: another link that can't be read,
  a `roll://` reference that doesn't resolve.
  A failure before `ended` puts the environment back (`put_back`) and the copy follows again;
  from `ended` on, maintenance stays on until it's lifted by hand (`roll apps env --serve`).
  Each cutover is named in the follow's record, with what it's about to stop written there before
  it stops it, and every step is a compare-and-swap on that name: a cutover that lost the follow
  (another process took it over) puts back nothing that's now another cutover's. When the process
  running a cutover stops, the minute's pass on the service's owner finishes it from the record:
  before `ended`, what it stopped is put back and the copy follows again; after, it drops what's
  left, then redeploys and serves the environment as steps 6 and 7 would. Either is a
  `data.copy_cutover_recovered` event in the timeline
  (`api.rs::a_copy_that_follows_its_source_is_cut_over_step_by_step_and_a_cancel_drops_its_slot`). The
  cutover only stops what this environment writes: another app writing to the source (the old
  platform's, a worker elsewhere) must be stopped first, or `caught_up` waits on it and
  `source_quiet` refuses. It's
  `deploy` (it redeploys production), the cancel `deploy` on production and `write` elsewhere (as starting a copy is), the status `read`; both are audited
  (`audit.data.copy_cutover` with each step's outcome, `audit.data.copy_canceled`). There's no
  MCP tool: when to move production onto another database is a person's call.
- **Canceling** (`DELETE …/data/copy/{copy}`, `--cancel <copy>`) ends the follow as above and
  answers each side's outcome. A copy still copying is canceled as its job is, and its end drops
  what it made. The rows already copied stay.
- **What it doesn't do.** Logical replication carries rows, not schema: a migration on the
  source while it's followed stops the subscription (the environment's log says so) until the
  target has the same change. Large objects aren't replicated, nor are unlogged tables.

## Deploy hooks

An environment can have a deploy hook (Render's): a secret URL that deploys it with no API
token, for CI or a registry's webhook (`POST …/hook`, "Deploy address" in Settings,
`roll apps hook`). Only the token's hash is kept, and a new one replaces the old. A POST to it
deploys the service's own source as a manual deploy would (actor `deploy hook`, and an
`audit.hook.deployed` entry with the caller's address, since the API's gate never sees it); for an image
service, `?image=` may name another tag or digest of the same repository
(`docker.io/library/nginx` stays nginx), never another image, so a leaked URL can only redeploy
what the service already runs. Any token that isn't the live hook's is the same 404. The token
is `rlk_`, 34 base32 characters and a CRC-32, as roll's other secrets, so secret scanning can
find a leaked URL. Making or removing one is admin in roll MCP's catalogue: it's a standing
credential. rolld's gate lets `/v1/apps/hooks` through to the hook's own check (its `RULES`);
access lines log the route pattern, never the token; it runs on the service's owner.

A Git URL service's hook is also its repository's push webhook (Render's and Railway's
"deploy on push" for a repo roll has no app on). Only a push counts: the platform's event header
(`X-GitHub-Event: push`, `X-Gitlab-Event: Push Hook`, Bitbucket's `X-Event-Key: repo:push`)
names it, a tag push, another event or a body that isn't a push is `{ ignored }`, an empty body is
a plain deploy, and GitHub's default form encoding (`payload=`) is read as its JSON is. An
environment that follows no branch deploys no push. GitHub's, GitLab's or Bitbucket's push posted to
the URL deploys the pushed commit at once to every environment that follows the pushed branch
(one repository webhook for all of them, as Render's and Railway's: a push to `develop` posted to
production's hook deploys staging when staging follows `develop`), once the repository's refs
(`ls-refs`) say the branch is at that commit now, with the commit's subject as the deploy's
message. The message is the commit's own, read from the repository (the body's only when that
read fails), so `[skip ci]` is the author's and a body can't drop it; the refs are read once and
roll.toml once per commit, whatever number of environments follow. Each environment's own pause,
rollback hold, skip tag and watch paths apply; the answer is the hook's own environment's deploy
when it made one, and a deploy that failed with none made is the answer's error (the platform
shows a failed delivery). The body alone never names what deploys: a leaked URL can't put an old commit, or a
fork's (which GitHub serves through the parent's URL), live, and a delivery a newer push overtook
is ignored. Each branch a Bitbucket push moved counts. It's keyed by the commit, as the five-minute watch's deploy is,
so a redelivery or the watch makes no second deploy. A branch no environment follows (without
roll previews on the node), a deleted branch, a `[skip ci]` commit and GitHub's ping are 200
`{ ignored }`. The URL's token is the secret
(GitHub's webhook signature isn't needed on top), and Settings says what it's for beside it.

A push to a branch none of the service's environments follows is roll previews' when it's on the
node (`Apps::set_git_pushes`, `integrations::GitPush`): previews makes that branch's `pv-…`
environment from its project's rules (or moves it to the new commit, or tears it down for a
deleted branch), deploying it with `{ revision }` and branched links as it does a roll code
change's. Before anything is handed on, the repository's refs (`ls-refs`) must agree: the pushed
commit is where the branch is now, and a deleted branch is one it no longer has, so a body posted
to a leaked hook URL can't name another commit, and pushes come only from the repository's
writers (a fork can't push to it). The hook answers `{ ignored }` either way.

Pull requests reach roll previews the same way (`GitPush::pull`, a `GitPull`): GitHub's
`pull_request` events (opened, synchronize, reopened, closed) and GitLab's `Merge Request Hook`
(open, update, reopen, close, merge) posted to the hook carry the number, the title (untrusted
text, at most 200 characters), the page (made from the service's own URL, never the event's link)
whether it's a fork's (the head repository's id against the base's), and who opened it (GitHub's
`pull_request.user.login`; GitLab's `user.username` only when that actor is the opener,
`author_id`, since GitLab names whoever acted, so none on another person's push to it: untrusted
text, at most 100 characters, for roll previews' `skip_authors` like `*[bot]`, never for trust).
Every push handed on, a branch's or a pull request's, also says who pushed or acted (`pusher`:
GitHub's and Gitea's `sender.login`, GitLab's `user_username` or `user.username`, Bitbucket's
`actor.nickname`; the same untrusted text), so previews can skip a bot's branch before its pull
request comes. A same-repository one
keeps its branch, so it's the branch's preview with the number on it; a fork's is `pull/<N>`, and
roll previews runs it only once a writer approves that head. Its head is checked against the
repository first, as a push's is: a same-repository one's against its branch, a fork's against
`refs/pull/N/head` (GitLab: `refs/merge-requests/N/head`), so a body can't name another commit,
and calling a fork's commit a branch's fails that check. A close is handed on unchecked (the head
ref stays after it): at worst a forged one takes a preview down, as a forged branch deletion would.
Pull requests go only to a receiver that says it reads them (`GitPushes::takes_pulls`, false by
default), so one that dropped `pull` can never take a fork's head for a branch's and trust it; a
same-repository one from a branch an environment follows is that environment's, not a preview.

A preview (an ephemeral environment) never gets a resource link's production variables: roll
previews sets the branched ones itself, by name, and a link it doesn't branch gives nothing there
(a bucket's key, a search cluster's API key, an OpenSearch login). Another service's URLs stay.

## GitHub Actions

`sdk/apps-github-action` (no dependencies, like roll secrets' action) deploys a service from a
workflow after its tests pass (Fly's and Render's deploy actions): a repo or Git URL service
builds the workflow's commit, an upload service is sent what's committed under `path` (`git
archive`, so untracked, ignored or built files never go: a private repository without the GitHub
App), an image service deploys a tag the workflow pushed. It waits for the deployment, gives
`deployment-id`, `status` and `url`, and on a pull request can keep one comment saying where it's
deployed. It's keyed by the run and attempt (`Idempotency-Key`), so a retried step makes no second
deploy. A failed build's lines stay in roll unless `show-logs` is on, because a public repository's job
log is public. A fork's pull request gets no secrets from GitHub, so it has no token and is told why.
With `client-id` instead of `token`, the job signs in with its own OIDC token as a trusted machine
client (docs/permissions.md, "Machine clients"; `roll token client create … --github owner/repo`):
nothing stored in the repository, the token roll gives it short-lived and masked first, and a
refusal says which claim didn't match.
Tests: `node --test sdk/apps-github-action/test.js` (a fake rolld, GitHub API and OIDC endpoint, a
real `git archive`).

It's how a Git URL service waits for CI: its environment's branch unset (so neither a push nor
the five-minute watch deploys), and the action in a job after the tests (`needs: test`). Reading
GitHub's checks on the hook instead doesn't work without an app: a repository webhook gets one
`check_suite` per app or workflow, with nothing saying which is the last, and asking GitHub for
the rest of a public repository's checks is unauthenticated and rate-limited per address.

## Terraform

`sdk/terraform-provider-roll` (roll secrets' provider) has roll apps' resources too
(Render's, Heroku's and Vercel's providers): `roll_app_service` (a name, an image, a roll code
repo or a Git URL, its root and branch, its type, port, start command and size, and a private
repository's `git_username` and sensitive `git_token`, never read back, and a private image's
`registry_wo`, write-only and sent in the create so the first deploy pulls; importable by id), `roll_app_variable` (sensitive, `sealed` replaces it, never read back) and `roll_app_domain`
(its `target` to point a CNAME at; importable as `svc_…/<env>/<host>`), `roll_app_environment`
(another environment: its branch, wait for CI, variables copied from another when it's made, its
visitors' password and access token as write-only attributes; `svc_…/<name>`), `roll_app_link` (a resource's connection variables; the prefix changes in place
and keeps the credential; `svc_…/<kind>/<ref>`), `roll_app_notification` (a webhook, Slack,
Discord or email target and its filters; the URL is never read back, a webhook's secret is kept from
when it's made; `prj_…/<id>`), `roll_app_log_drain` (below), `roll_app_status_page` (the project's
page: its title and items, not its incidents; `prj_…`), `roll_app_registry_login` (an image
service's private registry login, basic or ECR, its password write-only; `svc_…`),
`roll_app_deploy_hook` (an environment's deploy hook: its URL, roll's only answer with it, kept
sensitive in the state, `rotation` for a new one; `svc_…/<environment>`), and the data source
`roll_app_service` (by id, or by name in a project: its URLs). `TestAppsAsCode` and
`TestAppsProjectAsCode` drive Terraform against a fake API: create, change in place, import,
destroy, with what's write-only checked to be in no resource's state or plan.

A whole service fits in one file. `roll_app_service` takes every other run and build setting as
JSON, under the API's own names (`Run` and `Build` in http-api.md), the way `roll apps set --set
FIELD=JSON` does:

```hcl
resource "roll_app_service" "web" {
  name = "web"
  repo = "acme/web"
  run = jsonencode({
    cpu         = 1
    health_path = "/healthz"
    pre_deploy  = "bin/migrate"
    volume      = { mount = "/data", size_gb = 10 }
  })
  build = jsonencode({ watch = ["web/**"] })
}
```

A cron service's `schedule` is an attribute too (`type = "cron"`, `schedule = "0 3 * * *"`), or
a key of `run` beside its `timezone` and `retries`. The JSON is compared by meaning, so key order
and spacing plan nothing, and only the keys the file names are read back: one of those changed
elsewhere is put back at the next apply, and roll's defaults for the rest never show as a change.
A key taken out of the file goes back to its default (the PATCH's `null`). The API leaves three
run settings out of its answers at defaults that aren't "off" (`public`, `restart`,
`rollout.overlap`): the provider knows those, so naming one at its default plans nothing.

`roll_app_environment` takes the rest of an environment's PUT the same way, as `settings`
(`rate_limit`, `firewall`, `allow_ips`, `checks`, its own `run` sizes…), and may name
`production` for the one the service came with. Settings are sent when the file changes and not
read back: the API answers some of them in another shape than it takes them, so reading them
would show changes nobody made. `wait_for_ci` is sent only when the file sets it, so taking
production over doesn't turn it off.

Credentials stay out of the plan and the state (write-only attributes, Terraform 1.11+, each
with a `…_version` to bump when it changes). `settings` refuses `access.password` and
`access.token`: they're `access_password_wo` and `access_token_wo`, put into the PUT's `access`
beside whatever `settings` says of it. The API takes `access` whole, so they go together, with
every apply: an access changed by hand (which the state can't show) is put back by the next one,
and the same password again keeps its hash, so visitors stay signed in.
`roll_app_log_drain` is a project's log drain (a URL with its format and headers, or a roll
storage bucket, or a roll search cluster; its sources and filters change in place;
`prj_…/<id>`). roll seals its URL and headers and never answers them, so a change made to them
elsewhere isn't detected: `headers_wo` is write-only and replaces the drain's headers when
`headers_wo_version` changes, a URL with a login or a token in it goes in `url_wo`, and `url`
(kept in the state, sensitive) refuses a login. Its signing secret is the one credential the
state keeps: roll gives it once, when the drain is made, and the receiver needs it. An imported
drain's URL is taken as the file states it, unless its host isn't the one roll answers, which
plans a new drain. A drain moved from `url` to `url_wo` is made again unless `url_wo` is the URL
`url` had (the old one would stay otherwise). The provider's README has each resource's rules.

## An image built on your machine

`roll deploy --local-image web:dev` (Fly's `--local-only` and `registry.fly.io`, Heroku's
`container:push`) runs `docker save` here, into a file (never memory), and sends the image through
roll's own registry where the node has roll packages: `POST …/environments/{env}/registry-login`
(the deploy's action there) gives a five-minute login that pushes only to the service's own
package, `<host>/<owner>/<project>/<service>`, under the roll code owner its project's namespace
stands for (the owner its pulls already trust: docs/packages/README.md, "roll apps"). The CLI reads
the archive's OCI layout (Docker 25 and newer save one) and gzips each uncompressed layer into a
temporary file (never memory), as `docker push` does, the same way every time (no name, mtime 0,
level 6), so the same layer is the same blob on every push; the manifest names the gzipped layers
(`…tar+gzip`, their digests and sizes), the config as it was. It `HEAD`s each blob and sends only
the missing ones, each through a started upload's `Location` (on roll cloud the data host, which
Cloudflare's 100 MB limit on a body doesn't reach: docs/packages/README.md, "Cloudflare and big
bodies"; the registry token never goes to that host, the Location's own capability does) in
`PATCH`es of 64 MiB, hashed as they go, puts the manifest under a tag of its digest's first 12
characters (so a package's retention of untagged versions never takes an image a deployment runs),
and deploys `<repository>@sha256:…` as any image is deployed (pulled in process, with a login
minted for the service): "pushed 3 of 12 layers (41 MB), deployed sha256:…", the size what was
sent. The second deploy of an image sends no layer, only the manifest. Its platform is checked
against the instances' first (the login says it), as the archive's is below.
- **The login only adds** (review 27, finding 2): an environment's `write` gets one (a deploy
  there), and every environment's login pushes to the same package, so it can't move or delete a
  tag, delete a manifest or link the package to a repo; it puts a manifest under a new tag, or
  the same image again under its own. A staging deploy can't untag the image production runs (a
  production deploy names its digest anyway), and so retention can't take it through one.
- **Who pushed:** minting it is audited as `audit.registry.login_made` (the environment, who
  asked, the repository and how long it lasts; never the token), and what it pushes shows in the
  package as pushed by `apps-push:<service> (<who asked>)`.

`roll-cli/tests/apps.rs::a_local_image_goes_through_roll_packages_sending_only_missing_layers`
(gzipped layers, nothing sent the second time); `packages-control/tests/registry.rs::an_apps_push_login_only_adds`.

Where no image goes through the registry (no roll packages on the node, Fargate, which can't pull
from it yet, an operator's project, which stands for no owner, or an archive that isn't an OCI
layout, or a token that may not reveal the login, which gets its password redacted), the answer
is `no_registry` (or the redacted login) and the CLI says why and uploads the archive instead; `--tar`
uploads it anyway, and a gzipped `--image-file` always goes up whole.
The upload (`--image-file` takes an archive already saved, gzipped or not): the API takes it as
`application/x-docker-image`, up to the upload limit. Loading an
archive applies the names inside it on the host, so before it's loaded `image_upload.rs` takes
them out: `manifest.json`'s `RepoTags` and `repositories` left out, the OCI index's name
annotations removed, and entries that climb out, aren't files or don't have their name in its plain
form refused. An archive is at most 10 GiB unpacked and has at most 10,000 files. One at a time is
unpacked on a node, and all that are on its disk take at most half of what it would have free
without them: past that the deploy fails and says to try again. Its platform is read
from the config blob the manifest names (`os`/`architecture`), and an image for another one than
the instances run on (`Runtime::platform`: the host's on Docker, the task architecture on
Fargate) fails the deploy before anything starts, with the `docker build --platform` to use: an
Apple Silicon Mac builds arm64 by default, which would otherwise only crash as "exec format
error". The image is then
tagged `roll-apps-<service>:<deployment>` as a build's is, and the deploy goes on as any other
(health-checked, a rollout, rollbacks run it again). `docker.rs::an_uploaded_image_runs_and_names_nothing_on_the_host`
uploads an archive whose tag it deleted first and checks the tag never comes back. On the
fleet no node loads it: the archive goes to the bucket in a zip and a CodeBuild run of its own
(`codebuild::load_spec`: log in, `docker load`, tag, push; nothing else of the uploader's) pushes
it to the service's ECR repository, and the deployment runs it by digest
(`fargate.rs::an_uploaded_image_is_pushed_by_codebuild`).


The other way, a deployment's image on your machine (Fly's `fly auth docker`, Artifact Registry's
pull): `GET …/deploys/{dep}/image` streams it as `docker save` writes it, `roll apps image dep_… |
docker load` (or `-o image.tar`), to run or inspect it as it ran. Its layers can hold what its build
had, so it's classed reveal and asks roll secrets' reveal rule there, as an instance's files do;
each one is `image.exported` in the audit log. Only a built deployment still kept (a pruned one's
image is gone), from a runtime that keeps images on its node (Docker); on the fleet its registry
holds it. `api.rs::roll_up_deploys_an_uploaded_tree`.
## Static sites

A build whose plan serves files (busybox httpd on `/site`: a plain `index.html`, Vite, CRA,
Astro without an adapter…) runs no instance (Render's and Vercel's static sites). After the
build, the runtime exports the image's `/site` as a tar (`Runtime::export_files`: a `docker run
--network none --entrypoint tar`, its exit checked) once per image, kept on the node's disk
under `sites/` and in object storage for the node that takes the service over, keyed by the
image's digest (or a built image's tag hash), so a rollback or a promotion reuses it. The owner's
proxy answers from the tar directly: an index of its regular files (name → offset and length)
read once per node, byte ranges read per request. Nothing is extracted, so a tenant's archive
can't place a symlink or a `..` path anywhere: anything that isn't a regular file with plain
path components is left out of the index. GET and HEAD; a file, a directory's `index.html`, a page's `<path>.html` (`/about` answers
`about.html`, as Next's static export and Astro's `build.format: "file"` write pages, and counts
as there for `_redirects`; `/about/` doesn't, its relative links would point inside it), a
directory asked for without its slash redirected to it with a 308 (`/docs` to `/docs/`, the
query kept, as Netlify, Cloudflare Pages and GitHub Pages do, so its page's relative links
resolve inside it), a
single-page app's index for a page path, or the site's `404.html` with a 404; ETags (304s),
`no-cache` on HTML, a year (`immutable`) on fingerprinted files and five minutes on the rest,
`nosniff`. A file is fingerprinted when its name changes with its bytes: in a build's asset
directory (Vite's `assets/`, Astro's `_astro/`, CRA's `static/js|css|media/`) with a hash of 8
to 64 letters and digits as a segment of its name (`index-BxR2a9Kd.js`, `main.8f3a2b1c.css`), or
anything under Next's `_next/static/` (`sites::fingerprinted`). A site's `_headers` can set its
own `Cache-Control` over it. Requests and bytes are metered and
access-logged as any (instance `site`), and nothing else is: no CPU or memory, no cold start.
A gradual rollout splits by bucket as usual, and a deployment's own URL serves its files too.
A start command set in the service, a site over 512 MiB or 100,000 files, or a runtime that
can't export (the fleet's CodeBuild builder, until its first run) means a container serves it,
as before. A service's sites are deleted with its images.


A site's own `_redirects` and `_headers` (Netlify's and Cloudflare Pages' files and syntax) are
read when its files load, never served themselves (`site_rules.rs`). `_redirects`: `/from /to
[status]`, `*` and `:splat`, `:name` segments, 301 by default; 301–308 redirect (the query kept
unless `to` has one; another site's URL allowed), 200 serves another of its files where none is
at the path (`/* /index.html 200` never hides a real asset), 404 answers one with a 404; the
first match wins, at most 2,000 rules. `_headers`: a path line, then indented `Name: value`
lines; every matching block adds its headers over roll's own (`Cache-Control` for one), at most
100 blocks, the response's framing (`Content-Length`, `Transfer-Encoding`, hop-by-hop) roll's.
Each file is at most 64 KiB; a line that doesn't parse is skipped, as theirs are. Conditions after
the status (Netlify's): `Country=us,ca` (the edge's `CF-IPCountry`), `Language=en` (the browser's
`Accept-Language`, `fr` taking `fr-CH`) and `Cookie=name` (one of them sent); each given must hold
for the rule to match, and a rule on something roll doesn't know here (`Role=`, Netlify Identity's)
never does. They're routing, not a gate: a firewall rule keeps people out.

A 200 to another site's URL proxies it (Netlify's 200 proxies, Vercel's external rewrites):
`/api/* https://api.example.com/v2/:splat 200` fetches `https://api.example.com/v2/users?x=1` for
`/api/users?x=1`, as roll fetches any URL a tenant chose (public addresses only, no redirects
followed: a 3xx goes back to the visitor; HTTPS, plain HTTP only where private targets are
allowed). The visitor's method, headers and body (at most 10 MiB) go on, without roll's own
(`x-roll-*`, its `roll_…` cookies, hop-by-hop headers) and with `X-Forwarded-Host`/`-Proto`; the
answer comes back as it came (at most 20 MiB: metered as egress, in the access log as `external`).
Both go through piece by piece: the other site has 30 s to begin its answer once it has the request,
and a pause of a minute, on either side, ends it. An answer that says it's longer than 20 MiB is a
502; one that turns out to be breaks off. The rule's host is its own: a placeholder in it (`https://:host/`) isn't taken, so a
visitor can't make the site a proxy to anywhere. `a_single_page_apps_deep_links_answer_its_index`,
`site_rules::tests`.

A site moved from Vercel or Netlify keeps its rules (`apps-build/src/site_configs.rs`): at plan
time the tree's `netlify.toml` (`[[redirects]]` from, to, status; `[[headers]]` for and values)
and `vercel.json` (`redirects` with `permanent` 308/307 or `statusCode`, `rewrites` as 200s,
`headers`; `:name` segments, and `:name*`, `:name+` or `(.*)` at the end as the rest, `$1` and
`:name*` in a destination as `:splat`) become `_redirects` and `_headers` lines appended in the
image, after the site's own files (whose rules come first, as Netlify reads them). The configs
themselves never go in, and a site built from its tree's root, which has them, never serves them
(`netlify.toml` can hold build settings). What those lines can't say (a regular expression in a
path, `has` other than a cookie, `missing`, Netlify's conditions other than Country, Language
and Cookie, its query or signing, `routes`) is left out, each named in the build's
notes; `has: [{type: "cookie", key}]` and Netlify's `conditions` become the lines' conditions. `site_configs.rs::vercel_and_netlify_rules_become_redirects_and_headers_lines`.
`vercel.json`'s `trailingSlash` and `cleanUrls` are the site's own settings, written to its
`_roll` file (`trailing_slash = true|false`, `clean_urls = true`; never served, as `_redirects`
isn't). Each page then has one canonical path, and the others redirect to it with a 308, the
query kept: `cleanUrls` sends `/about.html` to `/about` (and `/docs/index.html` to `/docs`);
`trailingSlash: true` sends `/about` to `/about/`, where `about.html` is served;
`trailingSlash: false` sends `/docs/` to `/docs`. Unset, only a directory gains its slash. A rule
of the site's own decides first (`sites::canonical`).

A rewrite may send a path to one of the project's own services (Netlify's and Vercel's proxy
rewrites, only ever to the project's own): `/api/* service:api/v1/:splat 200` sends `/api/users?x=1`
to the `api` web service in the same environment at `/v1/users?x=1`, its method, headers and body
as they came, on whichever node owns it, so a single-page app calls its API on its own origin with
no CORS. It goes through that service's own gates (its access, allow list, firewall, rate limit and
maintenance) and wakes it as any request does. A private target is reachable this way: its visitors passed
the site's own access, and the project's own rule sends them on (a visitor who claims to be a
rewrite never is: roll's rewrite headers are taken off where a request comes in). On a fleet the
request goes to the target's owner as any public request does, to its internal route, naming it,
with the rewritten path, routed as a fresh request for the target's lease (the visitor's address
kept); the decision is made before the site reads its gradual-rollout and affinity
cookies, so the target reads them. A path with a `.` or `..` segment is refused; a request a
rewrite sent is never rewritten again (no loops); a name the project has no web service for is a
502, said in the site's log.

Text-like files (HTML, CSS, scripts, JSON, XML, SVG, WebAssembly, TTF/OTF, icons) are sent
compressed to a client whose `Accept-Encoding` takes it, as Render's and Vercel's are: the
build's own `<file>.br` or `<file>.gz` next to the file when there is one (Vite's and Astro's
compression plugins), else gzipped here (level 6) for files from 1 KiB to 8 MiB, once per file
and node (a site never changes; up to 32 MiB of a site's gzipped copies are kept). Each
encoding has its own ETag, and `Vary: Accept-Encoding` goes on every such file.

A page loaded before a deploy keeps working after it (Vercel's skew protection, for static
sites): a fingerprinted file the live site doesn't have, which is what a lazy-loaded chunk of the
old build is, is served from the environment's last three static deployments before the live one
(`Apps::earlier_site_file`) for a day after it went live, where Vite's "failed to fetch
dynamically imported module" would otherwise follow every deploy. It's looked for where the live
site would answer a 404 or a rewrite (a single-page app's `/* /index.html 200` included), never
past a `_redirects` rule that hides the path (a 404 rule) or redirects it; never from a deployment
rolled back from; cached five minutes, not a year; each earlier site loaded once at a time (the
others wait for it), and one that doesn't load is tried again after a minute. Fingerprinted means
a bundler's kind of file (scripts, styles, maps, WebAssembly, JSON, fonts, images), so a document
or a download with digits in its name is never one.

### Skew protection

A web service can have the same (`run.skew_protection: true`; Settings' "Keep open pages on their
version"). A request that names a deployment goes to that deployment's own instance, woken as its
own URL would wake it, when the deployment is one of the environment's last three live ones before
the live one and the live one went live less than a day ago. This is how a single-page app loaded
before a deploy keeps calling the API it was built against, and how a framework's client router
keeps getting its own build's chunks (Vercel's skew protection). A request names its deployment in
one of three ways:
- the `x-deployment-id` header;
- a `dpl` query parameter (`/app.js?dpl=dep_…`);
- the `__roll_dpl` cookie, which every page load gets (HttpOnly, the deployment that answered it).

The app knows its own id as `ROLL_DEPLOYMENT`, for its asset URLs and fetches. A Next.js build
needs nothing: roll gives it `NEXT_DEPLOYMENT_ID` (Next's `deploymentId`), so its pages add
`?dpl=` to their assets and `x-deployment-id` to their own fetches, and Next reloads a page whose
build no longer answers. The id is `nb_` and the start of the build's key (its tree, Dockerfile
and build variables), so a reused image's pages, or a cached build step's, name the id the
deployment records (`plan.next_deployment_id`); a request naming it goes to the deployment
running that build, and a rollback to a build (a new deployment of the same image) answers its
pages from what's live. A tree that sets `NEXT_DEPLOYMENT_ID` itself keeps its own. A page load
(`Sec-Fetch-Dest: document`, else `Accept: text/html`) always gets what's live, with a new cookie,
so a reload moves a visitor on. Every gate is read before any of this: the allow list, firewall,
password, maintenance and pause. A deployment rolled back from, a pruned one, and one that was
never this environment's live one are never reached this way. What's live answers instead.
`api.rs::a_request_naming_an_earlier_deployment_goes_to_it`, `skew::tests`.

A file sent as it is takes one byte range (`Range: bytes=…`, `Accept-Ranges: bytes`), so Safari
plays a site's video and a download resumes: a 206 with `Content-Range`, a 416 past the end,
and the whole file for several ranges or an `If-Range` that names another version.

## Forms

A static site's forms take submissions with no backend (Netlify Forms; `roll apps forms`, with
`--form NAME` for what was sent and `--delete` for one of them): a `<form>` marked
`data-roll-form`, or Netlify's `data-netlify="true"` or `netlify`, with a `name`, is found when
the site's files are read (the first 500 HTML files, each at most 256 KiB; at most 50 forms). A
POST to its `action` (a path on the site) or to the page it's on, urlencoded and at most 64 KiB,
is kept for the environment: a `form-name` field names the form when more than one could take
it. At most 50 fields (100-character names, 10,000-character values; a repeated field's values
joined), sealed with the deployment key and bound to their row, the newest 1,000 a form, and
nothing about the person who sent it (no address, no user agent). A form's honeypot
(`data-roll-honeypot`, or Netlify's `netlify-honeypot`) filled in is answered as a success and
dropped. More than 10 a minute from one sender, or 600 an environment, is a 429; a body with
files a 415, a bigger one a 413. A POST that's no form's (no form posts to that path and its
body names none) is answered as before, a 405; so is any POST to a deployment's own URL, so only
what's live fills the environment's submissions. The forms are found with a small tag reader that
takes quotes as a browser does (a word in another attribute's value isn't an attribute). The sender goes to the form's `action` when the
site has that page (303), else roll's own thanks page. Each kept one is `form.submitted` (its
form, its id and its fields' names, never their values; a notification target asks for it).
What was sent comes back only through `GET …/forms/{form}/submissions`, a reveal, each read an
`audit.forms.read`; the service's Forms shows them and deletes one (`audit.forms.deleted`).
Deleting the environment or the service deletes its submissions. `a_static_sites_form_keeps_its_submissions`, `forms::tests`.

## Traces

An app with an OpenTelemetry SDK sends its traces to roll with no setup (Vercel's Observability,
Cloud Run's Cloud Trace, Heroku's OpenTelemetry): `traces: true` on an environment (`PUT
…/environments/{env}`, "Traces" under Settings' "What's measured") sets `OTEL_EXPORTER_OTLP_ENDPOINT`
(this environment's address, with a token of its own, kept sealed: `trace_ingest`),
`OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_TRACES_EXPORTER=otlp`,
`OTEL_METRICS_EXPORTER=otlp`, `OTEL_LOGS_EXPORTER=none` (logs only when the app sets `otlp`
itself: most apps also print them, and the environment's log would hold each twice) and
`OTEL_SERVICE_NAME` from the next deploy (the app's own variables win).

**With no SDK at all** (Heroku's Telemetry, `@vercel/otel`, the OpenTelemetry Operator's
injection): `build.otel` (Settings' "Trace it without code", `roll apps set --otel true`) adds the
language's zero-code agent to a generated Dockerfile, pinned (`apps_build::otel`).
- **Node:** `@opentelemetry/auto-instrumentations-node` goes in `/opt/roll-otel`, outside the
  app's `node_modules`.
- **Python:** `opentelemetry-distro` and the OTLP exporter go into the app's virtualenv (with
  uv's installer when the venv has no pip). `opentelemetry-bootstrap` adds the instrumentations
  for the libraries it finds there.

The plan's `otel` says which agent was added. It starts only while the environment's traces are
on: `NODE_OPTIONS=--require …/register.js`, the agent's `sitecustomize` directory first on
`PYTHONPATH`, or `JAVA_TOOL_OPTIONS=-javaagent:…`, each joined to the app's own value. Off, the
image just carries the agent. Java, Scala and Clojure get OpenTelemetry's Java agent (2.33.1),
which a stage of its own downloads from Maven Central with `curl` and checks against its
SHA-256 (never `ADD <url>`: see "Fetched by the build"), and the image that runs copies it. .NET 8 and later get OpenTelemetry's .NET automatic
instrumentation (1.19.1): a stage of its own downloads the release's glibc zip for the build's
architecture, checks it against its SHA-256 and unpacks it, and the image that runs copies it to
`/opt/roll-otel/dotnet` (16 MB once the debug symbols are dropped). While traces are on it
starts through the runtime's profiler variables (`CORECLR_ENABLE_PROFILING`, `CORECLR_PROFILER`,
`CORECLR_PROFILER_PATH`) and its startup hook, first in `DOTNET_STARTUP_HOOKS`. The runtime loads
one profiler, so an app that sets `CORECLR_PROFILER` itself (another vendor's agent) or
`CORECLR_ENABLE_PROFILING` (on or off) keeps its choice, and roll's isn't started. Checked in a real build: an ASP.NET app's requests reach OTLP as
traces and metrics. Older .NET, Alpine images and the tree's own Dockerfile get a note instead.
`api.rs::traces_sent_by_instances_read_back` and `otel::tests` cover it; the pinned
Node, Python and .NET agents are checked by a real build in `docker.rs` (.NET's with its native
profiler mapped into the process, since a wrong profiler path only logs).

The endpoint is a sealed
variable: its token is in no answer, the instances still get it. The address is the apps
listener's, public traffic's, as the runtime reaches it from an instance (`ROLL_APPS_OTLP_URL` on a
fleet: the public apps address), never the API's: a relay serves what it reaches to every
container on the node, and the API's loopback is open. `POST
/_roll/otlp/{id}/{env}/{token}/v1/traces` on that listener (any host) takes OTLP/HTTP, protobuf (read by a small bounded
reader of its own, `otlp.rs`: the fields roll keeps, every length checked against the bytes
present) or JSON, gzip or not, at most 8 MiB; the token is the credential, as a deploy hook's
(another is the same 404), and it runs on the service's owner. Spans are kept as the
environment's `trace:` log (a JSON line a span: ids, name, service, times, error, up to 32
attributes of 256 characters), with the log's retention. `GET …/traces?minutes=&min_ms=` lists
recent traces (root span, duration, span count, any error), `GET …/traces/{trace}` one trace's
spans; "Errors" in Logs shows the slowest of the last hour with a waterfall, and a route opened in
Numbers its own; `roll apps traces [--min-ms N] [--trace
ID]` prints them.

Logs and metrics come in the same way (`…/v1/logs`, `…/v1/metrics`, the same token; Heroku's and
Cloud Run's). A log record becomes a line of the environment's own log, as JSON (`level` from its
severity, `msg`, `trace_id` and `span_id`, its attributes), so the log's level and field filters
and its drains read it, and a line opens its trace. A metric's data points (gauges, sums,
histograms; at most 8 attributes each, which name its series) are the environment's `metric:`
log. `GET …/app-metrics?minutes=`, Numbers' "Your app's own numbers" and `roll apps app-metrics`
show each series (at most 50) as at most 60 points: a gauge's last value, a cumulative counter's
rate a second (a reset starts again), a histogram's mean. `api.rs::traces_sent_by_instances_read_back`
sends a log record (read back by its level, with its trace id and attribute) and two counter
points (a rate of 1 a second).

The proxy adds a span of its own to each request's trace (Cloud Run's), at once when traces go
on, with no SDK needed for it: it continues the client's W3C `traceparent` (or starts a trace),
sends the app a `traceparent` naming its span, so the app's spans are its children, and records
`<METHOD> <route>` (service `roll`: method, path, status, the instance, `roll.cold_start`) from
the request's arrival to its answer, with a `roll wake` child for a cold start's wait. A slow
first request then shows that it was the wake. `api.rs::traces_sent_by_instances_read_back`
follows a cold request through it.


Each request's access line carries the proxy's span's trace id (`trace`, with traces on), and Logs
shows "trace" beside it, opening that request's waterfall in place (Cloud Run's Logs Explorer,
Vercel's request logs): from a slow or failing line to where its time went.
`api.rs::traces_sent_by_instances_read_back`.
## Profiling

Where an app spends its CPU and memory, continuously, with no code for Node and Python (Cloud
Profiler's agents, Pyroscope's): `run.profiling: true` on a service or an environment (`roll.toml`
`[app.run]`, `roll apps set` through `run`) builds the language's profiler into a generated
Dockerfile, pinned (`apps_build::profiling`), and the plan's `profiler` says which. Every instance
gets `ROLL_PROFILE_URL` (sealed, never in an answer, kept out of builds): this environment's
address on the apps listener with its `rlr_` instance token, as `ROLL_AWAKE_URL`'s, so profiling
needs neither traces nor an SDK. The profiler starts only while that address is set, joined to the
app's own `NODE_OPTIONS` or `PYTHONPATH`.

| Language | How | What it sends |
|---|---|---|
| Node | Datadog's `@datadog/pprof` 5.20.1 (V8's sampling profilers, prebuilt for glibc and musl) in `/opt/roll-profiler`, and roll's push loop there, by `NODE_OPTIONS=--require /opt/roll-profiler/start.js` | each minute a CPU profile (wall and CPU time, a sample every 10 ms) and a heap profile (memory in use, a sample every 512 KiB) |
| Python 3.10+ | Grafana's `pyroscope-io` 1.4.0 (py-spy's sampler, in process) in the app's virtualenv, started by a `sitecustomize` first on `PYTHONPATH` (which then runs the next one: OpenTelemetry's, the app's). An app on Python 3.9 or older builds without it (the package doesn't install there) and the plan's notes say so | CPU profiles, through Pyroscope's push API (gzip'd by its client) |
| Rust | not without code: Pyroscope's `pyroscope` crate with its pprof backend, `PyroscopeAgent::builder(env::var("ROLL_PROFILE_URL")?, "app").backend(pprof_backend(PprofConfig::new().sample_rate(100))).build()?.start()?` | CPU profiles through Pyroscope's push API |
| Go | not without code: Go profiles only from inside. Pyroscope's Go SDK speaks another API (not yet); a loop around `pprof.StartCPUProfile` that POSTs each profile to `ROLL_PROFILE_URL` works, as does any tool that pushes pprof | what it sends |
| Java, .NET, Ruby, PHP, others | not yet (async-profiler and Pyroscope's Java agent send JFR, not pprof) | |

The tree's own Dockerfile and an image service get no profiler (the plan says so), but their
instances get `ROLL_PROFILE_URL` all the same.

`POST /_roll/profiles/{id}/{env}/{token}?deployment=&instance=` on the apps listener (any host,
never the API) takes one pprof, gzip or not, at most 1 MiB; `…/{token}/push.v1.PusherService/Push`
takes Pyroscope's push (gzip'd by its client or not, at most 4 MiB as sent; each profile labelled
`roll_deployment` and `roll_instance`). Another token is a 404, as is any push while `run.profiling`
is off or after the service is deleted, and an environment takes at most 120 profiles a minute (429
after). Each profile is read at once by a bounded decoder of its own (`apps_control::pprof`: lengths
checked against the bytes present, nothing sized from a count in the input, 8 MiB unpacked at most,
and its tables numbers rather than copies of the input's names, so reading one takes memory in
proportion to its bytes whatever it repeats) into one kind's value by stack: CPU time (pprof's
`cpu`, else `wall`, else `samples` times its period) or heap bytes in use (`inuse_space`); anything
else is a 400. It's kept that way (at most 5,000 stacks of 128 frames, the smallest folded into
`other`, and 10,000 distinct frame names of 256 bytes, the lightest reading `other`) in object
storage when the node has it, else under the apps home, one object a profile under
`apps/profiles/{service}/{env}/{kind}/{hour}/`, for as long as the environment's logs and deleted
with the environment. The hourly pass lists an environment's profiles once and deletes the hours
past that; one with none costs that one listing.

**The budget.** An environment keeps at most **1 GiB** of profiles (`profiles::BUDGET`; each
counted as at least 4 KiB, so at most 262,144 objects), whatever its retention: storing a profile
past it deletes the environment's oldest hours first, so the newest are always there and the window
it can show shortens instead. Once the current hour's own profiles are 1 GiB, no more are taken
until the next hour (429). An instance's two profiles a minute are some tens of KB each, so a week
of a few instances fits; at the intake's limits (120 a minute of 1 MiB) it would otherwise have
been about 8 GB an hour. Profiles aren't metered.

`GET …/environments/{env}/profiles?type=cpu|heap&minutes=&deployment=` merges the newest 600 at
most of the deployment asked for, or of all (`cut` says when there were more), and answers a
flamegraph: a tree from `root` of `{name, self, total, children}`, the largest frames first, at most
1,000 named and the rest of each frame's callees one `other`, with every deployment the window has
profiles of (the newest 100), whichever was asked for. CPU time is added up over the profiles
merged; heap is a gauge, so its profiles are averaged: the tree is one instance's memory in use in
an average snapshot, not sixty snapshots' sum. Merges run off the async threads, four at a time on
a node, each within 50,000 stacks and 50,000 names. `?format=pprof` answers the same merge as a
gzip'd pprof for `go tool pprof` (marked as from outside for a preview environment, as the JSON
is). Numbers' "Profiles" draws it (CPU or memory, the last hour to the last week, all
deployments or one), `roll apps profiles [--type heap] [--minutes N] [--deployment ID] [--pprof
out.pb.gz]` prints its hottest frames or writes the pprof, and the MCP tool `apps_profiles` reads
the flamegraph. `api.rs::profiles_pushed_by_instances_read_back_merged` covers the flow,
`api.rs::the_agents_own_pushes_read_back` what the two agents really send (recorded requests,
`tests/fixtures/profiles/`), `pprof::tests` the decoder and its bounds, and `profiling::tests` the
build.

## Web Vitals

How fast an environment's pages are for real visitors (Vercel's Speed Insights, Netlify's Real
User Metrics), with nothing to install: `vitals: true` ("Page speed" under Settings' "What's measured",
`roll apps env --vitals true`) has the proxy add `<script src="/__roll/vitals.js" defer>` to
its HTML pages, as it adds roll previews' feedback button (`vitals.rs`, `assets/vitals.js`). The
script is the browser's own `PerformanceObserver`: LCP, INP (the slowest interaction), CLS (the
largest session window), FCP and TTFB, sent once when the page is hidden to `/__roll/vitals` on
the same host. No cookie, no id, no third party.

- **Kept checked.** A beacon is at most 2 KiB; only its path (as a route, `/products/:id`) and
  numbers within bounds are kept, as a line of the environment's `vitals:` log with the edge's
  country; 600 a minute an environment, then a 429.
- **The page stays the app's.** The tag goes into a 200 HTML page as it streams (the app is
  asked for it uncompressed); its caching is the app's (a shared cache still keeps it, its ETag
  made weak since the bytes changed), and a cached page gets the tag too.
- **Read back** as each metric's p75 rated by web.dev's thresholds (good, needs improvement,
  poor), overall and for the 20 busiest routes: `GET …/vitals?minutes=`, Numbers' "Page
  speed", `roll apps vitals`.

`api.rs::analytics_count_page_views_and_visitors`: on, pages carry the tag and beacons read back
as p75s by route.

## CSP reports

What visitors' browsers block on an environment's pages (Report URI's, Cloudflare Page Shield's),
with nothing to run: `csp_reports: true` (Settings' "Hear what they blocked", `roll apps env
--csp-reports true`, MCP's `csp_reports` on `apps_set_environment`; default off) has the proxy
(`csp.rs`):

- **Name roll as the endpoint.** Each `Content-Security-Policy` or
  `Content-Security-Policy-Report-Only` policy that names neither a `report-to` nor a
  `report-uri` (the app's own, or the environment's response headers') gets `report-uri
  /__roll/csp; report-to roll-csp-reports`, and only an answer with such a policy also carries
  `Reporting-Endpoints: roll-csp-reports="/__roll/csp"`: a name no app uses, so the app's own
  `Reporting-Endpoints` keep theirs. A policy that names its own is left as it is, and so is the
  answer. Both directives, because browsers differ: one with the Reporting API (Chrome, Safari)
  uses `report-to` and ignores `report-uri` (CSP Level 3), so nothing is reported twice; one
  without it (Firefox) still sends the legacy report; and the Reporting API sends nothing over
  plain HTTP, where `report-uri` still does. roll previews' own policy on a fork's preview isn't
  touched.
- **Take the reports.** `POST /__roll/csp` on the environment's own hosts takes the Reporting
  API's `application/reports+json` (its `csp-violation` reports) and the legacy
  `application/csp-report`: at most 16 KiB a request (413), 50 reports read from one body, 300
  requests a minute an environment, then 429. A report about a document on a host that isn't the
  environment's own (its roll host, a custom domain, its preview host) is dropped: anyone can post
  one naming any URL. Off, the path is the app's.
- **Keep only what's needed.** Before anything is kept, a blocked URI becomes its origin
  (`https://cdn.example`; a scheme, `data:`; a keyword, `inline`, `eval`) and the document its
  path, ids folded as routes are (`/users/:id`), and so is any segment that could be a person's or
  a secret: one with `@`, `.` or `%` (an email, a file name), one over 16 characters mixing letters
  and digits, one of 16 or more with a spread of characters words rarely have, and words run
  together past 20 letters (`/invite/:id/accept`). A query string or fragment, and a token in one
  or in the path, never lands. Only known directives count. Reports are grouped by (effective directive, blocked
  origin, document path, disposition) with their count and first and last seen, at most 500
  groups an environment (past it, the one seen longest ago goes), kept as long as its logs
  (`log_retention_days`); a deleted environment's go with it.
- **Read back** the groups seen in the last 60–10,080 minutes, the most frequent first: `GET
  …/csp-reports?minutes=`, Numbers' "Blocked by browsers", `roll apps csp-reports`, MCP's
  `apps_csp_reports`.
- **A new directive is an alert.** A directive the environment's reports never named is
  `alert.csp` (its directive, blocked origin and path), once a directive ever, in the same
  transaction that keeps the report. It isn't sent by default (anyone can send a page's reports):
  a notification target asks for it, and a silence quiets it.

`api.rs::csp_reports_are_collected_and_grouped`.

## Uptime checks

An environment's `checks` (Cloud Monitoring's uptime checks, Render's and Fly's HTTP checks;
`PUT …/environments/{env} {checks: [{name, path, every_s?, timeout_s?, status?, contains?}]}`,
Alerts' "Checks"): at most five, each a GET of its own `path` every
`every_s` (30–3600, default 60) through the environment's own proxy on its owner, as a visitor's
request goes but past its gates (allow list, firewall, rate limit, access), as a path schedule's
call is, with `roll-uptime/1.0` as its user agent. It passes on `status` (any 2xx or 3xx when it
says none) and, with `contains`, an answer whose first 64 KiB holds the text. `fail_after` failures
in a row (1–5, default 2; Better Stack's confirmation period) are `check.down` (its name, path,
status or why there was none), once until it's up again; `recover_after` passes in a row (1–5,
default 1) are `alert.resolved` for it. Both go to notification targets (`check.down` is in the
defaults), and on-call ones keep an incident per check.

**Thresholds and assertions** (Better Stack's degraded state, Checkly's assertions): with
`slow_ms` (50–60000), two passes in a row slower than it are `check.slow` (its name, path, `ms` and
`slow_ms`), once until a pass that isn't, which is `alert.resolved` for it. Slow is a pass's: a
failure or a check that's down is never slow. While slow, the check's state says `slow` and a
status page shows it degraded (up, its day counted as a pass: "Something is slow."). `check.slow`
is in the default events too, a warning to on-call targets (an incident per check, apart from its
`check.down`'s), and a silence can quiet it. A TCP check's time is its connect (and its banner,
with `contains`); a browser check has `budgets` instead. An HTTP check's `assert` (at most 5) must
all hold too, read from the same 64 KiB: `{json: "$.db.status", equals: "ok"}` (the answer is JSON
and the value at that dotted path, an array's index as `$.items.0.id`, at most 10 segments and no
wildcards, equals any JSON value), `{not_contains: "error"}`, and `{header: "content-type",
matches: "json"}` (sent, and holding the text: never a pattern). One that doesn't hold fails the
try, saying which (`assert $.db.status: "down" isn't "ok"`). A check's "Slow after" sets
`slow_ms`; assertions and thresholds are the API's and MCP's. A check is a request: it wakes a service
that scales to zero and keeps it from sleeping as often as it runs, so a sleepy service's check
runs rarely or not at all. Not run in a preview, a paused environment or one in maintenance. How
each stands (`check_states`: up, failures in a row, the last status and time, why it failed, since
when it's down) is in memory on the owner, so a takeover starts it over.
`an_uptime_check_goes_down_and_comes_back`, `checks::tests`.

**Beyond a GET** (Better Stack's, Checkly's, Fly's): a check's `method` (HEAD, POST, PUT, PATCH,
DELETE or OPTIONS), `headers` (at most 10) and `body` (at most 4 KiB, with a method that takes
one) make its request, from roll or from outside: an API's health route that wants a token, a
GraphQL query. A header value's `${NAME}` is the environment's own variable of that name as its
live deployment has it, read at each try, so `Authorization: Bearer ${HEALTH_TOKEN}` keeps the
token out of the settings (and a name the environment doesn't set fails the check, saying which). Only a check from roll fills them in: one from outside sends its headers as written, so a value never goes over the internet to wherever a domain's DNS points.
`Host`, `Content-Length`, connection headers and roll's own `x-roll-*` aren't a check's to set.
`checks::tests::a_checks_request_takes_a_method_headers_and_a_body`.

**TCP checks** (Fly's TCP checks, Better Stack's port monitors): a TCP service's (`run.tcp`)
checks are `tcp: true`, with no path. Each try connects to the app's port the way a client's
connection does: an instance is woken and leased, through its own network, past its allow list
and rate limit, as an HTTP check is past its gates. With `contains`, it reads what the app says
first (a banner, at most 64 KiB) until that text appears, so a server that accepts but never
greets fails with "no answer in Ns". A TCP service has only TCP checks, and only a TCP service
has them. Switching `run.tcp` waits until the environments' checks of the old kind are changed or removed (409). Status, method, headers, body, browser scripts and `from: "public"` are HTTP's.
`tests/api.rs::a_tcp_service_answers_on_its_own_port`.

**From outside** (Cloud Monitoring's checks from six regions, Checkly's, Better Stack's): with
`from: "public"` ("Asked from": "The internet") a check fetches the environment's real URL over the
network, or with `host` one of its active custom domains over HTTPS, as a visitor's request goes:
its DNS, the domain's certificate and the edge are all on its path, so a broken record or an
expired certificate shows as down with what failed (`… certificate has expired`). Over HTTPS it
carries a token of its run's (`x-roll-check`, used once), so the environment's own gates (a
password, an allow list, attack mode's challenge) let it through as they let roll's other checks:
a site under attack mode isn't reported down because of it. It's fetched as any URL a tenant names is (public addresses
only, no redirects, a bounded read); a `host` that isn't one of the environment's active domains
is refused at each run, so a check never polls someone else's site. From the owning node for now:
the same network as the edge's, not other regions. `api.rs::an_uptime_check_goes_down_and_comes_back`.

**Browser checks** (Checkly's, through Vercel; Datadog's synthetic browser tests): a check with
`browser`, a Playwright script (the body of an async function given `page`, `context` and `url`,
at most 16 KiB), loads its `path` in Chromium, checks `status` and `contains` against the page,
then runs the script, which fails the check by throwing (`await page.getByRole('button', { name:
'Sign in' }).click()`; Playwright's own timeouts are the check's `timeout_s`, 1–120). Every 300–3600
s, it goes down and comes back as any check does, saying the script's error. It runs in a container
of roll's checker image (`browser`: Playwright's own `mcr.microsoft.com/playwright:v1.65.1-noble`,
which holds the browsers, with the pinned `playwright-core` library and roll's runner), built
once a service by its builder, on the environment's network with none of the app's variables, 1
vCPU and 1 GiB, metered to the service as a run is. The page's requests to the environment's host
are fetched through the apps listener by Playwright itself (`route.fetch`, so neither roll's
address nor the token is the page's; anything else the page loads goes directly), each with a
token of the run's own, which lets them past the environment's gates as other checks go and opens
nothing once the run is done; otherwise the page is a visitor's (the environment's `routes` and
skew protection apply, so a form posting to a routed `/api/*` reaches that service). A failure says Playwright's error and what it was waiting for, and
keeps the page's screenshot and Playwright's trace (recorded through the run, with its DOM
snapshots and network) in object storage in place of the last failure's: `GET
…/checks/{check}/screenshot` (PNG) and `…/trace` (a zip for `npx playwright show-trace` or
trace.playwright.dev), the links beside the error in Alerts, `roll apps checks --screenshot NAME --out
shot.png` and `--trace NAME --out trace.zip` (binary: to a file or a pipe, never a terminal; `roll
apps checks` alone lists the checks as they stand), the check's `failure_at` saying when
(in the owner's memory, so a takeover forgets it; the files stay). They go with the environment.

Each run also measures the page in the same Chromium (Lighthouse's lab metrics, Netlify's
Lighthouse plugin): its largest contentful paint and cumulative layout shift as Chromium records
them, its time to first byte, its weight (every response's encoded body as the network carried
it, a stream's never waited for) and its requests, all in the check's `metrics` and on its line in
Alerts. Past one of its `budgets` (`{lcp_ms, cls, ttfb_ms, kb, requests}`, any of them) is a verdict
of its own, `over_budget` (`over its budget: LCP 3210 ms > 2500 ms`): on an uptime check it's said
on its state but never down (the page answered: no `check.down`, no status page incident), while a
preview head's or a canary's check fails on it, as on a broken flow.

On a preview (Vercel's deployment checks with Checkly): each deployment that goes live in a pv-
environment runs the production environment's browser checks once, against its own URL, so a
change that breaks a flow fails at review rather than on production's canary. They never hold
the preview's `ready`. Its `check_states` lists them, each with `deployment`, the deployment the
result is of: a new head's run clears the last one's first, so until its result (`up` true or
false) names this deployment it hasn't run for it. roll previews folds them into its one status
and sheet (and, with its project rule, holds the landing until they pass).
`api.rs::a_browser_check_runs_its_script_past_the_password`. A check in
Alerts takes a script beside its path ("In a browser"). `a_browser_check_runs_its_script_past_the_password`,
`docker.rs::a_browser_check_runs_in_chromium`, `browser::tests`.

## Heartbeats

An environment's `heartbeats` (Healthchecks', Cronitor's dead man's switches; `PUT
…/environments/{env} {heartbeats: [{name, every_s, grace_s?}]}`, Alerts' "Jobs that report here") watch
things outside roll: a backup on another machine, a job in someone else's scheduler, a device.
Each pings `https://<the environment's host>/__roll/heartbeat/<token>` (GET or POST, `curl -fsS`
at the end of the job) at least every `every_s` (a minute to a week); one that doesn't within
that and `grace_s` (default five minutes) of its last ping, or of being added, is
`heartbeat.missed` once, and the next ping is `alert.resolved` for it. Both go to notification
targets (`heartbeat.missed` is in the defaults), and on-call ones keep an incident per heartbeat.
At most ten. A token is the heartbeat's only credential: shown once, in the answer to the PUT that
adds it (`heartbeat_urls`, a credential in the permissions catalogue: a token that may only write
or deploy adds the heartbeat but doesn't see it), only its SHA-256 kept, and kept by name when the
list is put again.
So a ping gets in where visitors don't (an access token, signing in), but still past the
environment's allow list, firewall and rate limit, and wakes nothing: an idle service stays idle.
Pings and misses are kept in the store's state, so a takeover keeps them and two nodes' passes
say a miss once. A paused environment's heartbeats aren't judged. `heartbeats_ping_and_go_missed`.

## Signed images

Cloud Run's Binary Authorization runs only images a project trusts. In roll, a project's signing
rule (`PUT /v1/apps/projects/{project}/signing`, `roll apps signing --key cosign.pub`,
`apps_set_signing`) names its keys, P-256 public keys in PEM as `cosign generate-key-pair` writes
them, and whether they're `required` (the default). With it required, an image service's deploy
pins its image, then asks the registry for the cosign signature beside that digest
(`sha256-<hex>.sig`, as `cosign sign --key` pushes it): each simple-signing payload is checked
against its blob digest, must name exactly that image digest, and its ECDSA signature must verify
with one of the keys. An image no key has signed fails the deploy before anything switches, and
the deploy's log says which key verified a signed one. The registry is read as the image's pull
is (its login, public addresses only). `required: false` keeps the keys without enforcing; removing
the rule lets any image deploy. Every image that runs with the app's values meets it: each
sidecar's (pinned or not), an image service's again on a rollback, redeploy or promotion (the rule
may be newer than the image), and a sandbox's named image, whose checked digest is what runs (403
unsigned). Setting it is admin; reading it is read. In the dashboard it's Signed images in the
project's settings (`components/workspace/settings/signing.tsx`): its keys, numbered as a
deploy's log names the one that verified, keys pasted or chosen as files, whether it's required, removing the
rule (typing the project's name), and roll's own key to copy. roll's own builds aren't images from a registry
and pass (roll built them from the source), and keyless signatures (Fulcio, Rekor) aren't read
(`api.rs::a_project_that_requires_signed_images_refuses_unsigned_ones`,
`registry.rs::a_cosign_signature_verifies_only_for_its_digest_and_key`).

**Provenance on roll's own builds** (SLSA v1, as GitHub's artifact attestations and Cloud Build's; `roll apps provenance <deployment>` prints it, `--json` the envelope):
each image roll builds gets a signed in-toto statement of what it was built from and how: the
source and revision, the base images' digests the build resolved, the plan's provider and
framework, the Dockerfile's SHA-256 and the build variables' names (never their values), roll's
builder, the deployment and when, with the image's digest as its subject (on a node Docker's
image ID, its config's digest, which is what runs there; the fleet's builds have none yet). It's signed as a
DSSE envelope with a P-256 key roll keeps for the project (sealed; its public key is the signing
view's `roll_key`, made the first time it's asked for) and kept with the image, so a deployment
that reused an earlier build's image has that build's. `GET …/deploys/{dep}/provenance`
(`apps_deploy_provenance`) answers it; verify the signature over DSSE's PAE with `roll_key` (any
DSSE library) and check the subject's digest against what runs. An image service's has none: roll didn't build
it. In the dashboard it's "Proof of where it was
built" on the open deployment (`components/resource/service/deployment.tsx`): the image and its digest, the builder, the source and revision,
what it was built from, the build variables' names, and the envelope to download.
`provenance::tests`, `api.rs::a_build_has_signed_provenance`.

## Vulnerability scanning

Each deployment's image is scanned for known vulnerabilities (Cloud Run's Artifact Analysis,
Render's and Railway's image scans) by the builder, once it's built, pulled or loaded: beside the
rollout, so a deploy is no slower, or before it with `run.block_on` (below). The live deployment
of every environment is scanned again each day on its owner, as advisories come out for the same
packages. The counts by severity are on the deployment (`vulnerabilities`), the findings at
`…/deploys/{dep}/vulnerabilities` (the most severe first, then those with a fix; at most 2,000;
`roll apps deploys --vulnerabilities DEP [--severity high]`), and both on the opened deployment
("Known security holes"). Advisories at high or worse that the
deployment's last scan, else the environment's deployment before, didn't have are
`deploy.vulnerable` (not in the default events: every base image has some on its first scan).

The scanner is Trivy, pinned by digest (`runtime/scan.rs`), on one node's Docker: the image is
saved to a 0700 directory and read as an archive by a container with no network, as rolld's own
user, read-only with every capability dropped (2 GiB, 2 CPUs, 256 processes, its report the one
file it writes, read up to 64 MiB). Nothing in the image runs: its package databases and lockfiles
are a parser's input. Its database is a volume (`roll-apps-trivy-db`) only the download writes,
at most twice a day; when a download fails, the one from before goes on (tried again in ten
minutes), and a scan with none fails (kept as its `error`). One scan at a time per node; a scan
takes a few seconds (4 s for `node:22-slim`, 330 MB). Fargate's builder (CodeBuild) doesn't scan
yet.

`run.block_on: "critical" | "high" | "medium" | "low"` (Settings' "Known security holes",
`roll apps set --block-on critical`) holds
a deploy whose image has one that severe or worse: the scan runs before the rollout and the deploy
fails with how many, the live deployment serving on; one that can't be scanned (a builder that
doesn't scan, a scan that didn't finish) fails too, since a hold that can't look holds. A
rollback is never held: it's the way out of a bad deploy. Changing `block_on` is a deploy in the
permissions catalogue, as any run key that decides what production runs.
The same run lists every package it found and converts that to an SBOM (CycloneDX JSON; Docker
Scout's, GitHub's dependency graph): `GET …/deploys/{dep}/sbom` (`roll apps deploys --sbom DEP
[-o sbom.json]`, and the opened deployment's
"Everything that's in it, as a file"), kept with the scan up to 8 MiB and dropped with the findings when the
deployment is pruned; `sbom: true` on the scan says it's there.
`api.rs::images_are_scanned_and_block_on_holds_a_deploy`, `scan::tests`.

## SLOs

A web service's `run.slo: {objective, latency_ms?, window_days?}` (Cloud Monitoring's SLOs;
Numbers' "Goal", roll.toml's `[app.run] slo`; `roll apps slo` shows the budget) says what share of its
requests must succeed,
not 5xx, over `window_days` (1–60, default 28), and with `latency_ms` what share of its minutes
with requests must keep p95 under it (a window-based indicator: the proxy's minutes keep
percentiles, not each request's time). What may fail is the error budget. `GET
…/environments/{env}/slo` and Numbers' "Goal" show each indicator's share
and the budget left over the window: the last week from minutes, before that from hours (an
hour's latency fails whole when its slowest minute did, the safe side).

Its alert is the SRE workbook's multiwindow, multi-burn-rate one: the budget burning 14.4 times
as fast as the window allows (2% of a 30-day budget in an hour) over the last hour and its last
five minutes, or 6 times over six hours and their last half hour, is `alert.slo` (the indicator,
the rate, which window), judged each minute with the other alerts, once until it slows, then
`alert.resolved`. The short window is what makes it stop soon after the burn does; an indicator
needs 20 requests (or 3 minutes with requests) in it to say anything. It's in the default events,
and an on-call incident is opened as for `alert.errors`. Changing `slo` is a write in the
permissions catalogue: it only changes how the service is watched.
`api.rs::an_slo_shows_its_budget_and_a_fast_burn_alerts`, `slo::tests`.

**One route's objective** (Cloud Monitoring's request-based SLOs on a path filter): `slo.routes`
(at most 5; "Routes with a goal of their own" in Numbers' "Goal")
holds a route to its own `objective` and `latency_ms` over the service's window: a
route as `alerts.routes` names one (a route group as Routes shows it, a path folded the same way,
or a prefix `/api/*`; one method or all). Its minutes are counted apart where the proxy writes
each request's access line (`RouteMeter`, only for the routes an objective names) and written
each minute beside the environment's (`route_metrics`, rolled up by the hour as the
environment's are). Its burn is judged as the service's is, `alert.slo` naming the route and
method, once until it slows (`alert.resolved` naming them), and pages an on-call incident of its
own, apart from the service's; `…/slo` answers each route against the window beside the
service's own, and the goal under Numbers shows them. A route (or a route alert, or a metric
alert) taken out of the settings while it fires is said to clear.
`metrics::tests::minutes_roll_over_and_idle_costs_nothing`,
`api.rs::an_slo_shows_its_budget_and_a_fast_burn_alerts`, `settings-lists.test.tsx`.

## Split tests

An environment's `split: {environment, percent}` (Netlify's split testing; Settings' "Try another
environment on some")
serves `percent` (1–99) of its visitors from another environment of the same service: production
against a `beta` environment that follows another branch, say. A visitor is kept on one side by
the `roll_bucket` cookie a gradual rollout already uses (0–99, a day; taken off before the app
sees cookies): the split takes the top buckets, a rollout's canary the bottom ones, so the two
only overlap past 100 together. The other environment answers past its own access gate (this
environment's let the visitor in; its own firewall and rate limit still apply), its requests in
its own access log and Numbers, so each side's errors, latency, visitors and custom events read
apart. roll's own scheduled calls and a deployment's own URL never split, nor does a request
another environment sent (no chains). A static site on the other side skips its own `service:`
rewrites, as any rewritten request does. Production's split goes only to another of its own
environments, never a preview (`pv-`, ephemeral) or an untrusted one (they run code from outside
the repo, or on a lower bar), and setting it, moving it or giving it a larger share asks step-up
("Permissions and MCP"; review 30, finding 5). `api.rs::a_split_test_serves_its_share_from_another_environment`.

## Traffic mirroring

An environment's `mirror: {environment, percent}` (Envoy's request mirroring, a split test's
quiet cousin) copies `percent` (1–100) of its GET and HEAD requests to another environment of
the same service, past that environment's gates, and drops the copy's answer (30 s at most), so a
new version sees production's real reads without a visitor seeing it: its errors, latency and
logs read apart in its own access log and Numbers. The visitor's request goes on untouched and
first. Nothing with a body is copied (a write must never happen twice), nor an upgrade, roll's
own scheduled call, a deployment's own URL or a request another environment sent. A copy is
marked as roll's own (`X-Roll-Mirror`, taken off any visitor's request), so the target counts
it as no page view and its rollouts never judge it. A node has at most 64 copies in flight; past
that, a request isn't copied, so a slow or sleeping target never piles them up. A copy never
carries the visitor's `Cookie` or `Authorization` (their session or credential is production's,
and the target is another environment). Production's mirror, as its split, goes to none of its
previews or untrusted environments, and setting it, moving it or copying more asks step-up
(review 30, finding 5). `api.rs::a_split_test_serves_its_share_from_another_environment`.

## Work after the answer

A web service sleeps 30 s (`sleep_after_s`) after its last request, frozen or stopped, so work it
does after answering (an email, a webhook, a telemetry flush) would be cut off part-way. Each of its
instances has `ROLL_AWAKE_URL` (sealed, on the apps listener, the environment's `rlr_` instance
token as the OIDC address's; Vercel's `waitUntil`): `POST $ROLL_AWAKE_URL?instance=$ROLL_INSTANCE&for=S`
(1–900 s, default 60; a longer hold it has stays) keeps that instance from being suspended, put to
sleep or scaled in until the hold ends, and answers `{held_until}`. It runs on the service's owner,
where its instances are; another instance's name or a wrong token is a 404. A held instance is
metered as any running one. An app that can't be changed to ask can set `run.busy_cpu` (1–100;
Railway's sleep that watches what the app is doing; Settings' "Stay awake while CPU is over", `roll apps set
--busy-cpu 20`): an instance measured over that percent of its CPU (its sidecars' included, as
`cpu_target` counts) is held the same way, until it's been under it for 30 s, and the environment's
log says `<instance> kept awake: CPU at N%` when a hold by CPU begins. Only what the runtime measures
counts (Docker's cgroup; Fargate, which bills by size, never holds).
`api.rs::an_instance_held_awake_isnt_put_to_sleep`.

## Instances' identity (OIDC)

An app that reaches a cloud (S3, BigQuery, Azure Key Vault) or roll secrets needs no key of its
own: with `run.oidc_audiences` (Vercel's OIDC federation; Settings' "Who trusts its identity", `roll apps set
--oidc-audience sts.amazonaws.com`, roll.toml), each instance has `ROLL_OIDC_URL` (sealed, on
the apps listener as runtime config's address is) and `ROLL_OIDC_AUDIENCE` (the first). A `GET`
(`?aud=` one of the list) answers `{token, expires_at}`: roll secrets' issuer's token
(docs/secrets.md, "roll's tokens for other products") with `sub =
roll-apps:<project>:<service>:<env>` for that audience, an hour long. An audience the service
doesn't name is a 403, so a token only goes to the relying parties its owner chose. A token is
answered again for a minute per environment and audience, so instances that ask before every
call cost a signature a minute (the issuer counts rather than logs repeats), and a key
rotation, a project that stops standing for the service or an environment that turns untrusted
takes effect within that minute. The URL's token is the environment's (as runtime config's
address is): any of its instances gets its tokens, nothing else does. It's apps' own kind of roll
secret (`rlr_`, checksummed, in `roll_auth::credentials::SECRET_PREFIXES`), so scanners know it:
found leaked (roll code's landings, GitHub's secret scanning), the address reads nothing at once
and the live deployment runs again (a rollback to itself: its own image and settings, never
frozen; variables staged since go with it) to hand the instances a new one
(`Apps::revoke_leaked_address`; the environment's log says when it can't, paused or capped, and a
deploy then does it). Runtime config's
address and the trace intake's token are `rlr_` too (older `rlc_` and `rlx_` ones, on instances
deployed before, still work): a leaked config address is rotated (the old one reads until the
redeploy it starts is live), a leaked trace token is replaced at once, each with the same
rollback. The
issuer gives nothing to an untrusted preview (a fork's pull request) or for a service its
project doesn't stand for (a 403 saying why), and a deployment without roll's public URL answers
503. An audience on the apps domain (an environment's URL, what roll's signed pushes and scheduled
calls name) is a 403, so no service can sign a call to another, and so is `roll-apps-dns`,
however it's cased (what roll writes a domain's records at Route 53 and Cloud DNS with: "Custom
domains"). Trust the exact environment in a cloud's policy (`roll-apps:<project>:<service>:production`),
never `…:*`, which takes trusted previews' tokens too. Not yet: a per-request header for web
services (Vercel's `x-vercel-oidc-token`): the URL is one local `GET`.
`api.rs::an_instance_reads_its_oidc_token_for_an_allowed_audience`, and through the real issuer
rolld's `secrets::tests::a_service_gets_an_issuer_token_only_from_a_project_that_stands_for_it`.

## Runtime config

An environment's `config: {key: value}` (Vercel's Edge Config and feature flags; Settings'
"Values it reads while it runs", `roll apps env --set 'config={"new_checkout":true}'`) is values its
instances read while they run, changed without a deploy: a flag, a banner, a rate. At most 200
keys and 64 KiB. Instances get `ROLL_CONFIG_URL`, a token URL on the apps listener as traces'
intake is, sealed as a credential. Setting the first config needs one deploy to give them the
address; changes after that need none. `GET $ROLL_CONFIG_URL` answers `{version, config}` with
the version as its ETag. `If-None-Match` with that version answers 304, and with `?wait=S` (at
most 25 s) it waits for the next version first, so an app keeps a long poll open and has a change
within a quarter of a second. A node holds at most 64 long polls an environment, and each
re-reads only the version; past that, a poll answers at once. Emptied (`config: null`), the
same address answers `config: null`: running instances keep it, and it goes only with the
environment. A deleted service's answers nothing. It's read from the store, so any node answers. A wrong token is a
404, as any path that isn't one. A leaked address is rotated (`POST …/config/rotate`, a new one for
"The address it
asks" there, `roll apps env --rotate-config`): a new token, audited, and the old one keeps
reading only while instances started with it may run, which is while the environment's live
deployment (of the service, or of its site's functions service) was made before the rotation. The
redeploy that hands out the new address ends it; an older deployment still answering (at its own
URL, as skew protection's target, or draining) reads nothing from then on. A second rotation
waits for that redeploy (409), so the address live instances use is never dropped. A change is in the audit trail with what changed
(`audit.environment`, `config`). Setting it on production is deploy-level, as any production
setting is. A static site's edge functions read their site's config as `context.config` (and
`Roll.config()` for Vercel-style middleware) with no fetch of their own: the functions server
keeps it current with the same long poll. Its functions service gets the site's
`ROLL_CONFIG_URL` at its own deploy. `api.rs::runtime_config_changes_without_a_deploy`,
`docker.rs::a_static_sites_functions_build_and_answer` (a change seen by a function, no deploy).

## Snippets

An environment's `snippets: [{at: "head" | "body_end", html}]` (Netlify's snippet injection;
Settings' "Code in every page") puts HTML of its own in every page the proxy answers, so an
analytics, consent or chat tag needs no code change and no deploy. A `head` snippet goes
before `</head>`; a page without one gets none. A `body_end` snippet goes before `</body>`, or
at the end of a page without one. Pages are what Web Vitals' tag goes in: a browser's page load
answered 200 with uncompressed HTML, whether static or the app's. Nothing else is touched, and
the app's ETag turns weak since the bytes changed. A page with snippets is always fetched whole
(compression off for it, its `If-None-Match` dropped), so a browser never keeps one from before
a snippet changed. At most five, each up to 16 KiB. They're the
owner's own text, written as given, and setting them on production is a deploy-level change, as
any production setting is. A change takes effect on the next request (the environment's gate
is read again).
`api.rs::an_environments_headers_are_on_its_answers`, `feedback::tests`.

## The app's Prometheus endpoint

An app that already exposes Prometheus metrics doesn't need an OpenTelemetry SDK: `run.metrics:
{port?, path?}` (Fly's `[metrics]`, imported from fly.toml; Settings' "Numbers for Prometheus") has the
owner GET `path` (default `/metrics`) on `port` (the app's own by default; a worker names one) of
each running instance every 15 seconds. A suspended or sleeping instance isn't scraped, so a
scrape never wakes anything or keeps it up. The text format is read with bounds (4 MiB an answer,
2,000 series a scrape, 16 labels a series, names and values cut): counters (and `_total` names
with no type) are rates, gauges values, histograms and summaries their sum and count (a mean;
buckets and quantiles aren't kept). Each series gets an `instance` label. They go where an SDK's
OTLP metrics go, so Numbers' "Your app's own numbers" and `…/app-metrics` show both alike. The
metrics port is published as a custom domain's is, never in a closed environment. A scrape that
fails is said once in the environment's log, until one works. Changing `metrics` is a write: it
only changes how the service is watched. `api.rs::an_apps_prometheus_endpoint_is_scraped`,
`prom::tests`.

Counts of its own log lines are metrics too (Cloud Logging's log-based metrics): `run.log_metrics:
[{name, pattern}]` counts, each minute with the other alerts, the lines of its output (stdout and
stderr, never roll's) that match `pattern` (the same search as a log alert's) and keeps the count as a gauge named `name`
(labelled `source=log`) beside what it scrapes or its SDK sends, so "Your app's own numbers" shows it
and a worker's `scale` can follow it. At most ten; Settings' "Counted in its log" takes each with
its name. `api.rs::an_apps_prometheus_endpoint_is_scraped`.

## Status pages

A project's status page (Better Stack's, Instatus'; the project's roll apps settings → Status
page, `PUT /v1/apps/projects/{project}/status-page {title?, items?}`) is a public page of its
uptime checks and heartbeats on a name of its own, `status-<slug>.<domain>`: each one up or down
now, its uptime and its last 90 days by day (a day with a failed check or a missed heartbeat
red, one with only passes or pings the accent, one with neither empty), and `/status.json` with
the same. Without `items` it shows every check and heartbeat of the project's environments (never
a preview's); with them, those (at most 50). Nothing private is on it: a service's and a check's
or heartbeat's names only, never a path, an address, a status code, an error or a log line. The
days are counted as each check runs and each heartbeat pings or is missed (`status_days`, kept 90
days, gone with the service), and whether each is up or down now is kept beside them, so every
node answers the same. A check reads down only once it has failed `fail_after` times in a row, as
its `check.down` does, never after one failed try, and degraded while it's slow (`degraded: true`
in `/status.json`). A changed page keeps its name; taking it down
frees it and deletes its incidents. Answers are cached by browsers and the edge for 30 s. The node
keeps each page's rows and incidents for 10 s, forgotten at any change, so a crowd of visitors
reads the store once; a path that isn't the page, `/status.json` or `/feed.xml` reads nothing.
`api.rs::a_status_page_shows_the_projects_checks`.

Incidents are on it too. A check going down or a heartbeat missed opens one ("web · home is
down", or "web (staging) · home is down" outside production, investigating, one open per check or
heartbeat however often it's said), only for what the page shows (its items, never a preview's).
Coming back closes it, even on a node that took the service over: "up" is read against what the
store last said, not the node's memory. A minute's sweep closes the ones nothing will close any
more ("It's no longer checked."): the check or heartbeat removed or off the page, its environment
paused or in maintenance, its service deleted. A person posts their own (`POST …/status-page/incidents {title, state?, text}`) and
updates it (`…/incidents/{id}/updates {state, text}`: investigating, identified, monitoring,
resolved; the project's Settings → Status page lists them and updates an open one).
A scheduled maintenance (Better Stack's, Instatus's) is an incident posted `scheduled` with
`starts_at` and `ends_at` (in the next 90 days, at most a week long; in the dashboard with when it begins and
ends, `roll apps status-page --incident … --starts … --ends …`): the page lists it ahead
with its window, the minute's sweep moves it to `maintenance` at its start ("Under scheduled
maintenance") and resolves it at its end, each said as an update; a person can update or end it
early (`a_status_page_shows_the_projects_checks`). The page lists the open ones and the last 90 days' with their updates, `/status.json`
has them, and `/feed.xml` is an Atom feed of every update, newest first, for readers and chat
apps that follow feeds. Text is text: never markup on the page or in the feed. An incident takes
100 updates; a resolve always goes through. Resolved incidents go after 90 days.
From the CLI, `roll apps status-page` shows the page and its incidents. `--title` and
`--item web/production/check:home` make or change it, and `--delete` takes it down.
`--incident "Slow checkouts" --text …` posts one, and `--update inc_… --state resolved --text …`
adds an update.
`api.rs::a_status_page_shows_the_projects_checks`.

A page can answer on a domain of its own too (`POST …/status-page/domain {hostname}`, one name a
page; the same section's "A domain of yours", `roll apps status-page --domain
status.acme.dev`): pending until its DNS checks out as a custom domain's does (a CNAME to the
page's `status-<slug>` name, or the `_roll-challenge` TXT, which a shared CNAME target needs),
checked at once (`…/verify`, `--verify-domain`) and every minute after, then given its
certificate in the same pass as custom domains, and among the hostnames the edge holds
certificates for (the provider asked again only while one is coming). No service, preview
domain or other page can take its exact name, nor it theirs, and it answers before any wildcard
that covers it. A claim not verified in a week expires, as a custom domain's does, and a removed,
replaced or expired one is released at the certificate's provider. Once verified it stays, whatever
DNS says later. Each node keeps the verified names a second, so a visit reads only the page.
Taking the page down removes it. `api.rs::a_status_page_shows_the_projects_checks`.

## Visitors

Visitors and page views (Vercel's Web Analytics, Netlify's, Plausible's way: no script to add, no
cookie, nothing kept about a person) come from the access log the proxy already writes:
`GET …/environments/{env}/analytics?minutes=` (an hour to a week, default a day), `roll apps
analytics`, and Numbers' "Visitors". A page view is a browser's page load
(`Sec-Fetch-Dest: document`, else `Accept: text/html`) answered 2xx or 304, cached answers
included; an API's calls aren't. A visitor is an address and user agent on one day, counted in
memory for the answer and never stored. The access line gains `page`, `ref` (the referring site's
host when it's another site: never the referrer's path, which can carry tokens) and `country`
(the edge's `CF-IPCountry`, on the fleet). Top pages, referrers and countries come with a series
(5-minute, hourly or 6-hourly points). An answer reads at most the newest 200,000 requests (`cut`).

Campaigns, devices and events (Vercel Web Analytics', Plausible's): a page view that came with
`utm_source`, `utm_medium` or `utm_campaign` keeps those three on its access line (lowercased, at
most 100 characters each; nothing else of the query, which can carry tokens), counted as
`campaigns` with their views and visitors. `devices` reads the user agent already on the line as a
browser, an operating system and a class (`mobile`, `tablet`, `desktop`, or `bot` for crawlers,
`curl` and headless browsers), by the tokens browsers send, no version list kept. Custom events:
a page posts `{name, props?, path?}` to `/__roll/event` on its own host, or loads
`/__roll/track.js` and calls `roll.track("Signup", {plan: "pro"})` (a beacon, or a keepalive
fetch). An event is a name (1–100 characters) and at most ten properties (a-z, 0-9, `_` and `-`
names; strings, numbers or booleans as text of at most 200), kept as a line of the environment's
`events:` log with its route and the edge's country, nothing about the visitor; anything else is a
400, more than 1,200 a minute an environment a 429. It goes through the environment's gates (allow
list, firewall, rate limit, access) as a page does. `events` lists the 20 most counted names, each
with its properties' five most common values (500 names, 20 properties a name and 500 values
a property counted apart at most, so beacons that invent keys can't make a read hold millions).
Numbers' "Visitors" and `roll apps analytics` show them.
`analytics_count_page_views_and_visitors`, `track::tests`.

## Caching answers

A web service's answers can be kept and answered by roll (Vercel's CDN with `s-maxage` and
`stale-while-revalidate`, Netlify's and Render's edge caching) when its app says a shared cache may
keep them: `CDN-Cache-Control: max-age=N` (RFC 9213, which only shared caches read), else
`Cache-Control: s-maxage=N`. The owner's proxy (`resp_cache.rs`) keeps a 200's body (at most
1 MiB, its length known) per environment, path and query, and the request headers it `Vary`s
on, and answers the next GET or HEAD from it after the allow list, firewall, rate limit and
access checks but before anything wakes: a sleeping service answers its cached pages asleep, and
costs nothing for them. A stale answer within `stale-while-revalidate` is answered while one
background request fetches it again (marked by a request extension no client can send). Never
kept: `private`, `no-store`, `no-cache`, `Vary: *`, an answer that sets a cookie (roll's own
affinity and rollout cookies go on after it's kept). A request with `Authorization`, a
deployment's own URL, a gradual rollout's environment and a preview's feedback page never use it.
It's bounded (32 MiB and 2,000 answers an environment, the least recently used going first),
emptied whenever the live deployment changes, and lives on the owner (a takeover starts empty).
What an environment with a password, a sign-in or an allow list answers is its visitor's own
(`public::visitors_own`): `Cache-Control` says `private` instead of `public` and `s-maxage` (the
age for the browser stays, and so does `no-store`), and `CDN-Cache-Control: no-store` tells a CDN
in front of it, whatever the app, a file or a header rule says.
Only the routed deployment's answer is kept (`EnvLive::cache_from`): not one that left the old
deployment after a switch, none while a canary takes part of the requests, and a gradual
rollout's last step keeps the canary's before its promotion (review 29, finding 5).
Answers say `X-Roll-Cache: HIT`, `STALE` or `MISS` with `Age`, and a cached answer's access line
is `by: cache`. An app revalidates on demand (Vercel's and Netlify's on-demand revalidation):
`POST …/environments/{env}/cache/purge {paths?, tags?}` or `roll apps purge [PATH…] [--tag T…]`
drops those paths' answers (any query; `/blog/*` is a prefix), the answers tagged with those tags,
or all of them, on the owner. Tags (Vercel's, Netlify's and Cloudflare's cache tags, Fastly's
surrogate keys) are what the app's answer named in `Cache-Tag`, `Netlify-Cache-Tag` or
`Vercel-Cache-Tag` (comma-separated) or `Surrogate-Key` (space-separated): at most 128 an answer,
matched in any case, so a CMS's webhook can drop every page showing product 42 with
`{tags: ["product-42"]}`. Those headers are the cache's: they never reach a visitor. Settings'
"Cache" has the same purge (all of it, or only some paths or tags). A Next app's shared cache is
purged with it ("Next.js across instances"): a
purge of everything empties it, tags (as given: Next's are case-sensitive) are expired, and a
path's own tag too (`/blog/hello` is `revalidatePath("/blog/hello")`, `/blog/*` the layout's).
Not yet: caching across nodes.

## Maintenance and draining

An environment in maintenance (Render's maintenance mode; Settings' "Closed for maintenance", `roll apps
env --maintenance [NOTE]`, `--serve` to end it) answers its public names with roll's 503 page,
the note as text (never markup), `Retry-After: 30`, and wakes nothing, so a sleeping service
costs nothing meanwhile. A deployment's own URL still answers, to try a fix first; the private
network is untouched. The setting is kept with the environment's live state on its owner, read
from the store once, so a request pays nothing for it.

A web service's `run.timeout_s` (1–3600, Cloud Run's request timeout; `roll apps set
--timeout`) is how long a request has until the app answers: past it the visitor gets a 504 and
the access log a 504. It runs to the answer's head, so a WebSocket or a stream that has begun is
the app's to keep. Unset, it's 300 s (Cloud Run's default; Heroku's router gives 30): a hung
upstream call answers 504 rather than holding a request, and an instance, up for good. An app
that answers a slow upload or a long report later than that sets its own.

`run.drain_s` (1–300, Render's `maxShutdownDelaySeconds`; `roll apps set --drain`) is how long
an instance being replaced (a deploy, a promoted or aborted canary), scaled in or put to sleep
gets: its
requests in flight finish, then SIGTERM, and SIGKILL when the time is up (a second after SIGTERM
at least). Unset, 30 s. Each instance has its own window, so a slow one doesn't use up
another's.

An environment's own pages (Heroku's error and maintenance pages, stored rather than fetched, so
no request waits on another site): `PUT …/environments/{env} {pages: {error?, maintenance?}}`,
`roll apps env --error-page FILE --maintenance-page FILE` (`--roll-pages` to go back), or
Settings' "Pages and code of your own". Each is HTML of at most 64 KiB, served as it is, with roll's status and
`Retry-After`, never cached: `maintenance` in maintenance, `error` for the 502, 503 and 504 roll
answers while the app can't answer, wake or start in time. Only roll's own pages are replaced
(they're marked inside the proxy); the app's own 5xx answers go out as the app sent them.

## Pausing

Sleep scales a web service to zero, and its next request wakes it; a worker or a cron service
has no request to wait for, so sleeping isn't stopping (a worker's floor starts it again). A
paused environment (Render's Suspend, `heroku ps:scale worker=0`; `PUT …/environments/{env}
{paused}`, `roll apps env --pause` / `--resume`, the service page's Pause and Resume) runs
nothing until it's resumed: its instances stop and the reaper keeps no floor, a job or a cron
run going is canceled, a request gets roll's 503 "Paused" page and wakes nothing (a private
caller neither; a static site's files and rewrites and a deployment's own URL neither), and that
page is metered as a request, not the app's error (no 5xx alert for an environment its owner
stopped; maintenance's page the same). Deploys, redeploys, promotions, rollbacks and jobs are
refused (409), a deploy queued before it doesn't build and one building doesn't go live, a push
to its branch is logged and not deployed (one waiting for its checks too, ended rather than
deployed late), the tag and secrets watches pass it over (acted on once it's resumed), and a
cron run that falls due is skipped, its schedule moving on, so resuming doesn't make the missed
ones up. `cron_fires_on_its_schedule_and_skips_while_the_last_run_goes`. It's the spend limit's path for one environment: the flag lives with the
environment's live state on its owner, read from the store when that state is loaded, so a
takeover keeps it paused. `a_paused_worker_stays_stopped_until_its_resumed`.

## A password for an environment

An environment's `access: {password}` (Vercel's and Netlify's password protection; Settings'
"Open to": "Whoever knows a password") lets in visitors who type it, for a client or a reviewer
without a roll login
or the link: a page load without a session gets roll's page asking for it (a 401, nothing woken),
whose form posts to `/__roll/password` on the environment's host. The right password sets a
host-only `HttpOnly; SameSite=Lax` cookie, `roll_pass_<env>`, signed for seven days under a key
every node shares and over the password's hash, so a new password ends every session; the cookie
is taken out of what the app sees, as the access token's is. Only an argon2id hash is kept (the
same parameters as roll storage's IAM passwords; PBKDF2-HMAC-SHA256 in a FIPS build, which moves
an argon2id hash at its next right password: docs/secrets.md, "A FIPS build"), never returned: the environment says only
`password: true`. Each client gets ten tries every ten minutes per environment (then a 429 with
`Retry-After`); the right one clears its count. The token link, signing in and the bypass secret
still let in whoever they let in; a request that isn't a page load gets the plain 401.
`api.rs::a_password_lets_visitors_in`.

## Signing in to an environment

`access: {signed_in: true}` (Settings' "Open to": "People in this project", `roll apps env
--signed-in`) lets in people signed in to roll who can open the project, as Vercel's
Authentication, Cloud Run's IAM invoker and Netlify's team access do, instead of a link everyone
shares (`visit.rs`):

- **Sent to sign in.** A page load with no session of the environment's own goes to
  `/dashboard/apps/visit` on roll's dashboard, before anything wakes; anything else is a 401. The
  app's host never sees roll's session cookie (another site), so the dashboard asks
  `POST …/visit` as the person for a one-use ticket (a minute) to the page they wanted. It's
  only for a URL at one of the environment's names (its hostname, an active custom domain), and
  only for a person's own roll login (`ses_…`), never a token. The ticket's URL is built from
  the environment's own scheme and port (roll's, as its URL is), with only the path and query
  taken from the page asked for: `to=http://<host>:<another port>/` can't send the ticket over
  plain HTTP or to whatever else listens on that address.
- **A session of its own.** The ticket goes back to the environment's host
  (`/__roll/visit`), which trades it for a host-only HttpOnly cookie, `roll_visit_<env>`, for 12
  hours, and sends them on. The app never sees the cookie. Tickets and sessions are kept by
  their SHA-256; the owner remembers a session it read until it ends.
- **Who.** rolld's gate lets only admins into roll apps' routes today, so today it's an
  admin; once roll apps serves people, it's whoever may open the project (rolld's
  `AccountsVisitors`, the one place that says). A ticket is only given to them, and a session
  asks again every 5 minutes (`visitor_recheck`): an account disabled, deleted or no longer an
  admin is turned away at its next look after that, and its session is gone. The ticket and the
  session keep the roll login that asked for them, and the recheck asks that it's still live
  (`Visitors::session_live`: signing out of roll, or revoking one's sessions after a lost laptop,
  ends what it opened within the same 5 minutes); a session from before logins were kept ends. Changing the
  environment's access ends every session. A token (`access.token`) still works alongside it,
  as does the bypass header for CI.

`api.rs::a_signed_in_person_gets_into_a_gated_environment` follows a page load to the
dashboard, a ticket only for a person and only to the environment's names, the ticket used
once, the session the app never sees, the person losing the project ending it, the roll login
ending it, the ticket's URL on the environment's own scheme and port, and a new access ending
it.

`access: {sso: {provider, allow}}` lets in people GitHub or Google vouches for, who needn't be
roll's (Cloud Run's IAP, Cloudflare Access): an internal tool for everyone at `@acme.com`, or a
GitHub organisation's members (`org:acme`; GitHub only), or named people (`ada@acme.com`), up to
100 entries. A page load with no session goes, before anything wakes, to roll-accounts' sign-in
with that provider as a visit (`GET /v1/accounts/oauth/{provider}/visit?r=…`, docs/accounts.md,
"Visitors"), with a request apps signs for this environment, host and page, for ten minutes;
GitHub is asked to read their organisations only when `allow` names one (`read:org`). The
provider's verified email (and organisations) come back to roll apps (`Apps::admit_visitor`,
through rolld's `AppsVisitGate`), which checks the signature and the environment's current
`allow` and gives the same one-use ticket a roll sign-in gets, back on the environment's own host;
anyone else gets roll's page saying their address isn't let in. No account of roll's and no
session of roll's comes of it. A session keeps what let them in, and the recheck
(`visitor_recheck`) ends it once that entry leaves `allow`; changing the environment's access
ends every session, as ever. With `signed_in` too, the provider's sign-in is the one offered.
A node without roll's accounts refuses `sso` (409).

**Who's signed in** (Cloudflare Access's sessions and logs, IAP's audit logs):
`GET …/environments/{env}/visitors` lists the sessions still going, newest first (who: a
provider's verified email or a roll person's id; how: GitHub, Google, their organisation's SSO or
roll; the entry that let them in; since and until), Settings' "Who's signed in now", where one is
signed out, and `DELETE …/visitors/{id}` ends one at once (the owner forgets it; audited as
`audit.visitor.signed_out`). Every session opened is `visit.admitted`, and someone a provider
vouched for whom access turns away is `visit.denied`, once in ten minutes a person, so a stream
of tries can't fill the log; neither is notified by default (a SIEM's webhook can ask). MCP's
`apps_visitors` and `apps_end_visit`. `api.rs::a_provider_signs_visitors_in_by_their_domain_or_organisation`.

**An organisation's own identity provider** (IAP's and Cloudflare Access's Okta and Entra ID):
`provider: "sso"` signs visitors in through roll-accounts' SSO connections (docs/accounts.md,
"SSO"), the one that answers for their work email's verified domain. They're asked their email on
roll's page first (`GET /v1/accounts/sso/visit?r=…`), then sent to that connection's provider as
a visit, bound to their browser as any visit is. Its `allow` takes `@domain` and email entries,
and `group:<name>@<domain>`: a group the provider names in its ID token's `groups` claim (Okta's,
Entra ID's when it sends names), counted only for someone whose verified email is that domain's,
since group names aren't unique between organisations and a connection vouches only for its own
domains (`group:Engineering@acme.com`; names in Unicode lower case, as the visitor's groups are,
and without an `@` of their own). A session keeps the entry that let them in, as above, and also
ends at the recheck once the connection is removed or no longer answers for the visitor's domain;
a group's membership is read at each sign-in, so someone taken out of the group keeps their
session until it ends (12 hours) or the entry leaves `allow`. The start is public, so it checks
the request apps signed (and its time) before it costs anything, and visits have throttles of
their own (an address's, an email's, a connection's), apart from sign-ins to roll. "Their
company's sign-in" under Settings' "They sign in with" sets it.
`flows.rs::a_visitor_signs_in_through_their_organisations_sso`,
`api.rs::a_provider_signs_visitors_in_by_their_domain_or_organisation`.

With Google, an `@domain` entry also needs the
account to be that Workspace domain's (the ID token's `hd`): a consumer Google account made with a
work address isn't let in by it. With GitHub, an email is GitHub's verified primary email, which
GitHub never checks again: someone who left keeps it, so prefer `org:` there; and an organisation
is matched by its name, so a renamed or deleted organisation's name, taken by someone else, would
let its members in (put the new name in `allow`). A sign-in is bound to the browser it began in
(as a roll sign-in is): sending someone off to sign in sets a state cookie on the environment's
host (`roll_visit_state_<env>`, ten minutes), its SHA-256 rides in the signed request (or, for
`signed_in`, in the dashboard's `?state=` to `POST …/visit`), the ticket keeps it, and
`/__roll/visit` opens a ticket only in the browser holding that state, so a ticket's link handed
to someone else (signing them in as you) opens nothing. A page whose address is longer than 1 KiB
comes back to its path, else `/`. `/__roll/logout` on any of its hosts signs a visitor out of the
environment (their session ends, its cookie goes).

`access: {callers: ["web", "worker/production"]}` lets other services of the project in (Cloud
Run's invoker, Cloudflare's service tokens): a caller sends roll's own OIDC token for this
environment as `x-roll-caller`, asked from its `ROLL_OIDC_URL` with the audience
`roll-apps:<service id>/<env>` (it lists that in its `run.oidc_audiences`; never a URL, so it's
nothing roll's pushes or schedules sign for). roll checks it with roll-oidc against its own keys
(the signature, issuer, audience and times), that the caller is of the same project, and that
`callers` names it (its name or id, all its environments or `/env` one), and tells the app
`x-roll-visitor: roll-apps:<project>:<service>:<env>`; the token never reaches the app. A token
that doesn't check out is a 401 whatever else the request carries. `callers` alone is a gate (an
internal API only the project's services reach), or a way in beside the others. Up to 20.
`api.rs::another_service_calls_a_gated_one_with_rolls_token`.

`preflight: ["/api/*"]` (Vercel's OPTIONS Allowlist; up to 20 paths, an environment's own field so
setting it never resends the gate's secrets, and kept when `access` changes) lets CORS preflights
(`OPTIONS` with `Access-Control-Request-Method`) to those paths through to the app past the gate: a
preflight carries no credentials, so a page on another of the owner's sites can ask and then call
the API with its own (a token, a session); the call itself still meets the gate.

On HTTPS every gate cookie (`roll_visit_`, `roll_visit_state_`, `roll_access_`, `roll_pass_`,
`roll_challenge_`) is named `__Host-…`, which browsers keep to the host that set it: another
tenant's app under the same apps domain can't plant one. Settings' "Open to": "People you name" sets
it (a provider and
who, `@acme.com, org:acme`), as does `roll apps env --sso github:@acme.com,org:acme`.

The app is told who a sign-in let in: `x-roll-visitor` carries a provider's visitor's verified
email (`access.sso`), or a roll person's user id (`access.signed_in`), on every request of their
session (Cloudflare Access's `Cf-Access-Authenticated-User-Email`). roll removes any `x-roll-*` a
client sends before setting its own, and only roll reaches an instance from outside, so the app can
trust it (another service of the same project, on its private network, could still send one).
It isn't there on the request an edge function's `next()` makes, nor where a route sends the
request to a service another node runs.
Beside it, `x-roll-visitor-jwt` is a token for five minutes the app can check instead (IAP's
`x-goog-iap-jwt-assertion`, Cloudflare Access's JWT; `visitor_token.rs`): ES256, signed with a
P-256 key the environment has for this alone (sealed; never the provenance key, and never another
environment's: a preview's tokens don't verify for production), with `iss` and `aud` the origin the
visitor asked (`https://wiki.acme.com`, no port), `sub` who they are for good
(`sso:<provider>:<subject>`, or a roll person's `usr_…`), `email` when a provider vouched for one,
and `env` (`<service>/<env>`). Every host of the environment serves the
key as a JWKS at `/__roll/jwks.json` (public), so any JWT library checks it: the signature, `aud`
its own origin, `exp`.
`api.rs::a_provider_signs_visitors_in_by_their_domain_or_organisation`,
`roll-accounts/tests/flows.rs::a_visitor_signs_in_for_a_product_without_an_account`.

## Private services

`run.public: false` (Settings' "Anyone can reach it", `roll apps set --public false`) takes a web service
off the internet, as Render's private services: its `up.roll.site` names, its deployments' own
hostnames and its custom domains are 404s like an address nobody has, and `Environment.url` is
null. It's read from the service's settings on each request, so it takes effect at once, not
with the next deploy. The project's services still reach it at `<svc>.<env>.internal` on their
network, which wakes it ("A private caller wakes a sleeping service"). Its previews have no
public URL either.

## Advice

`GET …/environments/{env}/advice` (Settings' Size, where it says what its last week needed, MCP's
`apps_advice`, `roll apps advice`;
Cloud Run's recommender, Render's memory warnings) reads the environment's last week of minutes
and says what to change, each with the `PUT …/environments/{env}` body that does it (one press there): memory
past 85% of its limit in its busiest minute (raise it, before an OOM kill), CPU past 90% in its
busiest minutes (raise it), requests that found every instance busy at `max_instances` (raise it),
and a web service's warm `min_instances` idle in 80% of its minutes (let it sleep; with the month's
saving, what those idle minutes cost; a worker always runs one). It reads the live deployment's
settings (roll.toml's `[app.run]` among them), else what the next deploy would take. roll meters what instances use, not their limits, so a high limit costs
nothing and isn't advice; nothing is said before an hour of running.
`api.rs::an_environments_week_says_what_to_change`.

## Build time by step

A deployment's own GET carries `build_steps` (Vercel's and Netlify's build steps): each of the
Dockerfile's steps (`[2/4] RUN npm ci`, `[builder 3/5] COPY . .`), sending the build context,
exporting the image (to the builder's OCI layout, or with `--load` the tarball sent to the daemon) and writing the project's
layers to roll storage, in order, with how long it ran (`ms`), whether its cache answered (`cached`)
and where the build failed (`failed`). They're read from BuildKit's plain progress as the build
log is written (Docker's and CodeBuild's builds alike), so the log reads as it always did; a
step's own output can't pose as BuildKit's (BuildKit prefixes each of its lines with its step and
a time). Deployments shows them above the build log, each with a bar against the slowest, so a
cold `npm ci` or a cache that stopped answering is the first thing seen.
`api.rs::a_repo_service_builds_its_plan_deploys_on_push_and_rolls_back_without_a_build`.

## Images into the daemon

A build on a project's builder runs in BuildKit's container, so its image has to reach the Docker
daemon after. `buildx --load` sends the whole image as a tarball every time, though a redeploy
changes one small layer (1.7 s of a warm redeploy, "Measured"). So the image is exported to an OCI
layout on disk instead (`--output type=oci,tar=false`), which gets only the blobs it lacks, and
the daemon pulls it from a registry rolld serves on loopback for that one pull
(`crates/apps-control/src/runtime/layout.rs`). The pull skips every layer the daemon has.

- **Safe by construction**: the daemon checks every blob it takes against its digest. A layer
  missing from the layout, or damaged, fails the pull and leaves no image under any name, and the
  build sends its image with `--load` instead (below). A `docker load` of a partial archive is never used: on
  Docker 29.9's containerd store it exits 0 with a tagged image that can't run.
  `docker.rs::a_layout_missing_a_layer_puts_no_image_in_the_daemon`.
- **The registry** listens on 127.0.0.1, on a port the kernel picks, only for the pull. It serves
  one repository named by a random token (`roll-apps-pull/<26 characters>`), and in it only the
  manifests and blobs the pull's image reaches, by digest: no tags, no listing, nothing else in
  the layout, no other project's. GET and HEAD only. A manifest is read whole only up to 4 MiB and
  checked against its digest before anything is served. A blob is served at its descriptor's
  length, from a file of exactly that length opened without following links. A connection has
  10 s to send its request, and the pull has 10 minutes.
  `layout.rs::the_registry_serves_one_image_to_get_and_head_and_nothing_else`.
- **Over plain HTTP**: Docker treats `127.0.0.0/8` as an insecure registry range by default
  (`docker info`'s `InsecureRegistryCIDRs`). The containerd store still tries TLS first and goes
  on over HTTP only when the answer is HTTP, so the registry answers a TLS hello with a plain
  `HTTP/1.1 400`.
- **Builds never reach it**: BuildKit runs on a network with no address of the host's and no route
  out ("Builds"), and a container's 127.0.0.1 is its own. ai-server has `route_localnet` off on
  every interface, so no packet from a bridge reaches the host's loopback. Nothing roll runs uses
  the host's network. The token keeps out callers that can't list the host's processes: it's in
  `docker pull`'s arguments (`/proc/<pid>/cmdline`) for the pull's few seconds, so a local user of
  the host could fetch that image meanwhile. A fleet node has no such user, and the `docker`
  group sees every image anyway.
- **The layouts** are one per build at a time on each builder
  (`<home>/apps/layouts/<builder>/<n>`): two builds of one project never write to one layout.
  After a pull, a layout keeps only that image's blobs (the daemon has the image; only its blobs
  spare the next export writing them again). A project's go with its builders, and the build
  networks' sweep (every ten minutes) removes those of no project and any no build used for a
  day. So a node keeps at most one image per build slot of each project that built in the last
  day, beside BuildKit's cache and the daemon's own copy.
- **Where it can't work, `--load`**: a daemon that isn't on a local socket (a remote host), a
  rootless one (its loopback is its own namespace's), one whose insecure ranges leave out
  `127.0.0.0/8` (`docker info`, asked once a process), the daemon's own BuildKit (no project
  builder), and CodeBuild (it pushes to ECR). A pull that fails anyway removes the layout and
  sends that build's image with `--load`, from the build just made (all cached: never
  `--no-cache` again), within the build's one timeout. After three pulls in a row whose registry
  got no request (the daemon couldn't reach it), the process uses `--load` for ten minutes, then
  tries again; a failure of the image's own (another platform's, too deep) counts for that build
  only. A canceled deploy stops its pull.

## Image size and cold starts

A deployment says its image's size (`image_bytes`, where the runtime can say: Docker's image
inspect; Fly's release sizes), shown beside it in Deployments; a deploy's log says it, with a hint
past 1 GB (a slimmer base, a multi-stage build), since a large image is pulled and started more
slowly every time. A cold start is told in parts (Cloud Run's startup latency): the environment's
`last_cold_start` `{ms, runtime_ms, app_ms}` (the runtime bringing the container up, then the app
until it answered), and the same in its log line (`cold start: … answered in 420 ms (the container
up in 180 ms, the app answering 240 ms after)`): which half to make faster.
`api.rs::an_image_service_scales_to_zero_and_wakes_on_the_first_request`.

## Instance events

What an environment's instances do is an event with its reason (Render's "scaled 1→3 (CPU 85%)",
Heroku's autoscaling events), recorded on the environment's owner at its next tick:
`scale.out`/`scale.in` `{from, to, reason}` (requests at its concurrency, CPU, memory or p95
against its target, its backlog, fewer requests; a run of steps the same way is one event, from
where it started to where it ended: a step within five seconds of the run's last one joins it, so
the run's event is recorded five seconds after its last step, whichever reaper pass saw each step), and `instance.crashed` `{instance, reason}` (an exit code, an
OOM kill, a failed health check: each crash, not only a loop of three). They're in the Events
feed and go to a notification target that asks for them (none does by default).
`api.rs::a_web_service_scales_on_its_cpu` (scale.out), `a_crashing_worker_restarts_and_its_crash_loop_is_one_event`
(instance.crashed).

## Scaling on CPU and memory

A web service scales on its requests (`concurrency` per instance); with `run.cpu_target` (10–100,
Render's target CPU, `roll apps set --cpu-target`) it scales on CPU too: the owner keeps a minute
of its awake instances' measured CPU against what they could use (`run.cpu` each), and while the
average is over the target another instance starts, one at a time, with a fresh minute to judge
it by (the need it had is kept meanwhile, so the new one isn't taken straight back in). Fewer
stay once the instances left would be under the target, through the same scale-in as requests
(`scale_down_after`). Only measured CPU counts: Docker's cgroup, not Fargate's tasks. On real
cgroups (`a_busy_instance_brings_another_on_its_cpu`, `--docker`): a quarter-CPU busybox kept busy
read "CPU at 100% of the 50% target" and got its second instance 11 s after it was made.

On its answers' time too (Heroku's response-time autoscaling): with `run.latency_target_ms`
(50–60,000; Settings' "When answers are slower than", `roll apps set --latency-target MS`), the proxy
keeps each window's answer times (to their
headers, in the 2^¼ buckets a rollout judges by), and a window's p95 over the target (with at
least 20 answers) asks for `awake × p95 / target` instances, started one at a time as for CPU;
scale-in is the same. It sizes for slowness that more instances fix (queueing, CPU); a slow
database isn't fixed by more of them, so it's best beside `max_instances`.
`api.rs::a_web_service_scales_on_its_cpu`.

`run.memory_target` (10–100, Render's target memory, `roll apps set --memory-target`, Settings'
"When memory is over") does the same on memory: the minute's memory in use against the instances'
`memory_mb`, so a memory-bound Node or JVM app scales out before it runs out of memory. With both
targets, whichever asks for more instances decides, and the log says which ("scaled out: memory
at 94% of the 70% target"). Docker only, as CPU. `api.rs::a_web_service_scales_on_its_cpu`
follows both out and back in.


Session affinity (`run.affinity`, Cloud Run's; Settings' "Keep each visitor on one instance", `roll apps set
--affinity true`) keeps each visitor on one instance while it's up and has room: the proxy sets a
`roll_instance` cookie (a digest of the instance's name, taken out of what the app sees), and a
request carrying it goes to that instance before any other. When it's gone or full another
answers and the cookie moves to it. For apps that keep sessions in memory or fan WebSockets out
by instance; the rollout bucket still decides the deployment first.
## Allowed networks

An environment's allow list (Render's `ipAllowList`; Settings' "Only from these networks", `roll apps env
--allow-ip CIDR …`, `--allow-any`) lets only its networks in through the public names, its
deployments' own URLs included. It's the first thing the proxy checks, before access, maintenance
or a wake, on the address the fleet vouches for (`roll_cluster::client_addr`: a forward's signed
client, the edge's, else the peer), an IPv4 client over IPv6 counted as IPv4; a request with no
address is refused. At most 100 networks, kept canonical (`10.1.2.3/8` is `10.0.0.0/8`). It's
read with maintenance into the environment's live state on its owner, so a request reads no row.
The project's private network doesn't go through the proxy and isn't affected.

Firewall rules (Vercel's; "Rules" under Settings' Firewall, `roll apps env --firewall 'deny
/admin/*'`, `--no-firewall`) come after the allow list: at most 50, in order, and the first whose
given fields all match decides, `allow` letting the request in, `deny` answering a 403 that
names nothing of the rule, and `limit` (Vercel's rate-limit rules: `limit 10[:20] /login
method=POST`, `{action: "limit", per_minute, burst?}`) letting each client through at that rate
with its own bucket per rule, a 429 with `Retry-After` past it, so `/login` can be held to ten a
minute without throttling the site (a limit's client is its address, or with `key=header:<name>`
or `key=cookie:<name>`, Vercel's and Cloud Armor's rate-limit keys, that header's or cookie's value,
hashed: an API held to a rate per key, or per session, whoever shares an address; a request without
it counts by its address, and each address still has ten times the rate across its keys, so a new
key on every request isn't a way around it), and `challenge` (Vercel's Attack Challenge Mode: `challenge
/*` under attack, GET only) letting in a browser that passed a proof of work this hour and
answering anything else a small page that works it out (a SHA-256 with 17 leading zero bits over
a seed only roll makes, under a second) and posts it to `/__roll/challenge`, which sets a pass
(`roll_challenge_<env>`, an hour, bound to the client's /24 or /64, never seen by the app;
`challenge.rs`), and `log` (Vercel's Log action, Cloud Armor's preview mode: `log /wp-*`) counting
what it matches and going on to the next rule, so a rule is tried on real traffic before it blocks
anyone; a request none matches is let in. The environment says how many requests each rule matched
in the last 24 hours (`firewall_hits`, in the rules' order; Settings shows them under the rules),
counted by the rule's content, so moving a rule keeps its count and changing it starts again; on
the node that serves the environment, so a takeover starts them again. Attack mode (Vercel's
Attack Challenge Mode and automatic mitigation, Cloudflare's "I'm under attack";
`attack_mode.rs`) puts every request without this hour's pass through the challenge page, before
any rule could let it in (a rule that denies still denies; verified search engines pass): by
hand with `challenge_until` (a time within the next 24 hours, null to end it; Settings' "Check
everybody"), or by itself with `attack_mode: {per_minute, minutes?}`, which turns it on for
`minutes` (default 60; "Start it by itself" there) once a minute's requests through the environment's
public names reach
`per_minute`, says so as `attack.mode` and in the audit log, and lets it end on its own.
`api.rs::a_flood_turns_attack_mode_on_until_it_ends`. A script that runs no JavaScript stays out,
but a search engine's crawler roll has verified passes (below), so pages stay indexed under a
challenge (a verified AI crawler doesn't). A rule matches on a path (exact, or
a prefix ending in `*`, which takes the bare path too), methods (HEAD counting as GET), text in
the `User-Agent`, and (Vercel Firewall's custom rules, Cloud Armor's) client addresses (`ips`:
addresses and networks, IPv6 too, at most 100, by the address the fleet vouches for; none, and an
address rule doesn't match), a request header, a cookie or a query parameter being there or
holding some text (`header`/`cookie`/`query: {name, contains?}`; `deny ip=203.0.113.0/24`,
`deny header=X-Scanner`, `deny cookie=role:intruder`, `deny /api/* query=debug` one a line),
or kinds of client from roll's managed lists (Vercel's Bot Protection and AI Bots ruleset,
Cloudflare's AI Crawl Control; `bots`, `deny bots=ai`, `challenge /* bots=tools`, `bots.rs`):
`ai` (AI crawlers and assistants' fetchers: GPTBot, ChatGPT-User, ClaudeBot, CCBot,
PerplexityBot, Bytespider, meta-externalagent and others), `search` (Googlebot, Bingbot,
Applebot, DuckDuckBot, YandexBot and others), `preview` (link unfurlers: Slack's, Discord's,
X's, LinkedIn's), `tools` (curl, HTTP libraries, headless Chrome), `verified` (a crawler whose
address resolves to its operator's domain and back, Google's and Microsoft's documented check,
a yes kept an hour per address, a no five minutes, an IPv6 address by its /64; never a cloud's
own reverse names, which any VM there has) and `spoofed` (one claiming such a crawler's name
from an address that doesn't, which then counts as neither `search` nor `ai`: `deny
bots=spoofed` keeps out scrapers dressed as Googlebot; a claim that can't be checked in time, its
reverse zone slow or sixteen lookups already under way, is spoofed too). The lists are roll's,
updated with its releases; a user agent that names none matches no `bots` rule. A client is
looked at only for an environment with a `bots` or `challenge` rule. A verified search engine
passes a `challenge`. A rule also matches on kinds of attack from roll's managed patterns
(Vercel's OWASP core ruleset, Cloud Armor's preconfigured WAF rules; `attacks`, `deny
attacks=traversal,rce`, `log attacks=sqli,xss`, `attacks.rs`): `scanners` (probes for what a site
left out, `/.env`, `/.git/`, `/wp-login.php`, `/vendor/phpunit/` and about fifty more, and
scanners' user agents: sqlmap, Nikto, Nuclei, WPScan…), `traversal` (`../` in any encoding, a NUL,
system files), `sqli` (`union select`, `' or 1=1`, `sleep(`…), `xss` (`<script`, `onerror=`,
`javascript:`…) and `rce` (Log4Shell's `${jndi:`, Shellshock's `() {`, shell and PHP in a
parameter). They read the path and query as sent and percent-decoded twice (a double-encoded
probe is still one), and the user agent, referer and cookies, never a body, in lower case. Pattern
sets catch what's blunt and miss what's crafted, and can catch an honest request: put a rule in as
`log` and read its count first.
Every field a rule gives must match. The logs' request lines say "block" beside an address: a
`deny` of it put first. Not yet: a country, which waits on the edge vouching for `CF-IPCountry`
(a client sends its own to a lone node, so a rule on it would be one it can step around). The path is matched as an app is likely to read it: decoded, `//`, dot segments
and `;params` resolved, in any case and without a trailing slash, so `/%61dmin/x`,
`/a/../admin/x`, `/ADMIN;s=1/x` and `/admin` are all caught by a rule on `/admin/*`. HTTP only: a TCP service has none.

Response headers (Vercel's and Netlify's `headers`; Settings' "Headers",
`roll apps env --header '/api/* Cache-Control: no-store'`, `--no-headers`): at most 20 rules,
each a path (matched as a firewall rule's; none: every path) and the headers to set, which an
app's own header of the same name wins over unless the rule `replace`s it (a line starting with
`!`). They're on every answer of the environment, static sites' included (after their
`_headers`), and roll's own pages. Names are checked (a token, lower-cased) and so are values
(printable, 1,024 at most, never a line break); nothing that frames the answer or is roll's
(`content-length`, `transfer-encoding`, `set-cookie`, `connection`, `x-roll-*`, `proxy-*`…)
(`api.rs::an_environments_headers_are_on_its_answers`).

HSTS by default (Vercel's, Netlify's): when roll serves HTTPS, an environment's answers carry
`Strict-Transport-Security: max-age=63072000` (two years, its own name only), unless the app or
its response headers send one. `hsts` on the environment changes it (`{max_age,
include_subdomains?, preload?}`; `max_age` 0 tells browsers to forget it; preload, for the
browsers' list, needs `include_subdomains` and a year at least), turns it off (`false`) or puts
the default back (`null`; Settings' "Only ever over HTTPS",
`roll apps env --hsts off|default|31536000,subdomains`,
MCP's `hsts` on `apps_set_environment`). Not set by default: `includeSubDomains`, which would
reach a custom domain's other names, and preload, which only a domain's owner should ask for
(hstspreload.org; the roll domain's own entry is the edge owner's to make).
`api.rs::an_environments_headers_are_on_its_answers`.

Routes to other services (Vercel's rewrites to another project, Netlify's proxy rules, Cloud
Run's URL maps; Settings' "Paths another app answers", `roll apps env
--route '/api/*=api'`, `--no-routes`): at most 20 rules on an environment of a web service, each
a path or a prefix ending in `*` and another service of the project by name, so `example.com/api/*`
is answered by the API service while the server-rendered frontend answers the rest. The first
that takes the path sends the request to that service's environment of the same name, the path
and query as they came, through the same rewrite as a static site's `service:` rules: after this
environment's allow list, firewall, rate limit and access gate, and past the target's (the
project's own rule let it in), never routed again from there. A route must name a service the
project has, and not its own (400). `api.rs::a_route_sends_a_path_to_another_service`.

An environment's own redirects (Vercel's project redirects and bulk redirects, Netlify's
`_redirects`; `PUT …/environments/{env} {redirects}`, Settings' "Redirects", `roll apps env
--redirects redirects.txt`, `--no-redirects`), on any kind of service: `_redirects` lines (`/from /to [status]
[Country=…] [Language=…] [Cookie=…]`, the same patterns as a static site's: `*` and `:splat`,
`:name`), each a redirect (301 by default, 302, 303, 307 or 308) to a path on the same host or
another site's URL. A rule on an exact path (no `*`, no `:name`, no condition) is looked up by
its path, up to 20,000 of them, and wins over the patterns, which are tried in order, up to
2,000; at most 1 MiB in all. The proxy answers a GET or HEAD that one takes after the gates and
before routes, so nothing wakes for it, the query kept unless the rule names one, and its access
line says `by: redirect`. A line roll doesn't take (a rewrite, a 404, nonsense) is refused by its
number. `api.rs::an_environments_headers_are_on_its_answers`, `site_rules::tests`.

A rate limit (Vercel's firewall rate limits; Settings' "Limit for each visitor", `roll apps env --rate-limit
N[:BURST]`, `--no-rate-limit`) gives each client address `burst` requests at once (default: a
minute's worth) and then `per_minute`, a token bucket; more get a 429 with `Retry-After` (when
the next token comes), right after the allow list and before anything wakes. The buckets are the
owner's, in memory: at most 100,000 clients, the full ones forgotten first (they're the same as
none), and all of them when the limit changes.

## Metrics for a scraper

`GET …/environments/{env}/metrics?format=prometheus` (Fly's metrics endpoint, Render's metrics
streams) is an environment's last finished minute in Prometheus' text format: requests, 5xx
answers, latency by quantile, CPU seconds, memory, instances and cold starts, as gauges labelled
with the service, its id and the environment. "Finished" means stored: the meters are written
every 10 s, so until 15 s into a minute it's the one before. A scraper authenticates as anything
else does, with a scoped token that may `read` the service (`roll token create`).

## TCP services

A service whose port isn't HTTP (a game server, MQTT, Redis of its own) sets `run.tcp` (Railway's
TCP proxy, Fly's raw TCP; Settings' "It speaks", `roll apps set --tcp true`). Each of its
environments gets a port from the node's range (`ROLL_APPS_TCP_PORTS=20000-20999`, kept with the
environment, `Environment.tcp` the `host:port` clients use at `ROLL_PUBLIC_HOST`). A connection
there is let in by the environment's allow list (its peer) and its rate limit (connections per
client), refused in maintenance, wakes an
instance and holds it (a lease, as a request does, so it doesn't sleep while connected), and is
spliced to the app's port, half-closes included. Ports go round the range (one just freed
isn't handed straight to another environment, which old clients may still dial), closing a
port ends its connections, and a range inside the kernel's ephemeral ports (where instances'
host ports come from) is warned about at start. A deploy's health check is the port accepting
and the connection staying open (Docker's proxy accepts whatever the app does, then closes);
its HTTP names are 404s. One node for now: on a fleet the edge doesn't carry TCP (`## Next`). Checked live
against rolld on Docker: a busybox echo server, asleep, echoed the first connection in 170 ms
(the wake) and the next in 5 ms; `a_tcp_service_and_a_tunnel_reach_a_sleeping_port` (`pnpm
test:apps --docker`) keeps it measured: 156 ms over its port from asleep, 168 ms over a tunnel.

## UDP services

A service whose port speaks UDP (a game server, DNS, WebRTC's media, QUIC of its own) sets
`run.udp` (Fly's UDP services; Settings' "It speaks", `roll apps set --udp true`).
- **Its port:** each environment gets one from the node's range (`ROLL_APPS_UDP_PORTS=21000-21099`,
  kept in `udp_ports`); `Environment.udp` is the `host:port` clients use at `ROLL_PUBLIC_HOST`.
- **Flows:** each client address is a flow. Its first datagram is let in by the environment's
  allow list, maintenance and rate limit (flows per client), as a TCP connection is. It wakes an
  instance and holds it while the flow lives, and up to 64 datagrams wait meanwhile. Its
  datagrams go to the instance's port, published over UDP on loopback, from a socket of the
  flow's own. The instance's answers go back to the client from the environment's port.
- **Ending:** a flow ends after 60 s without a datagram either way, so the instance can sleep. An
  environment relays 1,024 flows at most, and a new client past that is dropped, as a network
  would.
- **What it isn't:** there's nothing to ask over UDP, so an instance is up once it runs. A UDP
  service has no HTTP and isn't a TCP one (no health path, gRPC health, h2c, affinity, gradual
  rollout or sidecars). A closed environment has no UDP port, since its sandbox carries only its
  own sockets. One node for now: the fleet's edge doesn't carry UDP.

`api.rs::a_tcp_service_answers_on_its_own_port` covers a sleeping instance woken by a datagram,
with its answer coming back from the port. On real Docker, `docker.rs::a_tcp_service_and_a_tunnel_reach_a_sleeping_port`
(`pnpm test:apps --docker`) runs socat, asleep, and measures the first answer: 289 ms (2026-11-22).
That test found what the fake couldn't: an instance without a sandbox published no UDP, and a
port asked for as any free one has its number only where Docker bound it (`NetworkSettings.Ports`),
never in the container's settings. Both are fixed. An instance not published over UDP (from
before `udp` was set) ends the flow and is left alone, rather than replaced as broken.

## Reaching a service from your machine

`roll apps proxy [-s service] [--local-port N]` (Fly's `fly proxy`) forwards `127.0.0.1:N` (default:
the service's port) to a web service's port through roll: each connection is a tunnel,
`GET …/environments/{env}/tunnel`, a WebSocket whose binary messages are the connection's bytes.
The owner wakes an instance and holds it (a lease, as a request does) while the tunnel is open,
connects only to the service's own port, and puts `tunnel.opened` in the activity. It's how a
private service's admin page or internal API is reached without making it public; it goes past
the allow list, access token and maintenance, so it's `admin`, as a shell is. At most 20 per
environment. Checked live against rolld on Docker: a private busybox `httpd`, asleep, answered
the first `curl` through the proxy (the wake), then in 6 ms.

`roll apps proxy --port 9229` (`…/tunnel?port=`, Fly's `fly proxy` to any port, Heroku's
`ps:forward`) reaches another port of the app instead (a debugger's, JMX, pprof), which needn't be
published: a relay in the instance's own network namespace (the link relays' pinned `socat`, no
capability, gone with the connection) connects to it on the instance's loopback, whatever network
it's on, a closed one too. Admin, as the tunnel is; the port is in `tunnel.opened`
(`api.rs::a_tunnel_reaches_a_private_services_port`, `docker.rs::a_tcp_service_and_a_tunnel_reach_a_sleeping_port`).

## Plain SSH, scp and rsync

With `ROLL_APPS_SSH_LISTEN` (`0.0.0.0:2222`; off unless set; off loopback it needs
`ROLL_ADMIN_TOKEN`, as the API does, since an open gate is everyone's) rolld also speaks SSH (Render's SSH,
Fly's `fly ssh console` and sftp), so a person's own `ssh`, `scp`, `sftp` and `rsync -e ssh` reach
an instance, signed in with an SSH key on their roll account. It's the same shell as
`roll apps ssh`, decided and audited the same way; nothing about it is decided by the listener.

```sh
roll apps ssh-keyscan >> ~/.ssh/known_hosts          # pin the host key first
roll apps ssh --native                               # ssh -p 2222 svc_ab12.production@roll.example.com
ssh -p 2222 shop-prod@roll.example.com               # a shell; or `… 'rails db:migrate:status'`
rsync -a -e 'ssh -p 2222' ./seed/ shop-prod@roll.example.com:/data/seed/
scp -P 2222 dump.sql shop-prod@roll.example.com:/tmp/  # sftp's protocol (OpenSSH 9); -O for scp's
```

- **Keys.** A person adds public keys on their account page (`POST /v1/accounts/me/ssh-keys`,
  from a fresh session, as a passkey; docs/accounts.md, "SSH keys") with the key's signature
  over a nonce roll issued for it (`ssh-keygen -Y sign`, or `roll apps ssh-key-sign <nonce>`), so
  nobody adds someone else's public key as theirs. Keys added before that proof are accepted
  until 2027-03-01 (marked unverified; proving one keeps it). Ed25519, ECDSA and RSA
  of 2048 bits or more sign in, and so do security keys (`sk-ssh-ed25519@openssh.com`,
  `sk-ecdsa-sha2-nistp256@openssh.com`, as GitHub and GitLab take them), proved with a touch
  when added and signing in only with one: a signature whose user-presence flag (PROTOCOL.u2f's
  `0x01`) is off is a failed sign-in, as sshd's is. Its application string (`ssh:`) is in what the
  key signs and in its fingerprint, so a key made for another application is another key. russh
  doesn't hand a server the signature's flags yet, so roll vendors it with that one field
  (`vendor/russh/ROLL.md`) until a release does. No key asks for user verification (a PIN)
  yet: accounts keep no `verify-required` option. At most 20 keys, each on one account only (a key on two
  couldn't say who signed in). The listener finds the key by its SHA-256 fingerprint on every
  connection; a person who can't sign in any more (disabled, deleted, outside the allowed
  domains) has none. It's looked up again before each session a connection opens and every
  minute while it lasts: a key removed (or its person gone) ends the connections it signed in,
  and whatever runs in them, as do two of those minutes' lookups in a row that fail. Public keys only: no passwords, no keyboard-interactive, no certificates.
- **A person cut off** (docs/permissions.md, "Cutting a person off") loses every SSH key on
  their account, and what they opened before it ends: their SSH connections, commands and shells
  (`…/exec`, `…/shell`, the dashboard's terminal) and tunnels, at once on the node that cut them
  off and within 30 seconds on every other (the cut-off's time is roll-access's, written in the
  cut-off's own write whichever node took it, one without roll apps too, and each node reads it
  while something of a person's is open on it; `api.rs` sets that record from outside apps).
- **The host key** is one Ed25519 key made once in apps' store, sealed with `ROLL_SECRET_KEY`
  (one write wins, so every node serves the same key). `GET /v1/apps/ssh` (read, for anyone
  with a grant: nothing in it is a secret) answers the listener's host, port, key, fingerprint and `known_hosts` line; the
  service's Shell shows the `ssh` command and the fingerprint ("From your terminal"), and `roll apps
  ssh-keyscan` prints the line. The host is `ROLL_PUBLIC_HOST` and the listener's port, or `ROLL_APPS_SSH_PUBLIC`
  (`host:port`) behind a load balancer.
- **Behind a load balancer** every per-address rule (the limits, the sign-in throttle, a
  company's allowed networks) needs the client's address. Either the balancer keeps it (AWS
  NLB's client IP preservation), or it sends a PROXY protocol v2 header (HAProxy's
  `send-proxy-v2`, NLB's proxy protocol v2) and `ROLL_APPS_SSH_PROXY_FROM` lists its addresses
  (CIDRs, comma separated): a connection from one of them must start with the header, or it's
  refused, and the header's client address is the one used. rolld warns at start when
  `ROLL_APPS_SSH_PUBLIC` is set without `ROLL_APPS_SSH_PROXY_FROM`.
- **The username is the address.** An environment's hostname label (`shop-prod`, the
  `<slug>` of `<slug>.<ROLL_APPS_DOMAIN>`), or `svc_<id>.<environment>` (a private service has no
  hostname; `--native` prints this form, which never changes), with `.<instance>` to pick a running
  instance (`roll apps instances`), else the one a shell would get: a web service asleep is woken
  and held while the session lasts, a worker's running instance. A name that matches nothing
  says exactly what one the person can't reach says.
- **Authorized as the shell, every time.** Each SSH session (a shell, a command, sftp) is a
  WebSocket to `GET …/environments/{env}/exec` through rolld's gated API, made in process as the
  key's person (`roll_auth::ActAsPerson`, as a press in chat is) with the client's address:
  roll-access decides it as their session would be, now (`admin` on the service in that
  environment, as `…/shell` is; their company's second-factor, passkey and network policies
  too), never cached. On a fleet the route runs on the service's owner (`Cluster::dispatch`
  forwards the upgrade there), whichever node took the SSH connection. The route checks roll
  secrets' reveal rule (a shell reads every variable), takes one of the environment's 8 shell
  places (shared with `roll apps ssh` and the dashboard's Shell; at most 4 of them a person's sessions
  through `…/exec`, so one person's scripts can't take them all), and runs the command through the
  runtime's exec in the instance: Docker's Engine API, the command in the exec's config, never a
  shell on the host. A refusal is the gate's words on stderr (`roll: your role in project … can't
  admin apps there…`) and exit status 1.
- **What runs.** `ssh host` with a terminal is a login shell (`bash -l`, else `sh -l`), resized
  with the window; `ssh host cmd` runs `sh -c cmd` without one, its stdout and stderr apart and its
  exit status passed back, so `rsync` (`rsync --server`) and `scp -O` (`scp -t`/`-f`) work when
  the image has `rsync` or `scp`. The `sftp` subsystem (and OpenSSH 9's `scp`, which speaks it)
  runs the image's own `sftp-server` from wherever its distribution keeps it
  (`openssh-sftp-server` on Debian and Alpine), else stderr says to install it and exits 127.
  The client's environment (`SendEnv`) isn't passed. `signal` requests (`HUP`, `INT`, `TERM`)
  go to the command, one at a time and at most one every 250 ms a session (each costs an inspect
  and maybe an exec in the instance): one sent meanwhile waits, and a newer one replaces it.
- **A session's end is its command's.** When a session ends before its command does (the client
  went or was killed, 10 idle minutes, 8 hours, the key removed), the command and what it
  started get SIGHUP, then SIGKILL 5 s later whether or not the command itself has exited by then
  (what it started may ignore SIGHUP: `nohup`): Docker doesn't end an exec when its connection
  closes. rolld signals the exec's process group on the host when it may (same pid namespace,
  allowed to, and the container under runc, crun or youki: under gVisor's `runsc` the exec's
  pid on the host can be a helper of the sandbox's); otherwise a second exec in the container, as the container's own user, signals
  every process carrying the session's `ROLL_EXEC_SESSION` (set on each shell and command), and
  rolld warns when a KILL finds none while the exec still runs. Not root: without
  `CAP_SYS_PTRACE` root can't read another user's `/proc/<pid>/environ`, so in an image with a
  `USER` it would find nothing. The SIGKILL always runs that sweep too, after the group's, so a
  child that left the group (`setsid`) goes with it.
  Known limits: a process that drops the variable (`env -u ROLL_EXEC_SESSION`) and leaves the
  group (`setsid`), or runs as another user than the container's, survives; so does one that
  detaches entirely (`nohup cmd >/dev/null 2>&1 &`, its streams closed), since its command then
  exits on its own and nothing is hung up, as a daemon started over OpenSSH outlives the
  session. An image without `sh` and `grep` can't be swept. The dashboard's and `roll apps ssh`'s
  shells end the same way.
- **Refused:** RSA signatures with SHA-1 (`ssh-rsa`; `rsa-sha2-256`/`512` are fine, as every
  OpenSSH since 7.2 sends), port forwarding both ways (`ssh -L`/`-R`/`-D`, streamlocal), agent forwarding,
  X11, other subsystems, and every auth method but public keys.
- **Audit.** Every session is `audit.exec.opened` in the service's activity when it starts (who,
  the instance, the client's address), and `audit.exec.session` once it ends: who,
  the instance, the client's address, start and end, bytes each way, terminal or not, the exit
  code, and whether a command was given, never the command (it can hold a credential). The gate
  writes roll-access's own row for the request too.
- **Limits.** 16 connections per address (an IPv6 address counts as its /64, here and in the
  throttle) and 1024 per node, at most 64 not signed in yet per node (OpenSSH's `MaxStartups
  10:30:64`: from 10 a new one is dropped at random, 30% of them at first and all at 64), of which
  one address (or IPv6 /64) holds at most 4 and one IPv6 /48 at most 16, so a few addresses
  can't keep everyone out, 10 signed-in connections per person and 10 sessions per
  connection (OpenSSH's MaxSessions); 10 s to send the banner and 20 s to sign in, 6 tries a connection
  (refused keys offered without a signature count too: the seventh ends the connection),
  rejections taking 500 ms; a connection that ends without signing in after offering a key
  (anybody's or nobody's) or a username that can't be one counts once in roll accounts' durable throttle (30 per
  address in 10 minutes, on every node), past which every key is refused there. A client that
  offers its agent's keys in turn until one signs in counts nothing there, but the other keys a
  person's connections offer count against them: past 30 distinct ones in 10 minutes on a node
  (an agent offers the same few every time), their sign-ins are refused until the window ends,
  so a signed-in person can't ask whether every key is registered. A connection that has offered
  more than 7 keys, accepted or not, ends. Keepalives every 30 s (four unanswered end it); a session ends after 10
  minutes with no byte either way and after 8 hours whatever it does (its command with it, as
  above), a connection after 8 hours.
  What a client sends waits in bounded buffers: 32 KiB packets, 100 of them a channel, then up
  to 1 MiB a session on its way to the exec (1 MiB WebSocket messages), past which the connection
  stops reading. While the session's output waits to go out, its input takes up to 32 MiB (64
  MiB for all of one person's sessions on a node, 512 MiB for everyone's), so a command that
  writes before it reads more (`ssh host cat < big > copy`) doesn't wait on itself: the SSH
  library opens a channel's window as data arrives, not as it's taken. Past those caps such a
  transfer doesn't pause until there's room: the connection stops reading, keepalives go
  unanswered and it ends (two minutes), or the session ends after 10 idle minutes.
- `api.rs::plain_ssh_runs_commands_in_an_instance_as_the_person` (a real SSH client, the gate,
  the fake runtime), `docker.rs::plain_ssh_rsync_and_scp_reach_a_real_instance` (this host's
  OpenSSH and rsync against an Alpine worker).

## Local development

`roll apps dev [service] [-e env] [--no-tunnels] [--allow NAME]… -- <command>` (`railway run`,
`vercel dev`, `heroku local`; `roll apps exec` is the same command) runs a command on this machine with an
environment's variables, read through `…/variables/values` (a reveal, in the audit trail: the
caller needs `reveal`, and values from roll secrets need secrets' leave too). Link variables and
roll secrets' values come as that route gives them. They go only into the command's
environment: never a file, its argv or a log. The command also gets `ROLL_DEV=1` and `PORT`, the
service's port (the live deployment's), unless the shell running `roll apps dev` sets one.

Left out, each named on stderr:

- the platform's own `PORT` and `ROLL_*` (the instance's, wrong here);
- sealed variables, which are never shown again (`…/variables/values` leaves them out for
  everyone);
- names that steer this machine's own programs: anyone who may write the environment's variables
  could otherwise run code on the laptop running `dev` (`npm run dev` reads
  `npm_config_node_options`, git `GIT_CONFIG_COUNT`/`KEY`/`VALUE`). Names are compared in any
  case on every platform (`node_options` is `NODE_OPTIONS` to npm and to Windows), and whole
  families are left out:
  - by prefix: `LD_*`, `DYLD_*`, `GCONV_*`, `BASH_FUNC_*`, `GIT_*`, `NPM_CONFIG_*`, `YARN_*`,
    `PNPM_*`, `BUN_*`, `DENO_*`, `COREPACK_*`, `NODE_*`, `ELECTRON_*`, `PYTHON*`, `PIP_*`, `UV_*`,
    `PERL*`, `RUBY*`, `GEM_*`, `BUNDLE_*`, `JAVA_*`, `_JAVA_*`, `JDK_*`, `GRADLE_*`, `MAVEN_*`,
    `CARGO_*`, `RUST*`, `CGO_*`, `DOTNET_*`, `COMPLUS_*`, `CORECLR_*`, `XDG_*`, `OPENSSL_*`,
    `SSH_*`, `LESS*`, `PKG_CONFIG*`, `DOCKER_*`, `COMPOSE_*`, `ERL_*`, `LUA_*`, `ANT_*`;
  - by suffix: `*_OPTS`, `*_OPTIONS`, `*_ASKPASS`, `*_WRAPPER`, `*_PAGER`, `*_EDITOR`, `*_PROXY`
    (`HTTPS_PROXY` would send this machine's requests through someone's proxy);
  - by name: `PATH`, `HOME`, `SHELL`, `ENV`, `BASH_ENV`, `ZDOTDIR`, `IFS`, `CDPATH`,
    `SHELLOPTS`, `BASHOPTS`, `PS1`–`PS4`, `PROMPT_COMMAND`, `EDITOR`, `VISUAL`, `PAGER`,
    `MANPAGER`, `BROWSER`, `TERMINAL`, `CLASSPATH`, `PHPRC`, `PHP_INI_SCAN_DIR`, the build
    tools' `CC`, `CXX`, `CPP`, `LD`, `AR`, `AS`, `NM`, `RANLIB`, `MAKE`, `MAKEFLAGS`, `MFLAGS`,
    `CFLAGS`, `CXXFLAGS`, `CPPFLAGS`, `LDFLAGS`, Go's `GOFLAGS`, `GOPROXY`, `GOTOOLCHAIN`,
    `GOENV`, `GOROOT`, `GOPATH`, `GOBIN`, `GOEXPERIMENT`, and Windows' `COMSPEC`, `PATHEXT`,
    `PSMODULEPATH`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`;
  - except a few inert ones of those families: `NODE_ENV`, `PYTHONUNBUFFERED`,
    `PYTHONDONTWRITEBYTECODE`, `PYTHONIOENCODING`, `RUST_LOG`, `RUST_BACKTRACE`, `UV_THREADPOOL_SIZE`.

  `--allow NAME` (repeatable, any case) sets one anyway, on purpose; stderr says which.

roll's own credentials in the shell (`ROLL_API_KEY`, `ROLL_TOKEN`, any `ROLL_*_TOKEN`, `_KEY`,
`_PASSWORD`, `_SECRET`, a `_URL` holding a password) aren't passed on, as `roll run` keeps them
from its command: the app and its dependencies never act with the token that read its values.
`--keep-roll-credentials` passes them on; a name the environment sets itself is always its own. Before the command starts, stderr
lists the names it gets, never a value.

A linked service's private URL (`http://<name>.<env>.internal:<port>`) is pointed at a local
tunnel to it (`127.0.0.1:<port>`, as `roll apps proxy` makes one) for as long as the command runs,
so `roll apps dev -- npm run dev` reaches the API its web service links. Only the host and port
change; the rest of the value stays as it was, byte for byte. Each tunnel opened is said on
stderr. `--no-tunnels` leaves the values as they are. Another `*.internal` value is said, as it
only resolves inside roll. roll's resources (Postgres, Redis, search) link public addresses, so
their values need no tunnel.

The tunnels close when the command exits, and roll exits with its exit code (or by the same
signal). Ctrl-C from the terminal reaches the command itself; SIGINT, SIGTERM or SIGHUP sent to
roll alone is passed on, and roll waits for the command. On Windows, Ctrl-C and Ctrl-Break reach
every process on the console, the command included; closing the console, logging off or shutting
down ends the command (Windows has no SIGTERM to pass on).
`roll-cli/tests/apps.rs::dev_runs_a_command_here_with_the_environments_values`.

`roll apps vars --pull [FILE]` (`vercel env pull`, `heroku config -s`) writes the same values to
a `.env` file here instead (default `.env.local`), for a framework's own dev server: each line as
`--reveal` prints it (quoted so that a shell sourcing the file runs nothing in a value, "Secrets
and environments"; a value with a line break takes several lines), `PORT`, `ROLL_*` and roll's own values (`WEB_CONCURRENCY`, `OTEL_*`, an
agent's `JAVA_TOOL_OPTIONS`: the instance's, wrong here) left out, links' and secrets' kept (a
local server needs `DATABASE_URL`; the file says never to read it back with `--from-file`, which
would freeze them as the service's own), the
sealed ones named in its first lines and on the terminal, the file this user's only (0600, a
wider one narrowed), and a warning when git doesn't ignore it. A read of values, audited as
`--reveal` is. `roll-cli/tests/apps.rs::variables_and_an_environment_through_the_cli`.

## Floors by the clock

`run.schedule_scale: [{windows, timezone?, min_instances}]` (AWS's scheduled actions, Azure's
autoscale profiles) raises a service's floor for some hours of the week: business hours that
shouldn't wait for a cold start, a batch window, a launch. In any of a rule's weekly windows
(`{from: "mon 08:00", to: "fri 18:00"}`, as a deploy freeze's, in its time zone) its
`min_instances` is the floor when it's higher than the service's own, never past
`max_instances`; out of them the service's own floor holds, and what scales on requests, CPU or
a backlog still scales above it. The reaper reads it each second, so a window starts and ends
within one. At most ten rules; changing them is a write in the permissions catalogue (it only
changes how much runs). In the dashboard it's "More at certain times"
under Settings, as days, hours and how many
(`components/resource/service/settings-size.tsx`), and in a terminal `roll apps set --floor 'mon 08:00..fri
18:00=3' --floor-timezone Europe/Berlin` (again for more, `none` for none).
`freeze::tests::a_schedule_raises_the_floor_in_its_window_only`.

## Workers that follow their work

A worker with `run.scale` (`{ stream, group, per_instance }`) runs one instance per
`per_instance` messages its roll stream consumer group is behind, between `min_instances` and
`max_instances`, as no general platform can: roll owns the stream (Render scales workers on CPU
and memory, KEDA on queue length outside the platform). Every ten seconds the service's owner
reads the group's lag (its committed offset on each partition against the partition's high
watermark, as the broker's `GET …/groups/{g}` adds it up). A stream is named by its id (`st_…`),
never a name, and a group by Kafka's characters. It's read only for a stream on the service's
own project, and only on a project the operator owns: anyone can put any reference on their own
canvas and streams don't know their owners yet, so a person's project doesn't follow a stream
(as roll secrets refuses links there), and roll MCP's gate wants read on the stream to set it.
Or a worker follows a gauge of its own (KEDA's Prometheus scaler, Cloud Run's custom metrics):
`run.scale: {metric, sum?, per_instance}` (Settings' "More of them when more waits", "A number it
reports") reads, every ten
seconds, the newest point of each series of that name from the last minute, from its Prometheus
endpoint ("The app's Prometheus endpoint") or its OpenTelemetry SDK, the largest of them (each
instance sees the same queue) or with `sum` their total (jobs in flight per instance), and runs
one instance per `per_instance` of it. A counter or histogram isn't a level: it's said in the
log and not followed. A stopped worker reports nothing, so this needs `min_instances` of at least
one. `api.rs::a_worker_follows_its_streams_backlog`.
**Scaling to zero** (KEDA's `minReplicaCount: 0`): a worker that follows a stream's lag may have
`min_instances: 0` (`roll apps set --min 0`). Caught up for `scale_down_after`, its last
instance goes, and an idle worker costs nothing (only running instances are metered). The next
read that finds a lag (within ten seconds) starts one. A deploy still starts one, so it's seen
to boot, and it goes once the worker is caught up. While the lag can't be read (an error, or the
stream not followable) it keeps at least one, so nothing it can't see leaves its work undone. A worker
whose stream or queue can't be read, or may not be followed, keeps its last reading for ten
minutes (60 failed reads), then runs one instance until a read works again (at once when the read
answers 404: it's gone), so it never stays scaled out on a reading it can no longer check; the
log says so once. A node that takes the service over starts from the instances it kept. A worker
that follows its own gauge keeps at least one: stopped, it reports nothing.
`api.rs::a_worker_follows_its_streams_backlog`.
A deploy starts a scaled-out worker at the instances it wants, not back at its floor; a note
about scaling is logged when it changes, not every ten seconds; and a web service's `scale` is
dropped (it scales on its requests); the reaper starts instances at once and
stops one (the newest, given the drain to finish its work) only after fewer were wanted for
`scale_down_after`. rolld reads the lag from its own API (`GET /v1/streams/{s}/groups/{g}`, the
operator's token), which on a fleet forwards to the stream's owner, the only node whose numbers
are right (checked against a live rolld: 30 records, a group committed at 5, lag 25). The same setting
picks the stream from the project's own, with the group and messages per instance (`roll apps
set --scale <stream>:<group>[:<per instance>]`), and the environment shows the backlog last read
and the instances it wants (`Environment.scaling`).
**A queue's depth** (KEDA's RabbitMQ scaler, inside the platform): `run.scale: { vhost, queue,
per_instance }` runs one instance per `per_instance` messages the queue holds, ready and
unacknowledged (a message a worker is still on counts: it isn't done), with everything above
the same: read every ten seconds on the service's owner, scale to zero and back, a deploy that
starts at what it wants, `scale.out`/`scale.in` "its backlog", one at a time in. The vhost is a
`queue` resource on the service's own project, and the project must stand for it
(`Workspace::trusts`: the operator's project, or one whose owner roll can tell it's theirs, as
roll secrets' queue links ask): another tenant's queue is never read, and roll-access wants read
on the vhost to set it. rolld reads `GET /v1/queues/vhosts/{v}/queues/{q}`'s `messages` from its
own API; on a fleet a queue another node runs is counted from its owner's stats. The same
setting picks the vhost from the project's own, with the queue's name (`roll apps
set --scale-queue <vhost>:<queue>[:<per instance>]`). `api.rs::a_worker_follows_its_queues_depth`,
rolld's `a_queues_depth_is_read_from_roll_queues`.
**A Redis queue** (Heroku's Judoscale and HireFire, KEDA's Redis scaler): `run.scale: { redis,
list | sidekiq | bullmq | celery, per_instance }` runs one instance per `per_instance` jobs
waiting in a list of a roll Redis: `list` a key's length, `sidekiq` the length of
`queue:<name>`, `bullmq` of `bull:<name>:wait`, `celery` of the queue's own list. With `sidekiq`,
`due: true` counts the jobs in Sidekiq's `schedule` and `retry` sets whose time has come too
(`ZCOUNT … -inf <now>`): due, they're about to be queued. Everything above holds: read every ten
seconds on the service's owner, down to zero and back, `scale.out`/`scale.in` "its backlog". The
Redis is a `redis` resource on the service's own project that the project stands for
(`Workspace::trusts`), as a queue's vhost is: another project's Redis is never read, and
roll-access wants read on the Redis to set it. A roll.toml can't set it (who names a Redis needs
read on it, and only the API's gate asks). A key of another type (a sorted set named as a list)
is an error, never a length of 0. A Redis that can't be read keeps what it wanted for ten minutes
(60 reads in a row), then one instance runs (or `min_instances`) until a read works again: a
backlog seen long ago doesn't hold many instances up. rolld sends only `LLEN` and `ZCOUNT`,
through roll Redis' own `POST /v1/redis/databases/{id}/command` on its API, which on a fleet
forwards to the database's owner. The same setting picks the Redis from the
project's own, then the queue's kind and name (`roll apps set --scale-redis
<redis>:<list|sidekiq|bullmq|celery>:<name>[:<per instance>]`, `--scale-due`).
`api.rs::a_worker_follows_a_redis_queue`, rolld's `a_redis_queues_length_is_read_from_roll_redis`.

A `roll.toml` never names the stream, group, vhost or queue (`scale.stream` and the rest are
refused there, as `push` is): only the API's gate checks read on them. Its own gauge (`metric`) it
may. `app.rs::its_shape_is_checked_and_its_build_settings_planned_with`.


A deployment that crash-loops soon after it went live can undo itself (`run.rollback_on_crash`,
Settings' "Go back by itself", `roll apps set --rollback-on-crash true`): when the
reaper notices the loop within ten minutes of the switch, it rolls back to the deployment before
it (its image, no build, actor `crash loop`), the at-once deploy's version of a gradual
rollout's error rollback. A deployment that is itself a rollback is never rolled back this way,
so a bad rollback target stays and alerts rather than flapping.

A worker's restart policy (Railway's; Settings' "When it ends by itself", `roll apps set --restart
always|on_failure|never [--restart-tries N]`) says what happens when it stops: `always` (the
default) starts it again with the backoff, `on_failure` only after a nonzero exit or out of
memory, up to `restart_tries` in a row (10), and `never` leaves it. A clean exit under the last
two is the work done, not a crash (no crash loop). What the policy leaves stopped counts toward
the worker's instances, so nothing takes its place, until a deploy or a restart starts fresh
ones.

One instance is restarted on its own (`POST …/instances/{name}/restart`, `roll apps restart
--instance 1`, Restart on it in Numbers' "Instances"; Fly's `machine restart`): a web
service's fresh instance starts and answers first (outside the wake lock, as a deploy's do),
then the two swap under the lock and this one drains, so no request sees it go. One with a
volume, a worker's, an old deployment's or a canary's, one with `rollout.overlap: false`, or one
at `max_instances` stops first instead (never two on a volume, never past the most), and the reaper or the next request starts
what's wanted; a capped project's are refused. If the fresh one doesn't start, the old one keeps
serving and the answer says why
(`api.rs::one_instance_is_restarted_without_the_rest`).

### Restarts on a schedule

Each instance can be replaced on a cadence (Heroku's daily dyno cycling), so a slow leak never
builds to a crash: `run.restart_every_h`, 6–168 hours, off unless set (Settings' "A fresh
instance", `roll apps set --restart-every 24` and `0` to turn it off, roll.toml `[app.run]
restart_every_h`; an environment's own run can set its own). Web services and workers; 400 on a
cron service, whose runs are fresh each time. An instance is due once it's been running that
long plus a jitter of up to a tenth of the cadence, the same for its name on every node, so
instances started together go one after another. Its age is its process's: an instance rolld
keeps across a restart or a takeover counts from the runtime's start time (Docker's
`State.StartedAt`, the Fargate task's `startedAt`; from the moment it's kept, logged, when the
runtime can't say), so a fleet redeployed daily still cycles. Each goes through the restart route's
replacement above: a fresh one answering first where it can, otherwise (a worker, a one-writer
volume, `rollout.overlap: false`) stop then start. One instance of an environment at a time: the
next waits until the last one replaced has drained. Nothing is replaced while a deploy goes live
or a gradual rollout runs, in maintenance, during a deploy freeze, while paused (by hand or by
its pause schedule) or scaled to zero; what's due goes once that ends. The owner's 10 s pass
reads only its own live instances until one is due, and only then the environment's row. Each
replacement is `audit.instance.restarted` with `scheduled: true` (actor `roll`; the Audit log's
"restarted … on schedule"); one whose fresh instance didn't start is a line in the environment's
log and is tried again 15 minutes later. Age counts from each instance's start on its owner, so
after a takeover it counts from when the new owner took the instances over
(`api.rs::instances_are_replaced_on_a_schedule_one_at_a_time`).

## A stream pushed to a web service

A web service with `run.push` (Cloud Run's Pub/Sub push subscriptions) gets a roll stream's records
as HTTP requests, so a service that reacts to events needs no consumer of its own and still sleeps
when nothing comes: `[{ stream: "st_…", topic, group, path, environment?, dead_letter?,
max_attempts?, timeout_s?, max_in_flight? }]`, at most four (Settings' "A stream's records", `roll apps set --push
<stream>/<topic>/<group>:<path>[,dead_letter=…]`). It's a service setting only, never roll.toml's (a
file in the tree being deployed can't subscribe to a stream): setting it needs read on each stream
it names, and write where a rule has a dead letter, as roll-access's catalogue lends them
(`access.rs::a_link_or_a_branch_needs_rights_on_what_it_takes`). On the service's owner, one loop per rule reads the
topic as a server-managed consumer group (the broker's HTTP data plane, `commit=manual`, a minute's
lease; a fresh consumer each time a loop starts or a read fails, the one before it left, so a read
whose records weren't all delivered starts again from the committed offset) and POSTs each record to `path` of the rule's environment (production by default:
one environment, so two never split a group) through its own proxy, which wakes it, past its allow
list, firewall and access gate as a schedule's call is. Each is a CloudEvent in binary mode (as
Eventarc delivers one; `X-Roll-*` never reaches an app): the body is the record's value, its
`content-type` header the `Content-Type` (else `application/octet-stream`), `ce-id`
(`<topic>/<partition>/<offset>`, what to dedupe on), `ce-source` (`/streams/<stream>/topics/<topic>`),
`ce-type` `sh.roll.stream.record`, `ce-time`, `ce-partitionkey` (its key, base64),
`ce-rollpartition`, `ce-rolloffset` and `ce-rollattempt`; its own headers go as `ce-<name>` where
CloudEvents allows the name (a-z, 0-9, at most 20) and it isn't one of those. The environment's
`CRON_SECRET` is in `Authorization: Bearer`, as crons carry it: anyone can send `ce-*` headers, so
an app checks it. With `auth: "oidc"` (Pub/Sub push's OIDC token) the bearer is roll's own token
for the service instead: roll secrets' issuer's JWT (docs/secrets.md, "roll's tokens for other
products") with `sub = roll-apps:<project>:<service>:<env>` and the environment's URL as `aud`, an
hour long and reused for up to a minute. The app checks it against the issuer's published keys,
its `aud` (its own URL) and its `sub`, which must be its own,
`roll-apps:$ROLL_PROJECT:$ROLL_SERVICE_ID:$ROLL_ENVIRONMENT`, so no shared secret is copied into
the app or rotated by hand. No instance can get a token for a URL on the apps domain (a 403 from
its `ROLL_OIDC_URL`), so no other service can sign a call to it. When the issuer gives none (it's
down, or the project stopped standing for the service) nothing is POSTed: the batch is read again
after a backoff, its tries not counted.
`api.rs::a_stream_is_pushed_to_a_web_service`. A 2xx commits the group's offset past the record; each
partition goes in order and delivery is at least once (a restart, a lost lease or a commit that
didn't reach the stream delivers it again: key work on `ce-id`). A loop checks that its node still
owns the service before each read, POST and commit, so a handoff doesn't deliver from two nodes
(`cluster.rs::a_pushed_stream_is_delivered_by_the_node_that_takes_the_service_over`: what comes
after the owner dies reaches the app only from the node that took it over, all of it committed). Anything else, or no
answer within `timeout_s` (30 s), is tried again after 1 s, doubling to a minute, said in the
environment's log on the first failure and then each minute. With `dead_letter`, a topic of the
same stream, a record that failed `max_attempts` (5) times is appended there with `x-roll-error`
and `x-roll-source` headers and its partition moves on; without one, it's tried until it's taken,
holding its own partitions (the loop that leases them) while the rule's other loops go on. A loop
works on one read's records for at most 45 s, under its minute's lease: a record still refused by
then is read again (first) by a fresh consumer from the committed offset, its tries counted on,
so no other loop takes the partition and delivers past it.
A rule runs `max_in_flight` loops (1–32, default 4), each its own consumer: the broker gives each a
fair share of the partitions (and takes extras back as loops join, after their batch is
committed), so up to that many records are in flight, a busy topic scales the service out, and
order still holds within a partition. `GET …/environments/{env}/push` (Settings under the rule,
`roll apps push`) says how each rule stands on the service's owner: the group's lag (on the
partitions it has committed on, Kafka's rule, so a new rule reads 0 until its first delivery), what was
delivered and dead-lettered and when, whether a record is failing and why, or why it's off.
Loops run only while the environment has a live deployment and isn't paused, in maintenance or a
preview, and a changed rule, address or secret restarts its loop. A stream is read only when it's
on the service's own project and the project is the operator's, as `run.scale` reads one (the log
says why a rule is off). rolld reads, commits and dead-letters through its own streams API
(`GET …/topics/{t}/records?group=`, `POST …/groups/{g}/commit`, `POST …/topics/{t}/records`), which
on a fleet forwards to the stream's owner. `api.rs::a_stream_is_pushed_to_a_web_service`.

## HTTP/2 and gRPC

`run.h2c` says the app speaks HTTP/2 without TLS, as gRPC servers do (Cloud Run's
`--use-http2`, Fly's `h2_backend`): the proxy forwards to it over an HTTP/2-only client (prior
knowledge), keeps `te: trailers` (gRPC refuses requests without it), and its health checks are
h2c too. Every response's frames pass as they came, so trailers (gRPC's `grpc-status`) reach the
client; this was true of no response before, since the proxy only copied data frames. A
WebSocket upgrade stays HTTP/1.1. Clients reach it over HTTP/2 on rolld's own apps listener (h2c
or HTTP/1.1); on the fleet the edge's HTTPS listener offers only `http/1.1` today, so gRPC from the
internet waits for it to offer `h2` (in `## Next`).

A gRPC server's health is gRPC's own with `run.health_grpc` (Cloud Run's and Kubernetes' gRPC
probes; Settings' "Ask it the gRPC way", `roll apps set --health-grpc acme.Orders`, or `.` for the
server as a whole). It's a unary `grpc.health.v1.Health/Check` for that service, over h2c, at start
and every `health_every_s`, in place of `health_path`. It passes only on a 200, a `grpc-status` of
0 and a `SERVING` status, with the answer read to 1 KiB. So a server that's up but `NOT_SERVING`
never goes live, and one that turns `NOT_SERVING` is replaced after `health_failures` checks. It
needs `h2c`, on a web service (`api.rs::an_h2c_app_gets_http2_and_its_trailers_pass`).

## A deployment's own URL

Every built deployment of a web service without a volume answers on its own hostname,
`<id>--<slug>` (the id without `dep_`), whatever is live (Vercel's deployment URLs, Cloud Run's
revision tags): the same environment's access rules, one instance at most (made from that
deployment's image, variables and settings), gone a minute after its last request, metered with
the environment. The active one's URL is just its instances. With `no_traffic` (`roll deploy
--no-traffic`), a deploy builds, pulls and health-checks, then stops at `ready` without
switching anything, so it can be tried at its URL; "Put live" (a rollback to it) runs its image
again, no build, through a gradual rollout when the service has one. A no-traffic deploy neither
supersedes a queued deploy nor is superseded by one, decides on the run it built (a roll.toml
that makes it a worker fails it), and doesn't run `pre_deploy` (a try-out never migrates the
shared database; putting it live does). No environment's slug contains `--` (slugs collapse
runs of `-`), so no hostname a tenant can get looks like another's deployment. A deployment's
URL answers with that deployment or not at all, never quietly with the live one; its instance is
metered even when nothing's live, and isn't counted in the environment's scaling or a canary's
judgement. A service with a volume has neither: one instance writes it.

**A view with values of its own** (roll previews' earlier pushes on their own copy of the data):
`POST …/deploys/{dep}/rollback` with `{ no_traffic: true, variables: {NAME: value} }` runs `dep`'s
image again as a new deployment reached only at its own URL, with some of the environment's
variables given other values (`DATABASE_URL` pointing at a copy taken before the next push's
migration, so the old code still works). Only names the environment has can be given (the same
app pointed elsewhere, never new secrets); `variables` without `no_traffic` is a 400, so nothing
live ever runs with them. The values are sealed with the deployment, never listed or revealed,
and reach its instance as the environment's do. A view is never offered to put live (no
`deploy.ready`), isn't counted toward the deployments each environment keeps, and is pruned a day
after its URL was last visited (`url` turns null). It's the rollback's action: deploy on
production, write elsewhere
(`api.rs::a_deployment_without_traffic_answers_on_its_own_url_until_put_live`).

## Following a tag

An image service's environment can follow its tag (`follow_tag`; Settings' "Follow its
tag"; `roll apps env --follow-tag true`), as Railway's image auto updates do:
every five minutes the owner asks the registry what the tag points at (a manifest `HEAD`
through `Runtime::remote_digest`, no pull, with the service's registry login when it's that
registry's, after the same public-address check a deploy makes) and compares it with the digest
its live deployment pinned. A new one deploys (actor `tag watch`, "nginx:1.27 moved to
…"), through everything a deploy does: pulled and pinned again, health-checked, a gradual
rollout when the service has one. Each environment remembers the digest it last acted on, and
only a move past it deploys: a rollback while following isn't undone, and a digest whose deploy
failed isn't tried again every five minutes. A deploy already on its way is left alone, and a registry
that doesn't answer is a line in the environment's log. Off by default: a deployment runs the
digest it pinned until someone deploys, so a push to a tag never changes production by
itself unless asked.

## Deploying Git tags by pattern

A Git URL service's environment can deploy the repository's tags instead of following a branch
(Cloud Build's tag triggers: staging follows `main`, production deploys `v*`): `deploy_tags:
"v*"` on the environment (`roll apps env -e production --deploy-tags 'v*'`), `*` any run of
characters, the whole tag matched. The repository's hook (the same one as its pushes) sends a tag
push (GitHub's, Gitea's and GitLab's `refs/tags/…`, GitLab's Tag Push Hook, Bitbucket's `tag`
changes), and with no hook the five-minute watch finds them (its newest new match by version
order, `v10` after `v9`, the older ones marked as seen, and never one older than a release
already seen: a backport tagged after it deploys only through a push the hook sees); each matching tag deploys once, at the commit the repository's own refs say it names
(peeled, for an annotated tag), never what the body says, so a leaked hook URL can't put an old
commit live. The tags already in the repository when `deploy_tags` is set are marked as seen and
never deploy (a pattern matching more than 10,000 already is refused; moving the service to
another repository forgets them all); a tag counts as done once its deploy is queued, so one a
spend cap or a freeze refused is tried again by the next delivery, and two tags on one commit are
two deploys (Bitbucket's push of a branch with its tag deploys both). It goes through what a push
does, `wait_for_ci` included (a tag whose checks fail never goes out): paused, held (built to
`ready`), a freeze, approvals, a gradual rollout; watch paths and `[skip ci]` don't apply, since
tagging is the decision. Its instances have `ROLL_GIT_TAG` (Cloud Build's `$TAG_NAME`), for an
error tracker's release. `null` stops it.
`api.rs::a_public_git_url_deploys_its_branch_and_follows_new_commits`.

## Links on one node

A link's URL on one node names the host's loopback: rolld's Postgres proxy is
`127.0.0.1:55432`, and the other products listen on loopback too. A container can't reach that.
Its `host.docker.internal` is the bridge's gateway, where a loopback listener doesn't answer,
and a host firewall can drop every packet from a container to the host (ai-server's does).
`runtime/links.rs` gets around both without opening anything:

- **A unix socket.** When a variable names a loopback `host:port`, the Docker runtime rewrites
  it to `roll-link-<port>:<port>`. It serves that port on a unix socket,
  `<home>/apps/links/<port>/s.sock`, which forwards to the loopback port it stands for.
- **A relay.** Before an instance is made, the project network gets a relay for each such port
  (`roll-apps-link-<project>-<env>-<port>`). The relay is `socat`, pinned by digest, under the
  alias `roll-link-<port>`. It connects each caller to the socket through a bind mount, so no
  firewall is involved. It has a read-only root, no capabilities but binding a low port,
  32 MiB and 64 processes, and it restarts with the daemon.
- **Narrower than before.** A container reaches only the ports its project's links name, not
  the rest of the host. Removing the network removes its relays.
- **Only roll's own ports.** Only URLs roll writes are rewritten this way (links, roll's own
  listener URLs, roll secrets' links), never a variable a tenant set. A port is served only when
  one of rolld's listeners answers it on loopback (`Docker::with_link_ports`); anything else is
  refused with a warning naming the port. A relay is made only for a port that is served, so a
  variable naming `roll-link-22:22` makes none. `api.rs::a_data_copy_runs_postgres_tools_…`
  checks a copy leaves no socket for a loopback port a variable names.
- **Where it's off.** With a remote Docker daemon, on macOS (Docker Desktop's
  `host.docker.internal` reaches the host's loopback itself), or with
  `ROLL_APPS_LINK_RELAY=0`, URLs are rewritten to `host.docker.internal` as before. Deployments
  made before this keep their old URLs until their next deploy.

`docker.rs::a_linked_database_on_loopback_is_reached_from_the_container` runs on ai-server,
whose firewall drops container-to-host traffic: the app fetches its `DATABASE_URL` at start and
serves the answer. With `ROLL_APPS_LINK_RELAY=0` the same test fails. The Umami template went
live on a real roll Postgres this way on the review rolld (healthy after 12.9 s), where it had
failed before.

## A private network into your own

Cloud Run's Direct VPC egress, Fly's WireGuard peering and Heroku's Private Spaces let an app
reach a database or an API that only answers inside the customer's own network. In roll, an
environment's private network is a WireGuard peer into that network, and routes the app reaches
through it (`PUT …/environments/{env}/private-network`, `roll apps private-network --secret
roll://production/WG --route db.acme.corp=10.0.3.4:5432`, `apps_set_private_network`):

- **The config stays in roll secrets.** `secret` is a `roll://` reference to the environment's
  own secret holding the WireGuard config. It's bound to the person who sets it and read as them
  at every use, so it stops working when they lose the right to reveal it, and a config rotated
  in roll secrets reaches the peer within a minute.
- **Only what a peer needs runs.** The config is parsed and written again: the interface's key,
  addresses, listen port and MTU, and each peer's key, preshared key, endpoint, allowed IPs and
  keepalive. `PostUp` and the other hooks would run a command as root in the peer, `DNS`,
  `Table` and `FwMark` change how it resolves and routes, and a full tunnel (`0.0.0.0/0`) would
  send the peer's own traffic in: each is refused, said without the config's text, and every key
  must be a WireGuard key (so `wg` never echoes one into a log).
- **The app changes nothing.** Each route is a name (`db.acme.corp`, with a dot so it never
  shadows a service) and a `host:port` in the customer's network. A peer container
  (`roll-apps-peer-<service>-<env>`) holds the tunnel in a network namespace of its own, with
  `NET_ADMIN` there and nothing else, forwarding off (IPv4's, and IPv6's where the host has it:
  the forwarders end each connection in its namespace and dial the tunnel themselves, so the
  tunnel reaches only their ports, never the environment's network behind them; review 31,
  finding 5), a read-only root and its config only in memory (written
  through stdin, never argv, an env or a disk). One forwarder a route (the link relays' pinned
  `socat`, no capabilities but binding its port) shares that namespace and answers the route's
  name on the project network, so `postgres://db.acme.corp:5432/…` works as it does inside the
  customer's network. Each route's port is its own; each name is one service's in the project
  environment, and never under `.internal` (the project's services' own names there, any of
  which can be made later).
- **A route goes into the tunnel, never past it.** A WireGuard route's target is an address
  inside the config's `AllowedIPs` (not a name, nor a loopback, link-local or broadcast address);
  a Tailscale route's is a tailnet address (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`) or a MagicDNS
  name (`….ts.net`), never the node's own port 1055. The forwarders connect only to those, so a
  closed environment's code can't use the peer's way out to reach anything else.
- **It's kept running.** It's made before a deploy's instances start, when it's set, and checked
  each minute on the owner, each environment on its own and never holding up the minute's other
  work: a peer stopped, a forwarder gone or a config changed is made again, and one that keeps
  failing is tried again after 1, 2, 4… minutes (30 at most). One change to a peer runs at a
  time, and deleting the environment or the service waits for one in flight, then removes it.
  `GET …/private-network` says `running`, `failed: why` or `waiting for a deploy`. Deleting the
  environment or the service takes it, and a takeover keeps it.
- **Closed environments too.** A closed environment's peer answers on its closed network and
  reaches its endpoint through a network of its own (`<peer>-out`). Its instances have no route
  out and no way to add one, so they reach the routes' names and still nothing else: the
  customer's hosts join roll as what a closed environment may reach.
- **Or a Tailscale node** (Railway's template, Fly's): `kind: "tailscale"` with an auth key as the
  secret (`login_server` for a Headscale control server). The node runs Tailscale's own pinned
  image in userspace with no capability at all, no tun, and its key and state only in memory (an
  ephemeral node; `tailscale up` reads the key from a tmpfs file); it accepts the tailnet's subnet
  routes, and each route's forwarder connects through the node's SOCKS5 server, so a target can be
  a tailnet address or a MagicDNS name. The node runs with `--shields-up`: nothing in the tailnet
  can connect in to it (and through it to the project network). Its key must be reusable and
  ephemeral: each start is a new node, gone from the tailnet when it stops. `login_server` is a URL
  the tenant chose, so it must be a public one (refused if it names or resolves to a private
  address). `roll apps private-network --tailscale --secret roll://production/TS_KEY --route
  api.acme.corp=api.tail1234.ts.net:443`.
- **Who may.** Setting or removing it is admin, as a shell is (it reaches into the customer's
  network); its routes and reference are read.
- **In the dashboard** it's "Your own network" in the service's Settings
  (`components/resource/service/settings-net.tsx`): its tunnel, reference, routes and status,
  and a form that takes what the CLI takes (the kind, the `roll://` reference, a control server,
  routes `NAME=HOST:PORT` a line) and refuses what the API would before sending it. The reference
  field keeps only a reference: a config or a key pasted there is dropped and said. Removing it
  asks first (`settings-net.test.tsx`).

`api.rs::a_private_network_reaches_the_customers_hosts_through_a_peer`,
`docker.rs::a_private_network_reaches_a_host_inside_a_wireguard_tunnel` (a WireGuard server whose
web server answers only on the tunnel's address, reached by the route's name from the project
network, then the same from a closed network, which still doesn't reach the internet) and
`a_tailscale_private_network_reaches_a_host_on_the_tailnet` (a Headscale server and a customer's
node whose web server answers only on its tailnet address).

## Egress

An environment with `egress: {mode: "roll", hosts}` (`PUT …/environments/{env}`; roll previews
sets it on a preview's environments from the project's `egress` and `egress_hosts`) can reach
roll and nothing else, so a fork's preview can't send its branched data anywhere:

- **A build on a network of its own, without its secret values.** BuildKit's own builds take
  no network but `host` and `none`, so every build runs on a builder of its project's (Builds,
  "A build's network"), and a closed environment's on another one, its closed builder
  (`roll-apps-build-<project>`, `docker buildx` with the docker-container driver, its image
  loaded into the daemon after), which no trusted build shares: a network made `--internal`
  with Docker 28's isolated gateway, so a step reaches neither the host's services nor the metadata endpoint
  (169.254.169.254) nor any private range. Its only way out is an egress proxy of its own that
  lets any host through on 443 and 80, connected to public addresses only; its steps get it as
  `HTTPS_PROXY`/`HTTP_PROXY` (by address: BuildKit's steps resolve with public DNS), which npm,
  pip, apk, apt, Go and cargo read, and the builder pulls base images through it. A tool that
  ignores the proxy variables gets no network. The builder is made on the first closed build and
  goes, with its cache, when the project's last service does. A network of a process that stopped
  without deleting its projects (a test's, a killed node's) goes once nothing has run on it for
  ten minutes (`Runtime::sweep_build_networks`, each prune): it would otherwise hold a /27 of
  `ROLL_APPS_NETWORKS` for good. The build still gets no variable
  that is a secret (sealed, a roll secrets value that isn't plain, a link's credential), carries
  a URL password, or holds a secret value of eight characters or more (a reference that copied
  one), since public hosts are reachable (`ResolvedVars::without_secrets`). Its instances still
  get them all. The environment says `build_closed: true`, which roll previews checks before it
  builds a fork's head under `roll`, and the deploy itself says `closed: true` (refused unless
  it's built closed, and refused as unknown by a node that predates it: a rolling upgrade fails
  closed). A node that can't build a closed environment closed fails the build rather than
  build it on the default network. A build that needs one (a private registry's token) needs
  the environment open. Measured on ai-server (`pnpm test:apps --docker`,
  `a_closed_environments_build_has_no_way_out_but_the_proxy`): a first closed build of a small
  image, its builder made, takes 13 s; each build also loads its image into the daemon.
- **A fork's preview's pages stay on the preview** (roll previews' own proxy's `fork_policy`).
  The egress rules hold a fork's server; its pages run in a reviewer's browser, which could
  send what they show (rows, the reviewer's own view) to another site. So an ephemeral
  environment built closed answers its HTML with `Content-Security-Policy: default-src 'self'
  <origins> 'unsafe-inline' 'unsafe-eval' data: blob:; form-action 'self' <origins>; base-uri
  'self'`, beside the page's own policy, never in its place (a browser enforces both). Inline
  scripts, eval, `data:` and `blob:` stay allowed, so pages run as before. `<origins>` are the same
  environment's hosts across the project's services: their generated hosts and custom domains,
  read when the environment's gate is made, so a service added to the preview later counts
  from its gate's next change. Production, a preview that isn't closed (a trusted branch's), and
  every other environment get nothing (`a_forks_preview_pages_load_only_from_the_preview`).
  What a preview's app writes is marked from outside for roll MCP's lockdown, as roll previews
  marks an untrusted preview's: its logs (`x-roll-outside: true`, and each line of a read
  `outside: true`), errors, traces, routes and vitals (`outside: true` on the answer), its
  events in `/v1/apps/events` (a failed build's error can quote it), and its browser checks'
  failure screenshots and traces (the header). Every ephemeral environment counts,
  and one that can't be read counts too (it fails closed); a team's own long-lived environments
  don't.
- **A network with no route out.** From its next deploy its instances run on
  `roll-apps-closed-<project>.<env>`, made `--internal` (the `.` is in no environment's name, so
  it's never another environment's open network, and a network already there with the wrong
  kind is refused, not joined), with Docker 28's isolated gateway (needs Docker 28 or later, and it's checked: on an older one no
  such network is made, and what needs one is refused, saying so): the network has no address of
  the host's, so its code reaches none of the host's services (nothing the node serves on every
  interface), and no `host.docker.internal`. Docker publishes no port from such a network, and
  the host can't reach its addresses either, so a web instance's network sandbox runs `socat`
  instead of sleeping (`runtime/ingress.rs`): it listens on a unix socket in a directory
  bind-mounted from `<home>/apps/ingress/<sandbox>/` (as rolld's user) and joins each caller to the
  app's port in its namespace, and rolld answers on a loopback port of its own for it, so the
  proxy reaches it at `127.0.0.1` as any other. Its waker is as an open one's: asleep, another
  service on the network reaches it by name and wakes it, and rolld's own connections (from the
  sandbox's loopback) are told apart (`docker.rs::a_private_caller_wakes_a_sleeping_service`).
  A closed network made before this keeps its gateway until its environment's last service goes;
  with network sandboxes off (`ROLL_APPS_NETNS=0`) closed networks keep it too. Deleting an
  environment removes everything labelled for it first (`Runtime::list_env`: an earlier
  process's instances, sandboxes, wakers and runs too), so its network and its relays go with it
  (a network left behind holds a block of `ROLL_APPS_NETWORKS`).
  Its links' relays are on the same network, so roll's databases are reached as before; the
  project's other closed services there by name.
- **A network from an older Docker.** An environment that runs on a network made with a Docker before
  28 goes on running there, and its `notices` say that it isn't fully closed. Updating Docker doesn't
  change a network that's there, nor does a deployment: what runs is still on it. So after the update,
  remove what's on it and the network, then deploy each of its services again (roll makes it anew; they're down in between):
  `docker rm -fv $(docker ps -aq --filter network=<network>)`, `docker network rm <network>`. The notice
  names the network.
- **Listed hosts through a proxy** (`runtime/egress.rs`). `hosts` (`api.stripe.com`, or
  `*.sentry.io` for its subdomains; names only, at most 20) go through a CONNECT and plain-HTTP
  proxy in rolld on a unix socket, reached from the network through a relay
  (`roll-egress-<digest>:3128`, the links' `socat` image). It allows only a listed host on 443
  or 80, connects only to public addresses and never the machine's own (a listed name that
  resolves privately is refused like an unlisted one), and keeps the hosts it refused, which the environment shows
  (`egress_refused`). A proxy is its network's own (named by the SHA-256 of the network and the
  list). A network's proxies hold at most 256 connections at once between them, whatever their
  lists (past it a caller is closed). A list no live template on the node names any more (it
  changed, its service went) loses its proxy, socket and relay an hour after it was last asked
  for (the reaper's ten-minute pass); a network that goes takes its proxies with it. An accept
  that fails (out of file descriptors) waits 100 ms before the next. A plain HTTP request goes alone: its `Host` is the checked URL's, it's closed after, and
  nothing else on the connection is sent; a chunked body is refused (411). An HTTPS tunnel is
  checked by the name it asks for (CONNECT), not its TLS SNI, which the proxy can't read. A
  project environment's closed services share its network, so their lists add up: what one may
  reach, another there can reach through its proxy. Instances get `HTTP_PROXY`/`HTTPS_PROXY` (and lower case), with
  `NO_PROXY` naming roll's own (`.internal`, the relays, the project's services); their own
  variables win.
- **Keys used without being seen** (roll secrets' placeholders; docs/secrets.md, "Using a key
  without seeing it"). A key bound to hosts (`PUT …/secrets/{key}/hosts`, `api.stripe.com`) comes
  to a closed environment's instances as a placeholder (`rlph_…`), never its value: the project
  environment is the consumer (`apps:<project>/<env>`), made by whoever last set its egress
  (recorded in that write: a person, or the token itself, so revoking or narrowing it stops what
  it made; roll previews, calling as the operator, names its rules' maker with `closed_by`, or
  `null` for no one, which withholds the bound keys: the operator's alone, any caller on an open
  daemon, a token only with admin, never a user's token or a signed-in person; for an environment closed before
  that was kept, the project's owner; the operator only for the operator's own projects), so it
  swaps only while they may reveal there. When they no longer may (roll secrets' 403
  `maker_unreachable`: demoted or removed from the project, a token revoked or narrowed; any
  other refusal fails the deploy), the keys bound to hosts are
  withheld (never their values instead, and never the root's key of the same name instead of one
  in the service's folder: that fails the deploy, naming it) and the environment's log says so and
  names them; an untrusted preview
  (a fork's) resolves as code nobody vetted (no protected environment, a placeholder only where a
  binding opts in to untrusted readers). Placeholders are made only for instances, once a
  deploy for its build and once for its instances. A listing or the staleness check never makes
  one (a key bound to hosts is a marker there), since each one made is a record, an audit row and
  new random text. A deployment's staleness hash takes a placeholder's binding (its hosts), never
  its text. A dynamic credential is refused, as the open path refuses it. Once an environment is
  open again and what runs was deployed open, its placeholders and interception end, unless
  another service of the project is still closed there. Its egress proxies
  terminate TLS for a listed host its keys are bound to (and only those: every other listed host
  stays a tunnel) with the interception CA's leaf, swap each request's placeholders through roll
  secrets' filter, and re-dial with real verification (`crates/roll-intercept`, shared with roll
  previews, and rolld's `CaInterception`), through the network's one `roll_intercept::Interceptor`,
  bounded as a preview's is: 16 intercepted connections at once (more are closed at once and
  counted as refused), one leaf per binding made once for the CA's life (a wildcard binding's
  names `*.base`, so made-up names under it make nothing new; at most 256 kept), the system's roots read once
  a process, and 10 s for the host's connection and TLS. Its instances trust the CA: a file of the host's roots
  and the CA at `/etc/roll/intercept-ca.pem`, named by `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
  `REQUESTS_CA_BUNDLE` and `CURL_CA_BUNDLE` (the app's own win). That covers Node, Python
  (requests, httpx through `SSL_CERT_FILE`), Ruby, PHP, Go, curl and OpenSSL-based clients. It
  doesn't cover a JVM (its truststore is its own: add the file with `keytool`, or
  `-Djavax.net.ssl.trustStore`), .NET on Linux before it reads `SSL_CERT_FILE`, rustls with
  `webpki-roots` (compiled-in roots: use `rustls-native-certs`), or an app that sets its own
  `SSL_CERT_FILE`. Those need the CA added by the app's image or start command. The services of
  one project environment share one CA (the consumer is the project environment), and an awake
  closed environment moves its instances to the next CA about once a day. The CA lives a day, and can end
  early (a binding narrowed, a placeholder revoked; roll secrets' proxy then refuses its
  connections). Each minute the owner asks roll secrets which CA stands: a new one comes three
  hours before the old one's end, or when its placeholders are bound to a host the CA doesn't
  name. The CA's key lives only in the node that made it.
  - **The proxy is the network's:** every closed service of the project environment sits on one
    closed network whose proxies serve one CA, so the move is the network's. While any service
    there runs instances, each service's new instances and templates trust both CAs, and the
    proxies switch only once every service on the network trusts the new one
    (`api.rs::a_closed_environment_uses_its_keys_without_seeing_them`). One-off containers
    (a job, a cron run, a sandbox with the variables, a deployment's own URL's instance) keep the
    bundle they started with; the switch waits for the environments' live instances only, so one
    still running past it (a long job) meets a CA it doesn't trust until it ends.
  - **While instances run:** they move to the live image again (a rollback to the active
    deployment, keeping its variables), with a bundle that trusts both the CA its proxies serve
    and the new one, so no running instance meets a CA it doesn't trust. This happens at most
    every ten minutes (an hour after a move that didn't start), and a freeze or approvals don't
    hold it (it's the same image).
  - **When a variable can't be read then**, nothing is made (a deploy would stop on it), the
    environment's log says why once, and it's looked at again every ten minutes. A linked database
    that's gone holds the move up to the last hour of the CA its proxies serve (or for one more
    look, once that CA has ended): then the instances move without its variables, as a sleeping
    one starts without them, and are replaced if it comes back
    (`api.rs::a_closed_environment_whose_database_is_gone_moves_before_its_ca_ends`). A `roll://`
    reference that can't be read holds it for as long as that lasts: the CA is renewed three hours
    before its end, so after that long the calls to the hosts its keys are bound to fail until the
    reference can be read, or is removed and deployed.
  - **While it sleeps (or is paused):** its template is made again at once, with the new CA and
    new placeholders; nothing starts. If a request woke it meanwhile, those instances are moved
    as running ones are.
  - **Placeholders:** they last two days, past one CA's renewal, and no live placeholder while
    it's still closed means they're made again, never that nothing is bound. So an environment
    asleep past a day wakes with live ones. They're made only for instances: a build gets
    markers (it has no interception), and a deployment's own URL reuses the template its live
    state has, or one made a minute ago.
  - **After a restart or a takeover:** the instances it adopts trust a CA no node can serve now,
    so they're moved to the one its proxies serve, and moved again each minute's check until a
    deploy of theirs is live.

  Its placeholders end with the project environment's last closed service there: once no
  service's environment is closed and none runs a deployment that was deployed closed (on any
  node). What its interception did (requests filtered,
  placeholders swapped, the latest refusals' reasons) is on the environment as `intercepted`, as
  `egress_refused` is, for roll previews' sheet.
  `api.rs::a_closed_environment_uses_its_keys_without_seeing_them`,
  `api.rs::a_closed_networks_intercepted_connections_are_bounded`,
  `egress.rs::a_covered_listed_host_is_intercepted`.
- **Never open by accident.** A runtime that can't close a network refuses `roll` (409), and a
  deploy of a closed environment on one fails instead of running open. Fargate can't yet (a
  security group per task with no outbound rule is in "Next").

`docker.rs::a_closed_environment_reaches_nothing_but_its_listed_hosts`: on real Docker, the
instance is served on its closed network, a direct connection out fails, its proxy refuses an
unlisted host, and the refusal shows. `api.rs::closed_egress_runs_on_its_own_network_with_a_proxy`
checks the settings and what instances are made with; `egress.rs`'s unit tests the proxy
(tunnels, origin-form requests, refusals, private addresses).

## Region

Each service and environment says where it runs (Railway's, Render's and Fly's regions). One roll
deployment runs one region today: a node alone is one place, and the fleet runs one region. The
field makes that visible, and gives a second region a home without a breaking change.

- **Where it runs.** `GET /v1/apps/regions` lists `{ id, name, default, available }`. Today it's one
  row, this deployment's: `ROLL_APPS_REGION`, else the edge's region (`ROLL_EDGE_REGION`, or the
  edge's own when it's on), else `local`, named "This server".
- **Choosing one.** `run.region`, on a service or as an environment's own (`PUT …/environments/{env}`
  `{"run": {"region": …}}`, one of the fields an environment may set), and `roll.toml`
  `[app.run] region` at a build, are checked against `available`. Another is a 400
  `region_unavailable` ("only local runs services here"), so a `roll.toml` written for the fleet
  fails loudly on a laptop instead of running somewhere it didn't ask for. Left out, it's the
  default. It's a run setting, so the gate decides it as it decides `run` (production's is a
  deploy). `ROLL_APPS_REGION_ANY=1`, for development only, takes any well-formed id as a label:
  nothing moves.
- **What each environment says.** Every environment answers `region` (the one in effect; its
  summary in a list too), `region_from` (`environment`, `service` or `default`), `databases_in`
  (where the databases it links are, for those whose product says: a Postgres project's `region`,
  its `local` read as this deployment's), and `far_from_data` (one of them is elsewhere, which can't
  happen with one region yet).
- **Where it shows.** The dashboard shows none, as there's nothing to choose yet.
  `roll apps list` has a region column, `roll apps env
  <env>` prints the region and `--region <id>` sets it (`--region ""` goes back to the service's),
  and `roll apps regions` lists them. No map, no flags.
- **Later, on the fleet.** `available` lists each region whose ECS cluster and node pool exist,
  and placement reads `run.region`: a change is a redeploy into the new region, a switch
  (`Store::switch_active`) and a drain of the old one, never a volume moved (one with a volume is
  refused until EFS replication exists). Several regions per environment is `## Next`'s
  `run.regions`, with `run.region` kept as the one-region form.

## Outbound IPs

The addresses services' outbound connections leave from, to paste into a partner's or a
database's allowlist (Railway's and Render's static outbound IPs, Fly's egress IPs).

- **The operator names them.** `ROLL_APPS_EGRESS_IPS=203.0.113.7,2001:db8::7` lists a node's own
  addresses. `GET /v1/apps/egress-ips` answers `{ ips: [{address, region, family}], stable: true,
  source: "node", note: null }`. It's the deployment's, the same for every caller, so it's a `read`
  row; it isn't public either (`private, no-cache`, rolld's default).
- **Unset, it says so.** The answer is `ips: []`, `stable: false` and `note: "this node's outbound
  address isn't configured (ROLL_APPS_EGRESS_IPS)"`. roll never guesses by asking an outside "what's
  my IP" service: that's an outbound call nobody asked for, and behind NAT it's wrong for some
  routes.
- **On each environment.** Every environment answers `egress_ips` and `egress_stable`, and
  `egress_source`: `node`, or `proxy` for a closed environment (`egress: roll`, "Egress"), whose
  code's connections leave through its egress proxy, which dials from the node: the same addresses.
- **A change is an event.** At start, when the setting differs from the last one this deployment
  stored, `apps.egress_ips.changed` (`data.ips`, `data.was`) goes to every project with services,
  once across nodes (the compare and the events are one write). A notification target asks for it;
  it isn't sent by default.
- **Where it shows.** Settings' "Where it calls from", under Network, has the list, a copy
  button and whether they stay the same. `roll apps egress-ips` (`--json`) lists them, and
  `roll apps env <env>` prints
  them.
- **Later, on the fleet.** A NAT gateway with Elastic IPs per region (`source: "nat"`), the
  addresses read from the stack into `ROLL_APPS_EGRESS_IPS` at deploy time, so the contract stays
  (`## Next`'s "Egress on the fleet"). Then `run.static_egress`, paid, as on Render and Railway.

## The mcp environment

roll's MCP gateway runs a stdio MCP server as the service `mcp-<upstream>` of its project, in an
environment of its own, `mcp` (docs/mcp.md, "stdio servers"). roll apps enforces two rules on it
(`apps_control::mcp_env`). Decided 2026-12-10 (gap review 11, the safest option):

- **Only `mcp-` services run in `mcp`, and an `mcp-` service runs nowhere else.** A deploy, a
  promote or an environment change that breaks this rule is a 403, whoever asks. Making an
  `mcp-` service, or renaming a service to one, is the gateway's alone. Why: the `mcp`
  environment's closed network is shared only by stdio servers, which each take only their own
  bridge's bearer.
- **Only the gateway changes an `mcp-` service.** roll apps refuses the following unless the
  request carries the gateway's mark (`mcp_env::Gateway`):
  - every write to the service or to its environments: deploys, rollbacks, redeploys,
    variables, environment settings, domains, links, its source and run settings
  - a shell, an exec, a tunnel or a session into an instance
  - reading its files or its variables' values

  The operator is refused too. The answer is a 403 that names `PATCH /v1/mcp/upstreams/{id}`.
  That route is how anyone changes what a server runs, and the gateway reviews the change.
  Making an `mcp-` service, or renaming one to `mcp-`, gets a 403 that names
  `POST /v1/mcp/upstreams {stdio}` instead, since no server is registered for the name yet.
  rolld's `apps::ForMcp` sets the mark in process on the gateway's own calls, after
  `stdio::narrow`. It's a request extension, never a header, so no client can send it. On a
  fleet, the node that took the request decides, and a verified hop to the service's owner isn't
  asked again. The gateway's own call carries its mark there, with the operator's standing, as a
  signed forward attribute (`mcp_env::MARK`; docs/mcp.md, "stdio servers", "On a fleet"): an
  unsigned one is a 401.

  What stays open:
  - reads (the service, its deploys and logs, the names of its variables)
  - removing the service, so a server left behind can be cleaned up

  A deploy into `mcp` is an upload, never a hook's, a push's or a watch's. Why: the server holds
  its upstream's credential and its bridge's bearer, which any code deployed there would get.
  The gateway's pins hash tool definitions, not behaviour, so a server with the same tools and
  other code would pass them. As a second line, the gateway sends a message only to a deployment
  it made (docs/mcp.md, "stdio servers", decision 9).

`api.rs::only_the_mcp_gateway_changes_the_mcp_environment`;
`roll-mcp/tests/gateway.rs::a_stdio_servers_service_changes_only_through_the_gateway`.

## A Git URL

A service can build from any Git repository by its URL (a private one with its own login, below) (`{"kind": "git", "url":
"https://github.com/acme/site"}`; a Git URL pasted into New service's search ("Deploy this Git URL"); `roll apps
create --git URL --branch main`; `git = "…"` in a project file), as Render's "public Git
repository" and Railway's and Cloud Run's repo URLs are: a GitHub or GitLab repository with no
app installed and no roll code mirror. `git_source.rs` is the whole of it:

- **Made**: the branch named (`branch`), or the repository's default one, must exist then: an
  `ls-refs` (protocol v2) answers in one round trip. Production follows it.
- **Deployed**: the deploy resolves the branch's head (or takes the `revision` given: a full
  commit id), then the build fetches that one commit shallowly (`depth 1`, `code_git::Client`),
  so a large history costs nothing. The tree is written with the hostile-tree rules: a name is
  one path segment (never `.`, `..` or `.git`), nothing is written over (a repeated name fails),
  symlinks are left out (a link out of the tree would build from the host), at most 100,000
  files and 64 levels; the pack is bounded by `code_git::Limits`. Submodules are left out unless
  `build.submodules: true` (Vercel's, Netlify's, Render's; Settings' "Get its submodules", `roll apps set
  --submodules true`): then each one `.gitmodules` names is fetched shallowly at the commit its
  gitlink pins, from its own URL (relative ones against the repository's; checked as a service's
  own URL is, through the same public-only client; the service's Git login only on the same host)
  and written at its path by the same rules, two levels deep at most and 32 in all
  (`api.rs::a_repos_submodules_come_from_roll_code_and_from_elsewhere`). Git LFS pointers are built as text
  unless `build.lfs: true` (Settings' "Get large files", `roll apps set --lfs true`): then each pointer's
  object is asked of the repository's LFS batch API (with the service's Git login), downloaded
  from the address it answers through the public-only client (an `https` one), checked against
  the pointer's sha256 and size as it streams, and written in the pointer's place, 2 GiB in all and
  1 GiB each (`api.rs::a_git_url_services_lfs_objects_are_built_in_place`). Then it's a build like a repo's:
  its root's `roll.toml` `[app]`, a JS workspace's root, the generated Dockerfile.
- **Fetched safely**: the URL is `https://` (`http://` only where private addresses are allowed),
  carries no credentials, and goes through the same public-only client as webhooks and drains
  (`net::client`: every resolved address checked, no redirects, a timeout), plus the
  literal-address check, since an IP literal skips the resolver.
- **Not a repository on roll code here**: a Git URL on roll's own host (its API's, its
  dashboard's or roll code's Git address, `Sources::git_base`) is refused on create and on
  `PATCH` (400: use `repo`), so a private repo never deploys past its checks with a login. Hosts
  are compared as names (lowercase, IDNA-mapped, a trailing dot dropped: `roll.sh.` is
  `roll.sh`), without the port: any port of roll's host is roll's. An IP literal of roll's host
  isn't refused by name; it fails TLS unless the certificate names the address, and `http://` is
  only allowed where private addresses are. A service made with one before the refusal keeps it
  as it is (deploys, the hook and the watch don't ask again); changing its source asks.
- **Private repositories** on GitLab, Bitbucket, Gitea or any smart-HTTP host (Render's,
  Vercel's, Netlify's): the service's own login (`PUT …/git-login`, `git_login` when it's made,
  `roll apps git-login`, Settings' "Login": a deploy token, an app password or an
  access token, or the name of the project's roll secret that holds it, read from its production
  secrets at each fetch so a rotated token, or one roll secrets issues per lease from the project's
  own GitHub App, just works and nothing is kept here; naming a secret is `deploy` in the
  permissions catalogue, as that production secret then goes to the source's host: whoever may
  change what production runs can already read its secrets, sensitive ones too). The secret may
  also be a reference (`roll://production/git/TOKEN`, any folder): it's bound to whoever sets it as
  production's runtime read (roll secrets' `bind_ref_runtime`; a 403 unless they may reveal it
  for the service, the maker kept beside it) and read as them at each fetch (`resolve_as`, which
  checks again that they can sign in, reach the project and reveal the folder); another
  environment's is a 400, since fetches are the service's whatever environment deploys
  (`api.rs::a_private_git_url_fetches_with_its_login`). A password set here is sealed at rest (`git_auth`, bound to the service) and never returned, never
  in the URL, and sent as Basic auth only to the host it was set for: every fetch
  (`git_source::Remote`) checks the source URL's host against it, and moving the source to
  another repository (host or path) drops it in the same transaction, as a registry login is dropped with its
  registry. The branch check when it's made, the plan, deploys, the watch, the hook's ref check
  and watch paths all fetch with it. A GitHub repository can use it too (a fine-grained token
  with read access to contents), or roll's GitHub App (below).
- **roll's GitHub App** (Vercel's GitHub integration; roll code's App, `GitHubApp` port in
  `integrations.rs`, rolld's `CodeGitHub`): `PUT …/services/{id}/github`, `roll apps github`, or
  Settings' "GitHub" connects a Git URL service on the App's host to the installation that
  sees its repository. Then every fetch uses a short-lived installation token (no personal token
  held), and its deploys post commit statuses (`roll/apps/<service>/<env>`, as a roll code repo's
  do) and GitHub Deployments of each environment (Vercel's: made when a deploy starts,
  `in_progress`, then `success` with the environment's URL or `failure`; production is GitHub's
  production environment, none is transient; the id is kept per deployment,
  `github_deployments`). And it needs no hook: the App's own pushes and pull requests, which roll
  code receives and verifies (`X-Hub-Signature-256`, once per delivery: `Code::on_github_event`),
  are queued for every service connected to that repository through that installation
  (`github_events`, only what deciding reads) and run on each service's owner within a second,
  as its hook's would be (`git_event`: the refs checked, every following environment deployed,
  pull requests and other branches to roll previews; actor `github app`). Installations span tenants (an installation's token reads any repository it sees), so the
  route is operator-only in the permissions catalogue (`OPERATOR_ONLY`), as connecting a repo is
  roll code's admin token's. That keeps grants out; sessions are kept out by rolld's gate, which
  gives signed-in people no `/v1/apps` route (an admin's session carries `Operator`). If roll apps
  ever serves signed-in people, this route must refuse a non-admin session itself. A private repository on the App's host can be made before it's
  connected: its branch check failing there doesn't fail the creation (the App isn't asked: whether
  it sees a repository is no tenant's to learn), and its first deploy waits for the connection or
  a login. Moving the source to another repository drops the connection with the login.
- **Followed**: every five minutes, with the tag watch, the owner asks each of its Git services'
  environments' branches where they are (`ls-refs`, a few hundred bytes). A new commit deploys
  (trigger `push`, actor `git watch`), keyed by the commit so two nodes make one deploy. As with
  a tag, each environment remembers the commit it last acted on: a rollback isn't undone, a
  commit whose deploy failed isn't retried every five minutes, and a paused or held environment
  waits. A push reaches production within five minutes, not at once: no webhook comes from a
  repository roll has no app on. A repo in roll code still deploys on each landing at once.

## Volume backups

A volume is backed up to object storage as a tar (`apps/volumes/<service>/<env>/<unix ms>.tar`),
on demand (`POST …/volume/backups`, "Back up now" in Backups, `roll apps backups
--now`) and on a schedule by its owner: once a day with the newest seven kept, or the volume's own
`backups {every_hours, keep}` (Settings' "Backed up" and "Backups kept"; Fly's snapshot retention,
Railway's schedules: every 1–168 hours, 0 for by hand only, and 1–90 kept, scheduled and by hand
alike), as Railway's volume backups and Render's and Fly's snapshots. A restore can take another
environment's backup of the service (`{from: "production"}`, "Copy to another environment" in
Backups, `roll apps backups -e staging --from production --restore <id>`): staging seeded from
production's data, what staging had backed up first under its own name. Copying another
environment's files needs reveal there for a scoped token, as copying its variables does. A throwaway busybox container with no
network mounts the volume read-only and streams `tar c` into `Objects::upload`, so nothing holds
the volume in memory; it's the disk at that moment, so an app mid-write can leave a file half
written, as any snapshot of a running disk. The container's exit is checked at the end of the
stream, so a backup that stopped short (a daemon error, an image it couldn't pull) fails instead
of being stored, and never rotates a good one out. A restore (`…/backups/{id}/restore`)
downloads the backup whole and checks it against its listed size before touching anything,
then holds the environment asleep under its wake lock (requests get a 503 for that moment;
rollouts and cron runs on the volume wait or refuse), extracts the tar into a staging directory
on the volume, and only once it extracted whole swaps the old files for it; a broken tar leaves
the volume as it was. It runs on its own task, so a client that goes away can't leave it half
done or the environment held. The next request wakes it. The hourly backups run on their own
task too, never on the reaper's loop. Both are in the audit
trail. Without object storage on the node, backups answer 409. (Fargate has no volumes yet.)

What a click can't take back is backed up first. A restore backs up what's there before it
writes, so it can be undone. An environment's deletion (and a service's, for each of its
environments) stops its instances, takes a last backup of its volume and only then removes the
volume, so a service's deletion no longer leaves its volume behind. A deleted environment's
backups stay a week under its name (an environment made again with the name lists them), then
the sweep (one node on the fleet, hourly) removes them. A daily backup that fails is said in the
environment's log and is a `volume.backup_failed` event, notified by default; the last one that
worked stays. `a_volume_is_backed_up_and_restored`.

A template's server (MySQL, MongoDB, RabbitMQ) keeps its users and passwords in its files, so a
backup from before a password rotation, or another environment's, brings back other ones than the
variables name. Once the restored server runs, roll sets it to the variables, as RDS keeps a
restored instance's master password: the administrator and the link user get the variables'
passwords, root signing in with this environment's password, else the backup environment's
(RabbitMQ's `rabbitmqctl` with the Erlang cookie on the volume). The passwords go in the command's
environment only, as a rotation's do. A rotation whose old password still waits keeps it working
(MySQL's `RETAIN CURRENT PASSWORD`, skipped when the server already takes the new password, so
the waiting one isn't dropped; the old MongoDB or RabbitMQ user stays until its revoke). Only the
administrator and the link user are set: any other user on the backup's server (another MySQL
account, MongoDB's or RabbitMQ's `app_2` of a swap) stays as it was with its password, so a
template preview seeded from production keeps production's other users; drop them in a shell if
that matters. It's
the pass every 10 s on the service's owner that does it, from a record the restore leaves, so a
restart still does it; one that fails is said once in the environment's log and tried again,
waiting twice as long each time, 8 times at most (then the log says to restore again or set them
in a shell). Another environment's backup needs reveal there, and its administrator's user and
password are read once, by that checked restore and before the volume is touched (a source that
can't be read fails the restore with the volume as it was), and kept sealed in the record until
it's done: nothing a shell in this environment does makes roll read the other environment's values
again. While the converge runs, its own process holds that password as an environment value, which
an administrator's shell in this environment could read; set the source's password again after
seeding from it if that matters. A record waits while no instance runs, without counting a try.

A template's preview ("Templates in previews") is never backed up: neither on the schedule, by hand
(409), before a restore into it, nor when it's deleted. It goes with the preview.

## MySQL

roll has no MySQL product: MySQL is a **template**, an image service of the project that roll
sets up (Railway's MySQL template, Render's private services). Ghost, WordPress, Laravel and
older Rails apps run on it. Make one:

- `roll apps create db -p shop --template mysql`
- in roll.toml, `[apps.db]` with `template = "mysql"` (`roll up --all`, the dashboard's import)
- in the dashboard, "MySQL" in the template gallery (an empty project's canvas, New service's "A
  template or a file", `/dashboard/deploy?template=mysql`)

`POST …/services {template: "mysql"}` is what all three send (`apps_control::template`). The
service gets:

- **Its image:** `mysql:8.4` (the LTS line), pinned by its index's digest
  (`apps_build::templates::MYSQL_IMAGE`).
- **Its network:** a TCP service on 3306 that's never public. It answers only on the project's
  network, at `db.<env>.internal:3306`. It has no `up.roll.site` name and no public TCP port.
  `run.public: true` is a 400, at creation and in Settings. To reach it from your machine, use
  `roll apps proxy -s db`, a tunnel to its port.
- **Its passwords:** `MYSQL_ROOT_PASSWORD` and `MYSQL_PASSWORD` are 32 random characters, made
  when the service is. `MYSQL_DATABASE` and `MYSQL_USER` are `app`. All four are sealed service
  variables: an instance gets them as environment values, and nothing shows them again. The
  image reads them on its first start, which makes the database and its user.
- **Its size:** 1 CPU and 1 GiB, one instance (`min_instances` and `max_instances` 1), a 300 s
  health timeout for the first start's initialization, and 60 s to shut down cleanly.
- **It stays up:** a database woken by its first query would make that query wait for InnoDB to
  start, and a frozen mysqld drops its clients' connections. It's billed while up, as any
  `min_instances: 1` service is.
- **Its volume:** 10 GB at `/var/lib/mysql`, one writer. A deploy stops the old instance before
  the new one starts.

**The link.** `roll apps link service db -s web` (or `links = ["db"]` in roll.toml, or the
canvas) gives `web` these variables:

- `DATABASE_URL=mysql://app:<password>@db.production.internal:3306/dashboard` (each part
  percent-encoded)
- `MYSQL_HOST`, `MYSQL_PORT`, `MYSQL_USER`, `MYSQL_PASSWORD` and `MYSQL_DATABASE`

They have no prefix unless the link asks for one (for two databases). The link reads `db`'s
variables in the same environment at each deploy, so it's always what `db` has now. A staging
environment of `web` gets `db`'s staging environment. When `db` has none, the variables are left
out and the deploy's log says so: they never fall back to production's. A preview gets a
database of its own ("Templates in previews").

**Rotating the password** (RDS's and Atlas' in-place rotation, Render's credentials). The image
applies `MYSQL_*` only to an empty data directory, so a new `MYSQL_PASSWORD` alone would change
what links send but not the server. Rotate it instead: `roll apps rotate-password -s db [-e
staging]`, the Rotate password button on `db`'s environment, the MCP tool
`apps_rotate_template`, or `POST …/environments/{env}/template/rotate` (admin on `db`, and a
redeploy of each linked service):

1. roll changes it in the running server first. MySQL keeps two passwords for one user (dual
   passwords), so `app` gets the new one beside the old: `ALTER USER … RETAIN CURRENT PASSWORD`.
   The statement goes in on `mysql`'s stdin, and the password in the command's environment from a
   0600 env file (`docker exec --env-file`), never a command line or the log.
2. It stores the new `MYSQL_PASSWORD`, sealed, where `db`'s variables are: roll apps' rows, or
   its roll secrets folder (as you) once they moved there.
3. It redeploys every service that links `db` in that environment and follows them.
4. Once no deployment from before the rotation runs, is live or is still to go live in any of them
   (their old instances drained), a pass every 10 s discards the old password (`ALTER USER …
   DISCARD OLD PASSWORD`): new logins with it are refused from then on. A linked service whose
   redeploy failed keeps the old one working until its next deploy goes live.

One rotation waits at a time: a second answers 409, naming the linked services that still run
with the last one's old password. A rotation that stopped between the server and the store (a
restart) is finished or undone by the same pass, and an undo that fails waits twice as long each
time, as a revoke does. `MYSQL_ROOT_PASSWORD` isn't rotated: the dumps use it, and it's no link's.
The answer is a 202 with `live: false` unless every redeploy went live. The link's own rotate route still answers 400 for a service link:
there's no credential of the link's own to replace.

**Backups and restore.** The volume is backed up as any volume is ("Volume backups"): daily, the
newest seven kept, by hand with `roll apps backups -s db --now`. Before each backup, roll runs
`mysqldump --single-transaction` of every database in the running instance. The dump goes to
`/var/lib/mysql/roll-dump.sql`, so each backup holds both the files and a consistent dump. The
password goes in through the instance's environment (`MYSQL_PWD`), never a command line. The
environment's log says whether the dump worked; one that fails still leaves the files backed up.

To restore, run `roll apps backups -s db --restore <id>`. This puts the files back, and MySQL
starts on them as it would after a crash. Files copied while mysqld wrote can disagree. If a
table reads wrong, load the dump from `roll apps shell -s db`:
`MYSQL_PWD="$MYSQL_ROOT_PASSWORD" mysql -uroot < /var/lib/mysql/roll-dump.sql`.

**Limits:**

- **One instance:** no replicas and no failover.
- **No point-in-time recovery:** a backup is as recent as its schedule (hourly at most), and the
  dump needs room on the volume beside the data.
- **Not a managed product:** upgrades (a new image is yours to set, a major version MySQL's to
  migrate), tuning, users and grants are the app's. There are no branches, so an environment
  with data of its own gets nothing from it.
- **One node:** Fargate has no volumes yet ("Volume backups"), and the fleet's private names are
  in `## Next`.
- **The template's name stays with the service:** a duplicate ("Duplicating a service") is a
  plain image service.

**WordPress on it:**

```toml
[apps.db]
template = "mysql"

[apps.wordpress]
image = "wordpress:6.8-apache"
port = 80
links = ["db"]
[apps.wordpress.run]
volume = { mount = "/var/www/html", size_gb = 5 }
[apps.wordpress.variables]
WORDPRESS_DB_HOST = "${{ MYSQL_HOST }}:${{ MYSQL_PORT }}"
WORDPRESS_DB_USER = "${{ MYSQL_USER }}"
WORDPRESS_DB_PASSWORD = "${{ MYSQL_PASSWORD }}"
WORDPRESS_DB_NAME = "${{ MYSQL_DATABASE }}"
```

The references read the link's variables at each deploy. Ghost's are the same with
`database__client = "mysql"` and `database__connection__host`, `__user`, `__password` and
`__database` (plus `url = "${{ ROLL_PUBLIC_URL }}"`).

Tests: `api.rs::the_mysql_template_makes_a_private_database_a_link_reaches` (fake runtime) covers
the service, its sealed variables, the refusal, the link and a new password in the next deploy.
`api.rs::a_template_password_rotates_in_place_and_the_old_one_goes_after_the_switch` (fake
runtime) covers a rotation for each template: the server's command with the password in its
environment only, the linked service redeployed with the new URL, and the old password revoked
only once its old deployment stopped.
`docker.rs::the_mysql_template_answers_a_linked_service_on_docker` (`pnpm test:apps --docker`)
starts it for real: a linked worker's query through the link's variables, and a backup's dump.
Measured on ai-server (2026-12-04, load around 50, the image already pulled): live 11.4 s after
it was made (the first start initializes the data directory), and the worker's query answered at
12.9 s.

## MongoDB

MongoDB is a **template** too, made and linked as MySQL is ("MySQL"; Railway's MongoDB template,
Render's private services). Payload, Strapi on Mongo and older Node stacks run on it. Make one:

- `roll apps create db -p shop --template mongodb`
- in roll.toml, `[apps.db]` with `template = "mongodb"`. A Compose file's `mongo` container and a
  Railway project's MongoDB service import as one ("A project in one file", "From another
  platform"), linked from the services that read it. The data doesn't move: use `mongodump` and
  `mongorestore`.
- in the dashboard, "MongoDB" in the template gallery (`/dashboard/deploy?template=mongodb`, and among
  the databases in the Add list)

`POST …/services {template: "mongodb"}` is what all three send. The service gets:

- **Its image:** `mongo:8`, pinned by its index's digest (`apps_build::templates::MONGODB_IMAGE`).
- **Its network:** a TCP service on 27017 that's never public, at `db.<env>.internal:27017` on the
  project's network only. `run.public: true` is a 400, at creation and in Settings. `roll apps
  proxy -s db` reaches it from your machine.
- **Its credentials:** `MONGO_INITDB_ROOT_USERNAME` is `root` and `MONGO_INITDB_ROOT_PASSWORD` is
  32 random characters, made when the service is; `MONGO_INITDB_DATABASE` is `app`. The image
  makes the root user in `admin` on its first start. Root is for backups and you; links get an
  **app user**: `MONGO_APP_USERNAME` is `app` and `MONGO_APP_PASSWORD` is 32 random characters,
  made in the `app` database with `readWrite` on it only. roll makes it in the running server as
  soon as the first deploy is live (`mongosh` as root in the instance, the password in its
  environment), so a linked service's first connections may wait a few seconds for it; drivers
  that retry, or a restart, get through. It isn't made by an init script on the first start: the
  image's init phase listens on 127.0.0.1 only, and a longer one makes roll's start check refuse
  the deploy. All five credentials are sealed service variables that go to the instance as
  environment values, never on a command line.
- **Services made before the app user:** they linked root. Their next deploy (any deploy of `db`
  that goes live) makes the app user in the running server and stores its variables, sealed, in
  roll apps' own rows; the services that link `db` get it from their next deploy, and the
  environment's log says so. Each deploy of `db` also gives the app user its stored password
  again, so a password changed by hand agrees with what links send (a volume restore sets it
  then, "Volume backups"). That runs under the same claim a rotation takes, so the two never
  make the user with different passwords: a rotation meanwhile is a 409, and one going on wins.
- **Its size, uptime and volume:** as MySQL's: 1 CPU and 1 GiB, one instance that stays up, a
  300 s health timeout and 60 s to shut down, and 10 GB at `/data/db`, one writer.

**The link.** `roll apps link service db -s web` (or `links = ["db"]`) gives `web`:

- `MONGODB_URL=mongodb://app:<password>@db.production.internal:27017/dashboard` (each part
  percent-encoded; the user is authenticated against `app`, where it lives). A service made
  before the app user links `root:<password>@…/dashboard?authSource=admin` until its next deploy.
- `MONGODB_HOST`, `MONGODB_PORT`, `MONGODB_USER`, `MONGODB_PASSWORD` and `MONGODB_DATABASE`

It reads `db`'s variables in the same environment at each deploy, from its roll secrets folder
once they've moved there, as MySQL's link does. Payload takes `DATABASE_URI = "${{ MONGODB_URL }}"`.

**Rotating the password.** As MySQL's ("MySQL"): `roll apps rotate-password -s db`, the button,
`apps_rotate_template`. MongoDB keeps one password per user, so the rotation makes a second user
like the first (`app_2`, with `app`'s roles; `app` and `app_2` take turns), stores
`MONGO_APP_USERNAME` and `MONGO_APP_PASSWORD`, redeploys the linked services, and drops the old
user once nothing from before runs. The script goes to `mongosh` as its argument and holds no
password: it signs in as root and reads the new one from its environment. On a service made
before the app user, the rotation makes it and stops there (root stays, and links move to the app
user with the redeploys). Root's own password is yours to change: change it in MongoDB first
(`db.getSiblingDB("admin").changeUserPassword("root", "…")` through `roll apps shell -s db`), then
set `MONGO_INITDB_ROOT_PASSWORD` on `db` and redeploy `db` (the dumps read it from the instance).

**Backups and restore.** The volume is backed up daily, the newest seven kept ("Volume backups").
Before each backup, roll runs `mongodump --gzip --archive` of every database in the running
instance into `/data/db/roll-dump.archive.gz`, so each backup holds both the files and a consistent
dump. It's in mongod's data directory because that directory is the volume the backup copies. It
runs only when the volume has as much free space as the database's files take, else the
environment's log says "no room for the dump" and the backup keeps the files and the last good
dump; a failed dump leaves no partial file. The password goes to mongodump's prompt through a pipe
from the instance's environment (the shell's own `printf`), never a command line. The
environment's log says whether the dump worked.

`roll apps backups -s db --restore <id>` puts the files back, and mongod starts on them as after a
crash. If a collection reads wrong, load the dump from `roll apps shell -s db`:
`printf '%s\n' "$MONGO_INITDB_ROOT_PASSWORD" | mongorestore -u root --authenticationDatabase admin --drop --gzip --archive=/data/db/roll-dump.archive.gz`.

**Limits:** MySQL's ("MySQL"): one instance with no replica set (so no change streams or
transactions across documents), no point-in-time recovery, upgrades and users the app's, and one
node.

Tests: `api.rs::the_mongodb_template_makes_a_private_database_a_link_reaches` (fake runtime)
covers the service, its sealed passwords, the refusal, the link as the app user, a service from
before the app user (root until its next deploy makes one), and the link after the variables move
into the folder. `docker.rs::the_mongodb_template_answers_a_linked_service_on_docker`
(`pnpm test:apps --docker`) starts it for real: a linked worker's insert and read through
`MONGODB_URL` as the app user, a backup's dump, and a rotation: the worker redeployed as `app_2`,
and `app`'s password refused once its deployment is gone.

## RabbitMQ

RabbitMQ is a **template** too, made and linked as MongoDB is ("MongoDB"; Railway's RabbitMQ
template, Render's private services). Celery, MassTransit and Spring AMQP run on it. Make one:

- `roll apps create mq -p shop --template rabbitmq`
- in roll.toml, `[apps.mq]` with `template = "rabbitmq"`. A Compose file's `rabbitmq` container
  and a Railway project's RabbitMQ service import as one ("A project in one file", "From another
  platform"), linked from the services that read it.
- in the dashboard, "RabbitMQ" in the template gallery (`/dashboard/deploy?template=rabbitmq`, and
  among the databases in the Add list)

`POST …/services {template: "rabbitmq"}` is what all three send. The service gets:

- **Its image:** `rabbitmq:4-management`, pinned by its index's digest
  (`apps_build::templates::RABBITMQ_IMAGE`).
- **Its network:** a TCP service on 5672 that's never public, at `mq.<env>.internal:5672` on the
  project's network only. `run.public: true` is a 400, at creation and in Settings. The
  management UI and HTTP API listen on 15672, which is never public either: `roll apps proxy -s mq
  --port 15672` opens it at `http://127.0.0.1:15672` on your machine.
- **Its credentials:** `RABBITMQ_DEFAULT_USER` is `admin` and `RABBITMQ_DEFAULT_PASS` is 32 random
  characters, made when the service is; `RABBITMQ_DEFAULT_VHOST` is `/`. The server makes that
  user, an administrator with every permission on the vhost, on its first start; there's no
  `guest`. It's for backups and you. Links get an **app user**: `RABBITMQ_APP_USERNAME` is `app`
  and `RABBITMQ_APP_PASSWORD` is 32 random characters, with every permission on the vhost and no
  tags, so it can't use the management API to make users, read password hashes or change
  policies. roll makes it with `rabbitmqctl` (signed in with the Erlang cookie, the password on
  stdin) as soon as the first deploy is live, as MongoDB's app user is made ("MongoDB"). All six
  are sealed service variables that go to the instance as environment values, never on a command
  line.
- **Services made before the app user:** they linked the administrator (`app`). Their next deploy
  makes an app user named `client` (never the administrator's name, nor the one a rotation swaps
  it for) and stores its variables; links move to it with their next deploys, and the
  administrator stays.
- **Its node name and Erlang cookie:** RabbitMQ keeps its data under its node name, which is
  otherwise the host name, a new one each deploy. `RABBITMQ_NODENAME=rabbit@localhost` (sealed
  with the rest) keeps the volume's vhosts, queues and messages the next instance's. The Erlang
  cookie, which `rabbitmqctl` in the instance signs in with, is made by the server on its first
  start at `/var/lib/rabbitmq/.erlang.cookie`, on the volume (the image's
  `RABBITMQ_ERLANG_COOKIE` is deprecated); nothing outside the instance reaches the node's
  distribution port.
- **Its size, uptime and volume:** as MySQL's: 1 CPU and 1 GiB, one instance that stays up, a
  300 s health timeout and 60 s to shut down, and 10 GB at `/var/lib/rabbitmq`, one writer.

**The link.** `roll apps link service mq -s worker` (or `links = ["mq"]`) gives `worker`:

- `AMQP_URL=amqp://app:<password>@mq.production.internal:5672/%2F` (the app user; each part
  percent-encoded, the vhost `/` too, as the AMQP URI spec says)
- `RABBITMQ_HOST`, `RABBITMQ_PORT`, `RABBITMQ_USER`, `RABBITMQ_PASSWORD` and `RABBITMQ_VHOST`

It reads `mq`'s variables in the same environment at each deploy, from its roll secrets folder
once they've moved there, as MySQL's link does. Celery takes `CELERY_BROKER_URL = "${{ AMQP_URL }}"`.

**Rotating the password.** As MySQL's ("MySQL"): `roll apps rotate-password -s mq`, the button,
`apps_rotate_template`. RabbitMQ keeps one password per user, so the rotation makes a second user
like the app user (`app_2`, with `app`'s tags and its permissions on every vhost; `app` and
`app_2` take turns): `rabbitmqctl add_user` reads its password on stdin. It stores
`RABBITMQ_APP_USERNAME` and `RABBITMQ_APP_PASSWORD`, redeploys the linked services, and deletes the
old user once nothing from before runs. Topic permissions aren't copied. On a service made before
the app user, the rotation makes it and stops there. The administrator's password is yours to
change: `rabbitmqctl change_password admin` in `roll apps shell -s mq`, then set
`RABBITMQ_DEFAULT_PASS`.

**Backups and restore.** The volume is backed up daily, the newest seven kept ("Volume backups").
Before each backup, roll runs `rabbitmqctl export_definitions` in the running instance into
`/var/lib/rabbitmq/roll-definitions.json` (readable by root only): users and their password
hashes, vhosts, permissions, queues, exchanges, bindings and policies, not messages. `rabbitmqctl`
signs in with the Erlang cookie, so no password is in its arguments, its environment or the log.
It runs only when the volume has room for twice the last export and a MiB, else the
environment's log says "no room for the definitions" and the backup keeps the files and the last
export; a failed export leaves no partial file. The environment's log says whether it worked.

`roll apps backups -s mq --restore <id>` puts the files back, and the node starts on them with
its queues and their persisted messages. If the definitions read wrong, load the export from
`roll apps shell -s mq`: `rabbitmqctl import_definitions /var/lib/rabbitmq/roll-definitions.json`.

**Limits:** MySQL's ("MySQL"): one node (no cluster, so no quorum queue replicas or streams
across nodes), messages kept only on the volume, upgrades the app's, and one node of roll.

Tests: `api.rs::the_rabbitmq_template_makes_a_private_broker_a_link_reaches` (fake runtime)
covers the service, its sealed password, the refusals, the link, and the link after the
variables move into the folder. `docker.rs::the_rabbitmq_template_answers_a_linked_service_on_docker`
(`pnpm test:apps --docker`) starts it for real: a linked worker publishes a message and gets it
back through `AMQP_URL`, and a backup's export.

## Data tab

A template database's rows without a client (Railway's Data tab, Heroku's Dataclips): a MySQL's or
MongoDB's **Data** on its service page lists its tables or collections with their sizes, opens
one in a table browser (Supabase's table editor, Railway's data view: sorted, filtered, 100 rows at
a time), and under "Queries" runs one read of your own.
A RabbitMQ's lists its queues and their messages: it holds messages, not rows, and `roll apps
proxy` reaches its management UI.

- `GET …/environments/{env}/template/tables` and `POST …/template/query {query, limit}`
  (`apps-control/src/template_data.rs`; [http-api.md](http-api.md)), under the service, so they
  run on its owner. `roll apps data tables -s db` and `roll apps data query 'SELECT …' -s db`
  print them tab-separated; the MCP tools are `apps_template_tables` and `apps_template_query`.
- **The table browser.** A table opens on its first 100 rows. A click on a column's header sorts by
  it (ascending, then descending), and with Shift, a second and third column after it (`status,-created_at`
  in the address). "Filter" adds filters (every one must match), and the next 100 rows come as the
  end of these is reached, up to 2,000 ("200 of about 12,400
  rows", the table's estimate from `…/tables` while nothing filters it; MySQL's read
  with `information_schema_stats_expiry = 0`, since MySQL otherwise keeps a table's count for a
  day, review 34, finding 3). It knows the
  table, as Supabase's table editor does: it shows its rows or its columns, each column with its
  type and whether it's a key, from the columns read's `fields` (MySQL's `column_type`, Postgres'
  `format_type`, the BSON types a collection's first 100 documents hold there). A filter offers what
  its column's type takes: a date or timestamp `before` and `after` (a date input; the server reads
  the date's digits and writes the literal itself, `DATE'…'`/`TIMESTAMP'…'` on MySQL, an untyped
  constant on Postgres, a BSON date in UTC on MongoDB, and refuses anything else, a day its month
  hasn't too, with a 400), a boolean `is true` and `is false`, JSON `has key` (a key at the top of
  a JSON object: Postgres' `?` on the column as `jsonb` when it's an object, MySQL's
  `JSON_CONTAINS_PATH` with the key a JSON string in the path, MongoDB's `$exists` on
  `<field>.<key>`, where a key with a `.` or a leading `$` is a 400; an array, a string or a number
  has no key, except on MongoDB, whose path steps into arrays: an array matches when one of its
  objects has the key, or for a key of digits when it has that element) and contains, text `=`, `≠` and contains, a number `=`, `≠`,
  `<` and `>`, and a nullable one is null and is not null (a column whose type isn't known, every
  one but the typed ones). A foreign key's cell is a link (`pg_constraint`, `KEY_COLUMN_USAGE`; one
  column of a composite key filters on that column alone) that opens the table it references
  filtered to that value (`=` on the referenced column); plain text when that table isn't in the tables list,
  which holds only those the reader may read (MySQL's `information_schema`; a linked Postgres'
  `has_table_privilege` and its schema's `USAGE`), unless the list was cut. The address keeps the
  table and its sort
  (`place=data&table=…&sort=…`), never the filters, which would carry what somebody looked for;
  a view's download (CSV or JSON) starts at its first row, and "Write this as a query" puts it in
  Queries.
  Pages hold still (review 33, finding 7): every read ends its order with the table's primary
  key, or with none (a view) every column (Postgres' as their text), and MongoDB's with `_id`,
  read with the columns, so a row is never on two pages or none. A filter's `=` on a Postgres
  column is `pg_catalog`'s, so a `citext` column compares as text, case and all (its own `=`
  would ignore case); a MySQL binary column, answered as `0x…`, compares as that text with `=`
  and `≠`; a MongoDB field is one of its collection's first 100 documents' (another is a 400
  saying so). The MySQL client reads in utf8mb4 (review 33, finding 6: without it the image's
  latin1 showed every non-ASCII name and value as `?`). It's read-only. Nothing
  it runs is text the browser wrote: it sends `browse`
  (`{table, database | schema, sort, filters, offset}`) and roll builds the read
  (`apps-control/src/template_browse.rs`), every column one the table's columns read answers
  (else a 400), names quoted and values never SQL text (MySQL's hex literals, Postgres'
  dollar-quoted constants, MongoDB's JSON strings; a date the digits the server read), then runs it
  as a query from the box runs,
  with its bounds and audit (`browse: true`), never kept in anyone's history.
  `roll apps data browse users --sort created_at:desc --where 'plan = pro' --where 'created_at
  after 2026-01-01' --page 2` reads the same (`before`, `after`, `has key`, `is true`, `is false`).
- **How it runs:** as a backup's dump does, an exec in the environment's live instance, woken
  first as a shell's is (the dashboard says so, and waits to be asked), signed in as `roll_read`,
  never root. The reader's password and the query
  are in the exec's 0600 env file, the query on one line, reaching mysql on its stdin through the
  shell's own `printf` (its escapes three digits after `\0`, so a digit after a line break stays
  one); neither is ever on a command line.
- **The reader account.** What keeps this read-only is the server's own grants, not parsing
  the query (review 25, finding 1: the `mysql` client and MySQL's lexer disagreed on where a `--`
  comment starts, and as root that ran any statement). In MySQL, `'roll_read'@'localhost'` has
  `SELECT, SHOW VIEW` on every schema and nothing else (no write, `FILE`, `PROCESS`, `SUPER` or
  user administration) and at most five connections; in MongoDB, `roll_read` in `admin` has
  `readAnyDatabase` alone and signs in from 127.0.0.1 only. roll makes it, or gives it its password
  again and takes back anything else it was granted, each time a deployment goes live and after a
  volume restore (`Template::reader`, `Apps::template_reader`); its password is a sealed variable of
  roll apps' own (`MYSQL_READ_PASSWORD`, `MONGO_READ_PASSWORD`), made the first time and kept
  through a rollback, as the server's other users are. Set anew, the next deploy gives the server
  it. A database deployed before it has none until its next deploy: a read answers 409 saying so (Data offers
  "Deploy it once more"), and never reads as root instead. Reading every schema gives a `reveal`
  caller nothing more: the
  variables' values (root's password too) are `reveal`.
- **Reads only.** Neither takes a control character (below U+0020 but tab, line feed and carriage
  return, and DEL). MySQL takes one statement (a `;` only at its end) starting with `SELECT`,
  `WITH`, `SHOW`, `DESCRIBE`, `DESC`, `EXPLAIN`, `TABLE` or `VALUES`, with nothing the client
  would run itself (`--binary-mode`; a `\` outside a string, `delimiter`), no `/*! … */` and no
  `INTO OUTFILE`, and `--` starts a comment only before whitespace, as the client reads it; it runs
  in a session with `transaction_read_only = ON`. These are layers in front of the grants. MongoDB takes `{"find": …}` or
  `{"aggregate": …, "pipeline": […]}` (relaxed Extended JSON) with no `$out` or `$merge`. There's
  no write toggle: `roll apps proxy` and a shell reach the server for anything else.
- **Bounds:** 500 rows (default 100) and 1 MiB of the client's output at most, cut in the instance
  (`head -c`, so a big table stops streaming there), and the answer's `cut` says which; 15 s, which
  the server enforces too (MySQL's `max_execution_time`, MongoDB's `maxTimeMS`), and then the
  client is killed in the instance. The output is parsed only as far as it's whole (mysql's
  `--xml`, so a NULL isn't the string `NULL`; one Extended JSON document a line from mongosh),
  never sized from what the server printed.
- **Completion** (Supabase's SQL editor): the query box offers table and collection names, a
  table's columns once the statement names it (`FROM t`, `JOIN t`, `t.`, an alias) or a
  collection's fields in a MongoDB filter, MySQL's keywords and MongoDB's operators as you type
  (↑/↓, Tab, Esc; Enter takes a name that starts with what's typed, or one ↑/↓ chose, and is a
  new line otherwise, so `id` never becomes `user_id`; Ctrl/Cmd+Space opens it; nothing while an
  IME composes), nothing inside a string or a comment (`lib/data-complete.ts`); the box is a
  combobox with a listbox to a screen reader. A table's columns come from `GET
  …/template/tables/{table}/columns` (`reveal`, since a collection's field names can be its data,
  as a map keyed by email's are; as `roll_read` like the tables, MongoDB's from its first 100
  documents, whose keys alone the server sends), read once while the page is open (a failed read
  is asked again); without reveal the box still offers tables, keywords and operators. It isn't
  audited, as the tables aren't: it answers names, never rows (review 27 decided so).
- **Permissions:** the tables are `read`; a query is `reveal`, as variables' values are (rows are
  data), and every run that reached the server is audited as `audit.template.queried` with how
  many rows came back, or `failed: true`, never the query or the server's words. A query refused
  before it runs isn't.

- **Saved queries** (Heroku's Dataclips): `…/template/queries` keeps a read under a name in an
  environment (100 at most), checked as a run checks it before it's kept, its text sealed for its
  row as a variable's value is (a query can hold a value; resealed with the rest on a key
  rotation). `POST …/template/query {saved}` runs one as `roll_read` with the same checks, caps and
  audit, the audit naming its id, never its text. Listing, saving, renaming and deleting are all
  `reveal`, as running a query is; the MCP tools are `apps_template_queries`,
  `apps_save_template_query`, `apps_update_template_query` and `apps_delete_template_query`, and
  `roll apps data saved` lists them (`roll apps data query --saved <id>`). A saved query's text
  can change (`PATCH …/queries/{q} {query}`, `apps_update_template_query`): checked as a save is,
  sealed again, and audited as `audit.template.query_changed`, never with the text. In the dashboard, a
  loaded query that was edited can be saved in place or as a new one. Only queries whose
  seal opens count toward the 100 (one mid key rotation is neither listed nor counted). A
  preview's `pv-` environment starts with none: they're kept per environment.
- **A saved query's versions** (Dataclips keep a clip's history): a saved query has a `version`,
  1 when it's saved and one more each time its text changes; each change keeps the text before as
  a version (`sqv_…`, with who wrote it and when), sealed for its own row (service, environment,
  query and version), resealed on a key rotation, the newest 50 a query, gone with the query in
  the same write. `…/queries/{q}/versions` lists them without their text, `…/versions/{v}` has
  one's, and `…/versions/{v}/restore` brings it back as a `PATCH {query}` would (checked again,
  the text it had kept as a version, its links' kept results gone), audited as
  `audit.template.query_restored`; all `reveal`. Every run's audit entry names the version that
  ran (`version`), a link's too, so what a link sent on a given day is in its activity and the
  query's history. The MCP tools `apps_template_query_versions` and `apps_template_query_version`
  read them (restoring is `apps_update_template_query` with that text); `roll apps data saved
  versions <saved>`, `show-version <saved> <v>` and `restore <saved> <v>`. In the dashboard, a saved
  query that was changed has "What it said before": its versions with who and when, one's
  text on a click, and "Use this text".
- **Downloads:** `format: "csv"` or `"json"` on `…/template/query` answers a file of up to 50,000
  rows and 50 MiB of the client's output (`limit` 1–50,000, all of them by default), written as
  mysql or mongosh prints them and never held whole (`template_stream.rs`: rows parsed as each
  completes, the docker exec's stdout read through a bounded reader, a row at most 16 MiB, nothing
  sized from what the server says). One whose run ends within its first 1 MiB is answered whole,
  as before: an error is its status, a cut CSV's `cut` its `X-Roll-Cut` header and its last line
  (review 27, finding 5: a link's reader, a spreadsheet or pandas, never sees a header). Past that it streams,
  200 from then on, so how it ended comes last: JSON's `cut` (and `columns`, since a MongoDB
  document can bring a field after the first rows) after its rows, and a cut CSV's last line
  `# roll: …` (no row starts with `#`: every field is quoted or empty; `roll apps data query --csv`
  prints it on stderr). A field name in it is the data's, so it's written so it can't end the
  line or start a cell (review 27, finding 1): control characters, `"`, `,` and `;` as `\u{…}`, a
  `'` before a formula's first character, at most 100 characters; names are joined with ` | ` and
  parts with `. `, so the whole line is one cell (review 28), still unquoted so it starts with `#`. The run's 15 s covers the transfer too: what was read by then is the
  answer, cut `stopped`. The dashboard's own table keeps 500 rows and 1 MiB. The CSV quotes every
  field, and a cell starting with `=`, `+`, `-`, `@`, a tab or a
  carriage return gets a leading `'`, so a spreadsheet never runs it as a formula, unless it's
  wholly a plain number (`-12.50`, `+3e5`): a number is never a formula, and a `'` would make a
  balance text that a SUM skips. The dashboard
  downloads either; `roll apps data query --csv` prints the CSV.
- **Links** to one saved query (Dataclips' links), made as `admin` with `…/queries/{q}/links
  {days?}` (7 days by default, 90 at most, 10 live a query), revoked with a `DELETE`, gone with
  their query or environment. A link's URL is `/v1/apps/query-links/{service}/{token}`, the token
  random (`rlk_…`, shown once, so secret scanning revokes a leaked one), kept only as a hash and
  looked up on every request on the service's owner. It runs its saved query as `roll_read` with the
  same caps (500 rows; a download's 50,000) and nothing else: the URL names no query, and `format` is its only parameter
  (anything else is a 400), so whoever holds it can't change what runs. A link follows its query's
  id: it runs the saved text as it is when it's read, so changing the query changes what its links
  answer. One read at a time a link (a 409 meanwhile), the slot held by the run itself, so a holder
  who drops the request doesn't free it while the query still runs in the instance; `HEAD`
  answers whether it's live without running anything (link unfurlers and mail scanners send one).
  Each read is audited as `audit.template.queried` by `query link`, with the saved query's and the
  link's ids, and counted; a download is named after the query. A failed run tells the holder only
  `the saved query failed; its owner sees why in the Data tab`, with its status: the server's
  words can echo the saved text, and the 409's name the environment. Its answer is never cached on
  the way (`private, no-store`) or sent on as a referrer. rolld's gate lets `/v1/apps/query-links`
  through, as it does deploy hooks: the token decides.
- **A link's last result** (Dataclips' cached results): a link has `max_age` (seconds, 300 by
  default, 0–86400; `{days?, max_age?}` when it's made, shown in `QueryLink`), and a read answers
  its saved query's last result while it's younger than that, so a spreadsheet's hourly import or
  a chat's unfurler doesn't wake production on every read; `Age` and `X-Roll-Result-At` say how
  old the rows are. It's kept in the store (`query_results`), sealed for its service, environment,
  saved query and link as the query's text is, and only when the whole run came within 2 MiB of
  the client's output and didn't fail: a bigger result runs every read. The store, not memory,
  because it goes exactly when it must on any node: the query's edit, its deletion, the link's
  revocation or leak, its expiry and its environment's deletion delete it in the same write. A key
  rotation drops them all (they can be megabytes, so they aren't resealed). Running the saved
  query in the dashboard is the admin's refresh (`?refresh=1` on the public route stays a 400): an
  answer that came back whole (not cut, not streamed) becomes each of its links' kept result, in
  one write, so the next read doesn't hit production again; one that was cut drops theirs, and
  one that failed leaves them. A kept result answers only the query's version that ran it. A run
  of a query edited while it ran keeps nothing, the link's or the dashboard's: the keep checks, in
  its write, that the query's `updated_at` is still the one the run read (review 27, finding 3; an
  edit always moves it on). Kept results are at most 16 MiB in a project, the
  project's oldest going first, and 256 MiB in all (a node's store; a fleet's shared catalog),
  past which the biggest project's oldest go first, so one tenant never empties another's cache
  (review 27, finding 6); reads run and keep them on the service's owner only, where every link
  read is routed. A run is at most one every 2 s a link (review 26, finding 5), on the owner beside
  the one-at-a-time slot, and a link answers at most 60 reads a minute, kept or run: past that, a
  429 with `Retry-After` before anything else is read or unsealed, kept result or not (review 28,
  finding 2: a kept result answered past the rate still read megabytes from the catalog each
  time). Both are per node (a process's memory), so a takeover or restart
  allows one more. A kept read is audited with `kept: true` once a minute a link, its `reads` the
  kept reads it stands for since the link's last such entry, so a link read in a loop adds one
  entry a minute, not one a read (the audit log is append-only, followed by webhooks and drains,
  so an entry isn't counted up in place); the link's `reads` counts every one. In the dashboard, "Make
  a link" asks how old
  what it shows may be (always read again, up to a minute, 5 minutes, an hour or a day), and each
  link's row says it; `roll apps data link --max-age <s>`.
- **The last result while a link refreshes** (Dataclips always serve the last result and say how
  old it is): a read that would answer 409 (the database waking, unreachable or failing; the
  link's last read still running) or 429 for its floor (2 s between runs) answers the link's kept
  result instead, when it has one read in the last 7 days, however much older than its `max_age`,
  so a spreadsheet shows the last rows rather than `#N/A`; past its 60 reads a minute it's the 429
  (above). It says so: `Warning: 110 - "stale"`,
  `X-Roll-Stale: running | floor | unavailable` (why), JSON's `stale` the same, and `Age` and
  `X-Roll-Result-At` as ever. It passes every check a fresh read does (the maker asked again,
  expiry, revocation, the query's version), is audited as a kept read with `stale`, and never
  refreshes what's kept; a failure is still never kept. The link's `stale_from` says when its last
  read was such a result, and its row in the dashboard says from when it was.
- **A link acts at its maker's rights now** (review 26, finding 1; as roll secrets'
  `maker_reaches`): it keeps who made it (the operator, a token's grant, or a signed-in person),
  and every read asks again, through `integrations::LinkMakers`, which rolld answers with
  roll-access's evaluator as it would that maker's own request to make a link to the query now:
  they must still exist and be allowed `admin` on the service there, and `reveal` (as making one
  needs), outright. A revoked or expired
  token, a person who can't sign in or lost the role, ends every link they made at once, with the
  same 404 as an unknown link. Never cached. A link made before makers were kept reads for nobody.
- **A link that stops tells its maker** (Dataclips' "owner no longer has access"). A read refused
  because its maker can't make the link any more (`stopped_reason: "service"`) or, on a linked
  Postgres, can't read that database (`"database"`) marks the link stopped (`stopped_at`), and the
  project's notification targets hear it as `data.link_stopped` (notified by default): "the link
  to saved query <name> stopped reading: its maker <who> can no longer read postgres <ref>" (or
  make links there), never the query's text. At most once a link a day: when its maker was last
  told is kept on the link's row, so a holder reading it in a loop (60 a minute at most already)
  writes once a day, and the event goes in the same write. Its holder still gets the 404 of an
  unknown link. In the dashboard its row says it "Shows nothing while <who> can't read this database";
  a read that finds its maker able again clears it.
- **Seeing and revoking links.** In the dashboard, a saved query shows its live links
  (who made each, when it expires; "Stop") to whoever may list them (`admin`), and once it has run,
  "Make a link"
  makes one for a day, or 7, 30 or 90, its URL shown once with a copy button.
  `roll apps data links <saved>`, `roll
  apps data link <saved> [--days N] [--max-age S]` (the URL printed once) and `roll apps data unlink <saved>
  <link>` do the same. Links aren't MCP tools (`no-tool.txt`: a standing credential for whoever
  holds it is a person's call).

Tests: `api.rs::a_template_databases_rows_are_read_in_its_instance_and_cut_at_the_limit` (fake
runtime: tables listed, a query answered with the query only in the exec's environment, a write
refused before anything runs, a control character refused, a failed run audited, rows cut at the
limit); `docker.rs`'s template tests run it for real (MySQL's NULL and `'NULL'`, a cut, a line
break before a digit, review 25's escape and `DROP TABLE` refused, `roll_read`'s own grants
refusing a write with the table unchanged; MongoDB's `find`; RabbitMQ's queues);
`api.rs::a_saved_query_runs_as_the_reader_downloads_as_csv_and_shares_by_link` (fake runtime: a
write refused before it's kept, the text sealed at rest, renamed and listed, run by its id as
`roll_read` and downloaded as CSV with a formula cell neutralised and a `-5` left alone, a link
that reads, takes no other query or parameter, is no link under another service's path, and is
refused once its maker can't make it, revoked, leaked or expired, then deleted; a second read
within `max_age` running nothing, an edit dropping it, and a run within the floor a 429);
- **A linked roll Postgres** (Supabase's and Neon's table views, Heroku's Dataclips on Postgres).
  A service that links a roll Postgres has **Queries** on its page, template or not: the same
  query box on the branch the environment reaches (its own with `data: "branch"`, which
  `Environment.data.branches` now names by `branch` id and `name`, else the main one), a choice of
  database where it links several, and a way to the Postgres' own page, where its tables are. A
  database that may be asleep is asked for its names only once somebody says so.
- **Saved queries, links and history on a linked Postgres** (Heroku's Dataclips, review 29). That
  query box is the template's: Save, "Saved", "You ran before", links, versions and CSV or JSON
  downloads, the same components. Every route above takes a `source`: `template` (the default, so nothing
  before changes) or `pg:<ref>`, a roll Postgres the service links. `POST …/template/query
  {query | saved, source: "pg:<ref>"}` runs the SQL through roll Postgres' own `POST
  /v1/endpoints/{id}/query` with `read_only` (a role made for it that reads the app's tables, as
  `roll_reader`: row-level security filters it, and Postgres refuses a write, whatever the SQL does; one statement a call, a 400 saying so
  otherwise), in process and as the caller
  (`Resources::pg_read`: rolld calls the route through its gate as them, so roll-access decides it
  as their own request, `read` on the endpoint). It's never roll's superuser and never a second SQL
  path, and nothing in roll apps parses the SQL: a save checks only its length and that the
  service links that database. A saved query keeps its source (its versions, kept results and
  everyone's history carry it too, a migration's default making every row before `template`), and
  each sealed text is bound to it past the template's associated data (`…@pg:<ref>`), so one moved
  to another source never opens; the reseal reads it. History is kept per `(service, env,
  source)`. A link to a Postgres' saved query runs it as its maker, and reads only while its maker
  may still make it (`LinkMakers`) and may still read that database there
  (`Resources::pg_may_read`, roll-access asked again on every read, a kept result's too): the same
  404 otherwise. Everything else is the template's rule unchanged: the step-up on making a link and
  on changing a linked query's text, 60 reads a minute and the 2 s floor, kept results with
  `max_age` (a Postgres' kept when it's within the same 2 MiB) and stale-while-revalidate, versions
  and restore, CSV escaping and the cut line, the 500-row table, fixed errors on the link's path,
  and `redacts_body` on the text. roll Postgres' route answers a read whole, so a Postgres
  download is answered whole too, up to 50,000 rows and 50 MiB of cells as JSON writes them (a
  quote two bytes, a control character six, and every cell 8 bytes more, a null or an empty one
  too, counted by roll Postgres' `bound` as it reads them, so an answer of many empty cells is
  bounded as well (review 31, finding 7): roll apps cuts the rows past it; its cut in
  `X-Roll-Cut` and the CSV's last line), never streamed past its first MiB. Each one holds its
  rows whole, read straight from roll Postgres' answer into rows (no parsed copy beside them), so a
  node runs two at once, downloads and links' reads together (`data_source::PG_DOWNLOADS`): a
  third answers 429 with `Retry-After`, and a link with a kept result answers that, stale (review
  30, finding 4). Unlinking the database deletes its saved queries, their links, versions and kept
  results, and everyone's history on it, in the unlink's own write: linking it again starts empty.
  A link's read counts against its 60 a minute before anything else is read for it (its maker, the
  database's branch). The box lists its tables and completes as a template's does:
  `…/template/tables?source=pg:<ref>` reads `pg_class` (every schema but Postgres' own;
  `reltuples` as the estimate) and `…/columns?source=pg:<ref>&schema=` `pg_attribute`, each one
  fixed statement of roll's own through that same read-only route as the viewer, the names as hex
  (`data_source.rs`); a table outside `public` completes as `schema.table`. `roll apps data
  tables|query|saved|history --pg <ref>` and the MCP tools' `source` take it. `api.rs`'s
  `a_linked_postgres_query_is_saved_run_and_shared_at_its_makers_rights` runs one as a person (kept
  in their history on that source only), saves it, and reads its link as its maker until the maker
  can't read the database, through a fake of roll Postgres' route;
  `a_linked_postgres_lists_its_tables_and_columns_as_the_caller` reads its tables and a table's
  columns there as a person.
- **"You ran before": each person's own queries.** roll keeps the last 50 reads each person ran in an
  environment of a template service, or on each linked Postgres there (`?source=pg:<ref>`; Supabase
  keeps each person's recent runs): a `POST
  …/template/query` without `format`, by a person (signed in, or with their own token, so `roll
  apps data query` after `roll login` counts), failed or not. Each keeps its text sealed for its
  row and its person (`query-history:<service>/<env>/<person>/<id>`, resealed with the rest), when
  it ran, the rows it answered or that it failed, and how long it took; the 51st drops the oldest
  in the same write. `GET …/template/history` reads the caller's own and `DELETE` clears them
  (audited as `template.history_cleared` with how many): the person comes from rolld's gate, never
  from the request, so no one reads another's, an admin either (catalogue `reveal`, as queries
  are). A token of no one's (the operator's, a project's) keeps none, and gets 403 `not_a_person`
  there (`roll_auth::person_only`; rolld's gate answers a grant with no person first, as it does
  roll code's comments and stars: the catalogue's rows are `refuses_without_person`); a
  download and a link's read keep none either. Deleting the environment or the service deletes
  everyone's in the same write. In the dashboard, "You ran before" sits under "Saved": a click loads an
  entry's text into the box without running it, and "Clear" deletes yours. `roll apps data history [--clear]` prints yours. No MCP tool (`no-tool.txt`: a
  person's own, read only by them).

`template_stream.rs`'s unit test (rows as they complete, MongoDB's columns growing in a streamed
CSV and JSON); `docker.rs`'s MySQL test downloads 50,000 rows streamed and cut; the
dashboard's `stored.test.ts` runs a saved query by its id only while the box holds its text. The saved-query
test above keeps a run in its person's history, sealed at rest, not another's, none for a token
of no one's, and cleared by `DELETE`.

## Templates in previews

A preview of a service that links a MySQL, MongoDB or RabbitMQ template gets a database of its own
(Railway's PR environments duplicate database templates; Render's preview environments make the
blueprint's private services). So a preview of Ghost, Payload or a Celery worker starts with a
database, never production's:

- **Made with the preview.** When roll previews makes a `pv-<id>` environment of a service
  (`PUT …/environments/pv-<id> {ephemeral: true}`), each template service it links gets an
  environment of the same name, ephemeral too, and a first deploy of the template's image. The
  linked service's `DATABASE_URL` (`MONGODB_URL`, `AMQP_URL`) names `db.pv-<id>.internal`, on the
  preview's own network (its closed one when the preview's egress is closed). A template the
  project's previews already cover (roll previews makes `pv-<id>` of every service in its
  catalog, templates too) gets the same treatment from that PUT. An environment of that name that
  isn't a preview is left as it is.
- **Its own passwords.** An empty volume, and the template's variables made for it: 32 random
  characters each, sealed in roll apps' rows. Never the base's: `variables_from` leaves sealed
  variables out, and roll secrets' preview environment holds none of them.
- **Asleep with the preview.** Its `min_instances` is 0, so it sleeps when nothing uses it and a
  private caller wakes it ("A private caller wakes a sleeping service"); putting a preview's
  service to sleep (`POST …/pv-<id>/sleep`, roll previews' sleep) puts the template previews it
  links to sleep too.
- **Deleted with it.** Once no `pv-<id>` environment of the project links it (the preview closed,
  or the linking service deleted, moved to another project or unlinked), the pass every 10 s on
  the template's owner deletes the one it made: instances, volume, variables. It knows that one
  by its making (its `created_at`, kept in the write that made it), so another environment of
  its name made since, or one a person kept (`ephemeral: false`), is left alone. One roll previews
  made itself is roll previews' to delete. It's never backed up ("Volume backups"), not even as it
  goes.
- **On a fleet,** its first deploy and its sleep are the template's owner's: asked elsewhere, they
  wait in the store for the owner's pass (10 s).
- **Seeded only when asked.** It starts empty. `roll apps backups -s db -e pv-<id> --from
  production --restore latest` (`POST …/pv-<id>/volume/backups/latest/restore {from:
  "production"}`) puts the base's newest backup on it: the data files and the dump taken before it
  (`roll-dump.sql`, `roll-dump.archive.gz`, `roll-definitions.json`), with a restore's checks: reveal
  on the base (the gate's), the volume untouched when the backup doesn't come back whole, and the
  server's users then set to the preview's own passwords (the converge record, "Volume backups").
  Only into a preview roll previews said is the repo's own code: `untrusted: false` on one of its
  services' `pv-<id>` environments (the environment PUT's own field, the operator's only, or
  `access.untrusted`), and `true` on none. It fails closed: a preview never told, a public one
  included, is refused (403), and `access: null` never clears what was said. A fork's code would
  read the data. It's one rule for every restore into a `pv-` environment (and a data copy into
  one a person kept, 403), whatever the source,
  its own backups included (one taken while it held another environment's data is that data). It
  goes by the `pv-` name, not by `ephemeral`: a preview's environment a person kept
  (`ephemeral: false`) is still refused, and a person's own ephemeral environment that isn't a
  preview's is seeded as any environment is. A template preview, and a preview's environment ever
  seeded, is never backed up, so a restore from one is a 409; when it goes, the backups under its
  name go with it.
- **Trust that drops takes the data.** A restore into a `pv-` environment is recorded before it
  writes, and reads the preview's trust again after recording, all under a lock per environment.
  When roll previews says `untrusted: true` of a preview, the PUT takes each recorded
  environment's lock (waiting out a restore in flight) and deletes it before it makes or changes
  its own environment, so the untrusted head never runs beside the data; the previews that link a
  template make theirs again, empty, and the PUT's own is made new if it was one. A restore that
  finds its environment gone or made again when its write ends removes the volume it wrote. The
  delete isn't done until the volume is gone: roll apps' own helpers still mounting it (the
  hourly usage `du`) are removed first, and while something else holds it (or Docker fails) the
  PUT answers 409, which the node's log says. No environment is ever made over an earlier one's
  volume: one left behind under its name is removed first, and the environment isn't made until
  it is (409; its log says when one was removed). One
  whose service another node owns is deleted there by its pass (10 s), and the PUT answers 409
  until it's gone: roll previews' next try (15 s on) passes. Closing a preview's egress later
  refuses new seeds but doesn't drop what was seeded: only `untrusted: true` does. A deleted
  service restored (`POST …/restore`) loses each seeded `pv-` environment whose preview is no
  longer the repo's own, before anything of it starts. A `pv-` environment seeded before this
  release isn't recorded, so a trust drop doesn't find it: delete such an environment by hand.
- **Only roll previews turns one ephemeral.** An existing environment of a template that isn't
  ephemeral holds its own data and backups, so only the operator (roll previews) makes it
  ephemeral (403 for anyone else), and a template's production never is (400).
- **Capped.** Each runs a database of its own (up to 1 CPU and 1 GiB while awake, and its volume
  on the node's disk), so a project has at most 5 open at once (`ROLL_APPS_TEMPLATE_PREVIEWS`). A
  preview past it is refused before anything is made: 409 `limit_reached`, saying how many are
  open and the cap. Close a preview first. The write that makes each one counts them, so two
  previews at once can't both pass. With 0, none runs and the previews still come up: a linking
  preview goes without the database (its log says so, and its variables are left out), and a
  template's own `pv-<id>` environment (roll previews makes one for each catalog service) is made
  plainly, with no passwords, and a deploy into it is answered `inactive` ("skipped"), with
  nothing started. Everything else that would start or fill it (a promote, a redeploy, a
  rollback, a restart, a wake, a restore) is a 409, through one check: a database never runs
  without its passwords. That check covers every environment of a template: one without its
  root password (`MYSQL_ROOT_PASSWORD`, `MONGO_INITDB_ROOT_PASSWORD`, `RABBITMQ_DEFAULT_PASS`) in
  roll apps' rows or in roll secrets is deployed `inactive` the same way (MongoDB's image would
  start with no authentication). A new lasting environment of a template (`staging`, made by a
  `PUT` or a deploy) gets its own passwords, sealed, as it's made, as production gets them with
  the service.
- **Bounded per node.** Railway and Render bill each preview database; here the operator pays,
  and each one's volume sits on a node's disk. So the open ones across every project are held to
  `ROLL_APPS_TEMPLATE_PREVIEWS_NODE` (default 50; 0 leaves every new one out), counted in the
  same write as the project's cap. What's counted is what holds a volume, a deleted template
  service's previews included; but those go with the delete (instances, then volume: their
  previews make them again, empty), so a restore brings none back and they free their places at
  once. One whose delete fails keeps its mark (the pass leaves a deleted service's alone) and is
  counted until the purge 48 hours later. Past the cap a preview isn't refused, since the count
  is every project's and one owner's previews mustn't stop another's: it comes up without the
  database, as with `ROLL_APPS_TEMPLATE_PREVIEWS=0` (the template's `pv-<id>` environment made
  left out, with no passwords and no volume, not counted; a deploy into it `inactive`, "skipped"
  with why; the linking preview's log saying its variables are left out, and its seed `skipped`
  saying so). It's tried again at the preview's next deploy: roll previews' `PUT` before each
  one takes it back in when both caps have room (counted in the write that takes its mark off),
  gives it its passwords and deploys it, so the deploy that follows carries them, and a seed
  skipped for it runs after that deploy. A data reset tries again too. Nothing else retries
  when room frees: a preview no one deploys again stays without its database until it closes.
  A left-out one is never kept as it is (`ephemeral: false` is a 409 saying why): it would be a
  lasting database without its passwords. The project's own cap still refuses (its own doing). It counts the deployment's, not one node's: the catalog doesn't say which node
  holds a volume (a template's owner can move to another node, and the fleet refuses volumes, so
  template previews run on Docker nodes), so the deployment's count is the one a write can check
  exactly, and on one node it is the node's. `GET /v1/apps/health` says `template_previews: {open,
  cap}`. To let every preview come up without its databases, set `ROLL_APPS_TEMPLATE_PREVIEWS=0`.

roll previews (`crates/rolld/src/previews/services.rs`): its `PUT` and deploy of each service's
`pv-<id>` environment make the template previews, and its `DELETE` of them closes them. It sends
`untrusted` on every deploy (its side lands after this), so a public preview of the repo's own
code can be seeded. Its own branch credentials (`data: "branch"`'s, roll Postgres and Redis) are another path,
untouched.

Tests: `api.rs::a_preview_gets_a_database_of_its_own_from_a_template_it_links` (fake runtime)
covers the preview's variables, its own sealed passwords, no backups (not even as it goes), a fork's
preview refused a seed (and after `access: null`), a preview never told refused, a public one said
to be the repo's own seeded from production's latest backup, sleeping with the preview, the cap,
the delete once the preview goes, and one a person kept staying. `api.rs::a_preview_database_past_the_nodes_cap_comes_up_without_it`: past the node's cap across projects a preview without its database (the template's `inactive`, the link's variables left out, its seed skipped and run again refused, saying why), a left-out one never kept, a new lasting environment with its passwords and one without its root password never deployed, a deleted template's previews gone with it and not restored, freeing their places, the left-out one taken back in at its preview's next deploy and its seed run, and health's count. `docker.rs::a_preview_reaches_its_own_mysql_on_docker`
(`pnpm test:apps --docker`): a preview's worker queries `db.pv-1.internal` with its own password.

## Log drains

A project can send its services' runtime output to up to five HTTPS endpoints
(`POST /v1/apps/projects/{project}/drains`, Settings → Log drains), as Render's log streams and
Fly's and Heroku's drains do: NDJSON batches of at most 500 lines or a second, each line its
time, service, environment, instance, deployment, stream and text, signed as webhooks are. Each
node sends what its own instances write (a bounded tap on its log hub), so nothing crosses
nodes and no line waits on another node. It's best effort, as drains are: a batch is tried three
times and then dropped, and a drain that can't keep up loses its oldest lines (counted in the
node's log) rather than slowing a writer or holding memory. Endpoints are tenant-chosen URLs:
the public-only client, no redirects, private addresses refused unless
`ROLL_APPS_ALLOW_PRIVATE`.

A drain chooses what it's sent (Vercel's drains): `sources` (`runtime`, the default; `http`,
the access log, a request a line; `build`, each deploy's build; `audit`, each audit entry as it's written, below), and for whom (`environments`,
`services`, `previews`, as notification targets do; a preview's output only to a drain that asks
for previews'). Each line says its `source`. A vendor's intake wants its key in a header
(Datadog's `DD-API-KEY`, Better Stack's and Axiom's `Authorization`): a drain's `headers` (at
most ten, names checked, never `content-type` or roll's own `X-Roll-*`) are sealed, sent with
every batch and never returned but by name. A drain changes in place (`PATCH`, `roll apps drains
--edit`, the dashboard's Edit: its sources and filters, and new headers only when typed, since
they replace them all), keeping its URL and secret; at once on the node that changed it (only that project's
drains are read again, every other project's queued lines untouched), within 30 s on the
others. A batch's `X-Roll-Delivery` is the same on its retries, so a receiver dedupes by it.
Request and build lines reach the log tap only while some drain asks for them (the proxy's hot
path pays nothing otherwise), the gate read from the drains' sources at every change and every
30 s. Listing drains opens nothing; a drain whose sealed settings won't open is skipped, said in
the node's log, rather than every drain failing. Test (`…/test`, `roll apps drains --test`, the dashboard's Test) sends one line now,
signed and with its headers, and says how it was answered. `roll apps drains --add URL --source
runtime,http --only-env production --header 'DD-API-KEY: …'`.
`a_log_drain_gets_the_runtime_output_signed`.

Traces and metrics go out too (Vercel's drains of traces, Heroku's telemetry drains): a drain
with the `traces` source gets each span the environment's instances send (`traces: true`), and
one with `metrics` each point they send or roll scrapes (`run.metrics`, `run.log_metrics`). An
`otlp` drain sends them as OTLP/HTTP JSON at its URL's siblings, `…/v1/traces` and
`…/v1/metrics` beside `…/v1/logs`, a resource per service and environment, so one collector or
vendor endpoint takes all three. They reach the tap only while some drain asks for them, as
requests and builds do. `api.rs::a_log_drain_speaks_syslog_or_otlp`.

The audit trail streams out too (Vercel's audit log streams), so a SIEM keeps who changed what
past the 90 days roll keeps it. A drain with the `audit` source gets each entry as it's written,
on the node that wrote it (the service's owner): a `system` line whose text is the entry as JSON
(`{"event": "audit.variables", "data": {"actor": …, "set": ["API_TOKEN"], …}}`, names and ids,
never a value), its environment `""` when the entry is the service's own (`audit.deleted`,
`audit.git_login.set`). It's a drain, so it's best effort. A notification target that asks for the
`audit` event gets the same entries through the event log, durably (retries, the delivery log),
as a webhook's JSON or a chat message or mail that names what changed and never its values
("alice@… did settings (allow_ips, routes). What changed is in the audit log.": an email target
can reach members the audit log answers 403). PagerDuty and Opsgenie
never get them: nobody gets paged for a change. `a_log_drain_gets_the_runtime_output_signed`.

A preview's services that roll's own runtime runs (roll previews' `roll.toml` services, not
roll apps instances) reach the same drains: previews follows each one on the preview's holder,
masks its lines and hands them to the drainer (`Apps::drain_preview_lines`, never waiting; past
256 batches waiting one is dropped, counted in the node's log). They go to drains with
`previews` and the `runtime` source, in the preview's `pv-` environment (an `environments`
filter applies), with `service_name` the service's and `service`, `instance` and `deployment`
null, so a drain narrowed to `services` never gets them. A preview's jobs' output (`release`,
`seed`, `teardown`) is the `build` source, the job's name its `service_name`.
docs/previews.md, "Log drains".
`a_previews_runtime_lines_reach_only_drains_that_take_previews`.

A drain's `format` (Heroku's and Render's syslog drains, every vendor's OpenTelemetry intake)
picks its wire, fixed when it's made: `ndjson` (the above), `otlp` (each batch an OTLP/HTTP JSON
`ExportLogsServiceRequest` to the URL, a collector's or a vendor's `/v1/logs`: a resource per
service and environment, `service.name`, `deployment.environment.name` and `roll.service.id`; a
record a line, its time in nanoseconds, its text as the body, `log.iostream`, `roll.source`,
`roll.instance` and `roll.deployment` as attributes; the drain's headers carry the vendor's key)
or `syslog` (`syslog+tls://host:port`, as Papertrail gives one: RFC 5424 messages, facility
user, `err` for stderr and `info` otherwise, the service as HOSTNAME, the environment as
APP-NAME, the instance as PROCID and the source as MSGID, each on one line and framed by its
length (RFC 5425) over TLS with the system's roots, a connection a batch; the host resolved and
refused when private, as the HTTP client's resolver does; no headers: a syslog server's token is
its host and port). Retries, buffering and filters are the same for every format. `roll apps
drains --add syslog+tls://logs.papertrailapp.com:12345 --format syslog`, the dashboard's Format.
`a_log_drain_speaks_syslog_or_otlp`.

An `s3` drain archives to a bucket (Netlify's S3 drains): a roll storage bucket the project holds,
AWS's, or any S3-compatible store, named path-style (`https://<endpoint>/<bucket>[/<prefix>]`).
Its headers are only its keys, `aws-access-key-id`, `aws-secret-access-key` and `aws-region`
(default `us-east-1`), sealed as every drain's are and never sent: each batch (up to 5,000 lines
or a minute) is one NDJSON object, `<prefix>/YYYY/MM/DD/HH/<time>-<delivery>.ndjson`, PUT signed
with SigV4 through the public-only client. A bucket keeps logs as long as its own lifecycle says,
past the environment's retention. `api.rs::a_drain_into_the_projects_bucket_has_a_key_of_its_own`. Into a roll
storage bucket on the project's own canvas, nothing is pasted in (`roll apps drains --bucket logs
--prefix web`): `{bucket, prefix?}` mints the
drain a key of its own through the bucket link's provider (the permissions catalogue asks the
caller for write on that bucket, as a link asks reveal), reaches roll storage's own endpoint
past the public-only client, and revokes the key when the drain goes (the drain and its key's record are written and deleted in
one transaction; the operator's projects, as a stream must be). A key just made is recorded in `retired_drain_keys` before it's
used, due in ten minutes, and the write that gives it to its drain takes it out of there: one that no drain got ends by itself.
`api.rs::a_drain_into_the_projects_bucket_has_a_key_of_its_own`.


**Into a roll search cluster** (Elastic's and OpenSearch's ingestion, `{ search, namespace?,
retention_days? }`, `roll apps drains --search <cluster> --retention-days 30`): the lines go to the
project's own search cluster as ECS documents (`@timestamp`, `message`, `service.name`,
`service.environment`, `log.level` from the stream, `event.dataset: roll.apps`, roll's instance
and deployment), so Kibana's Discover and Logs read them as any other logs. Each drain has its own
data stream, `logs-roll.apps-<namespace>`, made when the drain is: roll apps' index template for
`logs-roll.apps-*` (Elastic's `logs@mappings` and `ecs@mappings`, compressed, malformed fields
ignored, without `logs@settings`'s ILM policy, which would keep them forever), the stream, and its
retention (`retention_days`, 30 by default, as the stream's lifecycle), through search's console
as the operator. The drain's key is minted for it through the search link's provider with
`append` on that exact name only: it creates documents there and nothing else, so a leaked one
never reads, overwrites or deletes (and a typo can't make another stream). Batches are `_bulk`
`create` actions; documents the cluster refuses are counted in the log, never retried alone. The
key is revoked with the drain; the stream stays until its retention ends. An OpenSearch-flavor
cluster has no append-only key, so it's refused
(`api.rs::a_drain_into_the_projects_bucket_has_a_key_of_its_own`, and end to end against roll
search in `rolld/tests/secrets.rs::an_apps_drain_appends_to_its_own_search_data_stream`).

**A search drain's metrics** (`metrics`, on for a new search drain; `roll apps drains --search
<cluster> --metrics false` leaves them out, `--edit <id> --metrics true` or `false` changes it,
the dashboard's Edit has the switch): beside its logs' stream the drain gets
`metrics-roll.apps.otel-<namespace>`, a time series data stream with the same retention, and its
key appends to both.
- **What goes:** each minute an environment ran, as its meter writes it (Numbers'
  own, within about 10 s of the minute's end), as gauges:
  `roll_apps_requests_per_minute`, `roll_apps_errors_per_minute` (5xx answers),
  `roll_apps_latency_p50_ms`, `_p95_ms` and `_p99_ms` (only a minute with requests),
  `roll_apps_cpu_cores` (cores used on average) and `roll_apps_memory_bytes` (only where the
  runtime measures them: Fargate doesn't), `roll_apps_instances`,
  `roll_apps_cold_starts_per_minute`, `roll_apps_cold_start_ms` (only a minute with cold starts),
  `roll_apps_egress_bytes_per_minute` and `roll_apps_over_capacity_per_minute`. And each
  instance's minute: `roll_apps_instance_cpu_cores` and `roll_apps_instance_memory_bytes`
  (instances the runtime measures; one that stopped before its minute was written isn't in it).
  `@timestamp` is the minute's start. The names are the scraper endpoint's ("Metrics for a
  scraper") where they say the same thing, each with its unit in its name, not in OTLP's
  `unit`: the intake writes a document per unit, so one minute stays one document.
- **Whose:** a resource names the service and environment as an OTLP drain's does
  (`service.name`, `deployment.environment.name`, `roll.service.id`), and an instance's points
  its deployment and itself too (`roll.deployment`, `roll.instance`). An environment's own
  minute names no deployment: two can share a minute (a rollout).
- **The app's own:** with the `metrics` source, the data points the app sends over OTLP or roll
  scrapes (`run.metrics`, `run.log_metrics`) go to the same stream as metric documents: a gauge,
  a counter, or a histogram's sum and count (`aggregate_metric_double`). They're asked for apart
  because their volume is the app's (below). A point can't route itself to another stream: its
  `data_stream.*` and `elasticsearch.*` attributes are left out. A drain without a metrics stream
  writes them as it did before: lines in its logs' stream, the point as the message.
- **How:** OTLP/HTTP JSON to the cluster's own OTLP intake (`/_otlp/v1/metrics`, beside the
  `_bulk` the lines go to: the same client, the same key), the scope's `data_stream.dataset:
  roll.apps` and `data_stream.namespace` routing every point to the drain's stream. So the
  documents are what the intake writes for any OpenTelemetry sender (`metrics.<name>`,
  `resource.attributes.*`), and Kibana and ES|QL read them as any OTel metrics; roll apps knows
  nothing of their shape. The stream's template (`roll-apps-metrics`) is Elastic's
  `metrics-otel@template` without `metrics@tsdb-settings`, whose ILM policy would keep the points
  forever and outrank the stream's retention. Filters (`environments`, `services`, `previews`)
  apply as to lines; a batch is tried three times, then dropped; points the cluster refuses are
  counted in the node's log. A minute written twice (a handover between nodes within it) keeps
  its first document. Test sends a point too (`roll_apps_drain_test`), so its answer is both
  streams'.
- **On by default, for new drains only.** A drain made before this (or with `metrics: false`)
  has no metrics stream, and its key appends to its logs' stream only: nothing changes for it,
  and nobody is billed for storage they didn't ask for. Turning it on (`PATCH {metrics: true}`)
  makes the stream (30 days; the cluster's owner changes it with the stream's lifecycle) and
  swaps the drain's key for one that appends to both; the old one is revoked a minute after the
  new one is kept (other nodes send with it until they read the drain again). Off again stops
  the minutes; the stream stays until its retention ends.
- **What it costs.** roll apps charges nothing for a drain; the cluster meters it as any other
  write (roll search's usage: stored GiB-months, requests, loaded time). One document a minute
  for each environment that ran and one for each instance measured, none while a service
  sleeps: a service with two instances up all day writes 3 a minute, 4,320 a day, about 130,000
  kept at 30 days' retention. A request a batch, a few a minute from each node at most. What
  can cost more than the bytes: a cluster that sleeps after five minutes without requests
  (`idle_timeout_s`) stays loaded for as long as a service the drain covers runs, since a batch
  comes every minute. The app's own points are a document for each series at each scrape (every
  15 s) or export: 100 series are 400 documents a minute, 130 times a service's own.

`api.rs::a_drain_into_the_projects_bucket_has_a_key_of_its_own`, and against roll search's intake
in `rolld/tests/secrets.rs::an_apps_drain_appends_to_its_own_search_data_stream`.

## On the fleet's AWS

`deploy/cloud/aws/roll-cloud.yaml` has roll apps behind one parameter, `Apps` (`false` by default),
and `AppsTrial` (`true` by default: `ROLL_APPS_TRIAL`, only roll's admins have it, and to everybody
else it's a product that's off). With it on:

- **Instances** run in the isolated subnets with the isolated security group, on the preview port,
  with a public IP as their only way out, as previews do. A task has no role, so there are no AWS
  credentials in it. ECS starts it with `AppsExecutionRole`: pull `apps/*` and the guard's image,
  read `apps/env/*` and the `roll-apps/vars/*` and `roll-apps/registry/*` secrets, write its log.
- **Builds** run in the CodeBuild project `<stack>-apps` (Graviton, privileged for BuildKit, no VPC).
  Its role reads `apps/builds/*` and the `roll-apps/builds/*` secrets and writes its log, and can't
  touch an image. BuildKit uses a registry's login for every image a Dockerfile names there, so a
  build logs in as `AppsPushRole` with a session policy naming its own service's repository
  (`ROLL_APPS_CODEBUILD_PUSH_ROLE`): `FROM <another service's image>` is refused. Such a session
  lasts an hour, so keep `ROLL_APPS_BUILD_TIMEOUT` under 60 minutes.
- **An image service never names that registry** (`Runtime::holds_images`), nor does a sandbox or a
  sidecar: ECS would pull another tenant's image with the execution role
  (`fargate.rs::an_image_in_rolls_own_registry_is_refused`).
- **Nodes** may run only task definitions named `roll-apps-*`, with that execution role, and use only
  repositories under `apps/` and secrets under `roll-apps/`.
- `apps/env/` and `apps/builds/` expire after a day, old versions too. A service's repository drops
  what no tag names after a day (each build moves the cache's tag).
- **Disks**: none yet. `run.volume` is a 400 (`GET /v1/apps/regions` says `disks: false`), and the
  dashboard doesn't offer the templates that need one, nor those that need Postgres to people who
  don't have it.

**On since 2026-12-29, for everyone** (`Apps=true`, `AppsTrial=false`). Checked on it that day: an
uploaded Node app was live in 50 s; `FROM` another service's image is a 403 from ECR; from a running
app, no node's port and no AWS credentials can be reached; from a build step, neither can the
metadata and credentials addresses.

The account's Fargate vCPU quota is shared by every service, check and preview (30; 200 was asked
for on 2026-12-29).
`AppsServiceVcpus` (`ROLL_APPS_SERVICE_VCPUS`, 4) is the most one service may ask for: `cpu` times
`max_instances`.

## An account's allowance

`ROLL_APPS_ACCOUNT_USD` (the stack's `AppsAccountUsd`) is what one account's services may use in a
calendar month, at roll's prices, over all its projects: the limit for an account without a plan
(docs/billing.md, "roll apps"). One with a plan has none: what it uses is on its bill, and its
services stop the same way when its plan covers no more (its spend cap, or an unpaid invoice). The account is the person or the organisation a project belongs to
(`integrations::Payers`); without a plan, a person and the organisations they made share one allowance
(rolld's `apps::Payers` answers one `free:usr_…` for them), or another organisation would be another $10; roll's own accounts and the operator's projects have none. The node that
checks projects' limits adds the month up every 30 s, and past the allowance every service of the
account is paused as at a hard limit ("Spend limits" below): instances stop, visitors get the 402
page, and deploys, jobs, shells and new services are refused until the month ends. What a deleted
service or project used still counts. `GET …/limits` answers it as `account`, and Settings → Spending
and `roll apps limits` show it.
`api.rs::an_account_past_its_allowance_is_paused_in_every_project`,
`api.rs::an_account_with_a_plan_is_billed_and_stops_when_its_plan_says`.

## Spend limits

A project can have a monthly alert and a hard limit (`PUT /v1/apps/projects/{project}/limits`,
Settings → Spend limits, `roll apps limits --alert 20 --hard 50`), in US dollars at the prices
in "Observability and cost", over its services' metered use this calendar month (UTC), as Railway's usage limits
work. One node (`apps:spend`) checks every 30 s: past the alert it writes one
`spend.alert` event for the month; past the hard limit one `spend.limit` and marks the project
capped. Each mark is a compare-and-set in the event's own transaction, so a handover never sends
two. Every node reads the capped services every 30 s and caps their environments here: running
instances stop, no floor is kept, a wake answers 402 ("Paused"), and deploys, jobs and cron runs
are refused. Changing the limits clears the month's marks; the next pass decides them again, so
raising the limit lifts the cap within 30 s. Notification targets get both events by default.
Spend counts the services a project has now (a deleted service's month drops out).

**Spend spikes** (AWS Cost Anomaly Detection): a project with either limit set also gets one
`spend.spike` for an hour that cost at least $1 and three times what that hour of the week usually
does (the median over the last four weeks, with two weeks of history at least), so a runaway job
or a scaled-out loop is told within the hour, long before the month's alert. Its message names the
hour's cost and the usual one; the usage view says by which service. Notified by default.
`api.rs::a_project_over_its_spend_limit_is_paused_until_the_limit_is_raised`.

What costs what (Railway's usage by service, Vercel's by project): `GET
/v1/apps/projects/{project}/usage?month=YYYY-MM` (this month by default; Settings → Spend limits
lists it, `roll apps usage --by-service [--month]`) answers the month's use by service and
environment at the same prices, each service's previews (closed ones and other deleted environments too) as one row, what deleted services used as
one, the most costly first, and this month's total projected to its end at the pace so far.
`api.rs::requests_and_cpu_through_the_proxy_are_billed`.

## Measured

- **The proxy's own cost on warm traffic** (a
  release build, real Docker, the same busybox instance through roll's public route and at its
  own published port, 500 requests one at a time after 50 to warm up, three runs each, ai-server
  at load 22 to 30): it added 250, 265 and 261 µs at the median (mean 259). Two store queries a
  request (the host's environment, then whether its service is still public) were most of it:
  with a host's answer kept a second (forgotten at once on any change on that node: its
  settings, environments, domains; only a name of 253 bytes at most that names something is
  kept, since anyone can send any `Host`), it adds 133, 90 and 102 µs (mean 108), 58% less. Requests a
  second at 50 at once are the app's (busybox httpd, about 550 either way). On another node a
  change (made private, a domain gone) shows within that second; the node that made it sees it
  at once.
  What's left was timed by segment (temporary checkpoints, release, 500 warm requests): roll's
  own work is about 40 µs a request (the host 3, the dispatch 7, the gate, access, live state and
  lease 12, the upstream request built 10, the answer 5, the headers and pages 4), none worth a
  change; the rest of the difference is the hop to the instance (a fresh connection each time,
  since busybox httpd closes it; an app that keeps it alive gets the pooled one).
- A web instance's network lives in a sandbox made with it (`Docker` with `netns`, the default;
  `ROLL_APPS_NETNS=0` turns it off, and so does a sandboxed runtime, "Isolation"): busybox asleep, holding the network namespace, its aliases
  on the project network and its published port, with no capabilities, 16 MiB, half a vCPU, 8
  pids and a read-only root (at a twentieth of a vCPU, its own start was throttled to 800 ms
  instead of 170, on the path of every new instance). The app joins that namespace (`NetworkMode: container:<sandbox>`), so
  a wake starts only the app, with no network set up on its path (the same idea as Kubernetes'
  pause container). Snapshot restore (CRIU) would go further, but this host has no CRIU and
  Docker's checkpointing is experimental. Measured on real Docker
  (the same image, five alternating pairs):
  median 151 ms against 238 ms, and in a second run 171 against 375, faster in five of five each
  time; the standard cold start went from 258 to 175 ms median and Node's from 313 to 199 ms.
  After the private-caller watch moved off the socket tables (2026-11-13, evening), the same
  suite measured the standard cold start at 155 ms median, the pairs 146 against 257 ms, and
  Node's at 217 ms: the start path no longer reads them.
  The sandbox (and its waker) is removed with its instance, and a node taking a service over
  keeps a known instance's sandbox and waker.

On ai-server (36 cores, Docker 29, overlayfs, load around 25–30 from other work), 2026-11-12.
`crates/apps-control/tests/docker.rs` (`pnpm test:apps --docker`) prints the first three and fails
past about three times the cold starts and the resume (800, 1,100 and 45 ms;
`ROLL_APPS_COLD_START_SLACK=2` doubles those on a host too loaded to measure); the Node
row is `roll up` of a two-file Node app against a real rolld, timed with curl over Tailscale.

| path | what | median |
| --- | --- | --- |
| warm | a request to a running instance through the proxy | 1 ms |
| resume from suspended | unpause → first byte | 13 ms |
| cold start from stopped (busybox static site, 0.25 CPU) | start → first byte | 260 ms |
| cold start from stopped (Node 22, `node server.js` run directly) | the same, Node booting | 360 ms (static in the same run: 364 ms) |
| first deploy, static site | upload → build (base image pulled) → health check → live | 12.5 s |
| first deploy, Node | `roll up` → build (`node:22-slim` pulled) → health check → live | 11.1 s |

- A wake talks to dockerd's socket (`runtime/engine.rs`), not the `docker` CLI. Four alternating
  pairs of the Docker test at load 35–38, CLI against socket, medians per run: cold start
  296/293/299/325 ms against 270/263/270/285 ms (all four pairs won, about 9%); resume
  48/41/45/45 ms against 14/13/16/13 ms (3.3×). What's left of a cold start is dockerd starting
  the container and the app's own boot.
- **Startup CPU boost** (Cloud Run's): an instance starts with 4× its CPU (at least 1, at most
  4 cores) and is held to its own limit once it answers (`Runtime::settle`; the limit is the
  container's `sh.roll.apps.cpu` label, so a new process of rolld still applies it); a stop
  gives the next start the boost again, off the wake's path. Measured on the static site at
  0.25 CPU, 5 alternating pairs: medians 291/326/294/274/354 ms without it against
  243/260/267/268/249 ms with it (all five won, 294 → 260 ms overall, and a far tighter spread);
  the tiny Node server at 0.5 CPU: 329/324/328 against 315/320/319 ms (three of three, about
  3%). The Docker test checks that a running instance is back at its 0.25 CPU. What it uses is
  metered from the cgroup, so the boost is billed as used.
- A start script that is just `node …` runs without npm in front of it (apps-build,
  `Pm::start`). Before that and the socket, a Node cold start was 665 ms against 443 ms for the
  static site in the same conditions; now the two are the same within noise (360 and 364 ms,
  `generated_node_python_and_go_images_build_and_answer` and the static test, one run). That
  test also builds the generated Node, Python and Go Dockerfiles for real.
- A static site from its files (`a_static_site_builds_and_its_cold_starts_are_measured`, real Docker):
  the first request 2 ms (it reads the site's index), warm 0 ms, against a 258 ms median cold
  start for the same site in a container; no container exists for it at all.
- Idle cost: a service asleep (stopped) meters nothing: no CPU-seconds, no GB-seconds, $0.00.
  The only idle cost is the image on disk (roll's, not the user's). Suspended instances keep their
  memory on the host (roll's cost, not billed) for `sleep_after` (10 minutes by default).
- The service page follows `GET …/changes` (server-sent ticks from the owner: a deploy's steps
  and end, every audited change, and its instances' states, compared in memory each second) and
  reads the service again 300 ms after a burst of them; while that stream is up it polls every
  30 s as a safety net instead of every 5 s, and nothing at all while it's hidden.
- An environment's read (the dashboard's every few seconds) worked out `needs_deploy` each
  time: every variable decrypted and every link resolved, then the fingerprint. It's cached per
  environment, keyed by the active deployment and a generation every settings, variables, link
  or environment change bumps (after its write, so a read racing a change never caches the old
  answer), and good for a minute so a linked database's own change still shows. With 40
  variables and one link (debug build, the fake link resolver, which answers at once), 300 reads
  took 6.06 ms each cold and 2.10 ms cached, median of five alternating pairs, 61–71% faster in
  all five. Against a real pg-control, resolving a link is a network call, so the saving is
  larger.
- **A layer cache every node reads** (`docker.rs::a_fresh_builder_reads_the_projects_layers_from_roll_storage`,
  real Docker, debug build, roll storage in process, ai-server at load 32–38, three runs,
  2026-12-04). A python:3.13-slim app with one `pip install`, built first on a new builder (a
  new node):

  | Cache | Run 1 | Run 2 | Run 3 |
  | --- | --- | --- | --- |
  | none | 16.5 s | 12.2 s | 11.4 s |
  | writing it, empty | 15.0 s | 13.7 s | 13.2 s |
  | warm in roll storage | 5.8 s | 5.7 s | 5.6 s |
  | again on that builder | 1.9 s | 1.9 s | 1.9 s |

  The warm build was 2.0–2.8× faster. Its base image's layers came from roll storage too, not
  from Docker Hub. Writing the cache (48 MB) cost no more than the spread between runs. A run of
  the first version, which handed the session over differently, measured 20.9, 20.3, 9.4 and
  1.9 s at load 37–47.
- **A warm redeploy** (`docker.rs::a_warm_redeploy_is_measured_and_held_to_a_ceiling`, real
  Docker, debug build, roll storage in process as the layer cache, as rolld has it wherever roll
  storage runs beside it; ai-server, 2026-12-06). A Node 22 service with one dependency (`ms`,
  installed in a layer of its own by the generated Dockerfile) is deployed once. Then its
  `server.js` is changed by one line and uploaded again, timed from the deploy request to the new
  code answering on the service's URL (asked every 20 ms). There are five redeploys on the node's
  warm BuildKit, after one untimed, then three on a builder made again before each
  (`docker buildx rm`: another node's, or one made again) that reads the project's layers from
  roll storage. Only BuildKit is new there; the Docker daemon still holds the earlier images.
  The image goes into the daemon through a loopback registry ("Images into the daemon"). Each
  run's median, and the spread over every redeploy in three runs (2026-12-07, load 13–35 at the
  start and end of every run, this change's binary and main's interleaved):

  | Redeploy | Run 1 | Run 2 | Run 3 | Spread | Before (`--load`, same runs) |
  | --- | --- | --- | --- | --- | --- |
  | warm BuildKit on one node | 3.4 s | 3.5 s | 3.7 s | 3.2–4.2 s | 4.3, 4.3, 4.6 s (4.1–8.1 s) |
  | a new builder reading roll storage's layers | 12.8 s | 11.5 s | 11.4 s | 10.8–21.9 s | 11.9, 12.4, 11.8 s (11.7–13.3 s) |

  Over every redeploy of the three runs, warm went from 4.40 s to 3.46 s (−21%); a new builder
  from 11.9 s to 11.5 s, within its spread. Seven earlier rounds, run while other builds took the
  load to 40–66, agree on warm (median 4.74 → 4.41 s over all 35 redeploys each, 4.58 → 4.41 s
  over the five rounds that started under 40) and say nothing either way on a new builder.

  Where it goes, from what the deployment records (`steps`, `build_steps`, `ready_ms`; the test
  prints this for every redeploy, with the pull's line from the build log), as medians over the
  three runs:

  | Phase | Warm | New builder |
  | --- | --- | --- |
  | the Dockerfile's steps (`npm install` cached; `COPY . .` and `npm prune` run) | 0.7–0.8 s | 4.8–5.5 s (the install's layer fetched from roll storage) |
  | the image exported: to the builder's layout (was `--load`'s tarball) | under 0.1 s (was 1.2–1.6 s) | under 0.1 s (was 1.3–1.6 s) |
  | the layers written to roll storage | 0.2 s | 0.2 s |
  | the rest of the build step, the pull included | 1.6–1.7 s (was 1.2–1.3 s) | 4.9–5.0 s (was 4.2–4.4 s) |
  | of which the pull from loopback (only the changed layer's bytes) | 0.30–0.41 s | 0.30–0.41 s |
  | start and health check | 0.8–0.9 s | 0.8–0.9 s |
  | the switch, then the first answer | under 60 ms | under 30 ms |

  Before that, #2067 cut the rest three ways, each measured on its own (the median over every
  redeploy of three runs, warm and new builder): the base image's digest is the one BuildKit
  resolved, read from its provenance in the build's metadata file rather than asked of Docker Hub
  again (6.04 → 5.33 s warm); generated Dockerfiles name no frontend, so BuildKit's own reads
  them and no `docker/dockerfile:1` is resolved, or pulled on a new builder (5.33 → 5.21 s warm,
  13.9 → 12.2 s new); and a builder this process found running, whose container is still the
  same one, isn't asked of `buildx inspect` again nor bootstrapped (5.21 → 4.80 s warm; nothing on
  a new builder, as expected). What remains of the rest is the `buildx` CLI starting, the layer
  cache's session handed over, the base's metadata, the pull and the image inspected after. A
  first run of #2054's version, during which the load rose to 57, measured 7.8 s and 27.8 s. The
  test fails past 11 s (15 s before the loopback pull) and 36 s, about three times the medians, as
  the cold starts do (`ROLL_APPS_COLD_START_SLACK` applies).

## Builds in detail (apps-build)

**A monorepo's apps** (Railway's monorepo import, Vercel's root picker): `apps_build::candidates`
walks a tree's folders up to three levels down (dependencies, build output, tests and docs
skipped) and keeps those that plan to something that runs or serves (a start command, a
framework, its own Dockerfile), at most 20. New service asks for them once per repo or Git URL
(`POST /v1/apps/plan {roots: true}`) and offers each as a root directory, and a Git URL's plan
shows before its first build (`an_app_in_a_js_workspace_builds_from_the_repo_root`).

**Drop a folder to deploy it** (Netlify Drop): an upload service's Deployments takes a folder
dropped on it (or chosen), bundles it in the browser exactly as `roll up` does (`lib/bundle.ts`:
the `roll-bundle-1` tar, gzipped with `CompressionStream`, `.git`, `node_modules`, build output
and `.env` files left out, at most 256 MiB) and posts it to `…/deploys` as an upload: a static
site is live seconds later, anything else builds as `roll up`'s would. Checked against a live
rolld: a dropped two-file site served at once, its `.env` not uploaded. New service's "A folder
from this computer" and an empty project's canvas take a folder too: the upload service is made from the folder's
name, then deployed, and its page opens on the first build (checked live: a folder dropped on an
empty project was a service serving it 3.6 s later).

`roll completions bash|zsh|fish|powershell|elvish` (or `roll completion`) prints the shell's completions for the whole
CLI (every command and flag, `clap_complete` from the same definitions), as `fly completion` and
`railway completion` do.

`roll apps plan [DIR]` reads a tree on this machine with the same detection (`apps_build::plan`
over a `DirTree`, as a new web service's build would read it, a Procfile's `web:` included), and
`roll up` does so before it makes a service: a tree nothing builds is said before any project or
service exists (with a roll.toml, whose `[app]` can name the builder, it's only said; its `[app]`
is applied to the plan, and one the build would refuse stops `roll up` there). A repo
service's plan (`--repo`, or a linked repo service) is roll's, from its tree in roll code.

Deno (a `deno.json`, before Node: its config decides) runs its `start` task, or `main.ts`,
`server.ts`… with network, environment and file access, on the Deno image, its dependencies in
the image. .NET (one `.csproj` or `.fsproj` at the root; two are the person's to choose) is
`dotnet restore` and `dotnet publish` on the SDK image of its `TargetFramework`, run on the
ASP.NET image as its `app` user with `--urls http://0.0.0.0:$PORT`. Both are plan-tested
(`every_other_language_builds_and_runs`)
and built and run for real in Docker. Elixir (a `mix.exs`) is a `mix release` on the Elixir image
(`MIX_ENV=prod`; the dependencies' layer before the code; a Phoenix app's `assets.deploy` alias
run first when it has `assets/`), run on the same image (its ERTS needs the same system
libraries) as `nobody` with `PHX_SERVER=true`, `RELEASE_TMP=/tmp` and the CA certificates its TLS
calls need; a Phoenix app's notes say `SECRET_KEY_BASE` must be set. The first Docker run found
the slim image has no CA certificates, so `mix local.hex` couldn't fetch Hex: the build stage
installs them (and git, for a git dependency). `deno_dotnet_and_elixir_trees_build_and_answer`
builds a `Deno.serve` app, a minimal ASP.NET one and a dependency-free Elixir release, none with
a Dockerfile, each answering through roll (55 s for the three from a warm cache, 2026-11-15).

Scala (a `build.sbt`) builds on the sbt image with the build definition (`build.sbt`, `project/`)
copied and `sbt update`d first, Coursier's, Ivy's and sbt's caches mounted: with
sbt-native-packager in `project/plugins.sbt` (or Play) it's `sbt stage`, run as
`target/universal/stage/bin/<name>` (sbt's `normalizedName` of `name :=`, `"""…"""` too: lowercase,
`_` kept, other runs as `-`; Play gets
`-Dhttp.port=$PORT`, and a note on `PLAY_HTTP_SECRET_KEY`); with sbt-assembly it's `sbt assembly`,
the jar run with `java -jar`; neither is the person's to say (a 400 unless start is set; with one,
`sbt compile` and the tree run on the sbt image). Clojure:
a `project.clj` is `lein uberjar` on the Leiningen image, a `deps.edn` with a `build.clj` and a
`:build` alias is tools.build's `clojure -T:build uber` on the tools.deps image (a deps.edn
without them needs build and start set); the standalone jar, wherever the build put it, runs on
the JRE. Both run on `eclipse-temurin:21-jre` as an `app` user with `-XX:MaxRAMPercentage=75`.
Gleam (a `gleam.toml`, the Erlang target) is `gleam export erlang-shipment` on the Gleam image,
run as `entrypoint.sh run` on the same image; a JavaScript target is a 400 saying so. Swift (a
`Package.swift` with an `.executableTarget`; Nixpacks', Vapor's own Dockerfile) is
`swift build -c release --static-swift-stdlib` on `swift:<tools version>-bookworm` (6.0–6.4,
else 6.2), the executable and its `.resources` bundles (and Vapor's `Public` and `Resources`)
run on Debian slim; Vapor's (`vapor/vapor` in the manifest) starts as `App serve --env
production --hostname 0.0.0.0 --port $PORT`, another reads `PORT` itself, and a package with no
executable is a 400. Dart (a `pubspec.yaml` with `bin/server.dart` or `bin/<name>.dart`) is
`dart compile exe` on `dart:3.13`, the native executable on Debian slim (Dart's own `/runtime`
image has no shell for a start command); a Flutter app is a 400. Both were built with roll's
Dockerfile and answered on `$PORT` (a socket server in Swift, `dart:io` in Dart, 2026-11-25).
A root
`start.sh` and nothing else roll builds (after every language and a static site, so one beside a
package.json is Node's and one beside an index.html, a dev script, leaves the site served as files)
is run with bash on
`debian:bookworm-slim`, what it needs from the service's `packages` (apt). Plan-tested
(`every_other_language_builds_and_runs`); `deno_dotnet_and_elixir_trees_build_and_answer`
builds a Leiningen app on the JDK's HTTP server, a Gleam app with an Erlang FFI server and a
start.sh with python3 from `packages`, each answering through roll. The first Docker run found
Leiningen writes the uberjar to `target/`, not `target/uberjar/`: the jar is found wherever it
is. sbt was built and run for real once (sbt-assembly and sbt-native-packager apps answering,
2026-11-18) but isn't in the suite: its first build fetches a Scala compiler, minutes on a cold
cache.

A tree none of them builds says what it did find (`pubspec.yaml`: Dart, a `.sln`, `Package.swift`…),
so the next step (a Dockerfile, the root directory) is plain.

- Node yields to another language: a tree with a Gemfile, composer.json, requirements.txt,
  pyproject.toml, manage.py, go.mod, Cargo.toml, pom.xml or build.gradle isn't a Node app even
  with a package.json; a package.json with a `build` script there adds a Node `assets` stage.
- Manifests are copied before the source, so dependency installs are a cached layer, except when
  the install may read other files (workspaces, install scripts, `patches/`, `-r`/`-e` lines,
  gemspecs, Composer path repositories) or `install` is overridden.
- Framework entries run directly (Nuxt `node .output/server/index.mjs`, Nest `node dist/main`,
  SvelteKit adapter-node `node build`, Astro's node adapter); Next and Remix use the start script.
  Static builds (Vite, CRA, Gatsby, Astro without an adapter, adapter-static, Docusaurus in
  `build`, Eleventy in `_site`, VitePress in `<docs>/.vitepress/dist` from its build script, an
  Angular app without `@angular/ssr` in angular.json's `outputPath` + `/browser`) are provider
  `static` on busybox httpd; one with a client-side router is a single-page app ("Single-page
  apps"). `build.output` (Netlify's publish directory, Vercel's output directory; Settings'
  "Output folder", `[app] output`, `roll apps set --output`) says where the files are,
  whatever was detected: a Node app with one is built and that directory served. Without it,
  netlify.toml's `[build] publish` or vercel.json's `outputDirectory` does, for a static build or
  an app with no server framework (a Next.js app's netlify.toml publishes `.next`, which isn't a
  site). MkDocs (a `mkdocs.yml`: its requirements installed, or `mkdocs` alone; `mkdocs build`)
  publishes `site`, and Jekyll (`jekyll` in the Gemfile; `JEKYLL_ENV=production bundle exec
  jekyll build`) `_site`, each on the same static server.
  Hugo (its own config, or a config.toml with `baseURL`; `hugo --minify`) and Zola (a config.toml
  with `base_url` beside `templates` or `content`; `zola build`) publish `public`: each binary
  (Hugo extended 0.169.0, Zola 0.23.6) is downloaded for the build's architecture and checked
  against the SHA-256 pinned in `apps_build::generators` before it runs. A Hugo theme that needs
  npm (PostCSS, Tailwind) builds from its own Dockerfile (the plan says so).
  `tests::site_generators_publish_their_own_directory`.
- Go runs on distroless static (no shell); Rust builds on `rust:<v>-slim-bookworm` so the binary
  runs on `debian:bookworm-slim`; Java runs the built jar on a JRE image; Python installs into
  `/opt/venv`; PHP serves `php -S` with `PHP_CLI_SERVER_WORKERS=4`.
- Every generated start command takes `$PORT` (default 8080); only a tree's own Dockerfile sets
  another port, through its last `EXPOSE`. An image service with no port set is served on the
  port its image exposes (Fly's `fly launch`): the only one, else 80, 8080, 3000 or 8000, else
  the lowest, said in the deploy's log (`exposed_port`; on Docker, read from the pulled image).
  That's a web service's first deploy only: later ones keep the port the live deployment has, so
  a service that worked on 8080 isn't moved by a new image.
- A **Procfile** (Heroku's; Nixpacks and Railpack read it too) moves a Heroku app over unchanged:
  `web:` is a web service's start command and `worker:` a worker's when the service names
  none, and `release:` is a web service's pre-deploy command (Heroku's release phase, once per
  app: never a worker's or a cron's) when the service sets none; the plan's notes say which, and
  name the processes this service leaves out ("A Procfile's other processes"). A
  tree's own Dockerfile keeps its `CMD` and reads no Procfile, a static site stays one, and a
  package of a JS workspace built from the repo's root doesn't take the root's Procfile.
- **Migrations and a health route, suggested** (`fly launch`'s release command, Render's
  Pre-Deploy Command): the plan's `suggest` names Rails' `bin/rails db:prepare` (with
  `db/migrate`), Django's `python manage.py migrate --noinput`, Laravel's `php artisan migrate
  --force` (with `database/migrations`) and Prisma's `npx prisma migrate deploy` (with
  `prisma/migrations`), and `/up` where Rails' or Laravel's routes declare it. New service offers
  the migrations ticked ("Run its migrations before each deploy") and the route as the health
  check's default. It's never applied to a service on its own, unlike a Procfile's `release:`,
  so an existing service's deploys don't change (`a_procfile_names_the_start_command_and_the_release_phase`).
- Builds on one node's Docker shared one BuildKit (now each project has its own: Builds, "A
  build's network"; a project's services still share theirs), and two things in it were shared
  by every service: cache mounts (`RUN --mount=type=cache`: npm's, pip's, Go's and Cargo's caches,
  `.next/cache`), keyed by their id (the target path by default), and the layer cache, whose key
  for a `RUN` step holds its command, parents and environment but not what its cache mounts
  held. So one service's build could leave files another's read, or fill its own mount with bad
  files and hand a step's output to another service whose step matched (a public repo's
  generated Dockerfile is predictable). Now the build reads a copy of its Dockerfile (generated
  or the tree's own, outside the tree so `COPY . .` never takes it, next to the Dockerfile's
  own `.dockerignore`) in which every cache mount of a `RUN` ends `,id=<namespace>-<hash>`
  (the last id wins) and every stage declares `ARG ROLL_LAYERS`, which the builder sets to a
  value made from the same secret, so every `RUN` step's key is the service's own
  (`apps_build::isolate_caches`: quotes, escapes, `# escape=`, continuations and heredocs as
  BuildKit's parser reads them; checked against BuildKit). The namespace is made at the
  service's first build, never shown (the build log has `…` where BuildKit would print it), and
  the value only reaches the docker CLI's environment. A custom frontend (`# syntax=` other than
  docker's) makes its own mounts and can name any id but a namespaced one. CodeBuild builds
  each run in a fresh VM and share nothing but the service's registry cache, so they're left as
  they are. What a node cached before this change is shared still: an operator upgrading a
  node that built untrusted code prunes BuildKit's cache once (`docker builder prune`).
- **Deploy without the cache** (Render's "Clear build cache & deploy"): `POST …/deploys
  {no_cache: true}`, `roll deploy --no-cache`, `roll up --no-cache` (`X-Roll-No-Cache: 1`),
  or "Build without the cache" beside Deploy. The build runs with `--no-cache --pull` (CodeBuild: without
  `--cache-from`, and writes the registry cache afresh) and the service gets a new cache-mount
  namespace, so the dependency caches start empty for it and every build after it. A deploy of an
  image has no build: 400.

## Not done yet

- Plain SSH runs on Docker only: the Fargate runtime has no streamed exec (`Runtime::exec`; ECS
  Exec is the way), so a session there says the command didn't start. roll cloud's edge doesn't
  carry the SSH port yet either: on the fleet each node's `ROLL_APPS_SSH_LISTEN` needs a load
  balancer of its own (`ROLL_APPS_SSH_PUBLIC` names it).
- The Fargate runtime and the CodeBuild builder are built and tested against fake AWS APIs
  (`crates/apps-control/tests/fargate.rs`: a web service built, health-checked as a task, woken
  and put to sleep; a failed build; a failed health check leaving the old task serving; a
  rollback running the old image; a deleted service leaving no image, repository, task
  definition or secret; a cron run's exit code; no variable in any `RunTask` or `StartBuild`
  request), not against AWS. What they need there is in the stack ([On the fleet's AWS](#on-the-fleets-aws)). A private image pulls with the service's
  login as a Secrets Manager secret `roll-apps/registry/<service>` named in the task definition
  (repository credentials; tested against the fake AWS): the fleet role needs
  `CreateSecret`/`PutSecretValue`/`DeleteSecret` there and the execution role `GetSecretValue`;
  the secret is deleted (without recovery) when the login is removed, its registry changed, or
  the service deleted (`Runtime::registry_login_changed`); instances made after that, and stopped
  ones starting again, go without it. A new login reaches the next start, not only the next
  deploy. A value over several lines (a PEM key) can't go in an
  environment file (one line each), so a deployment's such values are one Secrets Manager secret
  (`roll-apps/vars/<stack>/<service>-<deployment>`, JSON, under the fleet's ECS cluster name so
  another fleet in the account never sweeps it) the task definition names per variable
  (`valueFrom <arn>:<NAME>::`). It's made once and kept while the deployment may run (live,
  pending, ready, or ended in the last day), so its ARN and the task definition stay the same
  across cron runs and scale-outs; the ten-minute sweep deletes the rest after an hour, and the
  service's deletion all of them. A secret is written only when its value changed (every write
  is a new version), and asked for at every start of a task definition naming one (never
  remembered: another node may have deleted it, and it's made again under a new ARN). The fleet role needs `CreateSecret`/`PutSecretValue`/`GetSecretValue`/
  `DeleteSecret`/`ListSecrets` under `roll-apps/vars/` and `roll-apps/registry/`, the
  execution role `GetSecretValue`; `fargate.rs::a_multi_line_value_reaches_the_task_through_its_
  deployments_secret`). Still missing on the fleet: private networking (Cloud Map), volumes
  (EFS; a service with a volume is refused) and shells (ECS Exec).
- The edge routes `*.up.<site domain>` and unknown hosts (custom domains) to roll apps.
- Custom domains' certificates over HTTP-01 are tested against Pebble, not Let's Encrypt. On the
  fleet they're Cloudflare's ("Networking"), once the stack's `AppsCustomDomains` is `true`; what
  that needs first is in `deploy/cloud/README.md`, "Customers' own domains". Domains' state comes
  from the minute loop (while `pending`) and Verify; Cloudflare's webhooks for custom hostnames
  aren't used, so one whose DNS left roll after it was issued still says `issued` until Verify.
- An instance's writable layer and volume have no disk quota (Docker's `--storage-opt size`
  needs overlay2 on XFS with project quotas, which a node may not have), and from a container
  `host.docker.internal` reaches every listener on the host that binds more than loopback
  (links don't use it: they go through their relays); both are the host's set-up (the fleet
  runs tasks, not containers on a node). roll-fetch
  writes a bundle's env file 0644 (what reads it in previews' containers decides whether it can
  be 0600). Builds' secrets a stopped node left in Secrets Manager are swept at start (two days
  old) and tasks' environment files every ten minutes (`Runtime::sweep`); the bucket's `builds/`
  zips, and every object's noncurrent versions, wait for the stack's lifecycle rule.
- Links: Postgres, Redis, buckets, streams, queues, NoSQL and search are wired. A queue's user
  comes from roll secrets' `queue` provider (docs/secrets.md, "Links"), and its AMQP port on one
  node goes through the same link relay as any loopback port.
- Private networking is a Docker network per project and environment; it isn't reachable from
  the host's own roll databases on hosts whose firewall drops container-to-host traffic.

## With the other platform branches

Reviewed on 2026-11-13 against main 13d4a1b7b (#18 accounts, #19 MCP), feature/roll-mcp-next
b691d1029 (#24), feature/roll-secrets 55a618718, feature/roll-previews 8c7f6ecdf and
feature/roll-search 7f92c2f28, the held apps work being wip/roll-apps-next (pairwise
`git merge-tree` too). Ours are done or in `## Next`; theirs have been told.

- **roll-mcp, the prefix check per method** (#24): a route only a prefix row decides is listed
  in `roll-access/src/prefix-reviewed.txt`. apps-next adds one since a7065490d: `GET
  /v1/apps/services/{id}/environments/{env}/deploys/{dep}/commits` (a read; the line goes in
  with whichever of #24 and #26 merges second).
- **roll-mcp** (#19 merged into main at 11:15; #24, feature/roll-mcp-next, follows): every route
  in `api::router` resolves to a catalogue row, and http-api.md's
  classes follow the catalogue (restore is `delete`, a domain's PATCH `deploy*`, a job's logs
  `reveal`, hooks `admin`, wake `write`, all of a shell session `admin`). Ours on merge:
  - Done in the stacking merge (1f0caf874, with accounts #18): `/v1/apps/hooks` in rolld's
    `UNSCOPED`; `rlk_` (not `rlh_`, main's automations' prefix) in `SECRET_PREFIXES` and the
    product mapping, and `Access::on_leaked("rlk_")` revoking through
    `Apps::revoke_leaked_hook`; the `"apps"` environment resolver (ephemeral is "preview");
    `api::actor` naming the token's grant, then a signed-in admin, then the operator. The GitHub
    partner pattern is `rlk_[a-z2-7]{40}`.
  - Still open: `put_link` (and create's `links`) checking `Grant::allows(<resource>, reveal)`
    itself (the catalogue's `.lends()` does it at the gate today).
  - `net.rs` and `model::private_ip` move onto mcp's `roll-net`.
  - `apps_set_environment` (mcp-user-tokens) to take `maintenance`, `allow_ips`, `rate_limit` and
    `firewall` (told); new run fields pass through `apps_update_service`'s `run`.
  - #24: `apps_deploy` takes `no_traffic`; `apps_set_environment` covers `PUT
    …/environments/{env}` but `access` and `feedback`; `run.scale` needs read on its stream at
    the gate (a row's lends name each resource's own action), and `apps_update_service` says
    so.
- **roll-previews** (`RollApps`): new Environment fields are ignored safely, `ready` falls into
  its success branch (it never sends `no_traffic`), and apps no longer runs canaries in
  ephemeral environments. Theirs: `unset` the variables it set before and no longer wants (an
  override removed today stays in the `pv-` environment); once secrets is wired, PATCH only the
  link redirects, not `t.vars` (a second copy of project secrets in apps); `catalog()`'s
  memory ignores `[app.previews.run]` and per-environment `run`; `--env K=V` on argv in
  `code-preview/src/docker.rs` (#20's change). Previews sends `feedback: true` (its own rule:
  the setting, a change, an access token) once apps' follow-up is in its tree: the held #21
  answers 400 to an unknown field. One copy of `feedback.js` and its tagger after the merge.
  Screenshots of a roll apps service (previews' `RollApps::screenshot`): `Apps::reachable(service,
  env)` wakes an instance and holds it while the returned `Reachable { container, port }` lives;
  previews' browser joins `--network container:<container>` (capabilities dropped, read-only)
  and loads `http://127.0.0.1:<port>/`, as on its own runtime. None on a runtime with no
  container to join (Fargate). Checked on Docker in `a_private_caller_wakes_a_sleeping_service`.
  Once #26 and #28 are both on main, rolld calls `apps.set_feedback_notes(…)` with an adapter
  over previews' `Engine::notes_for(env, path)` (`p.engine` in `rolld/src/previews/mod.rs`),
  mapping its `Note` onto apps' (`path, selector, note, by, at`, ms).
- **roll-secrets** (see "Secrets and environments"). The wiring is #31
  (`feature/roll-secrets-apps`, after #20 and #26): rolld's `secrets` becomes secrets' `ForApps`
  (resolve with `linked` from `Values.linked`, nothing where secrets has no environment, the
  project's trust of the service; `may_reveal` by `Secrets::caller_of(operator, user, grant)`
  and `allows(Reveal, Scope::at(project, env, "/"))`). Ours on wiring:
  - apps never ensures a secrets environment: an apps environment roll secrets doesn't have
    reads as no secrets (previews ensures its `pv-` ones with their base and trust; ensuring
    again with other values would be a 409 `mismatch`), and a person adds one in roll secrets
    when they want secrets there.
  - Done on apps' side: `SecretSource::digest(project, env)` (secrets' digest of an environment's
    values: versions and keyed fingerprints, no value; `None` by default). Kept with each
    deployment at its switch (`deploy_secrets`); `…/pending` answers `secrets: true` when it moved
    since, the dashboard says "the project's secrets changed" under Redeploy, and `needs_deploy`
    is worked out again the moment it moves instead of after its minute's cache. Secrets' `ForApps`
    answers it with `Secrets::digest(project, env, "/")`.
  - Redeploy when they change (`redeploy_on_secrets`, off by default; `roll apps env
    --redeploy-on-secrets true`, Settings): on the service's owner, each such environment holds
    a long poll of roll secrets' digest of its own (`SecretSource::wait_digest`, 25 s at a time,
    secrets' #79), so a change redeploys within a second or two. The task starts when the
    service is resumed there, when the setting is turned on or the environment resumed, and from
    the minute's pass, a safety net that also checks once; it ends itself when the service moves
    away, the setting goes off, the environment is paused or deleted, or the node stops. A source
    that answers at once (no long poll) is asked every 30 s, an error after 10 s, a deploy on its
    way after 2 s. The check is the digest
    against the live deployment's; when it moved and nothing is on its way, a redeploy of the same
    image with the new values (`settings`, actor `secrets watch`, keyed by the digest and the
    deployment it replaces, so the long poll and the minute's pass, or two nodes' watches across
    a takeover, make one redeploy, and secrets
    that come back to an earlier set get a new one, never the old superseded one). The environment remembers the
    digest it acted on (as a tag watch does), so a redeploy that failed isn't tried again until they change;
    a live deployment with no digest kept starts the count.
  - Done on apps' side: `SecretVar.sensitive` (secrets' #46: a key tagged `sensitive` reaches only
    runtimes, as Vercel's sensitive variables): apps treats it as a sealed variable, in builds and
    instances, never in an answer (`sealed` in the listing, out of `…/variables/values` for
    everyone, references to it sealed too). Secrets' `ForApps` sets it from the key's tags.
  - Done on apps' side: `GET …/variables/values` asks `SecretSource::may_reveal(who, project,
    env)` (false by default) when any value comes from roll secrets, and answers 403 naming them
    if not; so do reading a job's output (`…/jobs/{job}/logs`: a job can print them) and opening
    a shell (it reads them all: roll secrets' choice, so an apps admin without reveal on a
    protected environment doesn't get its values that way); secrets' `ForApps` answers it by its own rules (`Caller::allows(Reveal, …)`, protected
    environments, a token's scope).
  - `SecretSource` gains `digest`, on `Secrets::digest(project, env, path, caller)` (what `roll
    run --watch` polls: keys, versions, fingerprints and links; it decrypts nothing and isn't
    audited), for `needs_deploy`'s minute-long cache. Since secrets' #74 a live link's digest
    follows its value too (a rotated database password moves it), so with
    `redeploy_on_secrets` on a rotation redeploys.
  - A value whose source is a secret needs `Caller::allows(Reveal, Scope::at(project, env,
    path))` on top of apps' `reveal` (secrets confirmed: otherwise apps' reveal gets around
    protected environments). `Keyring::new(current, previous)`, the same key material.
  - `rolld/src/secrets/syncs.rs`'s `PublicOnly`: #19 is on main, so #20 takes `roll_net`
    (wip/secrets-on-mcp's resolution, which still needs main's #18).
  - Once people manage secrets on their own projects, a canvas stops proving ownership: a
    person-owned project counts only for services that person owns (apps' `SecretSource`, and
    already scaling on a stream).
- **roll-search** (#22 on main; #29 follows): its conflicts with apps are additions side by side
  (`Product`/`Kind` arrays grow). A link to a search cluster gets its own API key through
  apps' `Resources::link`/`unlink` (#26). Done on feature/search-app-links (after #29):
  `LinkKind::Search` (`ALL`, `as_str`, `parse`), handled in rolld's `RollResources` by roll
  secrets' search provider like buckets and streams (`secrets::link_provider("search")`, which
  calls search's keys route with `access: "data"`); roll-access's `link_target` maps `search` to
  search's `cluster` (a link needs `reveal` on it). The key is data-only (no security privileges),
  its variables `ELASTICSEARCH_URL` and `ELASTICSEARCH_API_KEY`; an OpenSearch cluster's is an
  internal user with a data-only role, `OPENSEARCH_URL`, `OPENSEARCH_USERNAME` and
  `OPENSEARCH_PASSWORD`; revoking removes it.
- **Conflicts with apps**: previews merges cleanly. With main (and #24), six files from apps
  merging feature/accounts rather than main's squash of #18 (`AGENTS.md`, `rolld/src/{auth,
  cluster,main}.rs`, `tests/auth.rs`, `docs/workspace.md`): take apps' side, keeping one early
  `workspace::open`, and one `/v1/apps/hooks` row in `tests/auth.rs`; merging main into
  feature/roll-apps clears them. With search: additions side by side (`[Product; 10]`,
  `[Kind; 8]`, the dashboard's kind maps). With secrets: eleven files, all trivial but
  roll-workspace's `delete` (keep main's `delete(scope, id)` with `on_delete`);
  `routeTree.gen.ts` is regenerated, not merged.
- **Every product sharing the system database** reserves its own share of
  `ROLL_SYSTEM_DB_CONNECTIONS`: apps has `DbBudget::apps`, previews its own share; mcp still
  borrows the workspace's. `DbBudget`'s test (`split(Some(12))`, at most 12) can't pass once
  apps, search, secrets and previews are combined (seven weighted pools, four fixed and two
  reserved make 13 at least): move it to 16 and count the fixed pools as reserved.
- `scripts/test-apps.sh` runs its own `cargo test -p` calls, not `scripts/lib/gate.sh`'s shared
  package set (adding apps there would slow roll code's and agents' gates).
- Merge order: mcp, secrets, search, apps (then the secrets wiring), previews.

## Next

**State, 2026-12-20: paused at the user's word.** Nothing is being worked on and nothing is in
flight. The last landings were an environment's own data by default, made and masked as roll
previews makes a preview's (#3046, with roll previews' #3054, #3067 and #3076); members reaching
an environment's own data only once every copy is known to be masked under today's rules, a
skipped resource leaving the environment deployable, and one copy per environment and resource
(#3082); and an environment's region and outbound IPs, the contract and a self-hosted node's
answer (#3081). The list below is where to pick up.

Ranked; the top item not marked *waiting* is what's being worked on. Reviews on
2026-11-13 and 2026-11-14 (a second product review of the experience, a product review of what one engineer can close here now, bugs and security in the newest work, the product against Railway, Render, Fly,
Vercel, Cloud Run and Heroku, and integration with the other branches' heads) set this order;
on 2026-11-15 a product review of what's left that one engineer can build here (against the
same six, each gap checked in the code) put items 1–9 first, and a bug review of the day's
commits was fixed (a run-setting typo in one environment's block failed every environment's
build; a drain naming a deleted service couldn't be edited; route groups filled from the oldest
lines; the pre-deploy container had no `ROLL_INSTANCE`; another environment's routes stayed on
the charts). A second product review the same day (with the review pack's screenshots of the real UI)
put items 1–11 first. A second review that day (after #78, against the same six and Netlify) put the six items above first and found five bugs, fixed: a tag push or any other event on a Git URL service's hook redeployed production; an environment whose first deploy failed was never followed; the watch ignored `[skip ci]`; an environment with no branch took any branch's push; `wait_for_ci` was accepted where nothing reads it. A review on 2026-11-16 (the product against the same six, each gap checked in the code) put items 1–6 first and found three bugs, fixed: links froze what they read (a rotated NoSQL login), `PUT …/environments/{env}` wrote a hold and a name before its last checks, and unlinking stopped at the first credential it couldn't revoke. Another that evening (after watch paths, the previews hand-off, the GitHub Action and more Terraform, against the same six and Netlify) found three gaps, all built since (private repositories on any Git host, one webhook for every environment, and linked services reached from `roll apps exec`, which it took for missing), and five bugs, fixed: a Git URL hook deployed whatever commit the body named; roll.toml's watch paths were ignored for Git URL services; the Action deployed a pull request's merge commit and read only its first 100 comments; a Bitbucket push was read for its last branch only; a Git host without fetch filters lost `[skip ci]`. A review after #99 merged (the same seven, and the other threads' open branches) put response caching and analytics in, and found: a fork's pull request would have been a trusted preview through a receiver that dropped `pull` (now `takes_pulls`), previews got production link credentials (now none in an ephemeral environment), a same-repository pull request from a followed branch made a second preview, and the digest note above was stale. A review of the stack after #115 (caching, analytics, traces, the GitHub App, against the same seven and the other threads' branches) found nine bugs, fixed: trace intake on rolld's API would have opened the API to every container through the link relay (it's on the apps listener now); the trace token showed in variable listings; the cache's key ignored the host, it survived an owner's release, had no node-wide bound, wasn't metered, refreshed private environments in vain and counted refreshes as page views; the App's events could stall behind a sleeping service and were queued after GitHub's answer; previews' GitHub Deployments weren't transient. It put the six items above after branch previews. Egress rules for previews were built next ("Egress"), leaving the fleet's half and closed services' private wakes as items; then sign-in-gated environments ("Signing in to an environment"), whose sessions end within minutes of the person losing the project; then the proxy's own span in traces, and the deploy action's OIDC sign-in (its server side is MCP's #114). Cached answers across nodes then went behind the fleet's first run: they only pay on a fleet serving traffic. Real-user Web Vitals came next ("Web Vitals"), then OTLP logs and metrics ("Traces"), and closed environments' private wakes ("Egress"). A review on 2026-11-17 (the product against the same seven, every gap grepped in the code) put items 2–11 in, and a bug and security review of that night's work found seven problems, fixed: a closed environment could join an open network another environment's name made; a plain HTTP request through the egress proxy could name another host or ride a reused connection; egress proxies were shared across environments by a 48-bit digest (refusals seen elsewhere); `/__roll/visit` could redirect off the site with a tab; a signed-in visitor's request carried the environment's shared token to the app; an unreadable egress read as open; and closed services' lists add up (now said). Those ten gaps were built that day and the next (#161–#186: holds, secret files, vercel.json and netlify.toml rules, memory scaling, grouped errors and `error.new`, CI on any Git host, imports, manual rollouts, tag purges, health check settings, files in builds, traces as one log entry). A review after them (the same seven, each gap grepped in the code, nothing that waits on AWS or another thread) put items 2–10 in. Those were built on 2026-11-17 (#191–#224), and a bug and security review of the day found nine problems, fixed in #223; another product review that evening put items 2–9 in and skipped builds (built at once), and undoable deletes and comparing environments were built next; a review of previews' #234 found that a closed environment's build had an open network (now a network of its own, out only to public hosts) and that closed instances reach the host's services (now an isolated gateway too, reached through their sandboxes' sockets). CPU and memory per instance came next, then `report: false` (previews' one voice on a pull request). A custom domain on another port needs each instance to publish more than one port (Docker's loopback publish, the closed sandbox's socket, the live state's address), so the build timeout went first. It was built right after. Backups' schedules, retention and restore elsewhere came next; roll previews' review then found that closed instances with long names were never reached (a unix socket path past 107 bytes; fixed on main in #271), and asked for a project's preview domain and the opener on a pull request (both built next, with a steadier alert test). Image optimization came after them, on roll storage's image engine. A product review that evening (against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run, each gap grepped in the code) put items 1–8 in; branch and pull-request previews were built. The console
("A console") was built next, then staged changes across a project ("What the next deploy changes"), then syslog and OTLP drains ("Log drains"), then secrets changes redeploying within seconds (secrets' #79 landed; "With the other platform branches"), then sidecars ("Sidecars"), then campaigns, devices and custom events ("Visitors"), then Scala, Clojure, Gleam and start.sh builds ("Builds in detail"), then static sites' forms ("Forms"). A product review that evening (against the same seven, each
gap grepped in the code) put items 1–9 in, and found five bugs in the forms work before it
landed, fixed: a word in another attribute's value marked a form; one sender could make every
visitor's form refuse; a POST that was no form's got a form's errors; paging skipped a
submission sharing the boundary millisecond; a deployment's own URL filled the live inbox. A review of
the day's sidecars, analytics and builds found six more, fixed: a digest-pinned sidecar image
skipped the registry check; runs and consoles ran their sidecars unmetered; sidecars' load read as
the app's for autoscaling; invented event properties grew a read without bound; sbt's script name
dropped `_`, missed `"""…"""` and had no tree of its own without a plugin; a dev start.sh turned a
static site into a container. Firewall rules on more than the path were built next, then PagerDuty and Opsgenie targets
("Notifications"), then external proxy rewrites and conditional rules ("Static sites"), then uptime
checks ("Uptime checks"), then heartbeats ("Heartbeats"), then image scans ("Vulnerability
scanning"), then objectives ("SLOs"), then Prometheus scraping ("The app's Prometheus endpoint"), then split tests ("Split tests"), then edge functions ("Edge functions"). A review that morning (the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run, each gap grepped in the code) put items 2–6 in; autoscaling on the app's own gauges was built first ("Workers that follow their work"), then a password ("A password for an environment"), then deploy freezes ("Deploy freezes"), then status pages ("Status pages"), then Teams and Google Chat targets ("Notifications"). A review after them (the same seven, and what they offer past the basics, each gap grepped in the code) put items 2–6 in; SBOMs came first ("Vulnerability scanning"), then rollouts that watch the objective ("Gradual rollouts"), then floors by the clock ("Floors by the clock"), then traffic mirroring ("Traffic mirroring"), then log-based metrics ("The app's Prometheus endpoint"). A review after the 17-PR turn landed (2026-11-19 10:00: the product against the same seven, and the other threads' branches: secrets' maker references for `roll://` and Git logins, MCP's tools for the new routes, previews' environments) put pause schedules first (built: "Paused by the clock") and items 2–4 in; status page incidents came next ("Status pages"), then rollouts that watch latency ("Gradual rollouts"), then audit log streaming ("Log drains"). A review after them (2026-11-19 afternoon: the product against the same seven, each gap grepped in the code, and a bug and security review of the day's stack, #408–#423) put items 1–8 in and found twelve bugs, fixed: an incident a check opened stayed open after a restart, a removed check or a paused environment; putting a never-live build live, a base image's rebuild and a secrets change went past a freeze (the last one never retried); incidents named what the page doesn't show (previews' heartbeats among them); every visit to a status page read every tenant's environments; mirrored copies were unbounded and judged by the target's rollout; a busy incident couldn't be resolved, and a page's incidents outlived it; a Teams card rendered links from tenant text; a p95 step was a bucket wide (41%); an upload couldn't override a freeze; one failed try read as down on the page. Skew protection for web services was built first ("Skew protection"), then a hard concurrency limit ("Saturation"), then the CLI for freezes, any environment setting and status pages ("Deploy freezes", "Status pages"), then the dashboard's Files panel (under Shell), cache purge and log metrics editor, then snippets ("Snippets"), then `roll://` variables ("Secrets and environments"), then the freeze override as admin (MCP's review), then queue links, then a deploy under traffic on real Docker and the deployments and variables component tests, then runtime config, edge functions' `context.config` included ("Runtime config"). A review after them (2026-11-20 00:40: the product against the same seven, each gap grepped in the code, and a bug and security review of chain6 and the runtime config) put items 1–7 in and found eight bugs, fixed: a deploy token could lift a freeze and then deploy (a `freeze` in the PUT is admin now); snippets never reached a compressed page, and a 304 kept a removed one; emptying runtime config dropped its token; long polls were unbounded and re-read the whole config; a deleted service's config still answered; a reference could read another service's `/services/<id>` folder; every listing read `roll://` values (and audited them as the service); the move swallowed an approval refusal and could leave the value in two places. Telemetry drains were built first ("Log drains"), then error groups' lifecycle ("Errors"), then a project's Metrics view, then scaling on latency ("Scaling on CPU and memory"), and the tests the review asked for (a rollback and a prune on real Docker, the Domains and Jobs tabs), then "Why did it fail?" from the repo owner's model ("A failed deploy says how to fix it"), then a stream pushed to a web service ("A stream pushed to a web service"), then rotating runtime config's address ("Runtime config"). A review after them (2026-11-20 morning: the product against the same seven, each gap grepped in the code, the other threads' open PRs, and a bug and security review of the stack #502–#509) found that `run.push` let an apps token consume any stream on its project and roll.toml subscribe to one (now the catalogue lends read, write with a dead letter, and push is the service's setting only), and that a finished build's, job's or run's log was read again every half second (now it ends with an `end` event), and put items 1–8 in; push throughput and status were built first ("A stream pushed to a web service"), then stop-first rollouts ("Gradual rollouts"), then deploying a branch or tag by name ("Deploy another revision once"), then job retries and parallelism ("One-off jobs"), then `roll apps set --latency-target` and `--push`, then ECR logins ("Private registries"), then the dashboard's rough edges (log views show their newest thousand rows and render only new ones, one `/changes` stream a service, hidden tabs follow nothing, Settings keeps edits when a panel beside it saves, an incomplete push rule can't be saved, the latency target on the latency chart, "Redeploy now" after rotating the config address, failed loads said, removing a notification target asks). Push across a takeover and Settings' save were tested next, then instances' OIDC tokens once roll secrets' #357 landed ("Instances' identity (OIDC)"). Then references into another environment and a Git login's `roll://` secret, bound to their makers (roll secrets' #407; "Secrets and environments", "Private Git repositories"), and `explain`'s own catalogue row (MCP's review). Then runtime config's address and the trace intake as `rlr_` secrets with the leak hook ("Instances' identity (OIDC)"). Then bound references' folders in the environment's digest (`digest_as`). A review after them (2026-11-20 evening: the product against the same seven, each gap grepped in the code, and a bug review of the day's newest work) put items 1–6 in (work after the answer was built first: "Work after the answer"; then cost by service: "Spend limits"; then error groups for Ruby, PHP, .NET, Rust and Elixir: "Errors") (per-instance CPU and memory, which it took for missing, is Metrics' `by_instance`) and found seven bugs, fixed: scale-in and sleep stopped an instance in 10 s whatever its `drain_s`; ECR tokens were refreshed only from one node's memory, so a restart or a takeover let the 12-hour token lapse; a job's retry could run a deployment that went live after it started; one environment's job could take every job container on a node (`parallelism` 1–100, now 1–10); a leaked address's redeploy was refused by a freeze and shipped staged settings (now a rollback to the live deployment); a push loop stuck on one record past its lease let another take the partition and deliver past it; a failed "Why did it fail?" could be asked again at once (each try charged). Pushes and scheduled calls signed with roll's OIDC token were built next ("A stream pushed to a web service"), then instances held awake while their CPU is busy ("Work after the answer"), then log retention, which found that nothing deleted stored logs at all ("Observability and cost"), then a remote build cache for Turborepo and Nx ("A remote build cache"). A review after them (2026-11-21 02:30: the product against the same seven, each gap grepped in the code, and a bug and security review of #562, #566 and the open log-retention and build-cache work) put items 1–9 in and found nine bugs, fixed: any service could ask its `ROLL_OIDC_URL` for a token whose audience is another environment's URL and sign pushes and scheduled calls to it (audiences on the apps domain are refused now, and apps are told to check `sub`); a leaked build cache token's artifacts stayed and kept being read, and a deploy without the cache still used it (a leak empties the cache, `no_cache` gets none); the cache's rows could name another upload's or a deleted object (each upload has its own key, swapped in one write); caches were never deleted and their cap was hourly; one cache served every source of an environment (now one a source); every closed environment would have read as needing a deploy after the upgrade (the fingerprint's `3:` form); job logs outlived their retention and their environment; the network sweep could take a network a build was setting up; closed previews' costs each had a row. Runtime-only variables were built first ("Variables in builds"), then deploy approvals ("Deploy approvals"), then bigger build machines ("Where builds run"), then `s3` log drains ("Log drains"), then status badges ("Status badges"), then stored logs metered ("Prices"), then drains into the project's own bucket ("Log drains"), then build caches metered ("A remote build cache"). A review after them (2026-11-21 07:30: the product against the same seven, each gap grepped in the code, and a bug and security review of #576–#590) put items 2–9 in and found eight bugs, fixed: anyone who could deploy to production could turn approvals off (now an admin's call, as a freeze is); a person could approve their own deploy made with their own token (an approval is compared with the person behind the deploy); a second or late approval put an old build live again (only the approval that makes the count acts, and one of a build older than what's live is a 409); a waiting build ran with production's values on its own URL before anyone approved it (nothing of it runs until then); a bucket drain's fields weren't in the TypeScript client or the CLI; stored-data metering counted an hour twice after a restart or a takeover (marked once an hour in the same write); the badge's link was the loopback address on one node; a bucket drain and its key's record were two writes. A Git URL service's submodules were built first ("Deploying from a Git URL"), then keys a closed environment uses without seeing them, once roll previews' #535 put `roll-intercept` on main ("Egress"), then a Git URL service's LFS objects ("Deploying from a Git URL"), then CPU and memory for jobs and scheduled commands ("One-off jobs"), then roll previews' `closed_by` (its rules' maker for a pv- environment's placeholders, "Egress"), then the secrets scan of a static site's files ("Secret values in logs"), then a closed environment's interception counts ("Egress"), then a roll code repo's submodules ("Builds"), then `closed_by` on an open daemon (roll previews' gate found it refused there) and as an admin field, then edge settings as code ("Edge settings as code"), then alerts on CPU and on the app's own gauges ("Metric and log alerts"), then workers that scale to zero ("Workers that follow their work"), then `roll apps import` for any platform's file and the CLI for SBOMs, objectives, forms and the preview domain, then gRPC health checks ("HTTP/2 and gRPC"). A review after them (2026-11-21 evening: the product against the same seven, each gap grepped in the code, and a bug and security review of #603, #610, #612 and the roll code submodules) put items 3–6 in and found six bugs, fixed: a token the operator made could name a closed environment's maker (no token can now); a service's allowed private submodule repos stayed when its source moved to another repo, whose writers could then pin them; submodules had no file budget between them; Git LFS asked the superproject for a submodule's objects; a static site whose export failed was served by a container without its secrets scan; the allowed list compared names by case. Production builds were given a slot of their own past previews' ("Builds"), then OpenTelemetry with no code for Node and Python ("Traces"), then an environment's own data ("An environment's own data"); a review of it found that the Postgres branch's URL held the project's superuser login, that branch names could be another tenant's (Redis') and that Redis was branched off its owner on a fleet, fixed by going through roll previews' branch adapters; then UDP services ("UDP services"), then an environment whose schedules don't run (roll previews' pv- environments). A review of #603 by roll secrets found that every listing and staleness check made placeholders (a closed environment needed a deploy forever), that opening one didn't end them, that a dynamic credential was dropped silently, and that renewal and restart broke running instances. The first three are fixed ("Egress"); renewal and restart came next: both CAs in the bundle until the new one is served, placeholders made again asleep, adopted instances moved after a restart ("Egress"). Then containers made by an API ("Sandboxes" under One-off jobs). A review of that renewal found that its CA state was kept per service while the proxy is the network's (one service's renewal could switch it under another's running instances), that a wake during a sleeping environment's renewal and a takeover's failed move were never healed, that every request to a closed environment's deployment URL made placeholders, that opening one service ended placeholders another still ran with, and that a stuck environment was rolled every ten minutes; all fixed ("Egress"). Then a private network into the customer's own over WireGuard ("A private network into your own"), then closed environments' (the peer out through a network of its own), then a Tailscale node as one (userspace, through its SOCKS5 server), then narrowed search links once roll search's #677 landed ("roll databases"), then a log drain into a search cluster's data stream ("Log drains"), then signed images for image services ("Signed images"), then views of a deployment with values of their own (roll previews' earlier pushes, "A deployment's own URL"). A product review that evening (the same seven, each gap grepped in the code) found that a signing rule left sidecars' and sandboxes' images unchecked (fixed at once: "Signed images"), put the Next.js cache, debugging a failed deployment, anomaly alerts, source maps and moving a service in, dropped the ignore command and the page-level tests, and marked GPUs as waiting on the fleet; debugging a deployment that won't come up was built first (a console on any kept deployment, a tunnel to any port: "A console", "Reaching a service from your machine"), then anomaly alerts on traffic, errors and latency ("Metric and log alerts"), then Next.js's cache across instances, through Next 16's adapters ("Next.js across instances and after sleep"), then browser checks in Chromium ("Uptime checks"), then rollouts that run them on the canary first ("Gradual rollouts"), then spend spikes ("Spend limits"), then source-mapped Node stacks ("Errors"), then a browser check's failure kept as its screenshot and trace ("Uptime checks"). A review that morning (the same seven, each gap grepped in the code, and a bug and security review of the day's work) put items 1–6 in and found five bugs, fixed: a Next.js cache read looked at only the oldest 10,000 tag marks after its write (now its own tags, by key); a view with values of its own wrote into production's shared fetch cache (views get no cache); a browser check's page skipped the environment's routes (a false failure on a routed `/api/*`); a canary's browser checks couldn't be canceled; a project's first month halved the usual cost a spend spike is judged by. Redirects on any service were built first ("Routes to other services"), then production's browser checks on each preview head, for roll previews' status ("Uptime checks"), then roll tasks as a link ("Links"), then signed SLSA provenance on roll's own builds ("Signed images"), then lab metrics and budgets on browser checks ("Uptime checks"), then moving a service to another project ("Moving a service"). A review at midday (the same seven, each gap grepped in the code, and a bug and security review of provenance, budgets, the tasks link, redirects, preview checks and the move) found that an id-scoped token could move a service into any project, that a move swapped its project secrets silently, held its deploys and tore down its network early, that provenance never listed its bases, that a streaming page hung browser checks, that a budget breach read as downtime, that preview runs piled up, and that redirects took `service:` targets; all fixed. Rate limits keyed by a header or cookie were built next ("Firewall rules"), then uptime checks from outside ("Uptime checks"), then middleware for any web service ("Edge functions"), then quotes before a service is made, for roll MCP ("Observability and cost"), then managed bot and AI-crawler rules with verified crawlers ("Firewall rules"), then Next.js's deployment id ("Skew protection"). A review that evening (a bug and security review of #831, #835 and the bot lists, and the same seven) found that a middleware's `next()` went through every gate again as the functions service (an allow list or a challenge on its paths turned every visitor away; limits counted everyone as one), that a Compute Engine VM passed as a verified Googlebot (`googleusercontent.com`), that any client could make each request wait on DNS lookups and that one never answered wasn't spoofed, that `/ADMIN/x`, `/%61dmin/x` and `/admin;x/x` skipped a middleware on `/admin/*`, that a server's own `middleware.js` was taken for Vercel's, that a new key on every request got around a keyed limit, that verified AI crawlers passed challenges, and that a quote left floors by the clock out; all fixed. It put a firewall rule that only logs (built next: `log` and `firewall_hits`, "Firewall rules"), managed attack rules (built after it: `attacks`), an automatic challenge on a traffic spike (then: attack mode), a sign-in gate for an organisation's people (then: `access.sso`, and `x-roll-visitor` with a token it can check to the app). A review that night (a bug and security review of #855, #860, #866, #869 and #875) found that a visit ticket's link could be handed to someone else and sign them in as its maker (now bound to the browser it began in), that another tenant's app under the apps domain could plant a gate cookie (now `__Host-` on HTTPS), that Google's `@domain` trusted consumer accounts made with work addresses (now `hd`), that a fleet node could judge a visitor by a stale copy of the access, that one token key served a whole project (now one an environment, `sub` stable), that `sso` or `signed_in` with a password left the password unusable, that every anonymous request wrote to the store, that long addresses couldn't sign in, that a visit's failures went to roll's own sign-in page, that attack mode's own trip could undo a PUT turning it off, that checks from outside got the challenge under attack mode, that scanner probes missed `//wp-admin`-style paths, and that the challenge's pass shared the password's cookie name; all fixed, and visitors got `/__roll/logout`. It put CORS preflights through a gate in (built next: `preflight`), an organisation's own identity provider for `access.sso`, and machine callers of a gated environment (built after it: `access.callers`, with `GET …/fetch` for roll MCP between). A product review that morning (the same seven, away from the gates: the first hour, day two, observability, the dashboard, the CLI, cost; each gap grepped in the code) put items 1–8 in; variables a repo's `.env.example` expects were built first ("Variables a repo expects"), then instance events with their reasons ("Instance events"), then a request's trace from its log line ("Traces"), then `deploy.started` (an event when a build begins, for webhooks and chat), the Events tab paging back (`…/activity?before=`) and `run.schedule_scale` in the TypeScript client. Then image sizes and cold starts in parts ("Image size and cold starts"). Then right-sizing advice ("Advice"), then build time by step ("Build time by step"), then alerts on one route ("Metric and log alerts"), then the review's rough edges: floors by the clock in Settings and `roll apps set --floor`, `roll apps set` flags for the queue, the capacity alert, route alerts, skew protection and the rollout's burn and p95 limits, with `--set FIELD=JSON` for any other run setting (sidecars), and one name for the feed (Events; Settings' panel of who changed what is its Audit log, `roll apps events`). DELETE of `registry`, `git-login` and `github` still answers the `Service`: each clears a field of the service, as its PUT sets it, so it answers as the PUT does. Then an organisation's own identity provider for `access.sso` (`provider: "sso"` through roll's SSO connections, `group:<name>@<domain>`; "Signing in to an environment"). Then an objective for one route (`slo.routes`, "SLOs"). A review that afternoon (a bug and security review of the day's work, and the product against the same seven) found that every route's objective, route alert and metric alert shared one on-call incident (one clearing closed another's), that the service's objective report had ignored its hourly rollups since 2026-11-19 (a window past a week counted one), that a route's minutes read back from the access log could be short under load, that an alert of a route or metric taken out while it fired never cleared, that a visitor's session outlived their SSO connection, that the public visit start shared sign-in throttles anyone could use up, that advice told workers to sleep and read the settings rather than the live run, and a group name's case and `@`; all fixed. It put who's signed in and a sign-in log (built next: "Signing in to an environment") and storage shared by many instances in (built after it as a shared volume, every instance mounting it, rather than a bucket over FUSE, which would have given customer containers a FUSE device: "Volumes" under the runtime). Then a Next.js build's prerendered pages in the shared cache ("Next.js across instances and after sleep"). A product review that evening put eight first-week gaps in; an output directory and the Node site generators (Docusaurus, Eleventy, VitePress, Angular) were built first ("Builds in detail"). Then workers for the instance's size (`WEB_CONCURRENCY`, "Builds"). Then pinned deployments ("What's kept to roll back to"). Then searching logs across their whole retention, a hit's context and an NDJSON download ("Observability and cost"). Then deployments filtered and across environments ("What's kept to roll back to"). Then a Logs search in the page's URL ("Observability and cost"). Then rollbacks kept by age (`keep_days`, "What's kept to roll back to"). Then MkDocs, Jekyll, Hugo and Zola sites ("Builds in detail"). Then OpenTelemetry's Java agent with no code ("Traces"). Then a folder upload's source kept, readable and metered, and a static build's output ("What's kept to roll back to"). A review that night (a bug and security review of #942–#975 and the source and Java agent work) found that a shared-volume service failed every deploy that had to wait (approvals, a freeze, a hold), that a rollback could run several instances on a volume one instance writes, that Hugo, Zola, MkDocs and Jekyll took over server apps keeping such a config or docs beside them, that reading a kept source could fill a node's disk and was open to read-only tokens, that a prerendered page ignored tags invalidated since the build, that `WEB_CONCURRENCY` followed today's size rather than the deployment's and hid a service's own change, that a platform file's output directory overrode a start script, that tree-made directories went unquoted into Dockerfiles, that a joined `JAVA_TOOL_OPTIONS` lost a secret's redaction, that deploy search was case-sensitive on Postgres, and that a failed delete left a source for good; all fixed. OpenTelemetry with no code for .NET was built next ("Traces"), then code starters ("A project in one file"); building them showed that a Postgres link gives only a URL, which some apps can't take, so its parts were added next ("roll databases"), then Mattermost and Listmonk templates, each started against a real rolld's Postgres ("A project in one file"). A product review on 2026-11-25 (the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run, each gap checked in the code) found mostly first-hour traps and defaults rather than missing features, and put ten items first; the first hour's traps were fixed at once (an upload for another processor refused, `/dev/shm` sized, four more `fix_for` cases, uv pinned, directories redirected to their slash), then a default request timeout (300 s) and promoting a whole project, then `www` with an apex domain, the status page's incidents in the dashboard, and `roll apps advice`, `quote` and `provenance`, then `trailingSlash` and `cleanUrls` ("Static sites"), then a project file's new entries offered on the project page ("A project in one file"; a landing's own notice would need a route and an event, left until someone asks), then Swift and Dart builds ("Builds in detail"), and a preview's app's words marked from outside for roll MCP's lockdown, then status pages' scheduled maintenance ("Status pages"). A second review that night (the same seven, the first day of a new user and day-2 operations, each gap checked in the code) found the day-2 tools already there and put items 1–8 first; it also found the maintenance sweep stepping once per node on a fleet, fixed (one node, one guarded write), and six small fixes, made; an image's port from its EXPOSE came first, then a repo's branch at creation, then frameworks' migrations and health routes suggested ("Builds in detail"), then `roll up`'s first run asking what New service asks, then volume usage over time, then a project file's build settings, then several monorepo folders as several services, then log search operators and a histogram of what a search found, then a status page on a domain of its own ("Status pages"). A review that morning (the same seven, each gap checked in the code, and a bug and security review of #1085 and #1099) put items 1–5 in and found that an unverified status page domain held its hostname for good (any tenant could block anyone's name), that every verified one asked the certificate provider every minute (Cloudflare's rate limit is shared with the edge's own renewals), that a removed or replaced one stayed at the provider, that one under a wildcard verified but never served, that a visit to one read the store about eight times, that the histogram drew a cut-short search over the whole window, that `"OR"` quoted was the operator, and that a new image exposing another port wasn't said; all fixed. `roll up --no-traffic` was built first ("Hold deploys"; `roll deploy --no-traffic` used to end in an error at `ready`), then workspace packages that follow the packages they use ("JS workspace monorepos"), then one search syntax for logs, log alerts and log metrics, with "Alert on this" ("Metric and log alerts"), then a project's board ("A project's Metrics view"), then a domain's records written on the customer's Cloudflare ("Custom domains"). A review that afternoon (a bug and security review of #1116, #1121, #1124 and the Cloudflare records, and the same seven) found the records' token handling sound (roll secrets reviewed it too) and five bugs, fixed: writing a CNAME failed on a name still holding its old host's A record, the usual case, and wrote no TXT either (now the TXT first, and a 409 naming the old records unless `replace`); posting a status page's domain again restarted its week and took a verified one off its name; patterns saved before the Logs search changed meaning (`-ERR` counted every line without it: quoted once now, as substrings matched); the own-domain lookup's refresh ran once per request in flight; the workspace watch missed `tsconfig.base.json`, patches and Node pins, and globs past two stars. It put items 1–6 in; `roll apps vars --pull` came first ("Reaching a service from your machine": `roll apps exec` already ran a command here with the variables), then a Git URL deploy's commits ("What a deploy brings"), then a held domain claimed by proving its DNS ("Custom domains"), then a preview's teardown command ("A preview's teardown command"), then Git tags by pattern ("Deploying Git tags by pattern"). A review that night (a bug and security review of #1148, #1156, #1162 and the tags, and the same seven) found ten bugs, fixed: a preview's teardown ran inside the delete for as long as roll previews waits for it, so a hung one was retried (now two minutes, once per deployment, in a task of its own); tags skipped `wait_for_ci`; a second tag on one commit was refused and lost; the tags seen when a pattern was set could drop names an old release then deployed by, and outlived a move to another repository; Bitbucket dropped a tag pushed with its branch; `vars --pull` wrote roll's own values (`WEB_CONCURRENCY`, `OTEL_*`, an agent's options); a claim skipped the project's domain cap and was classed by the claimant's environment (now admin); MCP couldn't clear `deploy_tags`; a PUT with `deploy_tags` could half-apply when the Git host didn't answer. It put `ROLL_GIT_TAG` (built with the fixes) and items 1–3 in; alert silences came first ("Silencing alerts"), then tags found without a hook ("Deploying Git tags by pattern"), then a deployment's image on your machine ("An image built on your machine"), then a preview's webhook URLs for roll previews ("Private environments"), then a preview's snapshots from the team's tests. A review that morning (a bug and security review of #1184, #1190, #1198 and the snapshots, and the same seven) found eight bugs, fixed: any tenant could name an environment `pv-<another's preview>` and post snapshots into, or read the notes of, that preview (now only roll previews makes a `pv-` environment, and the snapshot hook is told the service); a status page's maintenance, which a write may schedule, silenced every production alert for up to its window unaudited (now its checks and heartbeats only, audited, ended with it); the tag watch could deploy ancient releases once 10,000 were remembered (the list is never trimmed now) and a backport older than what runs; a silence held back events from before it; image exports had no bound (two at once a node, an hour each); webhook URLs outlived a preview turned lasting (a `pv-` environment's only, at the gate too). It put items 1–5 in; open alerts paged when a silence ends came first ("Silencing alerts"), then uptime checks beyond a GET ("Uptime checks"). Status page subscribers were put back as design-first: mail to addresses that aren't accounts is a new capability of roll-accounts, and a public form that sends mail needs its abuse limits designed with it. Review 5 (2026-11-27 evening: the day's diffs, #1222 to #1243, for bugs and security, and the product against Railway, Render, Fly.io, Vercel, Netlify, Heroku and Cloud Run in alerting, uptime monitoring and edge security, each gap grepped in the code) found seven bugs, fixed in #1234 and #1243 (one environment's held alerts starving others', a resolve missed by a bounded scan, an old resolve redelivered closing a live incident, held alerts' events pruned, HSTS synced back on, `${NAME}` in a public check, `run.tcp` switched under its checks), and put items 1–4 in; then roll apps' tests were cut to one per flow (#1274), then checks' thresholds and assertions ("Uptime checks", "Thresholds and assertions"). Review 6 (2026-11-28: the cut's removed assertions traced one by one, the day's PRs, test gaps, the other threads' open PRs, and the product against the same seven) found no bugs, closed five test gaps (sleep and wake by hand, a preview domain's ticket opened there, another project's domain refused, `runtime_only` turned off, the host cache long in tests, roll-mcp's tool tests in `test:apps`), branched search clusters in `data: "branch"` environments, and put items 3–7 and 9 in; then CSP reports were built ("CSP reports"), then local development ("Local development"), then acknowledging and escalating alerts ("Notifications"), then rotating a link's credential ("Links"). Review 7 (2026-11-28, those four) found eight bugs, fixed in #1319; review 8 (2026-11-28 evening: #1319, profiling, DNS providers and transfers for bugs and security, each finding probed) found three in #1319 (fixed in #1331), four in continuous profiling before it landed (agents that never pushed, an unbounded decoder and merge), six in DNS providers (an audience instances could also ask for, trust docs without an exact subject) and ten in transfers to another owner (old instances kept running with the old project's secrets, the gate read the old project, id-scoped tokens kept their reach), fixed before it landed; then continuous profiling ("Profiling"), then DNS records at Route 53, Cloud DNS and DigitalOcean ("Custom domains"), then moving a service to another owner ("Moving to another owner": it lands stopped, for the new owner to resume), then approvals, held rollouts and rollbacks answered from Slack or Discord as the person who pressed ("Answering from Slack or Discord": the design went to roll code's chat ops as other products' cards, with each person linking their own chat identity, rather than an `apps` trigger in automations, which would have acted as an automation and not as the person; its review found presses on old cards acting twice or on a newer deploy, and links made without a fresh sign-in, all fixed before it landed). Review 9 (2026-11-29 morning: the product against Railway, Render, Fly.io, Vercel, Netlify, Heroku and Cloud Run, about 60 features checked in the code, and the seams with roll secrets, MCP, previews, search and code) found parity high and the gaps in moving in, and put items 1–9 first; then the getting-started and moving-in guides (docs/apps/getting-started.md, docs/apps/moving-from.md) and a Procfile's other processes ("A Procfile's other processes"), then error codes on refusals (docs/apps/http-api.md, "Error codes"), then sandboxes, the private network into your own, signing rules and provenance in the dashboard, then alert history ("Notifications") and the rough edges (services read in batches and paged, database errors kept out of answers, unknown fields naming the accepted ones, `roll apps checks` and the kept source and build output in the CLI), then importing a running Heroku app through its API (`roll apps import --from heroku`, the config vars to a private file and never to roll), then Terraform for a whole service (`run`, `build` and `schedule` on `roll_app_service`, `settings` on `roll_app_environment`, `roll_app_log_drain`). Review 10 (2026-11-29 afternoon: those six PRs for bugs and security) found ten, fixed in #1435 and #1436 (the paged services list cut before the gate filtered it, passwords in Terraform plans, drain credentials in state, database text on six more paths); roll secrets found the `.env` writers ran `$`/backtick when sourced (fixed in #1427) and roll previews two flaky tests, one a real race (#1428); then importing a running Render service (`roll apps import --from render`). Review 11 (2026-11-29 evening: #1435, #1436 and #1442 for bugs and security, and the product against the same seven) found seven bugs, fixed after (the services cursor naming other projects' services, Terraform signing visitors out on every apply, Render variables under other names dropped), and put items 1–9 first; then a search drain's metrics ("Log drains": the minute's gauges into `metrics-roll.apps.otel-<namespace>`, on for new drains); then other builders' files read at detection (`Aptfile`, `nixpacks.toml`, `railpack.json`: "Other builders' files"), and importing a running Railway project (`roll apps import --from railway`); then Cloud Native Buildpacks as a builder (`builder = "buildpacks"`, offered when detection can't tell: "Buildpacks"), and importing a Vercel project's or a Netlify site's settings (`roll apps import --from vercel` / `--from netlify`); then copying a Postgres database's rows in (`roll apps data copy`: "Moving the data"); then Terraform for the rest of a project (`roll_app_status_page`, `roll_app_registry_login`, `roll_app_deploy_hook`: "Terraform"); then a sandboxed OCI runtime for customer containers (`ROLL_APPS_DOCKER_RUNTIME=runsc`) and a metadata-endpoint check at start ("Isolation"). A review on 2026-11-30 evening (the imports against Render's, Koyeb's and Northflank's, Terraform against Render's and Railway's providers) put items 1–8 in. Workers that follow a queue's depth were built first ("Workers that follow their work"). A registry login sent with its service in one Terraform apply ("Terraform") and `ROLL_GIT_*` on `roll up` deploys were built next. Email to the team (`to: owner | admins | members | author` on an email target, resolved from the project's members at send time: "Notifications") was built next. Volumes in the file imports and importing a running Fly app (`roll apps import --from fly --app`) were built next. Importing a running Cloud Run service (`roll apps import --from cloudrun --service --region`) was built next. A review on 2026-12-01 (the day's PRs, and the product against Railway, Render, Fly, Vercel, Netlify, Heroku, Cloud Run, Northflank and Koyeb, each gap checked in the code) put items 1–4 in, moved signed-in people, apex domains and static outbound IPs up, and found four security bugs, being fixed next: a data copy relayed any loopback port a variable named; a fork's `roll.toml` firewall and headers could leak a private preview's token from roll's own 403; a password roll set was kept in `pg_stat_statements`; build base images weren't checked against the registry rules. Redis data in (`roll apps data copy` from `redis://`) and workers that follow a Redis queue (`run.scale.redis`) were built next. A review on 2026-12-02 (the day's seventeen PRs, and gaps roll apps can build without the edge, the fleet or Postgres' owner, each checked in the code) put the five items after the data copy in, and found a heredoc that hid a Dockerfile `ADD <url>` from the build checks, being fixed. One release across a project's services (`run.release_after`: a follower goes live after its leader's pre-deploy and release) was built first. A project's audit log (`GET /v1/apps/projects/{project}/activity`, Project settings → Audit log, `roll apps events --project`; before→after for plain settings, never a value) was built. Each person's own notifications (`PUT …/notifications/me`, a signed one-click `List-Unsubscribe-Post` in every mail) were built. Plain SSH, scp and rsync to an instance (an SSH listener signing people in with their account's keys) was built after two security reviews. Moving a database with minutes of downtime (`data copy --follow` / `--cutover`: logical replication through a per-follow relay, Postgres 18+ targets) was built after a security review. The data rolled back with the code (restore points before each pre-deploy; `roll apps rollback --data` rewinds each linked database as the caller, keeping the current state) was built. Restarts on a schedule (`run.restart_every_h`: each instance replaced on that cadence, one at a time and staggered, through the restart route) were built. A review on 2026-12-03 (review 15: the day's twelve PRs for bugs and security, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run, each gap checked in the code) found two bugs in open PRs and eighteen in what had landed, all fixed (#1751, #1758, #1772) but one (proving an SSH key is yours, left for a design), and re-ranked this list: the fleet run for real now ranks above new features, and nine items are new. Its first, failed reads that looked like empty pages (now "Couldn't load … Retry"), wide tables at phone width and service page titles, was built (#1774). Tests for what people rely on (a cold-start ceiling, Fargate health checks, rollbacks and deletes, a data rollback resumed after a crash, promoting a project with one service failing, the live log tail) were added (#1782). A build cache every node reads (BuildKit layers in roll storage per project, a scoped session per build, none for forks) was built (#1788). MySQL as a service template (`mysql:8.4`, private TCP on a volume with backups, a `DATABASE_URL` link) was built (#1800). Traffic between services (connections, bytes and resets counted per peer in each instance's sandbox, drawn on the canvas) was built (#1824). A review on 2026-12-04 (review 16: the day's PRs for bugs and security, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run, each gap checked in the code) found that links to a MySQL service lost `DATABASE_URL` once its variables moved into roll secrets, and nine smaller bugs (item 1). #1868's canary steps that see too few requests now wait at most three times `step_s`, and a step no request comes to ends at `step_s`. #1850's purge deletes the folder as the person who deleted the service, at their rights then, as roll secrets decided. The review dropped MySQL (#1800), the layer cache (#1788), traffic between services (#1824) and the variables' move (#1805; links stay), and added a measured redeploy and MongoDB and RabbitMQ templates. Review 16's fixes landed as #1901 (links read a service's moved variables), #1912 (the layer cache, traffic's window, the move toast) and #1868 (the canary's quiet steps), and a variable's mask no longer shows its length. A review on 2026-12-06 (review 17: the nineteen apps PRs since review 16 for bugs and security, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run, each gap checked in the code) found an unlinked service's issued credential living out its 7-day grace, an unbounded leaf cache under a wildcard binding, and ten smaller bugs (item 1). It dropped roll secrets as the env store, done as links in #1899, #1958 and #1991, and added a moved service's link keys and hardware SSH keys. Review 17's fixes all landed: #2016 (an unlinked or deleted service's issued credentials end at once, on roll secrets' #2011), #2010 (references into a folder ask roll secrets; audited rotations; egress caps; the layer cache's purge; an SSH key deadline), #2002 (one leaf per binding), #2020 (a person's same-environment reference bound to its maker, roll secrets' 70th review) and #2031 (link visitors counted per browser on previews; migration-made bindings audited).  A warm redeploy is measured and held to a ceiling (#2054): 6.0-6.8 s on one node's warm builder, 12.8-13.3 s on a new builder reading roll storage's layers.  A moved service's link keys leave the old project, their credentials ending at once (#2069). A review on 2026-12-06 (review 18: the apps PRs since review 17, #2002 to #2078, for bugs and security, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run) found a rollback dropping its references' makers, a transfer ending link credentials before its write can fail, and eight smaller bugs (item 1). MongoDB (#2043), the measured and faster redeploy (#2054, #2067) and a moved service's link keys (#2069) are done; it added images into the daemon without `--load` and templates' passwords that rotate. Review 18's fixes all landed: #2085 (a rollback keeps its references' makers; a transfer deletes link keys only after its write commits; the layer cache, Compose Mongo URLs, gzipped dumps, base digests, re-save notices and the visit cookie) and #2097 (a transfer deletes the old project's link keys as the person who offered it, on roll secrets' #2087).  RabbitMQ is a service template (#2108).  Template databases' passwords rotate in place, and MongoDB links get an app user (#2125). A review on 2026-12-07 (review 19: the apps PRs since review 18, #2085 to #2125, for bugs and security, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run) found that rolling back a template service, or restoring its volume, after a rotation leaves its links with a password the server no longer takes, that a deployment key hides apps' own key file, and six smaller bugs (item 1). RabbitMQ (#2108), images without `--load` (#2094), the accounts half of hardware SSH keys (#2109) and rotating template passwords (#2125) are done; it added templates in previews.  Review 19's fixes are done (#2152). A review on 2026-12-08 (review 20: #2141 and #2152, and how apps meets the other threads' work since 2026-12-06, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run) found that cutting a person off leaves `roll apps ssh` open to them and their shells running, that `wait_for_ci` on a roll code repository never sees roll CI's own checks, and fourteen smaller gaps (item 1). Review 19's fixes are done (#2152). Who builds pg-proxy's pooling and how hardware SSH keys reach the listener were decided on 2026-12-08, both reversible.  Review 20's fixes are done (#2172).  Hardware SSH keys work at the SSH listener, through a vendored russh that hands it the signature's touch flags (#2173).  Templates in previews are done (#2176). A review on 2026-12-09 (review 21: #2172, #2173 and #2176, and how apps meets the other threads' work since 2026-12-08, then the product against Railway, Render, Fly, Vercel, Netlify, Heroku and Cloud Run) found that `wait_for_ci` on a roll code repository drops landings no post-merge run checked, that a trust drop can leave a fork's preview on production's volume when its delete fails, and nine smaller gaps (item 1). Review 20's fixes (#2172), hardware SSH keys at the listener (#2173) and templates in previews (#2176) are done; it added a preview's first-deploy command. Review 21's fixes (Railway's "Wait for CI", member removal everywhere, agents' reads) came next ("Commit statuses and waiting for CI"). Review 22 (2026-12-10: the product against the same seven, each gap grepped in the code, and the three apps branches then open) found five bugs: two were fixed with a preview's first-deploy command (#2477: a volume service's seed says it's skipped, and the seed's record moves only by compare-and-set), and two plus review 21's leftovers are item 1; it put item 4 and the last item in, and roll previews' owner and apps agreed both seeds' jobs and per-run views (#2487). Review 22's fixes came next ("Commit statuses and waiting for CI"): an environment that follows a branch other than the default deploys on outside CI's commit statuses alone, since roll CI checks only the default branch's landings; a covering head is judged by all of its own post-merge records, never the part inside the newest 200; and review 21's leftovers: a node making no template previews refuses when it can't read the environment, a failed delete of a seeded or reset preview environment is kept for the next pass, restores' seed locks are forgotten once nobody holds them, a service moved to another project drops its seeded preview environments, and a finished reseal runs again only for a key no pass had. Its dashboard part (`run.preview_seed` and `run.teardown` in a service's settings; a preview environment saying it was seeded, and why a restore into it is refused) is the dashboard-polish thread's. Preview databases' disk is bounded per node (`ROLL_APPS_TEMPLATE_PREVIEWS_NODE`, "Templates in previews"). Review 23 (2026-12-12: #2487's views and #2477's reset as landed, #2513 and #2516, and the product against the same seven) found a view answering to the live service's names on a closed preview's network, and leaks in the preview databases' caps; its fixes came next ("Views", "Templates in previews"): a view runs on a network of its own under none of the service's names (a run on copies covers one service, as on roll's own runtime), the caps count what holds a volume (a deleted template service's previews too) and at the deployment's cap a preview comes up without the database, a reset cancels a seed under way and the seed it makes due waits for the template previews it leaves, a shared template is emptied once per reset, and a move's read of seeded previews fails closed. It put items 2 and 5 in. Running a preview's seed again came next ("A preview's first-deploy command": a failed or cancelled one set due by `POST …/preview-seed`, now or after the next deploy), with the test review 22 asked for (a due seed runs once after a restart, a running one whose job is gone ends interrupted). Review 24 (2026-12-12: #2532 and #2536 as landed, #2516, #2513, secrets' #2521 and #2529, roll previews' #2497 against main, and the product against the same seven) found a deleted template service's preview databases holding the caps' places for good after a restore, and a template environment that could run without its passwords; its fixes came next ("Templates in previews", "A preview's first-deploy command", "Views"): a deleted template's preview databases go with it, any environment of a template runs only with its root password (a new lasting one gets its passwords as it's made, a left-out preview isn't kept), a seed with a left-out database is skipped saying why and a left-out database is taken back in at its preview's next deploy once there's room, a run-again keeps a reset's time, a view relays only the links it overrides (`unreached` names the rest), and apps' passwords and tokens come from `roll_crypto::random`. It put items 2 and 3 in. The data tab for template databases was built next ("Data tab": tables, collections and queues listed, and one read-only query, run in the live instance with nothing on a command line). A function from the dashboard (Railway Functions, Cloud Run's inline editor) was built next ("Functions from the dashboard"). Review 25 (2026-12-13: #2558's data tab, #2571's functions and roll previews' #2547 on the apps side, and the product against the same seven) found that a `reveal` query ran any SQL as MySQL's root (the `mysql` client and the server's lexer disagreed on a `--` comment), and four smaller things; its fixes came next ("Data tab", "Functions from the dashboard"): the data tab reads as `roll_read`, an account MySQL's and MongoDB's own grants keep read-only (made at each deploy and after a restore, its password sealed), and never as root; a query with a control character is refused, and `--` follows the client's rule; the server ends a query at 15 s too; `printf` escapes can't swallow a digit; every run that reached the server is audited, a failed one too; and a function's code is `reveal`, as a deployment's source is. It put items 2, 3 and 34 in, and reworded 29. A function's requests, logs and schedule beside its editor came next ("Functions from the dashboard"): "Send a request" (`POST …/fetch`, a path on the environment through its own proxy, never a host), its runtime log beside the build log, New → Function → On a schedule (a cron whose runs call it once), a package.json written for bare imports and said in the build log, and review 25's nits on functions (no `image` deploy to one, the starter after a flip, a bundle's size checked before it's read, the Data tab saying it wakes the database). Saved and shared queries (Heroku's Dataclips) were built next ("Data tab": a read kept under a name with its text sealed, run by its id as `roll_read`, its rows downloaded as CSV with formula cells neutralised or as JSON, and links to one saved query, revocable and expiring, each read audited). Review 26 (2026-12-13; saved queries, functions' requests and the read-only account, against Dataclips and Supabase) found a link outliving its maker, the query text in clear in the access audit and approvals' chat cards, the database's errors reaching a link's holder, negative numbers quoted as text in CSV, a link's one-at-a-time guard freed by a disconnect, unaudited `POST …/fetch` and saved queries that couldn't be edited, all fixed (#2666, #2674); it put cached link results with streamed downloads, `roll up --image` through roll packages and completion in the Data tab's editor first. Cached link results with streamed downloads were built next ("Data tab": a link's `max_age`, downloads up to 50,000 rows, and review 26's floor between a link's runs). `roll deploy --local-image` through roll packages was built next ("An image built on your machine": only the layers the service's own package lacks go up, then the digest is deployed; the archive's upload stays for nodes without roll packages and with `--tar`). Completion in the Data tab's editor came next ("Data tab": table, column and field names, MySQL's keywords and MongoDB's operators as you type, a table's columns read once a tab). Review 27 (2026-12-14; the three PRs above, against Dataclips, Fly and Supabase) found a field name able to write a formula line into a streamed CSV, a staging deploy's push login able to untag production's image, an edit undone by a link read already running, `--local-image` too big for Cloudflare in one request, a whole CSV's cut only in a header, one tenant's kept results able to empty everyone's cache, and push logins unaudited and pushed as roll, all fixed ("Data tab", "An image built on your machine"); it put the last result while a link refreshes, a saved query's versions, step-up for production reveals and the Data tab's pointer to a linked roll Postgres first. The last result while a link refreshes and a saved query's versions were built next ("Data tab": a 409 or 429 answers the link's kept result, marked stale, a Data tab run is its links' refresh, and each edit of a saved query keeps the text before, restorable). Step-up for production reveals came next ("Permissions and MCP": a session that hasn't signed in or confirmed it's them in two hours gets roll secrets' 403 `step_up_required` on production's reveal and registry login, a saved query's link, and deleting or transferring a service). Review 28 (2026-12-15; #2728, #2736, #2741 and #2751, against Railway, Render, Fly, Vercel, Netlify, Heroku, Cloud Run and Supabase) found a stale session still reaching production's values through its shell, exec, files, tunnel, image and backups and able to delete or unprotect it, a link past its 60 reads a minute still reading its kept result, a `reveal` holder able to change what an admin's link hands out, an OAuth connection with apps rules made from a stale session, and six nits, all fixed ("Permissions and MCP", "Data tab"); it found no new gap and kept this order. The Data tab's pointer to a linked roll Postgres and each person's query history were built next ("Data tab": a linked database's row opens its console on the environment's branch and reads it through roll postgres' own `read_only` query, and "Recent" keeps each person's last 50 runs, sealed, theirs alone). A preview's seed in the dashboard was built next ("A preview's first-deploy command": `run.preview_seed` and `run.teardown` in a service's settings; on a preview the seed's state and reason with its job's output, "Run seed again" saying when it runs or why it can't, and an environment's `left_out` and `restore_refused`; `roll apps seed --follow`). Review 29 (2026-12-15; #2758, #2763, #2798, #2811 and #2815, against the same eight) found a stale session still minting credentials in roll-access (a token's or a machine client's new secret, a machine client's making), copying production's values out, and running chosen code there (a job, an uploaded deploy), an undo of a volume service's switch starting the old deployment beside the refused one, a gradual rollout caching the old deployment's pages, roll secrets' step-up read as "you may not" on reveals and kept as a lasting refusal by a deploy's move, an undo deciding by pointer, production's allowlist and firewall outside the gate check, and nits, all fixed ("Permissions and MCP", "Gradual rollouts"); it put saved queries for the linked Postgres first. They were built next ("Data tab": a `source` of `pg:<ref>` on the same routes, run through roll Postgres' read-only query route as the caller, a link as its maker). Review 30 (2026-12-16; #2827 and #2845, against the same eight) found production's code changeable around step-up and `reveal` (its settings or another revision, then a deploy), a promote copying production's image with no right there, production's mirror and split able to send its visitors' sessions to a preview, and Postgres downloads unbounded on a node, all fixed with its nits ("Permissions and MCP", "Split tests", "Traffic mirroring", "Data tab"); roll Postgres' `read_only` role writing through `BEGIN READ WRITE` went to its owner, and it put the items below first. Its loose ends came next: a link that stops reading for its maker tells them once a day through the notification targets and shows as stopped, and history answers a caller that's no person 403 `not_a_person`, at the gate first ("Data tab"). Review 31 (2026-12-16; #2858, #2873 and #2876) found production's code still changeable with no step-up or `reveal` there by a promote (a fork's preview's too), its branch, its variables and its snippets, the private network's peer and the build relay able to forward, a Postgres answer of empty cells unbounded, new default events missing older targets, and roll secrets' approved reveals answered as "you may not" (#2892 answers them with roll secrets' codes; the answer now names the page to ask on), all fixed ("Permissions and MCP", "Notifications", "Data tab", "A private network into your own"), and it put the items below first. Review 32 (2026-12-17) put items 1–2 first; its security findings (production's code asks `reveal` on every path, sandboxes ask roll secrets' rule), its notification defaults by creation time, its flaky tests and three of its nits were fixed with it. Review 33 (2026-12-17) found the
production line's last doors (a data copy and a cutover into production's database, its runtime
`config`, links, and a site's edge paths going to whichever service took the name `<site>-fn`),
roll apps asking roll secrets without an MCP call's mark (an agent's job spent a person's
approved reveal), the Data tab's MySQL client reading in latin1 and its pages unstable without a
unique order, and notification targets dated by creation instead of the defaults their node had;
all were fixed with its nits ("Permissions and MCP", "Edge functions", "Data tab"), and it put
item 1 first. Review 34 (2026-12-18) found the data copy gated on the path's environment while an
environment without data of its own copies into production's database, a `from_secret_ref`
checked untrimmed, a site's functions service that couldn't be replaced once deleted, and links'
one-name check outside its write; all were fixed ("Permissions and MCP", "Functions in a static
site"), and it put items 1–3 first.

1. **A `citext` column compares as `citext`** in the table browser (review 34, the last of its finding 3 and nits; the rest landed with the browser's fresh MySQL estimate, real dates, `has_key` per source and FK links it can open). Today a filter on a `citext` column compares with `pg_catalog.=` on text, so it's case-sensitive where the column isn't: compare with the column's own `=` (its type from `fields`), or say so in the filter. *Why:* an email column in `citext` is common, and a lookup that misses by case reads as a missing row.
2. **Tidy.**
   - *With roll MCP's owner:* whether an environment's public HTML (`snippets`, `pages`, `maintenance` in `PUT …/environments/{env}`) counts as text that lands outside, as the status page does, by body field like `admin_if_field`, or why it doesn't in docs/mcp.md (review 33, finding 8), and `Store::deploys_publicly(repo)` (a production that follows the repo with no access restriction) for its `public-repo` resolver (docs/mcp-next.md item 7; review 34, finding 5). The drain's `POST` is marked now, as its `PATCH` was.
   - *With roll previews' owner:* one `no_forwarding()` for both. roll previews' (`runtime::no_forwarding`) and roll apps' (`runtime::docker::no_forwarding`, which asks the Docker daemon since review 32) are two copies of one rule: share it through a crate both use, and pass `--ipv6=false` on apps' networks too.
   - Review 31's loose ends. A saved Postgres query of two statements, saved before roll Postgres' `read_only` took one statement a call, fails on every read: mark its links stopped with a third reason (`query`), or say so once in the dashboard. Resolve a production deploy's revision once and deploy the sha `is_branch_head` saw. Name builders and their networks per home, so two rollds on one host with one project never share one. Refuse making a current mirror or split target ephemeral, or check the target at proxy time. `data.link_stopped`'s `maker` says a display name or "a token", never the kept form.
3. *Decided 2026-12-08 (reversible); phase 3 waits on the user: where roll's compute images are published. Roll apps' thread builds the pooled URL ([docs/postgres/pooled-url.md](../postgres/pooled-url.md), "Decided").* **A pooled `DATABASE_URL`** (Neon's pooler, Supabase's Supavisor, Heroku's Connection Pooling, Render's pooling since 2026-06, Railway's one-click PgBouncer).
   - A compute has `max_connections` 200, and `DATABASE_URL` reaches it one to one. So an autoscaled web service, its workers and its cold starts run out in the first week; pg-proxy routes `<id>-pooler` to the compute's PgBouncer since #2317, but no link hands that URL out yet.
   - Phase 2b is on main (#2317) behind `ROLL_PG_POOLER` (off): PgBouncer in each compute on roll's image (`deploy/postgres`), its logins through a lookup the pg-engine coordinator set the rules for, and pg-proxy routing `<id>-pooler` to it. Phase 2's relay in rolld is deleted ([docs/postgres/pooled-url.md](../postgres/pooled-url.md), "Built (phase 2b)").
   - Phase 3: build and publish roll's compute image per major, pin it in `IMAGES` (`pg-control/src/config.rs`), and put `DATABASE_POOLED_URL` beside `DATABASE_URL` on the link. Data copies and migrations keep the direct one.
   - AGENTS.md's Postgres bullet names apps' thread as pg-proxy pooling's owner.
4. *With roll previews' owner.* **Previews' flows on copies of a roll apps service's data** (decided 2026-12-10 with roll previews' owner).
   - Previews keeps its branches: `crates/rolld/src/previews/services.rs` still writes each branch's credentials into `pv-` environments, and makes a flow's copies itself. Moving previews onto apps' `data: "branch"` was dropped: previews' copies, cleanup and trust rules (#2176) stay in one product.
   - Apps adds named views ("Views"): a `pv-` environment's deployment run again on the copy's variables, shut in, at its own URL and in previews' screenshot runs (`ShotOptions.view`). On main (#2487, with `GET /v1/apps/health` saying `views: true`).
   - Previews switches `flows_onto_copies` for services on roll apps in its #2497 (views named `flows-<n>`, polled until `ready`, shot with `view`, deleted after; a run on an older node stays on the preview's own data and says so). A preview's reset also calls apps' `POST …/data/reset` (#2477, previews' #2478).
   - Views are shut in on a network of their own since #2532 (review 23): a run on copies covers one service, and its calls to the preview's other services get no answer (decided 2026-12-12 with roll previews' owner: one service per run, as on roll's own runtime). #2497 is on main (5379e21771).
   - A view relays only the links whose variables its `PUT` overrides (review 24, finding 6; apps' side is on main): every other link variable is left out of it and named in its answer's `unreached`. Previews' side, with its owner: when a view's `unreached` isn't empty, previews runs that service's flows on the preview's own data, saying why (the links it didn't copy), as it does for "one service", or copies those links too.
5. *Waiting on roll code's CI owner (code-preview).* **roll CI on the branches environments follow** (Railway's "Wait for CI" and Render's "After CI checks pass" on any branch).
   - roll's post-merge runs start only for the default branch (`code-preview/src/service.rs`: `on_landed` returns for any other ref), so a `staging` environment with `wait_for_ci` decides on outside statuses alone (#2513), and with none deploys at once.
   - roll code runs the branches an environment with `wait_for_ci` follows: apps hands them over (`Sources::watch_branches`), or roll.toml `[checks] branches = […]`. `landed_ci` takes the branch, and `repo_ci` asks roll CI there, outside statuses alone elsewhere.
6. *Waiting on a static build (no musl target on ai-server, and adding one is the shared toolchain's).* **A waker that takes every caller while the app starts** (Fly's proxy and Cloud Run hold requests through a cold start).
   - busybox `nc -l` takes only one caller, so a burst of private calls to a stopped service loses all but the first. That's a correctness bug, not a feature.
   - Build roll-fetch's `wake` mode: a static binary mounted read-only that accepts each caller, holds them, and hands them over once the app listens.
7. *Waiting on the user.* **Signed-in people, not just admins** (every competitor; roll search, secrets and previews do already).
    - Use `roll_auth::SignedIn` scoped through `Workspace::trusts`, with others' services answering 404. Today a project's developer can open a service's preview but gets a 403 on the service itself.
    - Letting non-admins run code on a node's Docker is the user's call first. The sandbox it needs exists (`ROLL_APPS_DOCKER_RUNTIME=runsc`, #1526), so their services would run only on runsc nodes with a runsc BuildKit worker (builds' `RUN` steps are still runc).
    - Transfers are ready for it: a person's accept deletes the old project's link keys as the offerer (#2097).
    - Meanwhile the dashboard shows a non-admin member's services as "Admins only", never missing (#2172).
8. *Waiting on the user.* **The fleet for real** (Fly Machines and Railway run on their own hosts; Cloud Run's starts are sub-second): the fleet runtime in the stack.
    - Set up the roles, project, security group and settings listed in "Not done yet", do a first run against AWS with its cold starts measured, and meter Fargate by allocation.
    - Proposed: run the Docker runtime on EC2 fleet nodes pulling from ECR, with the standby owner pre-pulling each new image, and use Fargate for overflow only. That brings the measured 155 ms cold starts and 13 ms resumes into production. Fargate can't suspend and takes tens of seconds to wake. It also unblocks GPUs.
9. **Custom domains' TLS on the fleet for real** (Vercel's, Render's automatic certificates). Set the zone in "Not done yet" and turn on authenticated origin pulls for custom hostnames. Then issue a first domain through Let's Encrypt and Cloudflare.
10. **EFS volumes, Cloud Map private DNS and TCP on the fleet** (Railway's volumes and private networking, Render's disks). Today the fleet refuses a service with a volume, so none of the MySQL, MongoDB and RabbitMQ templates runs there.
11. *With the edge's owner (roll cloud).* **A certificate before the DNS moves** (Fly's `_acme-challenge` pre-issuing, Cloudflare for SaaS's TXT validation).
    - `crates/roll-edge/src/saas.rs:116` hard-codes `ssl.method: "http"`, and ACME orders only for active domains, so moving a live production domain serves TLS errors until the certificate arrives.
    - Show TXT validation and ownership records before the domain is pointed. This shares plumbing with **Wildcard certificates**.
12. **Roll's outbound IPs on a linked search cluster's allowlist** (Render's and Railway's static IPs, used where they matter). When a service links a roll search cluster with an IP allowlist (search #243), apps offers "add roll's outbound IPs" through search's own route as the caller: only `GET /v1/apps/egress-ips`' addresses, never an open range, and only while `stable` is true ("Outbound IPs"). *Why:* until then such a cluster stays open to a roll-hosted app.
13. *Waiting on the edge's owner (roll cloud).* **Apex domains on DNS without ALIAS** (Vercel's and Render's anycast A records): a stable anycast A/AAAA pair for apex records, shown in the domain's DNS instructions.
14. *Waiting on the edge's owner (roll cloud).* **Wildcard certificates** (Vercel's, Render's): DNS-01 on a delegated `_acme-challenge.<base>` CNAME into a zone roll writes (`roll_edge::acme`'s DNS solver at another name), then `DomainTls::wildcards` true there. The routing and verification are done.
15. **Egress on the fleet** (Fargate). *Waiting on the fleet's first run.*
    - Give each closed environment's tasks a security group with no outbound rule but the egress proxy's, with the proxy as a task or on the node.
    - Until then Fargate refuses `egress: roll` (409). EC2 Docker hosts (**The fleet for real**) would make this the same code as on one node.
    - Outbound IPs there: a NAT gateway with Elastic IPs per region on the fleet's private subnets (two per region, one per AZ), read from the stack's outputs into `ROLL_APPS_EGRESS_IPS` at deploy time, `source: "nat"`, and `apps.egress_ips.changed` a week ahead of a switch ("Outbound IPs"). Sleeping services are unaffected: NAT is per subnet. *Waiting on the user's first AWS run.*
16. *Waiting on the edge's owner (roll cloud).* **gRPC from the internet** (Cloud Run's, Fly's): roll-edge's HTTPS listener offering `h2`, and setting `Host` from `:authority`, so Cloudflare's gRPC reaches h2c apps. Done here: `run.h2c` to the app, and trailers through the proxy.
17. *Waiting on the fleet's first run.* **Cached answers across nodes and at the edge** (Vercel's, Netlify's).
    - Today only the owner's proxy keeps them.
    - Serving from another node needs the owner's word that the environment has no gate on each answer, a generation per environment for purges, and hits metered and logged where the owner reads them. The storage CDN's purge outbox could carry the purges.
18. *Waiting on **Signed-in people, not just admins**.* **Policies for a whole owner** (Railway's Guardrails, 2026-04).
    - Signed images and approvals are set per project or per environment. There's no owner-wide "production needs approval", "no public TCP", largest instance size or default spend cap.
    - It matters once people other than admins deploy.
19. *Waiting on the edge's owner (roll cloud).* **Bring your own certificate** (Vercel's, Heroku's SNI, Fly's import): `PUT …/domains/{host}/certificate {cert_pem, key_pem}`, sealed, served by SNI at the edge, with expiry through `domain.expiring`.
20. *Waiting on the user (who pays).* **"Why did it fail?" for any source and for crash loops** (Vercel's, Netlify's).
    - A Git URL, GitHub App or upload service has no roll code owner to ask. The operator's provider under a per-project cap would do, and so would a crash loop after going live (`…/crashes/explain`).
    - Also open: a service may name any repo, so its failures are explained on that repo owner's bill.
21. *Waiting on the fleet's second region (roll cloud).* **One environment in several regions** (Fly's regions, Railway's replicas, Cloud Run's multi-region): `run.regions: [{region, min_instances, max_instances}]`, with the edge sending each request to the nearest healthy region.
22. **Checks from several locations with a quorum** (Better Stack, Checkly, Cloud Monitoring): `from: "public"` with `locations` and `fail_in`, and state per location. It needs probes off the owner node (roll cloud's edge).
23. *Design first, with roll-accounts' owner: mail to addresses that aren't accounts (an open relay's risk) and its abuse limits.* **Status page subscribers** (Statuspage's, Better Stack's, Instatus').
    - `POST /subscribe` on the page's host, double opt-in through roll-accounts' outbox, limits per address and client, an unsubscribe link in every mail, and updates from a promised outbox.
    - Reuse #1728's signed unsubscribe (#1772 made its page work signed in).
24. *Waiting on the edge's owner (roll cloud): a country the edge vouches for.* **Country rules and location headers** (Vercel's, Cloud Armor's): `countries` on firewall rules and a normalised `x-roll-ip-country`.
25. **A model gateway for apps** (Vercel AI Gateway): `ROLL_AI_*` variables and per-service keys through `crates/model-gateway`, with usage metered to the service. The gateway runs only in an agent daemon today, so hosting it for apps is a design decision first.
26. *Waiting on roll code (a tag event in its land log).* **A roll code repository's tags by pattern**: `deploy_tags` for a repo service, through the same tag path. Git URL services' tags are done.
27. **Keyless signatures and provenance pushed beside the image** (Fulcio certificates, Rekor's log; on the fleet, an OCI referrer in ECR so `cosign verify-attestation` finds it).
    - Its base digests are BuildKit's own since #2067.
28. *Waiting on the fleet (an EC2 capacity provider: Fargate has none).* **GPUs** (Cloud Run's, Fly's): `run.gpu`, Docker's device requests, the node's capacity in placement, a price. **The fleet for real**'s EC2 hosts unblock it.
29. **The rest of a cold start** (Fly's suspend, Cloud Run's startup CPU boost).
    - Done: the network in a sandbox (258 → 175 ms).
    - Next: snapshot restore (CRIU, which needs the host's Docker daemon with checkpoints on: the user's call), or Firecracker. Low value while Docker already starts in 155 ms and the fleet doesn't run it (**The fleet for real**).
30. *(low)* **More templates** (Railway's catalogue): one each for ClickHouse and Meilisearch (or Typesense), on the same backup, rotation and converge path as MySQL's (`apps-build/src/templates.rs`), with the data tab, which covers it, and its reader account from the start: each new template is one more volume per preview.
31. *(low, new)* **Editing rows in the Data tab** (Railway's Data tab): after the reader account. Writes are `admin`, on an account of their own, one statement at a time, each audited, with the environment's freeze honoured.
