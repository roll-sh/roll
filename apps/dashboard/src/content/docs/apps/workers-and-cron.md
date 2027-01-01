---
title: Workers and scheduled jobs
description: Run a background worker that is always on, a job on a schedule, a command after a deploy, or one command now.
---

An app is one of three kinds. A web app answers requests. A worker runs all the time and has no address. A cron app starts at set times and stops when it's done.

## Run a worker

Add it to the `roll.toml` at the top of your repository, next to your web app:

```toml
[apps.web]
root = "."

[apps.mailer]
root = "."
type = "worker"
start = "node worker.js"
```

Then deploy both. The first command shows the plan, the second makes what's missing and deploys.

```sh
roll up --all --dry-run
roll up --all
```

A worker doesn't go to sleep, because nothing would wake it. It uses its processor and memory the whole time. One at 0.5 vCPU and 512 MB costs {{apps.hour}} an hour. The {{apps.free}} your apps may use each month lasts about two weeks of that, and then they pause until the month ends. If the work can wait, a [schedule](#run-a-job-on-a-schedule) costs much less.

## Run a job on a schedule

```toml
[apps.report]
root = "."
type = "cron"
schedule = "0 3 * * *"
start = "node report.js"
run = { timezone = "Europe/Budapest" }
```

```sh
roll up --all
```

The schedule has five fields: minute, hour, day of the month, month, day of the week. Without a time zone they're in UTC. This one runs each night at 3.

- Each run starts fresh and stops when the command ends. Exit code 0 means it worked.
- A run may take an hour. `roll apps set -s report --timeout 7200` gives it two.
- If a run is still going when the next is due, that next one is skipped
- `roll apps set -s report --retries 2` tries a failed run twice more, after 30 seconds and then a minute

See its runs, read one's output, or start one now:

```sh
roll apps runs -s report
roll apps runs -s report --logs run_123
roll apps runs -s report --now
```

## Put a schedule on an app you have

An app can have up to 20 schedules of its own, which saves making a second app for a small job. Either run a command:

```sh
roll apps jobs -s web --schedule cleanup --at "0 4 * * *" --command "node cleanup.js"
```

Or call one of the app's own paths:

```sh
roll apps jobs -s web --schedule digest --at "0 8 * * 1" --path /api/cron/digest
```

Set a variable `CRON_SECRET` on the app, and the call carries `Authorization: Bearer <that value>`. Check it in your code, so nobody else can start the job.

## Run one command now

```sh
roll apps run -s web -- node scripts/backfill.js
```

It runs in a new copy of the live version, with its variables.

## Run something with each deploy

For a database migration, set a command that runs once before the new version takes over. If it fails, the deploy stops and the old version stays.

```sh
roll apps set -s web --pre-deploy "npm run migrate"
```
