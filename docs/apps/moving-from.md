# Moving to roll apps from another platform

This guide moves an app to roll apps from Heroku, Railway, Render, Fly.io, Vercel, Netlify or Cloud Run. For each
platform it says what `roll apps import` reads from the platform's files, how the variables and
the domains move, which of the platform's own variables to replace, and what has no equivalent
yet.

The rules behind each step are in the reference, [roll apps](README.md): ["A project in one
file"](README.md#a-project-in-one-file) for `roll.toml` and
["From another platform"](README.md#from-another-platform) for the converters.

## Before you start

1. Install the CLI and log in. See [Getting started with roll apps](getting-started.md), "Before
   you start".
2. Open a checkout of the app's repository. Every command below runs there.
3. Sign in to the old platform's own CLI the way you already do. rolld never reads the old
   platform: you export from it on your machine. For every platform, the `roll` CLI can also
   read what runs there with your token for that platform, which stays on your machine. See
   ["From the running app"](#from-the-running-app) for Heroku, ["From the running
   project"](#from-the-running-project) for Railway, ["From the running
   app"](#from-the-running-app-1) for Fly.io, ["From the running
   service"](#from-the-running-service) for Render, ["From the running
   project"](#from-the-running-project-1) for Vercel, ["From the running
   site"](#from-the-running-site) for Netlify and ["From the running Cloud Run
   service"](#from-the-running-cloud-run-service) for Cloud Run.

Every move has the same five parts:

1. **The services.** `roll apps import` turns the platform's file into `roll.toml` entries, and
   `roll up --all` makes them. See ["Move the services"](#move-the-services).
2. **The variables.** You export them to a `.env` file and set them with
   `roll apps vars --from-file`. See ["Move the variables"](#move-the-variables).
3. **The data.** `roll apps data copy` copies the old Postgres database into the roll one. See
   ["Move the data"](#move-the-data).
4. **The domains.** You add each hostname to its roll service and change its DNS records. See
   ["Move a domain"](#move-a-domain).
5. **The platform's own variables.** Code that reads `HEROKU_APP_NAME` or `VERCEL_URL` reads a
   `ROLL_*` variable instead. Each platform's section has the table.

Each import reads a file or what runs. `roll apps import` moves no data. A database or a volume
that the import declares is new and empty. Move a Postgres database's rows with
`roll apps data copy`, a Redis database's keys with the same command, and a volume's files with
`roll apps cp`, before you change the DNS records. See ["Move the data"](#move-the-data).

## Move the services

Print what the import makes of the platform's file. Nothing is written:

```sh
roll apps import
```

`roll apps import` knows each file by its name: `render.yaml`, `fly.toml`, `railway.json` or
`railway.toml`, `app.json` (with the `Procfile` beside it), a `Procfile` alone, and a Compose
file. If two of them are here, name the one to read: `roll apps import fly.toml`. For a file with
another name, add `--from render`, `fly`, `railway`, `heroku`, `procfile` or `compose`.

The command prints the `roll.toml` text. The lines that start with `#` say what the import did
not carry over. Read them: each one is a setting to make by hand.

Then write the entries to `./roll.toml`, check the plan, and apply it:

```sh
roll apps import --write
roll up --all --dry-run
roll up --all
```

`roll up --all` makes the databases, makes the services with their links and variables, uploads
each service's folder, and deploys. Run it again after a change: it only does what changed, and
it never deletes anything.

A Dockerfile that downloads with `ADD <url>` (often `tini`) fails its build: replace the line with
`RUN curl -fsSLo <file> <url>`. See ["Fetched by the build"](README.md#builds).

## Move the variables

Export one environment's variables to a `.env` file, then set them on the service:

```sh
roll apps vars --from-file old.env -s web
rm old.env
```

- Take out the old platform's own variables first (`HEROKU_*`, `RAILWAY_*`, `RENDER_*`, `FLY_*`,
  `VERCEL_*`, and Netlify's `URL`, `DEPLOY_URL`, `CONTEXT`). They describe the old platform.
- Take out `PORT`. roll sets it, and your app must listen on `0.0.0.0` at `$PORT`.
- Take out `DATABASE_URL` and `REDIS_URL` if the service links a roll database: the link sets
  them.
- A new variable whose name reads as a secret (`*_KEY`, `*TOKEN*`, `*PASSWORD*`, `*SECRET*`) is
  sealed. `--plain NAME` keeps one readable.
- Add `-e staging` to set another environment's variables, and `--deploy` to put them live at
  once.

Values that several services share belong in the project's roll secrets instead. Every service of
the project gets them. See [Getting started with roll secrets](../secrets/getting-started.md).

## Move the data

`roll apps data copy` copies the old Postgres database into the roll database that a service
links. It runs `pg_dump` and `psql` in a container beside the service, in one transaction: a copy
that fails changes nothing, and you can run it again. The rules are in the reference, ["Moving a
database's data in"](README.md#moving-a-databases-data-in).

1. Deploy the service that links the database first (`roll up --all`). The copy runs on its
   network, into the database it links.
2. Stop writes to the old database: put the old app in maintenance mode, or scale it to zero. The
   copy reads one snapshot, and rows written after it starts are not copied.
3. Give the old database's URL on stdin, never as an argument, and copy:

   ```sh
   heroku config:get DATABASE_URL -a old-app | roll apps data copy -s api --from-url
   ```

   `--from-url` keeps the URL as the sealed variable `OLD_DATABASE_URL` of the environment, then
   copies from it. If the variable is there already, name it instead:
   `roll apps data copy -s api --from-var OLD_DATABASE_URL`.
4. Read the output. Each table prints its rows as it lands, and the last line has the totals:

   ```text
   public.users: 48211 rows
   public.orders: 864793 rows
   copied 12 tables, 913004 rows in 41.7 s
   ```

5. Remove the variable, so the old database's password is not part of the next deploy:

   ```sh
   roll apps vars -u OLD_DATABASE_URL -s api
   ```

- The URL must be one that the internet can reach. Each platform's section says where it is.
- Extensions are not copied from the dump. roll makes the ones the old database uses before the
  copy, and refuses the copy by name if roll Postgres does not have one (exit code 69): drop that
  extension on the old database, or the columns that use it, and copy again.
- The copied tables and functions are owned by the database's owner role (`roll_owner`), not by a
  superuser. The service's `DATABASE_URL` can change them.
- Use the database's direct URL. `pg_dump` does not work through a pooler in transaction mode
  (PgBouncer, a `-pooler` host).
- The roll database must be empty. `--into-existing` copies into one that has tables. If the dump
  makes a name that is already there, the copy fails and changes nothing.

### Move a large database with minutes of downtime

A copy reads one snapshot, so the old app takes no writes while it runs. For a large database,
let the roll database follow the old one instead, and stop writes only for the cutover. The old
database's `wal_level` must be `logical`; each platform's section says whether it can be. The
rules are in the reference, ["Following the source until a
cutover"](README.md#following-the-source-until-a-cutover).

1. Copy and keep following. The old app keeps running:

   ```sh
   heroku config:get DATABASE_URL -a old-app | roll apps data copy -s api --from-url --follow
   ```

   The last line names the copy (`job_…`) and says that the roll database follows the old one.
   A copy that the old database can't follow is refused with what to change (exit code 71).
2. Check how far behind it is:

   ```sh
   roll apps data copy -s api --status job_…
   ```

3. Stop writes to the old database: put the old app in maintenance mode, or scale it to zero.
   If the roll service already serves the traffic, the cutover does this for you.
4. Cut over. Each step prints its outcome:

   ```sh
   roll apps data copy -s api --cutover job_…
   ```

   The cutover puts the roll environment in maintenance, waits until the roll database has every
   change, sets its sequences, drops the subscription and the old database's replication slot,
   redeploys the service with the roll database's `DATABASE_URL`, and lifts maintenance.
5. Remove `OLD_DATABASE_URL`, as after a copy.

To stop following without a cutover, run `roll apps data copy -s api --cancel job_…`. A follow
that nobody cuts over ends by itself after 7 days, with a warning a day before. Until it ends,
the old database keeps its write-ahead log for the replication slot.
- Add `-e staging` to copy into another environment's database.

### A Redis database's keys

`roll apps data copy` with a `redis://` or `rediss://` URL copies every key of the old Redis into
the roll Redis that a service links: each key with `DUMP` and `RESTORE`, with what is left of its
time to live. Sidekiq's scheduled and retry jobs are keys too, so they move with it. The rules
are in the reference, ["A Redis' keys"](README.md#a-redis-keys).

1. Deploy the service that links the Redis database first (`roll up --all`).
2. Stop the old app's workers and writers. The copy is not one snapshot: a key that changes while
   it runs may be copied before or after the change.
3. Give the old Redis' URL on stdin, and copy:

   ```sh
   heroku config:get REDIS_URL -a old-app | roll apps data copy -s worker --from-url --from-var OLD_REDIS_URL
   ```

4. Read the output. A line every two seconds says how many keys are in, and the last line has
   the totals:

   ```text
   48000 of 120000 keys
   120000 of 120000 keys
   copied 120000 keys (812.4 MiB) in 41.7 s
   ```

5. Remove the variable: `roll apps vars -u OLD_REDIS_URL -s worker`.

- The roll Redis must be empty. `--into-existing` copies into one that has keys, and keeps the
  keys it has as they are.
- A copy that fails keeps the keys it copied. Run it again with `--into-existing` to copy the
  rest.
- Where each platform has the URL:
  - **Heroku Redis**: the `REDIS_URL` config var. Heroku Redis signs its own TLS certificates: add
    `?ssl_cert_reqs=none` to its `rediss://` URL.
  - **Upstash** (Vercel KV too): the `rediss://` URL on the database's page, under "Connect".
  - **Render Key Value**: the "External Key Value URL". Allow your IP list to reach it from
    anywhere (`0.0.0.0/0`) while the copy runs, then remove that entry.
- A Redis Cluster's keys are on several primaries: copy from each one in turn, with
  `--into-existing` after the first.

### A volume's files

A volume that the import declares (`run.volume`) is new and empty, and roll has no command that
takes a volume's files in whole. Copy them as a tar through an instance of the service:

1. Deploy the service (`roll up --all`), so an instance mounts the volume.
2. Stop writes on the old platform, and make a tar of the files there. On Fly.io, for a volume
   at `/data`:

   ```sh
   fly ssh console -C "tar -cf /tmp/data.tar -C /data ."
   fly ssh sftp get /tmp/data.tar
   ```

3. Put the tar on the volume. `roll apps cp` copies up to 100 MiB at a time: split a bigger tar
   (`split -b 100M data.tar data.tar.`) and copy each part.

   ```sh
   roll apps cp data.tar :/data/ -s web
   ```

4. Open a shell in the instance, unpack the tar, and remove it:

   ```sh
   roll apps ssh -s web
   tar -xf /data/data.tar -C /data && rm /data/data.tar
   ```

## Move a domain

1. Add the hostname to the roll service:

   ```sh
   roll domains add www.example.com -s web
   ```

2. At your DNS provider, add the TXT record that the command prints. Then change the hostname's
   CNAME from the old platform's target to the target that the command prints.
3. Check the domain now, without waiting for roll's next check:

   ```sh
   roll domains verify www.example.com -s web
   ```

4. When `roll domains list -s web` shows the hostname as `active`, remove the domain from the old
   platform.

If the hostname still has A or AAAA records for the old host and your DNS is at Cloudflare,
Route 53, Cloud DNS or DigitalOcean, `roll domains verify` can write roll's records and delete
the old ones with `--replace`. Run `roll domains verify --help` for each provider's flags.

`roll domains claim` is for a hostname that another roll environment already holds, for example
one that a teammate added to a trial project. If `roll domains add` answers that the hostname is
taken, run:

```sh
roll domains claim www.example.com -s web
```

The first run prints a TXT record. Add it, then run the same command again: the domain moves to
this service. A claim never takes a hostname from the old platform. Only the DNS change does
that.

## What roll sets

roll sets these variables in every instance. The platform tables below point at them.

| Variable | Value |
| --- | --- |
| `PORT` | the port to listen on |
| `WEB_CONCURRENCY` | the number of app server workers for the instance's size |
| `ROLL_SERVICE`, `ROLL_SERVICE_ID` | the service's name and its id |
| `ROLL_PROJECT` | the project's id |
| `ROLL_ENVIRONMENT` | the environment's name: `production`, `staging`, a preview's |
| `ROLL_DEPLOYMENT` | the deployment's id |
| `ROLL_INSTANCE` | the instance's name, as log lines give it |
| `ROLL_PUBLIC_URL` | the environment's roll URL, with its scheme (`https://…`) |
| `ROLL_PRIVATE_HOST` | the service's name on the project's private network (`<service>.<environment>.internal`) |
| `ROLL_GIT_COMMIT`, `ROLL_GIT_BRANCH` | a repo or Git URL service only: the deployment's commit, and the branch that the environment follows |
| `ROLL_GIT_URL` | a Git URL service only: the repository's URL |

`ROLL_PUBLIC_URL` is always the roll URL, never a custom domain. A service that `roll up` uploads
has no `ROLL_GIT_COMMIT`. See ["Secrets and environments"](README.md#secrets-and-environments).

## Heroku

`roll apps import` reads `app.json` and the `Procfile` beside it. With no `app.json`, it reads the
`Procfile` alone. To read the running app instead, with its dyno sizes, add-ons, domains and
config vars, see ["From the running app"](#from-the-running-app).

The database's URL for ["Move the data"](#move-the-data) is the app's `DATABASE_URL` config var:
`heroku config:get DATABASE_URL -a <app>`. Heroku Postgres doesn't replicate to a server outside
Heroku, so `--follow` is refused: copy once, with the old app in maintenance.

| In Heroku | In roll.toml |
| --- | --- |
| each `Procfile` process | a service: `web` is a web service, every other process a worker, each with its command as `start` |
| the `Procfile`'s `release:` | the web service's `run.pre_deploy`, which runs before each deploy goes live |
| `app.json`'s `name` | the services' names: `<name>-web`, `<name>-worker`. With one process, the service is `<name>`. With no name, each service has its process's name |
| `formation.<process>.quantity` | `run.min_instances` |
| `env` | variables. `generator: secret` becomes a value that roll generates, and a required variable with no value is asked for when the service is made |
| the `heroku-postgresql` add-on | a roll Postgres database, linked from every service |
| the `heroku-redis` and `rediscloud` add-ons | a roll Redis database, linked from every service |

For example, `roll apps import` reads this `Procfile`:

```
web: gunicorn app:app
worker: celery -A app worker
release: python manage.py migrate
```

and prints:

```toml
[apps.web]
root = "."
start = "gunicorn app:app"
type = "web"

[apps.web.run]
pre_deploy = "python manage.py migrate"

[apps.worker]
root = "."
start = "celery -A app worker"
type = "worker"
```

`scripts.postdeploy` (a review app's seed) becomes the web service's `run.preview_seed`: it
runs once in each preview after its first deploy. Not carried over, and said in a note: any
other add-on (set its variables yourself). When `app.json` names `buildpacks`, a note names them and roll
detects the build. If it can't, set `build.builder = "buildpacks"` to build with Cloud Native
Buildpacks (Heroku's own builder). A classic buildpack that the builder doesn't have isn't run.

Keep the `Aptfile` of Heroku's apt buildpack in the repo: a build installs its packages, and
the plan's notes name them (`packages from Aptfile: ffmpeg`). Packages set in `roll.toml` `[app]`
`packages` are installed too, and its pin of a package wins. Two kinds of line are not carried
over, and a note gives their line numbers:

- A `.deb` by URL. roll installs packages by name.
- A `:repo:` line. roll adds no apt repository.

For either, use a Dockerfile. See ["Builds"](README.md#builds).

Without `roll.toml`, a first deploy of a folder with a `Procfile` runs one process per service,
and the plan names the others. See ["A Procfile's other
processes"](README.md#a-procfiles-other-processes).

### From the running app

`roll apps import --from heroku --app <app>` reads the app that runs on Heroku instead of its
files. It reads what the files do not say: the dyno sizes, how many dynos run, the add-ons that
are attached, and the domains.

The `roll` CLI calls Heroku's Platform API from your machine. Your Heroku token is sent to
`api.heroku.com` only. It never reaches rolld, and it is never printed.

1. Give the CLI a Heroku token. It reads `HEROKU_API_KEY`. If that is not set, it reads the login
   that `heroku login` writes to your netrc file, so after `heroku login` there is nothing to do.
   To set one yourself:

   ```sh
   export HEROKU_API_KEY=$(heroku auth:token)
   ```

   For a token that can only read, make a scoped authorization and use its token instead:

   ```sh
   heroku authorizations:create --scope read-protected
   ```

   The `read-protected` scope reads an app with its config vars and changes nothing. The `read`
   scope is enough if you do not use `--vars-out`.

2. Print what the import makes of the app. Nothing is written, and the config vars are not read:

   ```sh
   roll apps import --from heroku --app <app>
   ```

3. Write the entries to `./roll.toml` and the config vars to a file:

   ```sh
   roll apps import --from heroku --app <app> --write --vars-out old.env
   ```

   `old.env` is a new file that only you can read (mode 0600). If the file exists, the command
   stops before it asks Heroku anything. `--force` replaces the file.

4. Set the variables on each service, as the command's last lines show, then delete the file:

   ```sh
   roll apps vars --from-file old.env -s <app>-web
   rm old.env
   ```

| On Heroku | In roll.toml |
| --- | --- |
| each process type of the formation | a service, named as for `app.json`: `<app>-web`, `<app>-worker`, or `<app>` when there is one. Its command is `start` |
| the `release` process type, or the `release:` line of the `Procfile` in this folder | the web service's `run.pre_deploy` |
| a process type's quantity | `run.min_instances`, and `run.max_instances` when it is over 3. An Eco dyno sleeps when idle, so its service keeps no instance |
| a process type's dyno size | `run.memory_mb` and `run.cpu`, from the table below |
| the `heroku-postgresql` add-on | a roll Postgres database, `db`, linked from every service |
| the `heroku-redis` and `rediscloud` add-ons | a roll Redis database, `redis`, linked from every service |

| Dyno size | `run.memory_mb` | `run.cpu` |
| --- | --- | --- |
| Eco, Basic, Standard-1X | 512 | 0.5 |
| Standard-2X, Private-S, Shield-S | 1024 | 1 |
| Performance-M, Private-M, Shield-M | 2560 | 2 |
| Performance-L, Private-L, Shield-L | 14336 | 8 |
| Performance-L-RAM, Performance-XL, Performance-2XL, and their Private and Shield sizes | 16384 | 4, 8, 8 |
| a Fir size, `dyno-<n>c-<m>gb` | `<m>` GB | `<n>` |

A roll instance has at most 16384 MB and 8 vCPU. A larger dyno gets the most, and a note says
so. A size that roll does not know gets a new service's size, and a note names it.

Not carried over, and said in a note:

- **Any other add-on.** Set its variables yourself, from an account of your own with its
  provider.
- **A second add-on of one kind.** Declare a second `[databases.<name>]` and link it.
- **Each custom domain.** The note has the `roll domains add` command for it. See ["Move a
  domain"](#move-a-domain).
- **The region.** For an app on a buildpack stack, a note names its buildpacks and roll
  detects the build. If it can't, set `build.builder = "buildpacks"` (Heroku's own builder). An
  app on the `container` stack builds its Dockerfile.
- **The release that runs.** The note names its version and its commit, so that you can deploy
  the same commit. There is no note if the latest release is not the one that runs.
- **A process type that is scaled to 0.** It is declared. Take it out of `roll.toml` to leave it
  stopped.

The config vars never go in `roll.toml` and are never printed. `--vars-out` leaves these out of
the file, and a note names each one:

- **An add-on's variables**, for example `DATABASE_URL`, `REDIS_URL` and `PAPERTRAIL_API_TOKEN`.
  A roll database's link sets its own. Another add-on's credentials stop working when the add-on
  is removed.
- **Heroku's own variables**: `PORT` and every `HEROKU_*`. The note has the `ROLL_*` variable to
  read instead, from the table below.

A `DATABASE_URL` that you set yourself, for a database that is not an add-on, stays in the file.
So does the variable of an add-on that another app owns and this app only attaches: the import
reads this app's own add-ons. Take it out if the service links a roll database instead.

If Heroku refuses the token, the command says what to check:

| Heroku answers | Check |
| --- | --- |
| 401 | the token: `heroku auth:token` prints a current one |
| 403 | that your account has access to the app, and that a scoped authorization has `read` (`read-protected` for `--vars-out`) |
| 404 | the app's name (`heroku apps` lists them), and the account that the token is for |

### The variables by hand

Without `--vars-out`, export the variables yourself:

```sh
heroku config --shell -a <app> > old.env
```

Then take out the add-ons' variables and Heroku's own, as ["Move the
variables"](#move-the-variables) says.

Replace Heroku's own variables:

| Heroku | roll |
| --- | --- |
| `HEROKU_APP_NAME` | `ROLL_SERVICE` |
| `HEROKU_APP_ID` | `ROLL_SERVICE_ID` |
| `HEROKU_APP_DEFAULT_DOMAIN_NAME` | `ROLL_PUBLIC_URL` (a URL with its scheme, not a hostname) |
| `DYNO` | `ROLL_INSTANCE` |
| `HEROKU_SLUG_COMMIT`, `HEROKU_BUILD_COMMIT` | `ROLL_GIT_COMMIT` |
| `HEROKU_RELEASE_VERSION` | `ROLL_DEPLOYMENT` (an id, not a counter like `v42`) |
| `HEROKU_RELEASE_CREATED_AT` | none |
| `HEROKU_BRANCH` | `ROLL_GIT_BRANCH` |
| `HEROKU_PR_NUMBER` | none |
| `PORT`, `WEB_CONCURRENCY` | the same names |
| `DATABASE_URL`, `REDIS_URL` | the same names, set by the link |

Then switch over:

| Heroku | roll |
| --- | --- |
| `git push heroku main` | `roll up`, or a repo service that deploys on each landing |
| `heroku config:set K=v` | `roll apps vars K=v --deploy` |
| `heroku ps:scale web=2` | `roll apps set --min 2` |
| `heroku run <command>`, `heroku run bash` | `roll apps run -- <command>`, `roll apps run -i` |
| `heroku logs --tail` | `roll logs -f` |
| `heroku rollback` | `roll apps rollback` |
| `heroku local` | `roll apps dev -- <command>` |
| `heroku pipelines:promote` | `roll apps promote --from staging` |
| `heroku container:push` | `roll deploy --local-image <image>` |
| Heroku Scheduler | a service of type `cron` with a `schedule` |

No equivalent yet: add-ons other than Postgres and Redis, and classic buildpacks. Builds use
Cloud Native Buildpacks with `--builder buildpacks`.

## Railway

`roll apps import` reads `railway.json` or `railway.toml`. Railway's file describes one service,
so the import makes one service and names it `web`. Rename it in `roll.toml` if the project has
more than one.

The database's URL for ["Move the data"](#move-the-data) is the Postgres service's
`DATABASE_PUBLIC_URL` variable. Its `DATABASE_URL` names a host that only answers inside Railway.
Railway's Postgres is a container you control: for `--follow`, run `ALTER SYSTEM SET wal_level =
logical` as `postgres` and restart the Postgres service.

| In `railway.json` | In roll.toml |
| --- | --- |
| `deploy.startCommand` | `start` |
| `deploy.preDeployCommand` | `run.pre_deploy` (several commands joined with `&&`) |
| `deploy.healthcheckPath` | `run.health_path` |
| `deploy.numReplicas` | `run.min_instances` |
| `deploy.sleepApplication: true` | `run.min_instances = 0` |
| `deploy.cronSchedule` | a service of type `cron` with that `schedule` |
| `deploy.restartPolicyType` | `run.restart` |

Not carried over, and said in a note: `build.buildCommand`. roll detects the build, and `build`
in `roll.toml` `[app]` sets one.

A build also reads the file of Railway's builder at the service's root: `railpack.json`
(Railpack) or `nixpacks.toml` (Nixpacks). You don't import it. Keep it in the repo, and run
`roll apps plan .` to see what a build takes from it: each value is a note that names its file,
such as `start from railpack.json: node dist/index.js`.

| In `railpack.json` | In `nixpacks.toml` | In roll |
| --- | --- | --- |
| `steps.install.commands` | `[phases.install] cmds` | the install command |
| `steps.build.commands` | `[phases.build] cmds` | the build command |
| `deploy.startCommand` | `[start] cmd` | the start command |
| `buildAptPackages`, `deploy.aptPackages` | `[phases.<name>] aptPkgs` | system packages |
| `provider` | `providers` | the provider that builds the repo, when more than one could |

What you set in `roll.toml` `[app]` or in the service's settings wins over the file, and the file
wins over what roll detects. With both files, `railpack.json` wins. A file that doesn't parse
is a note, and the build goes on without it.

Not carried over, and said in a note:

- **Variables** (`[variables]` in `nixpacks.toml`; `variables` of a step or of `deploy` in
  `railpack.json`): the note names them. roll never puts them in the image. Add the ones the app
  needs with `roll apps vars KEY=value`.
- **Nix packages** (`nixPkgs`, `nixLibs`): roll has no Nix. Name the apt packages that hold
  them in `packages`.
- **Tool versions** (`packages` in `railpack.json`): roll takes a runtime's version from the
  repo's own files, such as `.nvmrc` or `.python-version`.
- **Other phases and steps**: roll runs an install command, then a build command. Put the
  commands of any other phase in the build command.
- **Everything else**, such as caches, base images, `paths` and a step's `inputs`.

See ["Builds"](README.md#builds) for the rules.

Railway keeps a project's other services, its databases and its variables outside the file, so
the import can't see them there. Read them from the running project instead, as the next section
does, or declare each service and database in `roll.toml` by hand. See ["A project in one
file"](README.md#a-project-in-one-file).

### From the running project

`roll apps import --from railway` reads the project that runs on Railway instead of
`railway.json`. It reads what the file leaves out: every service of one environment, the
databases, the volumes, the domains, and the variables with their references.

The `roll` CLI calls Railway's public API from your machine. Your Railway token is sent to
`backboard.railway.com` only. It never reaches rolld, and it is never printed.

1. Make a token in Railway's dashboard and give it to the CLI. The CLI reads the token from one
   of these two variables only:

   - An account token or a workspace token, from **Account Settings**, then **Tokens**:

     ```sh
     export RAILWAY_API_TOKEN=<token>
     ```

   - A project token, from the project's **Settings**, then **Tokens**. It reads one environment
     of one project and nothing else:

     ```sh
     export RAILWAY_TOKEN=<token>
     ```

   If both are set, the CLI uses `RAILWAY_TOKEN`, as Railway's own CLI does. An account token
   reads and changes everything that your account can. The import only reads. Delete the token
   on the same page when the move is done.

2. Print what the import makes of the project. Nothing is written:

   ```sh
   roll apps import --from railway --project <project>
   ```

   `--project` takes the project's name or its id. If two projects have the name, the command
   lists both with their ids and stops: name the id instead. The command reads the `production`
   environment. Add `--environment <name>` to read another. With a project token, the command
   reads the token's own environment.

3. Write the entries to `./roll.toml` and the variables to a file:

   ```sh
   roll apps import --from railway --project <project> --write --vars-out old.env
   ```

   `old.env` is a new file that only you can read (mode 0600). If the file exists, the command
   stops. `--force` replaces the file. For several services, each one gets a file of its own,
   with the service's name before the extension: `old.api.env` and `old.jobs.env`.

4. Set the variables on each service, as the command's last lines show, then delete the files:

   ```sh
   roll apps vars --from-file old.api.env -s api
   rm old.api.env
   ```

| On Railway | In roll.toml |
| --- | --- |
| a service with a cron schedule | a service of type `cron` with its `schedule` |
| a service with a domain or a health check, or one that another service's variable references | a web service. Without a domain, it has `run.public = false` |
| any other service | a worker. A note says how to make it a private web service instead |
| the root directory | `root` |
| an image as the source | `image` |
| the start command | `start` |
| a Dockerfile path other than `Dockerfile` | `build.dockerfile` |
| the pre-deploy command | `run.pre_deploy` (several commands joined with `&&`) |
| the health check path and its timeout | `run.health_path` and `run.health_timeout_s` |
| a domain's target port | `port` |
| the replicas | `run.min_instances`, and `run.max_instances` when there are more than 3. A service with a volume keeps one instance. A service that sleeps when idle keeps no instance |
| a worker's restart policy | `run.restart`, and `run.restart_tries` for `on_failure` |
| the draining time, when it is not 30 seconds | `run.drain_s` |
| the volume | `run.volume`, with the same mount path and its size in GB, rounded up |
| a Postgres or Redis service that a variable of a service reads | a roll Postgres or Redis database with the service's name, linked from that service |
| a MongoDB service that a variable of a service reads | an app with `template = "mongodb"` and the service's name, linked from that service: its link sets `MONGODB_URL`, and `MONGO_URL`, `MONGOHOST`, `MONGOPORT`, `MONGOUSER` and `MONGOPASSWORD` read it |
| a RabbitMQ service that a variable of a service reads | an app with `template = "rabbitmq"` and the service's name, linked from that service: its link sets `AMQP_URL`, and `RABBITMQ_URL`, `RABBITMQ_PRIVATE_URL`, `RABBITMQ_DEFAULT_USER`, `RABBITMQ_DEFAULT_PASS` and the like read it and its parts |

Railway has one kind of service, and a database is a service that runs a database's image. The
import reads a service as a database when its image is `postgres`, `postgres-ssl`, `postgis`,
`pgvector`, `timescaledb`, `redis`, `valkey`, `mysql`, `mariadb`, `mongo` or `rabbitmq`. The import never
asks for a database service's own variables.

A volume is new and empty. The files on Railway's volume do not move: copy them over before you
change the DNS records. One instance writes a volume, so a service with a volume gets
`run.min_instances = 1`: one instance that is always on, as on Railway. A service that sleeps
when idle on Railway keeps no instance. A volume over 500 GB becomes a volume of 500 GB, and the note says so. A roll database is
new and empty too: move a Postgres database's rows with `pg_dump` and `pg_restore`, and a
MongoDB database's documents with `mongodump` and `mongorestore`. A RabbitMQ broker's messages
don't move: drain its queues, then load its definitions with `rabbitmqctl import_definitions`.

Not carried over, and said in a note:

- **The build command.** roll detects the build, and `build` in `roll.toml` `[app]` sets one.
- **Each custom domain.** The note has the `roll domains add` command for it. See ["Move a
  domain"](#move-a-domain).
- **A `railway.app` domain.** The name is Railway's and does not move. The service gets a roll
  URL, and `roll domains add` gives it a name of yours.
- **A MySQL service.** Keep it where it is, or declare an app with `template = "mysql"` and set
  the variables that read it.
- **A Postgres or Redis service that no variable reads.** Declare a `[databases.<name>]` for it
  if a service needs it.
- **Watch paths, a `railway.json` in the repository, the region, and a restart policy of
  `never` on a web service.**
- **Services from more than one repository.** `root` is a folder of this checkout. Run `roll up`
  for each service in its own repository's checkout.

The variables never go in `roll.toml` and are never printed. The import reads them unrendered,
so it sees each reference as you wrote it, and only `--vars-out` writes them. A service's file
has these:

- **A plain value**, as it is.
- **A shared variable** (`${{ shared.KEY }}`), as its value. A note names each shared variable
  and the services that reference it. To keep one copy instead, put the value in the project's
  roll secrets: every service of the project gets it. See [Getting started with roll
  secrets](../secrets/getting-started.md).
- **A reference that roll has a counterpart for**, written as roll's. A note names each one that
  changed:

  | On Railway | In the file |
  | --- | --- |
  | `${{ Postgres.DATABASE_URL }}` under another name, such as `PRISMA_URL` | `${{ DATABASE_URL }}`, which the link to the roll database sets |
  | `${{ Postgres.PGHOST }}`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE` | the variable of the same name that the link sets |
  | `${{ Postgres.POSTGRES_USER }}`, `POSTGRES_PASSWORD`, `POSTGRES_DB` | `${{ PGUSER }}`, `${{ PGPASSWORD }}`, `${{ PGDATABASE }}` |
  | `${{ Redis.REDIS_URL }}` | `${{ REDIS_URL }}` |
  | `${{ api.KEY }}`, `${{ api.PORT }}` | the same, with the service's name as it is in `roll.toml` |
  | `${{ api.RAILWAY_PRIVATE_DOMAIN }}` | `${{ api.ROLL_PRIVATE_HOST }}` |
  | `${{ KEY }}` | the same |
  | `${{ RAILWAY_SERVICE_NAME }}`, and each other variable of Railway's that the table below gives a `ROLL_*` name with the same meaning | that `ROLL_*` name |

`--vars-out` leaves these out of the file, and a note names each one:

- **A variable that the link sets under the same name**, such as
  `DATABASE_URL=${{ Postgres.DATABASE_URL }}`.
- **A reference that roll has nothing for**: a database's public URL
  (`DATABASE_PUBLIC_URL`), a Redis service's host, port or password, a service's public domain
  (`RAILWAY_PUBLIC_DOMAIN` is a hostname and `ROLL_PUBLIC_URL` is a URL), a MySQL service,
  and a service that the environment does not have. The note says what to set by hand.
- **A variable of a service that links two Postgres databases or two Redis databases.** Each
  link's variables take the database's name as a prefix. Set the variable by hand.
- **A value that holds a Railway database's private address as text**, such as
  `postgres://…@postgres.railway.internal:5432/railway`. The roll database's link sets the URL.
- **Railway's own variables**: `PORT` and every `RAILWAY_*`. The note has the `ROLL_*` variable
  to read instead, from the table below.

Railway's API does not answer the value of a sealed variable. Set each sealed variable by hand:
it is missing from the file, or its value there is not the real one.

If Railway refuses the token, the command says what to check:

| Railway answers | Check |
| --- | --- |
| Not Authorized, 401 or 403 | the token, and what it reads: a workspace token reads its workspace's projects only, and a project token reads its own environment only |
| not found | the project's name or id, and the workspace that the token's account is in |
| 400, or a query that it does not take | your `roll` version: Railway's API changed after it was built |

### The variables by hand

Without `--vars-out`, export the variables of one service with Railway's CLI:

```sh
railway variables --kv > old.env
```

`railway variables` prints each value as Railway renders it, so a reference is already filled
in with the old platform's value. Write the references again: `${{ api.PORT }}` reads another
service's variable in roll too. Replace a reference to a Railway database
(`${{ Postgres.DATABASE_URL }}`) with a link to a roll database.

### Railway's own variables

Replace Railway's own variables:

| Railway | roll |
| --- | --- |
| `RAILWAY_PUBLIC_DOMAIN` | `ROLL_PUBLIC_URL` (a URL with its scheme, not a hostname) |
| `RAILWAY_PRIVATE_DOMAIN` | `ROLL_PRIVATE_HOST` |
| `RAILWAY_ENVIRONMENT`, `RAILWAY_ENVIRONMENT_NAME` | `ROLL_ENVIRONMENT` |
| `RAILWAY_SERVICE_NAME` | `ROLL_SERVICE` |
| `RAILWAY_SERVICE_ID` | `ROLL_SERVICE_ID` |
| `RAILWAY_PROJECT_ID` | `ROLL_PROJECT` |
| `RAILWAY_PROJECT_NAME` | none |
| `RAILWAY_DEPLOYMENT_ID` | `ROLL_DEPLOYMENT` |
| `RAILWAY_REPLICA_ID` | `ROLL_INSTANCE` |
| `RAILWAY_REPLICA_REGION` | none: roll runs in one region |
| `RAILWAY_GIT_COMMIT_SHA` | `ROLL_GIT_COMMIT` |
| `RAILWAY_GIT_BRANCH` | `ROLL_GIT_BRANCH` |
| `RAILWAY_GIT_AUTHOR`, `RAILWAY_GIT_COMMIT_MESSAGE` | none |

Then switch over:

| Railway | roll |
| --- | --- |
| `railway up` | `roll up` |
| `railway link` | `roll apps use <service>` |
| `railway run <command>` | `roll apps dev -- <command>` |
| `railway variables` | `roll apps vars` |
| `railway logs` | `roll logs` |

No equivalent yet: a choice of region.

## Render

`roll apps import` reads `render.yaml`, the Blueprint.

The database's URL for ["Move the data"](#move-the-data) is the "External Database URL" on the
database's page. The internal one only answers inside Render. Render sets the database's
`wal_level`, not you: if the copy refuses `--follow` for it, copy once.

| In `render.yaml` | In roll.toml |
| --- | --- |
| a `web` service | a web service |
| a `pserv` service | a web service with `run.public = false` |
| a `worker` service | a worker |
| a `cron` service | a service of type `cron` with its `schedule` |
| a `redis` or `keyvalue` service | a roll Redis database |
| each of `databases` | a roll Postgres database |
| `rootDir` | `root` |
| `image.url` | `image` |
| `startCommand`, `dockerCommand` | `start` |
| `preDeployCommand` | `run.pre_deploy` |
| `healthCheckPath` | `run.health_path` |
| `numInstances` | `run.min_instances` |
| an `envVars` entry with `value` | a variable |
| `generateValue: true` | a value that roll generates |
| `sync: false` | a value that roll asks for when the service is made |
| `fromDatabase`, or `fromService` that names a Redis service | a link to that database, which sets its URL |
| `disk` | `run.volume`, with its `mountPath` and its `sizeGB` (10 when it is not set), and `run.min_instances = 1`. The volume is new and empty: see ["A volume's files"](#a-volumes-files) |

Not carried over, and said in a note:

- `buildCommand`. roll detects the build, and `build` in `roll.toml` `[app]` sets one.
- An environment group (`fromGroup`). Put shared values in the project's roll secrets.
- `fromService` that names another app. Link the service, and its URL is set.
- `domains`, `scaling`, `autoDeploy` and `buildFilter`. Set each in the service's settings.

### From the running service

`roll apps import --from render` reads the services that run on Render instead of `render.yaml`.
It reads what a Blueprint leaves to the dashboard: the instance type, the disk, the custom
domains, and the variables with their env groups.

The `roll` CLI calls Render's API from your machine. Your Render API key is sent to
`api.render.com` only. It never reaches rolld, and it is never printed.

1. Make an API key in Render's dashboard, under **Account Settings**, then **API Keys**. Give it
   to the CLI in `RENDER_API_KEY`. The CLI reads the key from there only:

   ```sh
   export RENDER_API_KEY=<key>
   ```

   A Render API key reads and changes everything that your account can. The import only reads.
   Revoke the key on the same page when the move is done.

2. Choose what to read. Render has no single app: a workspace has projects, a project has
   environments, and the services are in them.

   - One service, by its name or its id (`srv-…`, the last part of its dashboard URL):

     ```sh
     roll apps import --from render --service <name>
     ```

   - Every service of one environment of a project:

     ```sh
     roll apps import --from render --project <project> --environment production
     ```

   The command prints what the import makes of them. Nothing is written. If two services have
   the name, the command lists both with their ids and stops: name the id instead. `--project`
   and `--environment` take an id too (`prj-…`, `evm-…`).

3. Write the entries to `./roll.toml` and the variables to a file:

   ```sh
   roll apps import --from render --service <name> --write --vars-out old.env
   ```

   `old.env` is a new file that only you can read (mode 0600). If the file exists, the command
   stops. `--force` replaces the file. For several services, each one gets a file of its own,
   with the service's name before the extension: `old.api.env` and `old.jobs.env`.

4. Set the variables on each service, as the command's last lines show, then delete the files:

   ```sh
   roll apps vars --from-file old.env -s <name>
   rm old.env
   ```

| On Render | In roll.toml |
| --- | --- |
| a web service | a web service |
| a private service | a web service with `run.public = false` |
| a background worker | a worker |
| a cron job | a service of type `cron` with its `schedule` |
| a static site | a web service. A note has its build command and its publish directory |
| the root directory | `root` |
| an image-backed service's image | `image` |
| the start command, or the Docker command | `start` |
| a Dockerfile path other than `./Dockerfile` | `build.dockerfile` |
| the pre-deploy command | `run.pre_deploy` |
| the health check path | `run.health_path` |
| the instance type | `run.memory_mb` and `run.cpu`, from the table below |
| the instance count | `run.min_instances`, and `run.max_instances` when it is over 3. A Free instance sleeps when idle, so its service keeps no instance |
| autoscaling | `run.min_instances` and `run.max_instances`, and for a web service `run.cpu_target` and `run.memory_target` |
| the disk | `run.volume`, with the same mount path and size, and `run.min_instances = 1` |
| the shutdown delay, when it is not 30 seconds | `run.drain_s` |
| a Postgres or Key Value instance that a variable of the service connects to | a roll Postgres or Redis database with the instance's name, linked from that service |
| a variable that holds a linked database's URL or host under a name of your own | a variable that refers to the link's: `${{ DATABASE_URL }}`, `${{ PGHOST }}` or `${{ REDIS_URL }}` |

| Instance type | `run.memory_mb` | `run.cpu` |
| --- | --- | --- |
| Free | 512 | 0.25 |
| Starter | 512 | 0.5 |
| Starter Plus | 1024 | 1 |
| Standard | 2048 | 1 |
| Standard Plus | 3072 | 1.5 |
| Pro | 4096 | 2 |
| Pro Plus | 8192 | 4 |
| Pro Max | 16384 | 4 |
| Pro Ultra | 16384 | 8 |
| a sized type, `<n>c-<m>g` | `<m>` GB | `<n>` |

A roll instance has at most 16384 MB and 8 vCPU. A larger instance type gets the most, and a
note says so. A type that roll does not know, such as a custom one, gets a new service's size,
and a note names it.

A volume is new and empty. The files on Render's disk do not move: copy them over before you
change the DNS records. One instance writes a volume, and a service with a disk is always on
Render, so it gets `run.min_instances = 1` (a Free one keeps no instance). A disk over 500 GB
becomes a volume of 500 GB, and the note says so.

A link in `roll.toml` sets `DATABASE_URL` (with `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD` and
`PGDATABASE`) or `REDIS_URL`, so a service links one database of a kind: the one its own
`DATABASE_URL` or `REDIS_URL` connects to, or else the first one its variables name. If a service
uses two Postgres instances, the second is declared and not linked. A note has the command that
links it with a prefix once `roll up` has made it, for example
`roll apps link postgres <id> --prefix ANALYTICS -s api`, which sets `ANALYTICS_DATABASE_URL`.
A Postgres link takes the database's id, which `roll db list` shows. A Redis link takes its name. The same happens when the service's `DATABASE_URL` is not a Render
database: a link would not replace it.

Not carried over, and said in a note:

- **The build command.** roll detects the build, and `build` in `roll.toml` `[app]` sets one.
- **Each custom domain.** The note has the `roll domains add` command for it. A name and its
  `www` pair are one command, with `--www`. See ["Move a domain"](#move-a-domain).
- **A secret file.** Keep it as a file: `roll apps vars --as-file NAME=/etc/secrets/<file>`. The
  import reads its name and never its content.
- **A Postgres or Key Value instance of the environment that no variable connects to.** Declare a
  `[databases.<name>]` for it if a service needs it.
- **A registry credential, a build filter, an IP allow list and the region.**
- **A suspended service.** It is declared. Take it out of `roll.toml` to leave it stopped.
- **Services from more than one repository.** `root` is a folder of this checkout. Run `roll up`
  for each service in its own repository's checkout.
- **A list that may be cut off.** Render pages its lists with cursors. If it answers 100 items
  with no cursor, the import cannot tell whether more follow, and a note names the list. Check it
  against Render's dashboard.

The import stops if Render fails to answer a list. It never reads a failed list as empty.

The variables never go in `roll.toml` and are never printed. The import reads them to find the
databases that each service uses. Only `--vars-out` writes them. A service's file has its own
variables and the variables of each env group that is linked to it. Where a name is set twice,
the service's own value wins, and a note names the variable.

An env group that several services share goes into the file of each one. To keep one copy
instead, put those values in the project's roll secrets: every service of the project gets them.
See [Getting started with roll secrets](../secrets/getting-started.md).

`--vars-out` leaves these out of the file, and a note names each one:

- **A variable that names a Render database.** A variable whose value names a Render Postgres or
  Key Value instance of the workspace, as a connection string or as a host, is left out of the
  file, because its value points at Render. What replaces it depends on its name:
  - Under a name that the link sets (`DATABASE_URL`, `PGHOST`, `REDIS_URL`), the link sets it.
  - Under another name, such as `CELERY_BROKER_URL` or `DB_HOST`, `roll.toml` gives the variable a
    reference to the link's: `${{ REDIS_URL }}`, `${{ DATABASE_URL }}` or `${{ PGHOST }}`. A
    reference is the whole URL or host. If your value had a path or options of its own, such as
    a Redis database number, set the variable by hand.
  - In any other form, such as a JDBC URL or a host with a port, nothing sets it. The note names
    the variable. Set it with `roll apps vars`.

  The password, user and database name are not recognised if they are variables of their own.
  Take them out by hand. A note names the ones called `PGUSER`, `PGPASSWORD` and the like, which
  would replace what the link sets.
- **Render's own variables**: `PORT` and every `RENDER_*`. The note has the `ROLL_*` variable to
  read instead, from the table below.

If Render refuses the key, the command says what to check:

| Render answers | Check |
| --- | --- |
| 401 | the key: **Account Settings**, then **API Keys** lists the keys and makes a new one |
| 403 | that the key's account is a member of the workspace that owns the service |
| 404 | the id, and the workspace that the key's account is in |

### The variables by hand

Without `--vars-out`, copy each service's values from its **Environment** page in Render's
dashboard into a `.env` file. For a secret file, keep the variable as a file:
`roll apps vars --as-file NAME=/etc/secrets/key.json`.

Replace Render's own variables:

| Render | roll |
| --- | --- |
| `RENDER_EXTERNAL_URL` | `ROLL_PUBLIC_URL` |
| `RENDER_EXTERNAL_HOSTNAME` | the host in `ROLL_PUBLIC_URL` |
| `RENDER_SERVICE_NAME` | `ROLL_SERVICE` |
| `RENDER_SERVICE_ID` | `ROLL_SERVICE_ID` |
| `RENDER_INSTANCE_ID` | `ROLL_INSTANCE` |
| `RENDER_GIT_COMMIT` | `ROLL_GIT_COMMIT` |
| `RENDER_GIT_BRANCH` | `ROLL_GIT_BRANCH` |
| `RENDER_GIT_REPO_SLUG` | none. A Git URL service has `ROLL_GIT_URL` |
| `RENDER_SERVICE_TYPE` | none |
| `IS_PULL_REQUEST` | none. A preview has its own `ROLL_ENVIRONMENT` |
| `RENDER` | none. `ROLL_SERVICE` is set in every roll instance |

No equivalent yet: a choice of region.

## Fly.io

`roll apps import` reads `fly.toml`.

For ["Move the data"](#move-the-data), the database needs an address that the internet can
reach. A Fly Postgres app answers on its private network only, unless you gave it a public
address. A Fly Postgres app is a server you run: for `--follow`, run `ALTER SYSTEM SET wal_level =
logical` as `postgres` and restart its machines.

| In `fly.toml` | In roll.toml |
| --- | --- |
| `app` | the service's name, when the file has one process |
| each of `[processes]` | a service named `<app>-<process>`, with its command as `start`. The processes that `[http_service]` names are web services, and the others are workers |
| `[build] image` | `image` |
| `[env]` | variables |
| `[http_service] internal_port` | `port` |
| `[http_service] min_machines_running` | `run.min_instances` |
| `[deploy] release_command` | `run.pre_deploy` |
| `[[vm]] memory`, `cpus` | `run.memory_mb`, `run.cpu` |
| `[metrics]` | `run.metrics`: roll scrapes that port and path |
| `[mounts]` | `run.volume` of each process that the mount names (every process when it names none), with the `destination` as its mount path and `initial_size` in GB, rounded up (1 when it is not set). The volume is new and empty: see ["A volume's files"](#a-volumes-files) |

Not carried over, and said in a note: a second mount of a process (a service has one volume),
`[[statics]]` (a static site is a service of its own) and `[checks]` (set `run.health_path`).

### From the running app

`roll apps import --from fly --app <name>` reads the app that runs on Fly.io instead of
`fly.toml`. It reads the machines, their volumes, the certificates and the secrets' names
through Fly's Machines API.

The `roll` CLI calls Fly's API from your machine. Your Fly token is sent to `api.machines.dev`
only. It never reaches rolld, and it is never printed.

1. Make a token that only reads, and give it to the CLI in `FLY_API_TOKEN`. The CLI reads the
   token from there only:

   ```sh
   export FLY_API_TOKEN="$(fly tokens create readonly)"
   ```

   Revoke the token when the move is done (`fly tokens revoke`).

2. Print what the import makes of the app. Nothing is written:

   ```sh
   roll apps import --from fly --app <name>
   ```

   Run it in the app's checkout. If `fly.toml` is there, its `[deploy] release_command` becomes
   the web service's `run.pre_deploy`: Fly runs it in a machine that is gone afterwards, so the
   API does not say it.

3. Write the entries to `./roll.toml` and the machines' variables to a file:

   ```sh
   roll apps import --from fly --app <name> --write --vars-out old.env
   ```

   `old.env` is a new file that only you can read (mode 0600), as Render's is. For several
   process groups, each service gets a file of its own: `old.<app>-app.env` and
   `old.<app>-worker.env`.

4. Add the secrets. Fly never returns a secret's value, so the file holds only the machines'
   variables (`[env]`). A note names each secret: add its value to the file from where you keep
   it, or read it from a running machine with `fly ssh console -C printenv`. Then set the
   variables on each service and delete the files:

   ```sh
   roll apps vars --from-file old.env -s <name>
   rm old.env
   ```

| On Fly.io | In roll.toml |
| --- | --- |
| a process group | a service: `<app>` for one group, `<app>-<group>` for several. A group whose machines answer on a port is a web service, and the others are workers |
| a group of scheduled machines (`hourly`, `daily`, `weekly`, `monthly`) | a service of type `cron`, with the schedule at the start of the hour, day, week or month, in UTC |
| the machines' command (`init.cmd`) | `start` |
| an image that Fly did not build | `image`. An image in Fly's registry (`registry.fly.io`) is built again from the checkout |
| the internal port of the service that answers HTTP | `port`. A TCP service sets `run.tcp`, and a UDP one `run.udp` |
| an HTTP check with a path | `run.health_path`, and its interval as `run.health_every_s` |
| the machines' CPUs and memory | `run.cpu` and `run.memory_mb`, from the largest machine of the group |
| the machine count | `run.min_instances`, and `run.max_instances` when it is over 3 |
| autostop with `min_machines_running` | `run.min_instances` from `min_machines_running`, and `run.max_instances` from the machine count |
| a mount | `run.volume`, at the mount's path, with the volume's size. A service with a volume keeps one instance |
| `metrics` | `run.metrics` |
| a worker's restart policy | `run.restart`, and `max_retries` as `run.restart_tries` |
| a stop timeout | `run.drain_s`, when it is not 30 seconds |

On Fly, each machine of a group has a volume of its own. A roll service has one volume, which one
instance writes, and a note says so. The volume is new and empty: see ["A volume's
files"](#a-volumes-files).

Not carried over, and said in a note:

- **The regions.** A note gives each group's machines per region. A roll service runs in one.
- **Each certificate.** The note has the `roll domains add` command for its hostname. See ["Move
  a domain"](#move-a-domain).
- **The secrets.** One note names them. If `DATABASE_URL` is a secret that a Fly Postgres attach
  set, link a roll Postgres database instead, and move its rows with `roll apps data copy`.
- **Statics, files, an entrypoint and GPUs.**
- **Fly's own variables**: `PORT`, `PRIMARY_REGION` and every `FLY_*`. `--vars-out` leaves them
  out of the file. Read the `ROLL_*` variable from the table below instead.

If Fly refuses the token, the command says what to check:

| Fly answers | Check |
| --- | --- |
| 401 | the token: `fly tokens create readonly` makes a new one |
| 403 | that the token belongs to the organization that owns the app |
| 404 | the app's name (`fly apps list`), and the token's organization |

### The variables by hand

Without `--vars-out`, the import of `fly.toml` carries its `[env]` as variables. Fly never shows a
secret's value again. Take the values from where you keep them, or read them
from a running machine:

```sh
fly ssh console -C printenv > old.env
```

Check the file before you use it: it also holds the machine's own variables.

Replace Fly's own variables:

| Fly.io | roll |
| --- | --- |
| `FLY_APP_NAME` | `ROLL_SERVICE` |
| `FLY_MACHINE_ID`, `FLY_ALLOC_ID` | `ROLL_INSTANCE` |
| `FLY_PROCESS_GROUP` | none. Each process is a service, so read `ROLL_SERVICE` |
| `FLY_REGION`, `PRIMARY_REGION` | none: roll runs in one region |
| `FLY_PUBLIC_IP`, `FLY_PRIVATE_IP` | none. Reach another service at its `ROLL_PRIVATE_HOST` |
| `FLY_IMAGE_REF` | none. `ROLL_DEPLOYMENT` names what runs |
| `<app>.internal` | `<service>.<environment>.internal` |

Then switch over:

| Fly.io | roll |
| --- | --- |
| `fly launch`, `fly deploy` | `roll up` |
| `fly deploy --local-only` | `roll deploy --local-image <image>` |
| `fly secrets set K=v` | `roll apps vars K=v --deploy` |
| `fly ssh console` | `roll apps ssh` |
| `fly sftp` | `roll apps cp` |
| `fly proxy` | `roll apps proxy` |
| `fly logs` | `roll logs -f` |
| `fly config save` | `roll apps export -o roll.toml` |

A web service on roll sleeps when it is idle and wakes on the next request, as
`auto_stop_machines` and `auto_start_machines` do. To keep one instance up, set
`run.min_instances = 1`.

No equivalent yet: regions. A service runs in one region, so nothing replaces
`fly scale count --region`.

## Vercel

A Vercel project keeps its settings in Vercel, not in the repository, so `roll apps import` reads
no Vercel file. Read the running project instead (["From the running
project"](#from-the-running-project-1)), or deploy the project's folder as it is:

```sh
roll up
```

The database is the storage provider's, not Vercel's. For ["Move the data"](#move-the-data), use
the provider's direct (unpooled) URL. For `--follow` on Neon (Vercel Postgres is Neon's), turn on
logical replication in the Neon project's settings, which restarts its computes. Supabase's
databases have it on already.

roll detects the framework (Next.js, Astro, SvelteKit, Nuxt, Remix, Vite) and builds it. A
framework with a server runs as a web service. A build that only writes files is served as a
static site.

Each build reads these parts of `vercel.json`:

| In `vercel.json` | In roll |
| --- | --- |
| `redirects`, `rewrites`, `headers` | a static site's redirect and header rules. A rule that roll can't express is left out and named in the plan |
| `trailingSlash`, `cleanUrls` | a static site's own settings |
| `outputDirectory` | the folder that a static site serves |
| `crons` | schedules that call the same paths |

roll reads no other key of `vercel.json`.

| On Vercel | On roll |
| --- | --- |
| functions in `api/` beside a static site | a service of their own: `roll apps functions` makes it and routes `/api/*` to it. See ["Functions in a static site"](README.md#functions-in-a-static-site) |
| `middleware.ts` | an edge function. A Next.js app's middleware stays Next's. See ["Edge functions"](README.md#edge-functions) |
| image optimization | `/__roll/image`. See ["Image optimization"](README.md#image-optimization) |
| a preview deployment | `roll up --no-traffic`: it answers on its own URL and isn't live |
| Instant Rollback | `roll apps rollback` |

### From the running project

`roll apps import --from vercel` reads a project's settings from Vercel: the framework, the build
and install commands, the output and root directories, the crons, the domains and the variables.
It reads `vercel.json`, the middleware and `api/` from the checkout that it runs in.

The `roll` CLI calls Vercel's API from your machine. Your Vercel token is sent to
`api.vercel.com` only. It never reaches rolld, and it is never printed.

1. Make a token in Vercel's dashboard, under **Account Settings**, then **Tokens**. Scope it to
   the team that owns the project. Give it to the CLI in `VERCEL_TOKEN`:

   ```sh
   export VERCEL_TOKEN=<token>
   ```

   Revoke the token on the same page when the move is done.

2. In the project's checkout, print what the import makes of it. Nothing is written. Name the
   project by its name or its id (`prj_…`). A team's project needs the team's slug (as in its
   dashboard's URLs) or its id (`team_…`):

   ```sh
   roll apps import --from vercel --project <name> --team <team slug or id>
   ```

3. Write the entry to `./roll.toml` and the variables to a file:

   ```sh
   roll apps import --from vercel --project <name> --team <team slug or id> --write --vars-out old.env
   ```

   The file holds production's variables. `--target preview` or `--target development` writes
   another target's instead. `old.env` is a new file that only you can read (mode 0600). If the
   file exists, the command stops. `--force` replaces the file.

4. Set the variables on the service, as the command's last lines show, then delete the file:

   ```sh
   roll apps vars --from-file old.env -s <name>
   rm old.env
   ```

| On Vercel | In roll.toml |
| --- | --- |
| the project | a web service with the project's name |
| the root directory | `root` |
| the install command | `build.install` |
| the build command | `build.build` |
| the output directory | `build.output`, for a static site only |
| a cron that the checkout's `vercel.json` doesn't declare | a `run.schedules` entry that calls the same path |

A framework that roll runs as a server (Next.js, Remix, Nuxt, SvelteKit and the other server
frameworks) is a web service that runs its server, and its output directory is not carried over.
A framework whose build only writes files is a static site that serves the output directory. For
Astro, Angular and a framework that roll doesn't know by name, the build detects which one it is.

Not carried over, and said in a note:

- Each custom domain, with the `roll domains add` command that adds it. A domain and its `www`
  pair, one redirecting to the other, is one command with `--www`. A `vercel.app` name doesn't
  move. A domain that serves one Git branch is not carried over.
- The crons that `vercel.json` declares. Each build reads them from the file.
- `vercel.json`'s redirects, rewrites and headers. Each build of a static site applies them, and
  the note names each rule that roll can't express. A server framework keeps its own rules.
- The middleware. A Next.js app's middleware runs in Next's server. Other middleware is an edge
  function, which `roll apps functions` runs.
- Functions in `api/` beside a static site. `roll apps functions -s <name>` runs them after the
  first deploy.
- The Node version, the development command, the functions' region, the ignored build step,
  deployment protection, and `vercel.json`'s `functions`, `regions` and `images`.

The import reads the variables of one target. They go only to the `--vars-out` file, never to
`roll.toml` or the output:

- Vercel doesn't return the value of a sensitive variable or of a legacy secret (`@name`). A
  note names each one: add its value to the file by hand.
- A variable that is set for one Git branch only is not in the file. A note names it.
- Vercel's own variables (`VERCEL_URL`, `VERCEL_ENV` and the others in the table below) and
  `PORT` stay out of the file, and a note names each one.

The import doesn't read Vercel's storage (Postgres, KV, Blob, Edge Config). A variable that
connects to it keeps its value, and the store stays on Vercel.

Without the import, export the variables of one environment:

```sh
vercel env pull old.env --environment=production
```

Vercel doesn't return the value of a sensitive variable. Set those by hand.

Replace Vercel's own variables:

| Vercel | roll |
| --- | --- |
| `VERCEL_URL` | `ROLL_PUBLIC_URL`. `VERCEL_URL` is one deployment's hostname with no scheme. `ROLL_PUBLIC_URL` is the environment's URL with its scheme |
| `VERCEL_PROJECT_PRODUCTION_URL` | production's `ROLL_PUBLIC_URL` |
| `VERCEL_ENV` | `ROLL_ENVIRONMENT`. It holds the environment's name, so a preview is not the word `preview` |
| `VERCEL_DEPLOYMENT_ID` | `ROLL_DEPLOYMENT` |
| `VERCEL_GIT_COMMIT_SHA` | `ROLL_GIT_COMMIT` |
| `VERCEL_GIT_COMMIT_REF` | `ROLL_GIT_BRANCH` |
| `VERCEL_BRANCH_URL` | `ROLL_PUBLIC_URL` |
| `VERCEL_GIT_COMMIT_MESSAGE`, `VERCEL_GIT_COMMIT_AUTHOR_LOGIN`, `VERCEL_GIT_PULL_REQUEST_ID`, `VERCEL_GIT_PROVIDER`, `VERCEL_GIT_REPO_SLUG` | none |
| `VERCEL_REGION` | none: roll runs in one region |
| `VERCEL` | none. `ROLL_SERVICE` is set in every roll instance |
| `NEXT_PUBLIC_VERCEL_URL` and the other `NEXT_PUBLIC_VERCEL_*` | none. Set a `NEXT_PUBLIC_…` variable of your own |

Then switch over:

| Vercel | roll |
| --- | --- |
| `vercel --prod` | `roll up` |
| `vercel` | `roll up --no-traffic` |
| `vercel env pull` | `roll apps vars --pull` |
| `vercel dev` | `roll apps dev -- <command>` |
| `vercel logs` | `roll logs -f` |
| `vercel rollback` | `roll apps rollback` |

No equivalent yet: functions that run in several regions, and the per-function settings in
`vercel.json` (`functions`, `regions`).

## Netlify

A Netlify site keeps its settings in Netlify and in `netlify.toml`. `roll apps import` reads no
Netlify file on its own. Read the running site instead (["From the running
site"](#from-the-running-site)), or deploy the site's folder as it is:

```sh
roll up
```

Each build reads these parts of the checkout:

| In the checkout | In roll |
| --- | --- |
| `netlify.toml`'s `[[redirects]]` and `[[headers]]` | a static site's redirect and header rules. A rule that roll can't express is left out and named in the plan |
| `netlify.toml`'s `[build] publish` | the folder that a static site serves |
| `_redirects` and `_headers` in the built site | the site's redirect and header rules, as Netlify reads them |
| functions in `netlify/functions/` | a service of their own: `roll apps functions` makes it and routes `/.netlify/functions/*` to it |
| edge functions in `netlify/edge-functions/` | edge functions, which the functions service runs |

### From the running site

`roll apps import --from netlify` reads a site's settings from Netlify: the build command, the
publish, base and functions directories, the domains and the variables. It reads `netlify.toml`,
`_redirects`, `_headers`, the functions and the edge functions from the checkout that it runs in.

The `roll` CLI calls Netlify's API from your machine. Your Netlify token is sent to
`api.netlify.com` only. It never reaches rolld, and it is never printed.

1. Make a personal access token in Netlify's dashboard, under **User settings**, then
   **Applications**, then **Personal access tokens**. Give it to the CLI in
   `NETLIFY_AUTH_TOKEN`:

   ```sh
   export NETLIFY_AUTH_TOKEN=<token>
   ```

   Revoke the token on the same page when the move is done.

2. In the site's checkout, print what the import makes of it. Nothing is written. Name the site
   by its name, as `netlify sites:list` lists it, or by its id:

   ```sh
   roll apps import --from netlify --site <name>
   ```

   If two sites have the name, the command lists both with their ids and stops: name the id
   instead.

3. Write the entry to `./roll.toml` and the variables to a file:

   ```sh
   roll apps import --from netlify --site <name> --write --vars-out old.env
   ```

   The file holds the production context's values. `--target preview` writes the Deploy Previews
   context's, and `--target development` the Local development context's. A value for all
   contexts is used when the context has none of its own. `old.env` is a new file that only you
   can read (mode 0600). If the file exists, the command stops. `--force` replaces the file.

4. Set the variables on the service, as the command's last lines show, then delete the file:

   ```sh
   roll apps vars --from-file old.env -s <name>
   rm old.env
   ```

| On Netlify | In roll.toml |
| --- | --- |
| the site | a web service with the site's name |
| the base directory | `root` |
| the build command | `build.build` |
| the publish directory | `build.output`, for a static site only |

`netlify.toml`'s `[build]` settings win over the site's, as they do on Netlify. A Next.js site
(`@netlify/plugin-nextjs`, or `.next` as its publish directory) and a site whose package uses
Nuxt, Remix or SvelteKit is a web service that runs its server. Any other site is a static site
that serves the publish directory.

Not carried over, and said in a note:

- Each custom domain and alias, with the `roll domains add` command that adds it. A domain and its
  `www` pair is one command with `--www`. The `netlify.app` name doesn't move.
- `netlify.toml`'s redirects and headers, and `_redirects` and `_headers`. Each build of a static
  site applies them, and the note names each rule that roll can't express.
- Functions. `roll apps functions -s <name>` runs the ones in `netlify/functions/` after the first
  deploy. Functions in another directory must move there first.
- Edge functions, which the functions service runs, and scheduled functions, with the
  `roll apps jobs --schedule` command that calls each one.
- Build plugins, `netlify.toml`'s `[context]` settings, the functions' region, and stopped builds.
- Netlify Forms, Identity, Blobs and split tests. Their data stays on Netlify.

The import reads the variables of one target. They go only to the `--vars-out` file, never to
`roll.toml` or the output:

- Netlify doesn't return the value of a secret variable. A note names each one: add its value to
  the file by hand.
- A variable that is set for one branch only is not in the file. A note names it.
- Netlify's own variables and its build settings (`NODE_VERSION`, `NPM_FLAGS`, `YARN_FLAGS`,
  `PNPM_FLAGS`, `NETLIFY_USE_YARN`, `NETLIFY_USE_PNPM`) stay out of the file, and a note names
  each one. roll's build reads the Node version from `engines.node` in `package.json` or from
  `.nvmrc`, and the package manager from the lockfile.

Replace Netlify's own variables:

| Netlify | roll |
| --- | --- |
| `URL`, `DEPLOY_PRIME_URL`, `DEPLOY_URL` | `ROLL_PUBLIC_URL`. It is the environment's roll URL, never a custom domain |
| `CONTEXT` | `ROLL_ENVIRONMENT` |
| `SITE_NAME`, `SITE_ID` | `ROLL_SERVICE`, `ROLL_SERVICE_ID` |
| `DEPLOY_ID`, `BUILD_ID` | `ROLL_DEPLOYMENT` |
| `BRANCH`, `HEAD` | `ROLL_GIT_BRANCH` |
| `COMMIT_REF` | `ROLL_GIT_COMMIT` |
| `REPOSITORY_URL` | `ROLL_GIT_URL`, for a Git URL service |
| `NETLIFY` | none. `ROLL_SERVICE` is set in every roll instance |
| `CACHED_COMMIT_REF`, `PULL_REQUEST`, `REVIEW_ID`, `NETLIFY_IMAGES_CDN_DOMAIN` | none |

Then switch over:

| Netlify | roll |
| --- | --- |
| `netlify deploy --prod` | `roll up` |
| `netlify deploy` | `roll up --no-traffic` |
| `netlify env:list` | `roll apps vars` |
| `netlify dev` | `roll apps dev -- <command>` |
| `netlify logs` | `roll logs -f` |

## Cloud Run

A Cloud Run service keeps its settings in Google Cloud, not in the repository, so `roll apps
import` reads no Cloud Run file. Read the running service instead (["From the running Cloud Run
service"](#from-the-running-cloud-run-service)).

For ["Move the data"](#move-the-data), the Cloud SQL instance needs an address that the internet
can reach: its public IP address, with roll's addresses in its authorized networks, or the Cloud
SQL Auth Proxy that runs on a machine that roll can reach. The `/cloudsql/…` socket only answers
on Cloud Run. For `--follow`, set the instance's `cloudsql.logical_decoding` flag on (it restarts
the instance) and give the copy's user `REPLICATION` (`ALTER USER … WITH REPLICATION`).

### From the running Cloud Run service

`roll apps import --from cloudrun` reads one service through the Cloud Run Admin API: its
container, its limits, its scaling, its probes, who can reach it, and its domain mappings.

The `roll` CLI calls Google's API from your machine with your own Google login. The access token
is sent to `run.googleapis.com` and the region's `<region>-run.googleapis.com` only. It never
reaches rolld, and it is never printed.

1. Sign in to `gcloud` with an account that has the **Cloud Run Viewer** role
   (`roles/run.viewer`) on the project:

   ```sh
   gcloud auth login
   ```

   The CLI runs `gcloud auth print-access-token` for a token. To use another token, set
   `GOOGLE_OAUTH_ACCESS_TOKEN` instead. A token lasts an hour.

2. In the service's checkout, print what the import makes of it. Nothing is written. Name the
   service and its region, as `gcloud run services list` shows them:

   ```sh
   roll apps import --from cloudrun --service <name> --region <region>
   ```

   The project is `gcloud config get-value project`. `--project <id>` reads another one.

3. Write the entry to `./roll.toml` and the variables to a file:

   ```sh
   roll apps import --from cloudrun --service <name> --region <region> --write --vars-out old.env
   ```

   `old.env` is a new file that only you can read (mode 0600). If the file exists, the command
   stops. `--force` replaces the file.

4. Set the variables on the service, as the command's last lines show, then delete the file:

   ```sh
   roll apps vars --from-file old.env -s <name>
   rm old.env
   ```

| On Cloud Run | In roll.toml |
| --- | --- |
| the service | a web service with the service's name |
| the container's image | `image` |
| an image that Cloud Run built from source (`gcloud run deploy --source`, a function) | `root = "."`: roll builds the checkout. A note says so |
| the container port, when it is not 8080 | `port` |
| an `h2c` port (end-to-end HTTP/2) | `run.h2c` |
| the command, with its arguments | `start` |
| the CPU limit | `run.cpu` (0.25–8) |
| the memory limit | `run.memory_mb` (256–16384) |
| the minimum and maximum instances | `run.min_instances` and `run.max_instances` (at most 100). Manual scaling is the same number for both |
| the maximum concurrent requests per instance | `run.concurrency` |
| the request timeout, when it is not 300 seconds | `run.timeout_s` |
| session affinity | `run.affinity` |
| the startup or liveness probe's HTTP path | `run.health_path` |
| a gRPC probe, with an `h2c` port | `run.health_grpc` |
| the startup probe's delay, period and failure threshold | `run.health_timeout_s`: the longest that an instance has to start |
| the liveness probe's period and failure threshold | `run.health_every_s` and `run.health_failures` |
| internal ingress | `run.public = false`: only the project's private network reaches it |

Not carried over, and said in a note:

- **A variable from Secret Manager.** The note names the variable and the secret. The import never
  reads the secret. Put it in the project's roll secrets with `roll secrets import --from gcp
  --source <project>/<secret>`, or set it with `roll apps vars`.
- **A Secret Manager secret mounted as a file.** Keep it as a file with `roll apps vars --as-file`.
- **A Cloud SQL connection.** The note has the database to declare and the `roll apps data copy`
  command. Cloud SQL can be Postgres, MySQL or SQL Server, so the import declares no database. A
  variable whose value names the `/cloudsql/` socket is left out of the file, and the link's
  `DATABASE_URL` replaces it.
- **Who can invoke it.** A roll web service answers everyone at its URLs. If the `allUsers`
  principal can't invoke the service, a note says how to close it: `run.public = false` when only
  your other services call it, or `roll apps env --sso google:@<your domain>` or `--signed-in`
  for people. The note also says when the IAM policy couldn't be read.
- **Ingress through a Google load balancer only.** Its Cloud Armor and IAP rules stay there.
- **Each domain mapping**, with the `roll domains add` command for it. The `run.app` URL doesn't
  move. See ["Move a domain"](#move-a-domain).
- **An image in Artifact Registry or Container Registry.** Only the project's accounts can pull it.
  Give roll a login with `roll apps registry`, or push the image to a registry that roll can pull
  from.
- **The service account.** Google's client libraries take its credentials from the metadata
  server, which roll doesn't have. Use workload identity federation with roll's OIDC tokens
  (`run.oidc_audiences`), so the app holds no key.
- **Arguments without a command, a working directory, CPU that is always allocated, a GPU, a
  sidecar, a Cloud Storage, NFS or in-memory volume, a VPC connection, traffic split between
  revisions, and the region.**

The plain variables go only to the `--vars-out` file, never to `roll.toml` or the output.

Cloud Run jobs aren't read. Make a job's command a service of type `cron` with its `schedule`
(the one in Cloud Scheduler), or run it once with `roll apps run -- <command>`.

Cloud Run sets `PORT`, `K_SERVICE`, `K_REVISION` and `K_CONFIGURATION`, and a service can't set
them itself. Replace them:

| Cloud Run | roll |
| --- | --- |
| `PORT` | `PORT`, which roll sets. It is 8080 unless the service sets `port` |
| `K_SERVICE` | `ROLL_SERVICE` |
| `K_REVISION` | `ROLL_DEPLOYMENT` |
| `K_CONFIGURATION` | none |

If Google refuses the request, the command says what to check:

| Google answers | Check |
| --- | --- |
| 401 | the token: it lasts an hour. Run `gcloud auth login`, or set a fresh `GOOGLE_OAUTH_ACCESS_TOKEN` |
| 403 | that the account has Cloud Run Viewer on the project, and that the Cloud Run Admin API is on there |
| 404 | the service's name and its region: `gcloud run services list` |

Then switch over:

| Cloud Run | roll |
| --- | --- |
| `gcloud run deploy --source .` | `roll up` |
| `gcloud run deploy --image <image>` | `roll deploy --local-image <image>` |
| `gcloud run services update --update-env-vars K=v` | `roll apps vars K=v --deploy` |
| `gcloud run services update-traffic` | `roll apps rollback` |
| `gcloud beta run services logs tail` | `roll logs -f` |

No equivalent yet: regions. A service runs in one region.
