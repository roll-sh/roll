---
title: Keep one sandbox for a whole task
name: One for a whole task
description: Make a sandbox, run many commands in it, copy files, leave a server running and open its port in your browser, then delete it.
---

Make one sandbox and use it until the task is done. What you install stays, so the second run is much faster than the first.

```sh
roll sandbox create shop
roll sandbox run --in shop -- "npm ci && npm test"
```

`run --in` sends your folder again and runs the command there. The sandbox stays afterwards.

## Run a command without sending files

```sh
roll sandbox exec shop -- uname -a
roll sandbox exec shop --cwd app -- npm test
```

Without `--cwd`, a command starts in the home folder.

## Leave something running

`-d` starts a command and gives you your terminal back. This suits a long job, which goes on when your computer sleeps.

```sh
roll sandbox exec shop -d -- npm run dev
roll sandbox runs shop
roll sandbox logs shop -f
roll sandbox kill shop srn_123
```

`runs` lists the commands with their ids, `logs -f` follows the newest, and `kill` stops one.

## Open a port in your browser

When a command in the sandbox listens on a port, the port gets an address of its own, `https://sbx-<sandbox>-<port>.roll.site`. Open the sandbox in the [dashboard](/dashboard/agents) to find it. Only you and your organisation can open it, until you press **Make public** there.

## Copy files

```sh
roll sandbox cp ./data shop:~/app
roll sandbox cp shop:~/app/dist .
```

## How long it lives

A sandbox goes to sleep after 30 minutes with nothing going on. It keeps its files, and the next command wakes it. One that nobody has used for 3 days is deleted.

```sh
roll sandbox create shop --temporary
roll sandbox create shop --delete-after 12h
roll sandbox create shop --keep
```

- `--temporary` deletes it after 30 idle minutes, with no sleep first
- `--delete-after` changes the 3 days
- `--keep` keeps it until you delete it

`roll sandbox keep shop` keeps one you have already made.

## Delete it

```sh
roll sandbox rm shop
```

Everything on it goes. Copy or push what you need first.

## If it says it's older than its commands

```sh
roll sandbox update shop
```

This moves the sandbox to roll's newest version. Its files stay, and what runs on it ends.
