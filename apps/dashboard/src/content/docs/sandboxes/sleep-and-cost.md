---
title: What a sandbox costs, and when it sleeps
name: Sleep and cost
description: A sandbox costs money while it's awake and almost nothing asleep. The price of each size, when it sleeps, how fast it wakes, and how to keep the bill small.
---

A sandbox with 2 vCPU and 4 GB costs {{sandbox.hour}} an hour while it's awake. Asleep it costs nothing up to your plan's free amount. Left awake for a whole month, it costs $4.82.

The [table of sizes](/docs/sandboxes/one-command#choose-a-size) has the other prices. roll counts by the millisecond. Nobody is charged during the beta until [paid plans](/docs/start/beta-and-plans) start.

## When it sleeps

A sandbox made with `roll sandbox create` sleeps after 30 minutes with nothing going on. A command that runs, or an agent that works, counts as something. Change the time when you make it:

```sh
roll sandbox create shop --sleep-after 10m
```

The longest is a day. To put one to rest now:

```sh
roll sandbox stop shop
```

`stop` ends what runs on it. Sleep doesn't: programs are paused and go on where they were.

## When it wakes

The next command wakes it, in about 200 milliseconds. So does opening one of its ports, or sending its agent a message.

## What sleeping costs

Its disk is kept. Each plan has an amount that is free all month:

| Plan | Free while asleep |
| --- | --- |
| Free | {{asleep.free}} |
| Pro | {{asleep.pro}} |
| Team | {{asleep.team}} |
| Scale | {{asleep.scale}} |

Past that, a GB costs $0.0001 an hour. A `standard` sandbox has 8 GB, so two of them sleep for free on the Free plan.

## Keep it small

- Delete what you've finished with. `roll sandbox ls` lists them, and `roll sandbox rm <name>` deletes one.
- Use `--temporary` for a sandbox you need once.
- Take `standard` first, and a larger one when it runs out of memory or takes too long.
