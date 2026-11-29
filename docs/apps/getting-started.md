# Getting started with roll apps

This guide takes you from code on your machine to a service that answers on its own URL. You
deploy once, from a folder, a Git repository or an image. Then you add a variable and a custom
domain, read the logs, and roll back.

The rules behind each step are in the reference, [roll apps](README.md).

## Before you start

You need:

- the CLI, installed and logged in. See [Getting started with roll secrets](../secrets/getting-started.md#1-install-the-cli),
  steps 1 and 2.
- a roll server that runs roll apps. roll has no hosted address yet, so ask whoever runs yours.
  On a server of your own, `ROLL_PRODUCTS` must name `apps`, and one node builds and runs with
  Docker.

A service belongs to a workspace project and runs in an environment. Every command below takes
`-p <project>` and `-e <environment>`, and `-e` is `production` unless you say otherwise. See
["A service, an environment, a deployment"](README.md#a-service-an-environment-a-deployment).

## 1. Deploy a folder

In the folder that holds your code, run:

```sh
roll up
```

`roll up` reads the folder, says what it detected, and makes a service named after the folder.
On a terminal, the first run asks a few questions before it uploads anything:

- the project to put the service in (press Enter for a new one named after the folder);
- whether to make and link a Postgres or Redis database, if your code uses one;
- whether to set the variables in your local `.env`, and a value for each name in
  `.env.example` that is still missing.

Then it uploads what git would commit, follows the build, and prints the service's URL once the
health check passes. A `.env` file is never uploaded.

To see what a build would do before you deploy, run:

```sh
roll apps plan . --dockerfile
```

The plan names the provider, the install, build and start commands, the port, and the Dockerfile
that the build uses. To change a command, set it on the service (`roll apps set --start "…"`) or
in a `roll.toml` `[app]` table in the folder. See ["Builds"](README.md#builds).

If the folder has a `Procfile`, a web service runs its `web:` line, and its `release:` line runs
before each deploy goes live. The plan names the other processes: each one needs a service of
its own. See ["A Procfile's other processes"](README.md#a-procfiles-other-processes).

To deploy again, run `roll up` again. The folder remembers its service, so later commands in it
need no `--service`.

To deploy to another environment, name it:

```sh
roll up -e staging
```

## 2. Or deploy a Git repository

Make the service from a roll code repo, and each landing on its branch deploys:

```sh
roll apps create api -p shop --repo acme/api
```

Or make it from any Git URL, with no app to install on the host:

```sh
roll apps create site -p shop --git https://github.com/acme/site --branch main
```

- `--branch` is the branch that production follows. Without it, production follows the
  repository's default branch.
- `--root apps/web` builds one folder of the repository.
- For a private Git URL, add `--git-username <name>` and send its token on stdin.

The first deploy starts when the service is made. Follow it with `roll logs --build latest -f -s api`.

To deploy the branch's head again, or one commit, run:

```sh
roll deploy -s api
roll deploy -s api --revision 4f2c9d1
```

To use `roll logs`, `roll deploy` and `roll apps …` without `-s` in your checkout, link the
folder to the service once:

```sh
roll apps use api -p shop
```

See ["A Git URL"](README.md#a-git-url) for what a Git URL service fetches and when it deploys.

## 3. Or deploy an image

Make the service from a public image. Name the port the image listens on:

```sh
roll apps create proxy -p shop --image nginx:1.27 --port 80
```

To deploy a new tag later:

```sh
roll deploy -s proxy --image nginx:1.28
```

- For an image in a private registry, give the service a login first:
  `roll apps registry -s proxy --username <name>`, with the password or token on stdin.
- To deploy an image that you built on your machine, with no registry, run
  `roll deploy -s proxy --local-image web:dev`. See ["An image built on your
  machine"](README.md#an-image-built-on-your-machine).

## 4. Add a variable

Set one variable, or every line of a `.env` file:

```sh
roll apps vars LOG_LEVEL=debug
roll apps vars --from-file .env
```

A changed variable reaches the service at its next deploy. To deploy at once, add `--deploy`:

```sh
roll apps vars LOG_LEVEL=debug --deploy
```

- `roll apps vars` with no arguments lists the variables with their values masked.
- A new variable whose name reads as a secret (`*_KEY`, `*TOKEN*`, `*PASSWORD*`, `*SECRET*`) is
  sealed: the service runs with it, and nothing shows its value again. `--plain NAME` keeps one
  readable.
- Don't paste the URL of a roll database. Link the database instead, and its variables follow
  it: `roll apps link postgres <project>` or `roll apps link redis <database>`.
- roll sets some variables itself: `PORT`, `ROLL_PUBLIC_URL`, `ROLL_ENVIRONMENT` and others.
  Your app must listen on `0.0.0.0` at `$PORT`.

See ["Secrets and environments"](README.md#secrets-and-environments) for the full list, the
order in which values win, and references between variables.

## 5. Add a custom domain

```sh
roll domains add www.example.com
```

`roll domains add` prints two DNS records: a CNAME that points the hostname at roll, and a TXT
record at `_roll-challenge.<hostname>` that proves the domain is yours. Add them at your DNS
provider. roll checks every minute. To check now, run:

```sh
roll domains verify www.example.com
```

- `roll domains list` shows each hostname and its state: `pending`, `active` or `failed`.
- `roll domains add example.com --www` adds `www.example.com` too, as a redirect to the apex.
- If your DNS is at Cloudflare, Route 53, Cloud DNS or DigitalOcean, `roll domains verify` can
  write the records there. Run `roll domains verify --help` for each provider's flags.

See ["Networking"](README.md#networking), "Custom domains", for apex domains, wildcards and
certificates.

## 6. Read the logs

```sh
roll logs -f
```

- `roll logs --build latest` shows the newest deployment's build log instead.
- `roll logs --since 30m --grep timeout` searches the stored logs.
- `roll logs --level warn` shows warnings and worse.
- `roll logs --http --status 5xx` shows the requests that failed.

See ["Observability and cost"](README.md#observability-and-cost).

## 7. Roll back

List the deployments, then go back to the one that was live before:

```sh
roll apps deploys
roll apps rollback
```

A rollback builds nothing: the old image runs again, with the variables that it had then.
`roll apps rollback <deployment>` goes back to one deployment by its id, and `--keep-variables`
keeps today's values.

After a rollback, the environment holds its deploys, so the next push doesn't put back what you
rolled away from. A deploy that you start yourself (`roll up`, `roll deploy`) lifts the hold. To
lift it without a deploy, run:

```sh
roll apps env --resume-deploys
```

See ["Deploys"](README.md#deploys).

## When something goes wrong

- `roll apps deploys` shows why a deployment failed and, where roll knows it, the setting that
  fixes it. `roll apps deploys --explain <deployment>` asks a model to read the build log.
- `roll apps show` prints the service's settings, environments and instances.
- `roll apps ssh` opens a shell in a running instance. `roll apps run -- <command>` runs one
  command in a fresh container of the live deployment.
- `roll apps pending` lists what the next deploy changes: variables by name, and settings.
- Coming from Heroku, Railway, Render, Fly.io or Vercel? See [Moving to roll apps from another
  platform](moving-from.md).
