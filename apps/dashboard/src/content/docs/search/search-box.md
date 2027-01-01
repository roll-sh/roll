---
title: Add a search box to your site
name: A search box
description: Make products or pages searchable with typos, filters and highlights, and call it from a web page with a key that is safe to publish.
---

You need a [cluster](/docs/search/create). This page uses one called `shop`.

## 1. Make the index

```sh
roll search index create shop products --preset app
```

It makes the index `products` and a ready search for it called `products-search`, which your page will call.

## 2. Fill it

Write your records as JSON, each with a line before it that gives its id. Any fields will do.

```sh
cat > products.ndjson <<'EOF'
{"index":{"_id":"1"}}
{"name":"Laptop Pro 14","brand":"Acme","category":"computers","price":1299}
{"index":{"_id":"2"}}
{"name":"Mechanical keyboard","brand":"Acme","category":"accessories","price":89.9}
EOF
roll search index bulk shop products @products.ndjson --refresh
```

Send a record again with the same id to change it.

## 3. Try a search with a typo

```sh
roll search request shop POST /_application/search_application/products-search/_search '{"params":{"q":"laptp","facets":["brand"],"highlight":["name"]}}'
```

It finds the laptop although the word is misspelled. `facets` counts the values of a field, and `highlight` marks the words that matched.

## 4. Make a key for the page

```sh
roll search browser-keys create shop storefront --application products-search
```

This key can only run that one search, so you can put it in a web page. It allows 600 requests a minute from everyone together and 60 from one address. Change that with `--per-minute` and `--per-ip-per-minute`.

Then say which site may use the cluster from a browser. In the [dashboard](/dashboard/search), open the cluster, then **Settings**, **Browser search**, and add your site's origin, such as `https://shop.example.com`.

## 5. Put it in the page

```html
<input id="q" type="search" placeholder="Search" />
<ul id="results"></ul>
<script type="module">
  const url = "https://shop.search.us-east-1.roll.sh/_application/search_application/products-search/_search";
  const key = "YOUR_BROWSER_KEY";
  const input = document.querySelector("#q");
  const list = document.querySelector("#results");

  input.addEventListener("input", async () => {
    const q = input.value;
    const answer = await fetch(url, {
      method: "POST",
      headers: { Authorization: `ApiKey ${key}`, "Content-Type": "application/json" },
      body: JSON.stringify({ params: { q, size: 8 } }),
    });
    if (!answer.ok || q !== input.value) return;
    const { hits } = await answer.json();
    list.replaceChildren(...hits.hits.map((hit) => Object.assign(document.createElement("li"), { textContent: hit._source.name })));
  });
</script>
```

The check on `input.value` drops an answer that comes after the visitor typed on.

## What you can ask for

| Parameter | What it does |
| --- | --- |
| `q` | The visitor's words. The last one may be half written |
| `filters` | One Elasticsearch query every result has to match, such as `{"term": {"brand.keyword": "Acme"}}` |
| `facets` | Up to 20 fields to count the values of |
| `highlight` | Up to 10 fields to mark the matching words in |
| `sort` | For example `[{"price": "asc"}]`. Without it, the best match comes first |
| `from`, `size` | Which results, from 0 and 10 to begin with |

## Make a whole website searchable

roll can read the pages for you. Test one address first, then start the crawler:

```sh
roll search crawler test shop https://docs.example.com
roll search crawler create shop https://docs.example.com --preset docs
```

With `--preset docs` each section of a page becomes a result of its own, which suits documentation. Without it, each page is one. The crawler prints the index it fills, whose name starts with `content-`.

## Words that mean the same

```sh
printf 'couch, sofa\nny => new york\n' > words.txt
roll search synonyms put shop words words.txt
```

An index uses such a set when its settings name it. The [Elasticsearch documentation](https://www.elastic.co/docs/solutions/search/full-text/search-with-synonyms) shows how.
