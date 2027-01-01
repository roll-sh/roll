---
title: Move from Algolia to roll search
name: Moving from Algolia
description: Copy an Algolia index to roll with its records, settings, synonyms and rules, check what didn't fit, and switch without stopping your site.
---

roll reads your Algolia index and makes the same one in your cluster: the records, and the settings, synonyms and rules that Elasticsearch has an equivalent for. It lists everything that doesn't fit before it makes anything.

You need a [cluster](/docs/search/create) and an Algolia key with the rights `listIndexes`, `browse` and `settings`. roll uses the key for the copy and doesn't store it.

## 1. List what you have

```sh
export ALGOLIA_API_KEY=...
roll search migrate shop --from algolia --app-id YourAppID
```

## 2. See what would come over

```sh
roll search migrate shop --from algolia --app-id YourAppID --index products --dry-run
```

This makes nothing. Read the list of what didn't fit. Algolia's replicas come along as sort orders of their primary index.

## 3. Copy it

```sh
roll search migrate shop --from algolia --app-id YourAppID --index products --wait
```

`--index products=catalog` gives the copy another name.

## 4. Search it

The copy comes with a search called `products-search`, which weighs fields, forgives typos and applies your rules in the way Algolia did.

```sh
roll search request shop POST /products/_search/template '{"id":"products-search","params":{"query":"red shoes"}}'
```

With the Elasticsearch client in Node.js:

```js
const found = await client.searchTemplate({
  index: "products",
  id: "products-search",
  params: { query: q, rules_query: q.toLowerCase().trim() },
});
```

`rules_query` is there because rules compare the text exactly, and roll stored their patterns in lower case.

## 5. Catch up, then switch

Records that changed at Algolia since the copy come over with this. Run it as often as you like:

```sh
roll search migrate shop --from algolia --app-id YourAppID --index products --catch-up --wait
```

When your site is ready, send new records to roll in place of Algolia, run the catch-up once more, and change your site's search to call roll.

## What's different

- The order of results is close to Algolia's but not the same. Compare your most common searches before you switch.
- Algolia's widgets, such as InstantSearch, talk to Algolia's API. They need an adapter, or your own search box as in [this example](/docs/search/search-box).
- A rule that matches part of the text also matches inside a word: a rule for `shoe` also applies to `horseshoes`.

Typesense and Meilisearch work the same way, with `--from typesense` or `--from meilisearch` and `--host` in place of `--app-id`.
