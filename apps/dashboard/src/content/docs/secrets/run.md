---
title: Run a command with your secrets
name: roll run
description: roll run starts any command with an environment's secrets as variables, without a .env file. Other environments, restarts on change, and working offline.
---

Put `roll run --` in front of a command, and it gets the environment's secrets as environment variables.

```sh
roll run -- npm run dev
```

Nothing is written to your disk. When the command ends, the values are gone.

It uses the project and environment you chose with `roll secrets setup` in this folder. To name them:

```sh
roll run -p shop -e staging -- npm start
```

## Which value wins

A variable that is already set in your shell wins over the secret of the same name. Add `--override` to turn that around.

Some names can change how programs on your computer behave, such as `PATH`, `NODE_OPTIONS` and those that start with `GIT_`. roll leaves these out and says so. Allow one you trust with `--allow NODE_OPTIONS`.

## Your own value for one key

When you need another value than the rest of the team, set a personal one. Only you get it.

```sh
roll secrets set DATABASE_URL=postgres://localhost/shop --personal
```

## A local file on top

```sh
roll run --env-file .env.local -- npm run dev
```

The entries of the file win over the environment's.

## Restart when a secret changes

```sh
roll run --watch -- node server.js
```

roll looks every 5 seconds and restarts the command after a change.

## When roll can't be reached

```sh
roll run --fallback .roll-fallback -- npm start
```

roll keeps an encrypted copy of the values in that file and starts from it when it can't reach roll. A copy older than 7 days isn't used. Put the file in `.gitignore`.

## Write a file after all

Some tools only read files:

```sh
roll secrets export --format dotenv > .env
roll secrets export --format json
```

The other formats are `shell`, `yaml`, `docker` and `kubernetes`. Delete the file when you're done with it.
