---
title: Run CI on roll
name: CI
description: Run GitHub Actions jobs on roll's machines, which is open to a few organisations so far, or run roll's own checks on a computer of yours.
---

There are two ways. GitHub Actions jobs can run on roll's machines. That is open to a few organisations so far, and the dashboard says whether yours is one. roll's own checks, for a repository on roll, can run on a computer of yours today.

## GitHub Actions on roll's machines

Your workflows stay as they are, and so does your repository on GitHub. Only the machine changes. It works for repositories of a GitHub organisation, not of a personal account.

1. Open [CI on your home page](/dashboard?ci) and connect your GitHub organisation. GitHub asks you to confirm.
2. Turn it on for your name or your team's name on roll:

```sh
roll ci actions acme on
```

3. Change one line of a job:

```yaml
jobs:
  test:
    runs-on: roll
```

If roll answers that it isn't available for you yet, leave your workflows as they are.

| `runs-on` | vCPU | Memory | A minute |
| --- | --- | --- | --- |
| `roll-1` | 1 | 4 GB | $0.0006 |
| `roll` | 2 | 8 GB | $0.0012 |
| `roll-4` | 4 | 16 GB | $0.0024 |
| `roll-8` | 8 | 32 GB | $0.0048 |
| `roll-16` | 16 | 64 GB | $0.0096 |

The machines run Ubuntu 24.04 on x86-64 with a 100 GB disk. The Free plan includes 2,000 minutes a month.

To move a job back, change the line again. `roll ci actions acme off` turns it off for everyone.

## Your own computer as a runner

This runs the checks of a repository that is on roll. They're written in its `roll.toml`. The computer needs Docker, on Linux or macOS. It opens one connection to roll, and nothing connects to it from outside.

```sh
roll ci runner add acme office
roll ci runner enable acme/shop office
```

`add` prints a token once. On the computer itself:

```sh
export ROLL_CI_RUNNER_TOKEN=...
roll ci runner up --slots 2
```

`--slots` is how many jobs run at once.

## See what ran

```sh
roll ci runs acme/shop
roll ci usage acme
```

[All CI commands](/docs/cli/ci) are in the reference.
