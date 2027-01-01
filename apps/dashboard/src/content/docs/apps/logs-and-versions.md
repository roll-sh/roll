---
title: Read logs and go back to an older version
name: Logs and older versions
description: Follow an app's log, search it, see failed requests and slow ones, and put the previous version back with one command.
---

`roll logs -f` follows what your app prints. `roll apps rollback` puts the previous version back.

## Read the log

```sh
roll logs -f
roll logs --since 2h --grep timeout
roll logs --level error
```

The first follows new lines. The second searches the last two hours. The third shows the lines your app marked as errors, if it writes JSON or `level=` or starts its lines with `ERROR`.

To see all the apps of a project together, each line with its app's name:

```sh
roll logs --all-services -p shop -f
```

## Read the requests

```sh
roll logs --http
roll logs --http --status 5xx
roll logs --http --min-ms 1000
```

These show each request's method, path, status and time. The second keeps the failed ones, and the third the ones that took at least a second.

## Read a build's log

```sh
roll logs --build latest
```

Use a deployment's id in place of `latest` for an older one.

## Go back to an older version

```sh
roll apps deploys
roll apps rollback
```

`roll apps deploys` lists the versions. `roll apps rollback` puts back the one that was live before, and `roll apps rollback <deployment>` a certain one. Nothing is built again, so it takes as long as starting the app.

The variables come back as they were with that version. To keep today's:

```sh
roll apps rollback --keep-variables
```

roll keeps an app's last 10 versions. To keep an older one, pin it with `roll apps deploys --pin <deployment>`.

## After you went back

The next push doesn't go live by itself, so it can't put back what you just left. Deploy with `roll up` or `roll deploy` when you're ready, or let pushes go live again:

```sh
roll apps env --resume-deploys
```

## Restart without a deploy

```sh
roll apps restart
```

## Bring back a deleted app

A deleted app can come back for 48 hours, with its settings and variables.

```sh
roll apps restore --list
roll apps restore -s web
```
