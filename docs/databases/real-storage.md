# Trying the storage on a real S3 endpoint

`crates/storage-check` drives `tenant-log`, `sqlite-store` and `kv-store` against a real endpoint, with the client that
production uses. Everything else that tests them runs on a model in memory or a directory.

## What it does

| Check | What it looks at |
| --- | --- |
| `rules` | `If-None-Match`, `If-Match`, 404, one ETag everywhere; how `pg_storage::Objects` reads each answer |
| `races` | 16 writers of one key: one wins. A large and a small create at once, and a large and a small replace. A segment sent twice at once. Deletes in between |
| `lists` | 1,105 keys listed right after they were written, from a key on, after deletes; an index listed once the segment deleted after it is gone; ranges; reads after overwrites |
| `large` | 48 MB in one request and in parts |
| `trouble` | 15 databases commit while writes are answered 503 or 409, stored without an answer, or sent twice |
| `contest` | two processes take one database from each other for 15 seconds; every answer is checked |
| `killed` | a process that commits to 12 databases gets `kill -9`, five times |
| `parts` | `kill -9` while a layer is stored in parts, and what that leaves |
| `garbage` | collection with a quarantine of 6 seconds: what is alive stays whole |
| `commits` | p50, p99, requests and dollars at 1 and 64 writers |
| `wakes` | the same for waking, the first read and the first commit, at 1 and 64 MB |

At the end it prints every status and error code the endpoint answered with, by kind of request, and how long requests
took. Refused, lost and doubled requests in `trouble` are made by the program, with the codes and bodies S3 documents: nobody
can make S3 answer 503 or 409 at will. Over plain HTTP they come from a listener of its own, so the client reads them off
the wire; they aren't in the table. What S3 says by itself is.

**Its bounds.** Every request of all its processes is counted where it goes out, retries included, and refused beyond
`--requests` (40,000) or `--mb` (4,000, sent and read together). Another process says what it's going to send before it
does, so one that is killed counts for the most it can have sent. Cleaning up may add 5,000 requests. It ends within
`--minutes` (15). It can't touch a key outside `dblog-test/<run>/`: such a request is refused before it's sent.

**What it leaves: nothing.** When the checks are over nobody writes any more, also not an upload that is still tried
again. Then it removes its objects, unfinished uploads and old versions, until it finds none twice, 3 seconds apart, and
says so if something is left. After a run that was killed itself, `storage-check clean` does the same for everything
under `dblog-test/` (so not while another run is at work). In a bucket with versions it stops after its first object.

## Against a server of ours

```sh
cargo run --release -p s3-server --example serve -- --port 59100 --dir /tmp/roll-s3 &
curl --aws-sigv4 aws:amz:us-east-1:s3 --user rollmain:rollmainsecret0123456789 -X PUT http://127.0.0.1:59100/roll-check   # once
ROLL_E2E_S3_BUCKET=roll-check ROLL_E2E_S3_ENDPOINT=http://127.0.0.1:59100 \
AWS_ACCESS_KEY_ID=rollmain AWS_SECRET_ACCESS_KEY=rollmainsecret0123456789 \
  cargo run --release -p storage-check
```

## What came of it

2026-12-27, a shared 4 vCPU cloud machine with the server beside the program. **AWS itself hasn't been asked yet.**

Every check of `rules` to `garbage` was right on roll's own server, versitygw 1.12.0 and SeaweedFS (its release of 2026-12-21).
(In the first two runs `lists` failed through a mistake of its own.) Conditional writes behave as S3 documents them on all
three. They never answered 409 or 503 by themselves, so what S3 really sends then is known only from its documentation.

| | roll's server | versitygw | SeaweedFS |
| --- | ---: | ---: | ---: |
| Commits told before `kill -9`, all there | 147; 5,055 | 4,724 | 4,610 |
| Two processes on one database: commits told, all there | 113; 1,012 | 557 | 901 |
| `trouble`: refused with 503, with 409, unanswered, doubled | 35, –, 23, 61; 35, 25, 17, 34 | 15, –, 18, 42 | 22, 41, 22, 35 |
| A whole run | 9,914 requests, $0.03 | 26,538, $0.05 | 22,237, $0.06 |

Roll's server had its data on a disk whose writes take up to 5 seconds, and in memory the second time. Also in memory:

| | commits/s | p50 | p99 | requests a commit | $ a million |
| --- | ---: | ---: | ---: | --- | ---: |
| 1 database, 1 writer: log, sqlite, mysql | 27, 34, 40 | 27, 22, 22 ms | 227, 285, 65 ms | 1 PUT | 5.0 to 5.2 |
| 64 databases, 1 writer each | 2,110, 1,840, 2,033 | 24, 26, 23 ms | 87, 199, 209 ms | 0.02 PUT | 0.08 |
| 1 mysql database, 64 writers | 1,937 | 25 ms | 125 ms | 0.02 PUT | 0.10 |

| Wake of a sleeping database | open p50 | and first read p50 | requests | $ a million | then the first commit p50 |
| --- | ---: | ---: | --- | ---: | ---: |
| sqlite, 2 MB and 134 MB | 10, 10 ms | 22, 36 ms | 3 GET | 1.20 | 15, 15 ms |
| mysql, 2 MB and 131 MB | 14, 19 ms | 48, 35 ms | 7.4, 3.4 GET | 2.95, 1.36 | 21, 16 ms |

Requests and dollars are what S3 would count; the times are this machine's, not S3's. The cost table of
[the design](README.md#what-a-write-costs) holds: $5 for a million commits that share their upload with nobody, cents for
those that do. Its $0.40 for a wake is the log's part alone; with the first row it's $1.20 to $2.95. (The small mysql
database costs more because each wake here also commits 4 KB, which the next ones replay.)

**What closing costs.** The log keeps 16 MB of what was committed, for all databases of a node, so that closing one needn't read
its history back out of the shared segments. Beyond that each commit costs a GET at the close. 64 sqlite databases that
had written 100 MB of pages that don't pack took 254 GETs each to close, $0.40 for a million commits: five times what
the commits themselves cost, which shared their uploads. Rows that fit (64 mysql databases, some 250 small commits each) took
0.7.

Nothing changes for that now (decided 2026-12-27). Both products store their state before a close, so what is read back is
only for the history. **Calculated** from the numbers above, for commits of 6.2 KB, not measured:

- *What it is worth.* $0.40 once for a million such commits, whose history costs $0.14 to store, every month.
- *If it ever shows on a bill:* write history out early, once the 16 MB are full. One PUT costs as much as 12.5 GETs. With 64 busy
  databases on a node it would hold some 40 commits: $0.12 a million. From about 200 on it holds 13 or fewer and gains
  nothing, so there it has to stay as it is.
- *Not worth it:* one ranged read for neighbours in a segment (a database usually has one piece in each), and
  closing the databases of a segment together ($0.006 a million, but only when a node shuts down). Leaving the
  commits in the shared segments would cost no request, but then databases that sleep are no longer free for the
  collection of garbage, and the rules that keep acknowledged commits would need a new proof.

## Against AWS

**Not run yet. It needs the user's yes, and a bucket and a key of its own.** Never the fleet's bucket or keys.

A new, empty bucket without versions that blocks all public access (all four settings), in the region the fleet is in,
and a machine in that region: from elsewhere the
latencies are those of the way there. The policy of the key (`BUCKET` twice):

```json
{
  "Version": "2012-10-17",
  "Statement": [
    { "Effect": "Allow",
      "Action": ["s3:ListBucket", "s3:ListBucketMultipartUploads", "s3:ListBucketVersions"],
      "Resource": "arn:aws:s3:::BUCKET" },
    { "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:AbortMultipartUpload"],
      "Resource": "arn:aws:s3:::BUCKET/dblog-test/*" }
  ]
}
```

`s3:ListBucket` has no condition on `s3:prefix` on purpose: S3 answers 404 for a key that isn't there only to who may
list the bucket, and 403 otherwise. The program asks that first and stops if it's 403. `s3:ListBucketVersions` is only for
looking whether old versions are left; without it the program says that it couldn't look.

```sh
env -u ROLL_E2E_S3_ENDPOINT ROLL_E2E_S3_BUCKET=BUCKET AWS_REGION=REGION \
AWS_ACCESS_KEY_ID=… AWS_SECRET_ACCESS_KEY=… \
  cargo run --release -p storage-check -- --aws --requests 40000 --mb 4000 --minutes 15
```

If it was killed: the same with `-- --aws clean`. Afterwards delete the bucket and the key.

**It costs at most $0.60**, at the list prices of us-east-1: 45,000 requests (cleaning up included) as if each were a
PUT, $0.23; and 4 GB read as if all of them went to the internet, $0.36. What it stores is there for minutes, less than
a cent. From a machine in the region reading is free, so at most $0.23.
