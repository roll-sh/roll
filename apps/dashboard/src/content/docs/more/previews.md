---
title: Previews for branches and pull requests
name: Previews
description: Get a running copy of your app for each branch, with its own address and its own copy of Redis, and share it with people who have no account.
---

A preview is a running copy of a project's apps for one branch. It has an address of its own and its own copy of the project's Redis and search data, so trying something there doesn't touch production.

## Turn them on

Previews are off until a project's admin turns them on:

```sh
roll preview settings shop --set enabled=true
```

From then on, a branch of a repository in the project gets a preview when somebody pushes to it. On a pull request from GitHub, roll leaves a comment with the address.

## Make one by hand

```sh
roll preview create -p shop -r acme/shop -b new-checkout --wait
```

It prints the preview once it's ready. To preview your folder as it is, with changes you haven't committed:

```sh
roll preview up -p shop
```

`roll preview up` needs the repository to be on roll.

## Open and share it

```sh
roll preview list -p shop
roll preview open pv_123 --browser
roll preview share pv_123 --hours 48 --notes
```

Anyone who has a preview's full link can open it, and nobody can without it. `open` prints that link. `share` prints one for somebody outside your team that stops working by itself, here after 48 hours. With `--notes` they can leave notes on the pages, which `roll preview notes pv_123` lists.

To let in only people who are signed in to roll and may open the project:

```sh
roll preview settings shop --set access=team
```

## Which secrets it gets

A preview gets the values of the project's `development` environment, never production's. To use another environment's:

```sh
roll preview settings shop --set secrets.base=staging
```

## Read its log

```sh
roll preview logs pv_123 -f
```

## When previews go away

A preview sleeps after 10 minutes without visitors and wakes at the next one. It's deleted after 7 days, or when its branch lands or its pull request closes. Keep one longer, or delete it:

```sh
roll preview keep pv_123
roll preview rm pv_123
```

## Choose which branches get one

```sh
roll preview settings shop --set 'branches=["feat/*"]'
roll preview settings shop --set max_previews=5
```

Write `[skip preview]` in the title of a pull request to leave it out.

## Pull requests from outside

Somebody else's fork never runs by itself, because it would run with your project's data. A person who can write to the repository approves each version of it first.

## An app that isn't on roll

Previews normally run the project's own apps. For a repository without one, describe how to run it in a `roll.toml`:

```toml
[preview]
image = "node:22-slim"
build = "npm ci && npm run build"
run = "npm start -- --port $PORT"
port = 3000
health = "/"
```

`image`, `run` and `port` are required.
