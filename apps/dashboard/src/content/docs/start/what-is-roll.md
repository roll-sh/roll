---
title: What roll is
description: roll runs apps, coding agents in sandboxes, Redis and search, and keeps your secrets. What you can use today, what isn't open yet, and where to begin.
---

roll is a place to run software. It puts apps online from a folder or a repository, gives coding agents computers to work on, runs Redis and Elasticsearch-compatible search, and keeps the passwords and keys all of them need. What you don't use goes to sleep, and sleeping things cost little or nothing.

You work with it in three ways, and they do the same things: the `roll` command line, the dashboard at [roll.sh/dashboard](/dashboard), and an MCP server your coding agent signs in to.

## What you can use today

These are open to everyone who has been let in to the beta.

| Product | What it does | Start here |
| --- | --- | --- |
| Apps | Builds and runs web apps, workers and scheduled jobs | [Deploy a folder](/docs/apps/deploy) |
| Sandboxes | Linux computers for a command, a whole task or a coding agent | [Run one command](/docs/sandboxes/one-command) |
| Redis | A Valkey-compatible Redis with a REST API, copies and seven days of history | [Make a database](/docs/redis/create) |
| Search | Clusters that speak the Elasticsearch or OpenSearch API | [Make a cluster](/docs/search/create) |
| Secrets | Environment variables and keys, by project and environment | [Getting started](/docs/secrets/getting-started) |
| Previews | A running copy of the app for each branch or pull request | [Previews](/docs/more/previews) |
| Gateway | One address for your AI subscriptions and API keys | [Set up the gateway](/docs/more/gateway) |
| Code | Git repositories, changes and a merge queue | [roll code commands](/docs/cli/code) |
| Access and MCP | What a person, a token or an agent may do | [Connect your agent](/docs/access/connect) |

## What isn't open yet

Postgres, NoSQL, object storage, streams, queues and tasks exist but aren't open to customers. When you try to make one, roll refuses and says so. If your app needs Postgres, keep the one you have and give the app its address as a [variable](/docs/apps/variables).

CI on roll's own machines is open to a few organisations so far. You can already run checks [on a computer of your own](/docs/more/ci).

## Where to begin

If you use a coding agent, [set up with your agent](/docs/start/with-your-agent). It installs roll, signs you in and deploys what you have, and you answer one question and press one button.

If you'd rather type the commands yourself, [set up by hand](/docs/start/by-hand) takes three.

## Reading these docs from an agent

Every page here is also plain Markdown: add `.md` to its address, as in `https://roll.sh/docs/apps/deploy.md`. The list of all of them is at [roll.sh/docs/llms.txt](/docs/llms.txt), and the whole site in one file at [roll.sh/llms-full.txt](/llms-full.txt).
