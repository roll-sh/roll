# The production bucket's rules for `dblog/`

**A proposal: nothing here is applied.** (Point 3 is written in the template, for the stack's next update.) roll sqlite and roll mysql keep everything under `dblog/` in the
fleet's `DataBucket` (`deploy/cloud/aws/roll-cloud.yaml`). The bucket is versioned, and its rule
`noncurrent-35-days` keeps whatever was deleted or overwritten for 35 more days.

## What the 35 days are worth

An object that garbage collection deletes by mistake can be brought back from its old version for 35 days
([how](garbage.md#bringing-an-object-back)).
On 2026-12-26 a review proved that `tenant-log`'s collector could delete a segment a manifest still named.
In a bucket without old versions that is a customer's data gone for good.

## What they cost

At S3 Standard's $0.023 a GB-month, each GB that is deleted or overwritten costs 35/30 × $0.023, about
**$0.027 once**. An example by arithmetic, not measured: a million wakes with one commit each that
overwrite a 5 KB manifest leave 5 GB behind, $0.13 beside the $5.40 their requests cost. Merging large
databases leaves more, but always $0.027 for each GB rewritten.

## Proposed

1. **At launch: keep the 35 days for `dblog/`.** They cost little and are the only way back from a mistake in
   the collector.
2. **Later: 7 days**, by a rule of its own for the prefix, once the collector has run in production for three
   months without a pass that stopped, and bringing a deleted segment back has been tried once for real.
   Not one day, as `queues/logs/` has: a mistake has to be noticed first.
3. **At launch: end unfinished uploads after a day, only under `dblog/t/sqlite/`**
   (`AbortIncompleteMultipartUpload: { DaysAfterInitiation: 1 }` with that prefix). Never for the whole bucket: customers
   of roll storage may hold uploads open in it for as long as they like.

### Why, and why a day is safe

`sqlite-store` sends a layer over 8 MB in parts while it's being made (`merge.rs`, `pg_storage::Objects::upload`), to
`dblog/t/sqlite/<database>/o/layer-…`. Nothing else of the two databases uploads in parts: `tenant-log` and `kv-store`
send each object in one request. (Until 2026-12-26 this page said that none of them does.)

An upload nobody ends keeps its parts. No list of objects shows them, garbage collection doesn't see them, and they are
billed until somebody ends the upload. `Objects::upload` ends its own when it fails, or when a merge is given up because
its database moves or closes. A node that is killed ends nothing, and a part that was still on its way may arrive after
the end: the rule is for those.

- *No upload of ours takes a day.* A part of a database is 256 MB, up to 1.6 GB in the largest (100 GB): 200 parts of
  8 MB, four at a time, each of which is stored within 3½ minutes or fails, and so does every read between them. Nor would a
  layer that took so long be of use: an object has to be named within the log's quarantine, a day.
- *One that S3 ended fails its merge, and nothing else.* S3 answers 404 (`NoSuchUpload`) to the next part or the end, which
  isn't tried again. A manifest names a layer only after its upload succeeded. The next merge writes a new object.
  `sqlite-store/tests/store.rs`, `uploads_in_parts_that_fail_lose_nothing`.

`express-log.md` counts a segment's storage for "a day or two": with old versions kept it is 35 days longer.
