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
| `the index of its segment … is gone`, `… index … is gone` | Restore `dblog/idx/<log>/<number>.zst` from the bucket's versions. If it has none, that log stays as it is for good: it costs its storage and nothing else. |
| `it needs segment …, which is gone`, `it needs …, which is gone` (or `unreadable`) | That database has lost data. Restore the object from the bucket's versions. If there are none, restore the database to a moment before (it may work, history has its own objects), and purge the damaged one. |
| `its manifest is unreadable` | The one case for an older version of `dblog/t/<database>/manifest.json`: the last that is readable. Commits after it are lost, so compare its time with the database's last use, and tell its owner. |
| `it was branched from …, which doesn't know that` | Put an empty object at `dblog/t/<parent>/b/<branch>`. If the parent's manifest is gone too, the branch may have lost what they shared: open it and read it whole. |
| `it has frames in segments, but names no log`, `… which nothing else says`, `… which its owner doesn't know` | A bug. Keep the manifest (`dblog/t/<database>/manifest.json`) and the book, and tell whoever works on `tenant-log`. |

4. The next pass says whether all is well.
