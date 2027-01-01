---
title: Make a Redis database
name: Make a database
description: Create a Redis database on roll, get its address and try it. What the defaults are, and how to change memory, eviction and durability.
---

```sh
roll redis create cache
roll redis url cache
```

The first command makes a database called `cache`. The second prints its address with the password in it, such as `rediss://default:…@….redis.us-east-1.roll.sh:6379`. Any Redis client takes that address.

## Try it

```sh
roll redis cli cache SET greeting hello
roll redis cli cache GET greeting
```

With `redis-cli` on your computer, `redis-cli -u "$(roll redis url cache)"` works too.

## Give it to an app on roll

```sh
roll apps link redis cache
```

The app gets `REDIS_URL` at its next deploy, and a new address when you change the password. [Connect from your code](/docs/redis/connect) has the code.

## What you get

| Setting | To begin with | Change it with |
| --- | --- | --- |
| Memory | 256 MB | `roll redis set cache --memory 1024` |
| When memory is full | Writes fail (`noeviction`) | `roll redis set cache --eviction allkeys-lru` |
| Sleep | After 5 minutes with nobody connected | `roll redis set cache --idle 900`, or `0` for never |
| History | 7 days | `roll redis set cache --retention 24h` |
| Durability | `async` | `roll redis set cache --durability sync` |

Changes apply at once, with no restart.

For a cache, set `allkeys-lru`. Redis then drops the keys nobody has used for the longest time when memory is full. For anything you can't lose, such as a job queue, leave `noeviction`.

## Is the data safe?

Yes, the data is kept in object storage and not only in memory. With `async`, a crash can lose up to about the last second. With `sync`, each write is answered only once it's stored, which makes writes slower and loses nothing that was answered.

## Which commands work

It behaves like Valkey 9.2, which is compatible with Redis: strings, hashes, lists, sets, sorted sets, streams, pub/sub, transactions, Lua scripts and functions. The Redis modules for JSON, Bloom filters and search aren't there.

## Delete it

```sh
roll redis delete cache
```

The data is gone after this. Make a [copy](/docs/redis/copies) first if you might need it.
