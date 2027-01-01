---
title: Use Redis over HTTP
name: REST API
description: Send Redis commands as HTTPS requests from an edge function, a server or a shell. The address, the token, pipelines, transactions and errors.
---

Every database also answers over HTTPS, for places that can't open a Redis connection. It speaks the same REST API as Upstash, so the `@upstash/redis` package works with it.

## Get the address and the token

```sh
roll redis rest cache
```

It prints `UPSTASH_REDIS_REST_URL` and `UPSTASH_REDIS_REST_TOKEN`. The token can do everything the password can, so keep it on a server and never in a web page.

## With @upstash/redis

```js
import { Redis } from "@upstash/redis";

const redis = Redis.fromEnv();
await redis.set("greeting", "hello", { ex: 60 });
console.log(await redis.get("greeting"));
```

## With curl

Send the command as a JSON array:

```sh
curl "$UPSTASH_REDIS_REST_URL" \
  -H "Authorization: Bearer $UPSTASH_REDIS_REST_TOKEN" \
  -d '["SET", "greeting", "hello", "EX", 60]'
```

```json
{"result": "OK"}
```

Or put it in the path, with options after the question mark:

```sh
curl "$UPSTASH_REDIS_REST_URL/set/greeting/hello?EX=60" -H "Authorization: Bearer $UPSTASH_REDIS_REST_TOKEN"
curl "$UPSTASH_REDIS_REST_URL/get/greeting" -H "Authorization: Bearer $UPSTASH_REDIS_REST_TOKEN"
```

## Several commands at once

| Path | What it does |
| --- | --- |
| `POST /pipeline` | Runs the commands in order. Other clients' commands may come in between |
| `POST /multi-exec` | Runs them as one transaction |

Both take an array of commands and answer with an array of results:

```sh
curl "$UPSTASH_REDIS_REST_URL/pipeline" \
  -H "Authorization: Bearer $UPSTASH_REDIS_REST_TOKEN" \
  -d '[["INCR", "visits"], ["EXPIRE", "visits", 3600]]'
```

## Listen to a channel

`GET /subscribe/<channel>` keeps the connection open and sends each message as a server-sent event.

## Errors

An error comes as `{"error": "ERR …"}` with one of these statuses:

| Status | What it means |
| --- | --- |
| 400 | Redis refused the command. The text is Redis' own |
| 401 | The token is missing or wrong |
| 413 | The request is over 64 MB |
| 503 | Try again after the seconds in `Retry-After` |
