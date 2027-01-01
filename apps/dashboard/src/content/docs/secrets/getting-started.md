---
title: Keep secrets on roll
name: Getting started
description: Put your project's passwords, keys and settings in one place, for development, staging and production, and give them to your code without a .env file.
---

roll secrets keeps a project's environment variables: API keys, passwords and plain settings. Each environment has its own values. Your apps on roll get them by themselves, and `roll run` gives them to a command on your computer.

## 1. Choose the project for this folder

In the folder of your code:

```sh
roll secrets setup -p shop -e development --create
```

From now on, commands in this folder mean the project `shop` and its development environment. `--create` makes the project if it isn't there. A project begins with three environments: `development`, `staging` and `production`.

## 2. Add values

Bring the `.env` file you have:

```sh
roll secrets import .env
```

Or add them one by one:

```sh
roll secrets set LOG_LEVEL=debug
roll secrets set STRIPE_KEY < stripe-key.txt
roll secrets set SESSION_SECRET --generate
```

The second reads the value from a file, so it doesn't end up in your shell's history. The third makes a random value.

See what's there. Values are hidden until you ask for them.

```sh
roll secrets ls
roll secrets get LOG_LEVEL
```

## 3. Use them

```sh
roll run -- npm run dev
```

The command gets every value as an environment variable, and nothing is written to a file. [roll run](/docs/secrets/run) has the details.

You can delete the `.env` file now. Keep a `.env.example` with names and no values, and check that nothing is missing with `roll secrets check`.

## 4. Fill the other environments

```sh
roll secrets set LOG_LEVEL=warn -e production
roll secrets diff --from development --to production
roll secrets promote --from staging --to production --dry-run
```

`diff` names the keys that differ and never shows a value. `promote` copies values from one environment to another. Without `--dry-run` it lists what it would change and asks first.

## Apps on roll get them by themselves

Every app in the project gets the values of the environment it runs in, at its next deploy. A variable set on the app itself wins over a secret of the same name. [Variables](/docs/apps/variables) are for what only one app needs.

## Production is protected

Developers in the project can't read or change production's values. Admins and owners can. To also make each change wait for a second person:

```sh
roll secrets envs protect production --approvals 1
```

Changes then become requests, which `roll secrets requests` lists.

## Go back

Every change is kept.

```sh
roll secrets history
roll secrets rollback --at 2h
```

`rollback` brings the environment back to how it was. Use `--to 12` for a certain change from the history.

## Send one value to somebody

```sh
roll secrets share STRIPE_KEY --ttl 1h
```

It prints a link that opens once and then stops working. The person who opens it needs no account.

## How values are kept

roll encrypts each value with a key of the project, and records every read and every change with who did it. `roll secrets audit` shows that record.
