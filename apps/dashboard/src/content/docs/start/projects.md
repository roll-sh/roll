---
title: Projects and environments
description: A project holds everything one piece of software needs, its apps, databases and secrets. An environment is a copy of it, such as production or staging.
---

A project holds the things one piece of software needs: its apps, its Redis, its search cluster and its secrets. Who may see and change them is set for the whole project.

## Make a project

`roll up` makes one for you. In a terminal it asks for the project's name the first time and makes it if it's new. Where nobody can answer, in a script or from an agent, it uses a project named after the folder.

```sh
roll up
```

To make an empty one, press **New project** in the [dashboard](/dashboard). The project opens as a canvas. Press **Add**, or the `A` key, to put an app, a Redis database or a search cluster on it.

With `-p` you say which project you mean. It has to exist already when there's no terminal to ask on.

```sh
roll up -p shop
```

## Environments

An environment is a copy of the project with its own variables, its own address and its own version of the code. Every app starts with `production`. Add another with `roll apps env`:

```sh
roll apps env -e staging --branch develop --variables-from production --all-services
```

- `--branch` deploys each push to that branch there. Leave it out to deploy by hand.
- `--variables-from` starts it with another environment's variables
- `--all-services` makes it for every app in the project, and not only the one this folder is linked to

Then deploy to it:

```sh
roll up -e staging
```

Its address is different from production's. `roll apps open -e staging` opens it.

## Data in a new environment

A new environment gets its own copy of the Redis databases and search clusters its apps are linked to, so a test on staging doesn't touch production's data. The copy is made at once and costs only what changes after that. To share production's data, pass `--data none`.

## Secrets have environments too

Each project's [secrets](/docs/secrets/getting-started) start with `development`, `staging` and `production`. Production is protected: a developer can't read or change it unless an admin says so.

## Invite people

```sh
roll projects members invite ada@example.com --role developer -p shop
```

There are four roles:

| Role | What they may do in the project |
| --- | --- |
| Viewer | See apps, logs and the names of secrets, never their values |
| Developer | A viewer's, and deploy, change variables and read secrets in environments that aren't protected. Production is protected |
| Admin | Everything in the project, production included |
| Owner | An admin's, and change who the owners are |

For a team with several projects, make an organisation. Its members reach its projects.

```sh
roll org create acme
roll org invite acme ada@example.com --role member
```
