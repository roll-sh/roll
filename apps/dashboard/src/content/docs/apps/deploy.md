---
title: Deploy a folder
description: Put the folder you're in online with one command. What roll detects, what it uploads, and how to change the build, the port and the size.
---

Run `roll up` in the folder that holds your code. roll builds it, starts it and prints its address, which looks like `https://<name>.up.roll.site`.

```sh
roll up
```

You need the command line and a login first. [Set up by hand](/docs/start/by-hand) has both.

## 1. Make sure your app listens on the right port

Your app has to listen on address `0.0.0.0` at the port in the variable `PORT`. roll sets `PORT`. In Node:

```js
server.listen(process.env.PORT ?? 3000, "0.0.0.0");
```

An app that listens on `localhost` or on a fixed port builds and then fails its health check.

## 2. See what roll makes of it

This reads the folder and prints the language, the install, build and start commands, the port and the Dockerfile. Nothing is uploaded.

```sh
roll apps plan . --dockerfile
```

roll uses a `Dockerfile` if there is one. Without it, it knows Node, Python, Go, Rust, Ruby, PHP, Java and static sites, and their common frameworks, such as Next.js, Astro, Django, FastAPI, Rails and Laravel.

## 3. Deploy

```sh
roll up
```

The first time, in a terminal, it asks which project the app belongs to, whether to make and link a Redis database if your code uses one, and whether to take the variables in your `.env`. Then it uploads the folder, shows the build and prints the address once the app answers.

Where nobody can answer, in a script or from an agent, it asks nothing. It makes a project named after the folder and leaves variables to you.

Run `roll up` again to deploy again. The folder remembers its app.

## What gets uploaded

roll uploads what git would commit, and leaves out what `.gitignore`, `.dockerignore` and `.rollignore` name. It never uploads a `.env` file.

## Change how it builds and runs

Settings are changed with `roll apps set`, and the next deploy uses them. A setting given as `none` goes back to what roll detects.

```sh
roll apps set --build-command "npm run build" --start "node dist/server.js"
roll apps set --pre-deploy "npm run migrate"
roll apps set --health /healthz
roll apps set --cpu 1 --memory 1024
```

- `--pre-deploy` runs once for each deploy, before the new version takes over. If it fails, the old version stays.
- `--health` is a path that has to answer before a new version gets visitors. Without it, roll waits for the port to open.
- `--cpu` is in vCPU and `--memory` in MB. An app starts with 0.5 and 512.

## Deploy without putting it live

```sh
roll up --no-traffic
```

The new version gets an address of its own, and your visitors stay on the old one. `roll apps rollback <deployment>` with the id it prints puts it live.

## Several apps in one repository

Describe them in a `roll.toml` at the top of the repository, each in its own folder:

```toml
[apps.web]
root = "apps/web"

[apps.api]
root = "apps/api"
```

```sh
roll up --all --dry-run
roll up --all
```

The first command prints the plan and changes nothing. The second makes what's missing and deploys all of them.

## If it fails

`roll up` prints the build's log. To read it again, or to see why a deployment failed:

```sh
roll logs --build latest
roll apps deploys
```

[Problems and what they mean](/docs/reference/problems) lists the common ones.
