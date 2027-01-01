---
title: Problems and what they mean
name: Problems
description: What went wrong when a deploy fails, an app doesn't answer, a command is refused or a sandbox stops, and what to do about each.
---

Find what you see below. For a failed deploy, start with these two:

```sh
roll apps deploys
roll logs --build latest
```

`roll apps deploys` often names the setting that fixes it.

## A deploy fails

### The health check didn't pass

Your app didn't answer in time. It has to listen on `0.0.0.0` at the port in `PORT`, and not on `localhost` or a fixed port. If it's only slow to start, give it longer:

```sh
roll apps set --health-timeout 120
```

### roll couldn't tell how to build this

The folder has nothing roll knows. Add a `Dockerfile`, or set the commands yourself with `roll apps set --build-command "…" --start "…"`. In a repository with several apps, deploy the right folder: `roll up apps/web`.

### Nothing says how to start it

Set a start command with `roll apps set --start "node server.js"`, or add a `Procfile` with a `web:` line.

### exec format error

The image was built for another processor. Apps on roll run on ARM64, so build it with `docker build --platform linux/arm64`, or let roll build your `Dockerfile`.

### exit 137, or out of memory

The app or its build needs more memory: `roll apps set --memory 1024`.

### npm ci or a frozen lockfile fails

The lockfile doesn't match `package.json`. Run the install on your computer, and commit the lockfile.

### An ADD line in the Dockerfile fails

Dockerfiles can't download with `ADD https://…` here. Use `RUN curl -fsSLo <file> <url>`.

### connection refused on localhost:5432 or localhost:6379

The app looks for a database on its own machine, and there isn't one. Link a Redis database with `roll apps link redis <name>`, or set the address of your database as a [variable](/docs/apps/variables).

## An app is live but something's wrong

### The first visit takes 20 seconds or more

The app was asleep. [Sleep and waking](/docs/apps/sleep) explains how to keep one awake.

### Visitors see a page that says the app is paused

The account's apps used their {{apps.free}} for this month. A person shares it with the Free organisations they made, so it can be used up in another one. They start again when the next month does. `roll apps usage` shows what used it.

### A push doesn't go live

After you go back to an older version, pushes are held, so they can't undo it. Let them through again with `roll apps env --resume-deploys`. If the app waits for your tests (`--wait-for-ci true`), look whether the commit's checks passed.

### Files disappear

A container's disk is empty at each start. Keep files in object storage and data in a database.

### My own domain doesn't open

Run `roll domains verify www.example.com`: it says which DNS record is missing or wrong. A new record can take a few minutes to show, and the certificate comes a minute or two after it. [Your own domain](/docs/apps/domains) has the records.

## A command is refused

### You're signed out, or 401

Run `roll login https://api.roll.sh` again. In a script, check that `ROLL_TOKEN` is set and hasn't expired.

### It isn't allowed, or 403

Your token or your role doesn't cover it. `roll token whoami` prints what you may do. Change a connection's rights on [Connections](/dashboard/access).

### It waits for a yes

The code is `approval_pending`. Somebody has to [approve it](/docs/access/approvals) within 10 minutes. Then run the command again.

### roll says you're on the list

Your account hasn't been let in to the beta yet. roll emails you when it is.

### The product isn't open yet

Postgres, NoSQL, storage, streams, queues and tasks [aren't open to customers](/docs/start/what-is-roll#what-isnt-open-yet).

## A sandbox stops

### Exit code 137

It ran out of memory. Use `--size large`, or `--size xlarge` for 16 GB.

### Exit code 124

The command ran longer than `--timeout`, which is an hour unless you say.

### The sandbox is gone

Nobody used it for 3 days, or it was made with `--temporary`. Use `--keep` for one that should stay.

### Docker doesn't work in it

Docker needs a sandbox of the size `vm` or `vm-large`.

## Codes from the API

Each of these comes with status 409, except `region_unavailable`, which is a 400.

| Code | What it means | What to do |
| --- | --- | --- |
| `spend_limit` | The project reached the limit you set for the month | Raise it with `roll apps limits --hard`, or wait |
| `held` | Deploys are held, by a person or after going back | `roll apps env --resume-deploys` |
| `frozen` | A deploy freeze is on | Wait, or an admin deploys with `--override` |
| `paused` | The environment is paused | `roll apps env --resume` |
| `needs_approval` | Somebody else has to approve the deploy | `roll apps approve` |
| `not_deployed` | Nothing has been deployed there yet | Deploy first |
| `image_gone` | That version isn't kept any more | Deploy its commit again |
| `stale` | It changed since you read it | Read it again, then decide |
| `name_taken` | The name is in use. A deleted app keeps its name for 48 hours | Choose another |
| `limit_reached` | A fixed limit. The message says which | Remove one, then ask again |
| `idempotency_key_reused` | That key was used for another deploy | Send a new one |
| `region_unavailable` | Apps don't run in that region | Leave the region out |

## Still stuck?

Write to [team@roll.sh](mailto:team@roll.sh) with the command you ran and what it answered. Leave tokens and passwords out.
