# From a roll stream to search

A roll stream holds your events: orders, clicks, log lines, changes from your database. A
`roll_stream` connector reads one topic of a stream into an index of a search cluster, so the
events become searchable without a consumer of your own. It runs inside roll search on the
cluster's owner, like the Postgres and S3 connectors, and needs no Kafka client, no credentials of
the stream's and no service to keep running.

This guide links a topic to an index, then shows what happens to bad records, restarts and
revoked access.

## Before you start

You need:

- A search cluster (the guides' [first query](README.md#the-first-query-in-a-minute) makes one).
- A stream with a topic whose record values are JSON objects.
- **write** on the search cluster and **read** on the stream. With a scoped token, both rules go
  in the token. A signed-in person needs both through their projects.

The examples use the stream `shop`, the topic `orders` and the cluster `books`. Set `ROLL` to your
roll's URL and `TOKEN` to your token:

```sh
export ROLL=https://roll.example.com
export TOKEN=rlt_...
```

## Link the topic to an index

```sh
curl -s -X POST "$ROLL/v1/search/clusters/books/connectors/roll-stream" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"stream": "shop", "topic": "orders", "id": "orders-feed"}'
```

roll checks your rights on both sides, makes the connector `orders-feed`, makes the index
`content-orders` if it doesn't exist, and starts the first sync at once. The answer is the connector, as
`GET _connector/orders-feed` shows it.

The body takes:

| Field | Default | What it does |
| --- | --- | --- |
| `stream` | (required) | The stream, by id or name. |
| `topic` | (required) | The topic. The connector reads this topic and no other. |
| `index_name` | `content-<topic>` | The index documents go to. As in Elasticsearch, a managed connector's index name starts with `content-`; another name is refused with 400. |
| `id` | `stream-<random>` | The connector's id. |
| `name` | `<topic> from <stream>` | A name for people. |
| `start` | `earliest` | `earliest` reads the topic from its beginning. `latest` reads only what is produced after the first sync. |
| `id_from` | `offset` | `offset` makes each record a document. `key` makes each key a document holding its latest record. |
| `interval` | `0 * * * * ?` | How often it reads while the cluster is loaded, as a Quartz cron (every minute by default). |

In the dashboard, open the cluster, open **Connectors**, and choose **From a roll stream**.

## A worked example

Produce three orders and one broken record to the topic:

```sh
curl -s -X POST "$ROLL/v1/streams/shop/topics/orders/records" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"records": [
        {"key": "o-1", "value": {"item": "tea", "qty": 2}},
        {"key": "o-2", "value": {"item": "cake", "qty": 1}},
        {"key": "o-3", "value": "not json at all"},
        {"key": "o-4", "value": {"item": "jam", "qty": 3}}
      ]}'
```

Link the topic as above. After the first sync, search the index with any Elasticsearch client:

```sh
curl -s -u "$USER:$PASSWORD" "$CLUSTER_URL/content-orders/_search?q=item:jam"
```

The index holds three documents. Each `_id` is `<partition>-<offset>`, so you can find the record
a document came from.

The broken record is in `content-orders-dead-letter`:

```sh
curl -s -u "$USER:$PASSWORD" "$CLUSTER_URL/content-orders-dead-letter/_search"
```

```json
{
  "_id": "1-0",
  "_source": {
    "stream": "<stream id>", "topic": "orders", "partition": 1, "offset": 0,
    "key": "o-3", "value": "not json at all", "value_encoding": "text",
    "error": "...", "@timestamp": 1765000000000
  }
}
```

The sync job counts it too. `GET _connector/_sync_job?connector_id=orders-feed` shows
`indexed_document_count: 3` and, in `metadata`, `dead_lettered_count: 1` and
`last_dead_letter`.

## Keys as documents

With `"id_from": "key"`, each key is one document: a later record with the same key replaces it,
and a record with a key and no value (a tombstone) deletes it. This mirrors a compacted topic:

```sh
curl -s -X POST "$ROLL/v1/search/clusters/books/connectors/roll-stream" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"stream": "shop", "topic": "customers", "id_from": "key"}'
```

A record without a key goes to the dead letter, since it has no document to be, and so does a
record whose key isn't UTF-8 text (an Avro or binary key): its bytes can't be a document id that no
other key could also be. Within one page of up to 500 records, only the last record of each key is
applied, which leaves what applying them in order would. A key's records stay in one partition,
in order; after a topic gains partitions, a key's older and newer records can sit in two, and the
page's order decides which wins.

## Delivery

- **Each record once in the index.** A record's `_id` comes from its partition and offset (or its
  key), so a record delivered twice overwrites itself.
- **At least once from the stream.** The connector keeps its position in the topic (its
  `sync_cursor`) and moves it only after a page's documents are in the index and its bad records
  are in the dead letter. A restart, a cluster that sleeps, or another node taking the cluster over
  starts again from that position. The page that was in flight is read again and overwrites
  itself.
- **Bad records never stop the pipe.** A value that isn't one JSON object (a binary value comes
  as base64, `value_encoding: base64`), or a document the index refuses (a mapping conflict, say),
  goes to `<index>-dead-letter`, and the sync goes on. The dead letter keeps the value's text up to
  32 KiB (`value_truncated` says when it kept less). A record too large to read at all (more than
  9 MiB once written out as JSON, headers and escaping included) is dead-lettered by its partition
  and offset, with no value.
- **A busy cluster slows the connector down.** When the cluster refuses writes with 429 (or can't
  take them now, a 5xx), for the page's documents or its tombstones' deletes, the connector waits
  (1 s, doubling to 30 s) and sends the same page again, without moving its position. After 8
  tries the sync ends in error and the next one sends the page again.
- **A link that keeps failing waits.** A stream that's gone, or a maker who lost read, fails each
  sync. The schedule then tries again after 1 minute, doubling to an hour, and keeps one failed job
  record for the streak, its error saying when it tries next.
- **Retention.** Records the stream deleted before the connector read them are skipped.

## Access

- Linking takes **write** on the cluster and **read** on the stream, decided by roll-access as it
  would decide your own read of the topic's records (a token's rules with their project, the
  policy's rules for agents, a person's session as it is now). A scoped token needs both rules.
  Without read on the stream, the link is refused with 403 and nothing is made. A stream or topic
  that doesn't exist answers the same 403, so linking tells you nothing about other tenants'
  streams.
- The connector reads as whoever linked it. Before every page, roll asks roll-access again whether
  they may still read the stream. Revoke the token, or take the person out of the project, and the
  next page is refused: the sync ends in error and nothing more is indexed.
- It reads only the topic it was linked to. Changing `stream` or `topic` in the connector's
  configuration through the cluster's own endpoint stops it rather than redirecting it. Link again
  through roll's API to change them.
- A `roll_stream` connector made through the cluster's own endpoint (`PUT _connector`) never runs:
  only roll's API records who may read the stream.
- A branch of the cluster doesn't inherit a link: its connector reads nothing until the branch's
  owner links it again, with their own rights on the stream.

## Cost

- A sleeping cluster is woken only when the topic has records past the connector's position (see
  [Waking](#waking)). Otherwise the connector reads while the cluster is loaded: while clients use
  it, while another job runs, or always (an always-on cluster).
- Its syncs never keep the cluster awake either: they don't count as using it, and once nobody has
  used the cluster for its idle timeout, a running sync stops after its page and the cluster sleeps.
- A sync that found nothing new leaves no job record and runs no refresh, so an idle topic doesn't
  fill the job list or cost a refresh a minute.
- Its work is metered like the other connectors': the cluster's loaded time, and its indexing as
  writes, to the cluster's owner. Reading the topic isn't metered to the stream's owner (roll
  streams meter no reads of their HTTP records route); it does count against the stream's egress
  limit.

## Waking

A cluster that sleeps keeps its links. When its schedule next fires, roll asks roll streams where
each linked topic's partitions end, and wakes the cluster only when one ends past the connector's
position:

1. As the cluster unloads, roll keeps each linked connector's stream, topic, position and schedule
   in its catalog.
2. When the connector's schedule fires (every minute by default; `interval` sets it, but roll looks
   at most once a minute), roll reads the topic's end offsets as whoever linked it. roll streams answer from the partitions' open logs
   and their index of what's in object storage, so a closed partition stays closed and costs
   nothing.
3. If a partition ends past the position (counting from where retention left the partition's
   start), the cluster loads, the connector reads what's new, and the cluster sleeps again after its
   idle timeout. If no partition does, the cluster stays asleep and roll asks again at the next
   schedule.

- **A wake costs what any load costs.** The loaded time is metered to the cluster's owner, as for a
  search or a scheduled job.
- **It never wakes in a loop.** A wake whose sync reads nothing and leaves the position where it
  was (a topic made again under the same name, whose ends fall short of the old position, or
  records the stream dropped before they were read) isn't repeated for the same end offsets. Only
  new records wake the cluster again.
  A wake whose sync can't move the position at all (the index refuses writes, say) makes roll wait
  longer before the next one: 1 minute, doubling to an hour, until the position moves.
- **Someone who can no longer read the stream wakes nothing.** The end offsets are read as the
  link's maker, so a revoked link leaves the cluster asleep. So does a stream or topic that's gone.
  roll then looks less and less often (1 minute, doubling to an hour) until it's linked again.
- **At most one look a minute.** A topic that gets a record a second wakes the cluster at most once
  a minute, whatever the schedule. Lengthen `interval` to batch more per wake.
- **A cluster at its spend cap isn't woken.** Its links wait until the cap lifts.

## Limits

- One sync reads at most 1,000,000 records (or the node's `roll.connectors.max_docs_per_sync`, if
  lower) or runs at most 10 minutes. The next sync goes on from there.
- A page is at most 500 records or 4 MiB.
- A connector reads at most 1,000 records and 10 MiB a second, the node's connector limits
  (`roll.connectors.max_docs_per_second`, `roll.connectors.max_bytes_per_second`).
- Values must be JSON objects. Avro, Protobuf and other binary values go to the dead letter.

## Troubleshooting

| You see | Why | What to do |
| --- | --- | --- |
| 403 when linking | Your token or your projects don't give read on the stream, or the stream or topic doesn't exist | Check `GET /v1/streams/shop/topics`, then add a `streams` read rule for the stream to the token |
| The sync fails with "may no longer read the stream" | Whoever linked it lost read on the stream | Link it again as someone who can read it |
| The sync fails with "wasn't linked through roll's API" | The connector was made with `PUT _connector`, or it's a branch's copy | Make it with `POST …/connectors/roll-stream` |
| Documents arrive a while after they're written | The cluster slept: it's woken at the connector's next schedule, every minute by default | Shorten `interval`, or make the cluster always-on |
