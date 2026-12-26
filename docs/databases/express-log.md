# A log on S3 Express One Zone

A design note (2026-12-26), nothing of it is built. The question: should `tenant-log` write its
shared segments to S3 Express One Zone, in two zones at once, instead of to S3 Standard?

**Answer: not for the price. For the latency, once customers ask for it.** It halves what a request
costs and takes a commit from about 25 ms to under 10. But the cheapest wakes don't go through the
log at all any more, a node that is busy pays little either way, and the second copy makes fencing
harder. Everything but the segments stays on Standard.

## What it costs

us-east-1, published since April 2025:

| | Standard | One zone | Two zones |
| --- | ---: | ---: | ---: |
| 1,000 PUTs | $0.005 | $0.00113 | $0.00226 |
| a GB uploaded | – | $0.0032 | $0.0064 |
| a GB stored for a month | $0.023 | $0.11 | $0.22 |

Two PUTs with `n` bytes each cost less than one on Standard while `n` is under 430 KB:
`(0.005 - 0.00226) / 1000 / 0.0064` GB. A larger segment is cheaper on Standard. Segments live for a
day or two (the quarantine), so storage hardly counts: 0.7 cents a GB a day against 0.08.

A node that commits without a break uploads 20 segments a second (`min_gap`), 52 million a month:

| Databases that commit | Segment | Standard | Two zones |
| --- | ---: | ---: | ---: |
| 1, as fast as it can | 0.5 KB | $259 a month | $117 |
| 100, once a second each | 1 KB | $259 | $118 |
| 10,000, once a second each | 60 KB | $259 | $137 |
| 10,000, with 1 KB of incompressible data each time | 500 KB | $259 | $283 |

So at most $140 a month for a node that is busy day and night, and nothing for most nodes: one
database that commits every ten seconds costs $1.30 a month on Standard, $0.59 here. **A wake with
one or two commits doesn't change**: it writes the manifest, which stays on Standard.

The sizes assume 200 bytes a commit, packed to about a third; they are estimates, not measured.

## What it does to a commit

AWS promises single-digit milliseconds within the zone. We haven't measured it: a request to the
other zone adds the way there, about a millisecond. A commit waits for the slower of two, so its
p99 is worse than either's.

| | Standard | Two zones, expected |
| --- | ---: | ---: |
| A commit by itself, in the log | 25 ms | 5 to 10 ms |
| Under load, with `min_gap` 50 ms | 50 ms | 30 ms, mostly waiting |
| The same with `min_gap` 10 ms | – | 10 to 15 ms, at five times the PUTs: $585 a month |
| The first two commits of a wake | 25 ms | 25 ms |

The gap, not the storage, is then what a busy node's commits wait for, and shortening it spends the
savings five times over. That is the choice to offer, by database or by plan.

## Fencing over two copies

Today one create-only object decides who has a number of the log. With two buckets, X and Y, two
writers can each win one: the owner A its segment `k` in X, a new owner B its fence in Y.

**A segment is stored when both zones have it. A fence holds as soon as one has it.** Then:

- *A acknowledges `k` only with both.* If B's fence is in either, A can't have both, finds the fence
  and drops the tenant, as now.
- *B reads after its fence is somewhere.* B creates it at the first number that is free in either
  zone, and it's enough that one of the two creates succeeds. Every segment A acknowledged is before
  that number and in both zones, so B finds it in whichever it can read.
- *A segment in one zone only* was never acknowledged. It may count or not, but for everybody the
  same: B has to complete it (copy it to the other zone, create-only) before it counts it, or put its
  fence there. As it is, each reader decides by the first hole. It would become: a number is taken
  when both zones hold the same bytes; a number with one copy is *open*, and whoever needs to know
  settles it. This is a small consensus of two and the part that needs a proof and a model test.
- If X has A's segment and Y has B's fence at `k`, that is settled as a fence: A can't have
  acknowledged. A's frames for other tenants go up again under the next number, as today.

What else changes, by the documentation: directory buckets list in no order and have no
`start-after`, so a reader lists a whole prefix. The log would need short prefixes (one for each
index block). ETags are random, so "is this mine?" goes by the bytes, which it does already.
Conditional creates have to be tried against a real directory bucket first; we found no statement
about them on the pages we read.

## When a zone is lost

- *Reading:* the other copy has everything acknowledged. Nothing is lost.
- *Writing:* no segment can be stored twice, so no commit is acknowledged until the log moves. It must
  not go on with one copy: losing that zone next would lose commits.
- *Falling back:* the node starts a **new log on Standard**, and every tenant that writes to the log
  gets its manifest swapped to name it: one PUT for each at its next commit, which may carry the
  commit. The manifest names a log, so a log's name has to say where it lives. The old log is
  ended by a fence for each tenant in the zone that is left.
- *Coming back:* the same way, at the next swap of each tenant that is due anyway.
- *Both zones lost at once* loses what was committed since a tenant's last manifest: up to its
  backlog. Standard keeps three zones. A copy to Standard after some seconds would bound that, and
  costs back a good part of what was saved.

## What to do

1. Nothing now. The wake is one PUT without it, and a busy node's log is the smaller part of its bill.
2. If commits have to be faster: measure Express from our own nodes first (p50, p99, both zones,
   conditional creates), a day's work that decides the rest.
3. Then the settling of half-stored numbers with its model test, and the fallback, before anything
   else. It isn't worth having without both.
