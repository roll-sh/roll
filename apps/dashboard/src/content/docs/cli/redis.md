---
title: "roll redis"
description: "Every command for Redis databases: create, connect, copy, go back in time and delete."
---

The 15 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll redis list

List Redis databases.

```text
roll redis list [OPTIONS]
```

## roll redis create

Create a database.

```text
roll redis create [OPTIONS] <NAME>
```

- `--memory <MEMORY>`: Memory limit in MiB (maxmemory)
- `--eviction <EVICTION>`: maxmemory-policy, e.g. allkeys-lru
- `--durability <DURABILITY>`: `async` (default; durable within ~1s) or `sync` (replies wait for object storage)
- `--idle <IDLE>`: Seconds without clients before scaling to zero; 0 = always on
- `--project <PROJECT>`: Make it in this workspace project (id or name): your role there decides. Without it, in the project of the app this directory is linked to, if it is to one

## roll redis show

Show a database: state, connection details, replicas.

```text
roll redis show [OPTIONS] <DB>
```

## roll redis set

Change settings (applied live).

```text
roll redis set [OPTIONS] <DB>
```

- `--memory <MEMORY>`
- `--eviction <EVICTION>`
- `--durability <DURABILITY>`
- `--idle <IDLE>`
- `--retention <RETENTION>`: Point-in-time restore window, e.g. 24h or 7d
- `--rename <RENAME>`

## roll redis delete

Delete a database.

```text
roll redis delete [OPTIONS] <DB>
```

## roll redis url

Print the `redis://` URL.

```text
roll redis url [OPTIONS] <DB>
```

## roll redis rest

Print the REST URL and token (for @upstash/redis and plain HTTP).

```text
roll redis rest [OPTIONS] <DB>
```

## roll redis branch

Branch a database: an instant copy, optionally of a past point in time.

```text
roll redis branch [OPTIONS] <DB> <NAME>
```

- `--at <AT>`: Unix seconds, or how long ago (30s, 15m, 2h, 1d)

## roll redis restore

Restore a database in place to a point in time (clients reconnect to the restored state).

```text
roll redis restore [OPTIONS] --at <AT> <DB>
```

- `--at <AT>`: Unix seconds, or how long ago (30s, 15m, 2h, 1d)

## roll redis replica

Add a read replica.

```text
roll redis replica [OPTIONS] <DB>
```

## roll redis replica-delete

Delete a read replica.

```text
roll redis replica-delete [OPTIONS] <ID>
```

## roll redis rotate-password

New password (existing connections stay up).

```text
roll redis rotate-password [OPTIONS] <DB>
```

## roll redis unload

Scale to zero now.

```text
roll redis unload [OPTIONS] <DB>
```

## roll redis usage

Usage and AWS cost estimate (with the ElastiCache Serverless equivalent).

```text
roll redis usage [OPTIONS] <DB>
```

- `--days <DAYS>`: [default: 30]

## roll redis cli

Run a command, e.g. `roll redis cli cache SET k v`.

```text
roll redis cli [OPTIONS] <DB> <COMMAND>...
```
