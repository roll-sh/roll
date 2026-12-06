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

A record without a key goes to the dead letter, since it has no document to be. Within one page of
up to 500 records, only the last record of each key is applied, which leaves what applying them in
order would.

## Delivery

- **Each record once in the index.** A record's `_id` comes from its partition and offset (or its
  key), so a record delivered twice overwrites itself.
- **At least once from the stream.** The connector keeps its position in the topic (its
  `sync_cursor`) and moves it only after a page's documents are in the index and its bad records
  are in the dead letter. A restart, a cluster that sleeps, or another node taking the cluster over
  starts again from that position. The page that was in flight is read again and overwrites
  itself.
- **Bad records never stop the pipe.** A value that isn't one JSON object, or a document the index
  refuses (a mapping conflict, say), goes to `<index>-dead-letter`, and the sync goes on. The dead
  letter keeps the value's text up to 32 KiB (`value_truncated` says when it kept less).
- **A busy cluster slows the connector down.** When the cluster refuses writes with 429 (or can't
  take them now, a 5xx), the
  connector waits (1 s, doubling to 30 s) and sends the same page again, without moving its
  position. After 8 tries the sync ends in error and the next one sends the page again.
- **Retention.** Records the stream deleted before the connector read them are skipped.

## Access

- Linking takes **write** on the cluster and **read** on the stream. A scoped token needs both
  rules. Without read on the stream, the link is refused with 403 and nothing is made.
- The connector reads as whoever linked it. Before every page, roll asks roll-access again whether
  they may still read the stream. Revoke the token, or take the person out of the project, and the
  next page is refused: the sync ends in error and nothing more is indexed.
- It reads only the topic it was linked to. Changing `stream` or `topic` in the connector's
  configuration through the cluster's own endpoint stops it rather than redirecting it. Link again
  through roll's API to change them.
- A `roll_stream` connector made through the cluster's own endpoint (`PUT _connector`) never runs:
  only roll's API records who may read the stream.

## Cost

- The connector's schedule never wakes a sleeping cluster. It reads while the cluster is loaded:
  while clients use it, while another job runs, or always (an always-on cluster). A cluster that
  slept catches up from its position when it next loads.
- A sync that found nothing new leaves no job record, so an idle topic doesn't fill the job list.
- Its work is metered like the other connectors': the cluster's loaded time, and its indexing as
  writes.

## Limits

- One sync reads at most 1,000,000 records or runs at most 10 minutes. The next sync goes on from
  there.
- A page is at most 500 records or 4 MiB.
- A connector reads at most 1,000 records and 10 MiB a second, the node's connector limits
  (`roll.connectors.max_docs_per_second`, `roll.connectors.max_bytes_per_second`).
- Values must be JSON objects. Avro, Protobuf and other binary values go to the dead letter.

## Troubleshooting

| You see | Why | What to do |
| --- | --- | --- |
| 403 when linking | Your token or your projects don't give read on the stream | Add a `streams` read rule for the stream to the token |
| 404 when linking | The stream or the topic doesn't exist | Check `GET /v1/streams/shop/topics` |
| The sync fails with "may no longer read the stream" | Whoever linked it lost read on the stream | Link it again as someone who can read it |
| The sync fails with "wasn't linked through roll's API" | The connector was made with `PUT _connector` | Make it with `POST …/connectors/roll-stream` |
| Documents arrive only after a search | The cluster slept, and the schedule doesn't wake it | Make the cluster always-on, or accept catching up on load |
