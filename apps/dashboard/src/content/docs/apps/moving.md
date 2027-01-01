---
title: Move from Heroku, Railway, Render, Fly.io or Vercel
name: Moving from another host
description: roll reads another platform's file or your running app there and writes the same setup for roll. The commands for each platform, and what stays where it is.
---

`roll apps import` reads what you have on the other platform and prints the same setup for roll. It changes nothing there and, until you add `--write`, nothing in your folder.

## Before you start

- **Postgres stays where it is.** roll's Postgres isn't open yet. Give the app on roll the address of the database you have.
- **Lasting disks don't exist here yet.** An app that keeps files on a volume needs object storage first.
- **Your own domain stays too.** HTTPS on your own domain [isn't ready](/docs/apps/domains), so an app that has to answer on your domain can't move completely yet.
- Your app has to listen on `0.0.0.0` at the port in `PORT`, and its image has to run on ARM64.

Your token for the other platform is only used on your computer. The command line talks to that platform itself, and roll never gets the token.

## 1. Read what you have

If the repository has the platform's file (`Procfile`, `app.json`, `railway.json`, `render.yaml`, `fly.toml` or a Compose file), this is enough:

```sh
roll apps import
```

To read the running app with its variables, use the command for your platform below. In each of them, `--vars-out old.env` writes the variables to a file that only you can read.

### Heroku

```sh
export HEROKU_API_KEY=$(heroku auth:token)
roll apps import --from heroku --app your-app --vars-out old.env
```

Each process in the `Procfile` becomes an app of its own: `web` a web app, the others workers. The `release:` line becomes the command that runs before each deploy.

### Railway

```sh
export RAILWAY_API_TOKEN=...
roll apps import --from railway --project your-project --vars-out old.env
```

A project token works too, in `RAILWAY_TOKEN`. Start commands, health checks, replicas and cron schedules come along.

### Render

```sh
export RENDER_API_KEY=...
roll apps import --from render --project your-project --environment production --vars-out old.env
```

Use `--service your-service` for one service. Web services, workers and cron jobs become the same kinds here.

### Fly.io

```sh
export FLY_API_TOKEN=$(fly tokens create readonly)
roll apps import --from fly --app your-app --vars-out old.env
```

Fly never gives back the values of its secrets, so you set those by hand.

### Vercel

```sh
export VERCEL_TOKEN=...
roll apps import --from vercel --project your-project --team your-team --vars-out old.env
```

Redirects, rewrites, headers and crons in `vercel.json` are read at each build. A framework with a server, such as Next.js, runs as a web app.

## 2. Read the notes, then write it

The printed lines that start with `#` say what didn't come along. When you've read them, write the rest to `roll.toml`:

```sh
roll apps import --write
```

Use the same options as in step 1. Then open `roll.toml` and take out any `[databases.…]` of kind `postgres`, and the lines that link an app to it. roll would refuse to make it.

## 3. See the plan and deploy

```sh
roll up --all --dry-run
roll up --all
```

## 4. Bring the variables

Take `PORT` and the old platform's own variables out of `old.env` first, such as those that start with `HEROKU_`, `RAILWAY_`, `RENDER_`, `FLY_` or `VERCEL_`. Leave `DATABASE_URL` in, so the app keeps using your database.

```sh
roll apps vars --from-file old.env -s web --deploy
rm old.env
```

If roll made a Redis database for you, take `REDIS_URL` out too. The link sets it. [Connect to Redis](/docs/redis/connect) explains how to bring the data.

## 5. Try it, then switch

Open the app at its `up.roll.site` address and use it with real data before you send anyone there. Turn the old one off when nothing reaches it any more.

## What the commands are called here

| There | On roll |
| --- | --- |
| `git push heroku main`, `railway up`, `fly deploy`, `vercel --prod` | `roll up` |
| `heroku config:set K=v`, `fly secrets set K=v` | `roll apps vars K=v --deploy` |
| `heroku logs --tail`, `railway logs`, `fly logs` | `roll logs -f` |
| `heroku rollback`, Vercel's Instant Rollback | `roll apps rollback` |
| `heroku run`, a one-off job on Render | `roll apps run -- <command>` |
| `railway run`, `vercel env pull` | `roll apps dev -- <command>` |
| a Vercel preview deployment | `roll up --no-traffic` |
