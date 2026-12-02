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
```

In the dashboard: the cluster's **Indices** tab, **New index**, **Start from: app search**. Through
the API it's `POST /v1/search/clusters/{id}/indices/{index}/preset` with `{"preset": "app"}` (MCP:
`search_create_app_index`).

This makes two things:

- the index `products`, whose dynamic templates map each new field as it arrives: a string is
  `text` with a `keyword` subfield (facets, filters, sorting) and a `search_as_you_type` subfield,
  `prefix` (prefix matching); a number, boolean or date keeps its type and gets a `keyword`
  subfield, so it facets the same way;
- the search application `products-search` over it: the one call a page makes.

## 2. Push JSON

Any JSON, no schema. As NDJSON, one action line before each document:

```sh
cat > products.ndjson <<'EOF'
{"index":{"_id":"1"}}
{"name":"Laptop Pro 14","brand":"Acme","category":"computers","price":1299.0,"in_stock":true}
{"index":{"_id":"2"}}
{"name":"Laptop sleeve","brand":"Kite","category":"accessories","price":29.5,"in_stock":false}
{"index":{"_id":"3"}}
{"name":"Mechanical keyboard","brand":"Acme","category":"accessories","price":89.0,"in_stock":true}
EOF
roll search index bulk store products @products.ndjson --refresh
```

Or from code with any client (`client.bulk(...)`, `client.index(...)`). A field added later is
mapped the same way when its first document arrives.

## 3. Search: typos, prefixes, facets

```sh
roll search request store POST /_application/search_application/products-search/_search \
  '{"params": {"q": "laptp", "facets": ["brand", "in_stock"]}}'
```

`laptp` finds both laptops (one typo), with `<em>Laptop</em>` in each hit's `highlight.name`, and
`aggregations.brand.buckets` counts `Acme` and `Kite`. `mech key` finds the keyboard: the last word
is a prefix.

### The request

`POST /_application/search_application/<index>-search/_search` with a body of `params`:

| param | type | default | what it does |
| --- | --- | --- | --- |
| `q` | string | `""` | The user's words. Every word may have typos (one from 4 letters, two from 8; the first letter must match); the last word is also a prefix. Empty: every document, for browsing by facets. |
| `filters` | object | none | One Elasticsearch query every hit must match, e.g. `{"term": {"brand.keyword": "Acme"}}`, `{"range": {"price": {"lt": 100}}}`, or a `bool` of several. Use `<field>.keyword` for exact string values. |
| `facets` | array of field names | none | Up to 20 fields to count values of (each a `terms` aggregation on `<field>.keyword`, 20 values). |
| `sort` | array | relevance | Elasticsearch sorts, e.g. `[{"price": "asc"}]`; strings sort on `<field>.keyword`. |
| `from`, `size` | integers | 0, 10 | Paging. |

Any other param, or a param of the wrong type, is a 400 (`validation_exception`): the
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

Each facet is under `aggregations.<field>.buckets`. Highlights mark matched words with `<em>` in
any text field that matched, under the field's name (a facet field's `.keyword` too when the whole
value matched).

## 4. Search from the browser

Make a key that can only run this application's search:

```sh
roll search browser-keys create store storefront --application products-search
```

```text
browser key … (storefront) of store
api_key   …   (shown once; safe in a page: read-only, rate limited)
```

In the dashboard: **Settings**, **Browser search**, **Browser keys**: keep **Application**, type
`products-search`, and click **Create browser key**.

The key is safe to ship in a page: it can't write, can't read the index any other way, can't see
another index, and is rate limited (600 requests a minute by default; `--per-minute`). Allow your
site's origin under **Settings**, **Browser search** (or `PATCH /v1/search/clusters/{id}` with
`{"cors": {"allow_origin": ["https://shop.example.com"]}}`), then from the page:

```js
const res = await fetch(`${SEARCH_URL}/_application/search_application/products-search/_search`, {
  method: 'POST',
  headers: { Authorization: `ApiKey ${SEARCH_KEY}`, 'Content-Type': 'application/json' },
  body: JSON.stringify({ params: { q: input.value, facets: ['brand', 'category'] } }),
})
const { hits, aggregations } = await res.json()
```

`SEARCH_URL` is the cluster's URL (`roll search clusters url store`). With the official client:
`client.searchApplication.search({ name: 'products-search', params: { q } })`.

More on browser keys (filters per key, keys derived per end customer, usage): the README's
["Search from the browser"](../README.md).

## Change it later

Everything the preset made is an ordinary Elasticsearch object:

- `GET /_application/search_application/products-search` shows the template;
  `PUT` it with your changes (boost `name` with `"fields": ["name^3", "*"]`, add a param). Its
  `_render_query` shows the search a set of params makes.
- Add fields to the mapping with `PUT /products/_mapping`, or synonyms and query rules as in
  [ecommerce.md](ecommerce.md), which goes on from here: popularity, pinned products, click
  analytics.
