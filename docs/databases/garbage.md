# When garbage isn't collected

roll sqlite and roll mysql delete what nobody needs any more once a day at most
(`tenant-log/src/gc.rs`). A pass that finds two lists that have to agree and don't (the crate's
documentation, "What has to agree") **leaves alone what that may concern**, and so does every pass
after it: a tenant's objects and those of whatever it was branched from, or a node's log. Everything
else is collected as usual.

A log whose node is gone keeps a small object or a few (fences) for thirty days after everything else in it
went. That is meant to be: the node may only be suspended, and has to find them when it wakes up.

**A machine that was suspended for more than a day should get its time before roll goes on there**, or be
started anew. If both its clocks are wrong and it was just writing a database's manifest, that database can
lose commits, acknowledged ones too (the crate's documentation, "One case rests on the clocks alone").

## How you hear of it

- An error in the log of the node that did it, once for each and pass: `garbage of roll sqlite or
  roll mysql stays until someone has looked`, with `why`. Set an alarm on that line.
- `Catalog::garbage_stopped_ms` says since when, on any node, and the metric `GarbageStoppedHours` for how
  long (README.md, "What to watch"). It's over with the first pass that
  leaves nothing alone. A pass that fails because storage does counts too, so let an alarm on this one
  wait for a day.

**Not an error:** `garbage collection leaves something alone that a newer release wrote`, or `no garbage is collected here`. During a
deploy, or after one was taken back, a node may meet a version that it doesn't know (README.md, "What a release may write"). It
deletes nothing that this may concern, and the metric doesn't count it. A node that knows the version collects it. Look into it
only if it's still there days after the last deploy: then a release wrote what the one before couldn't read. With `no garbage is
collected here` that is all garbage of both products, and so far nothing but this line in the log says so.

## What it means meanwhile

Databases go on as usual: nothing that serves them reads what a pass writes. But of what is left alone
nothing is deleted, so storage grows: a log by 1.7 million segments a day at most, if that node
writes without a break, and a tenant by what it writes and drops. A database purged from the trash
stays in the bucket if it's among them. There is no hurry of hours, but don't leave it for weeks.

## What to do

**Don't delete anything by hand, and don't delete the book** (`dblog/gc/book.zst`): the next pass then
finds again what the last ones knew, but notes in segments that are gone are lost.

**Don't put an old `manifest.json` back over one that is readable.** It is the database: every commit since
that version would be undone, and what those let go of may be gone. A database goes back to a moment
only through its own restore.

If something must be removed by hand all the same (a log that is held for good, say), be sure first that
no manifest names it: read `dblog/t/<product>/<database>/manifest.json` of **every** database, those in
the trash and deleted ones included, and look for the log's name in `run.log` and in `pieces`. Do it
while no node runs that wrote to the log, and look again after: a manifest may name it a moment
later. A log that some manifest names is part of that database.

1. Read `why`. It begins with the tenant or the log.
2. Find out how that came about before you change anything. Something deleted from the bucket by hand, a
   lifecycle rule on it, a copy of the bucket that isn't whole, or a bug in `tenant-log`.
3. Put it right:

| `why` | Then |
| --- | --- |
| `the index of its segment … is gone`, `… index … is gone` | [Bring back](#bringing-an-object-back) `dblog/idx/<log>/<number>.zst`. If it has none, that log stays as it is for good: it costs its storage and nothing else. |
| `it needs segment …, which is gone`, `it needs …, which is gone` (or `unreadable`) | That database misses data. [Bring the object back](#bringing-an-object-back). If there are none, restore the database to a moment before (it may work, history has its own objects), and purge the damaged one. |
| `its garbage … is unreadable` | No data is missing: no database needs that list any more. But it may be all that leads to garbage of the database it was branched from, so it stays, and nothing of either goes until then. [Bring the object back](#bringing-an-object-back) as it was. If there is no older version, delete this one object: what it named stays for as long as the database it was branched from does, and costs its storage and nothing else. |
| `it is unreadable: its manifest` | The one case for an older version of `dblog/t/<database>/manifest.json`: the last that is readable. Commits after it are lost, so compare its time with the database's last use, and tell its owner. |
| `it was branched from …, which doesn't know that` | Put an empty object at `dblog/t/<parent>/b/<branch>`. If the parent's manifest is gone too, the branch may have lost what they shared: open it and read it whole. |
| `it has frames in segments, but names no log`, `… which nothing else says`, `… which its owner doesn't know` | A bug. Keep the manifest (`dblog/t/<database>/manifest.json`) and the book, and tell whoever works on `tenant-log`. |

4. The next pass says whether all is well.

## A single "is missing"

If opening a database says once that an object `is missing`, and the collection of garbage has raised no alarm, **open it
again first**. A node that stood still for more than a day while another one took the database over says that
when it goes on; what it looked for was rightly gone, and the database has everything (`tenant-log/tests/between.rs`).
Bring back, restore or purge only what the alarm names.

## Bringing an object back

This needs a bucket that keeps old versions ([production-bucket.md](production-bucket.md)), and a key that may
`s3:ListBucketVersions`, `s3:GetObjectVersion`, `s3:PutObject` and `s3:DeleteObjectVersion`. `why` names a segment by its log and
number: segment 1 of `n1.19da…` is `dblog/seg/n1.19da…/0000000000000001.zst`, sixteen digits. If roll keeps its data under a
prefix in the bucket, that comes first.

```sh
B=the-bucket KEY=dblog/seg/n1.19dacafb3b7ea04b/0000000000000001.zst

# 1. What is there. It was deleted if a delete marker is the latest; its last version has the bytes.
aws s3api list-object-versions --bucket $B --prefix $KEY \
  --query '{versions: Versions[].[VersionId,LastModified,Size,ETag,IsLatest], markers: DeleteMarkers[].[VersionId,LastModified,IsLatest]}'

# 2. Take the delete marker away, with ITS version id. (With a version's id this would delete that for good.)
aws s3api delete-object --bucket $B --key $KEY --version-id THE-MARKERS-ID

# 3. It has to have the size and the ETag that step 1 showed for its last version.
aws s3api head-object --bucket $B --key $KEY --query '[ContentLength,ETag]'
```

Instead of step 2 the old version can be copied over whatever is there now. That deletes nothing, and is the
way for an object that was overwritten:

```sh
aws s3api copy-object --bucket $B --key $KEY --copy-source "$B/$KEY?versionId=THE-VERSIONS-ID"
```

Nodes needn't be stopped or started. The next pass, within a day, looks at it again, and the alarm ends if
all is well. Whoever opened the database meanwhile got an error; opened again it has every commit.

Both ways were tried on 2026-12-27 with the AWS CLI against roll's own S3 server, with a segment that a database needed:
the pass said so, the database didn't open whole, and after either way both were right again. Not on AWS yet.
