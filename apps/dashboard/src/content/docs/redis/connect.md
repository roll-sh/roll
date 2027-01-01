---
title: Connect to Redis from your code
name: Connect from code
description: Connect to a roll Redis database from Node.js, Python or Go with the usual clients, and bring the data from a Redis you already have.
---

Use the Redis client you know and give it the address in `REDIS_URL`. The address starts with `rediss://`, which means the connection is encrypted.

Get the address with `roll redis url cache`. An app on roll that is linked with `roll apps link redis cache` has `REDIS_URL` already.

## Node.js

With [ioredis](https://github.com/redis/ioredis):

```js
import Redis from "ioredis";

const redis = new Redis(process.env.REDIS_URL);
await redis.set("greeting", "hello", "EX", 60);
console.log(await redis.get("greeting"));
```

With [node-redis](https://github.com/redis/node-redis):

```js
import { createClient } from "redis";

const redis = createClient({ url: process.env.REDIS_URL });
redis.on("error", console.error);
await redis.connect();
await redis.set("greeting", "hello", { EX: 60 });
```

## Python

With [redis-py](https://github.com/redis/redis-py):

```python
import os
import redis

r = redis.from_url(os.environ["REDIS_URL"], decode_responses=True)
r.set("greeting", "hello", ex=60)
print(r.get("greeting"))
```

## Go

With [go-redis](https://github.com/redis/go-redis):

```go
opt, err := redis.ParseURL(os.Getenv("REDIS_URL"))
if err != nil {
	log.Fatal(err)
}
rdb := redis.NewClient(opt)
err = rdb.Set(ctx, "greeting", "hello", time.Minute).Err()
```

## Where there are no TCP connections

Some edge and serverless platforms only allow HTTP. Use the [REST API](/docs/redis/rest) there.

## Sleeping and open connections

A database sleeps after 5 minutes with nobody connected and wakes when a client connects. An app that keeps a connection open keeps the database awake.

## Bring the data from another Redis

Your new database can follow the old one until you switch. The old server needs an address the internet can reach and has to allow replication, which most hosted ones don't.

What the new database holds is replaced by the copy, so start with an empty one.

```sh
roll redis cli cache CONFIG SET masterauth <old password>
roll redis cli cache REPLICAOF old.example.com 6379
roll redis cli cache INFO replication
```

Wait until the answer has `master_link_status:up`. From then on every write on the old server arrives here too. Stop writing to the old one, check that `master_repl_offset` is the same on both, and then make this one independent:

```sh
roll redis cli cache REPLICAOF NO ONE
```

Now point your app at the new address. The copy has to fit in the database's memory, so raise `--memory` first if the old one is larger than 256 MB.
