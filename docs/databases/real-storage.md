# Trying the storage on a real S3 endpoint

`crates/storage-check` drives `tenant-log`, `sqlite-store` and `kv-store` against a real endpoint, with the client that
production uses. Everything else that tests them runs on a model in memory or a directory.

## What it does

| Check | What it looks at |
| --- | --- |
| `rules` | `If-None-Match`, `If-Match`, 404, one ETag everywhere; how `pg_storage::Objects` reads each answer |
| `races` | 16 writers of one key: one wins. A large and a small create at once. A segment sent twice at once. Deletes in between |
| `lists` | 1,105 keys listed right after they were written, from a key on, after deletes; ranges; reads after overwrites |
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
curl --aws-sigv4 aws:amz:us-east-1:s3 --user rollmain:rollmainsecret0123456789 -X PUT http://127.0.0.1:59100/b   # once
ROLL_E2E_S3_BUCKET=b ROLL_E2E_S3_ENDPOINT=http://127.0.0.1:59100 \
AWS_ACCESS_KEY_ID=rollmain AWS_SECRET_ACCESS_KEY=rollmainsecret0123456789 \
  cargo run --release -p storage-check
```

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
