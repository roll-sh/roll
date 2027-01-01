---
title: Sleep, waking and size
description: A web app with no visitors goes to sleep after 10 minutes and starts again at the next request. How long that takes, how to keep one awake, and how apps grow.
---

A web app that gets no requests for 10 minutes goes to sleep. Asleep it costs nothing. The next request starts it and waits for it.

## How long waking takes

Starting a sleeping app takes about 20 to 26 seconds today. Whoever makes that first request waits that long, and everyone after them doesn't. We measured it on roll.sh in December 2026.

## Keep an app awake

For an app where 20 seconds is too long, keep one copy running:

```sh
roll apps set --min 1
```

An app of the starting size, 0.5 vCPU and 512 MB, then costs {{apps.hour}} an hour, day and night. The {{apps.free}} an account's apps may use each month lasts about two weeks of that, and then they pause until the month ends. To let it sleep again, set `--min 0`.

You can also let it sleep later. This waits an hour:

```sh
roll apps set --sleep-after 3600
```

Or wake it before you need it, and put it to sleep by hand:

```sh
roll apps wake
roll apps sleep
```

## When more people come

roll starts a second copy of the app when one has 50 requests at the same time, and a third after that. An app starts with at most 3 copies. Change both:

```sh
roll apps set --max 5 --concurrency 20
```

Each copy has its own memory, so keep sessions and anything else they share in [Redis](/docs/redis/create) or a database.

All of an app's copies together may have at most 4 vCPU: its `--cpu` times its `--max`.

## What apps cost

You pay for the processor and memory of running copies, by the second. {{apps.free}} a month is at no charge for an account. When its apps have used that, they pause until the month ends, and visitors see a page that says so. See where you are:

```sh
roll apps usage
```

To stop a project earlier, set your own limit in dollars:

```sh
roll apps limits --alert 5 --hard 8
```

Workers and cron apps are counted the same way. A worker never sleeps, and a cron app costs only while it runs.
