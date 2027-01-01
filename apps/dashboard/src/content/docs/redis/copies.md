---
title: Copy a Redis database or go back in time
name: Copies and history
description: Make an instant copy of a Redis database for a test, or take the database back to how it was at any second of the last seven days.
---

roll keeps every change to a database for 7 days. So you can make a copy of it as it is now or as it was then, and you can take the database itself back.

## Make a copy

```sh
roll redis branch cache cache-test
roll redis url cache-test
```

The copy is there at once, whatever the size, because it shares the stored data and keeps only what changes after that. What you write to one doesn't reach the other.

## Copy an earlier moment

```sh
roll redis branch cache before-cleanup --at 2h
```

`--at` takes how long ago, such as `30s`, `15m`, `2h` or `1d`, or a Unix time in seconds. Look around in the copy before you decide to take the real one back.

## Take the database back

```sh
roll redis restore cache --at 15m
```

Every client is disconnected and comes back to the data as it was 15 minutes ago. If you aren't sure, make a copy of now first:

```sh
roll redis branch cache before-restore
```

## Change how far back you can go

```sh
roll redis set cache --retention 24h
```

Less history takes less storage. You can't go back further than the history reaches.

## Copies in environments and previews

You often don't have to make copies by hand. An app's new [environment](/docs/start/projects#data-in-a-new-environment) gets its own copy of the databases the app is linked to, and so does each [preview](/docs/more/previews).

## Delete a copy

```sh
roll redis delete cache-test
```
