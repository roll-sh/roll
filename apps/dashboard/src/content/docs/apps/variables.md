---
title: Set environment variables
name: Variables
description: Set, list and remove an app's environment variables, load a .env file, link Redis or search, and use the variables roll sets for you.
---

Set a variable with its name and value. It reaches the app at its next deploy, or at once with `--deploy`.

```sh
roll apps vars LOG_LEVEL=debug
roll apps vars LOG_LEVEL=debug --deploy
```

## Load a .env file

```sh
roll apps vars --from-file .env
```

Take `PORT` out of the file first. roll sets that one.

## List and remove

```sh
roll apps vars
roll apps vars --reveal
roll apps vars -u LOG_LEVEL
```

The first lists the names with their values hidden. The second prints the values, except the sealed ones.

## Sealed variables

A new variable whose name reads like a secret is sealed: the app gets it, and nobody can read it again. That goes for names that end in `_KEY` and names with `TOKEN`, `PASSWORD` or `SECRET` in them. You can still replace or remove a sealed variable.

To keep such a variable readable, name it with `--plain`. To seal another one, name it with `--seal`.

```sh
roll apps vars PUBLIC_MAP_KEY=pk_123 --plain PUBLIC_MAP_KEY
roll apps vars SMTP_LOGIN=ada --seal SMTP_LOGIN
```

## One environment's variables

Each environment has its own. Without `-e` you change production's.

```sh
roll apps vars LOG_LEVEL=debug -e staging
```

## Connect Redis or search

Link the database and not its address. roll then sets the variables, and changes them when the password changes.

```sh
roll apps link redis cache
roll apps link search shop
roll up
```

| You link | Variables the app gets |
| --- | --- |
| Redis | `REDIS_URL` |
| Search, Elasticsearch API | `ELASTICSEARCH_URL`, `ELASTICSEARCH_API_KEY` |
| Search, OpenSearch API | `OPENSEARCH_URL`, `OPENSEARCH_USERNAME`, `OPENSEARCH_PASSWORD` |

With `--prefix ORDERS` the names start with `ORDERS_`, for an app with two of the same kind.

## Values that several apps share

Keep them in the project's [secrets](/docs/secrets/getting-started). Every app in the project gets them, and you change them in one place. A variable set on the app itself wins over a secret of the same name.

## Use them on your own computer

This runs a command on your computer with the app's variables, without writing them to a file:

```sh
roll apps dev web -e staging -- npm run dev
```

## Variables roll sets

| Name | What it holds |
| --- | --- |
| `PORT` | The port your app has to listen on |
| `ROLL_PUBLIC_URL` | The app's address, with `https://` |
| `ROLL_ENVIRONMENT` | The environment, such as `production` |
| `ROLL_SERVICE`, `ROLL_SERVICE_ID` | The app's name and id |
| `ROLL_PROJECT` | The project's id |
| `ROLL_DEPLOYMENT` | The id of this deployment |
| `ROLL_INSTANCE` | The name of this running copy |
| `ROLL_GIT_COMMIT`, `ROLL_GIT_BRANCH` | The commit and the branch, for an app from a repository |
| `WEB_CONCURRENCY` | How many worker processes suit the app's size |
