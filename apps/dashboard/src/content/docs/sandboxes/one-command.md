---
title: Run one command in a sandbox
name: Run one command
description: Send the folder you're in to a fresh Linux computer, run a build or a test there, and get the files and the exit code back.
---

`roll sandbox run` makes a sandbox, sends the folder you're in, runs your command and deletes the sandbox again. The command's output appears in your terminal, and its exit code becomes yours.

```sh
roll sandbox run -- npm test
```

Everything after `--` is the command. Use it for a long build, a large test run or code you don't trust.

## Get files back

```sh
roll sandbox run --get dist -- "npm ci && npm run build"
```

`--get` copies a file or a folder back into the folder you're in. Use it more than once for several. A command in quotes runs as a shell line, so `&&` works.

## What is sent

roll sends the folder without `.git`, `.env` files and whatever `.gitignore`, `.dockerignore` and `.rollignore` leave out. So `node_modules` stays behind, and the command has to install what it needs. To send nothing, use `--no-files`.

## Give it a variable

```sh
roll sandbox run -e NODE_ENV=test -e NPM_TOKEN -- npm test
```

With a name alone, the value comes from your own shell. Use that for secrets, so the value isn't in your history.

## Choose a size

```sh
roll sandbox sizes
roll sandbox run --size large -- cargo test
```

| Size | vCPU | Memory | Disk | An hour awake |
| --- | --- | --- | --- | --- |
| `standard` | 2 | 4 GB | 8 GB | $0.0066 |
| `large` | 4 | 8 GB | 16 GB | $0.0132 |
| `xlarge` | 4 | 16 GB | 32 GB | $0.0236 |
| `vm` | 2 | 4 GB | 8 GB | $0.0162 |
| `vm-large` | 4 | 8 GB | 16 GB | $0.0324 |

Docker runs only in `vm` and `vm-large`. Without `--size` you get `standard`.

## What is installed

Node 24, Python 3, a C and C++ compiler, CMake, `rustup`, git, `gh`, ripgrep, `jq`, `psql`, `sqlite3`, `rsync`, Claude Code and Codex. Install anything else in your command.

## Exit codes

| Code | What it means |
| --- | --- |
| 0 | The command worked |
| 124 | It ran longer than `--timeout`, which is an hour unless you say. The longest is 24 hours |
| 137 | Most often, it ran out of memory. Take a larger size |
| Anything else | The command's own |

If the command fails, the sandbox stays asleep for an hour, so you can look inside. `roll sandbox ls` shows its name. Add `--rm` to delete it even then.

## Several commands

A new sandbox for each command installs everything again each time. For more than one or two, [keep one for the whole task](/docs/sandboxes/whole-task).
