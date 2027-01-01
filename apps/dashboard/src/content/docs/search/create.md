---
title: Make a search cluster
name: Make a cluster
description: Create an Elasticsearch or OpenSearch compatible cluster on roll, make a key, index documents and run a first search.
---

```sh
roll search clusters create shop
```

This makes a cluster called `shop` and prints its address, `https://shop.search.us-east-1.roll.sh`, and its password. The user name is the cluster's name. The password is shown once, so keep it now.

The cluster speaks the Elasticsearch 9 API. For the OpenSearch 3 API, add `--flavor opensearch`.

## Make a key for your app

```sh
roll search keys create shop backend --access data
```

`data` may read and write documents and change indices. `read` may only search. The key is printed once. Give it to your app as `ELASTICSEARCH_API_KEY`, with the cluster's address as `ELASTICSEARCH_URL`.

An app on roll gets both by itself:

```sh
roll apps link search shop
```

## Index some documents

Write each document on a line, with a line before it that gives its id:

```sh
cat > products.ndjson <<'EOF'
{"index":{"_id":"1"}}
{"name":"Laptop Pro 14","brand":"Acme","price":1299}
{"index":{"_id":"2"}}
{"name":"Laptop sleeve","brand":"Kite","price":29.5}
EOF
roll search index create shop products --preset app
roll search index bulk shop products @products.ndjson --refresh
```

`--preset app` makes an index that takes any JSON and can be searched with typos and half-written words, without writing a mapping. [A search box for a site](/docs/search/search-box) builds on it.

## Search

```sh
roll search index search shop products --q "name:laptop"
```

Or with curl and the key:

```sh
curl "$ELASTICSEARCH_URL/products/_search?q=laptop" -H "Authorization: ApiKey $ELASTICSEARCH_API_KEY"
```

## Use a client

The official clients work with the address and the key. In Node.js:

```js
import { Client } from "@elastic/elasticsearch";

const client = new Client({
  node: process.env.ELASTICSEARCH_URL,
  auth: { apiKey: process.env.ELASTICSEARCH_API_KEY },
});
const found = await client.search({ index: "products", q: "laptop" });
```

In Python:

```python
import os
from elasticsearch import Elasticsearch

client = Elasticsearch(os.environ["ELASTICSEARCH_URL"], api_key=os.environ["ELASTICSEARCH_API_KEY"])
found = client.search(index="products", q="laptop")
```

## Sleep, copies and history

A cluster sleeps after 5 minutes without requests, and the next request wakes it. `roll search clusters set shop --idle 0` keeps it awake.

You can copy a cluster at once, as it is or as it was within the last 24 hours:

```sh
roll search clusters branch shop shop-test
roll search clusters branch shop shop-before --at 2h
```

Each cluster also gets a snapshot a day, kept for 14 days. A deleted cluster can come back for 7 days with `roll search clusters restore`.

## What works

roll answers as Elasticsearch 9.5 does, or OpenSearch 3.9: documents, queries, aggregations, mappings, analyzers, aliases, ingest pipelines and more.
