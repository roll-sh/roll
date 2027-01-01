---
title: Limits
description: Every limit on roll.sh in one place, for apps, sandboxes, Redis, search, previews, secrets and the gateway, with what happens when you reach it.
---

These are the limits on roll.sh today. Where a command can change one, it's named. Write to [team@roll.sh](mailto:team@roll.sh) if one of the others is in your way.

## Apps

| What | Limit | Change it |
| --- | --- | --- |
| Use on Free | {{apps.free}} a month for you and the organisations you made. Then those apps pause until the month ends | A paid plan |
| Processor | 4 vCPU for all copies of one app together | |
| Size to begin with | 0.5 vCPU, 512 MB | `roll apps set --cpu 1 --memory 1024` |
| Copies | 0 to 3 to begin with | `roll apps set --min 1 --max 5` |
| Requests at once in one copy, before another starts | 50 | `roll apps set --concurrency 20` |
| Sleep | After 10 minutes without requests | `roll apps set --sleep-after 3600` |
| Time to answer a request | 300 seconds, then a 504 | `roll apps set --timeout 600` |
| Time for a new version to answer its health check | 60 seconds | `roll apps set --health-timeout 120` |
| Time to finish when it's replaced | 30 seconds | `roll apps set --drain 60` |
| A cron run or a job | 1 hour | `roll apps set --timeout 7200` on the cron app |
| Schedules on one app | 20 | |
| One variable's value | 64 KB | |
| Versions kept | 10 | `roll apps deploys --pin` keeps one longer |
| A deleted app can come back for | 48 hours | |

Apps run on ARM64 processors. They have no lasting disk.

## Sandboxes

| What | Limit | Change it |
| --- | --- | --- |
| Sandboxes awake at once | Free 1, Pro 25, Team 150, Scale 750 | A larger [plan](/docs/start/beta-and-plans) |
| Sandboxes in all | Free 2, Pro 100, Team 1,000, Scale 10,000 | A larger plan |
| Awake on Free | 20 hours a month of 2 vCPU and 4 GB | A paid plan |
| Largest size | 4 vCPU, 16 GB memory, 32 GB disk | |
| Sleep | After 30 idle minutes | `--sleep-after`, up to a day |
| Deleted | After 3 days without use | `--delete-after`, or `--keep` |
| One command | 1 hour | `--timeout`, up to 24 hours |
| Commands at once in one sandbox | 24 | |
| Public ports | 32 | |

## Redis

| What | Limit | Change it |
| --- | --- | --- |
| Memory | 256 MB to begin with | `roll redis set <db> --memory 1024` |
| Connections at once | 10,000 | |
| Sleep | After 5 minutes with nobody connected | `roll redis set <db> --idle 900` |
| History | 7 days | `roll redis set <db> --retention 24h` |
| One request over HTTP | 64 MB | |
| A name | 63 letters, digits, `-` and `_` | |

## Search

| What | Limit | Change it |
| --- | --- | --- |
| Clusters | 50 for a person, 2 of them always awake | |
| Sleep | After 5 minutes without requests | `roll search clusters set <cluster> --idle 900` |
| History | 24 hours, and a snapshot a day for 14 days | |
| One search | 60 seconds | |
| A deleted cluster can come back for | 7 days | |
| A browser key | 600 requests a minute, 60 from one address | `--per-minute`, `--per-ip-per-minute` |

## Previews

| What | Limit | Change it |
| --- | --- | --- |
| Previews at once in a project | 10. More wait for their turn | `roll preview settings <project> --set max_previews=20` |
| Sleep | After 10 minutes without visitors | `--set sleep_after_s=1800` |
| Deleted | After 7 days | `--set ttl_hours=336`, or `roll preview keep` |

## Secrets

| What | Limit | Change it |
| --- | --- | --- |
| A token for secrets | 90 days | `--ttl-days` |
| A job's login with its own proof | 15 minutes | `--ttl-minutes`, 5 to 60 |
| A shared link | Opens once, for 24 hours | `--views`, `--ttl` |

## Gateway

| What | Limit |
| --- | --- |
| Requests at once | 32 for a gateway, 8 for one key |
| One request | 32 MB |

## CI on roll's machines

| What | Limit |
| --- | --- |
| Free minutes a month | 2,000 on Free, 4,000 on Pro, 20,000 on Team, 100,000 on Scale |
| Largest machine | 16 vCPU, 64 GB |
| Disk | 100 GB |
