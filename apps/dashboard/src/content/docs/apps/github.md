---
title: Deploy from GitHub or another Git repository
name: From GitHub
description: Connect a GitHub repository so each push to a branch goes live, or deploy any Git URL. Choose the branch and the folder, and wait for your tests.
---

When an app comes from a repository, each push to its branch builds and goes live. You can connect GitHub in the dashboard, or give roll any Git URL from the command line.

## Connect GitHub in the dashboard

1. Open your project in the [dashboard](/dashboard) and press **Add**.
2. Press **Continue with GitHub**. GitHub asks which account or organisation roll may read, and which of its repositories.
3. Choose the repository. roll looks at it, suggests the app or apps in it, and deploys them when you say so.

If a repository isn't in the list, press **Add repositories on GitHub** and allow it there.

## Deploy a Git URL

```sh
roll apps create site -p shop --git https://github.com/acme/site --branch main
```

- `--branch` is the branch that goes live. Without it, it's the repository's default branch.
- `--root apps/web` builds one folder of the repository

The first deploy starts at once. Watch it:

```sh
roll logs --build latest -f -s site
```

For a private repository, give a user name and send a token on standard input, so the token isn't in your shell's history:

```sh
roll apps create site -p shop --git https://github.com/acme/site --git-username ada < token.txt
```

## Use the folder's app without naming it

In your checkout, link the folder to the app once. Then `roll logs`, `roll deploy` and the others know which app you mean.

```sh
roll apps use site -p shop
```

## Deploy again, or one commit

```sh
roll deploy -s site
roll deploy -s site --revision 4f2c9d1
```

## Wait for your tests

With this, a push goes live only after the checks of its commit have passed.

```sh
roll apps env -s site --wait-for-ci true
```

## Follow another branch for staging

```sh
roll apps env -s site -e staging --branch develop --variables-from production
```

Each push to `develop` now deploys to staging, which has its own address and its own variables. [Projects and environments](/docs/start/projects) explains environments.

## Deploy a push only when it touches your app

In a repository with several apps, name the paths that matter to this one:

```sh
roll apps set -s site --watch "apps/web/**,packages/ui/**"
```

## Stop deploying on push

```sh
roll apps env -s site --no-branch
```

After that, `roll deploy -s site` deploys when you want it.
