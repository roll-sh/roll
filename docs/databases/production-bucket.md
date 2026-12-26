# The production bucket's rules for `dblog/`

**A proposal: nothing here is applied.** roll sqlite and roll mysql keep everything under `dblog/` in the
fleet's `DataBucket` (`deploy/cloud/aws/roll-cloud.yaml`). The bucket is versioned, and its rule
`noncurrent-35-days` keeps whatever was deleted or overwritten for 35 more days.

## What the 35 days are worth

An object that garbage collection deletes by mistake can be brought back from its old version for 35 days.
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
3. **No rule for unfinished multipart uploads under `dblog/`:** nothing of the two databases uploads in parts
   today (2026-12-26). Other products do (`pg_storage::Objects::upload`), and the bucket has no rule that
   ends an upload whose node died; its parts are billed until somebody removes them. That is a question for
   the bucket as a whole, not decided here.

`express-log.md` counts a segment's storage for "a day or two": with old versions kept it is 35 days longer.
