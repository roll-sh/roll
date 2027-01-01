---
title: The HTTP API
name: HTTP API
description: Where roll's HTTP API is, how to sign in to it, what errors look like, and the OpenAPI file for apps. With examples in curl.
---

roll's API is at `https://api.roll.sh`. Everything the command line and the dashboard do goes through it.

## A first request

Make a [token](/docs/access/tokens) and send it in the `Authorization` header:

```sh
curl https://api.roll.sh/v1/apps/services -H "Authorization: Bearer $ROLL_TOKEN"
```

Bodies and answers are JSON:

```sh
curl https://api.roll.sh/v1/redis/databases -H "Authorization: Bearer $ROLL_TOKEN" -H "Content-Type: application/json" -d '{"name": "cache"}'
```

## The OpenAPI file

[roll.sh/docs/apps-openapi.json](/docs/apps-openapi.json) describes the apps API in OpenAPI: services, environments, deployments, variables, domains and logs. Load it into a client generator or give it to your agent.

The other products have no OpenAPI file yet. For those, the command line with `--json` gives the same answers as the API:

```sh
roll redis list --json
```

A client can find these files by itself at [/.well-known/api-catalog](/.well-known/api-catalog), as RFC 9727 describes.

## Where each product is

| Product | Path |
| --- | --- |
| Apps | `/v1/apps` |
| Redis | `/v1/redis` |
| Search | `/v1/search` |
| Secrets | `/v1/secrets` |
| Previews | `/v1/previews` |
| Code, agents and sandboxes | `/v1/code` |
| Projects | `/v1/workspace` |
| Tokens and approvals | `/v1/access` |
| MCP | `/v1/mcp` |

Redis commands and searches don't go to this address. They go to the database's or the cluster's own, as [Redis over HTTP](/docs/redis/rest) and [Make a search cluster](/docs/search/create) show.

## Errors

Every error has a sentence for people in `error`. Many have a `code` for programs too:

```json
{
  "error": "the project reached its spending limit for this month",
  "code": "spend_limit"
}
```

Decide by `code` or by the status, never by the words in `error`, which change.

| Status | What it means | What to do |
| --- | --- | --- |
| 400 | Something in the request is wrong. `error` names the field | Fix it |
| 401 | No token, or one that doesn't work any more | Sign in again |
| 403 | The token may not do this, or a person has to approve it first | See [approvals](/docs/access/approvals#what-a-program-sees) |
| 404 | It isn't there, or isn't yours | Check the id |
| 409 | It can't be done as things are now. `code` says why | See [the codes](/docs/reference/problems#codes-from-the-api) |
| 413 | The body is too large | Send less |
| 429 | Too many requests | Wait the seconds in `Retry-After` |
| 503 | roll can't answer just now | Try again shortly |

## Small things to know

- Times in the apps API are Unix milliseconds. Redis and search use seconds.
- Ids start with what they are: `prj_` a project, `svc_` an app, `dep_` a deployment, `rdb_` a Redis database, `srch_` a search cluster, `tok_` a token.
- Logs and builds that are followed come as server-sent events.
- Send an `Idempotency-Key` header with a deploy, and sending it twice deploys once.
- A field a request doesn't know is an error. Nothing is dropped in silence.
