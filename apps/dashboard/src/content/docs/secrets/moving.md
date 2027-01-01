---
title: Move from Doppler or .env files
name: Moving here
description: Bring every project and environment from Doppler or from .env files to roll, check that nothing is missing, and switch without a gap.
---

`roll secrets import` copies values in and leaves the source as it is. A key that already exists on roll is skipped unless you add `--overwrite`.

## From Doppler

Make a token in Doppler that may read the project. See first what would come over. This prints names and never a value:

```sh
export DOPPLER_TOKEN=...
roll secrets import --from doppler --source shop --all-environments --map dev=development,stg=staging,prd=production --create-environments --dry-run -p shop
```

- `--source` is Doppler's project
- `--map` says which of Doppler's configs goes to which environment here. One you don't name goes to an environment of the same name.
- `--create-environments` makes the ones that are missing

Run it again without `--dry-run` to copy.

For one config only:

```sh
roll secrets import --from doppler --source shop/prd -e production -p shop
```

Then check the copy. It compares both sides without printing a value and writes nothing:

```sh
roll secrets import --from doppler --source shop/prd -e production -p shop --check
```

### Change your commands

| With Doppler | With roll |
| --- | --- |
| `doppler setup` | `roll secrets setup` |
| `doppler run -- npm start` | `roll run -- npm start` |
| `doppler secrets` | `roll secrets ls` |
| `doppler secrets set KEY=value` | `roll secrets set KEY=value` |
| `doppler secrets download --format json` | `roll secrets export --format json` |

## From .env files

```sh
roll secrets import .env -p shop -e development
roll secrets import .env.production -p shop -e production
```

Compare a file with what's on roll, by name:

```sh
roll secrets diff --file .env.production -e production -p shop
```

Then start your program with `roll run -- <command>` and delete the files. If one was ever committed, its values are in the repository's history, so make new ones at the services they belong to.

## From somewhere else

`--from` also takes `vault`, `infisical`, `aws`, `aws-parameter-store`, `1password`, `bitwarden`, `gcp` and `azure`. [The command's help](/docs/cli/secrets#roll-secrets-import) says what each one reads and which login it uses.

## Switch over

1. Copy the values, and check them.
2. Move one program to `roll run`, or deploy the app on roll, and see that it works.
3. Do the same with the others, one at a time.
4. Copy once more with `--overwrite` if somebody changed values at the old place meanwhile.
5. Revoke the old tokens last.
