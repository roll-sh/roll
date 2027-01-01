---
title: Deploy a Dockerfile or an image
name: A Dockerfile or image
description: roll builds the Dockerfile in your folder, or runs a public or private image. Ports, processor architecture, registry logins and images built on your computer.
---

If there is a `Dockerfile` in the folder, `roll up` builds and runs it. You can also run an image that already exists, without any source code.

## Build a Dockerfile

```sh
roll up
```

Two things have to be right in the image:

- The app listens on `0.0.0.0` at the port in `PORT`.
- The image runs on ARM64 (`linux/arm64`), because that's what roll's app servers are. Official images such as `node`, `python` and `nginx` have it. roll builds on ARM64 too, so a Dockerfile made from them works as it is.

If the file has another name or place:

```sh
roll apps set --dockerfile deploy/Dockerfile.prod
```

`roll apps set --stage <name>` builds one stage of a Dockerfile with several.

### Downloads in a Dockerfile

A line that downloads with `ADD https://…` fails. Use `RUN curl` in its place:

```dockerfile
RUN curl -fsSLo /usr/local/bin/tini https://example.com/tini && chmod +x /usr/local/bin/tini
```

## Run an image

```sh
roll apps create proxy -p shop --image nginx:1.27 --port 80
```

`--port` is the port the image listens on. To run a newer one later:

```sh
roll deploy -s proxy --image nginx:1.28
```

## An image in a private registry

Save the login first. The password or token comes on standard input.

```sh
roll apps registry -s proxy --username ada < token.txt
```

## An image you built on your computer

This sends an image from your own Docker to roll, with no registry between them. Build it for ARM64:

```sh
docker build --platform linux/arm64 -t web:dev .
roll deploy -s web --local-image web:dev
```

## Keep files that matter somewhere else

A container's disk is empty again each time it starts, and apps on roll.sh don't have lasting disks yet. Put uploads in object storage and data in a database. [Redis](/docs/redis/create) is on roll. For a database such as MySQL or Postgres, use the one you have and set its address as a [variable](/docs/apps/variables).
