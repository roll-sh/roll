---
title: "roll up, roll logs and roll apps"
description: "Every command for apps: deploying, logs, domains, variables, scaling, older versions, jobs and usage."
---

The 82 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll up

Deploy this directory to roll apps (makes the service the first time).

```text
roll up [OPTIONS] [DIR]
```

- `[DIR]`: The directory to deploy (default: this one)
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-d, --detach`: Don't follow the build: print the deployment and return
- `-m, --message <MESSAGE>`: What the deployment is (shown in the dashboard)
- `--no-cache`: Build from scratch: no cached layer, base images pulled again, and the service's dependency caches empty from here on
- `--override`: Deploy during the environment's deploy freeze (said in the deployment and the audit log)
- `--no-traffic`: Build and health-check it without putting it live (Vercel's preview, Netlify's draft): it answers on its own URL, and `roll apps rollback <id>` puts it live
- `--all`: Every service and database the directory's roll.toml declares (`[apps.<name>]`, `[databases.<name>]`): made where missing, linked, and deployed. The plan is printed first
- `--dry-run`: With `--all`: print the plan, change nothing

## roll deploy

Deploy a service's source (a repo's branch head, a revision, or an image).

```text
roll deploy [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--revision <REVISION>`: What to deploy once: a commit, or a branch or tag by name (default: its branch's head; the environment keeps following its branch)
- `--image <IMAGE>`: Deploy this public image instead of the service's source
- `--local-image <LOCAL_IMAGE>`: Deploy an image built on this machine (Fly's `--local-only`): `docker save` runs here and its layers go to the service's package in roll's registry, only the ones it lacks (where the node has roll packages; else the archive is uploaded)
- `--image-file <IMAGE_FILE>`: Or an archive `docker save` wrote (`.tar`, gzipped or not; a gzipped one is uploaded)
- `--tar`: With `--local-image` or `--image-file`: upload the whole archive, not through roll's registry
- `--no-traffic`: Build and health-check it without putting it live: it answers on its own URL (`<id>--<host>`), and `roll apps rollback <id>` puts it live
- `--no-cache`: Build from scratch: no cached layer, base images pulled again, and the service's dependency caches empty from here on (for a build a stale cache keeps breaking)
- `--override`: Deploy during the environment's deploy freeze (said in the deployment and the audit log)
- `-d, --detach`

## roll logs

A service's runtime log, or a deployment's build log (`--build`).

```text
roll logs [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-f, --follow`: Keep following
- `-n, --tail <TAIL>`: Lines from the end [default: 200]
- `-b, --build <BUILD>`: A deployment's build log instead of the runtime log (`latest` for the newest)
- `--all-services`: Every service of the project (`--project`, else this directory's link's), each line named by its service (Railway's Log Explorer): merged by time, or followed together
- `-g, --grep <GREP>`: Only lines that contain this (any case), searched back through the stored logs
- `--since <SINCE>`: Only lines from this long ago on: `30m`, `2h`, `7d`
- `--before <BEFORE>`: Only lines from before this long ago (`2h`: what happened until two hours ago), read back through the stored logs
- `--instance <INSTANCE>`: Only this instance's lines (its name, or the number it ends with)
- `--deployment <DEPLOYMENT>`: Only this deployment's instances' lines
- `--stream <STREAM>`: Only this stream: `stdout`, `stderr` or `system`
- `--level <LEVEL>`: Only lines whose app says this level or a worse one (`warn`: warnings, errors and fatal), from JSON's `level`/`severity`, logfmt's `level=` or a leading `ERROR` [possible values: trace, debug, info, warn, error, fatal]
- `--where <FIELDS>`: Only lines whose fields say so, JSON's or logfmt's (`level:error user_id:42`; `key:*` there, `-key:value` not that, `req.method:POST` nested; Railway's `@attr:value`)
- `--http`: The requests instead (the proxy's access log): method, path, status, time
- `--status <STATUS>`: With `--http`: only these statuses (`500`, `5xx`, `400-499`)
- `--min-ms <MIN_MS>`: With `--http`: only requests that took at least this many milliseconds
- `--by <BY>`: With `--http`: only answers roll gave itself, for this reason (`firewall`, `rate_limit`, `wake`…; `any`: all of them)

## roll domains list

The service's hostnames: its own and its custom domains.

```text
roll domains list [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll domains add

Add a custom domain and print the DNS record it needs.

```text
roll domains add [OPTIONS] <HOSTNAME>
```

- `--www`: Its www pair too (`www.example.com` for `example.com`, or the other way round), redirecting to it, as Vercel and Render add both
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll domains claim

Take a hostname another environment holds by proving it's yours: the first run prints the TXT record to add, the next (once DNS has it) moves the domain here.

```text
roll domains claim [OPTIONS] <HOSTNAME>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll domains verify

Check a custom domain's DNS now.

```text
roll domains verify [OPTIONS] <HOSTNAME>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--provider <PROVIDER>`: The domain's DNS provider. Left out, it's the one the other flags are for [possible values: cloudflare, route53, clouddns, digitalocean]
- `--cloudflare-token <ROLL_REF>`: Cloudflare: a roll secret holding an API token (Zone:DNS:Edit on the domain's zone)
- `--digitalocean-token <ROLL_REF>`: DigitalOcean: a roll secret holding an API token (the domain scope)
- `--role-arn <ARN>`: Route 53: the role roll assumes with its issuer's token (arn:aws:iam::…:role/…)
- `--hosted-zone-id <ID>`: Route 53: the domain's hosted zone (Z…)
- `--workload-identity-provider <NAME>`: Cloud DNS: the workload identity pool's provider that trusts roll's issuer (projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>)
- `--gcp-project <PROJECT>`: Cloud DNS: the Google Cloud project the zone is in
- `--managed-zone <ZONE>`: Cloud DNS: the zone's name
- `--service-account <EMAIL>`: Cloud DNS: a service account to act as (left out, the environment's own principal in the pool writes)
- `--replace`: Delete the name's A and AAAA records (its old host) for roll's CNAME

## roll domains remove

Remove a custom domain.

```text
roll domains remove [OPTIONS] <HOSTNAME>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll domains rename

Change the environment's name on the roll domain (`<name>.<domain>`); the old one stops answering at once.

```text
roll domains rename [OPTIONS] <NAME>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll domains redirect

Make a custom domain redirect to another of the environment's hostnames (308), or serve again with `--to none`.

```text
roll domains redirect [OPTIONS] --to <TO> <HOSTNAME>
```

- `--to <TO>`
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll domains port

Send a custom domain to another of the app's ports (an admin UI on 9000), published from the next deploy; `none`: the service's own port.

```text
roll domains port [OPTIONS] <HOSTNAME> <PORT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps list

Services, with each environment's state and URL.

```text
roll apps list [OPTIONS]
```

- `-p, --project <PROJECT>`

## roll apps show

A service: settings, environments, instances.

```text
roll apps show [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps create

Make an app from a repository on roll (`--repo owner/name`), a Git URL (`--git https://github.com/owner/name`, a private one with `--git-username` and its token on stdin) or an image (`--image`).

```text
roll apps create [OPTIONS] --project <PROJECT> <NAME>
```

- `-p, --project <PROJECT>`
- `--repo <REPO>`
- `--git <GIT>`: A Git repository's URL: each new commit on its branch deploys
- `--git-username <GIT_USERNAME>`: A private Git repository's login: this username, its token on stdin
- `--branch <BRANCH>`: The branch production follows (the repo's default when not given)
- `--root <ROOT>`: A subdirectory of the repo to build
- `--image <IMAGE>`
- `--type <KIND>`: web (default), worker or cron
- `--port <PORT>`: The port the app listens on
- `--schedule <SCHEDULE>`: A cron service's schedule (five fields, in `--timezone`, else UTC)
- `--timezone <TIMEZONE>`: The zone a cron schedule's fields are in (IANA: `Europe/Budapest`); `UTC` for UTC

## roll apps set

Change a service's settings: `roll apps set --min 1 --max 5 --cpu 1 --memory 1024`. A text setting given as `none` goes back to its default.

```text
roll apps set [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--name <NAME>`: A new name (part of its URLs)
- `--repo <REPO>`: Build from this roll code repo (`owner/name`) from now on: the whole source is replaced, so a subdirectory goes with `--root` (none: the repo's root)
- `--root <ROOT>`: With `--repo`: the subdirectory to build
- `--image <IMAGE>`: Run this image from now on (its digest is pinned per deploy)
- `--upload`: Deploy what `roll up` uploads from now on
- `--builder <BUILDER>`: `auto` (detect; a Dockerfile wins), `dockerfile`, or `buildpacks` (Cloud Native Buildpacks: the builder image's buildpacks detect and build it) [possible values: auto, dockerfile, buildpacks]
- `--dockerfile <DOCKERFILE>`: The Dockerfile's path in the tree
- `--builder-image <BUILDER_IMAGE>`: `--builder buildpacks`' builder image (`none`: Heroku's heroku/builder:24, pinned)
- `--run-image <RUN_IMAGE>`: The image a buildpacks build runs on (`none`: the builder's run image, or another builder's own image)
- `--stage <STAGE>`: A multi-stage Dockerfile's stage to build (`--target`); `none`: its last
- `--install <INSTALL>`: The install command, over the detected one
- `--build-command <BUILD_COMMAND>`: The build command, over the detected one
- `--output <DIR>`: Where a static build's files are (`dist`, `out`, `public`): served as a static site; `none` goes back to detecting it
- `--build-start <BUILD_START>`: The start command baked into the image at the build (`--start` runs over it, no rebuild)
- `--min <MIN>`
- `--max <MAX>`
- `--cpu <CPU>`
- `--memory <MEMORY>`
- `--port <PORT>`
- `--start <START>`
- `--pre-deploy <PRE_DEPLOY>`: Run once per deploy before the switch (a migration); a failure stops the deploy
- `--teardown <TEARDOWN>`: A preview environment's teardown command, run once before it's deleted (`none` clears it)
- `--preview-seed <PREVIEW_SEED>`: A preview environment's seed, run once after its first deploy goes live (`none` clears it)
- `--release-after <RELEASE_AFTER>`: Another service of the project this one goes live after: a push's deploy waits for the leader's release of the same push (`none` clears it)
- `--release-wait <RELEASE_WAIT>`: How long such a deploy waits for its leader, in seconds (60–21600; `0` the default, 1800)
- `--health <HEALTH>`: The path checked at each deploy and every 10 s while running; `none`: the port accepting
- `--health-timeout <SECONDS>`: How long a new instance has to pass its health check at a deploy
- `--health-every <SECONDS>`: Seconds between two health checks while running (2–300; 0: the default, 10)
- `--health-failures <N>`: Failed health checks in a row that replace an instance (1–10; 0: the default, 3)
- `--health-command <COMMAND>`: A worker's health check: a shell command in its instance, healthy on exit 0; `none` removes it
- `--alert-memory <PERCENT>`: Alert when an instance's memory stays at this share of its limit for five minutes (0 off)
- `--alert-errors <PERCENT>`: Alert when 5xx answers reach this share of five minutes' requests (0 off)
- `--alert-p95 <MS>`: Alert when p95 latency is at least this in three of five minutes (0 off)
- `--alert-log <TEXT>`: Alert when its output holds this text (any case) `--alert-log-count` times in five minutes; `none` turns it off
- `--alert-log-count <ALERT_LOG_COUNT>`: With `--alert-log`: how many times (default 10)
- `--alert-cpu <PERCENT>`: Alert when each instance's CPU stays at this share of its vCPU for five minutes (0 off)
- `--alert-metric <RULE>`: An alert on one of its own gauges, `name>100` or `name<1`, with ` for 5m` (1–5, default 3) and ` sum` after it; repeat for more, `none` clears them
- `--alert-anomaly <on|off>`: `on`: alert when traffic drops or errors or p95 rise against the same hour over the last four weeks; `off`
- `--schedule <SCHEDULE>`
- `--timezone <TIMEZONE>`: The zone a cron schedule's fields are in (IANA: `Europe/Budapest`)
- `--type <TYPE>`: `web`, `worker` or `cron`
- `--concurrency <CONCURRENCY>`: Requests one instance takes at once before another starts
- `--suspend-after <SECONDS>`: Idle seconds before an instance is suspended (0: never)
- `--sleep-after <SECONDS>`: Idle seconds before it's stopped
- `--timeout <SECONDS>`: A cron run's limit (default 3600); a web service's request limit to its answer's head (default 300; unanswered by then is a 504)
- `--retries <RETRIES>`: A cron service's failed run is tried again this many times (0–5), after a backoff
- `--watch <WATCH>`: Deploy a push only when it touches these paths (comma-separated, gitignore-style); `none`: every push
- `--packages <PACKAGES>`: System packages the generated Dockerfile installs (comma-separated: `ffmpeg,chromium`; apt, or apk on Alpine); `none`: no more
- `--build-timeout <SECONDS>`: The longest its build may take, in seconds (60–21600, held to the node's own limit); `none`: the node's
- `--build-size <SIZE>`: Its builder: `small` (2 vCPU, 4 GiB; the default), `medium` (4, 8 GiB) or `large` (8, 16 GiB), its minutes metered by size on the fleet's builders [possible values: small, medium, large]
- `--submodules <SUBMODULES>`: Submodules fetched into the tree (`true`), or left out (`false`): a Git URL service's, or a roll code repo's [possible values: true, false]
- `--submodule-repos <REPOS>`: The private roll code repos a roll code repo's submodules may come from (`acme/lib,acme/ui`; `none` clears it)
- `--lfs <LFS>`: A Git URL service's Git LFS objects fetched in place of their pointers (`true`) [possible values: true, false]
- `--otel <OTEL>`: The language's OpenTelemetry agent in its image (Node, Python), started while its traces are on (`true`), or none (`false`) [possible values: true, false]
- `--rollout <PERCENTS>`: A gradual rollout: the shares of requests a new deployment takes in turn (`10,50`); `none` switches at once
- `--rollout-step <SECONDS>`: How long each rollout step lasts
- `--rollout-errors <PERCENT>`: A step whose 5xx share reaches this (and beats the old deployment's) rolls back
- `--rollout-manual <ROLLOUT_MANUAL>`: Each rollout step waits for a person once it passes (`true`), or advances by itself; `roll apps rollout advance|all|abort` decides [possible values: true, false]
- `--rollout-checks <ROLLOUT_CHECKS>`: The environment's browser checks run against a new deployment's own URL before it takes any requests, and one that fails rolls it back (`true`), or not [possible values: true, false]
- `--rollout-untested <ROLLOUT_UNTESTED>`: A push nothing tested goes to a tenth of production's requests first, and is undone if it errors (`true`, the default), or switches at once (`false`) [possible values: true, false]
- `--overlap <BOOL>`: `false`: the old instances stop before the new ones start, so two never run at once (a bot, a scheduler); `true` (the default): the new ones start beside them [possible values: true, false]
- `--h2c <H2C>`: The app speaks HTTP/2 without TLS (a gRPC server): `true` or `false` [possible values: true, false]
- `--health-grpc <SERVICE>`: With `--h2c true`: its health is grpc.health.v1's check for this service (`.` for the whole server), in place of `--health`; `none` turns it off
- `--scale <STREAM:GROUP[:PER]>`: A worker follows a stream group's lag: `<stream>:<group>[:<per instance>]`, or `none`
- `--scale-queue <VHOST:QUEUE[:PER]>`: A worker follows a roll queue's depth: `<vhost>:<queue>[:<per instance>]` (the vhost a queue on the service's project), or `none`
- `--scale-redis <REDIS:KIND:NAME[:PER]>`: A worker follows a queue in a roll Redis (the Redis on the service's project): `<redis>:<list|sidekiq|bullmq|celery>:<key or queue>[:<per instance>]`, or `none`
- `--scale-due`: With `--scale-redis` and sidekiq: its scheduled and retried jobs whose time has come count too
- `--public <PUBLIC>`: Public URLs (`true`), or only the project's private network (`false`) [possible values: true, false]
- `--drain <SECONDS>`: A replaced instance's time to finish (its requests, then SIGTERM), 1–300 seconds; `0` goes back to 30
- `--cpu-target <PERCENT>`: A web service also scales on CPU: another instance while they average over this percent for a minute (10–100); `0` turns it off
- `--busy-cpu <PERCENT>`: An instance over this percent of its CPU counts as busy: it isn't put to sleep or scaled in (1–100); `0` turns it off
- `--memory-target <PERCENT>`: And on memory: another instance while they average over this percent of their memory for a minute (10–100); `0` turns it off
- `--latency-target <MS>`: And on its answers' p95: another instance while a window's p95 is over this many ms (50–60000); `0` turns it off
- `--oidc-audience <AUDIENCE>`: An audience its instances may ask roll's OIDC issuer for, at `$ROLL_OIDC_URL` (repeat for more, at most five; replaces them all; the first is the default); `none` removes them
- `--push <RULE>`: A roll stream's records POSTed to a path as they arrive (repeat for more, at most four; replaces them all): `<stream>/<topic>/<group>:<path>[,dead_letter=<topic>] [,max_attempts=N][,max_in_flight=N][,environment=<env>][,auth=oidc]`; `none` removes them.
- `--restart <RESTART>`: A worker that stops: `always` started again, `on_failure`, or `never` [possible values: always, on_failure, never]
- `--restart-tries <RESTART_TRIES>`: With `--restart on_failure`: failures in a row before it's left stopped (default 10)
- `--restart-every <HOURS>`: Replace each instance once it's this many hours old (6–168), staggered and one at a time (a slow leak never builds to a crash); `0` turns it off
- `--affinity <AFFINITY>`: A web service keeps each visitor on one instance while it's up (`true`), or not [possible values: true, false]
- `--tcp <TCP>`: Its port speaks TCP, not HTTP (`true`): a port of its own per environment [possible values: true, false]
- `--udp <UDP>`: Its port speaks UDP (`true`): a UDP port of its own per environment (one node) [possible values: true, false]
- `--rollback-on-crash <ROLLBACK_ON_CRASH>`: A deployment that crash-loops within ten minutes of going live is replaced by the one before it (`true`), or stays (`false`) [possible values: true, false]
- `--rebuild-on-base <REBUILD_ON_BASE>`: Build the same revision again, without the cache, when one of its base images moves in its registry (`true`), or only say so (`false`) [possible values: true, false]
- `--block-on <BLOCK_ON>`: Fail a deploy whose image has a known vulnerability this severe or worse, before it goes live (`critical`, `high`, `medium`, `low`); `none`: never [possible values: critical, high, medium, low, none]
- `--queue <SECONDS>`: At max instances, a request that finds every instance at its concurrency waits up to this many seconds (1–60) for one, then gets a 429; 0: it goes to the least busy
- `--alert-capacity <PERCENT>`: Alert when this share of five minutes' requests found every instance busy at max instances (0 off; default 10)
- `--alert-route <RULE>`: An alert on one route, `[METHOD] /route 5xx>=N% p95>=Nms` (a route as `roll apps routes` names it, or `/api/*`); again for more, `none` for none
- `--skew-protection <SKEW_PROTECTION>`: A page loaded before a deploy keeps its deployment for a day (`true`), or talks to what's live (`false`) [possible values: true, false]
- `--rollout-slo-burn <RATE>`: With an objective: a rollout step fails past this burn rate (default 14.4); 0: the default
- `--rollout-p95 <PERCENT>`: A rollout step fails when the new deployment's p95 is this many percent above the old one's; 0 off
- `--floor <FROM..TO=N>`: A floor by the clock, `FROM..TO=N` (`--floor 'mon 08:00..fri 18:00=3'`): at least N instances in that weekly window; again for more, `none` for none
- `--floor-timezone <ZONE>`: With `--floor`: the time zone its windows are in (`Europe/Berlin`; default UTC)
- `--set <FIELD=JSON>`: Any other run setting, as JSON: `--set 'sidecars=[{"name":"redis","image":"redis:7"}]'`, `--set queue_s=null`

## roll apps duplicate

A copy of the service in its project (Railway's Duplicate): its source, build and run settings, links and production's own variables. Sealed variables are never shown, so they're named for the copy to set; other environments, domains and a registry login stay.

```text
roll apps duplicate [OPTIONS] <NAME>
```

- `<NAME>`: The copy's name
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps use

Link this directory to a service that exists (Railway's `railway link`): `roll logs`, `roll apps …` and `roll deploy` here, and in directories under it, need no `--service`. `--clear` forgets it.

```text
roll apps use [OPTIONS] [SERVICE]
```

- `[SERVICE]`: The service: an id or a name (with `--project` when two projects have one)
- `-p, --project <PROJECT>`
- `--clear`

## roll apps delete

Delete a service: it stops, and can be restored for 48 hours (`roll apps restore`); then its environments, deployments and images are deleted for good. A deleted service's delete deletes it for good now. Asks first; `--yes` doesn't.

```text
roll apps delete [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-y, --yes`

## roll apps move

Move a service to another project of the same owner (`--to`, its name or id): refused, naming what ties it here (links, routes, roll:// references, a private network, sandboxes); its live environments redeploy there.

```text
roll apps move [OPTIONS] --to <PROJECT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--to <PROJECT>`

## roll apps transfer offer

Offer the service to another owner's project (`--to`, its id): prints the transfer's id.

```text
roll apps transfer offer [OPTIONS] --to <PROJECT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--to <PROJECT>`

## roll apps transfer accept

Accept a transfer offered to one of your projects: the service moves there stopped (every environment paused until you resume it, when it gets this project's secrets); what it had of its old owner's (links, roll:// references, logins, hooks, tokens) is dropped, a Git repository's branch is no longer followed, and its custom domains wait for their new TXT records.

```text
roll apps transfer accept [OPTIONS] <ID>
```

## roll apps transfer cancel

Cancel a transfer you offered, or decline one offered to you.

```text
roll apps transfer cancel [OPTIONS] <ID>
```

## roll apps transfer list

A project's transfers, both ways (`-p`), or a service's (`-s`).

```text
roll apps transfer list [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps restore

Restore a deleted service as it was (within 48 hours of its delete); `--list`: the deleted services, and when each goes for good.

```text
roll apps restore [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--list`

## roll apps deploys

Deployments, newest first; `--commits DEP`: what a repo deployment brings over the one live before it, newest first; `--vulnerabilities DEP`: its image's known vulnerabilities, most severe first (`--severity high`: high or worse); `--explain DEP`: why a failed deployment failed, read by the model of the repo's owner (kept; `--again` asks anew).

```text
roll apps deploys [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--commits <DEPLOYMENT>`
- `--vulnerabilities <DEPLOYMENT>`
- `--explain <DEPLOYMENT>`
- `--again`
- `--severity <SEVERITY>`: [possible values: critical, high, medium, low, unknown]
- `--sbom <DEPLOYMENT>`: A deployment's SBOM (CycloneDX JSON, from its image scan): printed, or written with `-o`
- `--source <DEPLOYMENT>`: The files a folder upload deployed (kept until the deployment is pruned)
- `--build-output <DEPLOYMENT>`: The files a static build serves
- `--path <FILE>`: With `--source` or `--build-output`: this file, not the list
- `-o, --output <FILE>`: Where `--sbom`, or a file read with `--path`, is written [alias: --out]
- `--pin <DEPLOYMENT>`: Keep a deployment from pruning, so rolling back to it stays instant
- `--unpin <DEPLOYMENT>`: Let a pinned deployment be pruned again
- `--status <STATUS>`: Only deploys in this state (`failed`, `active`, `ready`…)
- `--actor <ACTOR>`: Only deploys this person, token or commit author made
- `--search <TEXT>`: Only deploys whose message holds this, or whose commit starts with it
- `--every-env`: Every environment's deploys of the service, not one environment's

## roll apps slo

Its objective (`run.slo`) against its window: what met it, the error budget left, and whether it's burning fast.

```text
roll apps slo [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps forms

A static site's forms and what was sent: its forms, a form's submissions (`--form`), or `--delete` one.

```text
roll apps forms [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--form <FORM>`
- `--limit <LIMIT>`: With `--form`: at most this many, the newest first (1–200)
- `--delete <SUBMISSION>`: With `--form`: delete this submission

## roll apps push

Its streams pushed to it (`run.push`) as they stand: how far each group is behind, what was delivered and dead-lettered, and whether one is failing or off.

```text
roll apps push [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps pending

What the next deploy changes (Railway's staged changes): variables added, removed or changed (names, never values), run settings the live deployment doesn't run with, and the project's secrets.

```text
roll apps pending [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps open

Open the environment's address in a browser (and print it); `--print` only prints it.

```text
roll apps open [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--print`

## roll apps runs

A cron service's runs, newest first; `--now` starts one, `--logs RUN` prints one's output (`--follow` until it ends), `--cancel RUN` stops one.

```text
roll apps runs [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--now`
- `--logs <RUN>`
- `--follow`
- `--cancel <RUN>`

## roll apps regions

Where services may run here (`roll apps env <env> --region <id>` picks one).

```text
roll apps regions [OPTIONS]
```

## roll apps egress-ips

The addresses services' outbound connections leave from, for a partner's or a database's allowlist (`--json` for a script).

```text
roll apps egress-ips [OPTIONS]
```

## roll apps run

Run a one-off command in a fresh container of the live deployment, with its variables and on its network (no port, no volume): `roll apps run -- npx prisma db seed`. Its output streams here; the CLI exits with the command's exit code.

```text
roll apps run [OPTIONS] [COMMAND]...
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-i, --interactive`: A terminal to it: `roll apps run -i -- rails console`
- `--cpu <CPU>`: A console's or a job's CPUs (0.25–8; default the environment's size), Heroku's `run --size`
- `--memory <MEMORY>`: A console's or a job's memory in MB (256–16384; default the environment's size)
- `--timeout <TIMEOUT>`: The job's limit, in seconds (default 3600)
- `--tasks <TASKS>`: Run it in this many containers, each with `ROLL_TASK_INDEX` (0…) and `ROLL_TASK_COUNT`; done when all are (1–100, ten at a time)
- `--retries <RETRIES>`: Try a failed or timed-out task again this many times (0–5), each try with `ROLL_TASK_ATTEMPT`, as a cron run's retries wait
- `--parallelism <PARALLELISM>`: Tasks running at once (1–10; default ten, or fewer tasks)
- `--deployment <DEPLOYMENT>`: With `-i`: a console in another kept deployment's image (one that won't come up, to see why), as Fly's `fly console --image`

## roll apps jobs

One-off jobs (`roll apps run`), newest first; `--logs JOB` prints one's output (`--follow` until it ends), `--cancel JOB` stops one.

```text
roll apps jobs [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--logs <JOB>`
- `--follow`
- `--cancel <JOB>`
- `--schedule <NAME>`: Run a command on a schedule (Heroku Scheduler): `--schedule NAME --at "0 3 * * *" --command "node cleanup.js"` adds or replaces it; each due time is a job
- `--at <AT>`: With `--schedule`: five cron fields, or `@hourly`, `@daily` …
- `--command <COMMAND>`: With `--schedule`: the command
- `--path <PATH>`: With `--schedule`: a path of a web service to GET instead (Vercel's crons), with `Authorization: Bearer $CRON_SECRET` when it has one
- `--oidc`: With `--path`: the call carries roll's OIDC token for the service instead of `CRON_SECRET` (Cloud Scheduler's), for the app to check
- `--tz <TZ>`: With `--schedule`: its time zone (IANA; default UTC)
- `--unschedule <NAME>`: Remove a schedule by its name

## roll apps plan

What a build would detect (no build): the provider, its commands, the port and why. A directory here is read on this machine (`roll up`'s tree, before it's uploaded); `--repo` or a repo service asks roll for its tree in roll code. Default: the service's repo, else this directory.

```text
roll apps plan [OPTIONS] [DIR]
```

- `[DIR]`: A directory to read here
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--repo <REPO>`: `owner/name` in roll code
- `--root <ROOT>`: A subdirectory to build
- `--revision <REVISION>`: A commit (default: the default branch's head)
- `--dockerfile`: Print the Dockerfile it would build with

## roll apps dev

Run a command here, on this machine, with an environment's variables (`railway run`, `vercel dev`, `heroku local`): `roll apps dev web -e staging -- npm run dev`.

```text
roll apps dev [OPTIONS] [SERVICE] -- <COMMAND>...
```

- `[SERVICE]`: The service (or `--service`; default: the one this directory is linked to)
- `<COMMAND>...`: The command, after `--`
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--no-tunnels`: Leave linked services' private URLs as they are: no tunnels
- `--keep-roll-credentials`: Pass roll's own credentials (ROLL_ADMIN_TOKEN, ROLL_TOKEN and the like) on to the command; by default it gets none unless the service sets that name itself
- `--allow <NAME>`: Set this variable even though its name steers this machine's programs (repeatable; any case): you trust whoever may write the environment's variables with it

## roll apps redeploy

Run the live image again with the current variables and settings (no build, same revision): how changed variables reach a `roll up` service.

```text
roll apps redeploy [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--override`: During the environment's deploy freeze (said in the deployment and the audit log)

## roll apps promote

Deploy what another environment runs here (its image: no build), with this environment's variables: `roll apps promote --from staging` puts staging's image live in production.

```text
roll apps promote [OPTIONS] --from <FROM>
```

- `--from <FROM>`: The environment whose live deployment is promoted
- `--expect <DEPLOYMENT>`: Only this deployment (the one you tested): refused if `--from` runs another now
- `--all-services`: Every service of the project (Heroku Pipelines' promote): each one's deployment live in `--from` now, listed first, then promoted through its own call with that deployment as its `expect`; a service with nothing live there is skipped and said
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps approve

Approve a deployment waiting at ready where the environment asks for approvals (GitHub Environments' required reviewers): yours counts unless you started it, and the last one needed puts it live.

```text
roll apps approve [OPTIONS] <DEPLOYMENT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps rollback

Roll back to an earlier deployment (no build: its image runs again); with no id, the one that was live before the current one (`heroku rollback`).

```text
roll apps rollback [OPTIONS] [DEPLOYMENT]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--keep-variables`: Keep today's variables (by default they come back as they were when it was live)
- `--override`: Put a build live that never was (one held at ready) during a deploy freeze
- `--data`: Also rewind the linked roll Postgres and Redis to before the deploy that replaced it (Heroku's `pg:rollback`), with your own rights on each; what they hold now is kept as a branch or archive. The environment is in maintenance meanwhile
- `--dry-run`: With --data: list each database and the time it would go back to; change nothing
- `-y, --yes`: With --data: don't ask first (needed without a terminal)

## roll apps vars

Variables: list (masked), `--reveal`, or change with `KEY=value` and `-u KEY`.

```text
roll apps vars [OPTIONS] [SET]...
```

- `[SET]...`: KEY=value pairs to set
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-u, --unset <UNSET>`: Names to remove
- `--seal <NAME>`: Seal these (set here or already set): the app runs with them, and nothing shows them again, `--reveal` included. A sealed variable can be replaced or removed, never unsealed
- `--reveal`: Print the values (never a sealed one's)
- `--plain <NAME>`: Keep these revealable: a new variable whose name reads as a secret (`*_KEY`, `*TOKEN*`, `*PASSWORD*`, `*SECRET*`) is sealed unless it's named here (Vercel's sensitive by default)
- `--from-file <PATH>`: Set every `KEY=value` line of a `.env` file (`export`, comments and quotes as in a shell's; a quoted value may go on over several lines)
- `--runtime-only <NAME>`: Only for its instances, never a build's steps (a dependency's install script can't read it; Vercel's and Netlify's runtime scope), from the next deploy; repeatable
- `--build-too <NAME>`: Give a runtime-only variable to builds again; repeatable
- `--deploy`: Put them live now: a redeploy of the live image with the new values (Heroku's `config:set`), followed until it's live
- `--pull [<FILE>]`: Write the values to a `.env` file here (`vercel env pull`; default `.env.local`): 0600, sealed ones named and left out, said when git doesn't ignore the file
- `--move`: Move the plain ones into the service's own roll secrets folder (`/services/<id>`) as you: one change of yours there (a change request where approval is needed). A deploy you start does it too. References, files and runtime-only ones stay

## roll apps link

Link a Redis database (`redis <db>`) or a search cluster (`search <cluster>`) to an app: its connection variables go in, a cluster's with an API key of the link's own.

```text
roll apps link [OPTIONS] <KIND> <REF>
```

- `--prefix <PREFIX>`: Prefix the variables (`ORDERS` → `ORDERS_DATABASE_URL`)
- `--index <NAME>`: A search link's key only for these indices (names or patterns, repeated)
- `--access <ACCESS>`: A search link's key: `read`, or `append` (create documents on exact names)
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps unlink

Take a link out: its variables leave the next deploy.

```text
roll apps unlink [OPTIONS] <KIND> <REF>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps rotate-link

Give a link a new credential of its own (`search <cluster>`, a bucket's key; Heroku's `pg:credentials:rotate`): every environment that uses it is redeployed with it, and the old one is revoked once nothing runs with it. A redeploy that fails keeps the old one.

```text
roll apps rotate-link [OPTIONS] <KIND> <REF>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart
- `-e, --env <ENV>`: Only this environment (the others keep the old credential until their next deploy)

## roll apps cancel

Stop a queued or running deploy (the live one keeps serving).

```text
roll apps cancel [OPTIONS] <DEPLOYMENT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps registry

An image service's private registry login: `--username` with the password or token on stdin, or `--remove`. Sealed, sent only to that image's registry, never shown again.

```text
roll apps registry [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--username <USERNAME>`
- `--remove`

## roll apps git-login

A Git URL service's private repository login: `--username` with the token or app password on stdin (sealed, never shown again), or with `--secret NAME`, the project's roll secret that holds it (read at each fetch); `--remove`. Sent only to the URL's host.

```text
roll apps git-login [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--username <USERNAME>`
- `--secret <SECRET>`
- `--remove`

## roll apps sleep

Scale to zero now.

```text
roll apps sleep [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps wake

Start an instance now.

```text
roll apps wake [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps seed

Run a preview's seed (`preview_seed`) again after it failed or was cancelled: now, or after the next deploy goes live (`-e pv-…`).

```text
roll apps seed [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--follow`: Print the seed job's output to its end (Heroku's `postdeploy` output), running it again first only when it failed, was cancelled or skipped; exits as the job did

## roll apps purge

Drop roll's cached answers (on-demand revalidation): these paths (`/blog/*` for a prefix) and those tagged `--tag` (the app's `Cache-Tag` or `Surrogate-Key`), or everything.

```text
roll apps purge [OPTIONS] [PATHS]...
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--tag <TAG>`: A tag the app's answers carry (repeat for more)

## roll apps analytics

Visitors and page views from the access log (no script, no cookie): totals, top pages, referring sites and countries.

```text
roll apps analytics [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: How far back, in minutes (60–10080; default a day) [default: 1440]

## roll apps errors

Its errors, grouped from its log (stack traces joined, the same error at another line one group): how many, when last seen, and (`--sample`) the newest one whole.

```text
roll apps errors [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: [default: 1440]
- `--sample`

## roll apps app-metrics

The app's own metrics its OpenTelemetry SDK sent (its environment's Traces switch on): each series' latest point (a gauge's value, a counter's rate a second, a histogram's mean).

```text
roll apps app-metrics [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: [default: 60]

## roll apps rollout

A manual rollout waiting after its step: `advance` to the next step, `all` to every request, or `abort` back to what was live.

```text
roll apps rollout [OPTIONS] <ACTION>
```

- `<ACTION>`: [possible values: advance, all, abort]
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps vitals

How fast its pages are for real visitors (its environment's Web Vitals on, `roll apps env --vitals true`): each metric's p75 and rating, and the busiest routes'.

```text
roll apps vitals [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: How far back, in minutes (60–10080; default a day) [default: 1440]

## roll apps csp-reports

What browsers reported its pages' Content-Security-Policy blocked (its environment's CSP reports on, `roll apps env --csp-reports true`), grouped, the most frequent first.

```text
roll apps csp-reports [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: How far back, in minutes (60–10080; default a day) [default: 1440]

## roll apps traces

Recent traces the app's OpenTelemetry SDK sent once its environment's Traces switch is on (newest first; `--min-ms` keeps the slow ones); `--trace ID` prints one's spans.

```text
roll apps traces [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: [default: 60]
- `--min-ms <MIN_MS>`
- `--trace <TRACE>`

## roll apps profiles

Where its CPU or memory goes (`run.profiling` on): the merged profile's hottest frames, each one's own share and its callees' (CPU time added up, heap in use averaged over its snapshots); `--pprof FILE` writes the merged pprof for `go tool pprof`.

```text
roll apps profiles [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--type <KIND>`: cpu (CPU time) or heap (memory in use) [default: cpu] [possible values: cpu, heap]
- `--minutes <MINUTES>`: How far back, in minutes (5–10080) [default: 60]
- `--deployment <DEPLOYMENT>`: Only this deployment's profiles
- `--pprof <PPROF>`: Write the merged pprof (gzip'd) here instead

## roll apps restart

Replace the instances with fresh ones (the same deployment).

```text
roll apps restart [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--instance <INSTANCE>`: Just this instance (its name, or the number it ends with): a fresh one answers before it leaves, the others stay

## roll apps metrics

Requests, latency, CPU, memory and cold starts over the last hour.

```text
roll apps metrics [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: [default: 60]
- `--range <RANGE>`: The last `1h`, `24h` or `7d` instead of `--minutes`

## roll apps routes

Errors and latency by route over the last minutes (5–60): the access log grouped by method and route, ids folded (`/users/:id`).

```text
roll apps routes [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--minutes <MINUTES>`: [default: 60]
- `--sort <SORT>`: `requests`, `errors` (5xx) or `p95` [default: requests]

## roll apps events

The service's events, newest first (Render's Events, the dashboard's Events tab): deploys, failures, crash loops, alerts, scaling, domains, and who changed what (`--changes` for only that: settings, variables by name, domains, links).

```text
roll apps events [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--changes`: Only who changed what (the Settings tab's Audit log)
- `--before <SEQ>`: Events before this one (its `seq`): the page after the last one shown
- `--actor <ACTOR>`: The project's audit log: only this person's or token's changes, as entries name them
- `--action <ACTION>`: The project's audit log: only this kind of change (`settings`, `variables`; `drain` takes `drain.added` too)

## roll apps export

The project as roll.toml (Fly's `fly config save`): its services, the settings that differ from a new one's, and the databases they link; variables by name only. Printed, or written with `-o` (`roll up --all` makes what's missing from it).

```text
roll apps export [OPTIONS]
```

- `-p, --project <PROJECT>`: The project (default: this directory's link's)
- `-o, --output <OUTPUT>`: Write it here (refused if it exists, unless `--force`)
- `--force`

## roll apps import

Another platform's file as roll.toml's `[apps]` and `[databases]`: a Compose file, render.yaml, fly.toml, railway.json or railway.toml, Heroku's app.json (with the Procfile beside it), or a Procfile alone (a service per process), each known by its name; printed with what isn't carried over, or appended to ./roll.toml with `--write`; `roll up --all` applies it.

```text
roll apps import [OPTIONS] [FILE]
```

- `[FILE]`: The file (default: the one of those here)
- `--from <FROM>`: What it is, when its name doesn't say [possible values: compose, render, fly, railway, heroku, procfile, vercel, netlify, cloudrun]
- `--write`
- `--app <NAME>`: With `--from heroku` or `--from fly`: the running Heroku or Fly app to read, by its name
- `--service <NAME_OR_ID>`: With `--from render`: the running Render service to read, by its name or its id (`srv-…`). With `--from cloudrun`: the Cloud Run service, by its name
- `--region <REGION>`: With `--from cloudrun`: the service's region (`us-central1`)
- `--project <NAME_OR_ID>`: With `--from render` or `--from railway`: the project whose environment (`--environment`) is read, every service of it, by its name or its id. With `--from vercel`: the Vercel project, by its name or its id (`prj_…`).
- `--team <ID>`: With `--from vercel`: the team that owns the project, by its id (`team_…`) or its slug
- `--site <NAME_OR_ID>`: With `--from netlify`: the running Netlify site to read, by its name or its id
- `--target <TARGET>`: With `--from vercel` or `--from netlify`: whose variables `--vars-out` writes (`production` when none is named) [possible values: production, preview, development]
- `--environment <NAME>`: With `--project`: the environment to read (`production`). Render needs it said; Railway reads production without it, or a project token's own environment
- `--vars-out <FILE>`: With `--app`, `--site`, `--from render`, `--from railway`, `--from vercel` or `--from cloudrun`: write the variables (Heroku's config vars; a Fly process group's machine variables, never its secrets, which Fly doesn't answer; a Cloud Run service's plain ones, never its Secret Manager ones; a Render service's own and its env groups'; a Railway service's own and the shared ones it references; a Vercel project's or a Netlify site's for `--target`) to this `.env` file, which only you can read (0600), for `roll apps vars --from-file`.
- `--force`: Replace `--vars-out`'s file if it exists

## roll apps hook

The environment's deploy hook: a new secret URL that deploys it (printed once; the old one stops working), or `--remove`.

```text
roll apps hook [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--remove`

## roll apps drains

The project's log drains: list them, `--add <https url>` (prints its signing secret once; `--format otlp` for a collector's `/v1/logs`, `--format syslog` for `syslog+tls://host:port`, `--format s3` for `https://<endpoint>/<bucket>[/<prefix>]` with `--header aws-access-key-id=… --header aws-secret-access-key=…`), `--search <cluster>` (logs and each minute's metrics into a roll search cluster), `--edit <id>`, `--test <id>`, or `--remove <id>`.

```text
roll apps drains [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--add <ADD>`
- `--bucket <BUCKET>`: Add a drain into a roll storage bucket on the project (an `s3` drain with a key minted for it, revoked with it: nothing to paste in)
- `--prefix <PREFIX>`: With `--bucket`: where in it, `logs/web` (letters, digits, - _ . /)
- `--search <CLUSTER>`: Add a drain into a roll search cluster on the project: its own data stream (`logs-roll.apps-<namespace>`), ECS documents, an append-only key minted for it
- `--namespace <NAMESPACE>`: With `--search`: the data stream's namespace (a-z, 0-9, _)
- `--retention-days <RETENTION_DAYS>`: With `--search`: how long the stream keeps them (1–3650 days, default 30)
- `--metrics [<BOOL>]`: With `--search` or `--edit`: each environment's minutes (requests, latency, CPU, memory, instances) into the cluster's metrics data stream too. On for a new search drain; `--metrics false` leaves them out [possible values: true, false]
- `--format <FORMAT>`: With `--add`: how its lines go: `ndjson` (the default, signed), `otlp` (OpenTelemetry logs over OTLP/HTTP JSON) or `syslog` (RFC 5424 over TLS) [possible values: ndjson, otlp, syslog, s3]
- `--source <SOURCES>`: With `--add` or `--edit`: what it's sent, comma-separated: `runtime` (the default), `http` (a request a line), `build`, `audit` (each change people make)
- `--only-env <ONLY_ENV>`: With `--add` or `--edit`: only this environment's (repeat it for more)
- `--only-service <ONLY_SERVICE>`: With `--add` or `--edit`: only this service's (a name or id; repeat it for more)
- `--previews [<BOOL>]`: With `--add` or `--edit`: preview environments' too (left out by default) [possible values: true, false]
- `--every-env`: With `--edit`: every environment's again (its `--only-env` list cleared)
- `--every-service`: With `--edit`: every service's again (its `--only-service` list cleared)
- `--header <NAME: VALUE>`: With `--add` or `--edit`: a header it's sent with, `Name: value` (a vendor's API key; sealed, never shown again). Repeatable; with `--edit` they replace its headers
- `--edit <ID>`: Change a drain in place (its URL and secret stay)
- `--test <ID>`: Send one a test line now (not retried) and print how it answered
- `--remove <REMOVE>`

## roll apps notifications

The project's notification targets: list them, `--add <url>` (`--kind slack|discord|teams|googlechat|webhook`, a webhook's secret printed once), `--chat <install> --channel <id>` (cards with buttons in Slack or Discord, answered as the person who presses), or `--remove <id>`.

```text
roll apps notifications [OPTIONS] [me]
```

- `[me]`: `me`: what you asked of the project's email, and which of its email targets reach you [possible values: me]
- `--none`: With `me`: none of the project's email
- `--everything`: With `me`: everything its email targets send you again
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--chat <INSTALL>`: One of roll code's chat installs (`chi_…`, the agents settings' Integrations) to post the project's events through, as cards with Approve, Put live, Next step and Roll back where a person can act.
- `--channel <ID>`: With `--chat`: the channel's id there (Slack: `C…`; Discord: its number)
- `--add <ADD>`: A webhook's, Slack's or Discord's URL; PagerDuty's integration key or Opsgenie's API key for those kinds (read from stdin when it's `-`, so it stays out of the shell's history)
- `--kind <KIND>`: `webhook`, `slack`, `discord`, `pagerduty` or `opsgenie` [default: webhook]
- `--region <REGION>`: With `--kind pagerduty` or `opsgenie`: its region, `us` (the default) or `eu`
- `--events <EVENTS>`: With `--add` or `--edit`: what it's sent, comma-separated (`deploy.failed,deploy.active`; default for a new one: what needs someone). A resolved alert goes to whoever gets the alert
- `--only-env <ONLY_ENV>`: With `--add` or `--edit`: only this environment's events (repeat it for more)
- `--only-service <ONLY_SERVICE>`: With `--add` or `--edit`: only this service's events (a name or id; repeat it for more)
- `--previews [<BOOL>]`: With `--add` or `--edit`: preview environments' events too (left out by default) [possible values: true, false]
- `--every-env`: With `--edit`: every environment's again (its `--only-env` list cleared)
- `--every-service`: With `--edit`: every service's again (its `--only-service` list cleared)
- `--edit <ID>`: Change a target in place (its events and filters; given ones replace, the rest stay): its URL and secret stay
- `--remove <REMOVE>`
- `--test <ID>`: Send one a test event now (not retried) and print how it answered
- `--deliveries <ID>`: A target's latest deliveries, newest first: what was sent, how it answered, the tries
- `--redeliver <DELIVERY>`: With `--deliveries ID`: send that delivery's event again, from its first try (a delivered or failed one; not an on-call page resolved since)
- `--email`: Email the project's people (each at their own account's address): its owner by default (a project's first service adds that once, so it's for one removed before), or whoever `--to` names
- `--to <WHO>`: With `--email` or `--edit` (an email target's): who of the project it mails, looked up at each send: `owner`, `admins` (and owners), `members` (everyone with a role) or `author` (who started the deploy, when roll knows their account) [possible values: owner, admins, members, author]
- `--escalate-after <MIN>`: With `--add`, `--email` or `--edit`: an alert it was sent that's still open and not acknowledged this many minutes on (5–1440) goes to `--escalate-to`, once
- `--escalate-to <ID>`: With `--escalate-after`: the project's target it escalates to (its id)
- `--no-escalate`: With `--edit`: escalate nowhere any more

## roll apps alerts

The project's open alerts, newest first (who acknowledged each); `--ack ID` acknowledges one, so it isn't escalated (it stays open until it clears). `--closed`: its history, the alerts that closed (kept 30 days), with how long each lasted; `--all`: both.

```text
roll apps alerts [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--ack <ID>`
- `--closed`: The alerts that closed, newest first, instead of the open ones
- `--all`: Open and closed ones together
- `--before <SEQ>`: The next page: alerts older than this one (the `seq` the page before ended at)
- `--limit <LIMIT>`: At most this many (1–100)

## roll apps checks

The environment's uptime and browser checks as they stand. `--screenshot NAME`: a browser check's last failure as the page looked (a PNG); `--trace NAME`: its Playwright trace (a zip for `npx playwright show-trace`). Both are binary: written to `--out`, or piped.

```text
roll apps checks [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--screenshot <CHECK>`
- `--trace <CHECK>`
- `-o, --out <FILE>`

## roll apps status-page

The project's status page: shown (its address and incidents); made or changed (`--title`, `--item SERVICE/ENV/check:NAME` or `…/heartbeat:NAME`: every check and heartbeat without one); taken down (`--delete`).

```text
roll apps status-page [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--title <TITLE>`
- `--item <SERVICE/ENV/check:NAME>`
- `--delete`
- `--incident <TITLE>`
- `--update <ID>`
- `--state <STATE>`: [possible values: investigating, identified, monitoring, maintenance, resolved]
- `--text <TEXT>`: What it says (public: the page and its feed show it)
- `--starts <STARTS>`: A scheduled maintenance's start (RFC 3339, `2026-12-01T02:00:00Z`): shown ahead, and roll begins and ends it
- `--ends <ENDS>`
- `--domain <HOST>`: Put the page on a domain of its own (status.acme.dev): prints the DNS record to add
- `--verify-domain`: Check its own domain's DNS now
- `--remove-domain`

## roll apps image

A deployment's image on this machine (`fly auth docker`'s): `roll apps image dep_… | docker load`, or `-o image.tar`. Its layers can hold what the build had: reveal.

```text
roll apps image [OPTIONS] <DEPLOYMENT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-o, --output <FILE>`

## roll apps silence

Quiet an environment's alerts for a while (Cloud Monitoring's snooze): `--for 2h --reason "db migration"`, `--alert check.down` (repeated) for some kinds only; alone, the open ones; `--end sil_…` ends one early. Events are still kept, and resolves still go out.

```text
roll apps silence [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--for <DURATION>`: How long (`30m`, `2h`, `1d`; at most 30 days, a repeating one's a year)
- `--reason <REASON>`
- `--alert <KIND>`
- `--every <WINDOW>`: A weekly window it's quiet in: `"sat 02:00-sat 04:00"` (repeat it for more)
- `--timezone <TIMEZONE>`: The windows' time zone (IANA; default UTC)
- `--end <ID>`

## roll apps limits

The project's spend limits this month: show them, or set `--alert` and `--hard` (dollars; `0` removes one). At the hard limit its services stop until it's raised.

```text
roll apps limits [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--alert <ALERT>`
- `--hard <HARD>`

## roll apps advice

What the environment's last week says to change (right-sizing, the dashboard's Usage advice): memory near its limit, CPU at its ceiling, requests turned away, idle floors.

```text
roll apps advice [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps quote

What a service run so would cost at most, before it's made (`POST /v1/apps/quote`).

```text
roll apps quote [OPTIONS]
```

- `--cpu <CPU>`: vCPU (0.25–8)
- `--memory <MEMORY>`: Memory in MB (256–16384)
- `--min <MIN>`: Instances always running (0 sleeps when idle)
- `--max <MAX>`

## roll apps provenance

A deployment's signed SLSA provenance (what built its image, from what): the statement, or with `--json` the DSSE envelope to check with `cosign verify-blob-attestation`.

```text
roll apps provenance [OPTIONS] <DEPLOYMENT>
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps usage

This month's use and what it costs.

```text
roll apps usage [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--days <DAYS>`: [default: 30]
- `--by-service`: The service's whole project this month (or `--month YYYY-MM`), by service and environment, most costly first, with this month's projection
- `--month <YYYY-MM>`

## roll apps env

Make or change an environment (`--branch` deploys on pushes to it; `--variables-from` starts a new one with another's variables).

```text
roll apps env [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `--all-services`: Every service of the project gets it (each through its own call, each answered): one environment for the whole project, as Railway's are
- `--branch <BRANCH>`
- `--no-branch`: Stop deploying on pushes
- `--variables-from <VARIABLES_FROM>`
- `--data <MODE>`: Data of its own (`branch`, a new environment's default): a branch of each database it links, in place of the databases themselves; `none` shares production's (the branches are deleted), which needs reveal on production and a fresh sign-in [possible values: branch, none]
- `--wait-for-ci <WAIT_FOR_CI>`: Deploy a push only once its commit's checks pass (`true`), or at once (`false`) [possible values: true, false]
- `--run <FIELD=VALUE>`: This environment's own size or scale over the service's, `field=value` (`min_instances`, `max_instances`, `cpu`, `memory_mb`, `concurrency`, `suspend_after_s`, `sleep_after_s`); `field=` goes back to the service's. Repeatable
- `--region <REGION>`: Where it runs, one of `roll apps regions` (`--region ""` goes back to the service's)
- `--follow-tag <FOLLOW_TAG>`: An image service: deploy when its tag points at a new image (`true`), or not [possible values: true, false]
- `--deploy-tags <PATTERN>`: A Git URL service: deploy the repository's new tags that match (`v*`) from its hook, each once (`none` stops it)
- `--redeploy-on-secrets <REDEPLOY_ON_SECRETS>`: Redeploy (the same image, the new values) when the project's secrets change (`true`), or not [possible values: true, false]
- `--vitals <VITALS>`: Measure its pages' Web Vitals in visitors' browsers (`true`: roll adds a small script to its HTML pages), or not [possible values: true, false]
- `--csp-reports <CSP_REPORTS>`: Collect its pages' Content-Security-Policy reports (`true`: its answers name roll's `/__roll/csp`, and a policy that reports nowhere reports there), or not [possible values: true, false]
- `--hsts <HSTS>`: Its Strict-Transport-Security over HTTPS: `off`, `default` (two years), or a max-age in seconds with `,subdomains` and `,preload` (`31536000,subdomains,preload`)
- `--egress <EGRESS>`: What its code may reach, from its next deploy: `roll` (roll's products, the project's services and the `--egress-host`s, nothing else) or `open` [possible values: roll, open]
- `--egress-host <HOST>`: With `--egress roll`: a host outside roll it may still reach on 443 and 80 (`api.stripe.com`, or `*.sentry.io` for its subdomains). Repeatable; the list replaces the one it has
- `--private`: Only visitors with its link get in (a new link, printed once; the old one stops)
- `--open`: Anyone with its URL gets in again
- `--signed-in`: Only people signed in to roll who can open its project get in (sent to roll to sign in, then back); its link, if it has one, stops
- `--sso <PROVIDER:ALLOW>`: Only people GitHub or Google vouches for get in, whether roll's or not: `github:@acme.com,org:acme` or `google:@acme.com,ada@x.com` (a domain, an email, a GitHub organisation)
- `--maintenance [<NOTE>]`: Maintenance: its public names answer roll's page (with this note, if given) and nothing wakes
- `--serve`: End maintenance
- `--pause`: Pause it (Render's Suspend): its instances stop and nothing runs, wakes, deploys or is scheduled (a worker or cron service too) until `--resume`
- `--resume`
- `--resume-deploys`: Resume deploys held by a person or after a rollback (pushes, hooks and tag moves put live again)
- `--hold`: Hold deploys: pushes, hooks and tag moves build to `ready` (a web service) and wait for a person to put one live (`roll apps rollback <deployment> --keep-variables`)
- `--allow-ip <CIDR>`: Only this network gets in through its public URLs (`a.b.c.d/n`, an IPv6 `/n`, an address). Repeatable; the list replaces the one it has
- `--allow-any`: Anyone gets in again
- `--rate-limit <N[:BURST]>`: Each client's requests a minute through its public URLs, `N` or `N:BURST`
- `--no-rate-limit`: No limit per client
- `--firewall <RULE>`: A firewall rule, in order (the first match decides): `deny /admin/*`, `deny method=DELETE,PUT`, `allow /admin/health`, `deny ip=203.0.113.0/24`, `deny header=X-Bot`, `deny cookie=beta:1`, `deny query=debug`, `deny bots=ai,spoofed` (roll's lists: ai, search, preview, tools, verified, spoofed), `log attacks=sqli,xss` (roll's patterns: scanners, traversal, sqli, xss, rce), `deny ua=BadBot` (ua= last).
- `--no-firewall`: No firewall rules
- `--header <[!][/PATH] NAME: VALUE>`: A header its answers carry, `[!][/path] Name: value` (`!`: over the app's own; no path: every answer), repeatable; the list replaces the environment's
- `--no-headers`: Its answers carry no headers of the environment's own again
- `--route <PATH=SERVICE>`: A path another service of the project answers, `/api/*=api` (a prefix ends in `*`; that service's environment of the same name), repeatable; the list replaces the environment's
- `--no-routes`: No routes to other services
- `--redirects <FILE>`: Its own redirects, from a file of `_redirects` lines (`/old /new 308`, `/blog/* /posts/:splat`), on any kind of service; the file replaces the environment's
- `--no-redirects`: No redirects of its own
- `--error-page <HTML_FILE>`: Its own page (an HTML file, at most 64 KiB) for the 502, 503 and 504 visitors get while the app can't answer or wake (Heroku's error page)
- `--maintenance-page <HTML_FILE>`: Its own page for while it's in maintenance
- `--roll-pages`: Back to roll's pages
- `--freeze [<REASON>]`: A deploy freeze, on until lifted (a reason optional): pushes and hooks build without going live; a person's deploy needs `--override`. `--set 'freeze={…}'` for windows
- `--unfreeze`: Lift its deploy freeze
- `--rotate-config`: A new `ROLL_CONFIG_URL` token (a leaked address): the old one reads until a deploy made after it is live
- `--set <FIELD=JSON>`: Any setting the environment takes, as JSON: `--set 'mirror={"environment":"staging","percent":5}'`, `--set 'pause_schedule={"windows":[{"from":"fri 19:00","to":"mon 07:00"}]}'`, `--set 'heartbeats=[{"name":"backup","every_s":86400}]'`, `--set checks=null`

## roll apps env-diff

How this environment differs from another (Railway's environment sync): variables missing, extra or with another value (never a value), and settings; `--sync` makes it the other's (every variable that can be copied, every setting).

```text
roll apps env-diff [OPTIONS] --from <FROM>
```

- `--from <FROM>`: The environment to compare with
- `--sync`
- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]

## roll apps env-delete

Tear an environment down (asks first; `--yes` doesn't).

```text
roll apps env-delete [OPTIONS]
```

- `-s, --service <SERVICE>`: The service: an id (`svc_…`) or a name (default: the one this directory is linked to)
- `-p, --project <PROJECT>`: The workspace project, to tell services of the same name apart (and for new services)
- `-e, --env <ENV>`: The environment [default: production]
- `-y, --yes`
