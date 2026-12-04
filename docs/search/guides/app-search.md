# App search in five minutes

Search for your app's own records (products, people, recipes, tickets) with no mapping to write:
push JSON, and search it with typos, prefixes as the user types, highlights and facets, from the
browser with one call. The same first ten minutes as Algolia, Typesense or Meilisearch, on
Elasticsearch's own APIs, so any Elasticsearch client works and everything stays editable.

## 1. Make the index

You need a cluster (`roll search clusters create store`, or **New cluster** in the dashboard).
Then:

```sh
roll search index create store products --preset app
```

```text
index        products (preset app: push any JSON, no mapping)
application  products-search

push         roll search index bulk store products @products.ndjson --refresh
search       roll search request store POST /_application/search_application/products-search/_search '{"params":{"q":"…"}}'
browser key  roll search browser-keys create store products-page --application products-search
```

In the dashboard: the cluster's **Indices** tab, **New index**, **Start from: app search**. Through
the API it's `POST /v1/search/clusters/{id}/indices/{index}/preset` with `{"preset": "app"}` (MCP:
`search_create_app_index`). Running it again is safe: it answers the same, and finishes a preset
that stopped half-way.

This makes two things:

- the index `products`, whose dynamic templates map each new field as it arrives: a string is
  `text` with a `keyword` subfield (facets, filters, sorting); every number is a `double` (a
  price first sent as `10` keeps the decimals that come later), and a number, boolean or date
  gets a `keyword` subfield too, so it facets the same way. Every value, numbers, dates and
  booleans included, is also copied into one catch-all field, `_app.text` (with a
  search-as-you-type subfield for prefixes), which is what `q` searches;
- the search application `products-search` over it: the one call a page makes.

Run on an index made any other way, the command is a 409: create a new index with the preset and
reindex into it.

## 2. Push JSON

Any JSON, no schema. As NDJSON, one action line before each document:

```sh
cat > products.ndjson <<'EOF'
{"index":{"_id":"1"}}
{"name":"Laptop Pro 14","brand":"Acme","category":"computers","price":1299,"in_stock":true}
{"index":{"_id":"2"}}
{"name":"Laptop sleeve","brand":"Kite","category":"accessories","price":29.5,"in_stock":false}
{"index":{"_id":"3"}}
{"name":"Mechanical keyboard","brand":"Acme","category":"accessories","price":89.9,"in_stock":true}
EOF
roll search index bulk store products @products.ndjson --refresh
```

Or from code with any client (`client.bulk(...)`, `client.index(...)`). A field added later is
mapped the same way when its first document arrives.

## 3. Search: typos, prefixes, facets

```sh
roll search request store POST /_application/search_application/products-search/_search \
  '{"params": {"q": "laptp", "facets": ["brand", "in_stock"], "highlight": ["name"]}}'
```

`laptp` finds both laptops (one typo), with `<em>Laptop</em>` in each hit's `highlight.name`, and
`aggregations.brand.buckets` counts `Acme` and `Kite`. `mech key` finds the keyboard: the last word
is a prefix.

### The request

`POST /_application/search_application/<index>-search/_search` with a body of `params`:

| param | type | default | what it does |
| --- | --- | --- | --- |
| `q` | string | `""` | The user's words. Every word may have typos (one from 4 letters, two from 8; the first letter must match); the last word is also a prefix. Empty: every document, for browsing by facets. |
| `filters` | object | none | One Elasticsearch query every hit must match, e.g. `{"term": {"brand.keyword": "Acme"}}`, `{"range": {"price": {"lt": 100}}}`, or a `bool` of several. Use `<field>.keyword` for exact string values. Leave it out when nothing is chosen: `{}` is a 400. |
| `facets` | array of field names | none | Up to 20 fields to count values of (each a `terms` aggregation on `<field>.keyword`, 20 values). |
| `highlight` | array of field names | every field | Up to 10 fields to highlight, typos included (names, no `*` or `?` patterns). Without it, every field is highlighted where the words match exactly or the last word is a prefix, typos not (a typo highlighted in every field costs too much on wide documents); on records too wide for that, the hits come back without highlights and the answer says `"highlight_skipped": "highlighting skipped: too many fields or too much text; name up to 10 fields in highlight"`. Highlights are on your own fields: `_app.text` itself isn't highlighted. |
| `sort` | array | relevance | Elasticsearch sorts, e.g. `[{"price": "asc"}]`; strings sort on `<field>.keyword`. |
| `from`, `size` | integers | 0, 10 | Paging. |

Any other param, a param of the wrong type, or a list past its cap is a 400
(`validation_exception`, e.g. `$.facets: there must be a maximum of 20 items in the array`): the
application's dictionary checks them.

### The answer

Elasticsearch's search answer:

```json
{
  "hits": {
    "total": {"value": 2, "relation": "eq"},
    "hits": [
      {"_id": "2", "_score": 0.58, "_source": {"name": "Laptop sleeve", "brand": "Kite", "...": "..."},
       "highlight": {"name": ["<em>Laptop</em> sleeve"]}}
    ]
  },
  "aggregations": {
    "brand": {"buckets": [{"key": "Acme", "doc_count": 1}, {"key": "Kite", "doc_count": 1}]}
  }
}
```

Each facet is under `aggregations.<field>.buckets`. Highlights mark matched words with `<em>`,
under the field's name (a facet field's `.keyword` too when the whole value matched).

## 4. Search from the browser

Make a key that can only run this application's search:

```sh
roll search browser-keys create store storefront --application products-search
```

```text
browser key … (storefront) of store
api_key   …   (shown once; safe in a page: read-only, rate limited)
limits    600/min in all, 60/min per visitor address

curl -H 'Authorization: ApiKey …' -H 'content-type: application/json' https://store.search.…/_application/search_application/products-search/_search -d '{"params":{"q":"…"}}'
```

In the dashboard: **Settings**, **Browser search**, **Browser keys**: keep **Application**, type
`products-search`, and click **Create browser key** (after **New index → app search**, the
**Make a browser key** button takes you there).

The key is safe to ship in a page. It can't write, can only run this application's search, and is
rate limited: 600 requests a minute from all pages together (`--per-minute`) and 60 a minute from
one visitor's address (`--per-ip-per-minute`). Search as you type sends one request a keystroke,
and an office shares one address, so raise the second for a busy page. The key reads what the
application's `indices` name: only the cluster's admins can change the application, and if one
points it at another index, the key reads that one (revoke the application's keys before
repointing it). Allow your site's origin under **Settings**, **Browser search** (or
`PATCH /v1/search/clusters/{id}` with `{"cors": {"allow_origin": ["https://shop.example.com"]}}`),
then from the page:

```js
const res = await fetch(`${SEARCH_URL}/_application/search_application/products-search/_search`, {
  method: 'POST',
  headers: { Authorization: `ApiKey ${SEARCH_KEY}`, 'Content-Type': 'application/json' },
  body: JSON.stringify({ params: { q: input.value, facets: ['brand', 'category'], highlight: ['name'] } }),
})
const { hits, aggregations } = await res.json()
```

`SEARCH_URL` is the cluster's URL (`roll search clusters url store`). With the official client:
`client.searchApplication.search({ name: 'products-search', params: { q } })`.

More on browser keys (filters per key, keys derived per end customer, usage, the highlight
budget): the README's ["Search from the browser"](../README.md).

## Limits

- **Fields.** An index holds 1,000 mapped fields. Every field takes 2 (its value and `keyword`), so
  about 500 fields. Fields past that are kept in `_source` and returned with the hit, but aren't
  searchable, facetable or sortable.
- **Size and indexing.** Prefixes as you type are indexed ahead (shingles and edge n-grams of the
  catch-all), which costs space and indexing time. Measured on Elasticsearch 9.5.5 with 10,000
  records of 40 short text fields (25 MB of JSON), against an index with no mapping written: 5.4×
  the size (333 MB against 61 MB) and 7 to 10× the indexing CPU; roll measures the same (5.7× the
  size, 9.8× the CPU at 2,000 such records). Searching stays fast whatever the width.
- **`_app` is reserved.** It holds the catch-all field: a document with `"_app": "x"` is a 400.
  Because every value is in `_app.text`, a key whose filter or field security hides a field still
  finds that field's words through `q` (Elasticsearch's `copy_to` works the same way).
- **One type per field.** A field's first value decides its type: after `"price": 10`,
  `"price": "n/a"` fails that document (a 400 in the bulk answer). Send ids and codes as strings.
- **Width doesn't limit search.** `q` searches the one catch-all field, so a search costs about the
  same at 5 fields or 300. Only default highlighting (no `highlight` param) depends on width: a
  browser key's highlights are kept within its limits (1,024 query clauses and its
  `max_highlight_work`), and past them the hits come back without highlights, with
  `"highlight_skipped"` saying so. Naming up to 10 fields in `highlight` works at any width.
- **Long queries.** A browser key's query holds at most 1,024 clauses: a few per word, so only a
  pasted page of text reaches it (a 400 `too_many_nested_clauses`).

## Change it later

Everything the preset made is an ordinary Elasticsearch object:

- `GET /_application/search_application/products-search` shows the template;
  `PUT` it with your changes (boost `name` with `"fields": ["name^3", "*"]`, add a param). Its
  `_render_query` shows the search a set of params makes.
- Add fields to the mapping with `PUT /products/_mapping`, or synonyms and query rules as in
  [ecommerce.md](ecommerce.md), which goes on from here: popularity, pinned products, click
  analytics.
