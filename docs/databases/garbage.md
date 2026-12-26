# When garbage collection stops

roll sqlite and roll mysql delete what nobody needs any more once a day at most
(`tenant-log/src/gc.rs`). A pass that finds two lists that have to agree and don't (the crate's
documentation, "What has to agree") **stops and deletes nothing**, and so does every pass after it.

## How you hear of it

- An error in the log of the node that did it, every hour: `garbage collection of roll sqlite and
  roll mysql stopped until someone has looked`, with `why`. Set an alarm on that line.
- `Catalog::garbage_stopped_ms` says since when, on any node. It is over with the first pass that ends well.

## What it means meanwhile

Databases go on as usual: nothing that serves them reads what a pass writes. But nothing is deleted:

- Storage grows by all that is written and dropped, the log's segments first. A node that commits
  without a break adds 1.7 million a day.
- Databases purged from the trash stay in the bucket, so their ids stay taken, and history past its time stays.
- A pass takes longer every day, since it starts over. Its memory doesn't grow with it.

There is no hurry of hours, but don't leave it for weeks.

## What to do

**Don't delete anything by hand, and don't delete the book** (`dblog/gc/book.zst`): the next pass then
finds again what the last ones knew, but notes in segments that are gone are lost.

1. Read `why`. It names the object or the database.
2. Find out how that came about before you change anything. Something deleted from the bucket by hand, a
   lifecycle rule on it, a copy of the bucket that isn't whole, or a bug in `tenant-log`.
3. Put it right:

| `why` | Then |
| --- | --- |
| `the index of segment … is gone`, `… index … is gone` | Restore `dblog/idx/<log>/<number>.zst` from the bucket's versions, if it has them. Else every database that was open on that node since has to be opened and closed once: then none names that log, but the segments without an index stay, and the pass stops until they are gone. That is for someone who knows the crate. |
| `… needs segment …, which is gone`, `… needs …, which is gone` | That database has lost data. Restore the object from the bucket's versions. If there are none, restore the database to a moment before (it may work, history has its own objects), and purge the damaged one. |
| `… was branched from …, which doesn't know that` | Put an empty object at `dblog/t/<parent>/b/<branch>`. If the parent's manifest is gone too, the branch may have lost what they shared: open it and read it whole. |
| `… has frames in segments, but names no log`, `… which nothing else says`, `… which its owner doesn't know` | A bug. Keep the manifest (`dblog/t/<database>/manifest.json`) and the book, and tell whoever works on `tenant-log`. |

4. The next pass, within an hour, says whether all is well.
